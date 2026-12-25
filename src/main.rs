use anyhow::Result;
use clap::Parser;
use devsweep::cleaner::{clean_entries, DeleteMode};
use devsweep::cli::{Cli, Commands};
use devsweep::rules::BUILTIN_RULES;
use devsweep::scanner::{scan, ScanReport};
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
            let options = cli.build_scan_options(paths);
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
            yes,
            json,
        }) => {
            let options = cli.build_scan_options(paths);
            let report = scan(&options);

            if report.entries.is_empty() {
                if *json {
                    let clean_report = clean_entries(&[], delete_mode, *dry_run);
                    println!("{}", serde_json::to_string_pretty(&clean_report)?);
                } else {
                    println!("No cleanable build artifacts found.");
                }
                return Ok(());
            }

            if !*json {
                print_scan_table(&report);
            }

            if !*dry_run
                && !*yes
                && !prompt_confirm(report.entries.len(), report.total_size_bytes, delete_mode)?
            {
                println!("Cancelled.");
                return Ok(());
            }

            let clean_report = clean_entries(&report.entries, delete_mode, *dry_run);
            if *json {
                println!("{}", serde_json::to_string_pretty(&clean_report)?);
            } else {
                print_clean_summary(&clean_report);
            }
            Ok(())
        }
        None => {
            let options = cli.build_scan_options(&[]);
            let report = scan(&options);

            if io::stdout().is_terminal() && io::stdin().is_terminal() {
                devsweep::tui::run(options, delete_mode, report)
            } else {
                // Gracefully fall back to table output when stdout/stdin is piped.
                print_scan_table(&report);
                Ok(())
            }
        }
    }
}

fn print_rules() {
    println!(
        "{:<8} {:<16} {:<36} {}",
        "LANG", "ARTIFACT DIR", "REQUIRED SIBLING MARKER(S)", "DESCRIPTION"
    );
    println!("{}", "-".repeat(88));
    for rule in BUILTIN_RULES {
        println!(
            "{:<8} {:<16} {:<36} {}",
            rule.ecosystem.display_name(),
            rule.dir_pattern,
            rule.markers.join(", "),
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
        return;
    }

    println!(
        "{:<8} {:<22} {:<16} {:>11} {:>6}  {}",
        "LANG", "PROJECT", "ARTIFACT", "SIZE", "IDLE", "PATH"
    );
    println!("{}", "-".repeat(96));

    for entry in &report.entries {
        println!(
            "{:<8} {:<22} {:<16} {:>11} {:>5}d  {}",
            entry.ecosystem.display_name(),
            truncate(&entry.project_name, 22),
            truncate(&entry.artifact_name, 16),
            format_size(entry.size_bytes, BINARY),
            entry.age_days,
            entry.path.display()
        );
    }

    println!("{}", "-".repeat(96));
    println!(
        "Total: {} artifact director{}, {} reclaimable (scanned in {} ms{})",
        report.entries.len(),
        if report.entries.len() == 1 { "y" } else { "ies" },
        format_size(report.total_size_bytes, BINARY),
        report.elapsed_ms,
        if report.skipped_errors > 0 {
            format!(", {} unreadable paths skipped", report.skipped_errors)
        } else {
            String::new()
        }
    );
}

fn print_clean_summary(report: &devsweep::cleaner::CleanReport) {
    let prefix = if report.dry_run {
        "[DRY RUN] Would clean"
    } else {
        "Cleaned"
    };

    println!(
        "{} {} director{} ({}) via {}.",
        prefix,
        report.removed.len(),
        if report.removed.len() == 1 { "y" } else { "ies" },
        format_size(report.freed_bytes, BINARY),
        report.mode.label()
    );

    if !report.failed.is_empty() {
        eprintln!("\nFailed to remove {} director{}:", report.failed.len(), if report.failed.len() == 1 { "y" } else { "ies" });
        for failure in &report.failed {
            eprintln!("  - {}: {}", failure.path.display(), failure.error);
        }
    }
}

fn prompt_confirm(count: usize, bytes: u64, mode: DeleteMode) -> Result<bool> {
    print!(
        "\nProceed to remove {} director{} ({}) via {}? [y/N] ",
        count,
        if count == 1 { "y" } else { "ies" },
        format_size(bytes, BINARY),
        mode.label()
    );
    io::stdout().flush()?;

    let mut line = String::new();
    io::stdin().read_line(&mut line)?;
    let answer = line.trim().to_ascii_lowercase();
    Ok(matches!(answer.as_str(), "y" | "yes"))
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
