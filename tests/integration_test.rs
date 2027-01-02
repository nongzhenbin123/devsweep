use devsweep::cleaner::{
    clean_entries, clean_entries_with_protected, validate_before_delete,
    validate_before_delete_with_protected, DeleteMode,
};
use devsweep::rules::{Ecosystem, RiskLevel};
use devsweep::scanner::{scan, scan_streaming, ArtifactEntry, ScanEvent, ScanOptions};
use devsweep::state::{CleanHistory, ProtectedList};
use std::fs;
use std::path::Path;
use std::process::Command;
use std::sync::atomic::AtomicBool;
use std::sync::mpsc;
use tempfile::tempdir;

#[test]
fn ignores_unmarked_directories_and_cleans_only_verified_temp_artifacts() {
    let workspace = tempdir().expect("create temp workspace");

    // 1. Valid Rust project (target + sibling Cargo.toml)
    let rust_dir = workspace.path().join("rust-cli");
    fs::create_dir_all(rust_dir.join("target/release")).unwrap();
    fs::write(
        rust_dir.join("Cargo.toml"),
        "[package]\nname = \"rust-cli\"\n",
    )
    .unwrap();
    fs::write(rust_dir.join("target/release/app"), vec![1u8; 8192]).unwrap();

    // 2. Valid Node project (node_modules + sibling package.json + lockfile, plus caution dist/)
    let node_dir = workspace.path().join("web-app");
    fs::create_dir_all(node_dir.join("node_modules/left-pad")).unwrap();
    fs::create_dir_all(node_dir.join("dist")).unwrap();
    fs::write(node_dir.join("package.json"), "{\"name\":\"web-app\"}").unwrap();
    fs::write(node_dir.join("package-lock.json"), "{}").unwrap();
    fs::write(
        node_dir.join("node_modules/left-pad/index.js"),
        vec![2u8; 4096],
    )
    .unwrap();
    fs::write(node_dir.join("dist/bundle.js"), vec![3u8; 2048]).unwrap();

    // 3. Valid Python virtualenv (.venv WITH pyvenv.cfg inside)
    let py_dir = workspace.path().join("ml-service");
    fs::create_dir_all(py_dir.join(".venv/lib")).unwrap();
    fs::write(py_dir.join(".venv/pyvenv.cfg"), "home = /usr/bin\n").unwrap();
    fs::write(py_dir.join(".venv/lib/site.py"), vec![4u8; 3072]).unwrap();

    // 4. Misleading UNMARKED directories that MUST NEVER be listed or deleted:
    //    - target/ without Cargo.toml or pom.xml
    //    - node_modules/ without package.json
    //    - .venv/ without pyvenv.cfg (even if pyproject.toml exists!)
    //    - build/ without any project marker
    let fake_target = workspace.path().join("notes/target");
    fs::create_dir_all(&fake_target).unwrap();
    fs::write(fake_target.join("keep.txt"), vec![9u8; 16384]).unwrap();

    let fake_node = workspace.path().join("archive/node_modules");
    fs::create_dir_all(&fake_node).unwrap();
    fs::write(fake_node.join("keep.js"), vec![9u8; 16384]).unwrap();

    let fake_venv_root = workspace.path().join("fake-py");
    fs::create_dir_all(fake_venv_root.join(".venv")).unwrap();
    fs::write(
        fake_venv_root.join("pyproject.toml"),
        "[project]\nname = \"fake\"",
    )
    .unwrap();
    fs::write(
        fake_venv_root.join(".venv/user-notes.txt"),
        vec![9u8; 16384],
    )
    .unwrap();

    let fake_build = workspace.path().join("docs/build");
    fs::create_dir_all(&fake_build).unwrap();
    fs::write(fake_build.join("manual.md"), vec![9u8; 16384]).unwrap();

    let scan_report = scan(&ScanOptions {
        roots: vec![workspace.path().to_path_buf()],
        ..Default::default()
    });

    assert_eq!(scan_report.entries.len(), 4);
    assert_eq!(
        scan_report
            .entries
            .iter()
            .filter(|e| e.risk == RiskLevel::Safe)
            .count(),
        3
    );
    assert_eq!(
        scan_report
            .entries
            .iter()
            .filter(|e| e.risk == RiskLevel::Caution)
            .count(),
        1
    );

    // Dry-run does not touch disk
    let dry_report = clean_entries(&scan_report.entries, DeleteMode::Permanent, true);
    assert_eq!(dry_report.removed.len(), 4);
    assert!(rust_dir.join("target").exists());
    assert!(node_dir.join("node_modules").exists());

    // Delete only safe entries (leaving caution `dist/` intact)
    let safe_only: Vec<ArtifactEntry> = scan_report
        .entries
        .into_iter()
        .filter(|e| e.risk == RiskLevel::Safe)
        .collect();
    let clean_report = clean_entries(&safe_only, DeleteMode::Permanent, false);
    assert!(clean_report.failed.is_empty());
    assert_eq!(clean_report.removed.len(), 3);
    assert_eq!(clean_report.moved_to_trash_bytes, 0);
    assert_eq!(clean_report.freed_bytes, 8192 + 4096 + 3072 + 16); // includes pyvenv.cfg (16 bytes)

    // Safe artifacts removed
    assert!(!rust_dir.join("target").exists());
    assert!(!node_dir.join("node_modules").exists());
    assert!(!py_dir.join(".venv").exists());

    // Caution dist/ and ALL unmarked decoy folders remain untouched!
    assert!(node_dir.join("dist/bundle.js").exists());
    assert!(fake_target.join("keep.txt").exists());
    assert!(fake_node.join("keep.js").exists());
    assert!(fake_venv_root.join(".venv/user-notes.txt").exists());
    assert!(fake_build.join("manual.md").exists());
}

