//! Desktop workbench. Platform events update state before each frame. Native
//! dialogs and clipboard operations run after the render borrow is released.
mod actions;
mod audio_controls;
mod bar_controls;
mod clipboard;
mod components;
mod events;
mod gallery;
mod library;
mod lightbox;
mod loader;
mod preview;
mod settings;
mod shell;
mod theme;
mod thumbnails;
mod workspace;

use crate::adapters::AdapterRegistry;
use crate::app::{AppOrchestrator, SystemEvent};
use crate::config::types::{
    AppConfig, AudioMode, BindingMode, CaptureMode, CaptureStatus, CustomProcessRule, GpuBackend,
    ImageQuality, ImageResolution, Language, MeetingCaptureError, NormalizedRoi, PdfLayoutMode,
    Result, RoiSource, SessionLifecycleStatus, SessionSummary, SlideRecord, UiCommand, UiEvent,
    UiTheme, VisionThresholds, WgcCapabilities, WindowIdentity,
};
use crate::i18n::{
    active_gpu_label, app_kind_label, binding_mode_label, capture_mode_label,
    format_gpu_capabilities, format_slide_count_badge, format_slide_meta, format_utc_rfc3339_local,
    gpu_backend_label, image_quality_label, image_resolution_label, language_label,
    roi_source_label, session_status_label, status_label, theme_label, tr,
};
use crate::session::SessionManager;
use crate::storage::{ThumbnailCache, decode_png_to_rgba};
use crate::ui::bridge::{BridgeEvent, Win32PlatformBridge};
use crate::ui::dpi::{ComApartmentGuard, parse_hotkey};
use crate::ui::floating_bar::FloatingBarAction;
use crate::ui::host::SystemPowerEvent;
use crate::ui::roi_overlay::RoiOverlayEvent;
use crate::ui::tray::TrayMenuAction;
use crate::ui::win32_util::{
    find_current_process_main_window_hwnd, open_path_in_shell, pick_folder_dialog,
    post_close_to_current_process_main_windows, post_quit_message, restore_window_if_minimized,
    reveal_path_in_explorer, save_pdf_dialog_localized, set_current_process_dark_titlebar,
    show_and_focus_current_process_main_windows,
};
use crate::window::WindowLifecycleEvent;
use components::*;
use crossbeam_channel::{Receiver, Sender};
use eframe::egui::{
    self, Align, Color32, ColorImage, CornerRadius, FontData, FontDefinitions, FontFamily, Frame,
    Layout, Margin, Pos2, Rect, RichText, ScrollArea, Sense, Stroke, TextureHandle, TextureOptions,
    Vec2, ViewportCommand,
};
use events::drain_bridge_and_orchestrator;
use preview::Preview;
use settings::render_settings;
use std::cell::RefCell;
use std::collections::{HashMap, HashSet, VecDeque};
use std::path::{Path, PathBuf};
use std::rc::Rc;
use std::sync::Arc;
use std::time::{Duration, Instant};
pub use theme::install_chinese_fonts;
use theme::{Palette, bold, regular};
use thumbnails::BoundedThumbTextures;

const APP_ICON_RGBA64: &[u8] = include_bytes!(concat!(env!("OUT_DIR"), "/app_icon_64.rgba"));
const MAX_THUMB_TEXTURES: usize = 64;
const TOAST_DURATION: Duration = Duration::from_secs(4);
const BOLD_FAMILY: &str = "bold";

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum WorkbenchTab {
    Workspace,
    Gallery,
    Settings,
}

/// OS dialogs and clipboard calls can dispatch Win32 messages synchronously.
/// Run these only after the UI has released its mutable state borrow.
#[derive(Default)]
struct PendingActions {
    export_pdf: Option<DeferredPdfExport>,
    export_images: Option<(String, Vec<u64>)>,
    open_orig: Option<PathBuf>,
    reveal_path: Option<PathBuf>,
    copy_path: Option<PathBuf>,
}

struct DeferredPdfExport {
    session_ids: Vec<String>,
    slide_ids: Option<Vec<u64>>,
    layout: PdfLayoutMode,
}

enum TrayExport {
    Idle,
    Requested,
    Waiting(Receiver<Result<Option<String>>>),
}

#[derive(Debug, Clone)]
struct ExportDonePrompt {
    output_path: PathBuf,
    page_count: usize,
    is_directory: bool,
}

