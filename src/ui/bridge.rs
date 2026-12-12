mod background;
use crate::config::types::{
    ActiveGpuBackend, CaptureStatus, Language, MeetingCaptureError, NormalizedRoi, Result,
    WindowIdentity,
};
use crate::ui::dpi::{get_extended_frame_bounds, get_monitor_dpi_for_window, parse_hotkey};
use crate::ui::floating_bar::{FloatingBar, FloatingBarAction, bar_foreground};
use crate::ui::host::{SystemPowerEvent, UiEventNotifier, WM_APP_UI_EVENT};
use crate::ui::roi_overlay::{RoiOverlay, RoiOverlayEvent};
use crate::ui::tray::{TrayIcon, TrayMenuAction, WM_APP_TRAY_CALLBACK};
use crate::ui::win32_util::{
    WndCreateParams, apply_exclude_from_capture, get_module_instance, load_app_icons, utf16_null,
    wnd_nccreate_install_rc, wnd_ncdestroy_reclaim_rc, wnd_pin_rc,
};
use crate::window::{
    Win32WindowEnumerator, WinEventWatcher, WindowEnumerator, WindowLifecycleEvent,
};
pub(crate) use background::BackgroundError;
use crossbeam_channel::{Receiver, Sender, bounded};
use std::cell::{Cell, RefCell};
use std::path::Path;
use std::rc::Rc;
use std::sync::atomic::{AtomicIsize, Ordering};
use std::sync::{Arc, OnceLock};

#[cfg(windows)]
use core::ffi::c_void;
#[cfg(windows)]
use windows::Win32::Foundation::{COLORREF, HWND, LPARAM, LRESULT, POINT, WPARAM};
#[cfg(windows)]
use windows::Win32::Graphics::Gdi::{BeginPaint, EndPaint, PAINTSTRUCT};
#[cfg(windows)]
use windows::Win32::UI::Input::KeyboardAndMouse::{
    HOT_KEY_MODIFIERS, RegisterHotKey, UnregisterHotKey, VK_ESCAPE,
};
#[cfg(windows)]
use windows::Win32::UI::WindowsAndMessaging::{
    AllowSetForegroundWindow, CS_HREDRAW, CS_VREDRAW, ChangeWindowMessageFilterEx, CreateWindowExW,
    DefWindowProcW, DestroyWindow, FindWindowW, GA_ROOT, GetAncestor, GetCursorPos,
    GetSystemMetrics, GetWindowThreadProcessId, IDC_CROSS, IsIconic, IsWindow, KillTimer,
    LWA_ALPHA, LoadCursorW, MSGFLT_ALLOW, PBT_APMRESUMEAUTOMATIC, PBT_APMSUSPEND, PostMessageW,
    RegisterClassExW, RegisterWindowMessageW, SM_CXVIRTUALSCREEN, SM_CYVIRTUALSCREEN,
    SM_XVIRTUALSCREEN, SM_YVIRTUALSCREEN, SW_HIDE, SW_SHOW, SWP_NOZORDER, SetForegroundWindow,
    SetLayeredWindowAttributes, SetTimer, SetWindowPos, ShowWindow, WM_ACTIVATE, WM_APP,
    WM_CANCELMODE, WM_DISPLAYCHANGE, WM_ENDSESSION, WM_ERASEBKGND, WM_HOTKEY, WM_KEYDOWN,
    WM_LBUTTONDBLCLK, WM_LBUTTONUP, WM_NCCREATE, WM_NCDESTROY, WM_PAINT, WM_POWERBROADCAST,
    WM_QUERYENDSESSION, WM_RBUTTONDOWN, WM_RBUTTONUP, WM_TIMER, WNDCLASSEXW, WS_EX_LAYERED,
    WS_EX_TOOLWINDOW, WS_EX_TOPMOST, WS_OVERLAPPEDWINDOW, WS_POPUP, WindowFromPoint,
};
#[cfg(windows)]
use windows::core::PCWSTR;

pub const BRIDGE_WINDOW_CLASS: &str = "MeetingCaptureBridgeClass";
pub const WM_APP_SHOW_MAIN: u32 = WM_APP + 103;
const HOTKEY_MANUAL_SNAPSHOT_ID: i32 = 1;
const HOTKEY_MOD_NOREPEAT: u32 = 0x4000;
const HOUSEKEEPING_TIMER_ID: usize = 9001;
const HOUSEKEEPING_INTERVAL_MS: u32 = 250;

#[cfg(windows)]
pub(crate) fn taskbar_created_message() -> u32 {
    static MSG_ID: OnceLock<u32> = OnceLock::new();
    *MSG_ID.get_or_init(|| {
        let name = utf16_null("TaskbarCreated");
        // SAFETY: `RegisterWindowMessageW` registers/retrieves the shell `TaskbarCreated` atom.
        unsafe { RegisterWindowMessageW(PCWSTR(name.as_ptr())) }
    })
}

#[derive(Debug, Clone)]
pub enum BridgeEvent {
    UiWakeup,
    ShowMainWindow,
    TrayAction(TrayMenuAction),
    FloatingBarAction(FloatingBarAction),
    RoiEvent(RoiOverlayEvent),
    CrosshairPicked(WindowIdentity),
    CrosshairCancelled,
    HotkeySnapshot,
    PowerEvent(SystemPowerEvent),
    DisplayChanged,
    WindowLifecycle(WindowLifecycleEvent),
    /// Already measured on the UI thread while positioning the native bar.
    TargetGeometry {
        hwnd: isize,
        pid: u32,
        rect: [i32; 4],
        dpi: u32,
    },
    SystemShutdown,
}

type WakeNotify = Rc<dyn Fn()>;

/// Computes the data-directory-scoped bridge window title matching `SingleInstanceGuard` so
/// isolated `MEETING_CAPTURE_DATA_DIR` instances never collide on `FindWindowW`.
pub fn bridge_window_title_for_data_dir(data_dir: &Path) -> String {
    match std::env::var("MEETING_CAPTURE_DATA_DIR") {
        Ok(val) if !val.trim().trim_matches('"').trim().is_empty() => {
            let norm = data_dir.to_string_lossy().to_ascii_lowercase();
            let hash = blake3::hash(norm.as_bytes()).to_hex();
            format!("MeetingCaptureBridge_{}", &hash[..16])
        }
        _ => "MeetingCaptureBridge".to_string(),
    }
}

