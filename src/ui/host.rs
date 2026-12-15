use crate::config::types::{
    AppConfig, CaptureStatus, MeetingCaptureError, NormalizedRoi, PdfLayoutMode, Result, UiCommand,
    UiEvent, WgcCapabilities, WindowIdentity,
};
use crate::ui::bridge::taskbar_created_message;
use crate::ui::dpi::{
    ComApartmentGuard, get_extended_frame_bounds, get_monitor_dpi_for_window, parse_hotkey,
};
use crate::ui::floating_bar::bar_foreground;
use crate::ui::floating_bar::{FloatingBar, FloatingBarAction};
use crate::ui::gallery::{GalleryAction, HistoryGalleryWindow};
use crate::ui::roi_overlay::{RoiOverlay, RoiOverlayEvent};
use crate::ui::settings_dialog::SettingsDialog;
use crate::ui::tray::{TrayIcon, TrayMenuAction, WM_APP_TRAY_CALLBACK};
use crate::ui::win32_util::{
    WndCreateParams, get_module_instance, load_app_icons, save_pdf_dialog_localized, utf16_null,
    wnd_nccreate_install_rc, wnd_ncdestroy_reclaim_rc, wnd_pin_rc,
};
use crate::ui::window_picker::{WindowPickerDialog, WindowPickerEvent};
use crate::window::{WinEventWatcher, WindowLifecycleEvent};
use crossbeam_channel::{Receiver, Sender, bounded};
use std::cell::RefCell;
use std::path::PathBuf;
use std::rc::Rc;
use std::sync::atomic::{AtomicIsize, Ordering};
use std::sync::{Arc, OnceLock};

#[cfg(windows)]
use core::ffi::c_void;
#[cfg(windows)]
use windows::Win32::Foundation::{HWND, LPARAM, LRESULT, WPARAM};
#[cfg(windows)]
use windows::Win32::UI::Input::KeyboardAndMouse::{
    HOT_KEY_MODIFIERS, RegisterHotKey, UnregisterHotKey,
};
#[cfg(windows)]
use windows::Win32::UI::WindowsAndMessaging::{
    ChangeWindowMessageFilterEx, CreateWindowExW, DefWindowProcW, DestroyWindow, DispatchMessageW,
    GetMessageW, IsIconic, IsWindow, MSG, MSGFLT_ALLOW, PBT_APMRESUMEAUTOMATIC, PBT_APMSUSPEND,
    PostMessageW, PostQuitMessage, RegisterClassExW, TranslateMessage, WM_APP, WM_DISPLAYCHANGE,
    WM_ENDSESSION, WM_HOTKEY, WM_LBUTTONDBLCLK, WM_NCCREATE, WM_NCDESTROY, WM_POWERBROADCAST,
    WM_QUERYENDSESSION, WM_RBUTTONUP, WNDCLASSEXW, WS_EX_TOOLWINDOW, WS_OVERLAPPEDWINDOW,
};
#[cfg(windows)]
use windows::core::PCWSTR;

pub const WM_APP_UI_EVENT: u32 = WM_APP + 101;
const HOTKEY_MANUAL_SNAPSHOT_ID: i32 = 1;
const HOTKEY_MOD_NOREPEAT: u32 = 0x4000;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum SystemPowerEvent {
    Suspend,
    Resume,
}

/// Thread-safe wakeup handle that worker threads call after pushing onto the `UiEvent` channel.
#[derive(Debug, Clone)]
pub struct UiEventNotifier {
    host_hwnd: Arc<AtomicIsize>,
}

impl crate::app::UiWake for UiEventNotifier {
    fn notify(&self) {
        UiEventNotifier::notify(self);
    }
}

impl UiEventNotifier {
    pub fn from_hwnd(host_hwnd: isize) -> Self {
        Self {
            host_hwnd: Arc::new(AtomicIsize::new(host_hwnd)),
        }
    }

    pub(crate) fn from_shared_hwnd(host_hwnd: Arc<AtomicIsize>) -> Self {
        Self { host_hwnd }
    }

    pub fn invalidate(&self) {
        self.host_hwnd.store(0, Ordering::Release);
    }

    pub fn notify(&self) {
        #[cfg(windows)]
        {
            let raw = self.host_hwnd.load(Ordering::Acquire);
            if raw != 0 {
                let hwnd = HWND(raw as *mut c_void);
                // SAFETY: `PostMessageW` is thread-safe and non-blocking; `host_hwnd` is zeroed
                // before `DestroyWindow` so worker threads never post to a recycled HWND.
                unsafe {
                    let _ = PostMessageW(Some(hwnd), WM_APP_UI_EVENT, WPARAM(0), LPARAM(0));
                }
            }
        }
    }
}

/// Optional callbacks delivered on the UI main thread for M3 `AppOrchestrator` integration.
#[derive(Default)]
pub struct UiSystemHooks {
    pub on_power_event: Option<Box<dyn FnMut(SystemPowerEvent)>>,
    pub on_display_change: Option<Box<dyn FnMut()>>,
    pub on_window_lifecycle: Option<Box<dyn FnMut(WindowLifecycleEvent)>>,
}

