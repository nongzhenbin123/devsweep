#![cfg_attr(target_os = "windows", windows_subsystem = "windows")]

use devsweep::cleaner::{clean_single_entry, DeleteMode};
use devsweep::rules::{Ecosystem, RiskLevel};
use devsweep::scanner::{
    scan_streaming, ArtifactEntry, ScanEvent, ScanOptions, ScanSummary, SkippedItem,
};
use eframe::egui::{self, Color32, FontData, FontDefinitions, FontFamily, RichText, Vec2};
use egui_extras::{Column, TableBuilder};
use humansize::{format_size, BINARY};
use std::collections::HashSet;
use std::path::PathBuf;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::mpsc::{self, Receiver};
use std::sync::Arc;
use std::thread;
use std::time::Duration;

fn main() -> eframe::Result<()> {
    let initial_dir = std::env::args_os()
        .nth(1)
        .map(PathBuf::from)
        .filter(|p| p.is_dir());

    let native_options = eframe::NativeOptions {
        viewport: egui::ViewportBuilder::default()
            .with_title("devsweep - 开发缓存安全清理工具 (v0.2.0)")
            .with_inner_size([1160.0, 720.0])
            .with_min_inner_size([880.0, 520.0]),
        ..Default::default()
    };

    eframe::run_native(
        "devsweep",
        native_options,
        Box::new(move |cc| {
            configure_chinese_fonts(&cc.egui_ctx);
            configure_visuals(&cc.egui_ctx);
            Ok(Box::new(DevSweepGui::new(cc.egui_ctx.clone(), initial_dir)))
        }),
    )
}

/// Loads a system Chinese font into egui so Chinese UI labels and paths render crisply.
fn configure_chinese_fonts(ctx: &egui::Context) {
    let mut fonts = FontDefinitions::default();
    if let Some((font_name, bytes)) = load_system_chinese_font() {
        fonts
            .font_data
            .insert(font_name.clone(), Arc::new(FontData::from_owned(bytes)));
        fonts
            .families
            .entry(FontFamily::Proportional)
            .or_default()
            .insert(0, font_name.clone());
        fonts
            .families
            .entry(FontFamily::Monospace)
            .or_default()
            .insert(0, font_name);
    }
    ctx.set_fonts(fonts);
}

fn load_system_chinese_font() -> Option<(String, Vec<u8>)> {
    let mut candidates: Vec<PathBuf> = Vec::new();

    #[cfg(target_os = "windows")]
    {
        let windir = std::env::var_os("WINDIR")
            .map(PathBuf::from)
            .unwrap_or_else(|| PathBuf::from(r"C:\Windows"));
        let fonts_dir = windir.join("Fonts");
        for name in ["msyh.ttc", "Deng.ttf", "simhei.ttf", "simsun.ttc"] {
            candidates.push(fonts_dir.join(name));
        }
    }

    #[cfg(target_os = "macos")]
    {
        for path in [
            "/System/Library/Fonts/PingFang.ttc",
            "/System/Library/Fonts/STHeiti Medium.ttc",
            "/System/Library/Fonts/Hiragino Sans GB.ttc",
        ] {
            candidates.push(PathBuf::from(path));
        }
    }

    #[cfg(all(unix, not(target_os = "macos")))]
    {
        for path in [
            "/usr/share/fonts/opentype/noto/NotoSansCJK-Regular.ttc",
            "/usr/share/fonts/noto-cjk/NotoSansCJK-Regular.ttc",
            "/usr/share/fonts/truetype/wqy/wqy-zenhei.ttc",
            "/usr/share/fonts/wqy-microhei/wqy-microhei.ttc",
        ] {
            candidates.push(PathBuf::from(path));
        }
    }

    for path in candidates {
        if let Ok(bytes) = std::fs::read(&path) {
            let name = path
                .file_stem()
                .and_then(|s| s.to_str())
                .unwrap_or("system-cjk")
                .to_string();
            return Some((name, bytes));
        }
    }

    None
}

fn configure_visuals(ctx: &egui::Context) {
    let mut visuals = egui::Visuals::light();
    visuals.window_corner_radius = egui::CornerRadius::same(8);
    visuals.widgets.inactive.corner_radius = egui::CornerRadius::same(5);
    visuals.widgets.hovered.corner_radius = egui::CornerRadius::same(5);
    visuals.widgets.active.corner_radius = egui::CornerRadius::same(5);
    visuals.widgets.inactive.bg_stroke =
        egui::Stroke::new(1.0_f32, Color32::from_rgb(148, 163, 184));
    visuals.widgets.hovered.bg_stroke = egui::Stroke::new(1.0_f32, Color32::from_rgb(59, 130, 246));
    visuals.extreme_bg_color = Color32::from_rgb(248, 250, 252);
    visuals.panel_fill = Color32::from_rgb(248, 250, 252);
    ctx.set_visuals(visuals);

    let mut style = (*ctx.style()).clone();
    style.spacing.item_spacing = Vec2::new(8.0, 6.0);
    style.spacing.button_padding = Vec2::new(10.0, 5.0);
    ctx.set_style(style);
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum SortColumn {
    Project,
    Kind,
    Size,
    IdleDays,
    Path,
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
    },
    Failed {
        path: PathBuf,
        error: String,
    },
    Finished {
        removed_count: usize,
        failed_count: usize,
        moved_bytes: u64,
        first_error: Option<String>,
    },
}

