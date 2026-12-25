use devsweep::cleaner::{clean_entries, DeleteMode};
use devsweep::rules::Ecosystem;
use devsweep::scanner::{scan, ScanOptions};
use std::fs;
use tempfile::tempdir;

#[test]
fn end_to_end_scan_and_clean_pipeline() {
    let workspace = tempdir().expect("create temp workspace");

    // 1. Rust project
    let rust_dir = workspace.path().join("rust-cli");
    fs::create_dir_all(rust_dir.join("target/release")).unwrap();
    fs::write(rust_dir.join("Cargo.toml"), "[package]\nname = \"rust-cli\"\n").unwrap();
    fs::write(rust_dir.join("target/release/app"), vec![1u8; 8192]).unwrap();

    // 2. Python project
    let py_dir = workspace.path().join("ml-service");
    fs::create_dir_all(py_dir.join(".venv/lib")).unwrap();
    fs::write(py_dir.join("pyproject.toml"), "[project]\nname = \"ml\"\n").unwrap();
    fs::write(py_dir.join(".venv/lib/site.py"), vec![2u8; 4096]).unwrap();

    // 3. Unrelated directory with misleading name `build` (no marker file)
    let docs_dir = workspace.path().join("docs/build");
    fs::create_dir_all(&docs_dir).unwrap();
    fs::write(docs_dir.join("manual.md"), vec![3u8; 16384]).unwrap();

    // Scan everything
    let scan_report = scan(&ScanOptions {
        roots: vec![workspace.path().to_path_buf()],
        ..Default::default()
    });

    assert_eq!(scan_report.entries.len(), 2);
    assert_eq!(scan_report.total_size_bytes, 8192 + 4096);
    assert_eq!(scan_report.entries[0].ecosystem, Ecosystem::Rust);
    assert_eq!(scan_report.entries[1].ecosystem, Ecosystem::Python);

    // Dry-run clean leaves directories intact
    let dry_report = clean_entries(&scan_report.entries, DeleteMode::Permanent, true);
    assert_eq!(dry_report.removed.len(), 2);
    assert!(rust_dir.join("target").exists());
    assert!(py_dir.join(".venv").exists());

    // Actual permanent clean removes only verified artifact folders
    let clean_report = clean_entries(&scan_report.entries, DeleteMode::Permanent, false);
    assert!(clean_report.failed.is_empty());
    assert_eq!(clean_report.freed_bytes, 8192 + 4096);
    assert!(!rust_dir.join("target").exists());
    assert!(!py_dir.join(".venv").exists());

    // Project source markers and unverified `docs/build` must remain untouched
    assert!(rust_dir.join("Cargo.toml").exists());
    assert!(py_dir.join("pyproject.toml").exists());
    assert!(docs_dir.join("manual.md").exists());
}