#[derive(Debug, Clone)]
struct ToastMessage {
    text: String,
    is_error: bool,
    expires_at: Instant,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum LightboxWheelMode {
    Zoom,
    FlipPage,
}

#[derive(Debug, Clone)]
struct LightboxState {
    open: bool,
    /// Zoom multiplier relative to fit-to-canvas (`1.0` = fit viewport).
    zoom: f32,
    /// Pan offset in logical pixels relative to canvas center.
    pan: Vec2,
    /// Default mouse wheel action over the image canvas.
    wheel_mode: LightboxWheelMode,
    /// Accumulated wheel delta in FlipPage mode so trackpads/notches flip cleanly 1 page at a time.
    wheel_flip_accum: f32,
    /// Whether the bottom thumbnail filmstrip is expanded.
    show_filmstrip: bool,
    /// Inline 2-step delete confirmation armed for the current slide ID.
    confirm_delete_slide_id: Option<u64>,
    /// Tracks slide switches to reset zoom/pan/confirm state cleanly.
    last_slide_id: Option<u64>,
    /// One-shot trigger to center the active slide in the bottom filmstrip.
    scroll_filmstrip_to_active: bool,
}

impl Default for LightboxState {
    fn default() -> Self {
        Self {
            open: false,
            zoom: 1.0,
            pan: Vec2::ZERO,
            wheel_mode: LightboxWheelMode::Zoom,
            wheel_flip_accum: 0.0,
            show_filmstrip: true,
            confirm_delete_slide_id: None,
            last_slide_id: None,
            scroll_filmstrip_to_active: false,
        }
    }
}

impl LightboxState {
    fn open_for_slide(&mut self, slide_id: u64) {
        self.open = true;
        self.zoom = 1.0;
        self.pan = Vec2::ZERO;
        self.wheel_flip_accum = 0.0;
        self.confirm_delete_slide_id = None;
        self.last_slide_id = Some(slide_id);
        self.scroll_filmstrip_to_active = true;
    }

    fn reset_view(&mut self) {
        self.zoom = 1.0;
        self.pan = Vec2::ZERO;
    }

    fn close(&mut self) {
        self.open = false;
        self.confirm_delete_slide_id = None;
        self.wheel_flip_accum = 0.0;
    }
}

const LIGHTBOX_MIN_ZOOM: f32 = 0.25;
const LIGHTBOX_MAX_ZOOM: f32 = 10.0;

pub(crate) fn lightbox_fit_scale(canvas_size: Vec2, tex_size: Vec2) -> f32 {
    let avail_w = (canvas_size.x - 16.0).max(16.0);
    let avail_h = (canvas_size.y - 16.0).max(16.0);
    (avail_w / tex_size.x.max(1.0))
        .min(avail_h / tex_size.y.max(1.0))
        .clamp(0.02, 4.0)
}

pub(crate) fn lightbox_clamp_pan(pan: Vec2, canvas_size: Vec2, draw_size: Vec2) -> Vec2 {
    let max_x = ((draw_size.x - canvas_size.x) * 0.5).max(0.0);
    let max_y = ((draw_size.y - canvas_size.y) * 0.5).max(0.0);
    Vec2::new(pan.x.clamp(-max_x, max_x), pan.y.clamp(-max_y, max_y))
}

pub(crate) fn lightbox_zoom_at_point(
    old_zoom: f32,
    desired_zoom: f32,
    pan: Vec2,
    canvas_center: Pos2,
    anchor: Pos2,
    canvas_size: Vec2,
    base_fit_size: Vec2,
) -> (f32, Vec2) {
    let clamped_old = old_zoom.clamp(LIGHTBOX_MIN_ZOOM, LIGHTBOX_MAX_ZOOM);
    let new_zoom = desired_zoom.clamp(LIGHTBOX_MIN_ZOOM, LIGHTBOX_MAX_ZOOM);
    let factor = new_zoom / clamped_old;
    let rel = anchor - (canvas_center + pan);
    let raw_pan = pan + rel * (1.0 - factor);
    let clamped_pan = lightbox_clamp_pan(raw_pan, canvas_size, base_fit_size * new_zoom);
    (new_zoom, clamped_pan)
}

pub(crate) fn lightbox_step_index(current_idx: usize, len: usize, delta: isize) -> Option<usize> {
    if len == 0 || current_idx >= len {
        return None;
    }
    let next = (current_idx as isize + delta).clamp(0, (len - 1) as isize) as usize;
    (next != current_idx).then_some(next)
}

struct SharedState {
    orchestrator: AppOrchestrator,
    cmd_tx: Sender<UiCommand>,
    sys_tx: Sender<SystemEvent>,
    event_rx: Receiver<UiEvent>,
    data_dir: PathBuf,
    egui_ctx: egui::Context,
    bridge: Option<Win32PlatformBridge>,

