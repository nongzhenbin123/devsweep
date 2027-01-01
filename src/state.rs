use crate::safety::same_path;
use anyhow::{Context, Result};
use serde::{Deserialize, Serialize};
use std::fs;
use std::path::{Path, PathBuf};
use std::time::{SystemTime, UNIX_EPOCH};

const MAX_HISTORY_RECORDS: usize = 500;

/// Returns the default directory for persisting `devsweep` state (`protected.json`,
/// `history.json`, `gui_prefs.json`).
///
/// Honors `DEVSWEEP_DATA_DIR` if set (useful for portable mode and isolated tests).
pub fn default_data_dir() -> Option<PathBuf> {
    if let Some(custom) = std::env::var_os("DEVSWEEP_DATA_DIR") {
        if !custom.is_empty() {
            return Some(PathBuf::from(custom));
        }
    }

    #[cfg(target_os = "windows")]
    {
        if let Some(appdata) = std::env::var_os("APPDATA") {
            if !appdata.is_empty() {
                return Some(PathBuf::from(appdata).join("devsweep"));
            }
        }
        std::env::var_os("USERPROFILE")
            .filter(|v| !v.is_empty())
            .map(|home| PathBuf::from(home).join(".devsweep"))
    }

    #[cfg(target_os = "macos")]
    {
        std::env::var_os("HOME")
            .filter(|v| !v.is_empty())
            .map(|home| {
                PathBuf::from(home)
                    .join("Library")
                    .join("Application Support")
                    .join("devsweep")
            })
    }

    #[cfg(all(unix, not(target_os = "macos")))]
    {
        if let Some(xdg) = std::env::var_os("XDG_DATA_HOME") {
            if !xdg.is_empty() {
                return Some(PathBuf::from(xdg).join("devsweep"));
            }
        }
        std::env::var_os("HOME")
            .filter(|v| !v.is_empty())
            .map(|home| PathBuf::from(home).join(".local/share/devsweep"))
    }
}

pub fn default_protected_list_path() -> Option<PathBuf> {
    default_data_dir().map(|d| d.join("protected.json"))
}

pub fn default_history_path() -> Option<PathBuf> {
    default_data_dir().map(|d| d.join("history.json"))
}

pub fn default_gui_prefs_path() -> Option<PathBuf> {
    default_data_dir().map(|d| d.join("gui_prefs.json"))
}

/// A project (or directory) explicitly protected from ever being cleaned.
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct ProtectedEntry {
    pub path: PathBuf,
    pub added_at_unix: u64,
    #[serde(default)]
    pub added_at_display: String,
}

/// Persisted list of protected project directories ("never clean this project").
#[derive(Debug, Clone, Default, Serialize, Deserialize)]
pub struct ProtectedList {
    pub entries: Vec<ProtectedEntry>,
}

impl ProtectedList {
    /// Loads the protected list from `path`. Returns an empty list if the file does not exist.
    /// Returns an `Err` if the file exists but cannot be read or parsed (fail-closed safety).
    pub fn load_from(path: &Path) -> Result<Self> {
        if !path.exists() {
            return Ok(Self::default());
        }
        let raw = fs::read_to_string(path)
            .with_context(|| format!("failed to read protected list '{}'", path.display()))?;
        let list: Self = serde_json::from_str(&raw)
            .with_context(|| format!("failed to parse protected list '{}'", path.display()))?;
        Ok(list)
    }

    pub fn load_default() -> Result<Self> {
        let Some(path) = default_protected_list_path() else {
            return Ok(Self::default());
        };
        Self::load_from(&path)
    }

    pub fn save_to(&self, path: &Path) -> Result<()> {
        write_json_atomic(path, self)
    }

    pub fn save_default(&self) -> Result<()> {
        let path = default_protected_list_path()
            .context("could not determine default path for protected list")?;
        self.save_to(&path)
    }

    /// Adds `project_root` to the protected list. Returns `true` if newly added.
    pub fn add(&mut self, project_root: PathBuf) -> bool {
        let normalized = normalize_stored_path(&project_root);
        if self.entries.iter().any(|e| same_path(&e.path, &normalized)) {
            return false;
        }
        let now = now_unix_secs();
        self.entries.push(ProtectedEntry {
            path: normalized,
            added_at_unix: now,
            added_at_display: format_unix_utc(now),
        });
        true
    }

    /// Removes `target` from the protected list. Returns `true` if an entry was removed.
    pub fn remove(&mut self, target: &Path) -> bool {
        let before = self.entries.len();
        self.entries.retain(|e| !same_path(&e.path, target));
        self.entries.len() != before
    }

    /// Returns the matching `ProtectedEntry` if `candidate` is equal to or inside any
    /// protected project directory.
    pub fn matching_entry(&self, candidate: &Path) -> Option<&ProtectedEntry> {
        self.entries
            .iter()
            .find(|entry| path_is_equal_or_descendant(candidate, &entry.path))
    }

