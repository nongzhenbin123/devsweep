use devsweep::cleaner::{clean_entries, validate_before_delete, DeleteMode};
use devsweep::rules::{Ecosystem, RiskLevel};
use devsweep::scanner::{scan, scan_streaming, ArtifactEntry, ScanEvent, ScanOptions};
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

    // 2. Valid Node project (node_modules + sibling package.json, plus caution dist/)
    let node_dir = workspace.path().join("web-app");
    fs::create_dir_all(node_dir.join("node_modules/left-pad")).unwrap();
    fs::create_dir_all(node_dir.join("dist")).unwrap();
    fs::write(node_dir.join("package.json"), "{\"name\":\"web-app\"}").unwrap();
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
            ScanEvent::Progress { .. } => {}
        }
    }
    handle.join().unwrap();

    assert_eq!(found, 1);
    assert!(saw_finished);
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