    config: AppConfig,
    draft_config: AppConfig,
    settings_dirty: bool,
    show_advanced_thresholds: bool,
    status: CaptureStatus,
    capabilities: WgcCapabilities,
    bound_target: Option<WindowIdentity>,
    current_roi: NormalizedRoi,
    roi_source: RoiSource,
    active_session_slide_count: usize,
    recording_mode: AudioMode,
    player: Option<crate::audio::player::Player>,
    cued_slide: Option<u64>,
    scroll_to_cue: bool,

    active_tab: WorkbenchTab,
    window_visible: bool,
    minimized_balloon_shown: bool,
    quit_requested: bool,
    quit_requested_at: Option<Instant>,
    quit_post_sent: bool,
    quit_post_sent_at: Option<Instant>,
    quit_retry_warned: bool,
    hotkey_registered: bool,
    force_reload_gallery: bool,

    candidates: Vec<workspace::Candidate>,
    window_filter: String,
    show_other_windows: Option<bool>,
    pending_confirm: Option<WindowIdentity>,
    ambiguous_notice: bool,
    remember_confirm_app: bool,
    crosshair_picking: bool,

    sessions: Vec<SessionSummary>,
    selected_session_id: Option<String>,
    selected_session_dir: Option<PathBuf>,
    pending_delete: Option<gallery::DeleteRequest>,
    displayed_slides: Vec<SlideRecord>,
    sort_ascending: bool,
    selected_slide_ids: HashSet<u64>,
    preview_slide_id: Option<u64>,
    preview: Preview,
    a4_fit: bool,
    library: library::Library,
    thumb_textures: BoundedThumbTextures,

    recent_session_id: Option<String>,
    recent_session_dir: Option<PathBuf>,
    recent_slides: Vec<SlideRecord>,

    tray_export: TrayExport,
    modal_dialog_open: bool,
    export_feedback: VecDeque<std::result::Result<ExportDonePrompt, String>>,
    lightbox: LightboxState,
    toast: Option<ToastMessage>,
}

impl SharedState {
    fn lang(&self) -> Language {
        self.config.language
    }

    fn push_toast(&mut self, text: impl Into<String>, is_error: bool) {
        self.toast = Some(ToastMessage {
            text: text.into(),
            is_error,
            expires_at: Instant::now() + TOAST_DURATION,
        });
        self.egui_ctx.request_repaint();
    }

    fn send_cmd(&mut self, cmd: UiCommand) {
        if let Err(err) = self.cmd_tx.try_send(cmd) {
            tracing::warn!(error = %err, "Failed to send UiCommand from workbench");
            self.push_toast(
                match self.lang() {
                    Language::ZhCn => "操作未发送，请稍后重试。",
                    Language::EnUs => "Could not send the command. Try again shortly.",
                },
                true,
            );
        }
        self.egui_ctx.request_repaint();
    }

    fn show_main_window(&mut self, tab: Option<WorkbenchTab>) {
        if let Some(t) = tab {
            self.active_tab = t;
        }
        self.window_visible = true;
        if let Some(bridge) = &self.bridge {
            bridge.leave_background();
        }
        // Native Win32 ShowWindow + SetForegroundWindow wakes the hidden eframe/winit window
        // immediately so ViewportCommand::Visible(true) doesn't stall in an unpainted queue.
        let _ = show_and_focus_current_process_main_windows();
        self.egui_ctx
            .send_viewport_cmd(ViewportCommand::Visible(true));
        self.egui_ctx
            .send_viewport_cmd(ViewportCommand::Minimized(false));
        self.egui_ctx.send_viewport_cmd(ViewportCommand::Focus);
        self.egui_ctx.request_repaint();
    }

