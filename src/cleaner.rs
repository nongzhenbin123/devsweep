use crate::scanner::ArtifactEntry;
use anyhow::{bail, Result};
use serde::Serialize;
use std::fs;
use std::path::{Path, PathBuf};

/// How matched artifact directories should be removed.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
#[serde(rename_all = "lowercase")]
pub enum DeleteMode {
    /// Move directories to the OS Trash / Recycle Bin (default, safest).
    Trash,
    /// Permanently delete directories using `remove_dir_all`.
    Permanent,
}

impl DeleteMode {
    pub fn label(self) -> &'static str {
        match self {
            DeleteMode::Trash => "Trash (Recycle Bin)",
            DeleteMode::Permanent => "Permanent Delete",
        }
    }
}

#[derive(Debug, Clone, Serialize)]
pub struct CleanFailure {
    pub path: PathBuf,
    pub error: String,
}

#[derive(Debug, Clone, Serialize)]
pub struct CleanReport {
    pub removed: Vec<PathBuf>,
    pub failed: Vec<CleanFailure>,
    pub freed_bytes: u64,
    pub dry_run: bool,
    pub mode: DeleteMode,
}

/// Performs safety checks before removing any directory.
pub fn validate_safe_target(path: &Path) -> Result<()> {
    if !path.exists() {
        bail!("path no longer exists");
    }
    if !path.is_dir() {
        bail!("path is not a directory");
    }
    if path.parent().is_none() {
        bail!("refusing to delete a filesystem root");
    }
    Ok(())
}

/// Removes the given artifact entries using the requested deletion mode.
pub fn clean_entries(entries: &[ArtifactEntry], mode: DeleteMode, dry_run: bool) -> CleanReport {
    let mut removed = Vec::new();
    let mut failed = Vec::new();
    let mut freed_bytes: u64 = 0;

    for entry in entries {
        if dry_run {
            removed.push(entry.path.clone());
            freed_bytes = freed_bytes.saturating_add(entry.size_bytes);
            continue;
        }

        if let Err(err) = validate_safe_target(&entry.path) {
            failed.push(CleanFailure {
                path: entry.path.clone(),
                error: err.to_string(),
            });
            continue;
        }

        let res = match mode {
            DeleteMode::Trash => trash::delete(&entry.path).map_err(|e| anyhow::anyhow!(e)),
            DeleteMode::Permanent => fs::remove_dir_all(&entry.path).map_err(Into::into),
        };

        match res {
            Ok(()) => {
                removed.push(entry.path.clone());
                freed_bytes = freed_bytes.saturating_add(entry.size_bytes);
            }
            Err(err) => {
                failed.push(CleanFailure {
                    path: entry.path.clone(),
                    error: err.to_string(),
                });
            }
        }
    }

    CleanReport {
        removed,
        failed,
        freed_bytes,
        dry_run,
        mode,
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::rules::Ecosystem;
    use tempfile::tempdir;

    fn sample_entry(path: PathBuf, size: u64) -> ArtifactEntry {
        ArtifactEntry {
            project_root: path.parent().unwrap().to_path_buf(),
            project_name: "demo".to_string(),
            artifact_name: "target".to_string(),
            ecosystem: Ecosystem::Rust,
            description: "Cargo build artifacts".to_string(),
            size_bytes: size,
            file_count: 1,
            age_days: 10,
            path,
        }
    }

    #[test]
    fn dry_run_does_not_delete_files() {
        let dir = tempdir().unwrap();
        let target = dir.path().join("target");
        fs::create_dir(&target).unwrap();
        fs::write(target.join("a.bin"), vec![0u8; 1024]).unwrap();

        let report = clean_entries(&[sample_entry(target.clone(), 1024)], DeleteMode::Permanent, true);
        assert!(target.exists());
        assert_eq!(report.removed.len(), 1);
        assert_eq!(report.freed_bytes, 1024);
        assert!(report.failed.is_empty());
    }

    #[test]
    fn permanent_delete_removes_directory() {
        let dir = tempdir().unwrap();
        let target = dir.path().join("target");
        fs::create_dir(&target).unwrap();
        fs::write(target.join("a.bin"), vec![0u8; 2048]).unwrap();

        let report = clean_entries(
            &[sample_entry(target.clone(), 2048)],
            DeleteMode::Permanent,
            false,
        );
        assert!(!target.exists());
        assert_eq!(report.removed.len(), 1);
        assert_eq!(report.freed_bytes, 2048);
        assert!(report.failed.is_empty());
    }
}
