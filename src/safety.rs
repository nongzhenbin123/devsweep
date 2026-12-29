use anyhow::{bail, Context, Result};
use std::fs;
use std::path::{Component, Path, PathBuf};
use std::process::Command;
use std::time::{Duration, SystemTime, UNIX_EPOCH};
use walkdir::WalkDir;

/// Well-known application, IDE, runtime, and cache directories directly under a user's
/// home directory that should NOT be traversed by default to avoid touching installed tools.
const HOME_APP_DIR_NAMES: &[&str] = &[
    // Editors, IDEs & AI coding tools
    ".cursor",
    ".vscode",
    ".vscode-server",
    ".vscode-insiders",
    ".antigravity",
    ".windsurf",
    ".claude",
    ".codex",
    ".gemini",
    ".agents",
    ".copilot",
    ".trae",
    ".zed",
    ".idea",
    // Language runtimes, version managers & global package caches
    ".nvm",
    ".fnm",
    ".volta",
    ".nodenv",
    ".pyenv",
    ".rbenv",
    ".sdkman",
    ".rustup",
    ".cargo",
    ".npm",
    ".pnpm-store",
    ".yarn",
    ".bun",
    ".deno",
    ".conda",
    ".mamba",
    ".gradle",
    ".m2",
    ".nuget",
    ".dotnet",
    ".composer",
    ".pub-cache",
    ".gem",
    ".nix-profile",
    ".asdf",
    ".mise",
    "scoop",
    // OS / system application data & caches
    "appdata",
    "application data",
    "local settings",
    "library",
    ".local",
    ".config",
    ".cache",
    ".docker",
    ".ollama",
    ".lmstudio",
    ".kube",
    ".ssh",
    ".gnupg",
    "onedrive",
];

/// Returns `true` if `path` is a symlink or (on Windows) an NTFS reparse point / junction.
///
/// Uses `symlink_metadata` so the link itself is inspected without following it.
pub fn is_symlink_or_junction(path: &Path) -> bool {
    let Ok(meta) = fs::symlink_metadata(path) else {
        return false;
    };

    #[cfg(windows)]
    {
        use std::os::windows::fs::MetadataExt;
        const FILE_ATTRIBUTE_REPARSE_POINT: u32 = 0x0400;
        meta.file_type().is_symlink()
            || (meta.file_attributes() & FILE_ATTRIBUTE_REPARSE_POINT) != 0
    }

    #[cfg(not(windows))]
    {
        meta.file_type().is_symlink()
    }
}

/// Detects the current user's home directory from environment variables.
pub fn detect_home_dir() -> Option<PathBuf> {
    #[cfg(windows)]
    let candidates = ["USERPROFILE", "HOME"];
    #[cfg(not(windows))]
    let candidates = ["HOME", "USERPROFILE"];

    for var in candidates {
        if let Some(val) = std::env::var_os(var) {
            if !val.is_empty() {
                return Some(PathBuf::from(val));
            }
        }
    }
    None
}

/// Returns `true` if `dir_name` is a well-known user-home application directory name.
pub fn is_home_app_dir_name(dir_name: &str) -> bool {
    let lower = dir_name.to_ascii_lowercase();
    HOME_APP_DIR_NAMES.contains(&lower.as_str())
}

/// Returns `true` if `path` is a well-known application directory directly under `home_dir`
/// (e.g. `~/.cursor`, `~/.vscode-server`, `~/.antigravity`, `~/.nvm`, `~/AppData`).
pub fn is_home_app_dir(path: &Path, home_dir: &Path) -> bool {
    let Some(rel) = relative_to(path, home_dir) else {
        return false;
    };

    let mut comps = rel.components();
    let Some(Component::Normal(first)) = comps.next() else {
        return false;
    };

    // Only match direct children of `home_dir` so explicitly scanning a subdirectory
    // like `%USERPROFILE%\AppData\Local\Temp\...` is not blocked as a root.
    comps.next().is_none() && first.to_str().is_some_and(is_home_app_dir_name)
}

fn relative_to(path: &Path, base: &Path) -> Option<PathBuf> {
    if let Ok(rel) = path.strip_prefix(base) {
        return Some(rel.to_path_buf());
    }
    let canon_base = fs::canonicalize(base).ok()?;
    let canon_path = fs::canonicalize(path).ok()?;
    canon_path.strip_prefix(&canon_base).ok().map(PathBuf::from)
}

/// Walks up from `start` to find the nearest enclosing Git repository root (containing `.git`).
pub fn find_git_repo_root(start: &Path) -> Option<PathBuf> {
    let mut current = if start.is_file() {
        start.parent()?
    } else {
        start
    };

    loop {
        if current.join(".git").exists() {
            return Some(current.to_path_buf());
        }
        current = current.parent()?;
    }
}

/// Searches `dir` recursively at any depth for a nested `.git` directory or file
/// (such as an embedded repository, submodule, or git worktree).
///
/// Never follows symlinks or Windows junctions. Fails closed (returns `Err`) if any
/// subdirectory cannot be read so nested Git metadata is never silently missed.
pub fn find_nested_git_metadata(dir: &Path) -> Result<Option<PathBuf>> {
    let mut it = WalkDir::new(dir).follow_links(false).into_iter();
    while let Some(next) = it.next() {
        let entry = next.with_context(|| {
            format!(
                "failed to inspect '{}' for nested .git metadata",
                dir.display()
            )
        })?;

        if entry.depth() == 0 {
            continue;
        }

        if entry.file_name() == ".git" {
            return Ok(Some(entry.path().to_path_buf()));
        }

        if is_symlink_or_junction(entry.path()) {
            if entry.file_type().is_dir() {
                it.skip_current_dir();
            }
            continue;
        }
    }

    Ok(None)
}

