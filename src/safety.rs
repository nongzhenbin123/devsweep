use anyhow::{bail, Context, Result};
use std::fs;
use std::path::{Path, PathBuf};
use std::process::Command;
use std::time::{Duration, SystemTime, UNIX_EPOCH};

/// Returns `true` if `path` is a symlink or (on Windows) an NTFS reparse point / junction.
///
/// Uses `symlink_metadata` so the link itself is inspected without following it.
pub fn is_symlink_or_junction(path: &Path) -> bool {
    let Ok(meta) = fs::symlink_metadata(path) else {
        return false;
    };

    if meta.file_type().is_symlink() {
        return true;
    }

    #[cfg(windows)]
    {
        use std::os::windows::fs::MetadataExt;
        const FILE_ATTRIBUTE_REPARSE_POINT: u32 = 0x0400;
        if (meta.file_attributes() & FILE_ATTRIBUTE_REPARSE_POINT) != 0 {
            return true;
        }
    }

    false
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

fn same_path(a: &Path, b: &Path) -> bool {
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

        // Untracked file should not trigger tracked detection.
        assert!(!has_git_tracked_files(&build_dir).unwrap());

        let add = Command::new("git")
            .arg("-C")
            .arg(dir.path())
            .args(["add", "build/handwritten.txt"])
            .output()
            .unwrap();
        assert!(add.status.success());

        // Staged / tracked file must now be detected.
        assert!(has_git_tracked_files(&build_dir).unwrap());
    }
}
