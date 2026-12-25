use crate::cleaner::{clean_entries, DeleteMode};
use crate::rules::Ecosystem;
use crate::scanner::{scan, ArtifactEntry, ScanOptions, ScanReport};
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
use std::time::Duration;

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
    ConfirmClean,
}

struct App {
    options: ScanOptions,
    mode: DeleteMode,
    entries: Vec<ArtifactEntry>,
    selected: HashSet<PathBuf>,
    table_state: TableState,
    sort_by: SortBy,
    filter_query: String,
    input_mode: InputMode,
    elapsed_ms: u128,
    skipped_errors: usize,
    status_message: String,
    should_quit: bool,
}

impl App {
    fn new(options: ScanOptions, mode: DeleteMode, report: ScanReport) -> Self {
        let mut app = Self {
            options,
            mode,
            entries: report.entries,
            selected: HashSet::new(),
            table_state: TableState::default(),
            sort_by: SortBy::SizeDesc,
            filter_query: String::new(),
            input_mode: InputMode::Normal,
            elapsed_ms: report.elapsed_ms,
            skipped_errors: report.skipped_errors,
            status_message: String::new(),
            should_quit: false,
        };
        app.apply_sort();
        if !app.entries.is_empty() {
            app.table_state.select(Some(0));
            app.status_message = format!(
                "Found {} artifact directories in {} ms. Press Space to select, d to clean.",
                app.entries.len(),
                app.elapsed_ms
            );
        } else {
            app.status_message =
                "No cleanable build artifacts found matching the current filters.".to_string();
        }
        app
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
                    || e.path.to_string_lossy().to_ascii_lowercase().contains(&query)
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
            Some(_) => 0,
            None => 0,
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
        if !self.selected.remove(&path) {
            self.selected.insert(path);
        }
        self.move_down();
    }

