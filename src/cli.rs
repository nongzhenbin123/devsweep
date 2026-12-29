use crate::cleaner::DeleteMode;
use crate::rules::Ecosystem;
use crate::scanner::ScanOptions;
use clap::{Args, Parser, Subcommand};
use std::path::PathBuf;

#[derive(Debug, Parser)]
#[command(
    name = "devsweep",
    version,
    about = "Fast, safe CLI & TUI cleaner for multi-language build artifacts",
    long_about = "devsweep discovers and cleans heavy build caches (target/, node_modules/, .venv/, etc.)\nacross multi-language workspaces.\n\nRun without a subcommand to launch the non-blocking interactive TUI.\nBy default, directories are moved to your OS Trash / Recycle Bin (disk space is reclaimed once Trash is emptied)."
)]
pub struct Cli {
    /// Directories to scan when launching the interactive TUI directly.
    #[arg(value_name = "PATH")]
    pub paths: Vec<PathBuf>,

    #[command(flatten)]
    pub filter: FilterArgs,

    /// Permanently delete directories instead of moving them to the OS Trash / Recycle Bin.
    #[arg(long, global = true)]
    pub permanent: bool,

    #[command(subcommand)]
    pub command: Option<Commands>,
}

#[derive(Debug, Clone, Args)]
pub struct FilterArgs {
    /// Minimum artifact size to include (e.g. 50MB, 1.5GB, 512KB).
    #[arg(long, value_name = "SIZE", value_parser = parse_size, default_value = "0", global = true)]
    pub min_size: u64,

    /// Only include projects whose source/git activity is at least this old (e.g. 30d, 2w, 90).
    #[arg(long, value_name = "DURATION", value_parser = parse_days, global = true)]
    pub older_than: Option<u64>,

    /// Filter by language/ecosystem (comma-separated, e.g. rust,node,python).
    #[arg(short = 'l', long = "lang", value_delimiter = ',', global = true)]
    pub ecosystems: Vec<Ecosystem>,

    /// Maximum directory depth to traverse.
    #[arg(long, value_name = "DEPTH", global = true)]
    pub max_depth: Option<usize>,

    /// Also scan well-known application directories under the user's home directory
    /// (such as .cursor, .vscode-server, .antigravity, .nvm, AppData).
    #[arg(long, global = true)]
    pub include_home_app_dirs: bool,
}

#[derive(Debug, Subcommand)]
pub enum Commands {
    /// Scan and list cleanable build artifacts without launching the TUI.
    Scan {
        /// Directories to scan (defaults to current directory).
        #[arg(value_name = "PATH")]
        paths: Vec<PathBuf>,

        /// Output scan report as JSON.
        #[arg(long)]
        json: bool,
    },

    /// Non-interactively clean matching build artifacts (supports --dry-run).
    Clean {
        /// Directories to scan (defaults to current directory).
        #[arg(value_name = "PATH")]
        paths: Vec<PathBuf>,

        /// Preview what would be removed without touching disk.
        #[arg(long)]
        dry_run: bool,

        /// Include caution directories such as dist/ and build/ (skipped by default).
        #[arg(long)]
        include_caution: bool,

        /// Skip confirmation prompt (still requires explicit --permanent for permanent delete).
        #[arg(short = 'y', long)]
        yes: bool,

        /// Output clean report as JSON.
        #[arg(long)]
        json: bool,
    },

    /// Print all built-in language artifact detection rules.
    Rules,
}

impl Cli {
    pub fn delete_mode(&self) -> DeleteMode {
        if self.permanent {
            DeleteMode::Permanent
        } else {
            DeleteMode::Trash
        }
    }

    pub fn build_scan_options(&self, sub_paths: &[PathBuf]) -> ScanOptions {
        let roots = if !sub_paths.is_empty() {
            sub_paths.to_vec()
        } else if !self.paths.is_empty() {
            self.paths.clone()
        } else {
            vec![PathBuf::from(".")]
        };

        ScanOptions {
            roots,
            min_size_bytes: self.filter.min_size,
            older_than_days: self.filter.older_than,
            ecosystems: self.filter.ecosystems.clone(),
            max_depth: self.filter.max_depth,
            include_home_app_dirs: self.filter.include_home_app_dirs,
            ..Default::default()
        }
    }
}

