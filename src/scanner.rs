use crate::rules::{
    effective_risk_and_description, match_artifact, should_skip_dir, Ecosystem, RiskLevel,
};
use crate::safety::{
    detect_home_dir, find_nested_git_metadata, has_git_tracked_files, is_home_app_dir,
    is_symlink_or_junction, latest_git_commit_time,
};
use crate::state::ProtectedList;
use serde::Serialize;
use std::collections::HashSet;
use std::fs;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::mpsc::{self, Sender};
use std::time::{Instant, SystemTime};
use walkdir::WalkDir;

/// Options controlling how `devsweep` discovers and filters build artifacts.
#[derive(Debug, Clone)]
pub struct ScanOptions {
    pub roots: Vec<PathBuf>,
    pub min_size_bytes: u64,
    pub older_than_days: Option<u64>,
    pub ecosystems: Vec<Ecosystem>,
    pub max_depth: Option<usize>,
    /// Override for user home directory (defaults to system home dir; overridable in tests).
    pub home_dir: Option<PathBuf>,
    /// Whether to descend into well-known application directories directly under the home dir.
    pub include_home_app_dirs: bool,
    /// Optional explicit protected list (when `None`, loads the persisted user protected list).
    pub protected_list: Option<ProtectedList>,
}

impl Default for ScanOptions {
    fn default() -> Self {
        Self {
            roots: vec![PathBuf::from(".")],
            min_size_bytes: 0,
            older_than_days: None,
            ecosystems: Vec::new(),
            max_depth: None,
            home_dir: None,
            include_home_app_dirs: false,
            protected_list: None,
        }
    }
}

/// A single discovered cleanable build artifact directory.
#[derive(Debug, Clone, Serialize)]
pub struct ArtifactEntry {
    pub path: PathBuf,
    pub project_root: PathBuf,
    pub project_name: String,
    pub artifact_name: String,
    pub ecosystem: Ecosystem,
    pub risk: RiskLevel,
    pub description: String,
    pub size_bytes: u64,
    pub file_count: u64,
    /// Days since last project source modification or Git commit (never artifact mtime).
    /// Defaults to `0` (recently active) whenever activity cannot be reliably determined.
    pub age_days: u64,
}

/// Record explaining why a matched candidate artifact directory was skipped for safety.
#[derive(Debug, Clone, Serialize)]
pub struct SkippedItem {
    pub path: PathBuf,
    pub reason: String,
}

/// Aggregate counters emitted when a scan finishes.
#[derive(Debug, Clone, Default, Serialize)]
pub struct ScanSummary {
    pub elapsed_ms: u128,
    pub skipped_errors: usize,
    pub skipped_symlinks: usize,
    pub skipped_git_tracked: usize,
    pub skipped_nested_git: usize,
    pub skipped_home_app_dirs: usize,
    pub skipped_protected: usize,
    pub cancelled: bool,
}

/// Streaming events emitted from the background scanner thread to the UI.
#[derive(Debug, Clone)]
pub enum ScanEvent {
    Found(ArtifactEntry),
    Skipped(SkippedItem),
    Progress {
        scanned_dirs: usize,
        current_dir: Option<PathBuf>,
    },
    Finished(ScanSummary),
}

/// Result summary of a synchronous scan operation.
#[derive(Debug, Clone, Serialize)]
pub struct ScanReport {
    pub entries: Vec<ArtifactEntry>,
    pub skipped_items: Vec<SkippedItem>,
    pub total_size_bytes: u64,
    pub elapsed_ms: u128,
    pub skipped_errors: usize,
    pub skipped_symlinks: usize,
    pub skipped_git_tracked: usize,
    pub skipped_nested_git: usize,
    pub skipped_home_app_dirs: usize,
    pub skipped_protected: usize,
}

