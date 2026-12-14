use std::f32::consts::TAU;
use std::path::PathBuf;
use std::process::Command;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{mpsc, Arc};
use std::thread;

#[cfg(windows)]
use std::os::windows::process::CommandExt;

use eframe::egui::{
    self, Align, Color32, CornerRadius, Layout, Margin, Pos2, Rect, Sense, Stroke, Vec2,
    ViewportCommand,
};

use clean_me::cleaner::ffmpeg::detect_ffmpeg;
use clean_me::cleaner::{collect_input_files, run_batch, BatchSummary, ProgressUpdate};
use clean_me::config::{AppConfig, Engine, MetadataScope, OutputMode};

const BG_MAIN: Color32 = Color32::from_rgb(20, 21, 24);
const BG_PANEL: Color32 = Color32::from_rgb(27, 29, 34);
const BG_PANEL_HOVER: Color32 = Color32::from_rgb(33, 38, 48);
const BORDER_SUBTLE: Color32 = Color32::from_rgb(46, 51, 62);
const TEXT_PRIMARY: Color32 = Color32::from_rgb(236, 238, 242);
const TEXT_MUTED: Color32 = Color32::from_rgb(142, 149, 165);
const TEXT_DIMMED: Color32 = Color32::from_rgb(90, 96, 110);
const ACCENT: Color32 = Color32::from_rgb(79, 140, 255);
const SEGMENT_ACTIVE: Color32 = Color32::from_rgb(46, 91, 204);
const SEGMENT_HOVER: Color32 = Color32::from_rgb(38, 42, 52);
const SUCCESS: Color32 = Color32::from_rgb(52, 211, 153);
const ERROR_COL: Color32 = Color32::from_rgb(248, 113, 113);

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum View {
    Drop,
    Config,
}

enum WorkerMsg {
    Progress(ProgressUpdate),
    Done(BatchSummary),
}

enum DropState {
    Idle,
    Processing {
        current: usize,
        total: usize,
        current_name: String,
    },
    Done(BatchSummary),
}

pub struct MediaCleanerApp {
    config: AppConfig,
    ffmpeg_path: Option<PathBuf>,
    view: View,
    state: DropState,
    rx: Option<mpsc::Receiver<WorkerMsg>>,
    cancel_flag: Option<Arc<AtomicBool>>,
    pending_initial: Vec<PathBuf>,
    notice: Option<String>,
}

impl MediaCleanerApp {
    pub fn new(
        cc: &eframe::CreationContext<'_>,
        mut config: AppConfig,
        initial_paths: Vec<PathBuf>,
        start_in_settings: bool,
    ) -> Self {
        apply_dark_visuals(&cc.egui_ctx);
        let ffmpeg_path = detect_ffmpeg();
        if ffmpeg_path.is_none() && config.engine != Engine::Native {
            config.engine = Engine::Native;
            config.save();
        }

        Self {
            config,
            ffmpeg_path,
            view: if start_in_settings {
                View::Config
            } else {
                View::Drop
            },
            state: DropState::Idle,
            rx: None,
            cancel_flag: None,
            pending_initial: initial_paths,
            notice: None,
        }
    }

    fn is_processing(&self) -> bool {
        matches!(self.state, DropState::Processing { .. })
    }

    fn start_cleaning(&mut self, ctx: &egui::Context, raw_paths: Vec<PathBuf>) {
        if raw_paths.is_empty() || self.is_processing() {
            return;
        }
        self.notice = None;

        if self.config.output_mode == OutputMode::TargetFolder && self.config.target_folder.is_none()
        {
            if let Some(folder) = rfd::FileDialog::new().pick_folder() {
                self.config.target_folder = Some(folder);
                self.config.save();
            } else {
                self.notice = Some("Pick a target folder in Settings to export.".to_string());
                return;
            }
        }

        let entries = collect_input_files(&raw_paths, &self.config);
        if entries.is_empty() {
            self.notice = Some("No supported MP4/MOV/PNG/JPEG/WebP files found.".to_string());
            return;
        }

        let total = entries.len();
        let first_name = entries[0]
            .source
            .file_name()
            .and_then(|n| n.to_str())
            .unwrap_or("file")
            .to_string();

        let (tx, rx) = mpsc::channel();
        let cancel = Arc::new(AtomicBool::new(false));
        let cancel_worker = Arc::clone(&cancel);
        let cfg = self.config.clone();
        let ff = self.ffmpeg_path.clone();
        let repaint_ctx = ctx.clone();

        self.rx = Some(rx);
        self.cancel_flag = Some(cancel);
        self.state = DropState::Processing {
            current: 1,
            total,
            current_name: first_name,
        };

        thread::spawn(move || {
            let summary = run_batch(&entries, &cfg, ff.as_deref(), &cancel_worker, |prog| {
                let _ = tx.send(WorkerMsg::Progress(prog));
                repaint_ctx.request_repaint();
            });
            let _ = tx.send(WorkerMsg::Done(summary));
            repaint_ctx.request_repaint();
        });
    }