struct DevSweepGui {
    ctx: egui::Context,
    selected_root: Option<PathBuf>,
    entries: Vec<ArtifactEntry>,
    skipped_items: Vec<SkippedItem>,
    selected_paths: HashSet<PathBuf>,
    filter_query: String,

    sort_column: SortColumn,
    sort_ascending: bool,

    scanning: bool,
    scanned_dirs: usize,
    scan_summary: ScanSummary,
    scan_rx: Option<Receiver<ScanEvent>>,
    scan_cancel: Arc<AtomicBool>,

    cleaning: bool,
    clean_rx: Option<Receiver<CleanEvent>>,
    moved_to_trash_total: u64,

    show_confirm_modal: bool,
    status_text: String,
    last_error: Option<String>,
}

impl DevSweepGui {
    fn new(ctx: egui::Context, initial_dir: Option<PathBuf>) -> Self {
        let mut app = Self {
            ctx,
            selected_root: None,
            entries: Vec::new(),
            skipped_items: Vec::new(),
            selected_paths: HashSet::new(),
            filter_query: String::new(),
            sort_column: SortColumn::Size,
            sort_ascending: false,
            scanning: false,
            scanned_dirs: 0,
            scan_summary: ScanSummary::default(),
            scan_rx: None,
            scan_cancel: Arc::new(AtomicBool::new(false)),
            cleaning: false,
            clean_rx: None,
            moved_to_trash_total: 0,
            show_confirm_modal: false,
            status_text: "请点击左上角「选择文件夹」开始扫描开发项目构建缓存。".to_string(),
            last_error: None,
        };

        if let Some(dir) = initial_dir {
            app.start_scan(dir);
        }

        app
    }

    fn start_scan(&mut self, root: PathBuf) {
        self.scan_cancel.store(true, Ordering::Relaxed);
        self.selected_root = Some(root.clone());
        self.entries.clear();
        self.skipped_items.clear();
        self.selected_paths.clear(); // Always default unchecked
        self.scanned_dirs = 0;
        self.scan_summary = ScanSummary::default();
        self.scanning = true;
        self.show_confirm_modal = false;
        self.last_error = None;
        self.status_text = format!("正在后台扫描：{} ...", root.display());

        let (tx, rx) = mpsc::channel();
        let cancel = Arc::new(AtomicBool::new(false));
        let cancel_worker = Arc::clone(&cancel);
        let ctx_worker = self.ctx.clone();

        let opts = ScanOptions {
            roots: vec![root],
            ..Default::default()
        };

        thread::spawn(move || {
            let (inner_tx, inner_rx) = mpsc::channel();
            let ctx_forward = ctx_worker.clone();
            let forwarder = thread::spawn(move || {
                for ev in inner_rx {
                    let is_finished = matches!(ev, ScanEvent::Finished(_));
                    let send_ok = tx.send(ev).is_ok();
                    ctx_forward.request_repaint();
                    if !send_ok || is_finished {
                        break;
                    }
                }
            });

            scan_streaming(&opts, &inner_tx, &cancel_worker);
            drop(inner_tx);
            let _ = forwarder.join();
            ctx_worker.request_repaint();
        });

        self.scan_rx = Some(rx);
        self.scan_cancel = cancel;
    }

    fn stop_scan(&mut self) {
        self.scan_cancel.store(true, Ordering::Relaxed);
        self.status_text = "正在停止扫描...".to_string();
    }

    fn start_clean_to_trash(&mut self) {
        let targets = self.selected_entries();
        if targets.is_empty() {
            self.show_confirm_modal = false;
            return;
        }

        self.cleaning = true;
        self.show_confirm_modal = false;
        self.last_error = None;
        self.status_text = format!("正在将 {} 个目录移入系统回收站...", targets.len());

        let (tx, rx) = mpsc::channel();
        let ctx_worker = self.ctx.clone();

        thread::spawn(move || {
            let total = targets.len();
            let mut removed_count = 0usize;
            let mut failed_count = 0usize;
            let mut moved_bytes = 0u64;
            let mut first_error = None;

            for (idx, entry) in targets.into_iter().enumerate() {
                let label = format!("{}/{}", entry.project_name, entry.artifact_name);
                let _ = tx.send(CleanEvent::Progress {
                    current: idx + 1,
                    total,
                    label,
                });
                ctx_worker.request_repaint();

                // GUI v0.2.0 only supports Move to Trash (no permanent delete).
                match clean_single_entry(&entry, DeleteMode::Trash, false) {
                    Ok(bytes) => {
                        removed_count += 1;
                        moved_bytes = moved_bytes.saturating_add(bytes);
                        let _ = tx.send(CleanEvent::Removed {
                            path: entry.path,
                            bytes,
                        });
                    }
                    Err(err) => {
                        failed_count += 1;
                        let msg = format!("{}: {err}", entry.path.display());
                        if first_error.is_none() {
                            first_error = Some(msg.clone());
                        }
                        let _ = tx.send(CleanEvent::Failed {
                            path: entry.path,
                            error: msg,
                        });
                    }
                }
                ctx_worker.request_repaint();
            }

            let _ = tx.send(CleanEvent::Finished {
                removed_count,
                failed_count,
                moved_bytes,
                first_error,
            });
            ctx_worker.request_repaint();
        });

        self.clean_rx = Some(rx);
    }