/// Synchronous wrapper around `scan_streaming` for CLI subcommands and tests.
pub fn scan(options: &ScanOptions) -> ScanReport {
    let (tx, rx) = mpsc::channel();
    let cancel = AtomicBool::new(false);
    let summary = scan_streaming(options, &tx, &cancel);
    drop(tx);

    let mut entries = Vec::new();
    let mut skipped_items = Vec::new();
    for event in rx {
        match event {
            ScanEvent::Found(entry) => entries.push(entry),
            ScanEvent::Skipped(item) => skipped_items.push(item),
            ScanEvent::Progress { .. } | ScanEvent::Finished(_) => {}
        }
    }

    entries.sort_by(|a, b| {
        b.size_bytes
            .cmp(&a.size_bytes)
            .then_with(|| a.path.cmp(&b.path))
    });

    let total_size_bytes = entries.iter().map(|e| e.size_bytes).sum();

    ScanReport {
        entries,
        skipped_items,
        total_size_bytes,
        elapsed_ms: summary.elapsed_ms,
        skipped_errors: summary.skipped_errors,
        skipped_symlinks: summary.skipped_symlinks,
        skipped_git_tracked: summary.skipped_git_tracked,
        skipped_nested_git: summary.skipped_nested_git,
        skipped_home_app_dirs: summary.skipped_home_app_dirs,
        skipped_protected: summary.skipped_protected,
    }
}