struct HostSharedState {
    host_hwnd: HWND,
    notifier_hwnd: Arc<AtomicIsize>,
    data_dir: PathBuf,
    cmd_tx: Sender<UiCommand>,
    event_rx: Receiver<UiEvent>,
    lifecycle_tx: Sender<WindowLifecycleEvent>,
    lifecycle_rx: Receiver<WindowLifecycleEvent>,
    config: AppConfig,
    status: CaptureStatus,
    bound_target: Option<WindowIdentity>,
    current_roi: NormalizedRoi,
    active_session_slide_count: usize,
    capabilities: WgcCapabilities,
    hotkey_registered: bool,
    registered_hotkey_spec: String,
    quit_requested: bool,
    win_event_watcher: Option<WinEventWatcher>,
    tray_icon: Option<TrayIcon>,
    floating_bar: Option<Rc<FloatingBar>>,
    gallery: Option<Rc<HistoryGalleryWindow>>,
    window_picker: Option<Rc<WindowPickerDialog>>,
    roi_overlay: Option<Rc<RoiOverlay>>,
    settings_dialog: Option<Rc<SettingsDialog>>,
    hooks: Rc<RefCell<UiSystemHooks>>,
}

impl HostSharedState {
    fn send_cmd(&self, cmd: UiCommand) {
        if let Err(err) = self.cmd_tx.try_send(cmd) {
            tracing::warn!(error = %err, "Failed to send UiCommand from NativeUiHost");
        }
    }

    fn register_configured_hotkey(&mut self) {
        let Some((mods, vk)) = parse_hotkey(&self.config.hotkey) else {
            return;
        };
        let prev_spec = self.registered_hotkey_spec.clone();
        let was_registered = self.hotkey_registered;
        self.unregister_hotkey();
        // SAFETY: Registers global hotkey on our owned `host_hwnd`.
        let ok = unsafe {
            RegisterHotKey(
                Some(self.host_hwnd),
                HOTKEY_MANUAL_SNAPSHOT_ID,
                HOT_KEY_MODIFIERS(mods | HOTKEY_MOD_NOREPEAT),
                vk,
            )
            .is_ok()
        };
        if ok {
            self.hotkey_registered = true;
            self.registered_hotkey_spec = self.config.hotkey.clone();
        } else {
            tracing::warn!(hotkey = %self.config.hotkey, "RegisterHotKey failed (already in use?)");
            if was_registered && let Some((pmods, pvk)) = parse_hotkey(&prev_spec) {
                let restored = unsafe {
                    RegisterHotKey(
                        Some(self.host_hwnd),
                        HOTKEY_MANUAL_SNAPSHOT_ID,
                        HOT_KEY_MODIFIERS(pmods | HOTKEY_MOD_NOREPEAT),
                        pvk,
                    )
                    .is_ok()
                };
                if restored {
                    self.hotkey_registered = true;
                    self.registered_hotkey_spec = prev_spec;
                }
            }
        }
    }

    fn unregister_hotkey(&mut self) {
        if self.hotkey_registered && !self.host_hwnd.0.is_null() {
            // SAFETY: Unregisters previously registered hotkey ID on `host_hwnd`.
            unsafe {
                let _ = UnregisterHotKey(Some(self.host_hwnd), HOTKEY_MANUAL_SNAPSHOT_ID);
            }
            self.hotkey_registered = false;
        }
    }

    fn request_exit(&mut self) {
        self.quit_requested = true;
        self.send_cmd(UiCommand::Shutdown);
        // SAFETY: Posts WM_QUIT to exit the UI thread message loop cleanly.
        unsafe {
            PostQuitMessage(0);
        }
    }
}