/// Returns `Ok(true)` if `dir` contains any Git-tracked files.
///
/// If `dir` is not inside a Git repository, returns `Ok(false)` without spawning `git`.
/// If `dir` is inside a Git repository and `git` fails to execute, returns an `Err` so
/// callers can fail-closed and avoid risking tracked files.
pub fn has_git_tracked_files(dir: &Path) -> Result<bool> {
    let Some(repo_root) = find_git_repo_root(dir) else {
        return Ok(false);
    };

    // Never allow deleting the repository root itself.
    if same_path(&repo_root, dir) {
        return Ok(true);
    }

    let rel_path = dir
        .strip_prefix(&repo_root)
        .map(PathBuf::from)
        .or_else(|_| {
            let canon_root = fs::canonicalize(&repo_root)?;
            let canon_dir = fs::canonicalize(dir)?;
            canon_dir
                .strip_prefix(&canon_root)
                .map(PathBuf::from)
                .map_err(std::io::Error::other)
        })
        .with_context(|| {
            format!(
                "failed to resolve path '{}' relative to git root '{}'",
                dir.display(),
                repo_root.display()
            )
        })?;

    let output = Command::new("git")
        .arg("-C")
        .arg(&repo_root)
        .arg("ls-files")
        .arg("-z")
        .arg("--")
        .arg(&rel_path)
        .output()
        .context("failed to run 'git ls-files' to verify tracked files")?;

    if !output.status.success() {
        let stderr = String::from_utf8_lossy(&output.stderr);
        bail!("git ls-files failed: {}", stderr.trim());
    }

    Ok(!output.stdout.is_empty())
}

/// Returns the timestamp of the most recent Git commit affecting `project_root`, if any.
pub fn latest_git_commit_time(project_root: &Path) -> Option<SystemTime> {
    let repo_root = find_git_repo_root(project_root)?;

    let mut cmd = Command::new("git");
    cmd.arg("-C")
        .arg(&repo_root)
        .arg("log")
        .arg("-1")
        .arg("--format=%ct");

    if let Ok(rel) = project_root.strip_prefix(&repo_root) {
        if !rel.as_os_str().is_empty() {
            cmd.arg("--").arg(rel);
        }
    }

    let output = cmd.output().ok()?;
    if !output.status.success() {
        return None;
    }

    let raw = String::from_utf8_lossy(&output.stdout);
    let secs: u64 = raw.trim().parse().ok()?;
    Some(UNIX_EPOCH + Duration::from_secs(secs))
}

pub(crate) fn same_path(a: &Path, b: &Path) -> bool {
    if a == b {
        return true;
    }
    match (fs::canonicalize(a), fs::canonicalize(b)) {
        (Ok(ca), Ok(cb)) => ca == cb,
        _ => false,
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use tempfile::tempdir;

    #[test]
    fn non_git_directory_reports_no_tracked_files() {
        let dir = tempdir().unwrap();
        let target = dir.path().join("target");
        fs::create_dir(&target).unwrap();
        fs::write(target.join("a.bin"), b"data").unwrap();

        assert!(!has_git_tracked_files(&target).unwrap());
    }

    #[test]
    fn detects_git_tracked_files_inside_directory() {
        let dir = tempdir().unwrap();
        let init = Command::new("git")
            .arg("-C")
            .arg(dir.path())
            .arg("init")
            .output();
        let Ok(init_out) = init else {
            return; // skip if git is unavailable
        };
        if !init_out.status.success() {
            return;
        }

        let build_dir = dir.path().join("build");
        fs::create_dir(&build_dir).unwrap();
        let tracked = build_dir.join("handwritten.txt");
        fs::write(&tracked, "do not delete").unwrap();

        assert!(!has_git_tracked_files(&build_dir).unwrap());

        let add = Command::new("git")
            .arg("-C")
            .arg(dir.path())
            .args(["add", "build/handwritten.txt"])
            .output()
            .unwrap();
        assert!(add.status.success());

        assert!(has_git_tracked_files(&build_dir).unwrap());
    }

    #[test]
    fn finds_nested_git_dir_and_file() {
        let dir = tempdir().unwrap();
        let deep_a = dir.path().join("a/b/c/.git");
        fs::create_dir_all(&deep_a).unwrap();
        assert_eq!(find_nested_git_metadata(dir.path()).unwrap(), Some(deep_a));

        let dir2 = tempdir().unwrap();
        let deep_b = dir2.path().join("x/y");
        fs::create_dir_all(&deep_b).unwrap();
        let git_file = deep_b.join(".git");
        fs::write(&git_file, "gitdir: ../../.git/modules/y\n").unwrap();
        assert_eq!(
            find_nested_git_metadata(dir2.path()).unwrap(),
            Some(git_file)
        );
    }

    #[test]
    fn matches_home_app_directories_only_under_home() {
        let home = tempdir().unwrap();
        let cursor = home.path().join(".cursor");
        let appdata = home.path().join("AppData");
        let appdata_sub = home.path().join("AppData/Local/Temp");
        let proj_appdata = home.path().join("projects/demo/AppData");
        fs::create_dir_all(&cursor).unwrap();
        fs::create_dir_all(&appdata_sub).unwrap();
        fs::create_dir_all(&proj_appdata).unwrap();

        assert!(is_home_app_dir(&cursor, home.path()));
        assert!(is_home_app_dir(&appdata, home.path()));
        assert!(!is_home_app_dir(&appdata_sub, home.path()));
        assert!(!is_home_app_dir(&proj_appdata, home.path()));
    }
}