/// Signals an already-running MeetingCapture instance for `data_dir` to restore its main workbench.
#[cfg(windows)]
pub fn notify_running_instance_show_main_for_dir(data_dir: &Path) -> bool {
    let class_name = utf16_null(BRIDGE_WINDOW_CLASS);
    let title = utf16_null(&bridge_window_title_for_data_dir(data_dir));
    // SAFETY: `FindWindowW`, `AllowSetForegroundWindow`, and `PostMessageW` are standard Win32 IPC primitives.
    unsafe {
        if let Ok(hwnd) = FindWindowW(PCWSTR(class_name.as_ptr()), PCWSTR(title.as_ptr()))
            && !hwnd.0.is_null()
        {
            let mut target_pid = 0u32;
            GetWindowThreadProcessId(hwnd, Some(&mut target_pid));
            if target_pid != 0 {
                let _ = AllowSetForegroundWindow(target_pid);
            }
            let _ = PostMessageW(Some(hwnd), WM_APP_SHOW_MAIN, WPARAM(0), LPARAM(0));
            return true;
        }
    }
    false
}

/// Signals an already-running MeetingCapture instance to restore and focus its main workbench.
#[cfg(windows)]
pub fn notify_running_instance_show_main() -> bool {
    notify_running_instance_show_main_for_dir(&crate::resolve_data_dir())
}

#[cfg(not(windows))]
pub fn notify_running_instance_show_main_for_dir(_data_dir: &Path) -> bool {
    false
}

#[cfg(not(windows))]
pub fn notify_running_instance_show_main() -> bool {
    false
}

struct BridgeInner {
    hwnd: HWND,
    notifier_hwnd: Arc<AtomicIsize>,
    language: Language,
    status: CaptureStatus,
    bound_target: Option<WindowIdentity>,
    hotkey_registered: bool,
    hotkey_spec: String,
    tray_icon: Option<TrayIcon>,
    floating_bar: Option<Rc<FloatingBar>>,
    roi_overlay: Option<Rc<RoiOverlay>>,
    crosshair_hwnd: HWND,
    crosshair_active: bool,
    quitting: bool,
    wakeup_queued: Cell<bool>,
    win_event_watcher: Option<WinEventWatcher>,
    lifecycle_tx: Sender<WindowLifecycleEvent>,
    lifecycle_rx: Receiver<WindowLifecycleEvent>,
    event_tx: Sender<BridgeEvent>,
    event_rx: Receiver<BridgeEvent>,
    on_wake: WakeNotify,
}

impl BridgeInner {
    fn register_hotkey(&mut self, spec: &str) -> bool {
        let Some((mods, vk)) = parse_hotkey(spec) else {
            tracing::warn!(hotkey = %spec, "Ignoring invalid hotkey specification");
            return false;
        };
        let prev_spec = self.hotkey_spec.clone();
        let was_registered = self.hotkey_registered;
        self.unregister_hotkey();
        // SAFETY: Registers a non-repeating global hotkey bound to our owned `self.hwnd`.
        let ok = unsafe {
            RegisterHotKey(
                Some(self.hwnd),
                HOTKEY_MANUAL_SNAPSHOT_ID,
                HOT_KEY_MODIFIERS(mods | HOTKEY_MOD_NOREPEAT),
                vk,
            )
            .is_ok()
        };
        if ok {
            self.hotkey_registered = true;
            self.hotkey_spec = spec.to_string();
            true
        } else {
            tracing::warn!(hotkey = %spec, "RegisterHotKey failed (already in use?)");
            // Restore the previously working hotkey if one was registered so a conflicting edit
            // does not leave the user with no active hotkey at all.
            if was_registered && let Some((pmods, pvk)) = parse_hotkey(&prev_spec) {
                let restored = unsafe {
                    RegisterHotKey(
                        Some(self.hwnd),
                        HOTKEY_MANUAL_SNAPSHOT_ID,
                        HOT_KEY_MODIFIERS(pmods | HOTKEY_MOD_NOREPEAT),
                        pvk,
                    )
                    .is_ok()
                };
                if restored {
                    self.hotkey_registered = true;
                    self.hotkey_spec = prev_spec;
                }
            }
            false
        }
    }

    fn unregister_hotkey(&mut self) {
        if self.hotkey_registered && !self.hwnd.0.is_null() {
            // SAFETY: Releases the global hotkey previously registered on `self.hwnd`.
            unsafe {
                let _ = UnregisterHotKey(Some(self.hwnd), HOTKEY_MANUAL_SNAPSHOT_ID);
            }
            self.hotkey_registered = false;
        }
    }

    fn install_win_event_watcher(&mut self, target: &WindowIdentity) {
        self.win_event_watcher = None;
        while self.lifecycle_rx.try_recv().is_ok() {}
        let notifier = UiEventNotifier::from_shared_hwnd(Arc::clone(&self.notifier_hwnd));
        let wakeup: Arc<dyn Fn() + Send + Sync> = Arc::new(move || {
            notifier.notify();
        });
        match WinEventWatcher::start_with_wakeup(
            target.pid,
            target.hwnd,
            self.lifecycle_tx.clone(),
            Some(wakeup),
        ) {
            Ok(w) => self.win_event_watcher = Some(w),
            Err(err) => {
                tracing::warn!(error = %err, hwnd = target.hwnd, "SetWinEventHook watcher failed");
            }
        }
    }
}

/// Native Win32 companion bridge running on `eframe`'s main UI thread.
///
/// Owns the system tray icon, non-activating floating control bar, transparent ROI selector,
/// full-screen crosshair window picker, global hotkey, `SetWinEventHook` target watcher,
/// and system power/display listeners.
pub struct Win32PlatformBridge {
    hwnd: HWND,
    inner: Rc<RefCell<BridgeInner>>,
}