    fn poll_worker(&mut self) {
        let Some(ref rx) = self.rx else {
            return;
        };
        let mut finished = None;
        while let Ok(msg) = rx.try_recv() {
            match msg {
                WorkerMsg::Progress(p) => {
                    self.state = DropState::Processing {
                        current: p.current_index,
                        total: p.total,
                        current_name: p.current_name,
                    };
                }
                WorkerMsg::Done(summary) => {
                    finished = Some(summary);
                }
            }
        }
        if let Some(summary) = finished {
            self.rx = None;
            self.cancel_flag = None;
            self.state = DropState::Done(summary);
        }
    }

    fn toggle_always_on_top(&mut self, ctx: &egui::Context) {
        self.config.always_on_top = !self.config.always_on_top;
        self.config.save();
        let level = if self.config.always_on_top {
            egui::WindowLevel::AlwaysOnTop
        } else {
            egui::WindowLevel::Normal
        };
        ctx.send_viewport_cmd(ViewportCommand::WindowLevel(level));
    }

    fn render_header(&mut self, ui: &mut egui::Ui, ctx: &egui::Context) {
        let row_w = ui.available_width();
        ui.allocate_ui_with_layout(
            Vec2::new(row_w, 28.0),
            Layout::left_to_right(Align::Center),
            |ui| {
                ui.spacing_mut().item_spacing = Vec2::ZERO;
                match self.view {
                    View::Drop => {
                        ui.label(
                            egui::RichText::new("MediaCleaner")
                                .size(13.5)
                                .strong()
                                .color(TEXT_PRIMARY),
                        );
                        ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                            ui.spacing_mut().item_spacing = Vec2::new(4.0, 0.0);
                            let gear_resp = icon_button(ui, "Settings", |painter, rect, color| {
                                draw_gear_icon(painter, rect.center(), 5.5, color);
                            });
                            if gear_resp.clicked() && !self.is_processing() {
                                self.view = View::Config;
                            }

                            let pin_active = self.config.always_on_top;
                            let pin_tip = if pin_active {
                                "Always on top: ON"
                            } else {
                                "Always on top: OFF"
                            };
                            let pin_resp =
                                icon_button_active(ui, pin_tip, pin_active, |painter, rect, col| {
                                    draw_pin_icon(painter, rect.center(), col, pin_active);
                                });
                            if pin_resp.clicked() {
                                self.toggle_always_on_top(ctx);
                            }
                        });
                    }
                    View::Config => {
                        let back_resp = back_button(ui);
                        if back_resp.clicked() {
                            self.view = View::Drop;
                        }
                        ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                            ui.label(
                                egui::RichText::new("Settings")
                                    .size(13.5)
                                    .strong()
                                    .color(TEXT_PRIMARY),
                            );
                        });
                    }
                }
            },
        );
    }

    fn render_footer(&mut self, ui: &mut egui::Ui) {
        let row_w = ui.available_width();
        ui.allocate_ui_with_layout(
            Vec2::new(row_w, 20.0),
            Layout::centered_and_justified(egui::Direction::LeftToRight),
            |ui| {
                let summary_text = self.config.status_summary();
                let resp = ui.add(
                    egui::Label::new(
                        egui::RichText::new(summary_text)
                            .size(11.0)
                            .color(TEXT_MUTED),
                    )
                    .truncate()
                    .sense(Sense::click()),
                );
                if resp.hovered() {
                    ui.ctx().set_cursor_icon(egui::CursorIcon::PointingHand);
                }
                if resp.clicked() && !self.is_processing() {
                    self.view = View::Config;
                }
            },
        );
    }

    fn render_drop_view(&mut self, ui: &mut egui::Ui, ctx: &egui::Context) {
        let is_hovering_files = ctx.input(|i| !i.raw.hovered_files.is_empty());
        let dropped_paths: Vec<PathBuf> = ctx.input(|i| {
            i.raw
                .dropped_files
                .iter()
                .filter_map(|f| f.path.clone())
                .collect()
        });
        if !dropped_paths.is_empty() && !self.is_processing() {
            self.start_cleaning(ctx, dropped_paths);
        }

        let avail = ui.available_size();
        let zone_size = Vec2::new(avail.x.max(120.0), avail.y.max(120.0));
        let (zone_rect, zone_resp) = ui.allocate_exact_size(zone_size, Sense::click());

        let is_idle = matches!(self.state, DropState::Idle);
        if is_idle && zone_resp.hovered() {
            ctx.set_cursor_icon(egui::CursorIcon::PointingHand);
        }

        let fill = if is_hovering_files {
            BG_PANEL_HOVER
        } else if is_idle && zone_resp.hovered() {
            Color32::from_rgb(30, 33, 40)
        } else {
            BG_PANEL
        };
        let border_col = if is_hovering_files {
            ACCENT
        } else if is_idle && zone_resp.hovered() {
            Color32::from_rgb(76, 86, 108)
        } else {
            BORDER_SUBTLE
        };

        ui.painter()
            .rect_filled(zone_rect, CornerRadius::same(10), fill);
        draw_dashed_rounded_rect(
            ui.painter(),
            zone_rect.shrink(1.0),
            9.0,
            Stroke::new(if is_hovering_files { 1.6_f32 } else { 1.2_f32 }, border_col),
            6.0,
            4.5,
        );

        let inner_rect = zone_rect.shrink(12.0);
        let click_browse = is_idle && zone_resp.clicked();

        ui.scope_builder(egui::UiBuilder::new().max_rect(inner_rect), |ui| {
            ui.spacing_mut().item_spacing = Vec2::ZERO;
            match &self.state {
                DropState::Idle => {
                    let content_h = 76.0;
                    let pad = ((inner_rect.height() - content_h) * 0.5).max(0.0);
                    ui.add_space(pad);

                    // 28x28 icon centered
                    ui.allocate_ui_with_layout(
                        Vec2::new(inner_rect.width(), 28.0),
                        Layout::centered_and_justified(egui::Direction::LeftToRight),
                        |ui| {
                            let (icon_rect, _) =
                                ui.allocate_exact_size(Vec2::splat(28.0), Sense::hover());
                            draw_drop_tray_icon(
                                ui.painter(),
                                icon_rect.center(),
                                if is_hovering_files { ACCENT } else { TEXT_MUTED },
                            );
                        },
                    );
                    ui.add_space(8.0);
                    centered_line(
                        ui,
                        inner_rect.width(),
                        20.0,
                        egui::RichText::new("Drag files here")
                            .size(15.0)
                            .strong()
                            .color(if is_hovering_files { ACCENT } else { TEXT_PRIMARY }),
                    );
                    ui.add_space(4.0);
                    if let Some(ref notice) = self.notice {
                        centered_line(
                            ui,
                            inner_rect.width(),
                            16.0,
                            egui::RichText::new(notice)
                                .size(11.0)
                                .color(Color32::from_rgb(251, 191, 36)),
                        );
                    } else {
                        centered_line(
                            ui,
                            inner_rect.width(),
                            16.0,
                            egui::RichText::new("or click to browse")
                                .size(11.5)
                                .color(TEXT_MUTED),
                        );
                    }
                }
                DropState::Processing {
                    current,
                    total,
                    current_name,
                } => {
                    let content_h = 98.0;
                    let pad = ((inner_rect.height() - content_h) * 0.5).max(0.0);
                    ui.add_space(pad);

                    centered_line(
                        ui,
                        inner_rect.width(),
                        20.0,
                        egui::RichText::new(format!("Cleaning {current} / {total}"))
                            .size(13.5)
                            .strong()
                            .color(TEXT_PRIMARY),
                    );
                    ui.add_space(4.0);
                    centered_line(
                        ui,
                        inner_rect.width(),
                        16.0,
                        egui::RichText::new(truncate_middle(current_name, 36))
                            .size(11.0)
                            .color(TEXT_MUTED),
                    );
                    ui.add_space(12.0);

                    let frac = (*current as f32 / (*total).max(1) as f32).clamp(0.0, 1.0);
                    let bar_w = (inner_rect.width() - 48.0).clamp(120.0, 240.0);
                    ui.allocate_ui_with_layout(
                        Vec2::new(inner_rect.width(), 6.0),
                        Layout::centered_and_justified(egui::Direction::LeftToRight),
                        |ui| {
                            let (bar_rect, _) =
                                ui.allocate_exact_size(Vec2::new(bar_w, 6.0), Sense::hover());
                            ui.painter().rect_filled(
                                bar_rect,
                                CornerRadius::same(3),
                                Color32::from_rgb(38, 42, 52),
                            );
                            let fill_w = (bar_rect.width() * frac).max(if frac > 0.0 { 6.0 } else { 0.0 });
                            if fill_w > 0.0 {
                                let fill_rect = Rect::from_min_size(
                                    bar_rect.min,
                                    Vec2::new(fill_w, bar_rect.height()),
                                );
                                ui.painter()
                                    .rect_filled(fill_rect, CornerRadius::same(3), ACCENT);
                            }
                        },
                    );
                    ui.add_space(14.0);

                    ui.allocate_ui_with_layout(
                        Vec2::new(inner_rect.width(), 26.0),
                        Layout::centered_and_justified(egui::Direction::LeftToRight),
                        |ui| {
                            if fixed_button(ui, "Cancel", Vec2::new(78.0, 26.0), TEXT_PRIMARY)
                                .clicked()
                            {
                                if let Some(ref flag) = self.cancel_flag {
                                    flag.store(true, Ordering::Relaxed);
                                }
                            }
                        },
                    );
                }
                DropState::Done(summary) => {
                    let summary = summary.clone();
                    let has_errors = !summary.failed.is_empty();

                    if !has_errors {
                        let content_h = 84.0;
                        let pad = ((inner_rect.height() - content_h) * 0.5).max(0.0);
                        ui.add_space(pad);
                    } else {
                        ui.add_space(6.0);
                    }

                    let headline = format_summary_headline(&summary);
                    let head_color = if has_errors && summary.cleaned_count == 0 {
                        ERROR_COL
                    } else if summary.cancelled {
                        Color32::from_rgb(251, 191, 36)
                    } else {
                        SUCCESS
                    };
                    centered_line(
                        ui,
                        inner_rect.width(),
                        20.0,
                        egui::RichText::new(headline)
                            .size(13.0)
                            .strong()
                            .color(head_color),
                    );
                    ui.add_space(if has_errors { 10.0 } else { 12.0 });

                    let has_folder = summary.open_folder_target.is_some();
                    let row_w = if has_folder { 96.0 + 8.0 + 64.0 } else { 64.0 };
                    let side_pad = ((inner_rect.width() - row_w) * 0.5).max(0.0);

                    ui.allocate_ui_with_layout(
                        Vec2::new(inner_rect.width(), 26.0),
                        Layout::left_to_right(Align::Center),
                        |ui| {
                            ui.spacing_mut().item_spacing = Vec2::ZERO;
                            ui.add_space(side_pad);
                            if let Some(ref folder) = summary.open_folder_target {
                                if fixed_button(
                                    ui,
                                    "Open folder",
                                    Vec2::new(96.0, 26.0),
                                    TEXT_PRIMARY,
                                )
                                .clicked()
                                {
                                    open_in_explorer(folder);
                                }
                                ui.add_space(8.0);
                            }
                            if fixed_button(ui, "Clear", Vec2::new(64.0, 26.0), TEXT_MUTED)
                                .clicked()
                            {
                                self.state = DropState::Idle;
                            }
                        },
                    );

                    if has_errors {
                        ui.add_space(8.0);
                        let err_h = (inner_rect.height() - 6.0 - 20.0 - 10.0 - 26.0 - 8.0).max(32.0);
                        egui::ScrollArea::vertical()
                            .max_height(err_h)
                            .auto_shrink([false, false])
                            .show(ui, |ui| {
                                for (name, err) in &summary.failed {
                                    ui.label(
                                        egui::RichText::new(format!(
                                            "{}: {}",
                                            truncate_middle(name, 18),
                                            err
                                        ))
                                        .size(10.5)
                                        .color(ERROR_COL),
                                    );
                                }
                            });
                    } else {
                        ui.add_space(10.0);
                        centered_line(
                            ui,
                            inner_rect.width(),
                            16.0,
                            egui::RichText::new("Drop more files anytime")
                                .size(11.0)
                                .color(TEXT_MUTED),
                        );
                    }
                }
            }
        });

        if click_browse {
            if let Some(files) = pick_media_files(self.config.engine) {
                self.start_cleaning(ctx, files);
            }
        }
    }

    fn render_config_view(&mut self, ui: &mut egui::Ui) {
        let mut changed = false;

        egui::ScrollArea::vertical()
            .auto_shrink([false, false])
            .show(ui, |ui| {
                ui.spacing_mut().item_spacing = Vec2::ZERO;
                let full_w = ui.available_width();

                // Section 1: OUTPUT MODE
                section_heading(ui, "OUTPUT MODE");
                ui.add_space(4.0);

                let mode_items = [
                    ("Replace", OutputMode::ReplaceInPlace, true, None),
                    ("Subfolder", OutputMode::Subfolder, true, None),
                    ("Target", OutputMode::TargetFolder, true, None),
                ];
                if segmented_control(ui, full_w, &mut self.config.output_mode, &mode_items) {
                    changed = true;
                }

                ui.add_space(6.0);

                // Unified 34px detail card
                let (card_rect, _) =
                    ui.allocate_exact_size(Vec2::new(full_w, 34.0), Sense::hover());
                ui.painter()
                    .rect_filled(card_rect, CornerRadius::same(7), BG_PANEL);
                ui.painter().rect_stroke(
                    card_rect,
                    CornerRadius::same(7),
                    Stroke::new(1.0_f32, BORDER_SUBTLE),
                    egui::StrokeKind::Inside,
                );

                let card_inner = card_rect.shrink2(Vec2::new(10.0, 4.0));
                ui.scope_builder(egui::UiBuilder::new().max_rect(card_inner), |ui| {
                    ui.allocate_ui_with_layout(
                        card_inner.size(),
                        Layout::left_to_right(Align::Center),
                        |ui| {
                            ui.spacing_mut().item_spacing = Vec2::new(8.0, 0.0);
                            match self.config.output_mode {
                                OutputMode::ReplaceInPlace => {
                                    if ui
                                        .checkbox(
                                            &mut self.config.keep_backup,
                                            egui::RichText::new("Keep originals in _backup\\")
                                                .size(11.5)
                                                .color(TEXT_PRIMARY),
                                        )
                                        .changed()
                                    {
                                        changed = true;
                                    }
                                }
                                OutputMode::Subfolder => {
                                    ui.label(
                                        egui::RichText::new("Subfolder name")
                                            .size(11.5)
                                            .color(TEXT_MUTED),
                                    );
                                    let rem_w = ui.available_width().max(60.0);
                                    let edit = ui.add_sized(
                                        Vec2::new(rem_w, 22.0),
                                        egui::TextEdit::singleline(&mut self.config.subfolder_name)
                                            .hint_text("cleaned"),
                                    );
                                    if edit.changed() {
                                        changed = true;
                                    }
                                }
                                OutputMode::TargetFolder => {
                                    let full_path = self
                                        .config
                                        .target_folder
                                        .as_ref()
                                        .map(|p| p.to_string_lossy().into_owned());
                                    let path_text = full_path
                                        .as_deref()
                                        .map(|p| truncate_middle(p, 30))
                                        .unwrap_or_else(|| "No folder selected".to_string());
                                    let label_w = (card_inner.width() - 80.0).max(80.0);
                                    let lbl = ui.add_sized(
                                        Vec2::new(label_w, 22.0),
                                        egui::Label::new(
                                            egui::RichText::new(path_text)
                                                .size(11.5)
                                                .color(if full_path.is_some() {
                                                    TEXT_PRIMARY
                                                } else {
                                                    TEXT_MUTED
                                                }),
                                        )
                                        .truncate(),
                                    );
                                    if let Some(ref p) = full_path {
                                        lbl.on_hover_text(p);
                                    }
                                    ui.with_layout(
                                        Layout::right_to_left(Align::Center),
                                        |ui| {
                                            if fixed_button(
                                                ui,
                                                "Browse...",
                                                Vec2::new(72.0, 22.0),
                                                TEXT_PRIMARY,
                                            )
                                            .clicked()
                                            {
                                                if let Some(folder) =
                                                    rfd::FileDialog::new().pick_folder()
                                                {
                                                    self.config.target_folder = Some(folder);
                                                    changed = true;
                                                }
                                            }
                                        },
                                    );
                                }
                            }
                        },
                    );
                });

                ui.add_space(10.0);

                // Section 2: METADATA SCOPE
                section_heading(ui, "METADATA SCOPE");
                ui.add_space(4.0);

                let scope_items = [
                    ("C2PA + AI/Encoder", MetadataScope::C2paAndMetadata, true, None),
                    ("C2PA Only", MetadataScope::C2paOnly, true, None),
                ];
                if segmented_control(ui, full_w, &mut self.config.metadata_scope, &scope_items) {
                    changed = true;
                }

                ui.add_space(10.0);

                // Section 3: ENGINE
                section_heading(ui, "ENGINE");
                ui.add_space(4.0);

                let has_ffmpeg = self.ffmpeg_path.is_some();
                let ff_tip = if has_ffmpeg {
                    None
                } else {
                    Some("Requires ffmpeg.exe on PATH or next to MediaCleaner.exe")
                };
                let engine_items = [
                    ("Native", Engine::Native, true, None),
                    ("FFmpeg Copy", Engine::FfmpegRemux, has_ffmpeg, ff_tip),
                    ("Re-encode", Engine::FfmpegReencode, has_ffmpeg, ff_tip),
                ];
                if segmented_control(ui, full_w, &mut self.config.engine, &engine_items) {
                    changed = true;
                }
            });

        if changed {
            self.config.save();
        }
    }
}

