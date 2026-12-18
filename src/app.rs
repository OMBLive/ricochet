//! Ricochet's single-window desktop UI.

use crate::capture::{CaptureNotice, CaptureNoticeKind, CaptureStream, SourceInfo, open_capture};
use crate::config::{
    AppSettings, ThemePref, default_save_folder, load_settings, resolve_save_folder,
    sanitize_filename, save_settings, suggested_filename,
};
use crate::engine::{Engine, EngineCommand, EngineEvent, Telemetry};
use crate::export::{
    ExportError, ExportOptions, ExportOutcome, ExportPlan, export_take_to_part, plan_export,
};
use crate::model::{
    APP_NAME, COPYRIGHT, EffectKind, Format, MAX_GAIN_DB, MIN_GAIN_DB, NORMALIZE_MAX_BOOST_DB,
    NORMALIZE_TARGET_DB, NoiseReduction, ProcessingSettings, REPOSITORY, WEBSITE, format_duration,
    format_peak_db, normalization_gain, preset_spec, target_channels, target_rate,
};
use crate::playback::{PlaybackEngine, PlaybackSnapshot, fraction_to_frame};
use crate::spool::{
    DraftEntry, Take, delete_draft, format_entry_duration, load_take, load_take_from_dir,
    mark_saved, new_session_id, rewrite_spool_ranges, scan_drafts, undo_spool_edit,
};
use chrono::TimeZone;
use crossbeam_channel::{Receiver, Sender, TryRecvError, unbounded};
use eframe::egui::{
    self, Align, Align2, Color32, CornerRadius, FontId, Frame, Layout, Margin, Pos2, RichText,
    Sense, Stroke, Vec2,
};
use std::fs;
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, AtomicU32, Ordering};
use std::time::{Duration, Instant};

