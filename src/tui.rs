use crate::cleaner::{clean_single_entry, DeleteMode};
use crate::rules::{Ecosystem, RiskLevel};
use crate::scanner::{scan_streaming, ArtifactEntry, ScanEvent, ScanOptions, ScanSummary};
use anyhow::Result;
use crossterm::event::{self, Event, KeyCode, KeyEvent, KeyEventKind, KeyModifiers};
use crossterm::execute;
use crossterm::terminal::{
    disable_raw_mode, enable_raw_mode, EnterAlternateScreen, LeaveAlternateScreen,
};
use humansize::{format_size, BINARY};
use ratatui::backend::CrosstermBackend;
use ratatui::layout::{Constraint, Direction, Layout, Rect};
use ratatui::style::{Color, Modifier, Style};
use ratatui::text::{Line, Span};
use ratatui::widgets::{Block, Borders, Cell, Clear, Paragraph, Row, Table, TableState, Wrap};
use ratatui::{Frame, Terminal};
use std::collections::HashSet;
use std::io::{self, Stdout};
use std::path::PathBuf;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::mpsc::{self, Receiver};
use std::sync::Arc;
use std::thread;
use std::time::Duration;

const SPINNER: &[&str] = &["⠋", "⠙", "⠹", "⠸", "⠼", "⠴", "⠦", "⠧", "⠇", "⠏"];

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum SortBy {
    SizeDesc,
    AgeDesc,
    PathAsc,
}

impl SortBy {
    fn next(self) -> Self {
        match self {
            SortBy::SizeDesc => SortBy::AgeDesc,
            SortBy::AgeDesc => SortBy::PathAsc,
            SortBy::PathAsc => SortBy::SizeDesc,
        }
    }