    fn poll_events(&mut self) {
        let mut needs_sort = false;
        let mut scan_events = Vec::new();
        if let Some(rx) = &self.scan_rx {
            while let Ok(ev) = rx.try_recv() {
                scan_events.push(ev);
            }
        }

        let mut scan_finished = false;
        for ev in scan_events {
            match ev {
                ScanEvent::Found(entry) => {
                    self.entries.push(entry);
                    needs_sort = true;
                }
                ScanEvent::Skipped(item) => {
                    self.skipped_items.push(item);
                }
                ScanEvent::Progress { scanned_dirs } => {
                    self.scanned_dirs = scanned_dirs;
                }
                ScanEvent::Finished(summary) => {
                    self.scan_summary = summary;
                    self.scanning = false;
                    scan_finished = true;
                    if self.scan_summary.cancelled {
                        self.status_text = format!(
                            "扫描已停止：已发现 {} 个目录（共 {}）。",
                            self.entries.len(),
                            format_size(self.total_bytes(), BINARY)
                        );
                    } else if self.entries.is_empty() {
                        self.status_text = format!(
                            "扫描完成（{} ms）：未发现可清理的构建缓存目录。",
                            self.scan_summary.elapsed_ms
                        );
                    } else {
                        self.status_text = format!(
                            "扫描完成（{} ms）：共发现 {} 个目录，总计 {}。默认不勾选，请按需勾选后清理。",
                            self.scan_summary.elapsed_ms,
                            self.entries.len(),
                            format_size(self.total_bytes(), BINARY)
                        );
                    }
                }
            }
        }
        if scan_finished {
            self.scan_rx = None;
        }
        if needs_sort {
            self.apply_sort();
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
                    self.status_text = format!("正在移入回收站 [{current}/{total}]：{label} ...");
                }
                CleanEvent::Removed { path, bytes } => {
                    self.entries.retain(|e| e.path != path);
                    self.selected_paths.remove(&path);
                    self.moved_to_trash_total = self.moved_to_trash_total.saturating_add(bytes);
                }
                CleanEvent::Failed { path, error } => {
                    self.selected_paths.remove(&path);
                    self.last_error = Some(error);
                }
                CleanEvent::Finished {
                    removed_count,
                    failed_count,
                    moved_bytes,
                    first_error,
                } => {
                    self.cleaning = false;
                    clean_finished = true;
                    if failed_count == 0 {
                        self.status_text = format!(
                            "已将 {} 个目录（{}）移入系统回收站。清空回收站后磁盘空间才会实际释放。",
                            removed_count,
                            format_size(moved_bytes, BINARY)
                        );
                    } else {
                        self.last_error = first_error;
                        self.status_text = format!(
                            "已移入回收站 {} 个（{}），另有 {} 个失败（详见下方错误提示）。",
                            removed_count,
                            format_size(moved_bytes, BINARY),
                            failed_count
                        );
                    }
                }
            }
        }
        if clean_finished {
            self.clean_rx = None;
        }
    }

    fn toggle_sort(&mut self, col: SortColumn) {
        if self.sort_column == col {
            self.sort_ascending = !self.sort_ascending;
        } else {
            self.sort_column = col;
            self.sort_ascending = matches!(
                col,
                SortColumn::Project | SortColumn::Kind | SortColumn::Path
            );
        }
        self.apply_sort();
    }

    fn apply_sort(&mut self) {
        let asc = self.sort_ascending;
        let col = self.sort_column;
        self.entries.sort_by(|a, b| {
            let ord = match col {
                SortColumn::Project => a
                    .project_name
                    .to_ascii_lowercase()
                    .cmp(&b.project_name.to_ascii_lowercase())
                    .then_with(|| b.size_bytes.cmp(&a.size_bytes)),
                SortColumn::Kind => (a.ecosystem.display_name(), a.artifact_name.as_str())
                    .cmp(&(b.ecosystem.display_name(), b.artifact_name.as_str()))
                    .then_with(|| b.size_bytes.cmp(&a.size_bytes)),
                SortColumn::Size => a
                    .size_bytes
                    .cmp(&b.size_bytes)
                    .then_with(|| a.path.cmp(&b.path)),
                SortColumn::IdleDays => a
                    .age_days
                    .cmp(&b.age_days)
                    .then_with(|| a.size_bytes.cmp(&b.size_bytes)),
                SortColumn::Path => a.path.cmp(&b.path),
            };
            if asc {
                ord
            } else {
                ord.reverse()
            }
        });
    }

    fn visible_indices(&self) -> Vec<usize> {
        let q = self.filter_query.trim().to_ascii_lowercase();
        self.entries
            .iter()
            .enumerate()
            .filter(|(_, e)| {
                if q.is_empty() {
                    return true;
                }
                e.project_name.to_ascii_lowercase().contains(&q)
                    || e.artifact_name.to_ascii_lowercase().contains(&q)
                    || e.ecosystem.as_str().contains(&q)
                    || e.ecosystem.display_name().to_ascii_lowercase().contains(&q)
                    || e.path.to_string_lossy().to_ascii_lowercase().contains(&q)
            })
            .map(|(i, _)| i)
            .collect()
    }

    fn selected_entries(&self) -> Vec<ArtifactEntry> {
        self.entries
            .iter()
            .filter(|e| self.selected_paths.contains(&e.path))
            .cloned()
            .collect()
    }

    fn selected_summary(&self) -> (usize, u64, usize) {
        let mut count = 0usize;
        let mut bytes = 0u64;
        let mut caution_count = 0usize;
        for entry in &self.entries {
            if self.selected_paths.contains(&entry.path) {
                count += 1;
                bytes = bytes.saturating_add(entry.size_bytes);
                if entry.risk == RiskLevel::Caution {
                    caution_count += 1;
                }
            }
        }
        (count, bytes, caution_count)
    }

    fn total_bytes(&self) -> u64 {
        self.entries.iter().map(|e| e.size_bytes).sum()
    }

    fn select_all_safe_visible(&mut self) {
        let visible = self.visible_indices();
        let mut skipped_caution = 0usize;
        for idx in visible {
            let entry = &self.entries[idx];
            if entry.risk == RiskLevel::Safe {
                self.selected_paths.insert(entry.path.clone());
            } else {
                skipped_caution += 1;
            }
        }
        if skipped_caution > 0 {
            self.status_text = format!(
                "已全选当前列表中的安全项（已自动跳过 {skipped_caution} 个谨慎项，如需清理请手动勾选）。"
            );
        }
    }

    fn sort_header_label(&self, title: &str, col: SortColumn) -> String {
        if self.sort_column == col {
            let arrow = if self.sort_ascending { "▲" } else { "▼" };
            format!("{title} {arrow}")
        } else {
            title.to_string()
        }
    }

    fn draw_top_panel(&mut self, ctx: &egui::Context) {
        egui::TopBottomPanel::top("top_bar")
            .frame(
                egui::Frame::new()
                    .fill(Color32::WHITE)
                    .inner_margin(egui::Margin::symmetric(14, 10))
                    .stroke(egui::Stroke::new(1.0_f32, Color32::from_rgb(226, 232, 240))),
            )
            .show(ctx, |ui| {
                // Row 1: Folder selection & actions
                ui.horizontal(|ui| {
                    let pick_btn = egui::Button::new(
                        RichText::new("选择文件夹").strong().color(Color32::WHITE),
                    )
                    .fill(Color32::from_rgb(37, 99, 235))
                    .min_size(Vec2::new(104.0, 30.0));

                    if ui.add_enabled(!self.cleaning, pick_btn).clicked() {
                        if let Some(folder) = rfd::FileDialog::new()
                            .set_title("选择要扫描的项目文件夹")
                            .pick_folder()
                        {
                            self.start_scan(folder);
                        }
                    }

                    if self.scanning {
                        if ui.button("停止扫描").clicked() {
                            self.stop_scan();
                        }
                        ui.spinner();
                        ui.label(
                            RichText::new(format!(
                                "扫描中（已遍历 {} 个目录）...",
                                self.scanned_dirs
                            ))
                            .color(Color32::from_rgb(180, 83, 9)),
                        );
                    } else if let Some(root) = self.selected_root.clone() {
                        if ui
                            .add_enabled(!self.cleaning, egui::Button::new("重新扫描"))
                            .clicked()
                        {
                            self.start_scan(root);
                        }
                    }

                    ui.separator();

                    let dir_display = self
                        .selected_root
                        .as_deref()
                        .map(|p| p.display().to_string())
                        .unwrap_or_else(|| "尚未选择目录".to_string());
                    ui.label(
                        RichText::new(format!("当前目录：{dir_display}"))
                            .color(Color32::from_rgb(51, 65, 85)),
                    );
                });

                ui.add_space(6.0);

                // Row 2: Search, bulk safe selection, and primary Clean button
                let (sel_count, sel_bytes, _) = self.selected_summary();
                ui.horizontal(|ui| {
                    ui.label("筛选：");
                    ui.add(
                        egui::TextEdit::singleline(&mut self.filter_query)
                            .hint_text("按项目名、语言、产物或路径过滤...")
                            .desired_width(260.0),
                    );
                    if !self.filter_query.is_empty() && ui.button("清空").clicked() {
                        self.filter_query.clear();
                    }

                    ui.separator();

                    if ui
                        .add_enabled(
                            !self.entries.is_empty() && !self.cleaning,
                            egui::Button::new("全选安全项"),
                        )
                        .clicked()
                    {
                        self.select_all_safe_visible();
                    }

                    if ui
                        .add_enabled(
                            !self.selected_paths.is_empty() && !self.cleaning,
                            egui::Button::new("取消全选"),
                        )
                        .clicked()
                    {
                        self.selected_paths.clear();
                    }

                    ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                        let clean_label = if sel_count > 0 {
                            format!(
                                "清理（移入回收站：{sel_count} 项，{}）",
                                format_size(sel_bytes, BINARY)
                            )
                        } else {
                            "清理（移入回收站）".to_string()
                        };
                        let can_clean = sel_count > 0 && !self.cleaning && !self.scanning;
                        let clean_btn = egui::Button::new(
                            RichText::new(clean_label).strong().color(if can_clean {
                                Color32::WHITE
                            } else {
                                Color32::from_rgb(148, 163, 184)
                            }),
                        )
                        .fill(if can_clean {
                            Color32::from_rgb(220, 38, 38)
                        } else {
                            Color32::from_rgb(226, 232, 240)
                        })
                        .min_size(Vec2::new(150.0, 30.0));

                        if ui.add_enabled(can_clean, clean_btn).clicked() {
                            self.show_confirm_modal = true;
                        }
                    });
                });

                ui.add_space(6.0);

                // Row 3: Summary metrics bar
                ui.horizontal_wrapped(|ui| {
                    metric_chip(
                        ui,
                        "发现目录",
                        &format!("{} 个", self.entries.len()),
                        Color32::from_rgb(30, 64, 175),
                    );
                    metric_chip(
                        ui,
                        "扫描总体积",
                        &format_size(self.total_bytes(), BINARY),
                        Color32::from_rgb(180, 83, 9),
                    );
                    metric_chip(
                        ui,
                        "已勾选",
                        &format!("{} 个 ({})", sel_count, format_size(sel_bytes, BINARY)),
                        Color32::from_rgb(21, 128, 61),
                    );
                    metric_chip(
                        ui,
                        "已移入回收站",
                        &format!(
                            "{}（清空回收站后释放空间）",
                            format_size(self.moved_to_trash_total, BINARY)
                        ),
                        Color32::from_rgb(100, 116, 139),
                    );

                    let mut protected = Vec::new();
                    if self.scan_summary.skipped_nested_git > 0 {
                        protected.push(format!(
                            "嵌套 .git {}",
                            self.scan_summary.skipped_nested_git
                        ));
                    }
                    if self.scan_summary.skipped_git_tracked > 0 {
                        protected.push(format!(
                            "Git 已跟踪 {}",
                            self.scan_summary.skipped_git_tracked
                        ));
                    }
                    if self.scan_summary.skipped_home_app_dirs > 0 {
                        protected.push(format!(
                            "主目录应用 {}",
                            self.scan_summary.skipped_home_app_dirs
                        ));
                    }
                    if self.scan_summary.skipped_symlinks > 0 {
                        protected.push(format!("软链接 {}", self.scan_summary.skipped_symlinks));
                    }
                    if !protected.is_empty() {
                        metric_chip(
                            ui,
                            "已自动保护跳过",
                            &protected.join(" / "),
                            Color32::from_rgb(71, 85, 105),
                        );
                    }
                });
            });
    }

    fn draw_bottom_panel(&mut self, ctx: &egui::Context) {
        egui::TopBottomPanel::bottom("status_bar")
            .frame(
                egui::Frame::new()
                    .fill(Color32::WHITE)
                    .inner_margin(egui::Margin::symmetric(14, 8))
                    .stroke(egui::Stroke::new(1.0_f32, Color32::from_rgb(226, 232, 240))),
            )
            .show(ctx, |ui| {
                ui.horizontal(|ui| {
                    if self.cleaning {
                        ui.spinner();
                    }
                    ui.label(RichText::new(&self.status_text).color(Color32::from_rgb(30, 41, 59)));
                });

                if let Some(err) = &self.last_error {
                    ui.label(
                        RichText::new(format!("错误：{err}")).color(Color32::from_rgb(185, 28, 28)),
                    );
                }

                if !self.skipped_items.is_empty() {
                    egui::CollapsingHeader::new(
                        RichText::new(format!(
                            "已自动跳过 {} 个受保护目录（点击展开原因）",
                            self.skipped_items.len()
                        ))
                        .color(Color32::from_rgb(100, 116, 139)),
                    )
                    .default_open(false)
                    .show(ui, |ui| {
                        egui::ScrollArea::vertical()
                            .max_height(90.0)
                            .show(ui, |ui| {
                                for item in &self.skipped_items {
                                    ui.label(format!(
                                        "• {}  —  {}",
                                        item.path.display(),
                                        translate_skip_reason(&item.reason)
                                    ));
                                }
                            });
                    });
                }
            });
    }

    fn draw_table_panel(&mut self, ctx: &egui::Context) {
        egui::CentralPanel::default()
            .frame(
                egui::Frame::new()
                    .fill(Color32::from_rgb(248, 250, 252))
                    .inner_margin(egui::Margin::symmetric(14, 10)),
            )
            .show(ctx, |ui| {
                if self.selected_root.is_none() {
                    ui.vertical_centered(|ui| {
                        ui.add_space(120.0);
                        ui.heading(
                            RichText::new("devsweep 开发缓存安全清理工具")
                                .size(24.0)
                                .color(Color32::from_rgb(15, 23, 42)),
                        );
                        ui.add_space(12.0);
                        ui.label(
                            RichText::new(
                                "仅根据项目标记识别可重建缓存；不跟随软链接；跳过含 Git 已跟踪文件或嵌套 .git 的目录。",
                            )
                            .color(Color32::from_rgb(71, 85, 105)),
                        );
                        ui.add_space(6.0);
                        ui.label(
                            RichText::new(
                                "默认不勾选任何目录，图形版仅支持移入系统回收站（不提供永久删除）。",
                            )
                            .color(Color32::from_rgb(71, 85, 105)),
                        );
                        ui.add_space(20.0);
                        let big_btn = egui::Button::new(
                            RichText::new("选择文件夹并开始扫描")
                                .size(15.0)
                                .strong()
                                .color(Color32::WHITE),
                        )
                        .fill(Color32::from_rgb(37, 99, 235))
                        .min_size(Vec2::new(200.0, 38.0));
                        if ui.add(big_btn).clicked() {
                            if let Some(folder) = rfd::FileDialog::new()
                                .set_title("选择要扫描的项目文件夹")
                                .pick_folder()
                            {
                                self.start_scan(folder);
                            }
                        }
                    });
                    return;
                }

                let visible = self.visible_indices();
                if visible.is_empty() && !self.scanning {
                    ui.vertical_centered(|ui| {
                        ui.add_space(100.0);
                        ui.label(
                            RichText::new("当前筛选条件下没有可清理的构建缓存目录。")
                                .size(15.0)
                                .color(Color32::from_rgb(100, 116, 139)),
                        );
                    });
                    return;
                }

                let mut clicked_sort: Option<SortColumn> = None;
                let mut toggle_path: Option<PathBuf> = None;
                let available_height = ui.available_height();

                egui::Frame::new()
                    .fill(Color32::WHITE)
                    .corner_radius(egui::CornerRadius::same(6))
                    .stroke(egui::Stroke::new(1.0_f32, Color32::from_rgb(226, 232, 240)))
                    .inner_margin(egui::Margin::same(6))
                    .show(ui, |ui| {
                        let table = TableBuilder::new(ui)
                            .striped(true)
                            .resizable(true)
                            .cell_layout(egui::Layout::left_to_right(egui::Align::Center))
                            .column(Column::exact(42.0)) // Checkbox
                            .column(Column::initial(155.0).at_least(100.0)) // Project
                            .column(Column::initial(205.0).at_least(150.0)) // Kind + Caution tag
                            .column(Column::initial(100.0).at_least(80.0)) // Size
                            .column(Column::initial(85.0).at_least(70.0)) // Idle days
                            .column(Column::remainder().at_least(240.0)) // Full path + caution reason
                            .min_scrolled_height(0.0)
                            .max_scroll_height(available_height - 20.0);

                        table
                            .header(28.0, |mut header| {
                                header.col(|ui| {
                                    ui.strong("选择");
                                });
                                header.col(|ui| {
                                    let lbl = self.sort_header_label("项目", SortColumn::Project);
                                    if ui
                                        .add(egui::Button::new(RichText::new(lbl).strong()).frame(false))
                                        .clicked()
                                    {
                                        clicked_sort = Some(SortColumn::Project);
                                    }
                                });
                                header.col(|ui| {
                                    let lbl = self.sort_header_label("类型", SortColumn::Kind);
                                    if ui
                                        .add(egui::Button::new(RichText::new(lbl).strong()).frame(false))
                                        .clicked()
                                    {
                                        clicked_sort = Some(SortColumn::Kind);
                                    }
                                });
                                header.col(|ui| {
                                    let lbl = self.sort_header_label("大小", SortColumn::Size);
                                    if ui
                                        .add(egui::Button::new(RichText::new(lbl).strong()).frame(false))
                                        .clicked()
                                    {
                                        clicked_sort = Some(SortColumn::Size);
                                    }
                                });
                                header.col(|ui| {
                                    let lbl =
                                        self.sort_header_label("闲置天数", SortColumn::IdleDays);
                                    if ui
                                        .add(egui::Button::new(RichText::new(lbl).strong()).frame(false))
                                        .clicked()
                                    {
                                        clicked_sort = Some(SortColumn::IdleDays);
                                    }
                                });
                                header.col(|ui| {
                                    let lbl = self.sort_header_label("完整路径", SortColumn::Path);
                                    if ui
                                        .add(egui::Button::new(RichText::new(lbl).strong()).frame(false))
                                        .clicked()
                                    {
                                        clicked_sort = Some(SortColumn::Path);
                                    }
                                });
                            })
                            .body(|body| {
                                body.rows(30.0, visible.len(), |mut row| {
                                    let idx = visible[row.index()];
                                    let entry = &self.entries[idx];
                                    let mut checked = self.selected_paths.contains(&entry.path);
                                    let is_caution = entry.risk == RiskLevel::Caution;
                                    let caution_reason = caution_reason_zh(entry);

                                    row.col(|ui| {
                                        let resp = ui.add_enabled(
                                            !self.cleaning,
                                            egui::Checkbox::without_text(&mut checked),
                                        );
                                        if resp.changed() {
                                            toggle_path = Some(entry.path.clone());
                                        }
                                    });

                                    row.col(|ui| {
                                        ui.label(
                                            RichText::new(&entry.project_name)
                                                .strong()
                                                .color(Color32::from_rgb(15, 23, 42)),
                                        );
                                    });

                                    row.col(|ui| {
                                        let eco_color = ecosystem_badge_color(entry.ecosystem);
                                        ui.label(
                                            RichText::new(format!(
                                                "{} / {}",
                                                entry.ecosystem.display_name(),
                                                entry.artifact_name
                                            ))
                                            .color(eco_color)
                                            .strong(),
                                        );
                                        if let Some(reason) = caution_reason {
                                            ui.label(
                                                RichText::new("[谨慎]")
                                                    .color(Color32::from_rgb(180, 83, 9))
                                                    .strong(),
                                            )
                                            .on_hover_text(reason);
                                        }
                                    });

                                    row.col(|ui| {
                                        let size_color = if entry.size_bytes >= 500 * 1024 * 1024 {
                                            Color32::from_rgb(185, 28, 28)
                                        } else if entry.size_bytes >= 100 * 1024 * 1024 {
                                            Color32::from_rgb(180, 83, 9)
                                        } else {
                                            Color32::from_rgb(30, 41, 59)
                                        };
                                        ui.label(
                                            RichText::new(format_size(entry.size_bytes, BINARY))
                                                .color(size_color)
                                                .strong(),
                                        );
                                    });

                                    row.col(|ui| {
                                        let age_color = if entry.age_days >= 30 {
                                            Color32::from_rgb(180, 83, 9)
                                        } else {
                                            Color32::from_rgb(51, 65, 85)
                                        };
                                        ui.label(
                                            RichText::new(format!("{} 天", entry.age_days))
                                                .color(age_color),
                                        );
                                    });

                                    row.col(|ui| {
                                        let path_text = entry.path.display().to_string();
                                        if let Some(reason) = caution_reason {
                                            ui.label(
                                                RichText::new(format!("{path_text}  （谨慎：{reason}）"))
                                                    .color(if is_caution {
                                                        Color32::from_rgb(146, 64, 14)
                                                    } else {
                                                        Color32::from_rgb(51, 65, 85)
                                                    }),
                                            )
                                            .on_hover_text(format!("{path_text}\n谨慎原因：{reason}"));
                                        } else {
                                            ui.label(
                                                RichText::new(&path_text)
                                                    .color(Color32::from_rgb(51, 65, 85)),
                                            )
                                            .on_hover_text(path_text);
                                        }
                                    });
                                });
                            });
                    });

                if let Some(col) = clicked_sort {
                    self.toggle_sort(col);
                }
                if let Some(path) = toggle_path {
                    if !self.selected_paths.remove(&path) {
                        self.selected_paths.insert(path);
                    }
                }
            });
    }

    fn draw_confirm_modal(&mut self, ctx: &egui::Context) {
        if !self.show_confirm_modal {
            return;
        }

        let targets = self.selected_entries();
        if targets.is_empty() {
            self.show_confirm_modal = false;
            return;
        }

        let (count, bytes, caution_count) = self.selected_summary();

        // Dim background overlay to keep modal focus clear
        let screen_rect = ctx.screen_rect();
        let painter = ctx.layer_painter(egui::LayerId::new(
            egui::Order::Middle,
            egui::Id::new("modal_backdrop"),
        ));
        painter.rect_filled(screen_rect, 0.0, Color32::from_black_alpha(110));

        let mut confirm_clicked = false;
        let mut cancel_clicked = false;

        egui::Window::new("确认移入回收站")
            .collapsible(false)
            .resizable(true)
            .anchor(egui::Align2::CENTER_CENTER, Vec2::ZERO)
            .default_width(680.0)
            .max_height(520.0)
            .show(ctx, |ui| {
                ui.label(
                    RichText::new(format!(
                        "即将把以下 {count} 个目录（共 {}）移入系统回收站：",
                        format_size(bytes, BINARY)
                    ))
                    .size(15.0)
                    .strong(),
                );
                ui.add_space(4.0);
                ui.label(
                    RichText::new(
                        "提示：移入回收站不会立即减少磁盘占用，清空系统回收站后空间才会实际释放。执行前将再次复检项目标记、软链接和 Git 状态。",
                    )
                    .color(Color32::from_rgb(71, 85, 105)),
                );

                if caution_count > 0 {
                    ui.add_space(4.0);
                    ui.label(
                        RichText::new(format!(
                            "注意：勾选项中包含 {caution_count} 个谨慎目录，请确认其中没有手写文件或无法还原的依赖。"
                        ))
                        .color(Color32::from_rgb(185, 28, 28))
                        .strong(),
                    );
                }

                ui.add_space(8.0);
                egui::Frame::new()
                    .fill(Color32::from_rgb(248, 250, 252))
                    .stroke(egui::Stroke::new(1.0_f32, Color32::from_rgb(203, 213, 225)))
                    .corner_radius(egui::CornerRadius::same(4))
                    .inner_margin(egui::Margin::same(8))
                    .show(ui, |ui| {
                        egui::ScrollArea::vertical()
                            .max_height(260.0)
                            .show(ui, |ui| {
                                for (i, entry) in targets.iter().enumerate() {
                                    let reason_suffix = caution_reason_zh(entry)
                                        .map(|r| format!("  [谨慎：{r}]"))
                                        .unwrap_or_default();
                                    let line = format!(
                                        "{}. {}  ({}){}",
                                        i + 1,
                                        entry.path.display(),
                                        format_size(entry.size_bytes, BINARY),
                                        reason_suffix
                                    );
                                    let color = if entry.risk == RiskLevel::Caution {
                                        Color32::from_rgb(180, 83, 9)
                                    } else {
                                        Color32::from_rgb(30, 41, 59)
                                    };
                                    ui.label(RichText::new(line).color(color));
                                }
                            });
                    });

                ui.add_space(12.0);
                ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                    let ok_btn = egui::Button::new(
                        RichText::new("确认移入回收站").strong().color(Color32::WHITE),
                    )
                    .fill(Color32::from_rgb(220, 38, 38))
                    .min_size(Vec2::new(130.0, 32.0));
                    if ui.add(ok_btn).clicked() {
                        confirm_clicked = true;
                    }

                    let cancel_btn =
                        egui::Button::new("取消").min_size(Vec2::new(80.0, 32.0));
                    if ui.add(cancel_btn).clicked() {
                        cancel_clicked = true;
                    }
                });
            });

        if confirm_clicked {
            self.start_clean_to_trash();
        } else if cancel_clicked {
            self.show_confirm_modal = false;
        }
    }
}