/// Dispatches a tray menu action without holding any `RefCell` borrow across modal Win32 calls.
fn handle_tray_action(state_cell: &RefCell<HostSharedState>, action: TrayMenuAction) {
    match action {
        TrayMenuAction::OpenMain | TrayMenuAction::OpenGallery => {
            let (gallery, cmd_tx) = {
                let st = state_cell.borrow();
                (st.gallery.clone(), st.cmd_tx.clone())
            };
            if let Some(g) = gallery {
                g.refresh_from_disk();
                g.show();
            }
            let _ = cmd_tx.try_send(UiCommand::RequestGalleryRefresh(None));
        }
        TrayMenuAction::BindWindow => {
            let cmd_tx = state_cell.borrow().cmd_tx.clone();
            let _ = cmd_tx.try_send(UiCommand::RequestWindowList);
        }
        TrayMenuAction::StartCapture => {
            let cmd_tx = state_cell.borrow().cmd_tx.clone();
            let _ = cmd_tx.try_send(UiCommand::StartCapture);
        }
        TrayMenuAction::PauseCapture => {
            let cmd_tx = state_cell.borrow().cmd_tx.clone();
            let _ = cmd_tx.try_send(UiCommand::PauseCapture);
        }
        TrayMenuAction::ResumeCapture => {
            let cmd_tx = state_cell.borrow().cmd_tx.clone();
            let _ = cmd_tx.try_send(UiCommand::ResumeCapture);
        }
        TrayMenuAction::StopCapture => {
            let cmd_tx = state_cell.borrow().cmd_tx.clone();
            let _ = cmd_tx.try_send(UiCommand::StopCapture);
        }
        TrayMenuAction::ManualSnapshot => {
            let cmd_tx = state_cell.borrow().cmd_tx.clone();
            let _ = cmd_tx.try_send(UiCommand::ManualSnapshot);
        }
        TrayMenuAction::OpenSessionFolder => {
            let cmd_tx = state_cell.borrow().cmd_tx.clone();
            let _ = cmd_tx.try_send(UiCommand::OpenSessionFolder(None));
        }
        TrayMenuAction::ExportPdf => {
            let (gallery, host_hwnd, data_dir, cmd_tx, lang) = {
                let st = state_cell.borrow();
                (
                    st.gallery.clone(),
                    st.host_hwnd,
                    st.data_dir.clone(),
                    st.cmd_tx.clone(),
                    st.config.language,
                )
            };

            let sessions = crate::session::SessionManager::new(&data_dir)
                .list_sessions()
                .unwrap_or_default();
            let target_session = sessions.iter().find(|s| s.slide_count > 0);

            let owner_hwnd = if let Some(g) = &gallery {
                g.refresh_from_disk();
                g.show();
                HWND(g.hwnd() as *mut c_void)
            } else {
                host_hwnd
            };

            let Some(session) = target_session else {
                tracing::info!("Export PDF requested from tray, but no captured sessions exist");
                return;
            };

            // Zero `RefCell` borrows held across `GetSaveFileNameW` modal loop.
            if let Some(path) = save_pdf_dialog_localized(owner_hwnd, "meeting_slides.pdf", lang) {
                let _ = cmd_tx.try_send(UiCommand::ExportPdf {
                    session_ids: vec![session.session_id.clone()],
                    slide_ids: None,
                    output_path: path,
                    layout: PdfLayoutMode::OriginalAspect,
                });
            }
        }
        TrayMenuAction::OpenSettings => {
            let (dlg, cfg) = {
                let st = state_cell.borrow();
                (st.settings_dialog.clone(), st.config.clone())
            };
            if let Some(dlg) = dlg {
                dlg.show(&cfg);
            }
        }
        TrayMenuAction::Exit => {
            state_cell.borrow_mut().request_exit();
        }
    }
}

/// Dispatches a floating bar action without holding any `RefCell` borrow across Win32 window calls.
fn handle_floating_bar_action(state_cell: &RefCell<HostSharedState>, action: FloatingBarAction) {
    match action {
        FloatingBarAction::ToggleCapture => {
            let (status, cmd_tx) = {
                let st = state_cell.borrow();
                (st.status.clone(), st.cmd_tx.clone())
            };
            let cmd = match status {
                CaptureStatus::Capturing
                | CaptureStatus::DynamicVideo
                | CaptureStatus::ProtectedBlack
                | CaptureStatus::Reconnecting => UiCommand::PauseCapture,
                CaptureStatus::PausedByUser | CaptureStatus::PausedMinimized => {
                    UiCommand::ResumeCapture
                }
                _ => UiCommand::StartCapture,
            };
            let _ = cmd_tx.try_send(cmd);
        }
        FloatingBarAction::ManualSnapshot => {
            let cmd_tx = state_cell.borrow().cmd_tx.clone();
            let _ = cmd_tx.try_send(UiCommand::ManualSnapshot);
        }
        FloatingBarAction::SelectRoi => {
            let (overlay, target_hwnd, fallback, current_roi) = {
                let st = state_cell.borrow();
                (
                    st.roi_overlay.clone(),
                    st.bound_target.as_ref().map(|w| w.hwnd),
                    st.bound_target.as_ref().map(|w| w.rect),
                    st.current_roi,
                )
            };
            if let Some(overlay) = overlay {
                overlay.show_for_target(target_hwnd, fallback, current_roi);
            }
        }
        FloatingBarAction::OpenGallery => {
            let (gallery, cmd_tx) = {
                let st = state_cell.borrow();
                (st.gallery.clone(), st.cmd_tx.clone())
            };
            if let Some(g) = gallery {
                g.refresh_from_disk();
                g.show();
            }
            let _ = cmd_tx.try_send(UiCommand::RequestGalleryRefresh(None));
        }
        FloatingBarAction::BindWindow => {
            let cmd_tx = state_cell.borrow().cmd_tx.clone();
            let _ = cmd_tx.try_send(UiCommand::RequestWindowList);
        }
    }
}