const VERSION: &str = env!("CARGO_PKG_VERSION");
const SESSION_POLL: Duration = Duration::from_millis(33);
const SETTINGS_DEBOUNCE: Duration = Duration::from_millis(600);
const PREVIEW_SECONDS: f32 = 8.0;
const MIN_DRAFT_SECONDS: u64 = 30;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum UiState {
    Idle,
    Starting,
    Recording,
    Paused,
    Finalizing,
    Review,
    Saving,
    Saved,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum BannerKind {
    Info,
    Warn,
    Error,
}

#[derive(Debug, Clone)]
struct Banner {
    kind: BannerKind,
    text: String,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum PendingAction {
    /// Return to Idle after saving/discarding (New recording, Record again, Discard).
    GoIdle,
    /// Close the application after saving/discarding.
    CloseApp,
}

#[derive(Debug, Clone)]
enum Modal {
    None,
    Unsaved {
        action: PendingAction,
        title: String,
        body: String,
    },
    Overwrite {
        path: PathBuf,
        after: Option<PendingAction>,
        restore: Option<PendingAction>,
    },
    Recovery {
        drafts: Vec<DraftEntry>,
        warnings: Vec<String>,
        error: Option<String>,
    },
    Message {
        title: String,
        body: String,
    },
    CloseWhileSaving,
}

struct ExportJob {
    rx: Receiver<Result<ExportOutcome, ExportError>>,
    progress: Arc<AtomicU32>,
    cancel: Arc<AtomicBool>,
    final_path: PathBuf,
    part_path: PathBuf,
    after: Option<PendingAction>,
}

#[derive(Debug, Clone)]
struct EditUndo {
    frames: u64,
    peak_abs: f32,
    peaks: Vec<(f32, f32)>,
    interrupted: u64,
    label: &'static str,
}

#[derive(Debug, Clone, Copy)]
struct Palette {
    bg: Color32,
    card: Color32,
    card_soft: Color32,
    field: Color32,
    line: Color32,
    text: Color32,
    muted: Color32,
    accent: Color32,
    accent_text: Color32,
    record: Color32,
    record_text: Color32,
    warn: Color32,
    ok: Color32,
    wave: Color32,
    clip: Color32,
}

fn hex(v: u32) -> Color32 {
    Color32::from_rgb(
        ((v >> 16) & 0xff) as u8,
        ((v >> 8) & 0xff) as u8,
        (v & 0xff) as u8,
    )
}

fn palette(theme: ThemePref) -> Palette {
    match theme {
        ThemePref::Dark => Palette {
            bg: hex(0x0B0F14),
            card: hex(0x121922),
            card_soft: hex(0x0E151D),
            field: hex(0x0A1017),
            line: hex(0x253345),
            text: hex(0xE9F0F7),
            muted: hex(0x8EA1B6),
            accent: hex(0x56CCF2),
            accent_text: hex(0x05212B),
            record: hex(0xF2555C),
            record_text: hex(0x2B0709),
            warn: hex(0xF6B84B),
            ok: hex(0x62DB9B),
            wave: hex(0x5AD1E6),
            clip: hex(0xFF7B72),
        },
        ThemePref::Light => Palette {
            bg: hex(0xF3EFE7),
            card: hex(0xFFFCF6),
            card_soft: hex(0xF7F2E9),
            field: hex(0xEEE8DD),
            line: hex(0xD9D0C1),
            text: hex(0x1E2933),
            muted: hex(0x65707C),
            accent: hex(0x0E7490),
            accent_text: hex(0xFFFFFF),
            record: hex(0xD92D3A),
            record_text: hex(0xFFFFFF),
            warn: hex(0xB45309),
            ok: hex(0x15803D),
            wave: hex(0x0E7490),
            clip: hex(0xC81E1E),
        },
    }
}

fn apply_theme(ctx: &egui::Context, pref: ThemePref) {
    let p = palette(pref);
    let dark = pref == ThemePref::Dark;
    let mut v = if dark {
        egui::Visuals::dark()
    } else {
        egui::Visuals::light()
    };
    v.panel_fill = p.bg;
    v.window_fill = p.card;
    v.window_stroke = Stroke::new(1.0, p.line);
    v.window_corner_radius = CornerRadius::same(14);
    v.extreme_bg_color = p.field;
    v.faint_bg_color = p.card_soft;
    v.override_text_color = Some(p.text);
    v.hyperlink_color = p.accent;
    v.selection.bg_fill = p.accent.gamma_multiply(0.40);
    v.selection.stroke = Stroke::new(1.0, p.text);
    v.widgets.noninteractive.bg_fill = p.card;
    v.widgets.noninteractive.weak_bg_fill = p.card;
    v.widgets.noninteractive.bg_stroke = Stroke::new(1.0, p.line);
    v.widgets.noninteractive.fg_stroke = Stroke::new(1.0, p.text);
    v.widgets.inactive.bg_fill = p.line.gamma_multiply(0.65);
    v.widgets.inactive.weak_bg_fill = p.card_soft;
    v.widgets.inactive.bg_stroke = Stroke::new(1.0, p.line);
    v.widgets.inactive.fg_stroke = Stroke::new(1.0, p.text);
    v.widgets.hovered.bg_fill = p.line;
    v.widgets.hovered.weak_bg_fill = p.field;
    v.widgets.hovered.bg_stroke = Stroke::new(1.0, p.accent);
    v.widgets.hovered.fg_stroke = Stroke::new(1.0, p.text);
    v.widgets.active.bg_fill = p.accent;
    v.widgets.active.weak_bg_fill = p.accent;
    v.widgets.active.bg_stroke = Stroke::new(1.0, p.accent);
    v.widgets.active.fg_stroke = Stroke::new(1.0, p.accent_text);
    v.widgets.open.bg_fill = p.card_soft;
    v.widgets.open.weak_bg_fill = p.card_soft;
    v.widgets.open.bg_stroke = Stroke::new(1.0, p.line);
    v.widgets.open.fg_stroke = Stroke::new(1.0, p.text);
    for w in [
        &mut v.widgets.noninteractive,
        &mut v.widgets.inactive,
        &mut v.widgets.hovered,
        &mut v.widgets.active,
        &mut v.widgets.open,
    ] {
        w.corner_radius = CornerRadius::same(8);
    }
    ctx.set_theme(if dark {
        egui::ThemePreference::Dark
    } else {
        egui::ThemePreference::Light
    });
    ctx.set_visuals(v);
    ctx.all_styles_mut(|style| {
        style.spacing.item_spacing = Vec2::new(9.0, 8.0);
        style.spacing.button_padding = Vec2::new(12.0, 7.0);
        style.spacing.slider_width = 210.0;
        style.spacing.interact_size.y = 30.0;
    });
}

fn card(p: &Palette) -> Frame {
    Frame::new()
        .fill(p.card)
        .stroke(Stroke::new(1.0, p.line))
        .corner_radius(CornerRadius::same(14))
        .inner_margin(Margin::same(16))
}

fn fmt_bytes(bytes: u64) -> String {
    if bytes >= 1_000_000_000 {
        format!("{:.2} GB", bytes as f64 / 1e9)
    } else if bytes >= 1_000_000 {
        format!("{:.1} MB", bytes as f64 / 1e6)
    } else if bytes >= 1_000 {
        format!("{:.0} kB", bytes as f64 / 1e3)
    } else {
        format!("{bytes} bytes")
    }
}

fn fmt_local(unix: i64, pattern: &str) -> String {
    chrono::Local
        .timestamp_opt(unix, 0)
        .single()
        .map(|dt| dt.format(pattern).to_string())
        .unwrap_or_else(|| "unknown time".into())
}

fn source_channels_label(channels: u16) -> &'static str {
    match channels {
        1 => "mono",
        2 => "stereo",
        _ => "multi-channel",
    }
}

pub struct RicochetApp {
    state: UiState,
    settings: AppSettings,
    applied_theme: Option<ThemePref>,
    settings_dirty_since: Option<Instant>,
    settings_error_shown: bool,

    sources: Vec<SourceInfo>,
    selected_source: Option<String>,
    source_error: Option<String>,
    capture: Option<CaptureStream>,
    capture_tx: Sender<CaptureNotice>,
    capture_rx: Receiver<CaptureNotice>,
    capture_failed_msg: Option<String>,

    engine: Engine,
    playback: PlaybackEngine,
    playback_snap: PlaybackSnapshot,
    telemetry: Telemetry,
    sessions_root: PathBuf,
    take: Option<Take>,

    folder_input: String,
    filename_input: String,
    export: Option<ExportJob>,
    export_progress: f32,
    close_after_export_cancel: bool,
    last_save_error: Option<String>,

    banner: Option<Banner>,
    modal: Modal,
    recovery_rx: Option<Receiver<Result<Take, String>>>,

    /// Selected waveform range in source frames [start, end), Review only.
    selection: Option<(u64, u64)>,
    selection_anchor: Option<u64>,
    /// One level of undo for Cut / Trim edits (spool copy stays in the draft).
    edit_undo: Option<EditUndo>,

    allow_close: bool,
    after_stop_action: Option<PendingAction>,
    close_after_start: bool,
}

impl RicochetApp {
    pub fn new(cc: &eframe::CreationContext<'_>) -> Self {
        let loaded = load_settings();
        let settings = loaded.settings;
        let sessions_root = crate::spool::default_state_dir().join("sessions");
        let engine = Engine::spawn(sessions_root.clone());
        let (capture_tx, capture_rx) = unbounded();
        let playback = PlaybackEngine::spawn();
        let folder_input = settings
            .save_folder
            .clone()
            .unwrap_or_else(|| default_save_folder().to_string_lossy().into_owned());
        let filename_input = suggested_filename(settings.format.extension());
        let initial_processing = processing_from(&settings);
        engine.send(EngineCommand::Update(initial_processing));
        playback.set_volume(settings.playback_volume);

        let mut app = Self {
            state: UiState::Idle,
            settings,
            applied_theme: None,
            settings_dirty_since: None,
            settings_error_shown: false,
            sources: Vec::new(),
            selected_source: None,
            source_error: None,
            capture: None,
            capture_tx,
            capture_rx,
            capture_failed_msg: None,
            engine,
            playback,
            playback_snap: PlaybackSnapshot::default(),
            telemetry: Telemetry::default(),
            sessions_root,
            take: None,
            folder_input,
            filename_input,
            export: None,
            export_progress: 0.0,
            close_after_export_cancel: false,
            last_save_error: None,
            banner: None,
            modal: Modal::None,
            recovery_rx: None,
            selection: None,
            selection_anchor: None,
            edit_undo: None,
            allow_close: false,
            after_stop_action: None,
            close_after_start: false,
        };
        apply_theme(&cc.egui_ctx, app.settings.theme);
        app.applied_theme = Some(app.settings.theme);
        if let Some(w) = loaded.warning {
            app.banner = Some(Banner {
                kind: BannerKind::Warn,
                text: w,
            });
        }
        app.startup();
        app
    }

    fn startup(&mut self) {
        let (drafts, warnings) = scan_drafts(&self.sessions_root);
        if !drafts.is_empty() || !warnings.is_empty() {
            self.modal = Modal::Recovery {
                drafts,
                warnings,
                error: None,
            };
        }
        self.refresh_sources(true);
    }

    fn processing(&self) -> ProcessingSettings {
        processing_from(&self.settings)
    }

    fn notify_processing_changed(&mut self) {
        self.engine.send(EngineCommand::Update(self.processing()));
        self.mark_settings_dirty();
    }

    fn mark_settings_dirty(&mut self) {
        if self.settings_dirty_since.is_none() {
            self.settings_dirty_since = Some(Instant::now());
        }
    }

    fn persist_settings_now(&mut self) {
        self.settings_dirty_since = None;
        if let Err(e) = save_settings(&self.settings) {
            if !self.settings_error_shown {
                self.settings_error_shown = true;
                self.banner = Some(Banner {
                    kind: BannerKind::Warn,
                    text: format!("Settings could not be saved: {e}"),
                });
            }
        } else {
            self.settings_error_shown = false;
        }
    }

    fn update_snapshots(&mut self) {
        self.telemetry = self.engine.telemetry();
        self.playback_snap = self.playback.snapshot();
    }

    // ------------------------------------------------------------------
    // Capture / source management
    // ------------------------------------------------------------------

    fn stop_capture(&mut self) {
        // Drop the stream first so no further callbacks can enqueue notices.
        self.capture = None;
        while self.capture_rx.try_recv().is_ok() {}
        self.engine.send(EngineCommand::SetCapture(None));
    }

    fn refresh_sources(&mut self, initial: bool) {
        let previous = self.selected_source.clone();
        let list = crate::capture::list_sources();
        self.sources = list.sources;
        if self.sources.is_empty() {
            self.stop_capture();
            self.selected_source = None;
            self.source_error = Some(list.error.unwrap_or_else(|| {
                "No microphone or audio input was found. Connect an input and press Refresh.".into()
            }));
            return;
        }
        let exists = |id: &str, sources: &[SourceInfo]| sources.iter().any(|s| s.id == id);
        let mut fell_back = false;
        let chosen = previous
            .clone()
            .filter(|id| exists(id, &self.sources))
            .or_else(|| {
                self.settings
                    .last_source_id
                    .clone()
                    .filter(|id| exists(id, &self.sources))
            })
            .or_else(|| {
                self.sources
                    .iter()
                    .find(|s| s.is_default)
                    .map(|s| s.id.clone())
            })
            .or_else(|| self.sources.first().map(|s| s.id.clone()));
        if let (Some(prev), Some(chosen_id)) = (previous.as_deref(), chosen.as_deref()) {
            if prev != chosen_id && !initial {
                fell_back = true;
            }
        }
        self.selected_source = chosen;
        if let Some(id) = self.selected_source.clone() {
            if self.settings.last_source_id.as_deref() != Some(id.as_str()) {
                self.settings.last_source_id = Some(id);
                self.mark_settings_dirty();
            }
        }
        if fell_back {
            let name = self
                .sources
                .iter()
                .find(|s| Some(s.id.as_str()) == self.selected_source.as_deref())
                .map(|s| s.name.clone())
                .unwrap_or_else(|| "another source".into());
            self.banner = Some(Banner {
                kind: BannerKind::Info,
                text: format!("The previous input is no longer available. Switched to {name}."),
            });
        }
        if self.state == UiState::Idle {
            self.start_preview();
        }
    }

    /// Open the selected source and attach it to the engine without regard to
    /// live preview preferences. Recording can start even when preview is off.
    fn open_capture_for_selected(&mut self) {
        self.stop_capture();
        let Some(source) = self
            .selected_source
            .as_deref()
            .and_then(|id| self.sources.iter().find(|s| s.id == id).cloned())
        else {
            if self.sources.is_empty() {
                self.source_error
                    .get_or_insert_with(|| "No input source is available.".into());
            }
            return;
        };
        match open_capture(&source, self.capture_tx.clone()) {
            Ok(stream) => {
                self.engine
                    .send(EngineCommand::SetCapture(Some(stream.queue.clone())));
                self.capture = Some(stream);
                self.source_error = None;
            }
            Err(e) => {
                self.source_error = Some(e);
            }
        }
    }

    fn start_preview(&mut self) {
        if self.state != UiState::Idle {
            return;
        }
        self.stop_capture();
        if !self.settings.preview_enabled {
            self.source_error = None;
            return;
        }
        self.open_capture_for_selected();
    }

    fn begin_recording_clicked(&mut self) {
        if self.state != UiState::Idle {
            return;
        }
        if self.capture.is_none() {
            // Preview may be off; open the selected input just for recording.
            self.open_capture_for_selected();
        }
        if self.capture.is_some() && self.source_error.is_none() {
            self.start_recording();
        } else if let Some(err) = self.source_error.clone() {
            self.banner = Some(Banner {
                kind: BannerKind::Error,
                text: err,
            });
        }
    }

    fn select_source(&mut self, id: String) {
        if self.state != UiState::Idle || self.selected_source.as_deref() == Some(id.as_str()) {
            return;
        }
        self.selected_source = Some(id.clone());
        self.settings.last_source_id = Some(id);
        self.mark_settings_dirty();
        self.source_error = None;
        self.start_preview();
    }

    fn set_preview_enabled(&mut self, enabled: bool) {
        if self.settings.preview_enabled == enabled {
            return;
        }
        self.settings.preview_enabled = enabled;
        self.mark_settings_dirty();
        if self.state == UiState::Idle {
            if enabled {
                self.start_preview();
            } else {
                self.stop_capture();
                self.source_error = None;
            }
        }
    }

    // ------------------------------------------------------------------
    // Recording lifecycle
    // ------------------------------------------------------------------

    fn preflight_storage(&self, rate: u32, channels: u16) -> Result<(), String> {
        fs::create_dir_all(&self.sessions_root).map_err(|e| {
            format!(
                "Could not create the draft folder {}: {e}",
                self.sessions_root.display()
            )
        })?;
        let probe = self
            .sessions_root
            .join(format!(".probe-{}", std::process::id()));
        {
            use std::io::Write;
            let mut f = fs::OpenOptions::new()
                .write(true)
                .create(true)
                .truncate(true)
                .open(&probe)
                .map_err(|e| {
                    format!(
                        "The draft folder {} is not writable: {e}",
                        self.sessions_root.display()
                    )
                })?;
            f.write_all(b"ok").map_err(|e| {
                format!(
                    "The draft folder {} is not writable: {e}",
                    self.sessions_root.display()
                )
            })?;
        }
        let _ = fs::remove_file(&probe);
        let available = fs2::available_space(&self.sessions_root)
            .map_err(|e| format!("Could not check free space for drafts: {e}"))?;
        let need = MIN_DRAFT_SECONDS * rate as u64 * channels as u64 * 4 + 2 * 1024 * 1024;
        if available < need {
            return Err(format!(
                "Not enough free disk space to start recording. About {} MB is needed for the first {MIN_DRAFT_SECONDS} seconds; {} MB is available.",
                need / 1_000_000,
                available / 1_000_000
            ));
        }
        Ok(())
    }

    fn start_recording(&mut self) {
        if self.state != UiState::Idle {
            return;
        }
        let Some(cap) = self.capture.as_ref() else {
            self.banner = Some(Banner {
                kind: BannerKind::Error,
                text: "No usable input is connected. Choose a source or press Refresh.".into(),
            });
            return;
        };
        if self.source_error.is_some() {
            return;
        }
        let (rate, channels) = (cap.sample_rate, cap.channels);
        if let Err(e) = self.preflight_storage(rate, channels) {
            self.modal = Modal::Message {
                title: "Can't start recording".into(),
                body: e,
            };
            return;
        }
        self.persist_settings_now();
        self.capture_failed_msg = None;
        self.after_stop_action = None;
        self.close_after_start = false;
        self.banner = None;
        self.state = UiState::Starting;
        self.engine.send(EngineCommand::Start {
            id: new_session_id(),
        });
    }

    fn request_stop(&mut self, after: Option<PendingAction>) {
        match self.state {
            UiState::Recording | UiState::Paused => {
                if after.is_some() {
                    self.after_stop_action = after;
                }
                self.state = UiState::Finalizing;
                self.engine.send(EngineCommand::Stop);
            }
            UiState::Starting => {
                if after.is_some() {
                    self.after_stop_action = after;
                    self.close_after_start = true;
                }
            }
            UiState::Finalizing => {
                if after.is_some() {
                    self.after_stop_action = after;
                }
            }
            _ => {}
        }
    }

    fn toggle_pause(&mut self) {
        match self.state {
            UiState::Recording => {
                self.state = UiState::Paused;
                self.engine.send(EngineCommand::Pause);
            }
            UiState::Paused => {
                self.state = UiState::Recording;
                self.engine.send(EngineCommand::Resume);
            }
            _ => {}
        }
    }

    fn handle_engine_event(&mut self, ctx: &egui::Context, ev: EngineEvent) {
        match ev {
            EngineEvent::Started { .. } => {
                if self.state == UiState::Starting {
                    self.state = UiState::Recording;
                    if self.close_after_start {
                        self.close_after_start = false;
                        self.after_stop_action = Some(PendingAction::CloseApp);
                        self.state = UiState::Finalizing;
                        self.engine.send(EngineCommand::Stop);
                    }
                }
            }
            EngineEvent::Failed(message) => self.on_engine_failed(ctx, message),
            EngineEvent::TakeReady(take) => self.enter_review_from_take(ctx, *take),
        }
    }

    fn on_engine_failed(&mut self, _ctx: &egui::Context, message: String) {
        let was_starting = self.state == UiState::Starting;
        self.state = UiState::Idle;
        self.after_stop_action = None;
        self.close_after_start = false;
        self.stop_capture();
        if was_starting {
            self.banner = Some(Banner {
                kind: BannerKind::Error,
                text: message,
            });
            self.start_preview_if_enabled();
            return;
        }
        // A recording failed mid-way. Offer any recoverable draft rather than
        // silently discarding it.
        self.playback.unload();
        let (drafts, warnings) = scan_drafts(&self.sessions_root);
        self.modal = Modal::Message {
            title: "Recording stopped".into(),
            body: format!(
                "{message}\n\nThe draft was kept if any audio had been committed. Check Recover drafts on the next screen or relaunch."
            ),
        };
        if !drafts.is_empty() || !warnings.is_empty() {
            // Show immediately after the message is dismissed is not tracked;
            // expose drafts right away instead of hiding them behind the alert.
            self.banner = Some(Banner {
                kind: BannerKind::Error,
                text: message,
            });
            self.modal = Modal::Recovery {
                drafts,
                warnings,
                error: None,
            };
        }
        self.start_preview_if_enabled();
    }

    fn start_preview_if_enabled(&mut self) {
        if self.state == UiState::Idle {
            if self.settings.preview_enabled {
                self.start_preview();
            } else {
                self.stop_capture();
            }
        }
    }

    fn enter_review_from_take(&mut self, ctx: &egui::Context, take: Take) {
        self.stop_capture();
        let failure_msg = self.capture_failed_msg.take();
        let after_action = self.after_stop_action.take();
        self.close_after_start = false;
        if take.frames == 0 {
            let _ = delete_draft(&take.dir);
            self.playback.unload();
            self.take = None;
            self.clear_edit_state();
            self.state = UiState::Idle;
            let text = failure_msg.unwrap_or_else(|| "Nothing was recorded.".into());
            if let Some(action) = after_action {
                if action == PendingAction::CloseApp {
                    self.banner = None;
                    self.finish_close(ctx);
                    return;
                }
            }
            self.banner = Some(Banner {
                kind: BannerKind::Warn,
                text,
            });
            self.start_preview_if_enabled();
            return;
        }
        self.filename_input = suggested_filename(self.settings.format.extension());
        self.folder_input = self
            .settings
            .save_folder
            .clone()
            .unwrap_or_else(|| default_save_folder().to_string_lossy().into_owned());
        self.last_save_error = None;
        self.clear_edit_state();
        self.playback.load(take.clone());
        self.update_playback_normalization();
        self.take = Some(take.clone());
        self.state = UiState::Review;
        if let Some(msg) = failure_msg {
            self.banner = Some(Banner {
                kind: BannerKind::Warn,
                text: format!("{msg} The take was finalized and preserved."),
            });
        } else if take.interrupted > 0 {
            self.banner = Some(Banner {
                kind: BannerKind::Warn,
                text: format!(
                    "Recording had {} interruption{}. The take was preserved; listen before saving.",
                    take.interrupted,
                    if take.interrupted == 1 { "" } else { "s" }
                ),
            });
        } else if self
            .banner
            .as_ref()
            .is_some_and(|b| b.kind == BannerKind::Error)
        {
            self.banner = None;
        }
        if let Some(PendingAction::CloseApp) = after_action {
            self.open_unsaved_modal(PendingAction::CloseApp, ctx);
        }
    }

    fn open_unsaved_modal(&mut self, action: PendingAction, _ctx: &egui::Context) {
        let (title, body) = match action {
            PendingAction::CloseApp => (
                "Save before closing?".to_string(),
                "This recording has not been saved yet. Save it, discard it, or cancel and stay in Ricochet.".to_string(),
            ),
            PendingAction::GoIdle => (
                "Save this recording?".to_string(),
                "This recording has not been saved yet. Save it before continuing, or discard it.".to_string(),
            ),
        };
        self.modal = Modal::Unsaved {
            action,
            title,
            body,
        };
    }

    fn handle_capture_notice(&mut self, ctx: &egui::Context, notice: CaptureNotice) {
        match notice.kind {
            CaptureNoticeKind::Notice => {
                crate::log_line(&format!("capture notice: {}", notice.message));
                if self.banner.is_none() {
                    self.banner = Some(Banner {
                        kind: BannerKind::Warn,
                        text: notice.message,
                    });
                }
            }
            CaptureNoticeKind::Error => {
                crate::log_line(&format!("capture error: {}", notice.message));
                match self.state {
                    UiState::Idle => {
                        // Preview lost: drop the stream and fall back once to the
                        // current default source.
                        self.capture = None;
                        self.banner = Some(Banner {
                            kind: BannerKind::Warn,
                            text: format!("Input disconnected: {}", notice.message),
                        });
                        self.refresh_sources(false);
                    }
                    UiState::Recording | UiState::Paused => {
                        if self.capture_failed_msg.is_none() {
                            self.capture_failed_msg =
                                Some(format!("Input disconnected: {}", notice.message));
                            self.capture = None;
                            self.state = UiState::Finalizing;
                            self.engine.send(EngineCommand::Interrupted);
                        }
                    }
                    UiState::Starting | UiState::Finalizing => {
                        if self.capture_failed_msg.is_none() {
                            self.capture_failed_msg =
                                Some(format!("Input disconnected: {}", notice.message));
                        }
                    }
                    _ => {}
                }
            }
        }
        let _ = ctx;
    }

    // ------------------------------------------------------------------
    // Saving and review actions
    // ------------------------------------------------------------------

    fn export_options(&self) -> ExportOptions {
        ExportOptions {
            format: self.settings.format,
            preset: self.settings.preset(),
            downmix: self.settings.downmix,
            normalize: self.settings.normalize,
        }
    }

    /// Linear gain that peak-normalizes the current draft for Review playback.
    fn current_normalization_gain(&self) -> f32 {
        if !self.settings.normalize {
            return 1.0;
        }
        normalization_gain(self.take.as_ref().map(|t| t.peak_abs).unwrap_or(0.0))
    }

    fn update_playback_normalization(&mut self) {
        self.playback
            .set_normalization_gain(self.current_normalization_gain());
    }

    fn clear_edit_state(&mut self) {
        self.selection = None;
        self.selection_anchor = None;
        self.edit_undo = None;
    }

    /// Apply a destructive Cut/Trim edit to the draft spool and reload
    /// playback/metadata. The previous spool is kept for one-level undo.
    fn apply_edit(&mut self, keep_ranges: &[(u64, u64)], label: &'static str) {
        if self.state != UiState::Review {
            return;
        }
        let Some(old) = self.take.clone() else { return };
        self.playback.pause();
        if let Err(e) = rewrite_spool_ranges(&old.dir, old.frames, old.channels, keep_ranges) {
            self.modal = Modal::Message {
                title: "Couldn't edit recording".into(),
                body: format!("{e}\n\nThe take was left unchanged."),
            };
            return;
        }
        let undo = EditUndo {
            frames: old.frames,
            peak_abs: old.peak_abs,
            peaks: old.peaks.clone(),
            interrupted: old.interrupted,
            label,
        };
        let new_take = match load_take_from_dir(&old.dir) {
            Ok(t) => t,
            Err(e) => {
                // Put the previous spool back so metadata and audio stay in sync.
                let _ = undo_spool_edit(&old.dir, old.frames);
                self.modal = Modal::Message {
                    title: "Couldn't apply edit".into(),
                    body: format!(
                        "The edited draft could not be read back ({e}); the original take was kept."
                    ),
                };
                return;
            }
        };
        self.edit_undo = Some(undo);
        self.selection = None;
        self.selection_anchor = None;
        self.take = Some(new_take.clone());
        self.playback.load(new_take);
        self.update_playback_normalization();
        self.last_save_error = None;
        self.banner = Some(Banner {
            kind: BannerKind::Info,
            text: format!(
                "{label} applied. Undo last edit restores the previous version; the change is saved with this take."
            ),
        });
        self.playback_snap = self.playback.snapshot();
    }

    fn cut_selection(&mut self) {
        let (Some(take), Some((a, b))) = (self.take.clone(), self.selection) else {
            return;
        };
        let a = a.min(take.frames);
        let b = b.min(take.frames);
        if a >= b {
            self.selection = None;
            return;
        }
        let mut keep = Vec::new();
        if a > 0 {
            keep.push((0, a));
        }
        if b < take.frames {
            keep.push((b, take.frames));
        }
        if keep.is_empty() {
            self.selection = None;
            self.modal = Modal::Message {
                title: "Can't cut".into(),
                body: "The selection covers the whole recording. Use Discard if you do not want to keep the take."
                    .into(),
            };
            return;
        }
        self.apply_edit(&keep, "Cut");
    }

    fn trim_selection(&mut self) {
        let (Some(take), Some((a, b))) = (self.take.clone(), self.selection) else {
            return;
        };
        let a = a.min(take.frames);
        let b = b.min(take.frames);
        if a >= b {
            self.selection = None;
            return;
        }
        if a == 0 && b >= take.frames {
            self.selection = None;
            return;
        }
        self.apply_edit(&[(a, b)], "Trim");
    }

    fn undo_last_edit(&mut self) {
        if self.state != UiState::Review {
            return;
        }
        let Some(undo) = self.edit_undo.clone() else {
            return;
        };
        let Some(current) = self.take.clone() else {
            self.edit_undo = None;
            return;
        };
        self.playback.pause();
        if let Err(e) = undo_spool_edit(&current.dir, undo.frames) {
            self.modal = Modal::Message {
                title: "Couldn't undo".into(),
                body: format!("{e}\n\nThe current version was kept."),
            };
            return;
        }
        let restored = Take {
            frames: undo.frames,
            peak_abs: undo.peak_abs,
            peaks: undo.peaks,
            interrupted: undo.interrupted,
            ..current
        };
        self.edit_undo = None;
        self.selection = None;
        self.selection_anchor = None;
        self.take = Some(restored.clone());
        self.playback.load(restored);
        self.update_playback_normalization();
        self.last_save_error = None;
        self.banner = Some(Banner {
            kind: BannerKind::Info,
            text: format!("Undid the last {} edit.", undo.label.to_lowercase()),
        });
        self.playback_snap = self.playback.snapshot();
    }

    fn build_save_target(
        &self,
    ) -> Result<(Take, ExportOptions, ExportPlan, PathBuf, String), String> {
        let take = self
            .take
            .clone()
            .ok_or_else(|| "There is no recording to save.".to_string())?;
        let opts = self.export_options();
        let plan = plan_export(&take, &opts).map_err(|e| e.to_string())?;
        let folder = resolve_save_folder(&self.folder_input);
        let name = sanitize_filename(&self.filename_input, self.settings.format.extension());
        Ok((take, opts, plan, folder.join(&name), name))
    }

    fn request_save_from_panel(&mut self, ctx: &egui::Context) {
        if self.state != UiState::Review {
            return;
        }
        match self.build_save_target() {
            Ok((_, _, _, final_path, _)) => {
                self.last_save_error = None;
                if final_path.exists() {
                    self.modal = Modal::Overwrite {
                        path: final_path,
                        after: None,
                        restore: None,
                    };
                } else {
                    self.start_save(None, ctx);
                }
            }
            Err(e) => {
                self.last_save_error = Some(e);
            }
        }
    }

    fn request_save_from_unsaved(&mut self, action: PendingAction, ctx: &egui::Context) {
        match self.build_save_target() {
            Ok((_, _, _, final_path, _)) => {
                self.last_save_error = None;
                if final_path.exists() {
                    self.modal = Modal::Overwrite {
                        path: final_path,
                        after: Some(action),
                        restore: Some(action),
                    };
                } else {
                    self.start_save(Some(action), ctx);
                }
            }
            Err(e) => {
                self.modal = Modal::None;
                self.last_save_error = Some(e.clone());
                self.banner = Some(Banner {
                    kind: BannerKind::Error,
                    text: format!("Could not save: {e} Adjust the save options and try again."),
                });
            }
        }
    }

    fn start_save(&mut self, after: Option<PendingAction>, ctx: &egui::Context) {
        if self.state == UiState::Saving {
            return;
        }
        let (take, opts, _plan, final_path, name) = match self.build_save_target() {
            Ok(v) => v,
            Err(e) => {
                self.last_save_error = Some(e);
                return;
            }
        };
        let folder = final_path
            .parent()
            .map(|p| p.to_path_buf())
            .unwrap_or_else(default_save_folder);
        if let Err(e) = fs::create_dir_all(&folder) {
            let msg = format!(
                "Could not create the destination folder {}: {e}",
                folder.display()
            );
            self.last_save_error = Some(msg.clone());
            if after.is_some() {
                self.modal = Modal::Message {
                    title: "Couldn't save recording".into(),
                    body: format!(
                        "{msg}\n\nYour draft is still safe. Adjust the save options and try again."
                    ),
                };
            }
            return;
        }
        let part_path = folder.join(format!(".ricochet-{}.part", take.id));
        // Remove a stale part from a previous interrupted attempt with the same id.
        let _ = fs::remove_file(&part_path);
        let (tx, rx) = crossbeam_channel::bounded(1);
        let progress = Arc::new(AtomicU32::new(0.0_f32.to_bits()));
        let cancel = Arc::new(AtomicBool::new(false));
        let th_take = take.clone();
        let th_opts = opts.clone();
        let th_part = part_path.clone();
        let th_progress = progress.clone();
        let th_cancel = cancel.clone();
        let spawned = std::thread::Builder::new()
            .name("ricochet-export".into())
            .spawn(move || {
                let result = export_take_to_part(
                    &th_take,
                    &th_opts,
                    &th_part,
                    &mut |p| {
                        th_progress.store(p.clamp(0.0, 1.0).to_bits(), Ordering::Relaxed);
                    },
                    &th_cancel,
                );
                let _ = tx.send(result);
            });
        if let Err(e) = spawned {
            self.last_save_error = Some(format!("Could not start the export: {e}"));
            return;
        }
        self.playback.pause();
        self.export_progress = 0.0;
        self.close_after_export_cancel = false;
        self.modal = Modal::None;
        self.last_save_error = None;
        self.export = Some(ExportJob {
            rx,
            progress,
            cancel,
            final_path,
            part_path,
            after,
        });
        self.state = UiState::Saving;
        let _ = name;
        ctx.request_repaint();
    }

    fn poll_export(&mut self, ctx: &egui::Context) {
        let Some(job) = self.export.as_ref() else {
            return;
        };
        self.export_progress = f32::from_bits(job.progress.load(Ordering::Relaxed));
        let result = match job.rx.try_recv() {
            Ok(r) => r,
            Err(TryRecvError::Empty) => return,
            Err(TryRecvError::Disconnected) => Err(ExportError::Encoder(
                "The export worker stopped unexpectedly.".into(),
            )),
        };
        let job = match self.export.take() {
            Some(j) => j,
            None => return,
        };
        match result {
            Ok(outcome) => self.finish_successful_export(ctx, job, outcome),
            Err(ExportError::Cancelled) => {
                let _ = fs::remove_file(&job.part_path);
                self.state = UiState::Review;
                self.export_progress = 0.0;
                if self.close_after_export_cancel {
                    self.close_after_export_cancel = false;
                    self.finish_close(ctx);
                } else {
                    self.banner = Some(Banner {
                        kind: BannerKind::Info,
                        text: "Export cancelled. Your draft is still safe.".into(),
                    });
                }
            }
            Err(e) => {
                let _ = fs::remove_file(&job.part_path);
                self.state = UiState::Review;
                self.export_progress = 0.0;
                self.close_after_export_cancel = false;
                self.last_save_error = Some(e.to_string());
                self.modal = Modal::Message {
                    title: "Couldn't save recording".into(),
                    body: format!(
                        "{e}\n\nYour draft is still safe. Free some space or choose another folder and try again."
                    ),
                };
            }
        }
    }

    fn finish_successful_export(
        &mut self,
        ctx: &egui::Context,
        job: ExportJob,
        outcome: ExportOutcome,
    ) {
        if let Err(e) = fs::rename(&job.part_path, &job.final_path) {
            let _ = fs::remove_file(&job.part_path);
            self.state = UiState::Review;
            self.export_progress = 0.0;
            self.last_save_error =
                Some(format!("Could not move the finished file into place: {e}"));
            self.modal = Modal::Message {
                title: "Couldn't finish saving".into(),
                body: format!(
                    "The encoded file could not be moved to {}: {e}\n\nYour draft is still safe.",
                    job.final_path.display()
                ),
            };
            return;
        }
        if let Some(parent) = job.final_path.parent() {
            if let Ok(dir) = fs::File::open(parent) {
                let _ = dir.sync_all();
            }
        }
        let path_text = job.final_path.to_string_lossy().into_owned();
        if let Some(take) = self.take.as_mut() {
            take.saved_to = Some(path_text.clone());
            if let Err(e) = mark_saved(&take.dir, &job.final_path) {
                crate::log_line(&format!("could not mark draft saved: {e}"));
            }
        }
        self.state = UiState::Saved;
        self.clear_edit_state();
        self.export_progress = 0.0;
        self.last_save_error = None;
        self.banner = Some(Banner {
            kind: BannerKind::Info,
            text: format!(
                "Saved {} ({}).",
                path_text,
                fmt_bytes(outcome.bytes_written)
            ),
        });
        match job.after {
            Some(PendingAction::CloseApp) => {
                self.finish_close(ctx);
            }
            Some(PendingAction::GoIdle) => {
                self.cleanup_saved_cache_and_idle();
            }
            None => {}
        }
    }

    fn cleanup_saved_cache_and_idle(&mut self) {
        self.clear_edit_state();
        self.playback.unload();
        if let Some(take) = self.take.take() {
            if let Err(e) = delete_draft(&take.dir) {
                crate::log_line(&format!("could not remove saved draft cache: {e}"));
            }
        }
        self.state = UiState::Idle;
        self.last_save_error = None;
        self.export_progress = 0.0;
        self.start_preview_if_enabled();
    }

    fn discard_current_and(&mut self, ctx: &egui::Context, action: PendingAction) {
        self.clear_edit_state();
        self.playback.unload();
        if let Some(take) = self.take.take() {
            if let Err(e) = delete_draft(&take.dir) {
                crate::log_line(&format!("could not remove discarded draft: {e}"));
                self.banner = Some(Banner {
                    kind: BannerKind::Warn,
                    text: format!(
                        "The recording was discarded in Ricochet, but its draft folder could not be removed: {e}"
                    ),
                });
            }
        }
        self.state = UiState::Idle;
        self.last_save_error = None;
        if action == PendingAction::CloseApp {
            self.finish_close(ctx);
        } else {
            self.start_preview_if_enabled();
        }
    }

    fn finish_close(&mut self, ctx: &egui::Context) {
        self.allow_close = true;
        self.persist_settings_now();
        ctx.send_viewport_cmd(egui::ViewportCommand::Close);
    }

    // ------------------------------------------------------------------
    // Recovery
    // ------------------------------------------------------------------

    fn begin_recovery(&mut self, entry: DraftEntry, _ctx: &egui::Context) {
        if self.recovery_rx.is_some() {
            return;
        }
        let (tx, rx) = crossbeam_channel::bounded(1);
        let spawned = std::thread::Builder::new()
            .name("ricochet-recovery".into())
            .spawn(move || {
                let result =
                    load_take(&entry, |_| {}).map_err(|e| format!("Could not read the draft: {e}"));
                let _ = tx.send(result);
            });
        match spawned {
            Ok(_) => self.recovery_rx = Some(rx),
            Err(e) => {
                if let Modal::Recovery { error, .. } = &mut self.modal {
                    *error = Some(format!("Could not start recovery: {e}"));
                }
            }
        }
    }

    fn poll_recovery(&mut self, ctx: &egui::Context) {
        let Some(rx) = self.recovery_rx.as_ref() else {
            return;
        };
        let result = match rx.try_recv() {
            Ok(r) => r,
            Err(TryRecvError::Empty) => return,
            Err(TryRecvError::Disconnected) => {
                Err("The recovery worker stopped unexpectedly.".into())
            }
        };
        self.recovery_rx = None;
        match result {
            Ok(take) => {
                self.modal = Modal::None;
                self.playback.unload();
                self.clear_edit_state();
                self.playback.load(take.clone());
                self.update_playback_normalization();
                self.take = Some(take.clone());
                self.stop_capture();
                self.state = UiState::Review;
                self.filename_input = suggested_filename(self.settings.format.extension());
                self.folder_input = self
                    .settings
                    .save_folder
                    .clone()
                    .unwrap_or_else(|| default_save_folder().to_string_lossy().into_owned());
                self.last_save_error = None;
                self.banner = Some(Banner {
                    kind: BannerKind::Info,
                    text: "Draft recovered. Listen to it, then save or discard.".into(),
                });
            }
            Err(e) => {
                if let Modal::Recovery { error, .. } = &mut self.modal {
                    *error = Some(e);
                } else {
                    self.modal = Modal::Message {
                        title: "Recovery failed".into(),
                        body: format!("{e}\n\nThe draft was left untouched on disk."),
                    };
                }
            }
        }
        let _ = ctx;
    }

    fn discard_recovered_entry(&mut self, index: usize) {
        let Modal::Recovery { drafts, error, .. } = &mut self.modal else {
            return;
        };
        let Some(entry) = drafts.get(index).cloned() else {
            return;
        };
        match delete_draft(&entry.dir) {
            Ok(()) => {
                drafts.remove(index);
                *error = None;
            }
            Err(e) => {
                *error = Some(format!("Could not delete the draft: {e}"));
            }
        }
    }

    // ------------------------------------------------------------------
    // Background polling and window close
    // ------------------------------------------------------------------

    fn poll_background(&mut self, ctx: &egui::Context) {
        while let Some(ev) = self.engine.poll_event() {
            self.handle_engine_event(ctx, ev);
        }
        while let Ok(notice) = self.capture_rx.try_recv() {
            self.handle_capture_notice(ctx, notice);
        }
        self.poll_export(ctx);
        self.poll_recovery(ctx);
        if let Some(since) = self.settings_dirty_since {
            if since.elapsed() >= SETTINGS_DEBOUNCE {
                self.persist_settings_now();
            }
        }
    }

    fn handle_close_request(&mut self, ctx: &egui::Context) {
        let requested = ctx.input(|i| i.viewport().close_requested());
        if !requested || self.allow_close {
            return;
        }
        match self.state {
            UiState::Idle => {
                // Clean. Let eframe close normally; pending recovery drafts stay on disk.
            }
            UiState::Saved => {
                // Saved. The playback cache is removed in Drop.
            }
            UiState::Starting => {
                ctx.send_viewport_cmd(egui::ViewportCommand::CancelClose);
                self.after_stop_action = Some(PendingAction::CloseApp);
                self.close_after_start = true;
            }
            UiState::Recording | UiState::Paused => {
                ctx.send_viewport_cmd(egui::ViewportCommand::CancelClose);
                self.request_stop(Some(PendingAction::CloseApp));
            }
            UiState::Finalizing => {
                ctx.send_viewport_cmd(egui::ViewportCommand::CancelClose);
                self.after_stop_action = Some(PendingAction::CloseApp);
            }
            UiState::Review => {
                ctx.send_viewport_cmd(egui::ViewportCommand::CancelClose);
                self.open_unsaved_modal(PendingAction::CloseApp, ctx);
            }
            UiState::Saving => {
                ctx.send_viewport_cmd(egui::ViewportCommand::CancelClose);
                self.modal = Modal::CloseWhileSaving;
            }
        }
    }

    fn needs_fast_repaint(&self) -> bool {
        matches!(
            self.state,
            UiState::Starting
                | UiState::Recording
                | UiState::Paused
                | UiState::Finalizing
                | UiState::Saving
        ) || (self.state == UiState::Idle && self.capture.is_some())
            || self.recovery_rx.is_some()
            || self.playback_snap.playing
    }

    fn handle_shortcut(&mut self, ctx: &egui::Context) {
        // Space is handled by the focused button/widget, never as a global
        // single-key shortcut. Escape closes non-critical modals only.
        if ctx.input(|i| i.key_pressed(egui::Key::Escape)) {
            match &self.modal {
                Modal::Overwrite { restore, .. } => {
                    if let Some(action) = *restore {
                        self.open_unsaved_modal(action, ctx);
                    } else {
                        self.modal = Modal::None;
                    }
                }
                Modal::Message { .. } => self.modal = Modal::None,
                Modal::CloseWhileSaving => self.modal = Modal::None,
                Modal::Recovery { .. } if self.recovery_rx.is_none() => self.modal = Modal::None,
                _ => {}
            }
        }
    }
}

fn processing_from(s: &AppSettings) -> ProcessingSettings {
    ProcessingSettings {
        gain_db: s.gain_db,
        effect: s.effect,
        effect_amount: s.effect_amount,
        bypass_effect: s.bypass_effect,
        noise_reduction: s.noise_reduction,
        limiter: s.limiter,
    }
    .clamped()
}

impl Drop for RicochetApp {
    fn drop(&mut self) {
        if self.settings_dirty_since.is_some() {
            let _ = save_settings(&self.settings);
        }
        // Saved takes keep their draft only as a playback cache during the run.
        if let Some(take) = self.take.as_ref() {
            if take.saved_to.is_some() {
                let _ = delete_draft(&take.dir);
            }
        }
        self.playback.shutdown();
        self.engine.shutdown();
    }
}

// UI drawing lives in ui.rs to keep lifecycle logic and layout separately readable.
include!("ui.rs");