#[test]
fn skips_and_refuses_symlinks_and_windows_junctions() {
    let workspace = tempdir().expect("create temp workspace");
    let precious = tempdir().expect("create external precious directory");
    fs::write(precious.path().join("important.dat"), vec![7u8; 4096]).unwrap();

    let proj = workspace.path().join("linked-rust");
    fs::create_dir_all(&proj).unwrap();
    fs::write(proj.join("Cargo.toml"), "[package]\nname = \"linked\"\n").unwrap();

    let linked_target = proj.join("target");
    if !create_dir_link(precious.path(), &linked_target) {
        // Fallback if OS policy forbids creating symlinks and junctions (unlikely on Windows with mklink /J).
        return;
    }

    // Scanner must NOT follow or report the symlink/junction.
    let report = scan(&ScanOptions {
        roots: vec![workspace.path().to_path_buf()],
        ..Default::default()
    });
    assert!(
        report.entries.is_empty(),
        "symlink/junction target must never be listed as cleanable"
    );
    assert!(report.skipped_symlinks >= 1);

    // Even if a caller manually constructs an ArtifactEntry pointing at the link,
    // pre-delete validation MUST refuse to delete it.
    let crafted = ArtifactEntry {
        path: linked_target.clone(),
        project_root: proj.clone(),
        project_name: "linked-rust".to_string(),
        artifact_name: "target".to_string(),
        ecosystem: Ecosystem::Rust,
        risk: RiskLevel::Safe,
        description: "Cargo build artifacts".to_string(),
        size_bytes: 4096,
        file_count: 1,
        age_days: 0,
    };

    assert!(validate_before_delete(&crafted).is_err());
    let clean_report = clean_entries(&[crafted], DeleteMode::Permanent, false);
    assert!(clean_report.removed.is_empty());
    assert_eq!(clean_report.failed.len(), 1);

    // External target directory must remain completely untouched.
    assert!(precious.path().join("important.dat").exists());
}

#[test]
fn skips_and_refuses_directories_with_git_tracked_files() {
    let workspace = tempdir().expect("create temp git repo");

    let init = Command::new("git")
        .arg("-C")
        .arg(workspace.path())
        .arg("init")
        .output();
    let Ok(init_out) = init else {
        return;
    };
    if !init_out.status.success() {
        return;
    }

    fs::write(workspace.path().join("package.json"), "{}").unwrap();
    let dist = workspace.path().join("dist");
    fs::create_dir(&dist).unwrap();
    fs::write(dist.join("committed.js"), "console.log('tracked');").unwrap();

    let add = Command::new("git")
        .arg("-C")
        .arg(workspace.path())
        .args(["add", "dist/committed.js"])
        .output()
        .unwrap();
    assert!(add.status.success());

    // Scanner must skip `dist/` because it contains a git-tracked file.
    let report = scan(&ScanOptions {
        roots: vec![workspace.path().to_path_buf()],
        ..Default::default()
    });
    assert!(report.entries.is_empty());
    assert_eq!(report.skipped_git_tracked, 1);

    // Pre-delete check must also refuse deleting `dist/`.
    let crafted = ArtifactEntry {
        path: dist.clone(),
        project_root: workspace.path().to_path_buf(),
        project_name: "repo".to_string(),
        artifact_name: "dist".to_string(),
        ecosystem: Ecosystem::Node,
        risk: RiskLevel::Caution,
        description: "dist".to_string(),
        size_bytes: 24,
        file_count: 1,
        age_days: 0,
    };
    let clean_report = clean_entries(&[crafted], DeleteMode::Permanent, false);
    assert!(clean_report.removed.is_empty());
    assert_eq!(clean_report.failed.len(), 1);
    assert!(dist.join("committed.js").exists());
}

#[test]
fn streaming_scan_emits_entries_and_finished_event() {
    let workspace = tempdir().expect("create temp workspace");
    let proj = workspace.path().join("stream-rust");
    fs::create_dir_all(proj.join("target")).unwrap();
    fs::write(proj.join("Cargo.toml"), "[package]\nname=\"stream\"").unwrap();
    fs::write(proj.join("target/out.bin"), vec![0u8; 1024]).unwrap();

    let (tx, rx) = mpsc::channel();
    let cancel = AtomicBool::new(false);
    let opts = ScanOptions {
        roots: vec![workspace.path().to_path_buf()],
        ..Default::default()
    };

    let handle = std::thread::spawn(move || scan_streaming(&opts, &tx, &cancel));
    let mut found = 0usize;
    let mut saw_finished = false;
    for ev in rx {
        match ev {
            ScanEvent::Found(entry) => {
                assert_eq!(entry.ecosystem, Ecosystem::Rust);
                found += 1;
            }
            ScanEvent::Finished(_) => saw_finished = true,
            ScanEvent::Progress { .. } | ScanEvent::Skipped(_) => {}
        }
    }
    handle.join().unwrap();

    assert_eq!(found, 1);
    assert!(saw_finished);
}