/// Scans configured roots using `walkdir` (never filtered by `.gitignore` or hidden rules),
/// streaming matched artifacts to `tx` one by one without blocking the caller UI.
///
/// Safety guarantees:
/// - Never follows symlinks or Windows junctions/reparse points.
/// - Skips well-known application directories under the user's home directory by default.
/// - Only matches directories whose project markers verify.
/// - Prunes matched artifact subtrees (never searches inside them for nested projects).
/// - Skips any directory that contains Git-tracked files or nested `.git` metadata.
pub fn scan_streaming(
    options: &ScanOptions,
    tx: &Sender<ScanEvent>,
    cancel: &AtomicBool,
) -> ScanSummary {
    let started = Instant::now();
    let now = SystemTime::now();
    let mut summary = ScanSummary::default();
    let mut seen_paths = HashSet::new();
    let mut scanned_dirs: usize = 0;
    let effective_home = options.home_dir.clone().or_else(detect_home_dir);
    let protected_list = match &options.protected_list {
        Some(list) => list.clone(),
        None => match ProtectedList::load_default() {
            Ok(list) => list,
            Err(err) => {
                // Fail-closed: if protected list cannot be read, do not risk listing protected items.
                summary.skipped_errors += 1;
                let _ = tx.send(ScanEvent::Skipped(SkippedItem {
                    path: options
                        .roots
                        .first()
                        .cloned()
                        .unwrap_or_else(|| PathBuf::from(".")),
                    reason: format!("could not load protected list safely: {err}"),
                }));
                summary.elapsed_ms = started.elapsed().as_millis();
                let _ = tx.send(ScanEvent::Finished(summary.clone()));
                return summary;
            }
        },
    };

    'roots: for root in &options.roots {
        if cancel.load(Ordering::Relaxed) {
            summary.cancelled = true;
            break;
        }

        if !root.exists() {
            summary.skipped_errors += 1;
            continue;
        }

        if is_symlink_or_junction(root) {
            summary.skipped_symlinks += 1;
            continue;
        }

        let mut walker = WalkDir::new(root).follow_links(false);
        if let Some(depth) = options.max_depth {
            walker = walker.max_depth(depth);
        }

        let mut it = walker.into_iter();
        while let Some(next) = it.next() {
            if cancel.load(Ordering::Relaxed) {
                summary.cancelled = true;
                break 'roots;
            }

            let entry = match next {
                Ok(e) => e,
                Err(_) => {
                    summary.skipped_errors += 1;
                    continue;
                }
            };

            // Strictly block symlinks and Windows junctions before inspecting or descending.
            if is_symlink_or_junction(entry.path()) {
                summary.skipped_symlinks += 1;
                if entry.file_type().is_dir() {
                    it.skip_current_dir();
                }
                continue;
            }

            if !entry.file_type().is_dir() || entry.depth() == 0 {
                continue;
            }

            // Skip well-known application directories directly under the user's home directory.
            if !options.include_home_app_dirs
                && effective_home
                    .as_deref()
                    .is_some_and(|home| is_home_app_dir(entry.path(), home))
            {
                summary.skipped_home_app_dirs += 1;
                it.skip_current_dir();
                continue;
            }

            scanned_dirs += 1;
            if scanned_dirs.is_multiple_of(32)
                && tx
                    .send(ScanEvent::Progress {
                        scanned_dirs,
                        current_dir: Some(entry.path().to_path_buf()),
                    })
                    .is_err()
            {
                summary.cancelled = true;
                break 'roots;
            }

            let Some(dir_name) = entry.file_name().to_str() else {
                continue;
            };

            if should_skip_dir(dir_name) {
                it.skip_current_dir();
                continue;
            }

            let Some(parent) = entry.path().parent() else {
                continue;
            };

            let Some(rule) = match_artifact(dir_name, parent, entry.path()) else {
                continue;
            };

            // Prune matched artifact subtrees immediately: never look for nested projects inside.
            it.skip_current_dir();

            if !options.ecosystems.is_empty() && !options.ecosystems.contains(&rule.ecosystem) {
                continue;
            }

            let canonical =
                fs::canonicalize(entry.path()).unwrap_or_else(|_| entry.path().to_path_buf());
            if !seen_paths.insert(canonical) {
                continue;
            }

            // Skip any artifact inside a user-protected project directory.
            if let Some(protected_entry) = protected_list.matching_entry(entry.path()) {
                summary.skipped_protected += 1;
                let item = SkippedItem {
                    path: entry.path().to_path_buf(),
                    reason: format!("protected by list ({})", protected_entry.path.display()),
                };
                if tx.send(ScanEvent::Skipped(item)).is_err() {
                    summary.cancelled = true;
                    break 'roots;
                }
                continue;
            }

            // Skip any directory containing nested `.git` metadata (directory or file) at any depth.
            match find_nested_git_metadata(entry.path()) {
                Ok(Some(git_path)) => {
                    summary.skipped_nested_git += 1;
                    let item = SkippedItem {
                        path: entry.path().to_path_buf(),
                        reason: format!("contains nested .git metadata at {}", git_path.display()),
                    };
                    if tx.send(ScanEvent::Skipped(item)).is_err() {
                        summary.cancelled = true;
                        break 'roots;
                    }
                    continue;
                }
                Err(err) => {
                    summary.skipped_errors += 1;
                    let item = SkippedItem {
                        path: entry.path().to_path_buf(),
                        reason: format!("could not verify nested .git metadata: {err}"),
                    };
                    if tx.send(ScanEvent::Skipped(item)).is_err() {
                        summary.cancelled = true;
                        break 'roots;
                    }
                    continue;
                }
                Ok(None) => {}
            }

            // Skip any directory containing Git-tracked files (fail-closed on git error).
            match has_git_tracked_files(entry.path()) {
                Ok(true) => {
                    summary.skipped_git_tracked += 1;
                    let item = SkippedItem {
                        path: entry.path().to_path_buf(),
                        reason: "contains Git-tracked files".to_string(),
                    };
                    if tx.send(ScanEvent::Skipped(item)).is_err() {
                        summary.cancelled = true;
                        break 'roots;
                    }
                    continue;
                }
                Err(err) => {
                    summary.skipped_errors += 1;
                    let item = SkippedItem {
                        path: entry.path().to_path_buf(),
                        reason: format!("could not verify Git-tracked files: {err}"),
                    };
                    if tx.send(ScanEvent::Skipped(item)).is_err() {
                        summary.cancelled = true;
                        break 'roots;
                    }
                    continue;
                }
                Ok(false) => {}
            }

            let (size_bytes, file_count, err_count, sym_count) = dir_stats(entry.path(), cancel);
            summary.skipped_errors += err_count;
            summary.skipped_symlinks += sym_count;

            if cancel.load(Ordering::Relaxed) {
                summary.cancelled = true;
                break 'roots;
            }

            if size_bytes < options.min_size_bytes {
                continue;
            }

            // If activity cannot be determined reliably, treat as recently active (0 days).
            let last_activity = latest_project_activity(parent);
            let age_days = last_activity
                .and_then(|t| now.duration_since(t).ok())
                .map(|d| d.as_secs() / 86_400)
                .unwrap_or(0);

            if options
                .older_than_days
                .is_some_and(|min_days| age_days < min_days)
            {
                continue;
            }

            let project_name = parent
                .file_name()
                .and_then(|n| n.to_str())
                .map(|s| s.to_string())
                .unwrap_or_else(|| parent.display().to_string());

            let (risk, description) = effective_risk_and_description(rule, parent);

            let artifact_entry = ArtifactEntry {
                path: entry.path().to_path_buf(),
                project_root: parent.to_path_buf(),
                project_name,
                artifact_name: dir_name.to_string(),
                ecosystem: rule.ecosystem,
                risk,
                description: description.to_string(),
                size_bytes,
                file_count,
                age_days,
            };

            if tx.send(ScanEvent::Found(artifact_entry)).is_err() {
                summary.cancelled = true;
                break 'roots;
            }
        }
    }

    summary.elapsed_ms = started.elapsed().as_millis();
    let _ = tx.send(ScanEvent::Finished(summary.clone()));
    summary
}