impl eframe::App for MediaCleanerApp {
    fn update(&mut self, ctx: &egui::Context, _frame: &mut eframe::Frame) {
        self.poll_worker();

        if !self.pending_initial.is_empty() {
            let paths = std::mem::take(&mut self.pending_initial);
            self.start_cleaning(ctx, paths);
        }

        let header_frame = egui::Frame::NONE.fill(BG_MAIN).inner_margin(Margin {
            left: 14,
            right: 14,
            top: 10,
            bottom: 6,
        });

        egui::TopBottomPanel::top("header")
            .frame(header_frame)
            .show_separator_line(self.view == View::Config)
            .show(ctx, |ui| {
                self.render_header(ui, ctx);
            });

        if self.view == View::Drop {
            let footer_frame = egui::Frame::NONE.fill(BG_MAIN).inner_margin(Margin {
                left: 14,
                right: 14,
                top: 6,
                bottom: 10,
            });
            egui::TopBottomPanel::bottom("footer")
                .frame(footer_frame)
                .show_separator_line(false)
                .show(ctx, |ui| {
                    self.render_footer(ui);
                });
        }

        let center_margin = match self.view {
            View::Drop => Margin::symmetric(14, 2),
            View::Config => Margin {
                left: 14,
                right: 14,
                top: 8,
                bottom: 10,
            },
        };
        let panel_frame = egui::Frame::central_panel(&ctx.style())
            .fill(BG_MAIN)
            .inner_margin(center_margin);

        egui::CentralPanel::default().frame(panel_frame).show(ctx, |ui| {
            match self.view {
                View::Drop => self.render_drop_view(ui, ctx),
                View::Config => self.render_config_view(ui),
            }
        });
    }
}