impl Win32PlatformBridge {
    pub fn new<F>(language: Language, hotkey: &str, auto_hide_bar: bool, on_wake: F) -> Result<Self>
    where
        F: Fn() + 'static,
    {
        register_bridge_class()?;
        register_crosshair_class()?;

        let (lifecycle_tx, lifecycle_rx) = bounded(128);
        let (event_tx, event_rx) = bounded(256);
        let wake_notify: WakeNotify = Rc::new(on_wake);
        let notifier_hwnd = Arc::new(AtomicIsize::new(0));

        let inner = Rc::new(RefCell::new(BridgeInner {
            hwnd: HWND::default(),
            notifier_hwnd: Arc::clone(&notifier_hwnd),
            language,
            status: CaptureStatus::Idle,
            bound_target: None,
            hotkey_registered: false,
            hotkey_spec: String::new(),
            tray_icon: None,
            floating_bar: None,
            roi_overlay: None,
            crosshair_hwnd: HWND::default(),
            crosshair_active: false,
            quitting: false,
            wakeup_queued: Cell::new(false),
            win_event_watcher: None,
            lifecycle_tx,
            lifecycle_rx,
            event_tx: event_tx.clone(),
            event_rx,
            on_wake: Rc::clone(&wake_notify),
        }));

        let class_name = utf16_null(BRIDGE_WINDOW_CLASS);
        let title_str = bridge_window_title_for_data_dir(&crate::resolve_data_dir());
        let title = utf16_null(&title_str);
        let hinstance = get_module_instance();
        let mut bridge_params = WndCreateParams::new(&inner);

        // SAFETY: Creates hidden top-level message window (NOT HWND_MESSAGE so it receives
        // `WM_POWERBROADCAST`, `WM_DISPLAYCHANGE`, `WM_HOTKEY`, and `FindWindowW` lookups).
        let hwnd = unsafe {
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
                Some(bridge_params.as_lparam()),
            )
            .map_err(|e| {
                MeetingCaptureError::Win32(format!("CreateWindowExW Win32PlatformBridge: {e}"))
            })?
        };
        notifier_hwnd.store(hwnd.0 as isize, Ordering::Release);

        struct HwndInitGuard(Option<HWND>, Option<Arc<AtomicIsize>>);
        impl Drop for HwndInitGuard {
            fn drop(&mut self) {
                if let Some(atom) = self.1.take() {
                    atom.store(0, Ordering::Release);
                }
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
        let mut bridge_hwnd_guard = HwndInitGuard(Some(hwnd), Some(Arc::clone(&notifier_hwnd)));

        unsafe {
            let _ = ChangeWindowMessageFilterEx(hwnd, WM_APP_SHOW_MAIN, MSGFLT_ALLOW, None);
            let tb_msg = taskbar_created_message();
            if tb_msg != 0 {
                let _ = ChangeWindowMessageFilterEx(hwnd, tb_msg, MSGFLT_ALLOW, None);
            }
        }

        let crosshair_cls = utf16_null(CROSSHAIR_CLASS);
        let crosshair_title = utf16_null("MeetingCaptureCrosshair");
        let mut crosshair_params = WndCreateParams::new(&inner);
        // SAFETY: Creates hidden layered full-screen crosshair capture overlay.
        let crosshair_hwnd = unsafe {
            CreateWindowExW(
                WS_EX_LAYERED | WS_EX_TOPMOST | WS_EX_TOOLWINDOW,
                PCWSTR(crosshair_cls.as_ptr()),
                PCWSTR(crosshair_title.as_ptr()),
                WS_POPUP,
                0,
                0,
                100,
                100,
                None,
                None,
                Some(hinstance),
                Some(crosshair_params.as_lparam()),
            )
            .map_err(|e| {
                MeetingCaptureError::Win32(format!("CreateWindowExW CrosshairOverlay: {e}"))
            })?
        };
        let mut crosshair_hwnd_guard = HwndInitGuard(Some(crosshair_hwnd), None);
        unsafe {
            let _ = SetLayeredWindowAttributes(crosshair_hwnd, COLORREF(0), 2, LWA_ALPHA);
        }
        apply_exclude_from_capture(crosshair_hwnd);

        let tray_icon = TrayIcon::new_with_language(hwnd, &CaptureStatus::Idle, language)?;

        let tx_bar = event_tx.clone();
        let wake_bar = Rc::clone(&wake_notify);
        let floating_bar = Rc::new(FloatingBar::new(auto_hide_bar, move |act| {
            let _ = tx_bar.try_send(BridgeEvent::FloatingBarAction(act));
            (wake_bar)();
        })?);
        floating_bar.set_language(language);

        let tx_roi = event_tx;
        let wake_roi = wake_notify;
        let roi_bar = Rc::downgrade(&floating_bar);
        let roi_overlay = Rc::new(RoiOverlay::new(move |ev| {
            if let Some(bar) = roi_bar.upgrade() {
                bar.set_temporarily_hidden(false);
            }
            let _ = tx_roi.try_send(BridgeEvent::RoiEvent(ev));
            (wake_roi)();
        })?);
        roi_overlay.set_language(language);

        {
            let mut st = inner.borrow_mut();
            st.hwnd = hwnd;
            st.crosshair_hwnd = crosshair_hwnd;
            st.tray_icon = Some(tray_icon);
            st.floating_bar = Some(floating_bar);
            st.roi_overlay = Some(roi_overlay);
            st.register_hotkey(hotkey);
        }
        let _ = crosshair_hwnd_guard.0.take();
        let _ = bridge_hwnd_guard.0.take();
        let _ = bridge_hwnd_guard.1.take();

        // Low-frequency housekeeping timer ensures tray/background commands stay responsive
        // even when the main eframe viewport is hidden in the system tray.
        unsafe {
            let _ = SetTimer(
                Some(hwnd),
                HOUSEKEEPING_TIMER_ID,
                HOUSEKEEPING_INTERVAL_MS,
                None,
            );
        }

        Ok(Self { hwnd, inner })
    }

    pub fn hwnd(&self) -> isize {
        self.hwnd.0 as isize
    }