/// Computes total byte size and file count for an artifact directory without following symlinks/junctions.
fn dir_stats(path: &Path, cancel: &AtomicBool) -> (u64, u64, usize, usize) {
    let mut total_bytes: u64 = 0;
    let mut file_count: u64 = 0;
    let mut errors: usize = 0;
    let mut symlinks: usize = 0;

    let mut it = WalkDir::new(path).follow_links(false).into_iter();
    while let Some(next) = it.next() {
        if cancel.load(Ordering::Relaxed) {
            break;
        }

        match next {
            Ok(e) => {
                if is_symlink_or_junction(e.path()) {
                    symlinks += 1;
                    if e.file_type().is_dir() {
                        it.skip_current_dir();
                    }
                    continue;
                }

                if e.file_type().is_file() {
                    file_count += 1;
                    match e.metadata() {
                        Ok(meta) => total_bytes = total_bytes.saturating_add(meta.len()),
                        Err(_) => errors += 1,
                    }
                }
            }
            Err(_) => {
                errors += 1;
            }
        }
    }

    (total_bytes, file_count, errors, symlinks)
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum SourceActivity {
    Latest(SystemTime),
    Empty,
    /// Encountered unreadable entries so newer source edits cannot be ruled out.
    Indeterminate,
}

fn resolve_project_activity(
    git_time: Option<SystemTime>,
    source: SourceActivity,
) -> Option<SystemTime> {
    match source {
        SourceActivity::Indeterminate => None,
        SourceActivity::Empty => git_time,
        SourceActivity::Latest(src_time) => Some(git_time.map_or(src_time, |g| g.max(src_time))),
    }
}

/// Computes when the project was last actively worked on by checking:
/// 1. Most recent Git commit timestamp (if inside a Git repository).
/// 2. Most recent source file mtime under `project_root` (without depth or sample limits),
///    strictly ignoring build artifact directories (`target/`, `node_modules/`, `.venv/`, etc.)
///    and VCS folders.
///
/// Returns `None` if activity cannot be reliably determined (e.g. unreadable source entries
/// or neither source files nor Git history exist), in which case callers treat the project as
/// recently active (`0` days idle).
pub fn latest_project_activity(project_root: &Path) -> Option<SystemTime> {
    let git_time = latest_git_commit_time(project_root);
    let source = latest_source_mtime(project_root);
    resolve_project_activity(git_time, source)
}

fn latest_source_mtime(project_root: &Path) -> SourceActivity {
    let mut latest: Option<SystemTime> = None;

    let mut it = WalkDir::new(project_root).follow_links(false).into_iter();
    while let Some(next) = it.next() {
        let Ok(entry) = next else {
            return SourceActivity::Indeterminate;
        };

        if entry.depth() == 0 {
            continue;
        }

        if is_symlink_or_junction(entry.path()) {
            if entry.file_type().is_dir() {
                it.skip_current_dir();
            }
            continue;
        }

        if entry.file_type().is_dir() {
            if let Some(name) = entry.file_name().to_str() {
                let is_verified_artifact = entry
                    .path()
                    .parent()
                    .is_some_and(|p| match_artifact(name, p, entry.path()).is_some());
                if should_skip_dir(name) || is_verified_artifact {
                    it.skip_current_dir();
                    continue;
                }
            }
            continue;
        }

        if entry.file_type().is_file() {
            let Ok(meta) = entry.metadata() else {
                return SourceActivity::Indeterminate;
            };
            let Ok(mtime) = meta.modified() else {
                return SourceActivity::Indeterminate;
            };
            latest = Some(match latest {
                Some(prev) if prev >= mtime => prev,
                _ => mtime,
            });
        }
    }

    match latest {
        Some(ts) => SourceActivity::Latest(ts),
        None => SourceActivity::Empty,
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::fs;
    use std::time::Duration;
    use tempfile::tempdir;

    #[test]
    fn scans_multi_language_workspace_and_prunes_nested_artifacts() {
        let ws = tempdir().unwrap();

        // Rust project
        let rust_proj = ws.path().join("alpha-rust");
        fs::create_dir_all(rust_proj.join("target/debug")).unwrap();
        fs::write(rust_proj.join("Cargo.toml"), "[package]\nname=\"alpha\"\n").unwrap();
        fs::write(rust_proj.join("target/debug/app.bin"), vec![0u8; 4096]).unwrap();

        // Node project with nested node_modules inside node_modules (must be pruned)
        let node_proj = ws.path().join("beta-web");
        fs::create_dir_all(node_proj.join("node_modules/pkg/node_modules")).unwrap();
        fs::write(node_proj.join("package.json"), "{}").unwrap();
        fs::write(node_proj.join("node_modules/pkg/package.json"), "{}").unwrap();
        fs::write(
            node_proj.join("node_modules/pkg/node_modules/index.js"),
            vec![b'a'; 2048],
        )
        .unwrap();

        // Non-project folder named `target` (must be ignored)
        let decoy = ws.path().join("notes/target");
        fs::create_dir_all(&decoy).unwrap();
        fs::write(decoy.join("readme.txt"), vec![b'x'; 8192]).unwrap();

        let report = scan(&ScanOptions {
            roots: vec![ws.path().to_path_buf()],
            ..Default::default()
        });

        assert_eq!(report.entries.len(), 2);
        assert_eq!(report.entries[0].ecosystem, Ecosystem::Rust);
        assert_eq!(report.entries[0].size_bytes, 4096);
        assert_eq!(report.entries[1].ecosystem, Ecosystem::Node);
        assert_eq!(report.entries[1].size_bytes, 2048 + 2);
        assert_eq!(report.total_size_bytes, 4096 + 2050);
    }

    #[test]
    fn filters_by_ecosystem_and_min_size() {
        let ws = tempdir().unwrap();

        let rust_proj = ws.path().join("r");
        fs::create_dir_all(rust_proj.join("target")).unwrap();
        fs::write(rust_proj.join("Cargo.toml"), "[package]").unwrap();
        fs::write(rust_proj.join("target/a.bin"), vec![0u8; 500]).unwrap();

        let py_proj = ws.path().join("p");
        fs::create_dir_all(py_proj.join(".venv")).unwrap();
        fs::write(py_proj.join(".venv/pyvenv.cfg"), "home = /usr/bin").unwrap();
        fs::write(py_proj.join(".venv/lib.so"), vec![0u8; 5000]).unwrap();

        let report = scan(&ScanOptions {
            roots: vec![ws.path().to_path_buf()],
            min_size_bytes: 1000,
            ecosystems: vec![Ecosystem::Python],
            ..Default::default()
        });

        assert_eq!(report.entries.len(), 1);
        assert_eq!(report.entries[0].ecosystem, Ecosystem::Python);
    }

    #[test]
    fn indeterminate_source_activity_overrides_old_git_timestamp() {
        let old_git = SystemTime::now() - Duration::from_secs(90 * 86_400);
        // Even with an old git commit, an indeterminate source scan must return None
        // so the caller conservatively treats the project as recently active (0d).
        assert!(resolve_project_activity(Some(old_git), SourceActivity::Indeterminate).is_none());
        assert!(resolve_project_activity(None, SourceActivity::Empty).is_none());
    }
}