    fn hide_to_tray(&mut self) {
        self.stop_playback();
        if self
            .bridge
            .as_ref()
            .is_some_and(|bridge| !bridge.tray_available())
        {
            // Do not strand a running session if Explorer has no tray icon.
            self.egui_ctx
                .send_viewport_cmd(ViewportCommand::Minimized(true));
            return;
        }
        self.window_visible = false;
        self.egui_ctx
            .send_viewport_cmd(ViewportCommand::Visible(false));
        if !self.minimized_balloon_shown {
            self.minimized_balloon_shown = true;
            let s = tr(self.lang());
            if let Some(bridge) = &self.bridge {
                bridge.show_tray_balloon(s.tray_minimized_title, s.tray_minimized_body, false);
            }
        }
    }

    fn request_quit(&mut self) {
        if !self.quit_requested {
            tracing::info!("User requested MeetingCapture exit");
            self.quit_requested = true;
            self.quit_requested_at = Some(Instant::now());
            self.quit_post_sent = false;
            self.quit_post_sent_at = None;
            self.quit_retry_warned = false;
            if let Some(bridge) = &self.bridge {
                bridge.prepare_for_quit();
            }
            self.orchestrator.stop_capture_only();
        }
        // Post native Win32 WM_CLOSE directly so even a tray-hidden eframe/winit window closes
        // reliably instead of leaving ViewportCommand::Close stalled in an unpainted queue.
        let _ = post_close_to_current_process_main_windows();
        self.egui_ctx.send_viewport_cmd(ViewportCommand::Close);
        self.egui_ctx.request_repaint();
    }

    fn check_forced_quit_fallback(&mut self) {
        let Some(since) = self.quit_requested_at else {
            return;
        };
        if !self.quit_post_sent && since.elapsed() >= Duration::from_millis(450) {
            self.quit_post_sent = true;
            tracing::info!(
                "Main window did not close within 450ms (likely hidden in tray); shutting down orchestrator and posting WM_QUIT"
            );
            self.orchestrator.shutdown();
            self.quit_post_sent_at = Some(Instant::now());
            post_quit_message(0);
            let _ = post_close_to_current_process_main_windows();
            self.egui_ctx.send_viewport_cmd(ViewportCommand::Close);
            self.egui_ctx.request_repaint();
        } else if let Some(sent_at) = self.quit_post_sent_at
            && sent_at.elapsed() >= Duration::from_millis(1500)
        {
            // Never drop `self.bridge` or call `std::process::exit(0)` from inside `bridge_wnd_proc`
            // (which would destroy the active HWND mid-wnd_proc and bypass Rust destructors).
            // Re-post clean Win32 close/quit signals so eframe's event loop unwinds cleanly.
            if !self.quit_retry_warned {
                self.quit_retry_warned = true;
                tracing::warn!(
                    "Event loop still alive 1500ms after shutdown; re-posting WM_CLOSE and WM_QUIT"
                );
            }
            let _ = post_close_to_current_process_main_windows();
            post_quit_message(0);
            self.egui_ctx.send_viewport_cmd(ViewportCommand::Close);
            self.egui_ctx.request_repaint();
            self.quit_post_sent_at = Some(Instant::now());
        }
    }

    fn apply_config_update(&mut self, mut updated: AppConfig) {
        // Merge live runtime-managed fields so saving Settings never clobbers ROI memories or
        // confirmed apps updated in the background while the Settings draft was open.
        updated.region_memories = self.config.region_memories.clone();
        updated.confirmed_apps = self.config.confirmed_apps.clone();
        updated.first_bind_confirmed = self.config.first_bind_confirmed;

        if self.commit_config(updated) {
            self.draft_config = self.config.clone();
            self.settings_dirty = false;
            self.push_toast(tr(self.lang()).settings_saved_toast, false);
        }
    }

    fn commit_config(&mut self, updated: AppConfig) -> bool {
        let validated = updated.validated();
        let hotkey_changed = validated.hotkey != self.config.hotkey;
        if hotkey_changed
            && let Some(bridge) = &self.bridge
            && !bridge.set_hotkey(&validated.hotkey)
        {
            self.hotkey_registered = bridge.is_hotkey_registered();
            let msg = match self.lang() {
                Language::ZhCn => "快捷键已被占用，请换一个再保存。",
                Language::EnUs => "Hotkey unavailable. Choose another and save again.",
            };
            self.push_toast(msg, true);
            return false;
        }
        if let Err(err) = self.orchestrator.update_config(validated) {
            if hotkey_changed && let Some(bridge) = &self.bridge {
                self.hotkey_registered = bridge.set_hotkey(&self.config.hotkey);
            }
            let msg = match self.lang() {
                Language::ZhCn => format!("设置未保存。{err}"),
                Language::EnUs => format!("Settings not saved. {err}"),
            };
            self.push_toast(msg, true);
            return false;
        }
        self.sync_config();
        true
    }