#[test]
fn skips_and_refuses_artifact_containing_nested_git_dir_or_file() {
    let workspace = tempdir().expect("create temp workspace");

    // 1. Artifact directory containing a nested `.git` DIRECTORY deep inside
    let node_proj = workspace.path().join("app-with-nested-git-dir");
    let nested_git_dir = node_proj.join("node_modules/vendor/deep-pkg/.git");
    fs::create_dir_all(&nested_git_dir).unwrap();
    fs::write(node_proj.join("package.json"), "{}").unwrap();
    fs::write(nested_git_dir.join("HEAD"), "ref: refs/heads/main\n").unwrap();

    // 2. Artifact directory containing a nested `.git` FILE (submodule/worktree) deep inside
    let rust_proj = workspace.path().join("app-with-nested-git-file");
    let nested_sub = rust_proj.join("target/checkouts/sub");
    fs::create_dir_all(&nested_sub).unwrap();
    fs::write(
        rust_proj.join("Cargo.toml"),
        "[package]\nname = \"nested-git\"\n",
    )
    .unwrap();
    fs::write(
        nested_sub.join(".git"),
        "gitdir: ../../../.git/modules/sub\n",
    )
    .unwrap();

    // Scanner must skip BOTH artifact directories and report clear reasons.
    let report = scan(&ScanOptions {
        roots: vec![workspace.path().to_path_buf()],
        ..Default::default()
    });
    assert!(
        report.entries.is_empty(),
        "artifact directories containing nested .git must be skipped, got: {:?}",
        report.entries.iter().map(|e| &e.path).collect::<Vec<_>>()
    );
    assert_eq!(report.skipped_nested_git, 2);
    assert_eq!(report.skipped_items.len(), 2);
    assert!(
        report
            .skipped_items
            .iter()
            .all(|item| item.reason.contains(".git")),
        "skipped reasons must explain nested .git: {:?}",
        report.skipped_items
    );

    // Pre-delete re-validation must also refuse deleting both.
    let crafted_node = ArtifactEntry {
        path: node_proj.join("node_modules"),
        project_root: node_proj.clone(),
        project_name: "app-with-nested-git-dir".to_string(),
        artifact_name: "node_modules".to_string(),
        ecosystem: Ecosystem::Node,
        risk: RiskLevel::Safe,
        description: "Node.js dependencies".to_string(),
        size_bytes: 64,
        file_count: 1,
        age_days: 0,
    };
    let crafted_rust = ArtifactEntry {
        path: rust_proj.join("target"),
        project_root: rust_proj.clone(),
        project_name: "app-with-nested-git-file".to_string(),
        artifact_name: "target".to_string(),
        ecosystem: Ecosystem::Rust,
        risk: RiskLevel::Safe,
        description: "Cargo build artifacts".to_string(),
        size_bytes: 64,
        file_count: 1,
        age_days: 0,
    };

    assert!(
        validate_before_delete(&crafted_node).is_err(),
        "must refuse deleting artifact with nested .git directory"
    );
    assert!(
        validate_before_delete(&crafted_rust).is_err(),
        "must refuse deleting artifact with nested .git file"
    );

    let clean_report = clean_entries(&[crafted_node, crafted_rust], DeleteMode::Permanent, false);
    assert!(clean_report.removed.is_empty());
    assert_eq!(clean_report.failed.len(), 2);
    assert!(nested_git_dir.join("HEAD").exists());
    assert!(nested_sub.join(".git").exists());
}

#[test]
fn skips_home_app_directories_by_default() {
    let fake_home = tempdir().expect("create temp home dir");

    // Application directories directly under user's home dir must NOT be entered by default.
    for app_rel in [
        ".cursor/extensions/ext-a",
        ".vscode-server/bin/abc",
        ".antigravity/plugins/demo",
        ".nvm/versions/node/v22",
        "AppData/Roaming/some-tool",
    ] {
        let dir = fake_home.path().join(app_rel);
        fs::create_dir_all(dir.join("node_modules/pkg")).unwrap();
        fs::write(dir.join("package.json"), "{}").unwrap();
        fs::write(dir.join("node_modules/pkg/index.js"), vec![0u8; 1024]).unwrap();
    }

    // Normal user project under home dir MUST still be discovered.
    let normal_proj = fake_home.path().join("projects/my-app");
    fs::create_dir_all(normal_proj.join("target")).unwrap();
    fs::write(
        normal_proj.join("Cargo.toml"),
        "[package]\nname = \"my-app\"\n",
    )
    .unwrap();
    fs::write(normal_proj.join("target/out.bin"), vec![0u8; 2048]).unwrap();

    let report = scan(&ScanOptions {
        roots: vec![fake_home.path().to_path_buf()],
        home_dir: Some(fake_home.path().to_path_buf()),
        include_home_app_dirs: false,
        ..Default::default()
    });

    assert_eq!(
        report.entries.len(),
        1,
        "expected only normal project artifact, got: {:?}",
        report.entries.iter().map(|e| &e.path).collect::<Vec<_>>()
    );
    assert_eq!(report.entries[0].project_name, "my-app");
    assert_eq!(report.skipped_home_app_dirs, 5);

    // Explicit opt-in allows descending into home app directories if requested.
    let opt_in_report = scan(&ScanOptions {
        roots: vec![fake_home.path().to_path_buf()],
        home_dir: Some(fake_home.path().to_path_buf()),
        include_home_app_dirs: true,
        ..Default::default()
    });
    assert_eq!(opt_in_report.entries.len(), 6);
}

