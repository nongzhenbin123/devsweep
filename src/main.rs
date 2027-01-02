use anyhow::{Context, Result};
use clap::Parser;
use devsweep::cleaner::{clean_entries, DeleteMode};
use devsweep::cli::{Cli, Commands};
use devsweep::rules::{RiskLevel, BUILTIN_RULES};
use devsweep::scanner::{scan, ArtifactEntry, ScanReport};
use devsweep::state::{CleanHistory, ProtectedList};
use humansize::{format_size, BINARY};
use std::io::{self, IsTerminal, Write};

fn main() -> Result<()> {
    let cli = Cli::parse();
    let delete_mode = cli.delete_mode();

    match &cli.command {
        Some(Commands::Rules) => {
            print_rules();
            Ok(())
        }
        Some(Commands::Scan { paths, json }) => {
            let protected = ProtectedList::load_default()
                .context("failed to load protected list; aborting scan for safety")?;
            let mut options = cli.build_scan_options(paths);
            options.protected_list = Some(protected);
            let report = scan(&options);
            if *json {
                println!("{}", serde_json::to_string_pretty(&report)?);
            } else {
                print_scan_table(&report);
            }
            Ok(())
        }
        Some(Commands::Clean {
            paths,
            dry_run,
            include_caution,
            yes,
            json,
        }) => {
            let protected = ProtectedList::load_default()
                .context("failed to load protected list; aborting clean for safety")?;
            let mut options = cli.build_scan_options(paths);
            options.protected_list = Some(protected);
            let report = scan(&options);

            let (targets, skipped_caution): (Vec<ArtifactEntry>, Vec<ArtifactEntry>) = report
                .entries
                .iter()
                .cloned()
                .partition(|e| *include_caution || e.risk == RiskLevel::Safe);

            if targets.is_empty() {
                if *json {
                    let clean_report = clean_entries(&[], delete_mode, *dry_run);
                    println!("{}", serde_json::to_string_pretty(&clean_report)?);
                } else if !skipped_caution.is_empty() {
                    println!(
                        "No safe build artifacts found ({} caution director{} such as dist/build or lockfile-less node_modules skipped; pass --include-caution to include).",
                        skipped_caution.len(),
                        if skipped_caution.len() == 1 { "y" } else { "ies" }
                    );
                } else {
                    println!("No cleanable build artifacts found.");
                }
                return Ok(());
            }

            let target_bytes: u64 = targets.iter().map(|e| e.size_bytes).sum();

            if !*json {
                print_entries_table(&targets);
                if !skipped_caution.is_empty() {
                    println!(
                        "Note: Skipped {} caution director{} (e.g. dist/build or lockfile-less node_modules). Pass --include-caution to include them.",
                        skipped_caution.len(),
                        if skipped_caution.len() == 1 { "y" } else { "ies" }
                    );
                }
            }

            if !*dry_run && !*yes && !prompt_confirm(targets.len(), target_bytes, delete_mode)? {
                println!("Cancelled.");
                return Ok(());
            }

            let clean_report = clean_entries(&targets, delete_mode, *dry_run);
            if !*dry_run {
                record_cli_clean_history(&targets, &clean_report);
            }
            if *json {
                println!("{}", serde_json::to_string_pretty(&clean_report)?);
            } else {
                print_clean_summary(&clean_report);
            }
            Ok(())
        }
        None => {
            let mut options = cli.build_scan_options(&[]);
            if io::stdout().is_terminal() && io::stdin().is_terminal() {
                // Non-blocking TUI: launches immediately and streams scan results from a background thread.
                devsweep::tui::run(options, delete_mode)
            } else {
                let protected = ProtectedList::load_default()
                    .context("failed to load protected list; aborting scan for safety")?;
                options.protected_list = Some(protected);
                let report = scan(&options);
                print_scan_table(&report);
                Ok(())
            }
        }
    }
}

fn print_rules() {
    println!(
        "{:<8} {:<15} {:<8} {:<44} DESCRIPTION",
        "LANG", "ARTIFACT DIR", "RISK", "REQUIRED MARKER(S)"
    );
    println!("{}", "-".repeat(108));
    for rule in BUILTIN_RULES {
        let risk = match rule.risk {
            RiskLevel::Safe => "safe",
            RiskLevel::Caution => "caution",
        };
        println!(
            "{:<8} {:<15} {:<8} {:<44} {}",
            rule.ecosystem.display_name(),
            rule.dir_pattern,
            risk,
            truncate(&rule.marker_summary(), 44),
            rule.description
        );
    }
}

fn print_scan_table(report: &ScanReport) {
    if report.entries.is_empty() {
        println!(
            "No cleanable build artifacts found (scanned in {} ms).",
            report.elapsed_ms
        );
    } else {
        print_entries_table(&report.entries);
    }

    let mut notes = Vec::new();
    if report.skipped_protected > 0 {
        notes.push(format!("{} protected skipped", report.skipped_protected));
    }
    if report.skipped_nested_git > 0 {
        notes.push(format!("{} nested .git skipped", report.skipped_nested_git));
    }
    if report.skipped_git_tracked > 0 {
        notes.push(format!(
            "{} git-tracked skipped",
            report.skipped_git_tracked
        ));
    }
    if report.skipped_home_app_dirs > 0 {
        notes.push(format!(
            "{} home app dirs skipped",
            report.skipped_home_app_dirs
        ));
    }
    if report.skipped_symlinks > 0 {
        notes.push(format!(
            "{} symlinks/junctions skipped",
            report.skipped_symlinks
        ));
    }
    if report.skipped_errors > 0 {
        notes.push(format!(
            "{} unreadable paths skipped",
            report.skipped_errors
        ));
    }

    if !report.entries.is_empty() {
        let suffix = if notes.is_empty() {
            String::new()
        } else {
            format!(", {}", notes.join(", "))
        };

        println!(
            "Total: {} artifact director{}, {} total (scanned in {} ms{})",
            report.entries.len(),
            if report.entries.len() == 1 {
                "y"
            } else {
                "ies"
            },
            format_size(report.total_size_bytes, BINARY),
            report.elapsed_ms,
            suffix
        );
    } else if !notes.is_empty() {
        println!("Protected / skipped: {}", notes.join(", "));
    }

    if !report.skipped_items.is_empty() {
        println!("\nSkipped candidate directories for safety:");
        for item in &report.skipped_items {
            println!("  - {}: {}", item.path.display(), item.reason);
        }
    }
}