    fn apply_appearance_only(&mut self, lang: Option<Language>, theme: Option<UiTheme>) {
        let mut live = self.config.clone();
        if let Some(l) = lang {
            live.language = l;
        }
        if let Some(t) = theme {
            live.theme = t;
        }
        if self.commit_config(live) {
            self.draft_config.language = self.config.language;
            self.draft_config.theme = self.config.theme;
        }
    }

    fn resume_or_restore_target(&mut self) {
        if matches!(self.status, CaptureStatus::PausedMinimized)
            && let Some(target) = &self.bound_target
        {
            restore_window_if_minimized(target.hwnd);
        }
        self.send_cmd(UiCommand::ResumeCapture);
    }

    fn toggle_capture_action(&mut self) {
        match self.status {
            CaptureStatus::Capturing
            | CaptureStatus::DynamicVideo
            | CaptureStatus::ProtectedBlack
            | CaptureStatus::Reconnecting => self.send_cmd(UiCommand::PauseCapture),
            CaptureStatus::PausedByUser | CaptureStatus::PausedMinimized => {
                self.resume_or_restore_target();
            }
            _ => self.send_cmd(UiCommand::StartCapture),
        }
    }
}

struct MeetingCaptureWorkbenchApp {
    state: Rc<RefCell<SharedState>>,
    clipboard: clipboard::ClipboardCopy,
    logo_texture: TextureHandle,
    applied_theme: Option<(UiTheme, bool)>,
}

impl MeetingCaptureWorkbenchApp {
    fn prepare(
        ctx: &egui::Context,
        config: AppConfig,
        data_dir: PathBuf,
        mut orchestrator: AppOrchestrator,
    ) -> Result<Self> {
        install_chinese_fonts(ctx);

        let logo_img = ColorImage::from_rgba_unmultiplied([64, 64], APP_ICON_RGBA64);
        let logo_texture = ctx.load_texture("mc_brand_logo", logo_img, TextureOptions::LINEAR);

        orchestrator.set_exclude_self_pid(true);

        let cmd_tx = orchestrator.cmd_sender();
        let sys_tx = orchestrator.system_event_sender();
        let event_rx = orchestrator.take_event_receiver().ok_or_else(|| {
            MeetingCaptureError::Config("UI event receiver already consumed".to_string())
        })?;

        let state = Rc::new(RefCell::new(SharedState {
            orchestrator,
            cmd_tx,
            sys_tx,
            event_rx,
            data_dir,
            egui_ctx: ctx.clone(),
            bridge: None,
            draft_config: config.clone(),
            config: config.clone(),
            settings_dirty: false,
            show_advanced_thresholds: false,
            status: CaptureStatus::Idle,
            capabilities: WgcCapabilities::default(),
            bound_target: None,
            current_roi: NormalizedRoi::full(),
            roi_source: RoiSource::FullFrameFallback,
            active_session_slide_count: 0,
            recording_mode: AudioMode::Off,
            player: None,
            cued_slide: None,
            scroll_to_cue: false,
            active_tab: match std::env::var("MEETING_CAPTURE_INITIAL_TAB")
                .unwrap_or_default()
                .to_ascii_lowercase()
                .as_str()
            {
                "gallery" => WorkbenchTab::Gallery,
                "settings" => WorkbenchTab::Settings,
                _ => WorkbenchTab::Workspace,
            },
            window_visible: config.show_main_window_on_startup,
            minimized_balloon_shown: false,
            quit_requested: false,
            quit_requested_at: None,
            quit_post_sent: false,
            quit_post_sent_at: None,
            quit_retry_warned: false,
            hotkey_registered: true,
            force_reload_gallery: false,
            candidates: Vec::new(),
            window_filter: String::new(),
            show_other_windows: None,
            pending_confirm: None,
            ambiguous_notice: false,
            remember_confirm_app: true,
            crosshair_picking: false,
            sessions: Vec::new(),
            selected_session_id: None,
            selected_session_dir: None,
            pending_delete: None,
            displayed_slides: Vec::new(),
            sort_ascending: true,
            selected_slide_ids: HashSet::new(),
            preview_slide_id: None,
            preview: Preview::new(ctx.clone())?,
            a4_fit: false,
            library: library::Library::new(ctx.clone())?,
            thumb_textures: BoundedThumbTextures::new(ctx.clone(), config.thumbnail_cache_bytes)?,
            recent_session_id: None,
            recent_session_dir: None,
            recent_slides: Vec::new(),
            tray_export: TrayExport::Idle,
            modal_dialog_open: false,
            export_feedback: VecDeque::new(),
            lightbox: LightboxState::default(),
            toast: None,
        }));

        Ok(Self {
            state,
            clipboard: clipboard::ClipboardCopy::new(ctx.clone())?,
            logo_texture,
            applied_theme: None,
        })
    }