fn process_ui_events(state_cell: &RefCell<HostSharedState>) {
    let events: Vec<UiEvent> = {
        let st = state_cell.borrow();
        st.event_rx.try_iter().collect()
    };

    for ev in events {
        match ev {
            UiEvent::StatusChanged(status) => {
                let (mut tray_opt, bar) = {
                    let mut st = state_cell.borrow_mut();
                    st.status = status.clone();
                    (st.tray_icon.take(), st.floating_bar.clone())
                };
                if let Some(tray) = tray_opt.as_mut() {
                    if matches!(status, CaptureStatus::Idle | CaptureStatus::Error(_)) {
                        tray.set_recording(crate::AudioMode::Off, &status);
                    }
                    tray.update_status(&status);
                }
                {
                    let mut st = state_cell.borrow_mut();
                    if st.tray_icon.is_none() && !st.quit_requested {
                        st.tray_icon = tray_opt;
                    }
                }
                if let Some(bar) = bar {
                    if matches!(status, CaptureStatus::Idle | CaptureStatus::Error(_)) {
                        bar.set_recording(crate::AudioMode::Off);
                    }
                    bar.set_status(status);
                }
            }
            UiEvent::TargetBound(win) => {
                let bar = {
                    let mut st = state_cell.borrow_mut();
                    st.bound_target = Some(win.clone());
                    st.win_event_watcher = None;
                    while st.lifecycle_rx.try_recv().is_ok() {}
                    if win.pid != 0 && win.hwnd != 0 {
                        let notifier =
                            UiEventNotifier::from_shared_hwnd(Arc::clone(&st.notifier_hwnd));
                        let wakeup: Arc<dyn Fn() + Send + Sync> = Arc::new(move || {
                            notifier.notify();
                        });
                        match WinEventWatcher::start_with_wakeup(
                            win.pid,
                            win.hwnd,
                            st.lifecycle_tx.clone(),
                            Some(wakeup),
                        ) {
                            Ok(w) => st.win_event_watcher = Some(w),
                            Err(err) => {
                                tracing::warn!(error = %err, "Failed to start WinEventWatcher on UI thread");
                            }
                        }
                    }
                    st.floating_bar.clone()
                };
                if let Some(bar) = bar {
                    bar.set_target_window(Some(win.hwnd), Some(win.rect));
                }
            }
            UiEvent::TargetUnbound => {
                let bar = {
                    let mut st = state_cell.borrow_mut();
                    st.bound_target = None;
                    st.win_event_watcher = None;
                    st.floating_bar.clone()
                };
                if let Some(bar) = bar {
                    bar.set_target_window(None, None);
                }
            }
            UiEvent::ConfirmTargetRequired(win) => {
                let picker = state_cell.borrow().window_picker.clone();
                if let Some(picker) = picker {
                    picker.show_confirm_target(win);
                }
            }
            UiEvent::AmbiguousTargets(list) => {
                let picker = state_cell.borrow().window_picker.clone();
                if let Some(picker) = picker {
                    picker.show_candidates(
                        list,
                        Some("Multiple meeting windows found. Choose the window to capture:"),
                    );
                }
            }
            UiEvent::WindowListUpdated(list) => {
                let picker = state_cell.borrow().window_picker.clone();
                if let Some(picker) = picker {
                    picker.show_candidates(list, None);
                }
            }
            UiEvent::TargetMoved {
                rect,
                dpi,
                is_foreground,
                is_minimized,
            } => {
                let bar = {
                    let mut st = state_cell.borrow_mut();
                    if let Some(target) = &mut st.bound_target {
                        target.rect = rect;
                        target.dpi = dpi;
                        target.is_minimized = is_minimized;
                    }
                    st.floating_bar.clone()
                };
                if let Some(bar) = bar {
                    bar.on_target_moved(rect, dpi, is_foreground, is_minimized);
                }
            }
            UiEvent::RoiUpdated { roi, source: _ } => {
                state_cell.borrow_mut().current_roi = roi;
            }
            UiEvent::SlideCaptured { session_id, slide } => {
                let (gallery, bar, count) = {
                    let mut st = state_cell.borrow_mut();
                    st.active_session_slide_count = st.active_session_slide_count.saturating_add(1);
                    (
                        st.gallery.clone(),
                        st.floating_bar.clone(),
                        st.active_session_slide_count,
                    )
                };
                if let Some(bar) = bar {
                    bar.set_slide_count(count);
                }
                if let Some(g) = gallery {
                    g.on_slide_captured(&session_id, slide);
                }
            }
            UiEvent::SlideReappeared {
                session_id,
                slide_id: _,
                event: _,
            } => {
                let gallery = state_cell.borrow().gallery.clone();
                if let Some(g) = gallery {
                    g.refresh_from_disk();
                    let _ = session_id;
                }
            }
            UiEvent::SlidesDeleted {
                session_id,
                slide_ids,
            } => {
                let gallery = state_cell.borrow().gallery.clone();
                if let Some(g) = gallery {
                    g.on_slides_deleted(&session_id, &slide_ids);
                }
            }
            UiEvent::SessionDeleted { session_id: _ }
            | UiEvent::EmptySessionsCleaned { count: _ } => {}
            UiEvent::SessionsUpdated(summaries)
            | UiEvent::GalleryReconciled {
                sessions: summaries,
                ..
            } => {
                let gallery = state_cell.borrow().gallery.clone();
                if let Some(g) = gallery {
                    g.on_sessions_updated(summaries);
                }
            }
            UiEvent::ExportCompleted {
                output_path,
                page_count,
            } => {
                tracing::info!(
                    path = %output_path.display(),
                    pages = page_count,
                    "Export completed"
                );
            }
            UiEvent::RecordingChanged(mode) => {
                let (mut tray, status, bar) = {
                    let mut st = state_cell.borrow_mut();
                    (
                        st.tray_icon.take(),
                        st.status.clone(),
                        st.floating_bar.clone(),
                    )
                };
                if let Some(icon) = &mut tray {
                    icon.set_recording(mode, &status);
                }
                let mut st = state_cell.borrow_mut();
                if st.tray_icon.is_none() && !st.quit_requested {
                    st.tray_icon = tray;
                }
                drop(st);
                if let Some(bar) = bar {
                    bar.set_recording(mode);
                }
            }
            UiEvent::SessionStarted => {
                let bar = {
                    let mut st = state_cell.borrow_mut();
                    st.active_session_slide_count = 0;
                    st.floating_bar.clone()
                };
                if let Some(bar) = bar {
                    bar.set_slide_count(0);
                }
            }
            UiEvent::ExportFailed(err) => {
                tracing::error!(error = %err, "Export failed");
            }
            UiEvent::CapabilitiesDetected(caps) => {
                let (mut tray_opt, status, dlg) = {
                    let mut st = state_cell.borrow_mut();
                    st.capabilities = caps;
                    (
                        st.tray_icon.take(),
                        st.status.clone(),
                        st.settings_dialog.clone(),
                    )
                };
                if let Some(tray) = tray_opt.as_mut() {
                    tray.update_active_gpu(&status, caps.active_gpu_backend);
                }
                {
                    let mut st = state_cell.borrow_mut();
                    if st.tray_icon.is_none() && !st.quit_requested {
                        st.tray_icon = tray_opt;
                    }
                }
                if let Some(dlg) = dlg {
                    dlg.set_capabilities(caps);
                }
            }
            UiEvent::Notification {
                title,
                message,
                is_error,
            } => {
                if is_error {
                    tracing::error!(title = %title, message = %message, "UI error notification");
                } else {
                    tracing::info!(title = %title, message = %message, "UI notification");
                }
            }
        }
    }
}