/// Parses human-readable byte sizes such as `0`, `512KB`, `100M`, `1.5GB`, `2TiB`.
pub fn parse_size(input: &str) -> Result<u64, String> {
    let trimmed = input.trim();
    if trimmed.is_empty() {
        return Err("size cannot be empty".to_string());
    }

    let split_idx = trimmed
        .find(|c: char| !c.is_ascii_digit() && c != '.')
        .unwrap_or(trimmed.len());

    let (num_part, unit_part) = trimmed.split_at(split_idx);
    let value: f64 = num_part
        .parse()
        .map_err(|_| format!("invalid size number in '{input}'"))?;

    if !value.is_finite() || value < 0.0 {
        return Err(format!("size must be a non-negative number: '{input}'"));
    }

    let multiplier: f64 = match unit_part.trim().to_ascii_lowercase().as_str() {
        "" | "b" => 1.0,
        "k" | "kb" | "kib" => 1024.0,
        "m" | "mb" | "mib" => 1024.0 * 1024.0,
        "g" | "gb" | "gib" => 1024.0 * 1024.0 * 1024.0,
        "t" | "tb" | "tib" => 1024.0 * 1024.0 * 1024.0 * 1024.0,
        other => {
            return Err(format!(
                "unknown size unit '{other}' in '{input}'. Use B, KB, MB, GB, or TB"
            ))
        }
    };

    Ok((value * multiplier).round() as u64)
}

/// Parses an age duration into days (e.g. `30`, `30d`, `2w`, `6m`, `1y`).
pub fn parse_days(input: &str) -> Result<u64, String> {
    let trimmed = input.trim().to_ascii_lowercase();
    if trimmed.is_empty() {
        return Err("duration cannot be empty".to_string());
    }

    let split_idx = trimmed
        .find(|c: char| !c.is_ascii_digit())
        .unwrap_or(trimmed.len());

    let (num_part, unit_part) = trimmed.split_at(split_idx);
    let value: u64 = num_part
        .parse()
        .map_err(|_| format!("invalid duration number in '{input}'"))?;

    let factor: u64 = match unit_part.trim() {
        "" | "d" | "day" | "days" => 1,
        "w" | "wk" | "week" | "weeks" => 7,
        "m" | "mo" | "month" | "months" => 30,
        "y" | "yr" | "year" | "years" => 365,
        other => {
            return Err(format!(
                "unknown duration unit '{other}' in '{input}'. Use d, w, m, or y"
            ))
        }
    };

    value
        .checked_mul(factor)
        .ok_or_else(|| format!("duration overflow in '{input}'"))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parses_human_sizes() {
        assert_eq!(parse_size("0").unwrap(), 0);
        assert_eq!(parse_size("512B").unwrap(), 512);
        assert_eq!(parse_size("2KB").unwrap(), 2048);
        assert_eq!(parse_size("10MB").unwrap(), 10 * 1024 * 1024);
        assert_eq!(
            parse_size("1.5GB").unwrap(),
            (1.5 * 1024.0 * 1024.0 * 1024.0) as u64
        );
        assert!(parse_size("10XB").is_err());
        assert!(parse_size("-5MB").is_err());
    }

    #[test]
    fn parses_age_durations() {
        assert_eq!(parse_days("14").unwrap(), 14);
        assert_eq!(parse_days("30d").unwrap(), 30);
        assert_eq!(parse_days("2w").unwrap(), 14);
        assert_eq!(parse_days("3m").unwrap(), 90);
        assert_eq!(parse_days("1y").unwrap(), 365);
        assert!(parse_days("abc").is_err());
        assert!(parse_days("10h").is_err());
    }
}