fn apply_dark_visuals(ctx: &egui::Context) {
    let mut visuals = egui::Visuals::dark();
    visuals.window_fill = BG_MAIN;
    visuals.panel_fill = BG_MAIN;
    visuals.widgets.noninteractive.bg_fill = BG_PANEL;
    visuals.widgets.noninteractive.fg_stroke = Stroke::new(1.0_f32, TEXT_PRIMARY);
    visuals.widgets.noninteractive.bg_stroke = Stroke::new(1.0_f32, BORDER_SUBTLE);
    visuals.widgets.inactive.bg_fill = Color32::from_rgb(36, 40, 48);
    visuals.widgets.inactive.fg_stroke = Stroke::new(1.0_f32, TEXT_PRIMARY);
    visuals.widgets.hovered.bg_fill = Color32::from_rgb(48, 54, 66);
    visuals.widgets.hovered.fg_stroke = Stroke::new(1.0_f32, TEXT_PRIMARY);
    visuals.widgets.active.bg_fill = ACCENT;
    visuals.selection.bg_fill = ACCENT;
    ctx.set_visuals(visuals);
}

fn section_heading(ui: &mut egui::Ui, text: &str) {
    ui.label(
        egui::RichText::new(text)
            .size(10.5)
            .strong()
            .color(TEXT_MUTED),
    );
}

