use crate::rules::{match_artifact, should_skip_dir, ArtifactRule, Ecosystem};
use rayon::prelude::*;
use serde::Serialize;
use std::collections::HashSet;
use std::fs;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicUsize, Ordering};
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
    pub description: String,
    pub size_bytes: u64,
    pub file_count: u64,
    pub age_days: u64,
}

/// Result summary of a full scan operation.
#[derive(Debug, Clone, Serialize)]
pub struct ScanReport {
    pub entries: Vec<ArtifactEntry>,
    pub total_size_bytes: u64,
    pub elapsed_ms: u128,
    pub skipped_errors: usize,
}

struct Candidate {
    path: PathBuf,
    project_root: PathBuf,
    artifact_name: String,
    rule: &'static ArtifactRule,
}

/// Scans the configured roots, pruning matched artifact subtrees and sizing them in parallel.
pub fn scan(options: &ScanOptions) -> ScanReport {
    let started = Instant::now();
    let skipped_errors = AtomicUsize::new(0);
    let mut seen_paths = HashSet::new();
    let mut candidates = Vec::new();

    for root in &options.roots {
        if !root.exists() {
            skipped_errors.fetch_add(1, Ordering::Relaxed);
            continue;
        }

        let mut walker = WalkDir::new(root).follow_links(false);
        if let Some(depth) = options.max_depth {
            walker = walker.max_depth(depth);
        }

        let mut it = walker.into_iter();
        while let Some(next) = it.next() {
            let entry = match next {
                Ok(e) => e,
                Err(_) => {
                    skipped_errors.fetch_add(1, Ordering::Relaxed);
                    continue;
                }
            };

            // Only directories can be build artifact folders.
            if !entry.file_type().is_dir() || entry.depth() == 0 {
                continue;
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

            if let Some(rule) = match_artifact(dir_name, parent) {
                // Prune matched artifact subtrees so we don't recurse into nested dependencies.
                it.skip_current_dir();

                if !options.ecosystems.is_empty() && !options.ecosystems.contains(&rule.ecosystem) {
                    continue;
                }

                let canonical = fs::canonicalize(entry.path()).unwrap_or_else(|_| entry.path().to_path_buf());
                if seen_paths.insert(canonical) {
                    candidates.push(Candidate {
                        path: entry.path().to_path_buf(),
                        project_root: parent.to_path_buf(),
                        artifact_name: dir_name.to_string(),
                        rule,
                    });
                }
            }
        }
    }

    let now = SystemTime::now();

    let mut entries: Vec<ArtifactEntry> = candidates
        .into_par_iter()
        .filter_map(|cand| {
            let (size_bytes, file_count, err_count, artifact_mtime) = dir_stats(&cand.path);
            if err_count > 0 {
                skipped_errors.fetch_add(err_count, Ordering::Relaxed);
            }

            if size_bytes < options.min_size_bytes {
                return None;
            }

            let last_activity = latest_project_activity(&cand.project_root, artifact_mtime);
            let age_days = last_activity
                .and_then(|t| now.duration_since(t).ok())
                .map(|d| d.as_secs() / 86_400)
                .unwrap_or(0);

            if options
                .older_than_days
                .is_some_and(|min_days| age_days < min_days)
            {
                return None;
            }

            let project_name = cand
                .project_root
                .file_name()
                .and_then(|n| n.to_str())
                .map(|s| s.to_string())
                .unwrap_or_else(|| cand.project_root.display().to_string());

            Some(ArtifactEntry {
                path: cand.path,
                project_root: cand.project_root,
                project_name,
                artifact_name: cand.artifact_name,
                ecosystem: cand.rule.ecosystem,
                description: cand.rule.description.to_string(),
                size_bytes,
                file_count,
                age_days,
            })
        })
        .collect();

    entries.sort_by(|a, b| {
        b.size_bytes
            .cmp(&a.size_bytes)
            .then_with(|| a.path.cmp(&b.path))
    });

    let total_size_bytes = entries.iter().map(|e| e.size_bytes).sum();

    ScanReport {
        entries,
        total_size_bytes,
        elapsed_ms: started.elapsed().as_millis(),
        skipped_errors: skipped_errors.load(Ordering::Relaxed),
    }
}

/// Computes total byte size, file count, error count, and latest modified timestamp for a directory.
fn dir_stats(path: &Path) -> (u64, u64, usize, Option<SystemTime>) {
    let mut total_bytes: u64 = 0;
    let mut file_count: u64 = 0;
    let mut errors: usize = 0;
    let mut latest_mtime: Option<SystemTime> = fs::metadata(path).ok().and_then(|m| m.modified().ok());

    for entry in WalkDir::new(path).follow_links(false) {
        match entry {
            Ok(e) => {
                if e.file_type().is_file() {
                    file_count += 1;
                    if let Ok(meta) = e.metadata() {
                        total_bytes = total_bytes.saturating_add(meta.len());
                        if let Ok(mtime) = meta.modified() {
                            latest_mtime = Some(match latest_mtime {
                                Some(prev) if prev >= mtime => prev,
                                _ => mtime,
                            });
                        }
                    } else {
                        errors += 1;
                    }
                }
            }
            Err(_) => {
                errors += 1;
            }
        }
    }

    (total_bytes, file_count, errors, latest_mtime)
}

/// Estimates when the project was last touched by checking top-level entries in `project_root`
/// alongside the artifact's own latest modification time.
fn latest_project_activity(project_root: &Path, artifact_mtime: Option<SystemTime>) -> Option<SystemTime> {
    let mut latest = artifact_mtime;

    if let Ok(meta) = fs::metadata(project_root) {
        if let Ok(mtime) = meta.modified() {
            latest = max_time(latest, mtime);
        }
    }

    if let Ok(read_dir) = fs::read_dir(project_root) {
        for entry in read_dir.flatten() {
            if let Ok(meta) = entry.metadata() {
                if let Ok(mtime) = meta.modified() {
                    latest = max_time(latest, mtime);
                }
            }
        }
    }

    latest
}

fn max_time(current: Option<SystemTime>, candidate: SystemTime) -> Option<SystemTime> {
    Some(match current {
        Some(prev) if prev >= candidate => prev,
        _ => candidate,
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::fs;
    use tempfile::tempdir;

    #[test]
    fn scans_multi_language_workspace_and_prunes_nested_artifacts() {
        let ws = tempdir().unwrap();

        // Rust project with a 4KB file inside target/
        let rust_proj = ws.path().join("alpha-rust");
        fs::create_dir_all(rust_proj.join("target/debug")).unwrap();
        fs::write(rust_proj.join("Cargo.toml"), "[package]\nname=\"alpha\"\n").unwrap();
        fs::write(rust_proj.join("target/debug/app.bin"), vec![0u8; 4096]).unwrap();

        // Node project with nested node_modules inside node_modules (must be pruned!)
        let node_proj = ws.path().join("beta-web");
        fs::create_dir_all(node_proj.join("node_modules/pkg/node_modules")).unwrap();
        fs::write(node_proj.join("package.json"), "{}").unwrap();
        fs::write(node_proj.join("node_modules/pkg/package.json"), "{}").unwrap();
        fs::write(
            node_proj.join("node_modules/pkg/node_modules/index.js"),
            vec![b'a'; 2048],
        )
        .unwrap();

        // Non-project folder named `target` (must be ignored!)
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
        assert_eq!(report.entries[1].size_bytes, 2048 + 2); // index.js + nested package.json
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
        fs::write(py_proj.join("pyproject.toml"), "[project]").unwrap();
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