    pub fn is_protected(&self, candidate: &Path) -> bool {
        self.matching_entry(candidate).is_some()
    }
}

/// A single recorded clean operation (whether succeeded or failed).
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct HistoryRecord {
    pub timestamp_unix: u64,
    pub timestamp_display: String,
    pub path: PathBuf,
    pub size_bytes: u64,
    pub mode: String,
    pub success: bool,
    pub result: String,
}

/// Persisted log of past clean operations (newest first).
#[derive(Debug, Clone, Default, Serialize, Deserialize)]
pub struct CleanHistory {
    pub records: Vec<HistoryRecord>,
}

impl CleanHistory {
    pub fn load_from(path: &Path) -> Result<Self> {
        if !path.exists() {
            return Ok(Self::default());
        }
        let raw = fs::read_to_string(path)
            .with_context(|| format!("failed to read clean history '{}'", path.display()))?;
        let history: Self = serde_json::from_str(&raw)
            .with_context(|| format!("failed to parse clean history '{}'", path.display()))?;
        Ok(history)
    }

    pub fn load_default() -> Result<Self> {
        let Some(path) = default_history_path() else {
            return Ok(Self::default());
        };
        Self::load_from(&path)
    }

    pub fn save_to(&self, path: &Path) -> Result<()> {
        write_json_atomic(path, self)
    }

    pub fn save_default(&self) -> Result<()> {
        let path =
            default_history_path().context("could not determine default path for clean history")?;
        self.save_to(&path)
    }

    /// Inserts a new clean history record at the front (newest first), capping total entries.
    pub fn push(
        &mut self,
        path: PathBuf,
        size_bytes: u64,
        mode: &str,
        success: bool,
        result: String,
    ) {
        let now = now_unix_secs();
        self.records.insert(
            0,
            HistoryRecord {
                timestamp_unix: now,
                timestamp_display: format_unix_utc(now),
                path,
                size_bytes,
                mode: mode.to_string(),
                success,
                result,
            },
        );
        if self.records.len() > MAX_HISTORY_RECORDS {
            self.records.truncate(MAX_HISTORY_RECORDS);
        }
    }

    pub fn clear(&mut self) {
        self.records.clear();
    }
}

/// Persisted GUI user preferences (remembered last folder).
#[derive(Debug, Clone, Default, Serialize, Deserialize, PartialEq, Eq)]
pub struct GuiPrefs {
    pub last_folder: Option<PathBuf>,
}

impl GuiPrefs {
    pub fn load_from(path: &Path) -> Result<Self> {
        if !path.exists() {
            return Ok(Self::default());
        }
        let raw = fs::read_to_string(path)
            .with_context(|| format!("failed to read GUI prefs '{}'", path.display()))?;
        let prefs: Self = serde_json::from_str(&raw)
            .with_context(|| format!("failed to parse GUI prefs '{}'", path.display()))?;
        Ok(prefs)
    }

    pub fn load_default() -> Result<Self> {
        let Some(path) = default_gui_prefs_path() else {
            return Ok(Self::default());
        };
        Self::load_from(&path)
    }

    pub fn save_to(&self, path: &Path) -> Result<()> {
        write_json_atomic(path, self)
    }

    pub fn save_default(&self) -> Result<()> {
        let path =
            default_gui_prefs_path().context("could not determine default path for GUI prefs")?;
        self.save_to(&path)
    }
}

/// Returns `true` if `candidate` equals `base` or is nested inside `base`.
/// Handles canonical paths and case-insensitive matching on Windows.
pub fn path_is_equal_or_descendant(candidate: &Path, base: &Path) -> bool {
    if same_path(candidate, base) {
        return true;
    }

    let cand_norm = comparable_path(candidate);
    let base_norm = comparable_path(base);

    if cand_norm.starts_with(&base_norm) {
        return true;
    }

    #[cfg(windows)]
    {
        let c = strip_verbatim_prefix(&cand_norm).to_ascii_lowercase();
        let b = strip_verbatim_prefix(&base_norm).to_ascii_lowercase();
        if c == b {
            return true;
        }
        let b_with_sep = if b.ends_with('\\') || b.ends_with('/') {
            b
        } else {
            format!("{b}\\")
        };
        c.replace('/', "\\")
            .starts_with(&b_with_sep.replace('/', "\\"))
    }

    #[cfg(not(windows))]
    {
        false
    }
}

fn comparable_path(path: &Path) -> PathBuf {
    fs::canonicalize(path).unwrap_or_else(|_| path.to_path_buf())
}

fn normalize_stored_path(path: &Path) -> PathBuf {
    let canon = fs::canonicalize(path).unwrap_or_else(|_| path.to_path_buf());
    #[cfg(windows)]
    {
        let s = canon.to_string_lossy();
        if let Some(stripped) = s.strip_prefix(r"\\?\") {
            return PathBuf::from(stripped);
        }
    }
    canon
}