    #[cfg(windows)]
    pub fn raw_hwnd(&self) -> HWND {
        self.hwnd
    }

    pub fn is_hotkey_registered(&self) -> bool {
        self.inner.borrow().hotkey_registered
    }

    pub fn notifier(&self) -> UiEventNotifier {
        UiEventNotifier::from_shared_hwnd(Arc::clone(&self.inner.borrow().notifier_hwnd))
    }

    pub fn set_language(&self, language: Language) {
        let (mut tray_opt, status_clone, bar, roi) = {
            let mut st = self.inner.borrow_mut();
            st.language = language;
            (
                st.tray_icon.take(),
                st.status.clone(),
                st.floating_bar.clone(),
                st.roi_overlay.clone(),
            )
        };
        if let Some(tray) = tray_opt.as_mut() {
            tray.set_language(language, &status_clone);
        }
        {
            let mut st = self.inner.borrow_mut();
            if st.tray_icon.is_none() && !st.quitting {
                st.tray_icon = tray_opt;
            }
        }
        if let Some(bar) = bar {
            bar.set_language(language);
        }
        if let Some(roi) = roi {
            roi.set_language(language);
        }
    }

    pub fn set_hotkey(&self, hotkey: &str) -> bool {
        let mut st = self.inner.borrow_mut();
        if st.hotkey_spec != hotkey || !st.hotkey_registered {
            st.register_hotkey(hotkey)
        } else {
            st.hotkey_registered
        }
    }

    pub fn apply_floating_bar(&self, config: &crate::AppConfig) {
        let bar = self.inner.borrow().floating_bar.clone();
        if let Some(bar) = bar {
            bar.apply_settings(config.floating_bar, config.auto_hide_bar_in_background);
        }
    }

    pub fn set_auto_hide_bar(&self, enabled: bool) {
        let bar = self.inner.borrow().floating_bar.clone();
        if let Some(bar) = bar {
            bar.set_auto_hide_in_background(enabled);
        }
    }

    pub fn set_status(&self, status: CaptureStatus) {
        let (mut tray_opt, bar) = {
            let mut st = self.inner.borrow_mut();
            st.status = status.clone();
            (st.tray_icon.take(), st.floating_bar.clone())
        };
        if let Some(tray) = tray_opt.as_mut() {
            tray.update_status(&status);
        }
        {
            let mut st = self.inner.borrow_mut();
            if st.tray_icon.is_none() && !st.quitting {
                st.tray_icon = tray_opt;
            }
        }
        if let Some(bar) = bar {
            if matches!(status, CaptureStatus::Idle | CaptureStatus::Error(_)) {
                bar.set_background_hidden(false);
            }
            bar.set_status(status);
        }
    }

    pub fn set_active_gpu(&self, active_gpu: ActiveGpuBackend) {
        let (mut tray_opt, status_clone) = {
            let mut st = self.inner.borrow_mut();
            (st.tray_icon.take(), st.status.clone())
        };
        if let Some(tray) = tray_opt.as_mut() {
            tray.update_active_gpu(&status_clone, active_gpu);
        }
        {
            let mut st = self.inner.borrow_mut();
            if st.tray_icon.is_none() && !st.quitting {
                st.tray_icon = tray_opt;
            }
        }
    }

    pub fn set_recording(&self, mode: crate::AudioMode) {
        let (mut tray, status, bar) = {
            let mut st = self.inner.borrow_mut();
            (
                st.tray_icon.take(),
                st.status.clone(),
                st.floating_bar.clone(),
            )
        };
        if let Some(icon) = tray.as_mut() {
            icon.set_recording(mode, &status);
        }
        if let Some(bar) = bar {
            bar.set_recording(mode);
        }
        let mut st = self.inner.borrow_mut();
        if !st.quitting && st.tray_icon.is_none() {
            st.tray_icon = tray;
        }
    }

    pub fn set_slide_count(&self, count: usize) {
        let bar = self.inner.borrow().floating_bar.clone();
        if let Some(bar) = bar {
            bar.set_slide_count(count);
        }
    }

    pub fn set_bound_target(&self, target: Option<WindowIdentity>) {
        let (bar, target_hwnd, rect) = {
            let mut st = self.inner.borrow_mut();
            st.bound_target = target.clone();
            while st.lifecycle_rx.try_recv().is_ok() {}
            if let Some(ref win) = target {
                st.install_win_event_watcher(win);
            } else {
                st.win_event_watcher = None;
            }
            (
                st.floating_bar.clone(),
                target.as_ref().map(|w| w.hwnd),
                target.as_ref().map(|w| w.rect),
            )
        };
        if let Some(bar) = bar {
            bar.set_target_window(target_hwnd, rect);
        }
    }

    pub fn on_target_moved(
        &self,
        rect: [i32; 4],
        dpi: u32,
        is_foreground: bool,
        is_minimized: bool,
    ) {
        let (bar, target_hwnd) = {
            let st = self.inner.borrow();
            (
                st.floating_bar.clone(),
                st.bound_target.as_ref().map(|w| w.hwnd),
            )
        };
        if let Some(bar) = bar {
            let (eff_dpi, eff_fg) = if let Some(h) = target_hwnd {
                let raw = HWND(h as *mut c_void);
                if unsafe { IsWindow(Some(raw)).as_bool() } {
                    let mon_dpi = get_monitor_dpi_for_window(raw);
                    let fg = bar_foreground(raw, bar.hwnd());
                    (mon_dpi, fg)
                } else {
                    (dpi, is_foreground)
                }
            } else {
                (dpi, is_foreground)
            };
            bar.on_target_moved(rect, eff_dpi, eff_fg, is_minimized);
        }
    }

    pub fn show_roi_overlay(&self, current_roi: NormalizedRoi) -> bool {
        let (roi, bar, target) = {
            let st = self.inner.borrow();
            (
                st.roi_overlay.clone(),
                st.floating_bar.clone(),
                st.bound_target.clone(),
            )
        };
        let (Some(roi), Some(target)) = (roi, target) else {
            return false;
        };
        if let Some(bar) = &bar {
            bar.set_temporarily_hidden(true);
        }
        let shown = roi.show_for_target(Some(target.hwnd), Some(target.rect), current_roi);
        if !shown && let Some(bar) = bar {
            bar.set_temporarily_hidden(false);
        }
        shown
    }

