use crate::rules::{
    is_known_artifact_dir_name, match_artifact, should_skip_dir, Ecosystem, RiskLevel,
};
use crate::safety::{has_git_tracked_files, is_symlink_or_junction, latest_git_commit_time};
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
}

impl Default for ScanOptions {
    fn default() -> Self {
        Self {
            roots: vec![PathBuf::from(".")],
            min_size_bytes: 0,
            older_than_days: None,
            ecosystems: Vec::new(),
            max_depth: None,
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
    pub age_days: u64,
}

/// Aggregate counters emitted when a scan finishes.
#[derive(Debug, Clone, Default, Serialize)]
pub struct ScanSummary {
    pub elapsed_ms: u128,
    pub skipped_errors: usize,
    pub skipped_symlinks: usize,
    pub skipped_git_tracked: usize,
    pub cancelled: bool,
}

/// Streaming events emitted from the background scanner thread to the UI.
#[derive(Debug, Clone)]
pub enum ScanEvent {
    Found(ArtifactEntry),
    Progress { scanned_dirs: usize },
    Finished(ScanSummary),
}

/// Result summary of a synchronous scan operation.
#[derive(Debug, Clone, Serialize)]
pub struct ScanReport {
    pub entries: Vec<ArtifactEntry>,
    pub total_size_bytes: u64,
    pub elapsed_ms: u128,
    pub skipped_errors: usize,
    pub skipped_symlinks: usize,
    pub skipped_git_tracked: usize,
}

/// Synchronous wrapper around `scan_streaming` for CLI subcommands and tests.
pub fn scan(options: &ScanOptions) -> ScanReport {
    let (tx, rx) = mpsc::channel();
    let cancel = AtomicBool::new(false);
    let summary = scan_streaming(options, &tx, &cancel);
    drop(tx);

    let mut entries = Vec::new();
    for event in rx {
        if let ScanEvent::Found(entry) = event {
            entries.push(entry);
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
        total_size_bytes,
        elapsed_ms: summary.elapsed_ms,
        skipped_errors: summary.skipped_errors,
        skipped_symlinks: summary.skipped_symlinks,
        skipped_git_tracked: summary.skipped_git_tracked,
    }
}

/// Scans configured roots using `walkdir` (never filtered by `.gitignore` or hidden rules),
/// streaming matched artifacts to `tx` one by one without blocking the caller UI.
///
/// Safety guarantees:
/// - Never follows symlinks or Windows junctions/reparse points.
/// - Only matches directories whose project markers verify.
/// - Prunes matched artifact subtrees (never searches inside them for nested projects).
/// - Skips any directory that contains Git-tracked files.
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

            scanned_dirs += 1;
            if scanned_dirs % 64 == 0 && tx.send(ScanEvent::Progress { scanned_dirs }).is_err() {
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

            // Skip any directory containing Git-tracked files (fail-closed on git error).
            match has_git_tracked_files(entry.path()) {
                Ok(true) => {
                    summary.skipped_git_tracked += 1;
                    continue;
                }
                Err(_) => {
                    summary.skipped_errors += 1;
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

            let artifact_entry = ArtifactEntry {
                path: entry.path().to_path_buf(),
                project_root: parent.to_path_buf(),
                project_name,
                artifact_name: dir_name.to_string(),
                ecosystem: rule.ecosystem,
                risk: rule.risk,
                description: rule.description.to_string(),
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

/// Computes when the project was last actively worked on by checking:
/// 1. Most recent Git commit timestamp (if inside a Git repository).
/// 2. Most recent source file mtime under `project_root`, strictly ignoring build artifact
///    directories (`target/`, `node_modules/`, `.venv/`, `dist/`, `build/`, etc.) and VCS folders.
pub fn latest_project_activity(project_root: &Path) -> Option<SystemTime> {
    let git_time = latest_git_commit_time(project_root);
    let source_time = latest_source_mtime(project_root);

    match (git_time, source_time) {
        (Some(a), Some(b)) => Some(a.max(b)),
        (Some(a), None) => Some(a),
        (None, Some(b)) => Some(b),
        (None, None) => None,
    }
}

fn latest_source_mtime(project_root: &Path) -> Option<SystemTime> {
    const MAX_SOURCE_DEPTH: usize = 4;
    const MAX_SAMPLED_FILES: usize = 600;

    let mut latest: Option<SystemTime> = None;
    let mut sampled: usize = 0;

    let mut it = WalkDir::new(project_root)
        .follow_links(false)
        .max_depth(MAX_SOURCE_DEPTH)
        .into_iter();

    while let Some(next) = it.next() {
        let Ok(entry) = next else {
            continue;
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
                if should_skip_dir(name) || is_known_artifact_dir_name(name) {
                    it.skip_current_dir();
                    continue;
                }
            }
            continue;
        }

        if entry.file_type().is_file() {
            sampled += 1;
            if let Ok(meta) = entry.metadata() {
                if let Ok(mtime) = meta.modified() {
                    latest = Some(match latest {
                        Some(prev) if prev >= mtime => prev,
                        _ => mtime,
                    });
                }
            }
            if sampled >= MAX_SAMPLED_FILES {
                break;
            }
        }
    }

    latest
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::fs;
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
}