#[test]
fn detects_recent_source_beyond_depth_and_sample_limits() {
    use std::time::{Duration, SystemTime};

    let workspace = tempdir().expect("create temp workspace");
    let sixty_days_ago = SystemTime::now() - Duration::from_secs(60 * 86_400);

    // Project 1: deeply nested (depth > 4) fresh source file while root files are 60 days old.
    let deep_proj = workspace.path().join("deep-src-proj");
    fs::create_dir_all(deep_proj.join("target")).unwrap();
    fs::write(deep_proj.join("target/app.bin"), vec![0u8; 1024]).unwrap();
    let deep_cargo = deep_proj.join("Cargo.toml");
    fs::write(&deep_cargo, "[package]\nname = \"deep\"\n").unwrap();
    set_mtime(&deep_cargo, sixty_days_ago);

    let deep_file_dir = deep_proj.join("src/a/b/c/d/e/f");
    fs::create_dir_all(&deep_file_dir).unwrap();
    fs::write(deep_file_dir.join("recent.rs"), "pub fn hi() {}\n").unwrap();

    // Project 2: > 600 old source files plus one fresh file sorted at the end.
    let many_proj = workspace.path().join("many-src-proj");
    fs::create_dir_all(many_proj.join("target")).unwrap();
    fs::write(many_proj.join("target/app.bin"), vec![0u8; 1024]).unwrap();
    let many_cargo = many_proj.join("Cargo.toml");
    fs::write(&many_cargo, "[package]\nname = \"many\"\n").unwrap();
    set_mtime(&many_cargo, sixty_days_ago);

    let src_dir = many_proj.join("src");
    fs::create_dir_all(&src_dir).unwrap();
    for i in 0..650 {
        let p = src_dir.join(format!("a_old_{i:04}.rs"));
        fs::write(&p, "pub fn old() {}\n").unwrap();
        set_mtime(&p, sixty_days_ago);
    }
    fs::write(src_dir.join("zzz_recent.rs"), "pub fn fresh() {}\n").unwrap();

    // Neither project is older than 30 days because both have freshly modified source files!
    let stale_report = scan(&ScanOptions {
        roots: vec![workspace.path().to_path_buf()],
        older_than_days: Some(30),
        ..Default::default()
    });
    assert!(
        stale_report.entries.is_empty(),
        "projects with deep or >600-index recent source must NOT be reported as stale: {:?}",
        stale_report
            .entries
            .iter()
            .map(|e| (&e.project_name, e.age_days))
            .collect::<Vec<_>>()
    );
}

#[test]
fn treats_indeterminate_activity_as_recently_active() {
    let workspace = tempdir().expect("create temp workspace");

    // Python venv with pyvenv.cfg inside, but NO source files in project_root and NO git repo.
    // Activity time cannot be determined from source/git -> must default to recently active (0d).
    let py_proj = workspace.path().join("indeterminate-py");
    fs::create_dir_all(py_proj.join(".venv")).unwrap();
    fs::write(py_proj.join(".venv/pyvenv.cfg"), "home = /usr/bin\n").unwrap();
    fs::write(py_proj.join(".venv/pkg.bin"), vec![0u8; 1024]).unwrap();

    let all_report = scan(&ScanOptions {
        roots: vec![workspace.path().to_path_buf()],
        ..Default::default()
    });
    assert_eq!(all_report.entries.len(), 1);
    assert_eq!(all_report.entries[0].age_days, 0);

    let stale_report = scan(&ScanOptions {
        roots: vec![workspace.path().to_path_buf()],
        older_than_days: Some(1),
        ..Default::default()
    });
    assert!(stale_report.entries.is_empty());
}

fn set_mtime(path: &Path, time: std::time::SystemTime) {
    let file = fs::OpenOptions::new().write(true).open(path).unwrap();
    file.set_modified(time).unwrap();
}