    pub fn start_crosshair_pick(&self) {
        let (ch_hwnd, bar) = {
            let mut st = self.inner.borrow_mut();
            if st.crosshair_hwnd.0.is_null() {
                return;
            }
            st.crosshair_active = true;
            (st.crosshair_hwnd, st.floating_bar.clone())
        };
        if let Some(bar) = bar {
            bar.set_temporarily_hidden(true);
        }
        // SAFETY: Spans the virtual desktop across all monitors to capture a single click.
        unsafe {
            let vx = GetSystemMetrics(SM_XVIRTUALSCREEN);
            let vy = GetSystemMetrics(SM_YVIRTUALSCREEN);
            let vw = GetSystemMetrics(SM_CXVIRTUALSCREEN).max(1920);
            let vh = GetSystemMetrics(SM_CYVIRTUALSCREEN).max(1080);
            let _ = SetWindowPos(ch_hwnd, None, vx, vy, vw, vh, SWP_NOZORDER);
            let _ = ShowWindow(ch_hwnd, SW_SHOW);
            let _ = SetForegroundWindow(ch_hwnd);
        }
    }

    pub fn show_tray_balloon(&self, title: &str, body: &str, is_error: bool) {
        let tray_opt = self.inner.borrow_mut().tray_icon.take();
        if let Some(tray) = tray_opt.as_ref() {
            tray.show_balloon(title, body, is_error);
        }
        let mut st = self.inner.borrow_mut();
        if st.tray_icon.is_none() && !st.quitting {
            st.tray_icon = tray_opt;
        }
    }

    /// Immediately removes the system tray icon, floating bar, overlays, hooks, and hotkey
    /// when exit is requested (while keeping the housekeeping timer alive until the event loop ends).
    pub fn prepare_for_quit(&self) {
        let (watcher, tray, bar, roi, ch_hwnd) = {
            let mut st = self.inner.borrow_mut();
            st.quitting = true;
            st.crosshair_active = false;
            st.unregister_hotkey();
            (
                st.win_event_watcher.take(),
                st.tray_icon.take(),
                st.floating_bar.take(),
                st.roi_overlay.take(),
                st.crosshair_hwnd,
            )
        };
        drop(watcher);
        drop(tray);
        drop(bar);
        drop(roi);
        if !ch_hwnd.0.is_null() {
            unsafe {
                let _ = ShowWindow(ch_hwnd, SW_HIDE);
            }
        }
    }

    fn drain_lifecycle_and_sync_bar(&self) -> Vec<BridgeEvent> {
        let (mut lifecycle, bar, target) = {
            let st = self.inner.borrow();
            let events: Vec<_> = st.lifecycle_rx.try_iter().collect();
            if events.is_empty() {
                return Vec::new();
            }
            let target = st
                .bound_target
                .as_ref()
                .map(|w| (w.hwnd, w.pid, w.rect, w.dpi));
            (events, st.floating_bar.clone(), target)
        };
        // Location notifications carry no coordinates. A single query sees
        // the latest position. Never merge across a lifecycle transition.
        lifecycle
            .dedup_by(|a, b| matches!(*a, WindowLifecycleEvent::LocationChanged { .. }) && a == b);
        let target_hwnd = target.map(|w| w.0);
        let target_pid = target.map_or(0, |w| w.1);
        let matches_target_pid = |raw: HWND| -> bool {
            if target_pid == 0 {
                return true;
            }
            let mut pid = 0u32;
            unsafe {
                GetWindowThreadProcessId(raw, Some(&mut pid));
            }
            pid == target_pid
        };

        let mut filtered = Vec::with_capacity(lifecycle.len());
        for ev in lifecycle {
            match ev {
                WindowLifecycleEvent::LocationChanged { hwnd } => {
                    if target_hwnd != Some(hwnd) {
                        continue;
                    }
                    let raw = HWND(hwnd as *mut c_void);
                    if !matches_target_pid(raw) {
                        continue;
                    }
                    if !unsafe { IsIconic(raw).as_bool() }
                        && let Some(rect) = get_extended_frame_bounds(raw)
                    {
                        let dpi = get_monitor_dpi_for_window(raw);
                        if let Some(win) = self.inner.borrow_mut().bound_target.as_mut() {
                            win.rect = rect;
                            win.dpi = dpi;
                        }
                        if let Some(bar) = &bar {
                            bar.on_target_moved(rect, dpi, bar_foreground(raw, bar.hwnd()), false);
                        }
                        filtered.push(BridgeEvent::TargetGeometry {
                            hwnd,
                            pid: target_pid,
                            rect,
                            dpi,
                        });
                        continue;
                    }
                    // A minimize, restore or failed query still uses the full lifecycle path.
                }
                WindowLifecycleEvent::ForegroundChanged { .. } => {
                    if let (Some(bar), Some(t_hwnd)) = (&bar, target_hwnd) {
                        let raw = HWND(t_hwnd as *mut c_void);
                        if matches_target_pid(raw)
                            && let Some(rect) = get_extended_frame_bounds(raw)
                        {
                            let dpi = get_monitor_dpi_for_window(raw);
                            let is_min = unsafe { IsIconic(raw).as_bool() };
                            let is_fg = bar_foreground(raw, bar.hwnd());
                            bar.on_target_moved(rect, dpi, is_fg, is_min);
                        }
                    }
                }
                WindowLifecycleEvent::Minimized { hwnd } => {
                    if target_hwnd != Some(hwnd) {
                        continue;
                    }
                    if let Some(bar) = &bar {
                        let fallback_rect = target.map_or([0, 0, 800, 600], |w| w.2);
                        let fallback_dpi = target.map_or(96, |w| w.3);
                        bar.on_target_moved(fallback_rect, fallback_dpi, false, true);
                    }
                }
                WindowLifecycleEvent::Restored { hwnd } => {
                    if target_hwnd != Some(hwnd) {
                        continue;
                    }
                    let raw = HWND(hwnd as *mut c_void);
                    if matches_target_pid(raw)
                        && let (Some(bar), Some(rect)) = (&bar, get_extended_frame_bounds(raw))
                    {
                        let dpi = get_monitor_dpi_for_window(raw);
                        let is_fg = bar_foreground(raw, bar.hwnd());
                        bar.on_target_moved(rect, dpi, is_fg, false);
                    }
                }
                WindowLifecycleEvent::Destroyed { hwnd } => {
                    if target_hwnd != Some(hwnd) {
                        continue;
                    }
                    if let Some(bar) = &bar {
                        bar.set_target_window(None, None);
                    }
                }
            }
            filtered.push(BridgeEvent::WindowLifecycle(ev));
        }

        filtered
    }