    fn toggle_all_visible(&mut self) {
        let visible = self.visible_indices();
        if visible.is_empty() {
            return;
        }
        let all_selected = visible
            .iter()
            .all(|&idx| self.selected.contains(&self.entries[idx].path));
        if all_selected {
            for idx in visible {
                self.selected.remove(&self.entries[idx].path);
            }
        } else {
            for idx in visible {
                self.selected.insert(self.entries[idx].path.clone());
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

    fn rescan(&mut self) {
        let report = scan(&self.options);
        self.entries = report.entries;
        self.elapsed_ms = report.elapsed_ms;
        self.skipped_errors = report.skipped_errors;
        let existing: HashSet<PathBuf> = self.entries.iter().map(|e| e.path.clone()).collect();
        self.selected.retain(|p| existing.contains(p));
        self.apply_sort();
        self.clamp_selection();
        self.status_message = format!(
            "Rescanned: {} artifacts ({}) in {} ms.",
            self.entries.len(),
            format_size(self.total_bytes(), BINARY),
            self.elapsed_ms
        );
    }

    fn execute_clean(&mut self) {
        let targets = self.selected_entries();
        if targets.is_empty() {
            self.input_mode = InputMode::Normal;
            return;
        }

        let report = clean_entries(&targets, self.mode, false);
        let removed_set: HashSet<PathBuf> = report.removed.iter().cloned().collect();
        self.entries.retain(|e| !removed_set.contains(&e.path));
        self.selected.retain(|p| !removed_set.contains(p));
        self.clamp_selection();
        self.input_mode = InputMode::Normal;

        if report.failed.is_empty() {
            self.status_message = format!(
                "Cleaned {} director{} ({}) via {}.",
                report.removed.len(),
                if report.removed.len() == 1 { "y" } else { "ies" },
                format_size(report.freed_bytes, BINARY),
                self.mode.label()
            );
        } else {
            let first_err = &report.failed[0];
            self.status_message = format!(
                "Cleaned {} ({}), {} failed (e.g. {}: {}).",
                report.removed.len(),
                format_size(report.freed_bytes, BINARY),
                report.failed.len(),
                first_err.path.display(),
                first_err.error
            );
        }
    }

    fn handle_key(&mut self, key: KeyEvent) {
        // On Windows, crossterm emits both Press and Release events.
        if key.kind != KeyEventKind::Press {
            return;
        }

        // Ctrl+C always quits cleanly.
        if key.modifiers.contains(KeyModifiers::CONTROL) && key.code == KeyCode::Char('c') {
            self.should_quit = true;
            return;
        }

        match self.input_mode {
            InputMode::Normal => self.handle_normal_key(key.code),
            InputMode::Filtering => self.handle_filter_key(key.code),
            InputMode::ConfirmClean => self.handle_confirm_key(key.code),
        }
    }

    fn handle_normal_key(&mut self, code: KeyCode) {
        match code {
            KeyCode::Char('q') | KeyCode::Esc => {
                if !self.filter_query.is_empty() && code == KeyCode::Esc {
                    self.filter_query.clear();
                    self.clamp_selection();
                } else {
                    self.should_quit = true;
                }
            }
            KeyCode::Down | KeyCode::Char('j') => self.move_down(),
            KeyCode::Up | KeyCode::Char('k') => self.move_up(),
            KeyCode::Char(' ') => self.toggle_current(),
            KeyCode::Char('a') => self.toggle_all_visible(),
            KeyCode::Char('s') => {
                self.sort_by = self.sort_by.next();
                self.apply_sort();
                self.clamp_selection();
                self.status_message = format!("Sorted by {}.", self.sort_by.label());
            }
            KeyCode::Char('/') => {
                self.input_mode = InputMode::Filtering;
            }
            KeyCode::Char('r') => self.rescan(),
            KeyCode::Char('d') | KeyCode::Enter => {
                if self.selected.is_empty() {
                    self.status_message =
                        "Nothing selected. Press Space to select directories first.".to_string();
                } else {
                    self.input_mode = InputMode::ConfirmClean;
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

    fn handle_confirm_key(&mut self, code: KeyCode) {
        match code {
            KeyCode::Char('y') | KeyCode::Char('Y') | KeyCode::Enter => self.execute_clean(),
            KeyCode::Char('n') | KeyCode::Char('N') | KeyCode::Esc => {
                self.input_mode = InputMode::Normal;
                self.status_message = "Clean cancelled.".to_string();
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

/// Launches the full-screen interactive TUI.
pub fn run(options: ScanOptions, mode: DeleteMode, initial_report: ScanReport) -> Result<()> {
    let mut guard = TerminalGuard::enter()?;
    let mut app = App::new(options, mode, initial_report);

    while !app.should_quit {
        guard.terminal.draw(|frame| draw_ui(frame, &mut app))?;

        if event::poll(Duration::from_millis(120))? {
            if let Event::Key(key) = event::read()? {
                app.handle_key(key);
            }
        }
    }

    Ok(())
}

fn draw_ui(frame: &mut Frame, app: &mut App) {
    let chunks = Layout::default()
        .direction(Direction::Vertical)
        .constraints([
            Constraint::Length(4), // Header summary
            Constraint::Min(6),    // Main table
            Constraint::Length(3), // Filter / status bar
            Constraint::Length(1), // Keybindings help
        ])
        .split(frame.area());

    draw_header(frame, chunks[0], app);
    draw_table(frame, chunks[1], app);
    draw_status_bar(frame, chunks[2], app);
    draw_footer(frame, chunks[3]);

    if app.input_mode == InputMode::ConfirmClean {
        draw_confirm_modal(frame, app);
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

    let mode_style = match app.mode {
        DeleteMode::Trash => Style::default().fg(Color::Green).add_modifier(Modifier::BOLD),
        DeleteMode::Permanent => Style::default().fg(Color::Red).add_modifier(Modifier::BOLD),
    };

    let line1 = Line::from(vec![
        Span::styled(
            " devsweep ",
            Style::default()
                .fg(Color::Black)
                .bg(Color::Cyan)
                .add_modifier(Modifier::BOLD),
        ),
        Span::raw("  Roots: "),
        Span::styled(roots_label, Style::default().fg(Color::White)),
        Span::raw("   Mode: "),
        Span::styled(app.mode.label(), mode_style),
    ]);

    let mut line2_spans = vec![
        Span::raw(" Artifacts: "),
        Span::styled(
            app.entries.len().to_string(),
            Style::default().fg(Color::Cyan).add_modifier(Modifier::BOLD),
        ),
        Span::raw("  |  Total: "),
        Span::styled(
            format_size(app.total_bytes(), BINARY),
            Style::default().fg(Color::Yellow).add_modifier(Modifier::BOLD),
        ),
        Span::raw("  |  Selected: "),
        Span::styled(
            format!("{} ({})", sel_count, format_size(sel_bytes, BINARY)),
            Style::default().fg(Color::Green).add_modifier(Modifier::BOLD),
        ),
        Span::raw("  |  Sort: "),
        Span::styled(app.sort_by.label(), Style::default().fg(Color::Magenta)),
    ];

    if app.skipped_errors > 0 {
        line2_spans.push(Span::styled(
            format!("  |  Skipped: {}", app.skipped_errors),
            Style::default().fg(Color::DarkGray),
        ));
    }

    let header = Paragraph::new(vec![line1, Line::from(line2_spans)]).block(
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

    let rows: Vec<Row> = visible
        .iter()
        .map(|&idx| {
            let entry = &app.entries[idx];
            let is_selected = app.selected.contains(&entry.path);
            let check = if is_selected { "[x]" } else { "[ ]" };
            let check_style = if is_selected {
                Style::default().fg(Color::Green).add_modifier(Modifier::BOLD)
            } else {
                Style::default().fg(Color::DarkGray)
            };

            let size_style = if entry.size_bytes >= 500 * 1024 * 1024 {
                Style::default().fg(Color::Red).add_modifier(Modifier::BOLD)
            } else if entry.size_bytes >= 100 * 1024 * 1024 {
                Style::default().fg(Color::Yellow)
            } else {
                Style::default().fg(Color::White)
            };

            let age_style = if entry.age_days >= 30 {
                Style::default().fg(Color::Yellow)
            } else {
                Style::default().fg(Color::DarkGray)
            };

            Row::new(vec![
                Cell::from(check).style(check_style),
                Cell::from(entry.ecosystem.display_name())
                    .style(Style::default().fg(ecosystem_color(entry.ecosystem))),
                Cell::from(entry.project_name.clone()),
                Cell::from(entry.artifact_name.clone()).style(Style::default().fg(Color::Gray)),
                Cell::from(format_size(entry.size_bytes, BINARY)).style(size_style),
                Cell::from(format!("{}d", entry.age_days)).style(age_style),
                Cell::from(entry.path.display().to_string())
                    .style(Style::default().fg(Color::DarkGray)),
            ])
        })
        .collect();

    let title = if app.filter_query.is_empty() {
        format!(" Cleanable Artifacts ({}) ", visible.len())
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
        Constraint::Length(16),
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
                .bg(Color::DarkGray)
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
        Span::raw(" All  "),
        Span::styled("s", Style::default().fg(Color::Cyan)),
        Span::raw(" Sort  "),
        Span::styled("/", Style::default().fg(Color::Cyan)),
        Span::raw(" Filter  "),
        Span::styled("d/Enter", Style::default().fg(Color::Green)),
        Span::raw(" Clean  "),
        Span::styled("r", Style::default().fg(Color::Cyan)),
        Span::raw(" Rescan  "),
        Span::styled("q", Style::default().fg(Color::Red)),
        Span::raw(" Quit"),
    ]);
    frame.render_widget(Paragraph::new(help), area);
}

fn draw_confirm_modal(frame: &mut Frame, app: &App) {
    let area = centered_rect(64, 34, frame.area());
    frame.render_widget(Clear, area);

    let (count, bytes) = app.selected_summary();
    let accent = match app.mode {
        DeleteMode::Trash => Color::Yellow,
        DeleteMode::Permanent => Color::Red,
    };

    let warning = match app.mode {
        DeleteMode::Trash => "Directories will be moved to your OS Trash / Recycle Bin.",
        DeleteMode::Permanent => "WARNING: Permanent delete cannot be undone!",
    };

    let text = vec![
        Line::from(""),
        Line::from(vec![
            Span::raw("  Remove "),
            Span::styled(
                format!("{count} director{}", if count == 1 { "y" } else { "ies" }),
                Style::default().fg(accent).add_modifier(Modifier::BOLD),
            ),
            Span::raw(" and reclaim "),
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
            format!("  {warning}"),
            Style::default().fg(accent),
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
            Span::raw(" to confirm, or "),
            Span::styled(
                "[n / Esc]",
                Style::default().fg(Color::Red).add_modifier(Modifier::BOLD),
            ),
            Span::raw(" to cancel."),
        ]),
    ];

    let modal = Paragraph::new(text).wrap(Wrap { trim: false }).block(
        Block::default()
            .title(format!(" Confirm Clean ({}) ", app.mode.label()))
            .borders(Borders::ALL)
            .border_style(Style::default().fg(accent).add_modifier(Modifier::BOLD)),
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

fn ecosystem_color(eco: Ecosystem) -> Color {
    match eco {
        Ecosystem::Rust => Color::LightRed,
        Ecosystem::Node => Color::Green,
        Ecosystem::Python => Color::LightBlue,
        Ecosystem::Java => Color::Yellow,
        Ecosystem::DotNet => Color::Magenta,
        Ecosystem::Zig => Color::LightYellow,
        Ecosystem::Swift => Color::Red,
        Ecosystem::Cpp => Color::Cyan,
    }
}