fn print_entries_table(entries: &[ArtifactEntry]) {
    println!(
        "{:<8} {:<22} {:<18} {:>11} {:>6}  PATH",
        "LANG", "PROJECT", "ARTIFACT", "SIZE", "IDLE"
    );
    println!("{}", "-".repeat(98));

    for entry in entries {
        let artifact = match entry.risk {
            RiskLevel::Safe => entry.artifact_name.clone(),
            RiskLevel::Caution => format!("{} [!]", entry.artifact_name),
        };
        println!(
            "{:<8} {:<22} {:<18} {:>11} {:>5}d  {}",
            entry.ecosystem.display_name(),
            truncate(&entry.project_name, 22),
            truncate(&artifact, 18),
            format_size(entry.size_bytes, BINARY),
            entry.age_days,
            entry.path.display()
        );
    }
    println!("{}", "-".repeat(98));
}

fn print_clean_summary(report: &devsweep::cleaner::CleanReport) {
    let plural = if report.removed.len() == 1 {
        "y"
    } else {
        "ies"
    };

    match (report.dry_run, report.mode) {
        (true, DeleteMode::Trash) => {
            println!(
                "[DRY RUN] Would move {} director{} ({}) to Trash (disk space is reclaimed once Trash is emptied).",
                report.removed.len(),
                plural,
                format_size(report.moved_to_trash_bytes, BINARY)
            );
        }
        (true, DeleteMode::Permanent) => {
            println!(
                "[DRY RUN] Would permanently delete {} director{} and free {} on disk.",
                report.removed.len(),
                plural,
                format_size(report.freed_bytes, BINARY)
            );
        }
        (false, DeleteMode::Trash) => {
            println!(
                "Moved {} director{} ({}) to Trash. Empty your Trash / Recycle Bin to reclaim disk space.",
                report.removed.len(),
                plural,
                format_size(report.moved_to_trash_bytes, BINARY)
            );
        }
        (false, DeleteMode::Permanent) => {
            println!(
                "Permanently deleted {} director{}, freed {} on disk.",
                report.removed.len(),
                plural,
                format_size(report.freed_bytes, BINARY)
            );
        }
    }

    if !report.failed.is_empty() {
        eprintln!(
            "\nFailed to remove {} director{}:",
            report.failed.len(),
            if report.failed.len() == 1 { "y" } else { "ies" }
        );
        for failure in &report.failed {
            eprintln!("  - {}: {}", failure.path.display(), failure.error);
        }
    }
}

fn prompt_confirm(count: usize, bytes: u64, mode: DeleteMode) -> Result<bool> {
    let plural = if count == 1 { "y" } else { "ies" };
    match mode {
        DeleteMode::Trash => {
            print!(
                "\nMove {} director{} ({}) to Trash? (Disk space is freed after emptying Trash) [y/N] ",
                count,
                plural,
                format_size(bytes, BINARY)
            );
            io::stdout().flush()?;
            let mut line = String::new();
            io::stdin().read_line(&mut line)?;
            let answer = line.trim().to_ascii_lowercase();
            Ok(matches!(answer.as_str(), "y" | "yes"))
        }
        DeleteMode::Permanent => {
            print!(
                "\nWARNING: Permanently delete {} director{} ({})? This CANNOT be undone!\nType DELETE to confirm: ",
                count,
                plural,
                format_size(bytes, BINARY)
            );
            io::stdout().flush()?;
            let mut line = String::new();
            io::stdin().read_line(&mut line)?;
            Ok(line.trim().eq_ignore_ascii_case("DELETE"))
        }
    }
}

fn record_cli_clean_history(targets: &[ArtifactEntry], report: &devsweep::cleaner::CleanReport) {
    let Ok(mut history) = CleanHistory::load_default() else {
        return;
    };
    let mode_str = match report.mode {
        DeleteMode::Trash => "trash",
        DeleteMode::Permanent => "permanent",
    };
    let ok_msg = match report.mode {
        DeleteMode::Trash => "已移入回收站",
        DeleteMode::Permanent => "已永久删除",
    };

    for path in &report.removed {
        let size = targets
            .iter()
            .find(|e| &e.path == path)
            .map(|e| e.size_bytes)
            .unwrap_or(0);
        history.push(path.clone(), size, mode_str, true, ok_msg.to_string());
    }
    for failure in &report.failed {
        let size = targets
            .iter()
            .find(|e| e.path == failure.path)
            .map(|e| e.size_bytes)
            .unwrap_or(0);
        history.push(
            failure.path.clone(),
            size,
            mode_str,
            false,
            failure.error.clone(),
        );
    }
    let _ = history.save_default();
}

fn truncate(s: &str, max_chars: usize) -> String {
    let count = s.chars().count();
    if count <= max_chars {
        s.to_string()
    } else if max_chars <= 1 {
        s.chars().take(max_chars).collect()
    } else {
        let mut out: String = s.chars().take(max_chars - 1).collect();
        out.push('…');
        out
    }
}