fn process_lifecycle_events(state_cell: &RefCell<HostSharedState>) {
    let (events, hooks_rc) = {
        let st = state_cell.borrow();
        (
            st.lifecycle_rx.try_iter().collect::<Vec<_>>(),
            Rc::clone(&st.hooks),
        )
    };

    for ev in events {
        let (target_opt, bar_opt) = {
            let st = state_cell.borrow();
            (st.bound_target.clone(), st.floating_bar.clone())
        };

        if let Some(target) = target_opt
            && let Some(bar) = bar_opt
        {
            match ev {
                WindowLifecycleEvent::LocationChanged { hwnd }
                | WindowLifecycleEvent::Restored { hwnd } => {
                    if target.hwnd == hwnd {
                        let raw_hwnd = HWND(hwnd as *mut c_void);
                        if let Some(rect) = get_extended_frame_bounds(raw_hwnd) {
                            let dpi = get_monitor_dpi_for_window(raw_hwnd);
                            let fg = bar_foreground(raw_hwnd, bar.hwnd());
                            let minimized = unsafe { IsIconic(raw_hwnd).as_bool() };
                            bar.on_target_moved(rect, dpi, fg, minimized);
                        }
                    }
                }
                WindowLifecycleEvent::Minimized { hwnd } => {
                    if target.hwnd == hwnd {
                        bar.on_target_moved(target.rect, target.dpi, false, true);
                    }
                }
                WindowLifecycleEvent::ForegroundChanged { .. } => {
                    let raw_target = HWND(target.hwnd as *mut c_void);
                    let is_target_fg = bar_foreground(raw_target, bar.hwnd());
                    let minimized = unsafe { IsIconic(raw_target).as_bool() };
                    let rect = get_extended_frame_bounds(raw_target).unwrap_or(target.rect);
                    let dpi = get_monitor_dpi_for_window(raw_target);
                    bar.on_target_moved(rect, dpi, is_target_fg, minimized);
                }
                WindowLifecycleEvent::Destroyed { hwnd } => {
                    if target.hwnd == hwnd {
                        bar.set_target_window(None, None);
                    }
                }
            }
        }

        if let Some(cb) = hooks_rc.borrow_mut().on_window_lifecycle.as_mut() {
            cb(ev);
        }
    }
}

/// Top-level Native Win32 UI Host owning tray icon, floating bar, dialogs, gallery,
/// global hotkey, WinEventWatcher, and STA COM apartment guard.
pub struct NativeUiHost {
    host_hwnd: HWND,
    state: Rc<RefCell<HostSharedState>>,
    _com_guard: ComApartmentGuard,
}