#[test]
fn source_activity_only_skips_marker_verified_artifacts() {
    use std::time::{Duration, SystemTime};

    let workspace = tempdir().expect("create temp workspace");
    let sixty_days_ago = SystemTime::now() - Duration::from_secs(60 * 86_400);

    // 1. Rust project whose fresh edit is inside `src/bin/` (NO .NET marker in `src/`!)
    let bin_proj = workspace.path().join("rust-with-src-bin");
    fs::create_dir_all(bin_proj.join("target")).unwrap();
    fs::create_dir_all(bin_proj.join("src/bin")).unwrap();
    let p1_cargo = bin_proj.join("Cargo.toml");
    let p1_main = bin_proj.join("src/main.rs");
    let p1_art = bin_proj.join("target/out.bin");
    fs::write(&p1_cargo, "[package]\nname = \"bin-proj\"\n").unwrap();
    fs::write(&p1_main, "fn main() {}\n").unwrap();
    fs::write(&p1_art, vec![0u8; 1024]).unwrap();
    set_mtime(&p1_cargo, sixty_days_ago);
    set_mtime(&p1_main, sixty_days_ago);
    set_mtime(&p1_art, sixty_days_ago);
    // Fresh source file inside `src/bin/`
    fs::write(
        bin_proj.join("src/bin/tool.rs"),
        "fn main() { println!(\"fresh\"); }\n",
    )
    .unwrap();

    // 2. Rust project whose fresh edit is inside an UNMARKED `scripts/build/` directory
    let build_proj = workspace.path().join("rust-with-unmarked-build");
    fs::create_dir_all(build_proj.join("target")).unwrap();
    fs::create_dir_all(build_proj.join("scripts/build")).unwrap();
    let p2_cargo = build_proj.join("Cargo.toml");
    let p2_art = build_proj.join("target/out.bin");
    fs::write(&p2_cargo, "[package]\nname = \"build-proj\"\n").unwrap();
    fs::write(&p2_art, vec![0u8; 1024]).unwrap();
    set_mtime(&p2_cargo, sixty_days_ago);
    set_mtime(&p2_art, sixty_days_ago);
    // Fresh file inside unmarked `scripts/build/` (no Gradle/CMake/package.json marker in `scripts/`)
    fs::write(build_proj.join("scripts/build/gen.rs"), "pub fn gen() {}\n").unwrap();

    // 3. Control: Rust project with old sources and ONLY a fresh file inside verified `target/`
    let stale_proj = workspace.path().join("rust-stale-only-target-fresh");
    fs::create_dir_all(stale_proj.join("target")).unwrap();
    fs::create_dir_all(stale_proj.join("src")).unwrap();
    let p3_cargo = stale_proj.join("Cargo.toml");
    let p3_main = stale_proj.join("src/main.rs");
    fs::write(&p3_cargo, "[package]\nname = \"stale-proj\"\n").unwrap();
    fs::write(&p3_main, "fn main() {}\n").unwrap();
    set_mtime(&p3_cargo, sixty_days_ago);
    set_mtime(&p3_main, sixty_days_ago);
    // Verified artifact directory `target/` has fresh file — MUST be ignored when computing age!
    fs::write(stale_proj.join("target/fresh.bin"), vec![0u8; 1024]).unwrap();

    let stale_report = scan(&ScanOptions {
        roots: vec![workspace.path().to_path_buf()],
        older_than_days: Some(30),
        ..Default::default()
    });

    let stale_names: Vec<&str> = stale_report
        .entries
        .iter()
        .map(|e| e.project_name.as_str())
        .collect();
    assert_eq!(
        stale_names,
        vec!["rust-stale-only-target-fresh"],
        "projects with fresh files in src/bin/ or unmarked build/ must NOT be marked stale"
    );
}

#[test]
fn node_modules_without_lockfile_is_caution_and_workspace_inherits_root_lockfile() {
    let workspace = tempdir().expect("create temp workspace");

    // 1. Standalone Node project WITHOUT any lockfile -> Caution
    let no_lock = workspace.path().join("no-lock-app");
    fs::create_dir_all(no_lock.join("node_modules/pkg")).unwrap();
    fs::write(no_lock.join("package.json"), "{\"name\":\"no-lock\"}").unwrap();
    fs::write(no_lock.join("node_modules/pkg/index.js"), vec![0u8; 1024]).unwrap();

    // 2. Standalone Node project WITH its own lockfile -> Safe
    let with_lock = workspace.path().join("locked-app");
    fs::create_dir_all(with_lock.join("node_modules/pkg")).unwrap();
    fs::write(with_lock.join("package.json"), "{\"name\":\"locked\"}").unwrap();
    fs::write(with_lock.join("package-lock.json"), "{}").unwrap();
    fs::write(with_lock.join("node_modules/pkg/index.js"), vec![0u8; 1024]).unwrap();

    // 3. Monorepo workspace sub-package (no local lockfile, inherits root pnpm-lock.yaml) -> Safe
    let mono_pnpm = workspace.path().join("mono-pnpm");
    let sub_web = mono_pnpm.join("packages/web");
    fs::create_dir_all(sub_web.join("node_modules/pkg")).unwrap();
    fs::write(mono_pnpm.join("package.json"), "{\"private\":true}").unwrap();
    fs::write(
        mono_pnpm.join("pnpm-workspace.yaml"),
        "packages:\n  - 'packages/*'\n",
    )
    .unwrap();
    fs::write(mono_pnpm.join("pnpm-lock.yaml"), "lockfileVersion: '9.0'\n").unwrap();
    fs::write(sub_web.join("package.json"), "{\"name\":\"web\"}").unwrap();
    fs::write(sub_web.join("node_modules/pkg/index.js"), vec![0u8; 1024]).unwrap();

    // 4. Monorepo workspace sub-package (inherits root yarn.lock via root package.json) -> Safe
    let mono_yarn = workspace.path().join("mono-yarn");
    let sub_admin = mono_yarn.join("apps/admin");
    fs::create_dir_all(sub_admin.join("node_modules/pkg")).unwrap();
    fs::write(
        mono_yarn.join("package.json"),
        "{\"private\":true,\"workspaces\":[\"apps/*\"]}",
    )
    .unwrap();
    fs::write(mono_yarn.join("yarn.lock"), "# yarn lockfile v1\n").unwrap();
    fs::write(sub_admin.join("package.json"), "{\"name\":\"admin\"}").unwrap();
    fs::write(sub_admin.join("node_modules/pkg/index.js"), vec![0u8; 1024]).unwrap();

    let report = scan(&ScanOptions {
        roots: vec![workspace.path().to_path_buf()],
        ..Default::default()
    });

    assert_eq!(report.entries.len(), 4);
    let risk_for = |name: &str| {
        report
            .entries
            .iter()
            .find(|e| e.project_name == name)
            .unwrap_or_else(|| panic!("missing entry for {name}"))
            .risk
    };

    assert_eq!(
        risk_for("no-lock-app"),
        RiskLevel::Caution,
        "node_modules without lockfile must be marked Caution"
    );
    assert_eq!(risk_for("locked-app"), RiskLevel::Safe);
    assert_eq!(
        risk_for("web"),
        RiskLevel::Safe,
        "workspace sub-package should inherit root pnpm-lock.yaml"
    );
    assert_eq!(
        risk_for("admin"),
        RiskLevel::Safe,
        "workspace sub-package should inherit root yarn.lock"
    );
}