fn centered_line(ui: &mut egui::Ui, width: f32, height: f32, text: egui::RichText) {
    ui.allocate_ui_with_layout(
        Vec2::new(width, height),
        Layout::centered_and_justified(egui::Direction::LeftToRight),
        |ui| {
            ui.add(egui::Label::new(text).truncate());
        },
    );
}

fn fixed_button(ui: &mut egui::Ui, text: &str, size: Vec2, color: Color32) -> egui::Response {
    let (rect, resp) = ui.allocate_exact_size(size, Sense::click());
    if resp.hovered() {
        ui.ctx().set_cursor_icon(egui::CursorIcon::PointingHand);
    }
    let fill = if resp.is_pointer_button_down_on() {
        Color32::from_rgb(54, 60, 74)
    } else if resp.hovered() {
        Color32::from_rgb(46, 52, 64)
    } else {
        Color32::from_rgb(36, 40, 48)
    };
    ui.painter().rect_filled(rect, CornerRadius::same(6), fill);
    ui.painter().rect_stroke(
        rect,
        CornerRadius::same(6),
        Stroke::new(1.0_f32, BORDER_SUBTLE),
        egui::StrokeKind::Inside,
    );
    ui.painter().text(
        rect.center(),
        egui::Align2::CENTER_CENTER,
        text,
        egui::FontId::proportional(11.5),
        color,
    );
    resp
}

