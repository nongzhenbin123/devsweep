use crate::rules::match_artifact;
use crate::safety::{find_nested_git_metadata, has_git_tracked_files, is_symlink_or_junction};
use crate::scanner::ArtifactEntry;
use crate::state::ProtectedList;
use anyhow::{bail, Context, Result};
use serde::Serialize;
use std::fs;
use std::path::PathBuf;

/// How matched artifact directories should be removed.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
#[serde(rename_all = "lowercase")]
pub enum DeleteMode {
    /// Move directories to the OS Trash / Recycle Bin (default, safest).
    /// Note: disk space is only reclaimed once the Trash / Recycle Bin is emptied.
    Trash,
    /// Permanently delete directories using `remove_dir_all`, immediately freeing disk space.
    Permanent,
}

impl DeleteMode {
    pub fn label(self) -> &'static str {
        match self {
            DeleteMode::Trash => "Move to Trash",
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
    /// Bytes moved to the OS Trash / Recycle Bin (not yet freed on disk until Trash is emptied).
    pub moved_to_trash_bytes: u64,
    /// Bytes permanently deleted and immediately freed on disk.
    pub freed_bytes: u64,
    pub dry_run: bool,
    pub mode: DeleteMode,
}

/// Re-validates every safety invariant right before deleting a target directory:
/// 1. Target is NOT in the user's persisted protected list (fail-closed on load error).
/// 2. Target is NOT a symlink or Windows junction/reparse point.
/// 3. Target exists, is a directory, and is not a filesystem root.
/// 4. Project markers still verify at deletion time (prevents TOCTOU mistakes).
/// 5. Target does NOT contain nested `.git` metadata (directory or file) at any depth.
/// 6. Target does NOT contain any Git-tracked files (fail-closed on git error).
pub fn validate_before_delete(entry: &ArtifactEntry) -> Result<()> {
    let protected = ProtectedList::load_default()
        .context("cannot load protected list safely before deletion")?;
    validate_before_delete_with_protected(entry, &protected)
}

/// Same as [`validate_before_delete`], using an explicitly supplied [`ProtectedList`].
pub fn validate_before_delete_with_protected(
    entry: &ArtifactEntry,
    protected: &ProtectedList,
) -> Result<()> {
    let path = &entry.path;

    if let Some(protected_entry) = protected.matching_entry(path) {
        bail!(
            "refusing to delete directory in protected list ('{}')",
            protected_entry.path.display()
        );
    }

    if is_symlink_or_junction(path) {
        bail!("refusing to delete symlink or junction");
    }

    if !path.exists() {
        bail!("path no longer exists");
    }

    if !path.is_dir() {
        bail!("path is not a directory");
    }

    let Some(parent) = path.parent() else {
        bail!("refusing to delete a filesystem root");
    };

    let Some(dir_name) = path.file_name().and_then(|n| n.to_str()) else {
        bail!("invalid directory name");
    };

    if match_artifact(dir_name, parent, path).is_none() {
        bail!("project marker check no longer matches at deletion time");
    }

    match find_nested_git_metadata(path) {
        Ok(Some(git_path)) => bail!(
            "refusing to delete directory containing nested .git metadata at '{}'",
            git_path.display()
        ),
        Err(err) => bail!("cannot verify nested .git metadata safely: {err}"),
        Ok(None) => {}
    }

    match has_git_tracked_files(path) {
        Ok(true) => bail!("refusing to delete directory containing Git-tracked files"),
        Err(err) => bail!("cannot verify Git tracking status safely: {err}"),
        Ok(false) => Ok(()),
    }
}

/// Removes a single verified artifact directory and returns its byte size on success.
pub fn clean_single_entry(entry: &ArtifactEntry, mode: DeleteMode, dry_run: bool) -> Result<u64> {
    let protected = ProtectedList::load_default()
        .context("cannot load protected list safely before deletion")?;
    clean_single_entry_with_protected(entry, mode, dry_run, &protected)
}

/// Same as [`clean_single_entry`], using an explicitly supplied [`ProtectedList`].
pub fn clean_single_entry_with_protected(
    entry: &ArtifactEntry,
    mode: DeleteMode,
    dry_run: bool,
    protected: &ProtectedList,
) -> Result<u64> {
    validate_before_delete_with_protected(entry, protected)?;

    if dry_run {
        return Ok(entry.size_bytes);
    }

    match mode {
        DeleteMode::Trash => move_to_trash_safely(&entry.path)?,
        DeleteMode::Permanent => {
            fs::remove_dir_all(&entry.path).with_context(|| {
                format!("failed to permanently delete '{}'", entry.path.display())
            })?;
        }
    }

    Ok(entry.size_bytes)
}

/// Removes the given artifact entries using the requested deletion mode.
pub fn clean_entries(entries: &[ArtifactEntry], mode: DeleteMode, dry_run: bool) -> CleanReport {
    match ProtectedList::load_default() {
        Ok(protected) => clean_entries_with_protected(entries, mode, dry_run, &protected),
        Err(err) => CleanReport {
            removed: Vec::new(),
            failed: entries
                .iter()
                .map(|entry| CleanFailure {
                    path: entry.path.clone(),
                    error: format!("cannot load protected list safely before deletion: {err}"),
                })
                .collect(),
            moved_to_trash_bytes: 0,
            freed_bytes: 0,
            dry_run,
            mode,
        },
    }
}

/// Same as [`clean_entries`], using an explicitly supplied [`ProtectedList`].
pub fn clean_entries_with_protected(
    entries: &[ArtifactEntry],
    mode: DeleteMode,
    dry_run: bool,
    protected: &ProtectedList,
) -> CleanReport {
    let mut removed = Vec::new();
    let mut failed = Vec::new();
    let mut moved_to_trash_bytes: u64 = 0;
    let mut freed_bytes: u64 = 0;

    for entry in entries {
        match clean_single_entry_with_protected(entry, mode, dry_run, protected) {
            Ok(bytes) => {
                removed.push(entry.path.clone());
                match mode {
                    DeleteMode::Trash => {
                        moved_to_trash_bytes = moved_to_trash_bytes.saturating_add(bytes);
                    }
                    DeleteMode::Permanent => {
                        freed_bytes = freed_bytes.saturating_add(bytes);
                    }
                }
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
        moved_to_trash_bytes,
        freed_bytes,
        dry_run,
        mode,
    }
}

/// Moves a directory to the OS Trash / Recycle Bin.
///
/// On Windows, `trash >= 5.4.2` uses `ITransferSource::RecycleItem` (not
/// `IFileOperation::DeleteItem`, which can permanently delete or block on a modal
/// dialog when recycling fails). If an item cannot be recycled (e.g. it exceeds the
/// Recycle Bin capacity or resides on a drive without a Recycle Bin), it is left in
/// place and an error is returned.
fn move_to_trash_safely(path: &std::path::Path) -> Result<()> {
    trash::delete(path).map_err(|e| {
        anyhow::anyhow!(
            "failed to move to Trash/Recycle Bin (if the directory exceeds Recycle Bin capacity, use --permanent or Shift+D explicitly): {e}"
        )
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::rules::{Ecosystem, RiskLevel};
    use tempfile::tempdir;

    fn sample_rust_entry(project_root: &std::path::Path, size: u64) -> ArtifactEntry {
        ArtifactEntry {
            path: project_root.join("target"),
            project_root: project_root.to_path_buf(),
            project_name: "demo".to_string(),
            artifact_name: "target".to_string(),
            ecosystem: Ecosystem::Rust,
            risk: RiskLevel::Safe,
            description: "Cargo build artifacts".to_string(),
            size_bytes: size,
            file_count: 1,
            age_days: 10,
        }
    }

    #[test]
    fn dry_run_validates_and_does_not_delete_files() {
        let dir = tempdir().unwrap();
        fs::write(dir.path().join("Cargo.toml"), "[package]\nname=\"demo\"").unwrap();
        let target = dir.path().join("target");
        fs::create_dir(&target).unwrap();
        fs::write(target.join("a.bin"), vec![0u8; 1024]).unwrap();

        let entry = sample_rust_entry(dir.path(), 1024);
        let report = clean_entries(&[entry], DeleteMode::Permanent, true);
        assert!(target.exists());
        assert_eq!(report.removed.len(), 1);
        assert_eq!(report.freed_bytes, 1024);
        assert_eq!(report.moved_to_trash_bytes, 0);
        assert!(report.failed.is_empty());
    }

    #[test]
    fn refuses_delete_if_marker_disappeared_before_delete() {
        let dir = tempdir().unwrap();
        let target = dir.path().join("target");
        fs::create_dir(&target).unwrap();
        fs::write(target.join("a.bin"), vec![0u8; 1024]).unwrap();
        // Note: Cargo.toml is intentionally missing!

        let entry = sample_rust_entry(dir.path(), 1024);
        let report = clean_entries(&[entry], DeleteMode::Permanent, false);
        assert!(target.exists(), "must NOT delete target without Cargo.toml");
        assert!(report.removed.is_empty());
        assert_eq!(report.failed.len(), 1);
    }

    #[test]
    fn permanent_delete_removes_verified_temp_directory() {
        let dir = tempdir().unwrap();
        fs::write(dir.path().join("Cargo.toml"), "[package]\nname=\"demo\"").unwrap();
        let target = dir.path().join("target");
        fs::create_dir(&target).unwrap();
        fs::write(target.join("a.bin"), vec![0u8; 2048]).unwrap();

        let entry = sample_rust_entry(dir.path(), 2048);
        let report = clean_entries(&[entry], DeleteMode::Permanent, false);
        assert!(!target.exists());
        assert_eq!(report.removed.len(), 1);
        assert_eq!(report.freed_bytes, 2048);
        assert_eq!(report.moved_to_trash_bytes, 0);
        assert!(report.failed.is_empty());
    }
}