#[test]
fn trash_mode_moves_temp_artifact_to_recycle_bin() {
    let workspace = tempdir().expect("create temp workspace");
    let proj = workspace.path().join("trash-test-rust");
    let target = proj.join("target");
    fs::create_dir_all(&target).unwrap();
    fs::write(
        proj.join("Cargo.toml"),
        "[package]\nname = \"trash-test\"\n",
    )
    .unwrap();
    fs::write(target.join("artifact.bin"), vec![42u8; 4096]).unwrap();

    let report = scan(&ScanOptions {
        roots: vec![workspace.path().to_path_buf()],
        ..Default::default()
    });
    assert_eq!(report.entries.len(), 1);

    let clean_report = clean_entries(&report.entries, DeleteMode::Trash, false);
    assert!(
        clean_report.failed.is_empty(),
        "trash mode should succeed on temp directory, errors: {:?}",
        clean_report.failed
    );
    assert_eq!(clean_report.removed.len(), 1);
    assert_eq!(clean_report.moved_to_trash_bytes, 4096);
    assert_eq!(clean_report.freed_bytes, 0);
    assert!(
        !target.exists(),
        "target directory should have been moved out"
    );

    #[cfg(target_os = "windows")]
    {
        let expected = fs::canonicalize(&proj)
            .unwrap_or_else(|_| proj.clone())
            .join("target");
        let norm = |p: &Path| {
            let s = p.to_string_lossy();
            s.strip_prefix(r"\\?\").unwrap_or(&s).to_ascii_lowercase()
        };
        let expected_norm = norm(&expected);

        let items = trash::os_limited::list().expect("list Windows Recycle Bin");
        let matched: Vec<_> = items
            .into_iter()
            .filter(|item| norm(&item.original_path()) == expected_norm)
            .collect();
        assert!(
            !matched.is_empty(),
            "moved temp target should appear in Windows Recycle Bin (expected {expected_norm})"
        );

        // Clean up only the temporary item created by this test so we don't pollute Recycle Bin.
        let _ = trash::os_limited::purge_all(matched);
    }

    #[cfg(target_os = "linux")]
    {
        let expected = fs::canonicalize(&proj)
            .unwrap_or_else(|_| proj.clone())
            .join("target");
        if let Ok(items) = trash::os_limited::list() {
            let matched: Vec<_> = items
                .into_iter()
                .filter(|item| item.original_path() == expected)
                .collect();
            if !matched.is_empty() {
                let _ = trash::os_limited::purge_all(matched);
            }
        }
    }
}

#[test]
fn protected_list_blocks_scan_cli_clean_and_pre_delete_validation() {
    let workspace = tempdir().expect("create temp workspace");
    let data_dir = tempdir().expect("create isolated temp data dir");

    let keep_proj = workspace.path().join("keep-me");
    let keep_target = keep_proj.join("target");
    fs::create_dir_all(&keep_target).unwrap();
    fs::write(
        keep_proj.join("Cargo.toml"),
        "[package]\nname = \"keep-me\"\n",
    )
    .unwrap();
    fs::write(keep_target.join("keep.bin"), vec![1u8; 4096]).unwrap();

    let clean_proj = workspace.path().join("clean-me");
    let clean_target = clean_proj.join("target");
    fs::create_dir_all(&clean_target).unwrap();
    fs::write(
        clean_proj.join("Cargo.toml"),
        "[package]\nname = \"clean-me\"\n",
    )
    .unwrap();
    fs::write(clean_target.join("clean.bin"), vec![2u8; 2048]).unwrap();

    // Persist `keep-me` in isolated protected.json
    let mut protected = ProtectedList::default();
    assert!(protected.add(keep_proj.clone()));
    let protected_file = data_dir.path().join("protected.json");
    protected.save_to(&protected_file).unwrap();

    // 1. Scan must skip `keep-me/target` and report only `clean-me/target`.
    let loaded = ProtectedList::load_from(&protected_file).unwrap();
    let scan_report = scan(&ScanOptions {
        roots: vec![workspace.path().to_path_buf()],
        protected_list: Some(loaded.clone()),
        ..Default::default()
    });
    assert_eq!(scan_report.entries.len(), 1);
    assert_eq!(scan_report.entries[0].project_name, "clean-me");
    assert_eq!(scan_report.skipped_protected, 1);
    assert!(
        scan_report
            .skipped_items
            .iter()
            .any(|item| item.path == keep_target && item.reason.contains("protected")),
        "expected skipped reason for protected project, got: {:?}",
        scan_report.skipped_items
    );

    // 2. Pre-delete re-validation must refuse deleting a crafted entry for `keep-me/target`.
    let crafted_keep = ArtifactEntry {
        path: keep_target.clone(),
        project_root: keep_proj.clone(),
        project_name: "keep-me".to_string(),
        artifact_name: "target".to_string(),
        ecosystem: Ecosystem::Rust,
        risk: RiskLevel::Safe,
        description: "Cargo build artifacts".to_string(),
        size_bytes: 4096,
        file_count: 1,
        age_days: 0,
    };
    assert!(validate_before_delete_with_protected(&crafted_keep, &loaded).is_err());
    let blocked =
        clean_entries_with_protected(&[crafted_keep], DeleteMode::Permanent, false, &loaded);
    assert!(blocked.removed.is_empty());
    assert_eq!(blocked.failed.len(), 1);
    assert!(keep_target.join("keep.bin").exists());

    // 3. CLI `devsweep clean --yes --permanent` with DEVSWEEP_DATA_DIR must obey protected.json
    //    AND write the clean operation into isolated history.json.
    let bin = env!("CARGO_BIN_EXE_devsweep");
    let output = Command::new(bin)
        .env("DEVSWEEP_DATA_DIR", data_dir.path())
        .args(["clean", "--yes", "--permanent"])
        .arg(workspace.path())
        .output()
        .expect("run devsweep clean");
    assert!(
        output.status.success(),
        "devsweep clean failed: {}",
        String::from_utf8_lossy(&output.stderr)
    );

    // Protected project untouched; unprotected project cleaned
    assert!(keep_target.join("keep.bin").exists());
    assert!(!clean_target.exists());

    // Clean history persisted with timestamp, path, size, and result
    let history = CleanHistory::load_from(&data_dir.path().join("history.json")).unwrap();
    assert_eq!(history.records.len(), 1);
    assert_eq!(history.records[0].path, clean_target);
    assert_eq!(history.records[0].size_bytes, 2048);
    assert!(history.records[0].success);
    assert!(!history.records[0].timestamp_display.is_empty());
    assert!(!history.records[0].result.is_empty());
}

#[test]
fn streaming_scan_stops_promptly_when_cancelled() {
    let workspace = tempdir().expect("create temp workspace");
    let proj = workspace.path().join("cancel-rust");
    fs::create_dir_all(proj.join("target")).unwrap();
    fs::write(proj.join("Cargo.toml"), "[package]\nname=\"cancel\"").unwrap();
    fs::write(proj.join("target/a.bin"), vec![0u8; 512]).unwrap();

    let (tx, _rx) = mpsc::channel();
    let cancel = AtomicBool::new(true);
    let summary = scan_streaming(
        &ScanOptions {
            roots: vec![workspace.path().to_path_buf()],
            ..Default::default()
        },
        &tx,
        &cancel,
    );
    assert!(summary.cancelled);
}

#[test]
fn cli_scan_and_clean_fail_with_nonzero_exit_when_protected_json_is_corrupt() {
    let workspace = tempdir().expect("create temp workspace");
    let data_dir = tempdir().expect("create isolated temp data dir");

    let proj = workspace.path().join("demo-rust");
    let target = proj.join("target");
    fs::create_dir_all(&target).unwrap();
    fs::write(proj.join("Cargo.toml"), "[package]\nname = \"demo\"\n").unwrap();
    fs::write(target.join("a.bin"), vec![1u8; 1024]).unwrap();

    // Corrupt protected.json
    let protected_file = data_dir.path().join("protected.json");
    fs::write(&protected_file, "{ invalid json !!!").unwrap();

    let bin = env!("CARGO_BIN_EXE_devsweep");

    // 1. `devsweep scan` must fail with non-zero exit code and explain the error.
    let scan_out = Command::new(bin)
        .env("DEVSWEEP_DATA_DIR", data_dir.path())
        .arg("scan")
        .arg(workspace.path())
        .output()
        .expect("run devsweep scan");
    assert!(
        !scan_out.status.success(),
        "devsweep scan must exit non-zero when protected.json is corrupt"
    );
    let scan_err = String::from_utf8_lossy(&scan_out.stderr);
    assert!(
        scan_err.to_ascii_lowercase().contains("protected"),
        "expected clear protected-list error on stderr, got: {scan_err}"
    );

    // 2. `devsweep clean --dry-run` must also fail with non-zero exit code.
    let dry_out = Command::new(bin)
        .env("DEVSWEEP_DATA_DIR", data_dir.path())
        .args(["clean", "--dry-run"])
        .arg(workspace.path())
        .output()
        .expect("run devsweep clean --dry-run");
    assert!(
        !dry_out.status.success(),
        "devsweep clean --dry-run must exit non-zero when protected.json is corrupt"
    );

    // 3. `devsweep clean --yes --permanent` must fail non-zero and leave files untouched.
    let clean_out = Command::new(bin)
        .env("DEVSWEEP_DATA_DIR", data_dir.path())
        .args(["clean", "--yes", "--permanent"])
        .arg(workspace.path())
        .output()
        .expect("run devsweep clean");
    assert!(
        !clean_out.status.success(),
        "devsweep clean must exit non-zero when protected.json is corrupt"
    );
    assert!(target.join("a.bin").exists());
}

#[test]
fn persisted_timestamps_display_in_local_timezone_without_utc_suffix() {
    let dir = tempdir().unwrap();

    let mut protected = ProtectedList::default();
    protected.add(dir.path().join("proj-a"));
    let added_display = &protected.entries[0].added_at_display;
    assert!(
        !added_display.ends_with("UTC"),
        "protected timestamp should display in local timezone, got: {added_display}"
    );
    assert_eq!(
        added_display.len(),
        19,
        "expected 'YYYY-MM-DD HH:MM:SS' format, got: {added_display}"
    );

    let mut history = CleanHistory::default();
    history.push(
        dir.path().join("proj-a/target"),
        1024,
        "trash",
        true,
        "已移入回收站".to_string(),
    );
    let hist_display = &history.records[0].timestamp_display;
    assert!(
        !hist_display.ends_with("UTC"),
        "history timestamp should display in local timezone, got: {hist_display}"
    );
    assert_eq!(
        hist_display.len(),
        19,
        "expected 'YYYY-MM-DD HH:MM:SS' format, got: {hist_display}"
    );
}

#[test]
fn add_or_remove_protected_reloads_from_disk_and_never_overwrites_corrupt_file() {
    let dir = tempdir().unwrap();
    let store = dir.path().join("protected.json");

    // Case 1: Corrupt file must fail on add/remove and remain completely untouched on disk.
    let corrupt_content = "{ corrupt protected json";
    fs::write(&store, corrupt_content).unwrap();

    let mut stale_mem = ProtectedList::default();
    let proj_a = dir.path().join("proj-a");
    fs::create_dir(&proj_a).unwrap();

    assert!(
        stale_mem.add_and_save_at(&store, proj_a.clone()).is_err(),
        "add_and_save_at must fail when protected.json on disk is corrupt"
    );
    assert_eq!(
        fs::read_to_string(&store).unwrap(),
        corrupt_content,
        "corrupt protected.json must NOT be overwritten on add"
    );

    stale_mem.add(proj_a.clone());
    assert!(
        stale_mem.remove_and_save_at(&store, &proj_a).is_err(),
        "remove_and_save_at must fail when protected.json on disk is corrupt"
    );
    assert_eq!(
        fs::read_to_string(&store).unwrap(),
        corrupt_content,
        "corrupt protected.json must NOT be overwritten on remove"
    );

    // Case 2: Valid file modified externally must be reloaded before adding/removing so external
    // entries are preserved rather than clobbered by stale in-memory state.
    let proj_b = dir.path().join("proj-b");
    let proj_c = dir.path().join("proj-c");
    fs::create_dir(&proj_b).unwrap();
    fs::create_dir(&proj_c).unwrap();

    let mut initial = ProtectedList::default();
    initial.add(proj_a.clone());
    initial.save_to(&store).unwrap();

    // Window 1 has a stale in-memory copy containing only [proj_a].
    let mut window1_mem = ProtectedList::load_from(&store).unwrap();

    // External writer (e.g. Window 2) adds proj_b to disk.
    let mut window2_mem = ProtectedList::load_from(&store).unwrap();
    window2_mem.add(proj_b.clone());
    window2_mem.save_to(&store).unwrap();

    // Window 1 adds proj_c -> must reload from disk first so proj_b is NOT lost!
    assert!(window1_mem.add_and_save_at(&store, proj_c.clone()).unwrap());
    let reloaded = ProtectedList::load_from(&store).unwrap();
    assert!(reloaded.is_protected(&proj_a));
    assert!(
        reloaded.is_protected(&proj_b),
        "external entry proj_b must not be lost when another caller adds proj_c"
    );
    assert!(reloaded.is_protected(&proj_c));

    // Similarly, removing proj_a using a stale in-memory copy must preserve proj_b and proj_c.
    let mut stale_for_remove = ProtectedList::default();
    stale_for_remove.add(proj_a.clone());
    assert!(stale_for_remove
        .remove_and_save_at(&store, &proj_a)
        .unwrap());
    let reloaded2 = ProtectedList::load_from(&store).unwrap();
    assert!(!reloaded2.is_protected(&proj_a));
    assert!(
        reloaded2.is_protected(&proj_b),
        "external entry proj_b must not be lost on remove"
    );
    assert!(
        reloaded2.is_protected(&proj_c),
        "external entry proj_c must not be lost on remove"
    );
}

fn create_dir_link(target: &Path, link: &Path) -> bool {
    #[cfg(unix)]
    {
        std::os::unix::fs::symlink(target, link).is_ok()
    }
    #[cfg(windows)]
    {
        // Try standard directory symlink first; if unprivileged Windows refuses it,
        // create an NTFS directory junction via `cmd /C mklink /J` (requires no admin rights!).
        if std::os::windows::fs::symlink_dir(target, link).is_ok() {
            return true;
        }
        Command::new("cmd")
            .args([
                "/C",
                "mklink",
                "/J",
                &link.to_string_lossy(),
                &target.to_string_lossy(),
            ])
            .output()
            .map(|o| o.status.success())
            .unwrap_or(false)
    }
}