fn back_button(ui: &mut egui::Ui) -> egui::Response {
    let (rect, resp) = ui.allocate_exact_size(Vec2::new(62.0, 24.0), Sense::click());
    if resp.hovered() {
        ui.ctx().set_cursor_icon(egui::CursorIcon::PointingHand);
    }
    let fill = if resp.hovered() {
        Color32::from_rgb(38, 42, 52)
    } else {
        Color32::from_rgb(29, 32, 39)
    };
    ui.painter().rect_filled(rect, CornerRadius::same(6), fill);
    ui.painter().rect_stroke(
        rect,
        CornerRadius::same(6),
        Stroke::new(1.0_f32, BORDER_SUBTLE),
        egui::StrokeKind::Inside,
    );
    let chev_c = Pos2::new(rect.left() + 13.0, rect.center().y);
    let s = Stroke::new(1.5_f32, TEXT_PRIMARY);
    ui.painter().line_segment(
        [
            Pos2::new(chev_c.x + 2.5, chev_c.y - 3.5),
            Pos2::new(chev_c.x - 1.5, chev_c.y),
        ],
        s,
    );
    ui.painter().line_segment(
        [
            Pos2::new(chev_c.x - 1.5, chev_c.y),
            Pos2::new(chev_c.x + 2.5, chev_c.y + 3.5),
        ],
        s,
    );
    ui.painter().text(
        Pos2::new(rect.left() + 23.0, rect.center().y),
        egui::Align2::LEFT_CENTER,
        "Back",
        egui::FontId::proportional(12.0),
        TEXT_PRIMARY,
    );
    resp.on_hover_text("Return to drop window")
}