impl eframe::App for DevSweepGui {
    fn update(&mut self, ctx: &egui::Context, _frame: &mut eframe::Frame) {
        self.poll_events();

        if self.scanning || self.cleaning {
            ctx.request_repaint_after(Duration::from_millis(100));
        }

        self.draw_top_panel(ctx);
        self.draw_bottom_panel(ctx);
        self.draw_table_panel(ctx);
        self.draw_confirm_modal(ctx);
    }

    fn on_exit(&mut self, _gl: Option<&eframe::glow::Context>) {
        self.scan_cancel.store(true, Ordering::Relaxed);
    }
}

fn metric_chip(ui: &mut egui::Ui, label: &str, value: &str, color: Color32) {
    egui::Frame::new()
        .fill(Color32::from_rgb(241, 245, 249))
        .corner_radius(egui::CornerRadius::same(4))
        .inner_margin(egui::Margin::symmetric(8, 3))
        .show(ui, |ui| {
            ui.horizontal(|ui| {
                ui.spacing_mut().item_spacing.x = 4.0;
                ui.label(RichText::new(format!("{label}:")).color(Color32::from_rgb(71, 85, 105)));
                ui.label(RichText::new(value).color(color).strong());
            });
        });
}

fn caution_reason_zh(entry: &ArtifactEntry) -> Option<&'static str> {
    if entry.risk != RiskLevel::Caution {
        return None;
    }

    if entry.ecosystem == Ecosystem::Node && entry.artifact_name == "node_modules" {
        return Some("未找到 lockfile，删除后可能难以还原一致依赖");
    }

    match entry.artifact_name.as_str() {
        "dist" => Some("dist 输出目录可能包含手写或已提交文件"),
        "build" => Some("build 目录可能包含手写或已提交文件"),
        name if name.starts_with("cmake-build-") => {
            Some("CMake 构建目录可能包含手动配置，清理前请确认")
        }
        _ => Some("谨慎目录，清理前请确认内容可重建"),
    }
}