impl NativeUiHost {
    pub fn new(
        config: AppConfig,
        data_dir: PathBuf,
        cmd_tx: Sender<UiCommand>,
        event_rx: Receiver<UiEvent>,
        hooks: UiSystemHooks,
    ) -> Result<Self> {
        let com_guard = ComApartmentGuard::new_sta()?;
        register_host_class()?;

        let (lifecycle_tx, lifecycle_rx) = bounded(128);
        let notifier_hwnd = Arc::new(AtomicIsize::new(0));
        let state = Rc::new(RefCell::new(HostSharedState {
            host_hwnd: HWND::default(),
            notifier_hwnd: Arc::clone(&notifier_hwnd),
            data_dir: data_dir.clone(),
            cmd_tx: cmd_tx.clone(),
            event_rx,
            lifecycle_tx,
            lifecycle_rx,
            config: config.clone(),
            status: CaptureStatus::Idle,
            bound_target: None,
            current_roi: NormalizedRoi::full(),
            active_session_slide_count: 0,
            capabilities: WgcCapabilities::default(),
            hotkey_registered: false,
            registered_hotkey_spec: String::new(),
            quit_requested: false,
            win_event_watcher: None,
            tray_icon: None,
            floating_bar: None,
            gallery: None,
            window_picker: None,
            roi_overlay: None,
            settings_dialog: None,
            hooks: Rc::new(RefCell::new(hooks)),
        }));

        let class_name = utf16_null(UI_HOST_CLASS);
        let title = utf16_null("MeetingCaptureHost");
        let hinstance = get_module_instance();
        let mut create_params = WndCreateParams::new(&state);

        // SAFETY: Creates a hidden top-level window (NOT HWND_MESSAGE) so it receives
        // `WM_POWERBROADCAST`, `WM_DISPLAYCHANGE`, `WM_HOTKEY`, and `WM_APP_UI_EVENT`.
        let host_hwnd = unsafe {
            CreateWindowExW(
                WS_EX_TOOLWINDOW,
                PCWSTR(class_name.as_ptr()),
                PCWSTR(title.as_ptr()),
                WS_OVERLAPPEDWINDOW,
                0,
                0,
                0,
                0,
                None,
                None,
                Some(hinstance),
                Some(create_params.as_lparam()),
            )
            .map_err(|e| MeetingCaptureError::Win32(format!("CreateWindowExW NativeUiHost: {e}")))?
        };
        unsafe {
            let tb_msg = taskbar_created_message();
            if tb_msg != 0 {
                let _ = ChangeWindowMessageFilterEx(host_hwnd, tb_msg, MSGFLT_ALLOW, None);
            }
        }
        notifier_hwnd.store(host_hwnd.0 as isize, Ordering::Release);
        struct HostHwndInitGuard(Option<HWND>);
        impl Drop for HostHwndInitGuard {
            fn drop(&mut self) {
                if let Some(h) = self.0.take()
                    && !h.0.is_null()
                {
                    unsafe {
                        if IsWindow(Some(h)).as_bool() {
                            let _ = DestroyWindow(h);
                        }
                    }
                }
            }
        }
        let mut host_hwnd_guard = HostHwndInitGuard(Some(host_hwnd));

        state.borrow_mut().host_hwnd = host_hwnd;

        let tray_icon = TrayIcon::new(host_hwnd, &CaptureStatus::Idle)?;

        let state_for_bar = Rc::clone(&state);
        let floating_bar = Rc::new(FloatingBar::new(
            config.auto_hide_bar_in_background,
            move |action| {
                handle_floating_bar_action(&state_for_bar, action);
            },
        )?);

        floating_bar.set_language(config.language);
        floating_bar.apply_settings(config.floating_bar, config.auto_hide_bar_in_background);

        let state_for_picker = Rc::clone(&state);
        let window_picker = Rc::new(WindowPickerDialog::new(move |ev| {
            let st = state_for_picker.borrow();
            match ev {
                WindowPickerEvent::BindWindow(win) => st.send_cmd(UiCommand::BindWindow(win)),
                WindowPickerEvent::ConfirmTarget { hwnd, remember_app } => {
                    st.send_cmd(UiCommand::ConfirmTarget { hwnd, remember_app });
                }
                WindowPickerEvent::CancelTargetConfirm => {
                    st.send_cmd(UiCommand::CancelTargetConfirm);
                }
                WindowPickerEvent::RequestRefresh => st.send_cmd(UiCommand::RequestWindowList),
            }
        })?);

        let state_for_roi = Rc::clone(&state);
        let roi_overlay = Rc::new(RoiOverlay::new(move |ev| {
            let mut st = state_for_roi.borrow_mut();
            match ev {
                RoiOverlayEvent::Selected(roi) => {
                    st.current_roi = roi;
                    st.send_cmd(UiCommand::SetManualRoi(roi));
                }
                RoiOverlayEvent::ResetToAuto => {
                    st.current_roi = NormalizedRoi::full();
                    st.send_cmd(UiCommand::ResetRoiToAuto);
                }
                RoiOverlayEvent::Cancelled => {}
            }
        })?);

        let state_for_settings = Rc::clone(&state);
        let settings_dialog = Rc::new(SettingsDialog::new(config.clone(), move |updated| {
            let (bar, gallery) = {
                let mut st = state_for_settings.borrow_mut();
                let hotkey_changed = st.config.hotkey != updated.hotkey;
                st.config = updated.clone();
                if hotkey_changed {
                    st.register_configured_hotkey();
                }
                st.send_cmd(UiCommand::UpdateConfig(updated.clone()));
                (st.floating_bar.clone(), st.gallery.clone())
            };
            if let Some(bar) = bar {
                bar.set_language(updated.language);
                bar.apply_settings(updated.floating_bar, updated.auto_hide_bar_in_background);
            }
            if let Some(g) = gallery {
                g.set_thumbnail_cache_budget(updated.thumbnail_cache_bytes);
            }
        })?);

        let state_for_gallery = Rc::clone(&state);
        let gallery = Rc::new(HistoryGalleryWindow::new(
            data_dir,
            config.thumbnail_cache_bytes,
            move |action| {
                let st = state_for_gallery.borrow();
                match action {
                    GalleryAction::DeleteSlides {
                        session_id,
                        slide_ids,
                    } => st.send_cmd(UiCommand::DeleteSlides {
                        session_id,
                        slide_ids,
                    }),
                    GalleryAction::ExportPdf {
                        session_ids,
                        slide_ids,
                        output_path,
                        layout,
                    } => st.send_cmd(UiCommand::ExportPdf {
                        session_ids,
                        slide_ids,
                        output_path,
                        layout,
                    }),
                    GalleryAction::ExportImages {
                        session_id,
                        slide_ids,
                        output_dir,
                    } => st.send_cmd(UiCommand::ExportImages {
                        session_id,
                        slide_ids,
                        output_dir,
                    }),
                    GalleryAction::RequestRefresh(sid) => {
                        st.send_cmd(UiCommand::RequestGalleryRefresh(sid));
                    }
                }
            },
        )?);

        {
            let mut st = state.borrow_mut();
            st.tray_icon = Some(tray_icon);
            st.floating_bar = Some(floating_bar);
            st.window_picker = Some(window_picker);
            st.roi_overlay = Some(roi_overlay);
            st.settings_dialog = Some(settings_dialog);
            st.gallery = Some(gallery);
            st.register_configured_hotkey();
        }
        process_ui_events(&state);
        let _ = host_hwnd_guard.0.take();

        Ok(Self {
            host_hwnd,
            state,
            _com_guard: com_guard,
        })
    }