fn segmented_control<T: Copy + PartialEq>(
    ui: &mut egui::Ui,
    width: f32,
    current: &mut T,
    items: &[(&str, T, bool, Option<&str>)],
) -> bool {
    let mut changed = false;
    let total_h = 28.0;
    let pad = 2.0;
    let (container_rect, _) = ui.allocate_exact_size(Vec2::new(width, total_h), Sense::hover());

    ui.painter()
        .rect_filled(container_rect, CornerRadius::same(7), BG_PANEL);
    ui.painter().rect_stroke(
        container_rect,
        CornerRadius::same(7),
        Stroke::new(1.0_f32, BORDER_SUBTLE),
        egui::StrokeKind::Inside,
    );

    let inner = container_rect.shrink(pad);
    let count = items.len().max(1) as f32;
    let seg_w = inner.width() / count;
    let seg_h = inner.height();

    for (idx, (label, val, enabled, tooltip)) in items.iter().enumerate() {
        let x0 = inner.left() + seg_w * (idx as f32);
        let seg_rect = Rect::from_min_size(Pos2::new(x0, inner.top()), Vec2::new(seg_w, seg_h));
        let sense = if *enabled {
            Sense::click()
        } else {
            Sense::hover()
        };
        let mut resp = ui.interact(seg_rect, ui.id().with(("seg", idx, *label)), sense);
        if *enabled && resp.hovered() {
            ui.ctx().set_cursor_icon(egui::CursorIcon::PointingHand);
        }

        let selected = *current == *val;
        let bg = if selected {
            SEGMENT_ACTIVE
        } else if *enabled && resp.hovered() {
            SEGMENT_HOVER
        } else {
            Color32::TRANSPARENT
        };
        if bg != Color32::TRANSPARENT {
            ui.painter()
                .rect_filled(seg_rect, CornerRadius::same(5), bg);
        }

        let text_col = if selected {
            Color32::WHITE
        } else if !*enabled {
            TEXT_DIMMED
        } else if resp.hovered() {
            TEXT_PRIMARY
        } else {
            TEXT_MUTED
        };

        ui.painter().text(
            seg_rect.center(),
            egui::Align2::CENTER_CENTER,
            *label,
            egui::FontId::proportional(11.5),
            text_col,
        );

        if *enabled && resp.clicked() && !selected {
            *current = *val;
            changed = true;
        }
        if let Some(tip) = tooltip {
            resp = resp.on_hover_text(*tip);
            let _ = resp;
        }
    }

    changed
}

fn pick_media_files(engine: Engine) -> Option<Vec<PathBuf>> {
    let mut exts = vec!["mp4", "mov", "m4v", "png", "jpg", "jpeg", "webp"];
    if engine != Engine::Native {
        exts.extend(["mkv", "webm", "avi", "mts", "m2ts"]);
    }
    rfd::FileDialog::new()
        .add_filter("Media files", &exts)
        .pick_files()
}

fn open_in_explorer(folder: &PathBuf) {
    #[cfg(windows)]
    {
        let _ = Command::new("explorer")
            .arg(folder)
            .creation_flags(0x0800_0000)
            .spawn();
    }
    #[cfg(not(windows))]
    {
        let _ = Command::new("xdg-open").arg(folder).spawn();
    }
}

fn format_summary_headline(s: &BatchSummary) -> String {
    let mut parts = Vec::new();
    if s.cancelled {
        parts.push("Cancelled".to_string());
    }
    if s.cleaned_count > 0 {
        parts.push(format!("{} cleaned", s.cleaned_count));
    }
    if s.copied_count > 0 {
        parts.push(format!("{} copied", s.copied_count));
    }
    if s.skipped_count > 0 {
        parts.push(format!("{} skipped", s.skipped_count));
    }
    if !s.failed.is_empty() {
        parts.push(format!("{} failed", s.failed.len()));
    }
    if s.total_bytes_saved > 0 {
        parts.push(format!("-{}", format_bytes(s.total_bytes_saved as u64)));
    }
    if parts.is_empty() {
        "Done".to_string()
    } else {
        parts.join(" · ")
    }
}

fn format_bytes(bytes: u64) -> String {
    if bytes >= 1024 * 1024 {
        format!("{:.1} MB", bytes as f64 / (1024.0 * 1024.0))
    } else if bytes >= 1024 {
        format!("{} KB", bytes / 1024)
    } else {
        format!("{bytes} B")
    }
}

fn truncate_middle(s: &str, max_chars: usize) -> String {
    let count = s.chars().count();
    if count <= max_chars || max_chars < 6 {
        return s.to_string();
    }
    let keep = (max_chars - 3) / 2;
    let start: String = s.chars().take(keep).collect();
    let end: String = s.chars().skip(count - keep).collect();
    format!("{start}...{end}")
}

fn icon_button(
    ui: &mut egui::Ui,
    tooltip: &str,
    draw: impl FnOnce(&egui::Painter, Rect, Color32),
) -> egui::Response {
    icon_button_active(ui, tooltip, false, draw)
}

fn icon_button_active(
    ui: &mut egui::Ui,
    tooltip: &str,
    active: bool,
    draw: impl FnOnce(&egui::Painter, Rect, Color32),
) -> egui::Response {
    let (rect, resp) = ui.allocate_exact_size(Vec2::splat(24.0), Sense::click());
    if resp.hovered() {
        ui.ctx().set_cursor_icon(egui::CursorIcon::PointingHand);
    }
    let bg = if resp.hovered() {
        Color32::from_rgb(44, 49, 60)
    } else if active {
        Color32::from_rgba_unmultiplied(79, 140, 255, 36)
    } else {
        Color32::TRANSPARENT
    };
    if bg != Color32::TRANSPARENT {
        ui.painter().rect_filled(rect, CornerRadius::same(5), bg);
    }
    let color = if active {
        ACCENT
    } else if resp.hovered() {
        TEXT_PRIMARY
    } else {
        TEXT_MUTED
    };
    draw(ui.painter(), rect, color);
    resp.on_hover_text(tooltip)
}