    /// Drains all queued bridge events AND target window lifecycle events without re-entering
    /// any `RefCell` callback. Updates floating bar geometry cleanly before returning events.
    pub fn take_pending_events(&self) -> Vec<BridgeEvent> {
        let mut out = {
            let st = self.inner.borrow();
            let evs: Vec<BridgeEvent> = st.event_rx.try_iter().collect();
            st.wakeup_queued.set(false);
            evs
        };

        out.extend(self.drain_lifecycle_and_sync_bar());

        out
    }

    /// Drains only target window lifecycle events (updating floating bar geometry) without
    /// discarding queued tray, hotkey, or floating-bar `BridgeEvent`s.
    pub fn drain_lifecycle_events(&self) -> Vec<WindowLifecycleEvent> {
        self.drain_lifecycle_and_sync_bar()
            .into_iter()
            .filter_map(|ev| match ev {
                BridgeEvent::TargetGeometry { hwnd, .. } => {
                    Some(WindowLifecycleEvent::LocationChanged { hwnd })
                }
                BridgeEvent::WindowLifecycle(ev) => Some(ev),
                _ => None,
            })
            .collect()
    }
}

impl Drop for Win32PlatformBridge {
    fn drop(&mut self) {
        // Deterministic teardown order with zero RefCell borrows held across Win32 calls:
        // invalidate notifier -> timer -> WinEventWatcher -> hotkey -> tray -> overlays -> HWNDs.
        if !self.hwnd.0.is_null() {
            unsafe {
                let _ = KillTimer(Some(self.hwnd), HOUSEKEEPING_TIMER_ID);
            }
        }
        let (watcher, tray, bar, roi, ch_hwnd) = {
            let mut st = self.inner.borrow_mut();
            st.quitting = true;
            st.crosshair_active = false;
            st.notifier_hwnd.store(0, Ordering::Release);
            st.unregister_hotkey();
            let ch = st.crosshair_hwnd;
            st.crosshair_hwnd = HWND::default();
            (
                st.win_event_watcher.take(),
                st.tray_icon.take(),
                st.floating_bar.take(),
                st.roi_overlay.take(),
                ch,
            )
        };
        drop(watcher);
        drop(tray);
        drop(bar);
        drop(roi);
        if !ch_hwnd.0.is_null() {
            unsafe {
                if IsWindow(Some(ch_hwnd)).as_bool() {
                    let _ = DestroyWindow(ch_hwnd);
                }
            }
        }
        if !self.hwnd.0.is_null() {
            unsafe {
                if IsWindow(Some(self.hwnd)).as_bool() {
                    let _ = DestroyWindow(self.hwnd);
                }
            }
            self.hwnd = HWND::default();
        }
    }
}

static BRIDGE_CLASS_REG: OnceLock<std::result::Result<(), String>> = OnceLock::new();
const CROSSHAIR_CLASS: &str = "MeetingCaptureCrosshairClass";
static CROSSHAIR_CLASS_REG: OnceLock<std::result::Result<(), String>> = OnceLock::new();

fn register_bridge_class() -> Result<()> {
    let res = BRIDGE_CLASS_REG.get_or_init(|| {
        let class_name = utf16_null(BRIDGE_WINDOW_CLASS);
        let hinstance = get_module_instance();
        unsafe {
            let (hicon, hicon_sm) = load_app_icons(hinstance);
            let wc = WNDCLASSEXW {
                cbSize: std::mem::size_of::<WNDCLASSEXW>() as u32,
                lpfnWndProc: Some(bridge_wnd_proc),
                hInstance: hinstance,
                hIcon: hicon,
                hIconSm: hicon_sm,
                lpszClassName: PCWSTR(class_name.as_ptr()),
                ..Default::default()
            };
            if RegisterClassExW(&wc) == 0 {
                return Err("RegisterClassExW(Win32PlatformBridge) failed".to_string());
            }
        }
        Ok(())
    });
    match res {
        Ok(()) => Ok(()),
        Err(msg) => Err(MeetingCaptureError::Win32(msg.clone())),
    }
}

fn register_crosshair_class() -> Result<()> {
    let res = CROSSHAIR_CLASS_REG.get_or_init(|| {
        let class_name = utf16_null(CROSSHAIR_CLASS);
        let hinstance = get_module_instance();
        unsafe {
            let cursor = LoadCursorW(None, IDC_CROSS).unwrap_or_default();
            let wc = WNDCLASSEXW {
                cbSize: std::mem::size_of::<WNDCLASSEXW>() as u32,
                style: CS_HREDRAW | CS_VREDRAW,
                lpfnWndProc: Some(crosshair_wnd_proc),
                hInstance: hinstance,
                hCursor: cursor,
                lpszClassName: PCWSTR(class_name.as_ptr()),
                ..Default::default()
            };
            if RegisterClassExW(&wc) == 0 {
                return Err("RegisterClassExW(CrosshairOverlay) failed".to_string());
            }
        }
        Ok(())
    });
    match res {
        Ok(()) => Ok(()),
        Err(msg) => Err(MeetingCaptureError::Win32(msg.clone())),
    }
}

unsafe extern "system" fn bridge_wnd_proc(
    hwnd: HWND,
    msg: u32,
    wparam: WPARAM,
    lparam: LPARAM,
) -> LRESULT {
    let res = std::panic::catch_unwind(|| unsafe {
        if msg == WM_NCCREATE {
            wnd_nccreate_install_rc::<RefCell<BridgeInner>>(hwnd, lparam);
            return DefWindowProcW(hwnd, msg, wparam, lparam);
        }

        let Some(inner_rc) = wnd_pin_rc::<RefCell<BridgeInner>>(hwnd) else {
            return DefWindowProcW(hwnd, msg, wparam, lparam);
        };
        let inner = inner_rc.as_ref();

        match msg {
            WM_APP_UI_EVENT => {
                let (should_push, tx, wake) = {
                    let st = inner.borrow();
                    (
                        !st.wakeup_queued.replace(true),
                        st.event_tx.clone(),
                        Rc::clone(&st.on_wake),
                    )
                };
                if should_push {
                    let _ = tx.try_send(BridgeEvent::UiWakeup);
                }
                (wake)();
                LRESULT(0)
            }
            WM_TIMER => {
                if wparam.0 == HOUSEKEEPING_TIMER_ID {
                    let (wake, bar) = {
                        let st = inner.borrow();
                        (Rc::clone(&st.on_wake), st.floating_bar.clone())
                    };
                    // WinEvent hooks may miss a restore or foreground change.
                    // Reconcile the real target even while the workbench is hidden.
                    if let Some(bar) = bar {
                        bar.refresh_from_target_hwnd();
                    }
                    (wake)();
                }
                LRESULT(0)
            }
            WM_APP_SHOW_MAIN => {
                let (tx, wake) = {
                    let st = inner.borrow();
                    (st.event_tx.clone(), Rc::clone(&st.on_wake))
                };
                let _ = tx.try_send(BridgeEvent::ShowMainWindow);
                (wake)();
                LRESULT(0)
            }
            WM_HOTKEY => {
                if wparam.0 as i32 == HOTKEY_MANUAL_SNAPSHOT_ID {
                    let (tx, wake) = {
                        let st = inner.borrow();
                        (st.event_tx.clone(), Rc::clone(&st.on_wake))
                    };
                    let _ = tx.try_send(BridgeEvent::HotkeySnapshot);
                    (wake)();
                }
                LRESULT(0)
            }
            WM_APP_TRAY_CALLBACK => {
                let mouse_msg = (lparam.0 & 0xFFFF) as u32;
                if mouse_msg == WM_RBUTTONUP {
                    let (owner_hwnd, status_snap, lang, has_tray, tx, wake) = {
                        let st = inner.borrow();
                        (
                            st.hwnd,
                            st.status.clone(),
                            st.language,
                            st.tray_icon.is_some(),
                            st.event_tx.clone(),
                            Rc::clone(&st.on_wake),
                        )
                    };
                    if has_tray
                        && let Some(act) =
                            TrayIcon::show_context_menu_for_hwnd(owner_hwnd, &status_snap, lang)
                    {
                        let _ = tx.try_send(BridgeEvent::TrayAction(act));
                        (wake)();
                    }
                } else if mouse_msg == WM_LBUTTONUP || mouse_msg == WM_LBUTTONDBLCLK {
                    let (tx, wake) = {
                        let st = inner.borrow();
                        (st.event_tx.clone(), Rc::clone(&st.on_wake))
                    };
                    let _ = tx.try_send(BridgeEvent::ShowMainWindow);
                    (wake)();
                }
                LRESULT(0)
            }
            WM_POWERBROADCAST => {
                let ev = match wparam.0 as u32 {
                    PBT_APMSUSPEND => Some(SystemPowerEvent::Suspend),
                    PBT_APMRESUMEAUTOMATIC => Some(SystemPowerEvent::Resume),
                    _ => None,
                };
                if let Some(pe) = ev {
                    let (tx, wake) = {
                        let st = inner.borrow();
                        (st.event_tx.clone(), Rc::clone(&st.on_wake))
                    };
                    let _ = tx.try_send(BridgeEvent::PowerEvent(pe));
                    (wake)();
                }
                LRESULT(1)
            }
            WM_DISPLAYCHANGE => {
                let (bar, tx, wake) = {
                    let st = inner.borrow();
                    (
                        st.floating_bar.clone(),
                        st.event_tx.clone(),
                        Rc::clone(&st.on_wake),
                    )
                };
                if let Some(bar) = bar {
                    bar.refresh_from_target_hwnd();
                }
                let _ = tx.try_send(BridgeEvent::DisplayChanged);
                (wake)();
                LRESULT(0)
            }
            WM_QUERYENDSESSION => {
                // Allow Windows shutdown/restart to proceed cleanly.
                LRESULT(1)
            }
            WM_ENDSESSION => {
                if wparam.0 != 0 {
                    let (tx, wake) = {
                        let st = inner.borrow();
                        (st.event_tx.clone(), Rc::clone(&st.on_wake))
                    };
                    let _ = tx.try_send(BridgeEvent::SystemShutdown);
                    (wake)();
                }
                LRESULT(0)
            }
            WM_NCDESTROY => {
                inner.borrow().notifier_hwnd.store(0, Ordering::Release);
                wnd_ncdestroy_reclaim_rc::<RefCell<BridgeInner>>(hwnd);
                DefWindowProcW(hwnd, msg, wparam, lparam)
            }
            other if other != 0 && other == taskbar_created_message() => {
                let mut tray_opt = inner.borrow_mut().tray_icon.take();
                if let Some(tray) = tray_opt.as_mut() {
                    tray.readd_to_shell();
                }
                let mut st = inner.borrow_mut();
                if st.tray_icon.is_none() && !st.quitting {
                    st.tray_icon = tray_opt;
                }
                LRESULT(0)
            }
            _ => DefWindowProcW(hwnd, msg, wparam, lparam),
        }
    });
    match res {
        Ok(val) => val,
        Err(_) => {
            tracing::error!(msg, "Panic caught inside bridge_wnd_proc");
            LRESULT(0)
        }
    }
}

#[cfg(windows)]
unsafe fn finish_crosshair_pick(
    inner: &RefCell<BridgeInner>,
    hwnd: HWND,
) -> Option<Option<Rc<FloatingBar>>> {
    let (was_active, bar) = {
        let mut st = inner.borrow_mut();
        let was = st.crosshair_active;
        st.crosshair_active = false;
        (was, st.floating_bar.clone())
    };
    if !was_active {
        return None;
    }
    // `crosshair_active` is already cleared, so synchronous `WM_ACTIVATE(WA_INACTIVE)` during
    // `ShowWindow(SW_HIDE)` cannot emit a duplicate/bogus `CrosshairCancelled` event.
    // Caller restores `bar.set_temporarily_hidden(false)` AFTER `WindowFromPoint` hit-testing.
    unsafe {
        let _ = ShowWindow(hwnd, SW_HIDE);
    }
    Some(bar)
}

unsafe extern "system" fn crosshair_wnd_proc(
    hwnd: HWND,
    msg: u32,
    wparam: WPARAM,
    lparam: LPARAM,
) -> LRESULT {
    let res = std::panic::catch_unwind(|| unsafe {
        if msg == WM_NCCREATE {
            wnd_nccreate_install_rc::<RefCell<BridgeInner>>(hwnd, lparam);
            return DefWindowProcW(hwnd, msg, wparam, lparam);
        }

        let Some(inner_rc) = wnd_pin_rc::<RefCell<BridgeInner>>(hwnd) else {
            return DefWindowProcW(hwnd, msg, wparam, lparam);
        };
        let inner = inner_rc.as_ref();

        match msg {
            WM_ERASEBKGND => LRESULT(1),
            WM_PAINT => {
                let mut ps = PAINTSTRUCT::default();
                let _ = BeginPaint(hwnd, &mut ps);
                let _ = EndPaint(hwnd, &ps);
                LRESULT(0)
            }
            WM_LBUTTONUP => {
                let Some(bar_opt) = finish_crosshair_pick(inner, hwnd) else {
                    return LRESULT(0);
                };
                let mut pt = POINT::default();
                let _ = GetCursorPos(&mut pt);
                let under = WindowFromPoint(pt);
                let root = if !under.0.is_null() {
                    let a = GetAncestor(under, GA_ROOT);
                    if !a.0.is_null() { a } else { under }
                } else {
                    HWND::default()
                };

                let own_pid = std::process::id();
                let picked = if !root.0.is_null() {
                    let target_raw = root.0 as isize;
                    Win32WindowEnumerator::new()
                        .query_window(target_raw)
                        .ok()
                        .flatten()
                        .filter(|w| w.pid != own_pid)
                } else {
                    None
                };

                if let Some(bar) = bar_opt {
                    bar.set_temporarily_hidden(false);
                }

                let (tx, wake) = {
                    let st = inner.borrow();
                    (st.event_tx.clone(), Rc::clone(&st.on_wake))
                };
                if let Some(win) = picked {
                    let _ = tx.try_send(BridgeEvent::CrosshairPicked(win));
                } else {
                    let _ = tx.try_send(BridgeEvent::CrosshairCancelled);
                }
                (wake)();
                LRESULT(0)
            }
            WM_RBUTTONDOWN => {
                // Swallow right-button down and cancel on WM_RBUTTONUP so the underlying window
                // never receives a stray right-click context menu.
                LRESULT(0)
            }
            WM_RBUTTONUP => {
                if let Some(bar_opt) = finish_crosshair_pick(inner, hwnd) {
                    if let Some(bar) = bar_opt {
                        bar.set_temporarily_hidden(false);
                    }
                    let (tx, wake) = {
                        let st = inner.borrow();
                        (st.event_tx.clone(), Rc::clone(&st.on_wake))
                    };
                    let _ = tx.try_send(BridgeEvent::CrosshairCancelled);
                    (wake)();
                }
                LRESULT(0)
            }
            WM_KEYDOWN => {
                if wparam.0 as u16 == VK_ESCAPE.0
                    && let Some(bar_opt) = finish_crosshair_pick(inner, hwnd)
                {
                    if let Some(bar) = bar_opt {
                        bar.set_temporarily_hidden(false);
                    }
                    let (tx, wake) = {
                        let st = inner.borrow();
                        (st.event_tx.clone(), Rc::clone(&st.on_wake))
                    };
                    let _ = tx.try_send(BridgeEvent::CrosshairCancelled);
                    (wake)();
                }
                LRESULT(0)
            }
            WM_CANCELMODE => {
                if let Some(bar_opt) = finish_crosshair_pick(inner, hwnd) {
                    if let Some(bar) = bar_opt {
                        bar.set_temporarily_hidden(false);
                    }
                    let (tx, wake) = {
                        let st = inner.borrow();
                        (st.event_tx.clone(), Rc::clone(&st.on_wake))
                    };
                    let _ = tx.try_send(BridgeEvent::CrosshairCancelled);
                    (wake)();
                }
                LRESULT(0)
            }
            WM_ACTIVATE => {
                // If user Alt+Tabs away while crosshair overlay is active, auto-cancel & hide so
                // the near-transparent topmost overlay can never linger and swallow mouse clicks.
                if (wparam.0 & 0xFFFF) == 0
                    && let Some(bar_opt) = finish_crosshair_pick(inner, hwnd)
                {
                    if let Some(bar) = bar_opt {
                        bar.set_temporarily_hidden(false);
                    }
                    let (tx, wake) = {
                        let st = inner.borrow();
                        (st.event_tx.clone(), Rc::clone(&st.on_wake))
                    };
                    let _ = tx.try_send(BridgeEvent::CrosshairCancelled);
                    (wake)();
                }
                LRESULT(0)
            }
            WM_NCDESTROY => {
                wnd_ncdestroy_reclaim_rc::<RefCell<BridgeInner>>(hwnd);
                DefWindowProcW(hwnd, msg, wparam, lparam)
            }
            _ => DefWindowProcW(hwnd, msg, wparam, lparam),
        }
    });
    match res {
        Ok(val) => val,
        Err(_) => {
            tracing::error!(msg, "Panic caught inside crosshair_wnd_proc");
            LRESULT(0)
        }
    }
}