    pub fn host_hwnd(&self) -> isize {
        self.host_hwnd.0 as isize
    }

    pub fn notifier(&self) -> UiEventNotifier {
        UiEventNotifier::from_shared_hwnd(Arc::clone(&self.state.borrow().notifier_hwnd))
    }

    pub fn update_config(&self, config: AppConfig) {
        let (bar, gallery, dlg) = {
            let mut st = self.state.borrow_mut();
            let hotkey_changed = st.config.hotkey != config.hotkey;
            st.config = config.clone();
            if hotkey_changed {
                st.register_configured_hotkey();
            }
            (
                st.floating_bar.clone(),
                st.gallery.clone(),
                st.settings_dialog.clone(),
            )
        };
        if let Some(bar) = bar {
            bar.set_language(config.language);
            bar.apply_settings(config.floating_bar, config.auto_hide_bar_in_background);
        }
        if let Some(g) = gallery {
            g.set_thumbnail_cache_budget(config.thumbnail_cache_bytes);
        }
        if let Some(dlg) = dlg {
            dlg.set_config(config);
        }
    }

    pub fn drain_pending_events(&self) {
        process_ui_events(&self.state);
        process_lifecycle_events(&self.state);
    }

    /// Runs the blocking Win32 UI message loop until `WM_QUIT` is posted.
    pub fn run_event_loop(&self) -> Result<()> {
        let mut msg = MSG::default();
        loop {
            // Drain any already-queued events before blocking in GetMessageW.
            self.drain_pending_events();
            if self.state.borrow().quit_requested {
                break;
            }

            // SAFETY: Standard Win32 UI thread message pump (`GetMessageW` -> `TranslateMessage` -> `DispatchMessageW`).
            let status = unsafe { GetMessageW(&mut msg, None, 0, 0).0 };
            if status <= 0 {
                break;
            }
            unsafe {
                let _ = TranslateMessage(&msg);
                DispatchMessageW(&msg);
            }
            self.drain_pending_events();
        }
        Ok(())
    }
}

impl Drop for NativeUiHost {
    fn drop(&mut self) {
        // Deterministic teardown order with zero RefCell borrows held across Win32 calls
        // (`Shell_NotifyIconW`, `DestroyWindow`):
        // invalidate notifier -> WinEventWatcher -> UnregisterHotKey -> TrayIcon -> child windows -> host HWND -> ComApartmentGuard.
        let (watcher, tray, bar, roi, picker, settings, gallery) = {
            let mut st = self.state.borrow_mut();
            st.quit_requested = true;
            st.notifier_hwnd.store(0, Ordering::Release);
            st.unregister_hotkey();
            (
                st.win_event_watcher.take(),
                st.tray_icon.take(),
                st.floating_bar.take(),
                st.roi_overlay.take(),
                st.window_picker.take(),
                st.settings_dialog.take(),
                st.gallery.take(),
            )
        };
        drop(watcher);
        drop(tray);
        drop(bar);
        drop(roi);
        drop(picker);
        drop(settings);
        drop(gallery);
        if !self.host_hwnd.0.is_null() {
            unsafe {
                if IsWindow(Some(self.host_hwnd)).as_bool() {
                    let _ = DestroyWindow(self.host_hwnd);
                }
            }
            self.host_hwnd = HWND::default();
        }
    }
}

const UI_HOST_CLASS: &str = "MeetingCaptureUiHostClass";
static HOST_CLASS_REG: OnceLock<std::result::Result<(), String>> = OnceLock::new();