    fn new(
        cc: &eframe::CreationContext<'_>,
        config: AppConfig,
        data_dir: PathBuf,
        orchestrator: AppOrchestrator,
    ) -> Result<Self> {
        let app = Self::prepare(&cc.egui_ctx, config.clone(), data_dir, orchestrator)?;
        let state = Rc::clone(&app.state);
        let state_for_bridge = Rc::clone(&state);
        let ctx_for_bridge = cc.egui_ctx.clone();
        let bridge = Win32PlatformBridge::new(
            config.language,
            &config.hotkey,
            config.auto_hide_bar_in_background,
            move || {
                let needs_repaint = drain_bridge_and_orchestrator(&state_for_bridge);
                if needs_repaint {
                    let should_wake_egui = state_for_bridge
                        .try_borrow()
                        .map(|st| st.window_visible || st.quit_requested)
                        .unwrap_or(true);
                    if should_wake_egui {
                        ctx_for_bridge.request_repaint();
                    }
                }
            },
        )?;

        bridge.apply_floating_bar(&config);
        let notifier = bridge.notifier();
        let hotkey_ok = bridge.is_hotkey_registered();
        {
            let mut st = state.borrow_mut();
            st.hotkey_registered = hotkey_ok;
            st.orchestrator.set_notifier(notifier);
            st.bridge = Some(bridge);
            st.orchestrator.startup()?;
            st.send_cmd(UiCommand::RequestWindowList);
            let _ = st.pump_orchestrator_and_events();
            if !hotkey_ok {
                let warn_msg = match st.lang() {
                    Language::ZhCn => format!(
                        "全局快捷键 {} 已被其他程序占用，可在参数设置中修改",
                        config.hotkey
                    ),
                    Language::EnUs => format!(
                        "Global hotkey {} is already in use by another app; change it in Settings",
                        config.hotkey
                    ),
                };
                st.push_toast(warn_msg, true);
            }
        }

        tracing::info!("Workbench ready");
        Ok(app)
    }
}

impl Drop for MeetingCaptureWorkbenchApp {
    fn drop(&mut self) {
        let mut st = self.state.borrow_mut();
        // Shut down all background workers BEFORE destroying Win32 bridge HWNDs so no worker
        // can race with HWND teardown or post to a destroyed window.
        st.orchestrator.shutdown();
        st.bridge = None;
    }
}

impl eframe::App for MeetingCaptureWorkbenchApp {
    fn update(&mut self, ctx: &egui::Context, _frame: &mut eframe::Frame) {
        if ctx.input(|i| i.viewport().close_requested()) {
            let mut st = self.state.borrow_mut();
            if !st.quit_requested {
                ctx.send_viewport_cmd(ViewportCommand::CancelClose);
                st.hide_to_tray();
                return;
            }
            return;
        }

        let _ = drain_bridge_and_orchestrator(&self.state);
        {
            let mut st = self.state.borrow_mut();
            st.finish_session_load();
            if st.quit_requested {
                ctx.send_viewport_cmd(ViewportCommand::Close);
                return;
            }
            if let Some(toast) = &st.toast {
                let now = Instant::now();
                if now >= toast.expires_at {
                    st.toast = None;
                } else {
                    ctx.request_repaint_after(toast.expires_at - now);
                }
            }
        }

        let (theme, lang) = {
            let st = self.state.borrow();
            (st.config.theme, st.lang())
        };
        let pal = self.sync_theme(ctx, theme);
        let s = tr(lang);

        let mut actions = PendingActions::default();

        self.render_shell(ctx, &pal, s, lang);
        egui::CentralPanel::default()
            .frame(
                Frame::new()
                    .fill(pal.canvas)
                    .inner_margin(Margin::symmetric(24, 18)),
            )
            .show(ctx, |ui| {
                let mut st = self.state.borrow_mut();
                match st.active_tab {
                    WorkbenchTab::Workspace => {
                        self.render_workspace(ui, &mut st, &pal, s);
                    }
                    WorkbenchTab::Gallery => {
                        self.render_gallery(ui, &mut st, &pal, s, &mut actions);
                    }
                    WorkbenchTab::Settings => {
                        render_settings(ui, &mut st, &pal, s);
                    }
                }
            });

        {
            let lightbox_open = self.state.borrow().lightbox.open;
            if lightbox_open {
                let mut st = self.state.borrow_mut();
                self.render_lightbox_modal(ctx, &mut st, &pal, &mut actions);
            }
        }

        {
            let mut st = self.state.borrow_mut();
            st.thumb_textures.finish_frame();
            if st.active_tab != WorkbenchTab::Gallery && !st.lightbox.open {
                st.stop_playback();
            }
        }
        self.confirm_deletion(ctx, &pal);
        self.render_feedback(ctx, &pal, lang, &mut actions);
        self.run_actions(actions);
    }
}

/// Launches the modern GPU-accelerated (`eframe` + `wgpu`) MeetingCapture Desktop Workbench.
pub fn run_workbench_app(
    config: AppConfig,
    data_dir: PathBuf,
    orchestrator: AppOrchestrator,
) -> Result<()> {
    let _com_guard = ComApartmentGuard::new_sta()?;
    let icon = egui::IconData {
        rgba: APP_ICON_RGBA64.to_vec(),
        width: 64,
        height: 64,
    };

    let title = tr(config.language).window_title_main.to_string();
    let initial_visible = config.show_main_window_on_startup;

    let mut wgpu_options = eframe::egui_wgpu::WgpuConfiguration::default();
    if let eframe::egui_wgpu::WgpuSetup::CreateNew(ref mut setup) = wgpu_options.wgpu_setup {
        setup.instance_descriptor.backends = eframe::wgpu::Backends::DX12;
        setup.power_preference = eframe::wgpu::PowerPreference::LowPower;
        setup.device_descriptor = Arc::new(|adapter| {
            let base_limits = if adapter.get_info().backend == eframe::wgpu::Backend::Gl {
                eframe::wgpu::Limits::downlevel_webgl2_defaults()
            } else {
                eframe::wgpu::Limits::downlevel_defaults()
            };
            eframe::wgpu::DeviceDescriptor {
                label: Some("MeetingCapture UI DX12 Device"),
                required_features: eframe::wgpu::Features::empty(),
                required_limits: base_limits.using_resolution(adapter.limits()),
                memory_hints: eframe::wgpu::MemoryHints::MemoryUsage,
                ..Default::default()
            }
        });
    }

    let native_options = eframe::NativeOptions {
        renderer: eframe::Renderer::Wgpu,
        wgpu_options,
        viewport: egui::ViewportBuilder::default()
            .with_title(title)
            .with_inner_size([1060.0, 700.0])
            .with_min_inner_size([840.0, 560.0])
            .with_visible(initial_visible)
            .with_icon(Arc::new(icon)),
        centered: true,
        ..Default::default()
    };

    let mut orchestrator_opt = Some(orchestrator);

    let run_res = eframe::run_native(
        "MeetingCapture",
        native_options,
        Box::new(move |cc| {
            let orch = orchestrator_opt
                .take()
                .expect("AppCreator must only run once");
            match MeetingCaptureWorkbenchApp::new(cc, config.clone(), data_dir.clone(), orch) {
                Ok(app) => Ok(Box::new(app)),
                Err(err) => Err(err.to_string().into()),
            }
        }),
    );

    if let Err(err) = run_res {
        return Err(MeetingCaptureError::Win32(format!(
            "eframe workbench exited with error: {err}"
        )));
    }

    Ok(())
}

#[cfg(test)]
mod layout_tests;