#[cfg(windows)]
fn strip_verbatim_prefix(path: &Path) -> String {
    let s = path.to_string_lossy();
    s.strip_prefix(r"\\?\").unwrap_or(&s).to_string()
}

fn write_json_atomic<T: Serialize>(path: &Path, value: &T) -> Result<()> {
    if let Some(parent) = path.parent() {
        fs::create_dir_all(parent)
            .with_context(|| format!("failed to create directory '{}'", parent.display()))?;
    }
    let json = serde_json::to_string_pretty(value)?;
    let tmp = path.with_extension("json.tmp");
    fs::write(&tmp, json)
        .with_context(|| format!("failed to write temporary file '{}'", tmp.display()))?;
    fs::rename(&tmp, path)
        .with_context(|| format!("failed to replace '{}' atomically", path.display()))?;
    Ok(())
}

pub fn now_unix_secs() -> u64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_secs())
        .unwrap_or(0)
}

/// Formats a Unix timestamp in seconds as `YYYY-MM-DD HH:MM:SS UTC` without external dependencies.
pub fn format_unix_utc(secs: u64) -> String {
    let days = (secs / 86_400) as i64;
    let rem = secs % 86_400;
    let hour = rem / 3_600;
    let minute = (rem % 3_600) / 60;
    let second = rem % 60;

    let (year, month, day) = civil_from_days(days);
    format!("{year:04}-{month:02}-{day:02} {hour:02}:{minute:02}:{second:02} UTC")
}

/// Howard Hinnant's civil-from-days algorithm (days since 1970-01-01).
fn civil_from_days(days_since_epoch: i64) -> (i64, u32, u32) {
    let z = days_since_epoch + 719_468;
    let era = if z >= 0 { z } else { z - 146_096 } / 146_097;
    let doe = (z - era * 146_097) as u64;
    let yoe = (doe - doe / 1_460 + doe / 36_524 - doe / 146_096) / 365;
    let y = yoe as i64 + era * 400;
    let doy = doe - (365 * yoe + yoe / 4 - yoe / 100);
    let mp = (5 * doy + 2) / 153;
    let d = doy - (153 * mp + 2) / 5 + 1;
    let m = if mp < 10 { mp + 3 } else { mp - 9 };
    let year = y + i64::from(m <= 2);
    (year, m as u32, d as u32)
}

#[cfg(test)]
mod tests {
    use super::*;
    use tempfile::tempdir;

    #[test]
    fn protected_list_roundtrips_and_matches_descendants() {
        let dir = tempdir().unwrap();
        let store = dir.path().join("protected.json");
        let project = dir.path().join("my-important-app");
        let artifact = project.join("target");
        let other = dir.path().join("my-important-app-2/target");
        fs::create_dir_all(&artifact).unwrap();
        fs::create_dir_all(&other).unwrap();

        let mut list = ProtectedList::default();
        assert!(list.add(project.clone()));
        assert!(
            !list.add(project.clone()),
            "duplicate add should return false"
        );
        list.save_to(&store).unwrap();

        let loaded = ProtectedList::load_from(&store).unwrap();
        assert!(loaded.is_protected(&project));
        assert!(loaded.is_protected(&artifact));
        assert!(
            !loaded.is_protected(&other),
            "prefix-similar sibling project must not match"
        );

        let mut loaded = loaded;
        assert!(loaded.remove(&project));
        assert!(!loaded.is_protected(&artifact));
    }

    #[test]
    fn clean_history_records_and_persists_newest_first() {
        let dir = tempdir().unwrap();
        let store = dir.path().join("history.json");

        let mut history = CleanHistory::default();
        history.push(
            dir.path().join("a/target"),
            1024,
            "trash",
            true,
            "已移入回收站".to_string(),
        );
        history.push(
            dir.path().join("b/node_modules"),
            2048,
            "trash",
            false,
            "permission denied".to_string(),
        );
        history.save_to(&store).unwrap();

        let loaded = CleanHistory::load_from(&store).unwrap();
        assert_eq!(loaded.records.len(), 2);
        assert_eq!(loaded.records[0].size_bytes, 2048);
        assert!(!loaded.records[0].success);
        assert_eq!(loaded.records[1].size_bytes, 1024);
        assert!(loaded.records[1].success);
    }

    #[test]
    fn gui_prefs_roundtrips_last_folder() {
        let dir = tempdir().unwrap();
        let store = dir.path().join("gui_prefs.json");

        let prefs = GuiPrefs {
            last_folder: Some(dir.path().to_path_buf()),
        };
        prefs.save_to(&store).unwrap();

        let loaded = GuiPrefs::load_from(&store).unwrap();
        assert_eq!(loaded, prefs);
    }

    #[test]
    fn formats_unix_epoch_and_known_date() {
        assert_eq!(format_unix_utc(0), "1970-01-01 00:00:00 UTC");
        assert_eq!(format_unix_utc(1_704_067_200), "2024-01-01 00:00:00 UTC");
    }
}