fn register_host_class() -> Result<()> {
    let res = HOST_CLASS_REG.get_or_init(|| {
        let class_name = utf16_null(UI_HOST_CLASS);
        let hinstance = get_module_instance();
        unsafe {
            let (hicon, hicon_sm) = load_app_icons(hinstance);
            let wc = WNDCLASSEXW {
                cbSize: std::mem::size_of::<WNDCLASSEXW>() as u32,
                lpfnWndProc: Some(host_wnd_proc),
                hInstance: hinstance,
                hIcon: hicon,
                hIconSm: hicon_sm,
                lpszClassName: PCWSTR(class_name.as_ptr()),
                ..Default::default()
            };
            if RegisterClassExW(&wc) == 0 {
                return Err("RegisterClassExW(NativeUiHost) failed".to_string());
            }
        }
        Ok(())
    });

    match res {
        Ok(()) => Ok(()),
        Err(msg) => Err(MeetingCaptureError::Win32(msg.clone())),
    }
}

unsafe extern "system" fn host_wnd_proc(
    hwnd: HWND,
    msg: u32,
    wparam: WPARAM,
    lparam: LPARAM,
) -> LRESULT {
    let res = std::panic::catch_unwind(|| unsafe {
        if msg == WM_NCCREATE {
            wnd_nccreate_install_rc::<RefCell<HostSharedState>>(hwnd, lparam);
            return DefWindowProcW(hwnd, msg, wparam, lparam);
        }

        let Some(state_rc) = wnd_pin_rc::<RefCell<HostSharedState>>(hwnd) else {
            return DefWindowProcW(hwnd, msg, wparam, lparam);
        };
        let state_cell = state_rc.as_ref();

        match msg {
            WM_APP_UI_EVENT => {
                process_ui_events(state_cell);
                process_lifecycle_events(state_cell);
                LRESULT(0)
            }
            WM_HOTKEY => {
                if wparam.0 as i32 == HOTKEY_MANUAL_SNAPSHOT_ID {
                    let cmd_tx = state_cell.borrow().cmd_tx.clone();
                    let _ = cmd_tx.try_send(UiCommand::ManualHotkeySnapshot);
                }
                LRESULT(0)
            }
            WM_APP_TRAY_CALLBACK => {
                let mouse_msg = (lparam.0 & 0xFFFF) as u32;
                if mouse_msg == WM_RBUTTONUP {
                    let (owner_hwnd, status_snapshot, lang, has_tray) = {
                        let st = state_cell.borrow();
                        (
                            st.host_hwnd,
                            st.status.clone(),
                            st.config.language,
                            st.tray_icon.is_some(),
                        )
                    };
                    // Zero `RefCell` borrows held during `TrackPopupMenu` modal loop.
                    if has_tray
                        && let Some(act) =
                            TrayIcon::show_context_menu_for_hwnd(owner_hwnd, &status_snapshot, lang)
                    {
                        handle_tray_action(state_cell, act);
                    }
                } else if mouse_msg == WM_LBUTTONDBLCLK {
                    handle_tray_action(state_cell, TrayMenuAction::OpenGallery);
                }
                LRESULT(0)
            }
            WM_POWERBROADCAST => {
                let ev = match wparam.0 as u32 {
                    PBT_APMSUSPEND => Some(SystemPowerEvent::Suspend),
                    PBT_APMRESUMEAUTOMATIC => Some(SystemPowerEvent::Resume),
                    _ => None,
                };
                if let Some(power_ev) = ev {
                    let hooks_rc = Rc::clone(&state_cell.borrow().hooks);
                    if let Some(cb) = hooks_rc.borrow_mut().on_power_event.as_mut() {
                        cb(power_ev);
                    }
                }
                LRESULT(1)
            }
            WM_DISPLAYCHANGE => {
                let (bar, hooks_rc) = {
                    let st = state_cell.borrow();
                    (st.floating_bar.clone(), Rc::clone(&st.hooks))
                };
                if let Some(bar) = bar {
                    bar.refresh_from_target_hwnd();
                }
                if let Some(cb) = hooks_rc.borrow_mut().on_display_change.as_mut() {
                    cb();
                }
                LRESULT(0)
            }
            WM_QUERYENDSESSION => LRESULT(1),
            WM_ENDSESSION => {
                if wparam.0 != 0 {
                    state_cell.borrow_mut().request_exit();
                }
                LRESULT(0)
            }
            WM_NCDESTROY => {
                state_cell
                    .borrow()
                    .notifier_hwnd
                    .store(0, Ordering::Release);
                wnd_ncdestroy_reclaim_rc::<RefCell<HostSharedState>>(hwnd);
                DefWindowProcW(hwnd, msg, wparam, lparam)
            }
            other if other != 0 && other == taskbar_created_message() => {
                let mut tray_opt = state_cell.borrow_mut().tray_icon.take();
                if let Some(tray) = tray_opt.as_mut() {
                    tray.readd_to_shell();
                }
                let mut st = state_cell.borrow_mut();
                if st.tray_icon.is_none() && !st.quit_requested {
                    st.tray_icon = tray_opt;
                }
                LRESULT(0)
            }
            _ => DefWindowProcW(hwnd, msg, wparam, lparam),
        }
    });
    res.unwrap_or(LRESULT(0))
}