fn draw_gear_icon(painter: &egui::Painter, c: Pos2, radius: f32, color: Color32) {
    painter.circle_stroke(c, radius * 0.68, Stroke::new(1.4_f32, color));
    painter.circle_stroke(c, radius * 0.24, Stroke::new(1.2_f32, color));
    for i in 0..8 {
        let a = (i as f32) * (TAU / 8.0);
        let p0 = Pos2::new(c.x + a.cos() * (radius * 0.72), c.y + a.sin() * (radius * 0.72));
        let p1 = Pos2::new(c.x + a.cos() * (radius * 1.12), c.y + a.sin() * (radius * 1.12));
        painter.line_segment([p0, p1], Stroke::new(1.6_f32, color));
    }
}

fn draw_pin_icon(painter: &egui::Painter, c: Pos2, color: Color32, filled: bool) {
    let cap_rect = Rect::from_min_max(
        Pos2::new(c.x - 3.5, c.y - 5.2),
        Pos2::new(c.x + 3.5, c.y - 3.2),
    );
    let collar = [
        Pos2::new(c.x - 2.3, c.y - 3.2),
        Pos2::new(c.x + 2.3, c.y - 3.2),
        Pos2::new(c.x + 4.3, c.y + 1.0),
        Pos2::new(c.x - 4.3, c.y + 1.0),
    ];

    if filled {
        painter.rect_filled(cap_rect, CornerRadius::same(1), color);
        painter.add(egui::Shape::convex_polygon(
            collar.to_vec(),
            color,
            Stroke::NONE,
        ));
    } else {
        painter.rect_stroke(
            cap_rect,
            CornerRadius::same(1),
            Stroke::new(1.2_f32, color),
            egui::StrokeKind::Middle,
        );
        painter.add(egui::Shape::closed_line(
            collar.to_vec(),
            Stroke::new(1.2_f32, color),
        ));
    }
    painter.line_segment(
        [Pos2::new(c.x, c.y + 1.0), Pos2::new(c.x, c.y + 6.0)],
        Stroke::new(1.5_f32, color),
    );
}

fn draw_drop_tray_icon(painter: &egui::Painter, c: Pos2, color: Color32) {
    let s = Stroke::new(1.6_f32, color);
    painter.line_segment([Pos2::new(c.x, c.y - 8.5), Pos2::new(c.x, c.y + 2.0)], s);
    painter.line_segment(
        [Pos2::new(c.x - 4.2, c.y - 2.2), Pos2::new(c.x, c.y + 2.4)],
        s,
    );
    painter.line_segment(
        [Pos2::new(c.x + 4.2, c.y - 2.2), Pos2::new(c.x, c.y + 2.4)],
        s,
    );
    painter.line_segment(
        [Pos2::new(c.x - 9.0, c.y + 3.0), Pos2::new(c.x - 9.0, c.y + 8.0)],
        s,
    );
    painter.line_segment(
        [Pos2::new(c.x - 9.0, c.y + 8.0), Pos2::new(c.x + 9.0, c.y + 8.0)],
        s,
    );
    painter.line_segment(
        [Pos2::new(c.x + 9.0, c.y + 8.0), Pos2::new(c.x + 9.0, c.y + 3.0)],
        s,
    );
}

fn draw_dashed_rounded_rect(
    painter: &egui::Painter,
    rect: Rect,
    radius: f32,
    stroke: Stroke,
    dash_len: f32,
    gap_len: f32,
) {
    let r = radius.min(rect.width() * 0.5).min(rect.height() * 0.5);
    let mut pts = Vec::new();
    let corner_steps = 4usize;

    let corners = [
        (Pos2::new(rect.right() - r, rect.top() + r), -TAU * 0.25, 0.0),
        (Pos2::new(rect.right() - r, rect.bottom() - r), 0.0, TAU * 0.25),
        (Pos2::new(rect.left() + r, rect.bottom() - r), TAU * 0.25, TAU * 0.5),
        (Pos2::new(rect.left() + r, rect.top() + r), TAU * 0.5, TAU * 0.75),
    ];

    for (center, a0, a1) in corners {
        for step in 0..=corner_steps {
            let t = step as f32 / corner_steps as f32;
            let a = a0 + (a1 - a0) * t;
            pts.push(Pos2::new(center.x + a.cos() * r, center.y + a.sin() * r));
        }
    }
    if let Some(&first) = pts.first() {
        pts.push(first);
    }

    painter.add(egui::Shape::dashed_line(&pts, stroke, dash_len, gap_len));
}