fn translate_skip_reason(reason: &str) -> String {
    if let Some(rest) = reason.strip_prefix("contains nested .git metadata at ") {
        format!("内部存在嵌套 .git：{rest}")
    } else if reason == "contains Git-tracked files" {
        "目录内包含 Git 已跟踪文件".to_string()
    } else {
        reason.to_string()
    }
}

fn ecosystem_badge_color(eco: Ecosystem) -> Color32 {
    match eco {
        Ecosystem::Rust => Color32::from_rgb(185, 28, 28),
        Ecosystem::Node => Color32::from_rgb(21, 128, 61),
        Ecosystem::Python => Color32::from_rgb(29, 78, 216),
        Ecosystem::Java => Color32::from_rgb(180, 83, 9),
        Ecosystem::DotNet => Color32::from_rgb(126, 34, 206),
        Ecosystem::Zig => Color32::from_rgb(161, 98, 7),
        Ecosystem::Swift => Color32::from_rgb(220, 38, 38),
        Ecosystem::Cpp => Color32::from_rgb(14, 116, 144),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn explains_caution_reasons_in_chinese() {
        let node_caution = ArtifactEntry {
            path: PathBuf::from("demo/node_modules"),
            project_root: PathBuf::from("demo"),
            project_name: "demo".to_string(),
            artifact_name: "node_modules".to_string(),
            ecosystem: Ecosystem::Node,
            risk: RiskLevel::Caution,
            description: String::new(),
            size_bytes: 1024,
            file_count: 1,
            age_days: 0,
        };
        let reason = caution_reason_zh(&node_caution).unwrap();
        assert!(reason.contains("lockfile"));

        let dist_caution = ArtifactEntry {
            artifact_name: "dist".to_string(),
            ..node_caution.clone()
        };
        assert!(caution_reason_zh(&dist_caution).unwrap().contains("dist"));

        let safe_entry = ArtifactEntry {
            risk: RiskLevel::Safe,
            ..node_caution
        };
        assert!(caution_reason_zh(&safe_entry).is_none());
    }

    #[cfg(target_os = "windows")]
    #[test]
    fn locates_system_chinese_font_on_windows() {
        let font = load_system_chinese_font();
        assert!(
            font.is_some(),
            "expected at least one Windows Chinese system font to load"
        );
    }
}