    fn label(self) -> &'static str {
        match self {
            SortBy::SizeDesc => "Size ↓",
            SortBy::AgeDesc => "Idle ↓",
            SortBy::PathAsc => "Path ↑",
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum InputMode {
    Normal,
    Filtering,
    ConfirmTrash,
    ConfirmPermanent,
}

enum CleanEvent {
    Progress {
        current: usize,
        total: usize,
        label: String,
    },
    Removed {
        path: PathBuf,
        bytes: u64,
        mode: DeleteMode,
    },
    Failed {
        path: PathBuf,
        error: String,
    },
    Finished {
        removed_count: usize,
        failed_count: usize,
        bytes: u64,
        mode: DeleteMode,
        first_error: Option<String>,
    },
}

struct App {
    options: ScanOptions,
    default_mode: DeleteMode,
    entries: Vec<ArtifactEntry>,
    selected: HashSet<PathBuf>,
    table_state: TableState,
    sort_by: SortBy,
    filter_query: String,
    confirm_input: String,
    input_mode: InputMode,

    // Background scan state
    scanning: bool,
    scanned_dirs: usize,
    scan_summary: ScanSummary,
    scan_rx: Option<Receiver<ScanEvent>>,
    scan_cancel: Arc<AtomicBool>,

    // Background clean state
    cleaning: bool,
    clean_rx: Option<Receiver<CleanEvent>>,
    moved_to_trash_total: u64,
    permanently_freed_total: u64,

    tick: usize,
    status_message: String,
    should_quit: bool,
}

impl App {
    fn new(options: ScanOptions, default_mode: DeleteMode) -> Self {
        let mut app = Self {
            options,
            default_mode,
            entries: Vec::new(),
            selected: HashSet::new(),
            table_state: TableState::default(),
            sort_by: SortBy::SizeDesc,
            filter_query: String::new(),
            confirm_input: String::new(),
            input_mode: InputMode::Normal,
            scanning: false,
            scanned_dirs: 0,
            scan_summary: ScanSummary::default(),
            scan_rx: None,
            scan_cancel: Arc::new(AtomicBool::new(false)),
            cleaning: false,
            clean_rx: None,
            moved_to_trash_total: 0,
            permanently_freed_total: 0,
            tick: 0,
            status_message: "Starting background scan...".to_string(),
            should_quit: false,
        };
        app.start_background_scan();
        app
    }

    fn start_background_scan(&mut self) {
        // Cancel any previous background scan cleanly.
        self.scan_cancel.store(true, Ordering::Relaxed);
        self.entries.clear();
        self.selected.clear();
        self.table_state.select(None);
        self.scanned_dirs = 0;
        self.scan_summary = ScanSummary::default();
        self.scanning = true;
        self.status_message = "Scanning workspace in background...".to_string();

        let (tx, rx) = mpsc::channel();
        let cancel = Arc::new(AtomicBool::new(false));
        let cancel_worker = Arc::clone(&cancel);
        let opts = self.options.clone();

        thread::spawn(move || {
            scan_streaming(&opts, &tx, &cancel_worker);
        });

        self.scan_rx = Some(rx);
        self.scan_cancel = cancel;
    }

    fn start_background_clean(&mut self, mode: DeleteMode) {
        let targets = self.selected_entries();
        if targets.is_empty() {
            self.input_mode = InputMode::Normal;
            return;
        }

        self.cleaning = true;
        self.input_mode = InputMode::Normal;
        self.confirm_input.clear();
        self.status_message = format!(
            "{} {} director{} in background...",
            if mode == DeleteMode::Trash {
                "Moving to Trash"
            } else {
                "Permanently deleting"
            },
            targets.len(),
            if targets.len() == 1 { "y" } else { "ies" }
        );

        let (tx, rx) = mpsc::channel();
        thread::spawn(move || {
            let total = targets.len();
            let mut removed_count = 0usize;
            let mut failed_count = 0usize;
            let mut total_bytes = 0u64;
            let mut first_error = None;

            for (idx, entry) in targets.into_iter().enumerate() {
                let label = format!("{}/{}", entry.project_name, entry.artifact_name);
                let _ = tx.send(CleanEvent::Progress {
                    current: idx + 1,
                    total,
                    label,
                });

                match clean_single_entry(&entry, mode, false) {
                    Ok(bytes) => {
                        removed_count += 1;
                        total_bytes = total_bytes.saturating_add(bytes);
                        let _ = tx.send(CleanEvent::Removed {
                            path: entry.path,
                            bytes,
                            mode,
                        });
                    }
                    Err(err) => {
                        failed_count += 1;
                        let err_msg = format!("{}: {err}", entry.path.display());
                        if first_error.is_none() {
                            first_error = Some(err_msg.clone());
                        }
                        let _ = tx.send(CleanEvent::Failed {
                            path: entry.path,
                            error: err_msg,
                        });
                    }
                }
            }

            let _ = tx.send(CleanEvent::Finished {
                removed_count,
                failed_count,
                bytes: total_bytes,
                mode,
                first_error,
            });
        });

        self.clean_rx = Some(rx);
    }

    fn poll_background_events(&mut self) {
        let mut newly_added = false;

        if let Some(rx) = &self.scan_rx {
            let mut finished = false;
            while let Ok(ev) = rx.try_recv() {
                match ev {
                    ScanEvent::Found(entry) => {
                        self.entries.push(entry);
                        newly_added = true;
                    }
                    ScanEvent::Skipped(item) => {
                        self.status_message =
                            format!("Skipped {}: {}", item.path.display(), item.reason);
                    }
                    ScanEvent::Progress { scanned_dirs, .. } => {
                        self.scanned_dirs = scanned_dirs;
                    }
                    ScanEvent::Finished(summary) => {
                        self.scan_summary = summary;
                        self.scanning = false;
                        finished = true;
                        if self.entries.is_empty() {
                            self.status_message = format!(
                                "Scan finished in {} ms: no cleanable artifacts found.",
                                self.scan_summary.elapsed_ms
                            );
                        } else {
                            self.status_message = format!(
                                "Scan complete: {} items ({}) in {} ms. Space=select, d=Trash, D=Permanent Delete.",
                                self.entries.len(),
                                format_size(self.total_bytes(), BINARY),
                                self.scan_summary.elapsed_ms
                            );
                        }
                    }
                }
            }
            if finished {
                self.scan_rx = None;
            }
        }

        if newly_added {
            let highlighted_path = self.current_highlighted_path();
            self.apply_sort();
            self.restore_highlight(highlighted_path);
        }

        let mut clean_events = Vec::new();
        if let Some(rx) = &self.clean_rx {
            while let Ok(ev) = rx.try_recv() {
                clean_events.push(ev);
            }
        }

        let mut clean_finished = false;
        for ev in clean_events {
            match ev {
                CleanEvent::Progress {
                    current,
                    total,
                    label,
                } => {
                    self.status_message = format!("Processing [{current}/{total}]: {label} ...");
                }
                CleanEvent::Removed { path, bytes, mode } => {
                    self.entries.retain(|e| e.path != path);
                    self.selected.remove(&path);
                    match mode {
                        DeleteMode::Trash => {
                            self.moved_to_trash_total =
                                self.moved_to_trash_total.saturating_add(bytes);
                        }
                        DeleteMode::Permanent => {
                            self.permanently_freed_total =
                                self.permanently_freed_total.saturating_add(bytes);
                        }
                    }
                    self.clamp_selection();
                }
                CleanEvent::Failed { path, error } => {
                    self.selected.remove(&path);
                    self.status_message = format!("Skipped failed target: {error}");
                }
                CleanEvent::Finished {
                    removed_count,
                    failed_count,
                    bytes,
                    mode,
                    first_error,
                } => {
                    self.cleaning = false;
                    clean_finished = true;
                    let action_desc = match mode {
                        DeleteMode::Trash => format!(
                            "Moved {} dir(s) ({}) to Trash (empty Trash to reclaim disk space)",
                            removed_count,
                            format_size(bytes, BINARY)
                        ),
                        DeleteMode::Permanent => format!(
                            "Permanently deleted {} dir(s), freed {} on disk",
                            removed_count,
                            format_size(bytes, BINARY)
                        ),
                    };
                    if failed_count == 0 {
                        self.status_message = format!("{action_desc}.");
                    } else {
                        self.status_message = format!(
                            "{action_desc}; {failed_count} failed ({}).",
                            first_error.unwrap_or_default()
                        );
                    }
                }
            }
        }
        if clean_finished {
            self.clean_rx = None;
        }
    }

    fn current_highlighted_path(&self) -> Option<PathBuf> {
        let visible = self.visible_indices();
        let pos = self.table_state.selected()?;
        let &idx = visible.get(pos)?;
        Some(self.entries[idx].path.clone())
    }

    fn restore_highlight(&mut self, previous_path: Option<PathBuf>) {
        let visible = self.visible_indices();
        if visible.is_empty() {
            self.table_state.select(None);
            return;
        }
        if let Some(prev) = previous_path {
            if let Some(pos) = visible
                .iter()
                .position(|&idx| self.entries[idx].path == prev)
            {
                self.table_state.select(Some(pos));
                return;
            }
        }
        if self.table_state.selected().is_none() {
            self.table_state.select(Some(0));
        } else {
            self.clamp_selection();
        }
    }

    fn apply_sort(&mut self) {
        match self.sort_by {
            SortBy::SizeDesc => self.entries.sort_by(|a, b| {
                b.size_bytes
                    .cmp(&a.size_bytes)
                    .then_with(|| a.path.cmp(&b.path))
            }),
            SortBy::AgeDesc => self.entries.sort_by(|a, b| {
                b.age_days
                    .cmp(&a.age_days)
                    .then_with(|| b.size_bytes.cmp(&a.size_bytes))
            }),
            SortBy::PathAsc => self.entries.sort_by(|a, b| a.path.cmp(&b.path)),
        }
    }

    fn visible_indices(&self) -> Vec<usize> {
        let query = self.filter_query.trim().to_ascii_lowercase();
        self.entries
            .iter()
            .enumerate()
            .filter(|(_, e)| {
                if query.is_empty() {
                    return true;
                }
                e.project_name.to_ascii_lowercase().contains(&query)
                    || e.artifact_name.to_ascii_lowercase().contains(&query)
                    || e.ecosystem.as_str().contains(&query)
                    || e.ecosystem
                        .display_name()
                        .to_ascii_lowercase()
                        .contains(&query)
                    || e.path
                        .to_string_lossy()
                        .to_ascii_lowercase()
                        .contains(&query)
            })
            .map(|(i, _)| i)
            .collect()
    }

    fn clamp_selection(&mut self) {
        let visible_len = self.visible_indices().len();
        if visible_len == 0 {
            self.table_state.select(None);
        } else {
            let cur = self.table_state.selected().unwrap_or(0);
            self.table_state.select(Some(cur.min(visible_len - 1)));
        }
    }

    fn move_down(&mut self) {
        let len = self.visible_indices().len();
        if len == 0 {
            return;
        }
        let next = match self.table_state.selected() {
            Some(i) if i + 1 < len => i + 1,
            Some(_) | None => 0,
        };
        self.table_state.select(Some(next));
    }

    fn move_up(&mut self) {
        let len = self.visible_indices().len();
        if len == 0 {
            return;
        }
        let prev = match self.table_state.selected() {
            Some(0) | None => len - 1,
            Some(i) => i - 1,
        };
        self.table_state.select(Some(prev));
    }

    fn toggle_current(&mut self) {
        let visible = self.visible_indices();
        let Some(pos) = self.table_state.selected() else {
            return;
        };
        let Some(&idx) = visible.get(pos) else {
            return;
        };
        let path = self.entries[idx].path.clone();
        let is_caution = self.entries[idx].risk == RiskLevel::Caution;
        if !self.selected.remove(&path) {
            self.selected.insert(path);
            if is_caution {
                self.status_message =
                    "Selected a [caution] directory (e.g. dist/build or lockfile-less node_modules). Double-check before cleaning."
                        .to_string();
            }
        }
        self.move_down();
    }

    /// Toggles all visible SAFE directories. Caution directories (`dist/`, `build/`) are never
    /// bulk-selected and must be explicitly toggled with Space.
    fn toggle_all_safe_visible(&mut self) {
        let visible = self.visible_indices();
        if visible.is_empty() {
            return;
        }

        let safe_indices: Vec<usize> = visible
            .iter()
            .copied()
            .filter(|&idx| self.entries[idx].risk == RiskLevel::Safe)
            .collect();
        let caution_count = visible.len() - safe_indices.len();

        let all_safe_selected = !safe_indices.is_empty()
            && safe_indices
                .iter()
                .all(|&idx| self.selected.contains(&self.entries[idx].path));

        if all_safe_selected {
            for idx in safe_indices {
                self.selected.remove(&self.entries[idx].path);
            }
            self.status_message = "Deselected all safe artifacts.".to_string();
        } else {
            for idx in safe_indices {
                self.selected.insert(self.entries[idx].path.clone());
            }
            if caution_count > 0 {
                self.status_message = format!(
                    "Selected all safe artifacts ({caution_count} caution dir(s) left unchecked; press Space to select individually)."
                );
            } else {
                self.status_message = "Selected all visible safe artifacts.".to_string();
            }
        }
    }

    fn selected_entries(&self) -> Vec<ArtifactEntry> {
        self.entries
            .iter()
            .filter(|e| self.selected.contains(&e.path))
            .cloned()
            .collect()
    }

    fn selected_summary(&self) -> (usize, u64) {
        let mut count = 0usize;
        let mut bytes = 0u64;
        for entry in &self.entries {
            if self.selected.contains(&entry.path) {
                count += 1;
                bytes = bytes.saturating_add(entry.size_bytes);
            }
        }
        (count, bytes)
    }

    fn total_bytes(&self) -> u64 {
        self.entries.iter().map(|e| e.size_bytes).sum()
    }

    fn handle_key(&mut self, key: KeyEvent) {
        // On Windows, crossterm emits both Press and Release events.
        if key.kind != KeyEventKind::Press {
            return;
        }

        if key.modifiers.contains(KeyModifiers::CONTROL) && key.code == KeyCode::Char('c') {
            self.scan_cancel.store(true, Ordering::Relaxed);
            self.should_quit = true;
            return;
        }

        match self.input_mode {
            InputMode::Normal => self.handle_normal_key(key.code),
            InputMode::Filtering => self.handle_filter_key(key.code),
            InputMode::ConfirmTrash => self.handle_confirm_trash_key(key.code),
            InputMode::ConfirmPermanent => self.handle_confirm_permanent_key(key.code),
        }
    }

    fn handle_normal_key(&mut self, code: KeyCode) {
        match code {
            KeyCode::Char('q') | KeyCode::Esc => {
                if !self.filter_query.is_empty() && code == KeyCode::Esc {
                    self.filter_query.clear();
                    self.clamp_selection();
                } else {
                    self.scan_cancel.store(true, Ordering::Relaxed);
                    self.should_quit = true;
                }
            }
            KeyCode::Down | KeyCode::Char('j') => self.move_down(),
            KeyCode::Up | KeyCode::Char('k') => self.move_up(),
            KeyCode::Char(' ') => {
                if !self.cleaning {
                    self.toggle_current();
                }
            }
            KeyCode::Char('a') => {
                if !self.cleaning {
                    self.toggle_all_safe_visible();
                }
            }
            KeyCode::Char('s') => {
                let prev = self.current_highlighted_path();
                self.sort_by = self.sort_by.next();
                self.apply_sort();
                self.restore_highlight(prev);
                self.status_message = format!("Sorted by {}.", self.sort_by.label());
            }
            KeyCode::Char('/') => {
                self.input_mode = InputMode::Filtering;
            }
            KeyCode::Char('r') => {
                if !self.cleaning {
                    self.start_background_scan();
                }
            }
            KeyCode::Char('d') | KeyCode::Enter => {
                if self.cleaning {
                    return;
                }
                if self.selected.is_empty() {
                    self.status_message =
                        "Nothing selected. Press Space to select directories first.".to_string();
                } else if self.default_mode == DeleteMode::Permanent {
                    self.confirm_input.clear();
                    self.input_mode = InputMode::ConfirmPermanent;
                } else {
                    self.input_mode = InputMode::ConfirmTrash;
                }
            }
            KeyCode::Char('D') => {
                if self.cleaning {
                    return;
                }
                if self.selected.is_empty() {
                    self.status_message =
                        "Nothing selected. Press Space to select directories first.".to_string();
                } else {
                    self.confirm_input.clear();
                    self.input_mode = InputMode::ConfirmPermanent;
                }
            }
            _ => {}
        }
    }

    fn handle_filter_key(&mut self, code: KeyCode) {
        match code {
            KeyCode::Enter => {
                self.input_mode = InputMode::Normal;
                self.clamp_selection();
            }
            KeyCode::Esc => {
                self.filter_query.clear();
                self.input_mode = InputMode::Normal;
                self.clamp_selection();
            }
            KeyCode::Backspace => {
                self.filter_query.pop();
                self.clamp_selection();
            }
            KeyCode::Char(c) => {
                self.filter_query.push(c);
                self.clamp_selection();
            }
            _ => {}
        }
    }

    fn handle_confirm_trash_key(&mut self, code: KeyCode) {
        match code {
            KeyCode::Char('y') | KeyCode::Char('Y') | KeyCode::Enter => {
                self.start_background_clean(DeleteMode::Trash);
            }
            KeyCode::Char('n') | KeyCode::Char('N') | KeyCode::Esc => {
                self.input_mode = InputMode::Normal;
                self.status_message = "Move to Trash cancelled.".to_string();
            }
            _ => {}
        }
    }

    fn handle_confirm_permanent_key(&mut self, code: KeyCode) {
        match code {
            KeyCode::Esc => {
                self.confirm_input.clear();
                self.input_mode = InputMode::Normal;
                self.status_message = "Permanent delete cancelled.".to_string();
            }
            KeyCode::Backspace => {
                self.confirm_input.pop();
            }
            KeyCode::Enter => {
                if self.confirm_input.trim().eq_ignore_ascii_case("DELETE") {
                    self.start_background_clean(DeleteMode::Permanent);
                } else {
                    self.status_message =
                        "Type DELETE and press Enter to confirm permanent deletion.".to_string();
                }
            }
            KeyCode::Char(c) if self.confirm_input.len() < 12 => {
                self.confirm_input.push(c);
            }
            _ => {}
        }
    }
}

struct TerminalGuard {
    terminal: Terminal<CrosstermBackend<Stdout>>,
}

impl TerminalGuard {
    fn enter() -> Result<Self> {
        enable_raw_mode()?;
        let mut stdout = io::stdout();
        execute!(stdout, EnterAlternateScreen)?;
        let backend = CrosstermBackend::new(stdout);
        let terminal = Terminal::new(backend)?;
        Ok(Self { terminal })
    }
}

impl Drop for TerminalGuard {
    fn drop(&mut self) {
        let _ = disable_raw_mode();
        let _ = execute!(self.terminal.backend_mut(), LeaveAlternateScreen);
        let _ = self.terminal.show_cursor();
    }
}

/// Launches the non-blocking interactive TUI with streaming background scanning.
pub fn run(options: ScanOptions, default_mode: DeleteMode) -> Result<()> {
    let mut guard = TerminalGuard::enter()?;
    let mut app = App::new(options, default_mode);

    while !app.should_quit {
        app.poll_background_events();
        guard.terminal.draw(|frame| draw_ui(frame, &mut app))?;

        if event::poll(Duration::from_millis(60))? {
            if let Event::Key(key) = event::read()? {
                app.handle_key(key);
            }
        }
        app.tick = app.tick.wrapping_add(1);
    }

    app.scan_cancel.store(true, Ordering::Relaxed);
    Ok(())
}

fn draw_ui(frame: &mut Frame, app: &mut App) {
    let chunks = Layout::default()
        .direction(Direction::Vertical)
        .constraints([
            Constraint::Length(5), // Header summary
            Constraint::Min(6),    // Main table
            Constraint::Length(3), // Filter / status bar
            Constraint::Length(1), // Keybindings help
        ])
        .split(frame.area());

    draw_header(frame, chunks[0], app);
    draw_table(frame, chunks[1], app);
    draw_status_bar(frame, chunks[2], app);
    draw_footer(frame, chunks[3]);

    match app.input_mode {
        InputMode::ConfirmTrash => draw_confirm_trash_modal(frame, app),
        InputMode::ConfirmPermanent => draw_confirm_permanent_modal(frame, app),
        _ => {}
    }
}

fn draw_header(frame: &mut Frame, area: Rect, app: &App) {
    let (sel_count, sel_bytes) = app.selected_summary();
    let roots_label = app
        .options
        .roots
        .iter()
        .map(|p| p.display().to_string())
        .collect::<Vec<_>>()
        .join(", ");

    let scan_badge = if app.scanning {
        let spinner = SPINNER[app.tick % SPINNER.len()];
        Span::styled(
            format!(" {spinner} Scanning ({} dirs) ", app.scanned_dirs),
            Style::default()
                .fg(Color::Black)
                .bg(Color::Yellow)
                .add_modifier(Modifier::BOLD),
        )
    } else if app.cleaning {
        let spinner = SPINNER[app.tick % SPINNER.len()];
        Span::styled(
            format!(" {spinner} Cleaning... "),
            Style::default()
                .fg(Color::Black)
                .bg(Color::LightRed)
                .add_modifier(Modifier::BOLD),
        )
    } else {
        Span::styled(
            format!(" Ready ({} ms) ", app.scan_summary.elapsed_ms),
            Style::default()
                .fg(Color::Black)
                .bg(Color::Green)
                .add_modifier(Modifier::BOLD),
        )
    };

    let line1 = Line::from(vec![
        Span::styled(
            " devsweep ",
            Style::default()
                .fg(Color::Black)
                .bg(Color::Cyan)
                .add_modifier(Modifier::BOLD),
        ),
        Span::raw(" "),
        scan_badge,
        Span::raw("  Roots: "),
        Span::styled(roots_label, Style::default().fg(Color::White)),
    ]);

    let mut line2_spans = vec![
        Span::raw(" Found: "),
        Span::styled(
            app.entries.len().to_string(),
            Style::default()
                .fg(Color::Cyan)
                .add_modifier(Modifier::BOLD),
        ),
        Span::raw("  |  Total: "),
        Span::styled(
            format_size(app.total_bytes(), BINARY),
            Style::default()
                .fg(Color::Yellow)
                .add_modifier(Modifier::BOLD),
        ),
        Span::raw("  |  Selected: "),
        Span::styled(
            format!("{} ({})", sel_count, format_size(sel_bytes, BINARY)),
            Style::default()
                .fg(Color::Green)
                .add_modifier(Modifier::BOLD),
        ),
        Span::raw("  |  Sort: "),
        Span::styled(app.sort_by.label(), Style::default().fg(Color::Magenta)),
    ];

    let mut protected_parts = Vec::new();
    if app.scan_summary.skipped_protected > 0 {
        protected_parts.push(format!("{} protected", app.scan_summary.skipped_protected));
    }
    if app.scan_summary.skipped_nested_git > 0 {
        protected_parts.push(format!(
            "{} nested .git",
            app.scan_summary.skipped_nested_git
        ));
    }
    if app.scan_summary.skipped_git_tracked > 0 {
        protected_parts.push(format!(
            "{} git-tracked",
            app.scan_summary.skipped_git_tracked
        ));
    }
    if app.scan_summary.skipped_home_app_dirs > 0 {
        protected_parts.push(format!(
            "{} app dirs",
            app.scan_summary.skipped_home_app_dirs
        ));
    }
    if app.scan_summary.skipped_symlinks > 0 {
        protected_parts.push(format!("{} symlinks", app.scan_summary.skipped_symlinks));
    }
    if !protected_parts.is_empty() {
        line2_spans.push(Span::styled(
            format!("  |  Protected: {}", protected_parts.join(", ")),
            Style::default().fg(Color::DarkGray),
        ));
    }

    let line3 = Line::from(vec![
        Span::raw(" Moved to Trash: "),
        Span::styled(
            format_size(app.moved_to_trash_total, BINARY),
            Style::default().fg(Color::Yellow),
        ),
        Span::styled(
            " (reclaimed after emptying Trash)",
            Style::default().fg(Color::DarkGray),
        ),
        Span::raw("  |  Permanently Freed: "),
        Span::styled(
            format_size(app.permanently_freed_total, BINARY),
            Style::default()
                .fg(Color::Green)
                .add_modifier(Modifier::BOLD),
        ),
    ]);

    let header = Paragraph::new(vec![line1, Line::from(line2_spans), line3]).block(
        Block::default()
            .borders(Borders::ALL)
            .border_style(Style::default().fg(Color::DarkGray)),
    );
    frame.render_widget(header, area);
}

fn draw_table(frame: &mut Frame, area: Rect, app: &mut App) {
    let visible = app.visible_indices();

    let header = Row::new(vec![
        Cell::from("Sel"),
        Cell::from("Lang"),
        Cell::from("Project"),
        Cell::from("Artifact"),
        Cell::from("Size"),
        Cell::from("Idle"),
        Cell::from("Path"),
    ])
    .style(
        Style::default()
            .fg(Color::Cyan)
            .add_modifier(Modifier::BOLD),
    )
    .bottom_margin(1);

    let focused_row = app.table_state.selected();

    let rows: Vec<Row> = visible
        .iter()
        .enumerate()
        .map(|(row_pos, &idx)| {
            let entry = &app.entries[idx];
            let is_selected = app.selected.contains(&entry.path);
            let is_focused = focused_row == Some(row_pos);
            let styles = compute_row_styles(
                is_focused,
                is_selected,
                entry.risk,
                entry.size_bytes,
                entry.age_days,
                entry.ecosystem,
            );

            let check = if is_selected { "[x]" } else { "[ ]" };
            let artifact_label = match entry.risk {
                RiskLevel::Safe => entry.artifact_name.clone(),
                RiskLevel::Caution => format!("{} [!]", entry.artifact_name),
            };

            Row::new(vec![
                Cell::from(check).style(styles.check),
                Cell::from(entry.ecosystem.display_name()).style(styles.lang),
                Cell::from(entry.project_name.clone()).style(styles.project),
                Cell::from(artifact_label).style(styles.artifact),
                Cell::from(format_size(entry.size_bytes, BINARY)).style(styles.size),
                Cell::from(format!("{}d", entry.age_days)).style(styles.age),
                Cell::from(entry.path.display().to_string()).style(styles.path),
            ])
        })
        .collect();

    let title = if app.filter_query.is_empty() {
        format!(
            " Cleanable Artifacts ({})  [!] = caution (not bulk-selected) ",
            visible.len()
        )
    } else {
        format!(
            " Cleanable Artifacts ({}/{}) [filter: {}] ",
            visible.len(),
            app.entries.len(),
            app.filter_query
        )
    };

    let widths = [
        Constraint::Length(4),
        Constraint::Length(8),
        Constraint::Length(22),
        Constraint::Length(18),
        Constraint::Length(12),
        Constraint::Length(7),
        Constraint::Min(20),
    ];

    let table = Table::new(rows, widths)
        .header(header)
        .block(
            Block::default()
                .title(title)
                .borders(Borders::ALL)
                .border_style(Style::default().fg(Color::Blue)),
        )
        .row_highlight_style(
            Style::default()
                .bg(HIGHLIGHT_ROW_BG)
                .fg(Color::White)
                .add_modifier(Modifier::BOLD),
        )
        .highlight_symbol("▶ ");

    frame.render_stateful_widget(table, area, &mut app.table_state);
}

fn draw_status_bar(frame: &mut Frame, area: Rect, app: &App) {
    let (title, content, border_color) = match app.input_mode {
        InputMode::Filtering => (
            " Filter (Enter to apply, Esc to clear) ",
            format!("/{}▌", app.filter_query),
            Color::Yellow,
        ),
        _ => (" Status ", app.status_message.clone(), Color::DarkGray),
    };

    let bar = Paragraph::new(content).block(
        Block::default()
            .title(title)
            .borders(Borders::ALL)
            .border_style(Style::default().fg(border_color)),
    );
    frame.render_widget(bar, area);
}

fn draw_footer(frame: &mut Frame, area: Rect) {
    let help = Line::from(vec![
        Span::styled(" ↑/↓/j/k", Style::default().fg(Color::Cyan)),
        Span::raw(" Move  "),
        Span::styled("Space", Style::default().fg(Color::Cyan)),
        Span::raw(" Toggle  "),
        Span::styled("a", Style::default().fg(Color::Cyan)),
        Span::raw(" Safe All  "),
        Span::styled("s", Style::default().fg(Color::Cyan)),
        Span::raw(" Sort  "),
        Span::styled("/", Style::default().fg(Color::Cyan)),
        Span::raw(" Filter  "),
        Span::styled("d", Style::default().fg(Color::Yellow)),
        Span::raw(" Trash  "),
        Span::styled("D", Style::default().fg(Color::Red)),
        Span::raw(" Permanent  "),
        Span::styled("r", Style::default().fg(Color::Cyan)),
        Span::raw(" Rescan  "),
        Span::styled("q", Style::default().fg(Color::Red)),
        Span::raw(" Quit"),
    ]);
    frame.render_widget(Paragraph::new(help), area);
}

fn draw_confirm_trash_modal(frame: &mut Frame, app: &App) {
    let area = centered_rect(68, 36, frame.area());
    frame.render_widget(Clear, area);

    let (count, bytes) = app.selected_summary();
    let text = vec![
        Line::from(""),
        Line::from(vec![
            Span::raw("  Move "),
            Span::styled(
                format!("{count} director{}", if count == 1 { "y" } else { "ies" }),
                Style::default()
                    .fg(Color::Yellow)
                    .add_modifier(Modifier::BOLD),
            ),
            Span::raw(" ("),
            Span::styled(
                format_size(bytes, BINARY),
                Style::default()
                    .fg(Color::Cyan)
                    .add_modifier(Modifier::BOLD),
            ),
            Span::raw(") to OS Trash / Recycle Bin?"),
        ]),
        Line::from(""),
        Line::from(Span::styled(
            "  Note: Moving to Trash does NOT free disk space until you empty the Trash.",
            Style::default().fg(Color::Yellow),
        )),
        Line::from(Span::styled(
            "  Large node_modules folders may take a moment; markers & git are re-checked.",
            Style::default().fg(Color::DarkGray),
        )),
        Line::from(""),
        Line::from(vec![
            Span::raw("  Press "),
            Span::styled(
                "[y / Enter]",
                Style::default()
                    .fg(Color::Green)
                    .add_modifier(Modifier::BOLD),
            ),
            Span::raw(" to move to Trash, or "),
            Span::styled(
                "[n / Esc]",
                Style::default().fg(Color::Red).add_modifier(Modifier::BOLD),
            ),
            Span::raw(" to cancel."),
        ]),
    ];

    let modal = Paragraph::new(text).wrap(Wrap { trim: false }).block(
        Block::default()
            .title(" Confirm Move to Trash ")
            .borders(Borders::ALL)
            .border_style(
                Style::default()
                    .fg(Color::Yellow)
                    .add_modifier(Modifier::BOLD),
            ),
    );
    frame.render_widget(modal, area);
}

fn draw_confirm_permanent_modal(frame: &mut Frame, app: &App) {
    let area = centered_rect(68, 40, frame.area());
    frame.render_widget(Clear, area);

    let (count, bytes) = app.selected_summary();
    let text = vec![
        Line::from(""),
        Line::from(vec![
            Span::styled(
                "  PERMANENTLY DELETE ",
                Style::default().fg(Color::Red).add_modifier(Modifier::BOLD),
            ),
            Span::styled(
                format!("{count} director{}", if count == 1 { "y" } else { "ies" }),
                Style::default()
                    .fg(Color::White)
                    .add_modifier(Modifier::BOLD),
            ),
            Span::raw(" and immediately free "),
            Span::styled(
                format_size(bytes, BINARY),
                Style::default()
                    .fg(Color::Green)
                    .add_modifier(Modifier::BOLD),
            ),
            Span::raw("?"),
        ]),
        Line::from(""),
        Line::from(Span::styled(
            "  WARNING: This bypasses Trash and CANNOT be undone!",
            Style::default().fg(Color::Red).add_modifier(Modifier::BOLD),
        )),
        Line::from(""),
        Line::from(vec![
            Span::raw("  Type "),
            Span::styled(
                "DELETE",
                Style::default()
                    .fg(Color::Yellow)
                    .add_modifier(Modifier::BOLD),
            ),
            Span::raw(" and press Enter to confirm (Esc to cancel): "),
            Span::styled(
                format!("{}▌", app.confirm_input),
                Style::default()
                    .fg(Color::White)
                    .bg(Color::DarkGray)
                    .add_modifier(Modifier::BOLD),
            ),
        ]),
    ];

    let modal = Paragraph::new(text).wrap(Wrap { trim: false }).block(
        Block::default()
            .title(" Confirm PERMANENT Delete ")
            .borders(Borders::ALL)
            .border_style(Style::default().fg(Color::Red).add_modifier(Modifier::BOLD)),
    );
    frame.render_widget(modal, area);
}

fn centered_rect(percent_x: u16, percent_y: u16, area: Rect) -> Rect {
    let vertical = Layout::default()
        .direction(Direction::Vertical)
        .constraints([
            Constraint::Percentage((100 - percent_y) / 2),
            Constraint::Percentage(percent_y),
            Constraint::Percentage((100 - percent_y) / 2),
        ])
        .split(area);

    Layout::default()
        .direction(Direction::Horizontal)
        .constraints([
            Constraint::Percentage((100 - percent_x) / 2),
            Constraint::Percentage(percent_x),
            Constraint::Percentage((100 - percent_x) / 2),
        ])
        .split(vertical[1])[1]
}

const HIGHLIGHT_ROW_BG: Color = Color::Blue;

struct RowCellStyles {
    check: Style,
    lang: Style,
    project: Style,
    artifact: Style,
    size: Style,
    age: Style,
    path: Style,
}

fn compute_row_styles(
    is_focused: bool,
    is_selected: bool,
    risk: RiskLevel,
    size_bytes: u64,
    age_days: u64,
    eco: Ecosystem,
) -> RowCellStyles {
    let muted_fg = if is_focused {
        Color::White
    } else {
        Color::Gray
    };

    let check = if is_selected {
        Style::default()
            .fg(Color::LightGreen)
            .add_modifier(Modifier::BOLD)
    } else {
        Style::default().fg(muted_fg)
    };

    let lang_fg = if is_focused && eco == Ecosystem::Python {
        Color::LightCyan
    } else {
        ecosystem_color(eco)
    };

    let artifact = match risk {
        RiskLevel::Safe => Style::default().fg(muted_fg),
        RiskLevel::Caution => Style::default()
            .fg(Color::LightYellow)
            .add_modifier(Modifier::BOLD),
    };

    let size = if size_bytes >= 500 * 1024 * 1024 {
        Style::default()
            .fg(Color::LightRed)
            .add_modifier(Modifier::BOLD)
    } else if size_bytes >= 100 * 1024 * 1024 {
        Style::default().fg(Color::LightYellow)
    } else {
        Style::default().fg(Color::White)
    };

    let age = if age_days >= 30 {
        Style::default().fg(Color::LightYellow)
    } else {
        Style::default().fg(muted_fg)
    };

    RowCellStyles {
        check,
        lang: Style::default().fg(lang_fg),
        project: Style::default().fg(Color::White),
        artifact,
        size,
        age,
        path: Style::default().fg(muted_fg),
    }
}

fn ecosystem_color(eco: Ecosystem) -> Color {
    match eco {
        Ecosystem::Rust => Color::LightRed,
        Ecosystem::Node => Color::LightGreen,
        Ecosystem::Python => Color::LightBlue,
        Ecosystem::Java => Color::LightYellow,
        Ecosystem::DotNet => Color::LightMagenta,
        Ecosystem::Zig => Color::LightYellow,
        Ecosystem::Swift => Color::LightRed,
        Ecosystem::Cpp => Color::LightCyan,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn focused_row_cells_remain_visible_against_highlight_background() {
        for &eco in Ecosystem::ALL {
            for is_selected in [false, true] {
                for risk in [RiskLevel::Safe, RiskLevel::Caution] {
                    let styles = compute_row_styles(true, is_selected, risk, 1024, 0, eco);
                    for fg in [
                        styles.check.fg,
                        styles.lang.fg,
                        styles.project.fg,
                        styles.artifact.fg,
                        styles.size.fg,
                        styles.age.fg,
                        styles.path.fg,
                    ] {
                        assert_ne!(
                            fg,
                            Some(HIGHLIGHT_ROW_BG),
                            "focused cell fg must not match highlight bg for {eco:?}"
                        );
                        assert_ne!(
                            fg,
                            Some(Color::DarkGray),
                            "focused cell fg must not use low-contrast DarkGray for {eco:?}"
                        );
                    }
                }
            }
        }
    }
}
