pub(crate) mod appearance;
use crate::FloatingBarSettings;
use crate::config::types::{CaptureStatus, Language, MeetingCaptureError, Result};
use crate::i18n::floating_bar_status_short;
use crate::ui::dpi::{
    compute_floating_bar_rect, get_extended_frame_bounds, get_monitor_dpi_for_window,
    get_monitor_work_area, get_monitor_work_area_for_point, get_window_dpi, scale_for_dpi,
};
use crate::ui::win32_util::{
    OwnedGdiObject, WndCreateParams, create_ui_font, get_module_instance, load_app_icons,
    utf16_null, wnd_nccreate_install_rc, wnd_ncdestroy_reclaim_rc, wnd_pin_rc,
};
use appearance::{BarColors, BarLayout, Rgb, button_label};
use std::cell::{Cell, RefCell};
use std::rc::Rc;
use std::sync::OnceLock;

#[cfg(windows)]
use core::ffi::c_void;
#[cfg(windows)]
use windows::Win32::Foundation::{COLORREF, HWND, LPARAM, LRESULT, POINT, RECT, WPARAM};
#[cfg(windows)]
use windows::Win32::Graphics::Gdi::{
    BeginPaint, CreatePen, CreateSolidBrush, DeleteObject, DrawTextW, Ellipse, EndPaint, FillRect,
    InvalidateRect, PAINTSTRUCT, PS_SOLID, RoundRect, ScreenToClient, SelectObject, SetBkMode,
    SetTextColor, TRANSPARENT,
};
#[cfg(windows)]
use windows::Win32::UI::Input::KeyboardAndMouse::{
    ReleaseCapture, SetCapture, TME_LEAVE, TRACKMOUSEEVENT, TrackMouseEvent,
};
#[cfg(windows)]
const WM_MOUSELEAVE: u32 = 0x02A3;
#[cfg(windows)]
use windows::Win32::UI::WindowsAndMessaging::{
    CS_DBLCLKS, CS_HREDRAW, CS_VREDRAW, CreateWindowExW, DefWindowProcW, DestroyWindow,
    GetClientRect, GetCursorPos, GetForegroundWindow, GetWindowRect, GetWindowThreadProcessId,
    HTCLIENT, HWND_TOPMOST, IDC_ARROW, IDC_HAND, IDC_SIZEALL, IsIconic, IsWindow, IsWindowVisible,
    LWA_ALPHA, LoadCursorW, MA_NOACTIVATE, RegisterClassExW, SW_HIDE, SW_SHOWNOACTIVATE,
    SWP_NOACTIVATE, SWP_NOSIZE, SWP_NOZORDER, SetCursor, SetLayeredWindowAttributes,
    SetWindowDisplayAffinity, SetWindowPos, ShowWindow, WDA_EXCLUDEFROMCAPTURE, WDA_NONE,
    WM_CAPTURECHANGED, WM_DPICHANGED, WM_ERASEBKGND, WM_LBUTTONDBLCLK, WM_LBUTTONDOWN,
    WM_LBUTTONUP, WM_MOUSEACTIVATE, WM_MOUSEMOVE, WM_NCCREATE, WM_NCDESTROY, WM_PAINT,
    WM_SETCURSOR, WNDCLASSEXW, WS_EX_LAYERED, WS_EX_NOACTIVATE, WS_EX_TOOLWINDOW, WS_EX_TOPMOST,
    WS_POPUP,
};
#[cfg(windows)]
use windows::core::PCWSTR;

#[cfg(windows)]
pub(crate) fn bar_foreground(target_raw: HWND, bar_hwnd: isize) -> bool {
    // SAFETY: Queries foreground HWND and compares thread/process IDs.
    unsafe {
        let fg = GetForegroundWindow();
        if fg.0.is_null() {
            return false;
        }
        if fg == target_raw || (bar_hwnd != 0 && fg.0 as isize == bar_hwnd) {
            return true;
        }
        let mut fg_pid = 0u32;
        let mut target_pid = 0u32;
        GetWindowThreadProcessId(fg, Some(&mut fg_pid));
        GetWindowThreadProcessId(target_raw, Some(&mut target_pid));
        // Binding and adjusting settings leave the workbench in front. Treat
        // it as part of the same workflow so the controls don't vanish at bind.
        fg_pid != 0 && (fg_pid == target_pid || fg_pid == std::process::id())
    }
}

fn color([r, g, b]: Rgb) -> COLORREF {
    COLORREF(u32::from_le_bytes([r, g, b, 0]))
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum FloatingBarAction {
    ToggleCapture,
    ManualSnapshot,
    SelectRoi,
    OpenGallery,
    BindWindow,
}

type ActionCallback = Rc<RefCell<Box<dyn FnMut(FloatingBarAction)>>>;

struct FloatingBarState {
    hwnd: HWND,
    dpi: u32,
    language: Language,
    status: CaptureStatus,
    slide_count: usize,
    recording: crate::AudioMode,
    target_hwnd: Option<isize>,
    target_pid: u32,
    target_rect: Option<[i32; 4]>,
    target_is_foreground: bool,
    target_is_minimized: bool,
    temporarily_hidden: bool,
    background_hidden: bool,
    style: FloatingBarSettings,
    auto_hide_in_background: bool,
    in_reposition: Cell<bool>,
    hovered_button: Option<FloatingBarAction>,
    pressed_button: Option<FloatingBarAction>,
    tracking_mouse: bool,
    dragging: bool,
    drag_start_cursor: (i32, i32),
    drag_start_origin: (i32, i32),
    /// User-dragged offset relative to target window top-left, stored in 96-DPI logical pixels.
    user_offset_logical: Option<(i32, i32)>,
    font: OwnedGdiObject,
    on_action: ActionCallback,
}

impl FloatingBarState {
    fn layout(&self) -> BarLayout {
        BarLayout::new(self.style.compact)
    }

    fn hit_test(&self, client_x: i32, client_y: i32) -> Option<FloatingBarAction> {
        let mut rc = RECT::default();
        // SAFETY: `self.hwnd` is a valid window owned by this state.
        unsafe {
            if GetClientRect(self.hwnd, &mut rc).is_err() {
                return None;
            }
        }
        self.layout()
            .slots(rc.right - rc.left, rc.bottom - rc.top, self.dpi)
            .find(|(_, [l, t, r, b])| {
                client_x >= *l && client_x < *r && client_y >= *t && client_y < *b
            })
            .map(|(action, _)| action)
    }

    fn status_badge(&self, colors: &BarColors) -> (String, COLORREF) {
        let label = match (self.language, self.recording) {
            (_, crate::AudioMode::Off) => floating_bar_status_short(self.language, &self.status),
            (Language::ZhCn, crate::AudioMode::System) => "录音中",
            (Language::ZhCn, crate::AudioMode::SystemAndMic) => "混录中",
            (Language::EnUs, crate::AudioMode::System) => "REC",
            (Language::EnUs, crate::AudioMode::SystemAndMic) => "REC+Mic",
        };
        let text = match (self.style.compact, self.language) {
            (true, _) => label.to_owned(),
            (_, Language::ZhCn) => format!("{label} · {}页", self.slide_count),
            (_, Language::EnUs) => format!("{label} · {}", self.slide_count),
        };
        let dot = match &self.status {
            CaptureStatus::Idle => color(colors.grip),
            CaptureStatus::SelectingTarget => COLORREF(0x00EB_6325),
            CaptureStatus::AwaitingFirstConfirm(_) => COLORREF(0x0006_77D9),
            CaptureStatus::Capturing => color(colors.live),
            CaptureStatus::PausedByUser | CaptureStatus::PausedMinimized => COLORREF(0x0006_77D9),
            CaptureStatus::DynamicVideo => COLORREF(0x00E9_A50E),
            CaptureStatus::ProtectedBlack => COLORREF(0x0026_26DC),
            CaptureStatus::Reconnecting => COLORREF(0x0006_77D9),
            CaptureStatus::Error(_) => COLORREF(0x0026_26DC),
        };
        (
            text,
            if self.recording == crate::AudioMode::Off {
                dot
            } else {
                color(colors.recording)
            },
        )
    }
}

/// Non-activating, topmost floating control bar docked to the target window.
pub struct FloatingBar {
    hwnd: HWND,
    state: Rc<RefCell<FloatingBarState>>,
}

impl FloatingBar {
    pub fn new<F>(auto_hide_in_background: bool, on_action: F) -> Result<Self>
    where
        F: FnMut(FloatingBarAction) + 'static,
    {
        register_floating_bar_class()?;

        let initial_dpi = 96u32;
        let (width, height) = BarLayout::new(false).size;
        let state = Rc::new(RefCell::new(FloatingBarState {
            hwnd: HWND::default(),
            dpi: initial_dpi,
            language: Language::default(),
            status: CaptureStatus::Idle,
            slide_count: 0,
            recording: crate::AudioMode::Off,
            target_hwnd: None,
            target_pid: 0,
            target_rect: None,
            target_is_foreground: true,
            target_is_minimized: false,
            temporarily_hidden: false,
            background_hidden: false,
            style: FloatingBarSettings::default(),
            auto_hide_in_background,
            in_reposition: Cell::new(false),
            hovered_button: None,
            pressed_button: None,
            tracking_mouse: false,
            dragging: false,
            drag_start_cursor: (0, 0),
            drag_start_origin: (0, 0),
            user_offset_logical: None,
            font: create_ui_font(initial_dpi, 12, false),
            on_action: Rc::new(RefCell::new(Box::new(on_action))),
        }));

        let class_name = utf16_null(FLOATING_BAR_CLASS);
        let title = utf16_null("MeetingCapture Controls");
        let hinstance = get_module_instance();
        let mut create_params = WndCreateParams::new(&state);

        // SAFETY: Creates a WS_POPUP | WS_EX_TOOLWINDOW | WS_EX_NOACTIVATE | WS_EX_TOPMOST
        // window with no parent (`None`) and never uses `SetParent`.
        let hwnd = unsafe {
            CreateWindowExW(
                WS_EX_TOOLWINDOW | WS_EX_NOACTIVATE | WS_EX_TOPMOST | WS_EX_LAYERED,
                PCWSTR(class_name.as_ptr()),
                PCWSTR(title.as_ptr()),
                WS_POPUP,
                0,
                0,
                scale_for_dpi(width, initial_dpi),
                scale_for_dpi(height, initial_dpi),
                None,
                None,
                Some(hinstance),
                Some(create_params.as_lparam()),
            )
            .map_err(|e| MeetingCaptureError::Win32(format!("CreateWindowExW FloatingBar: {e}")))?
        };

        {
            let mut st = state.borrow_mut();
            st.hwnd = hwnd;
            let actual_dpi = get_window_dpi(hwnd);
            if actual_dpi != st.dpi {
                st.dpi = actual_dpi;
                st.font = create_ui_font(actual_dpi, 12, false);
            }
        }

        let bar = Self { hwnd, state };
        bar.set_alpha(FloatingBarSettings::default().alpha())?;
        Ok(bar)
    }

    pub fn hwnd(&self) -> isize {
        self.hwnd.0 as isize
    }

    pub fn is_visible(&self) -> bool {
        // SAFETY: Checks visibility of our owned HWND.
        unsafe { IsWindow(Some(self.hwnd)).as_bool() && IsWindowVisible(self.hwnd).as_bool() }
    }

    pub fn set_status(&self, status: CaptureStatus) {
        {
            let mut st = self.state.borrow_mut();
            st.status = status;
        }
        self.invalidate();
    }

    pub fn set_language(&self, language: Language) {
        {
            let mut st = self.state.borrow_mut();
            st.language = language;
        }
        self.invalidate();
    }

    pub fn set_recording(&self, mode: crate::AudioMode) {
        self.state.borrow_mut().recording = mode;
        self.invalidate();
    }

    pub fn set_slide_count(&self, count: usize) {
        {
            let mut st = self.state.borrow_mut();
            st.slide_count = count;
        }
        self.invalidate();
    }

    fn set_alpha(&self, alpha: u8) -> Result<()> {
        // SAFETY: The owned popup was created with WS_EX_LAYERED. Alpha is
        // always non-zero, so the bar cannot become an invisible click target.
        unsafe { SetLayeredWindowAttributes(self.hwnd, COLORREF(0), alpha, LWA_ALPHA) }
            .map_err(|e| MeetingCaptureError::Win32(format!("Floating bar opacity: {e}")))?;
        Ok(())
    }

    /// Only affects this popup. A window-targeted capture of the meeting
    /// already excludes other top-level windows. Remote desktop clients need
    /// the popup included in the desktop composition.
    fn apply_screen_share_visibility(&self) {
        let visible = self.state.borrow().style.visible_in_screen_share;
        let affinity = if visible {
            WDA_NONE
        } else {
            WDA_EXCLUDEFROMCAPTURE
        };
        // SAFETY: This is our own top-level HWND, on the UI thread.
        if let Err(error) = unsafe { SetWindowDisplayAffinity(self.hwnd, affinity) } {
            tracing::warn!(%error, visible, "Could not change floating bar screen sharing");
        }
    }

    pub fn apply_settings(&self, style: FloatingBarSettings, auto_hide: bool) {
        let old = self.state.borrow().style;
        if old == style && self.state.borrow().auto_hide_in_background == auto_hide {
            return;
        }
        if old.alpha() != style.alpha()
            && let Err(err) = self.set_alpha(style.alpha())
        {
            tracing::warn!(error=%err, "Could not update floating bar opacity");
        }
        {
            let mut st = self.state.borrow_mut();
            st.style = style;
            st.auto_hide_in_background = auto_hide;
            st.hovered_button = None;
            st.pressed_button = None;
        }
        // Changing opacity can recreate a layered window's surface. Apply
        // the affinity after updating alpha even when visibility did not change.
        if old.visible_in_screen_share != style.visible_in_screen_share
            || old.alpha() != style.alpha()
        {
            self.apply_screen_share_visibility();
        }
        if self.state.borrow().target_hwnd.is_some() && style.enabled {
            self.refresh_from_target_hwnd();
        }
        self.sync_visibility_and_position();
        self.invalidate();
    }

    pub fn set_auto_hide_in_background(&self, enabled: bool) {
        let style = self.state.borrow().style;
        self.apply_settings(style, enabled);
    }

    pub(super) fn set_background_hidden(&self, hidden: bool) {
        if self.state.borrow().background_hidden == hidden {
            return;
        }
        self.state.borrow_mut().background_hidden = hidden;
        if !hidden {
            self.refresh_from_target_hwnd();
        }
        self.sync_visibility_and_position();
    }

    pub fn set_temporarily_hidden(&self, hidden: bool) {
        let changed = {
            let mut st = self.state.borrow_mut();
            if st.temporarily_hidden != hidden {
                st.temporarily_hidden = hidden;
                true
            } else {
                false
            }
        };
        if changed {
            self.sync_visibility_and_position();
        }
    }

    pub fn set_target_window(&self, target_hwnd: Option<isize>, initial_rect: Option<[i32; 4]>) {
        {
            let mut st = self.state.borrow_mut();
            if st.target_hwnd != target_hwnd {
                st.user_offset_logical = None;
                st.dragging = false;
            }
            if target_hwnd.is_none() {
                st.background_hidden = false;
            }
            st.target_hwnd = target_hwnd;
            st.target_pid = 0;
            st.target_rect = initial_rect;
            if let Some(raw) = target_hwnd {
                let raw_hwnd = HWND(raw as *mut c_void);
                let live =
                    unsafe { GetWindowThreadProcessId(raw_hwnd, Some(&mut st.target_pid)) != 0 };
                if !live {
                    st.target_hwnd = None;
                    st.target_rect = None;
                    st.target_is_minimized = false;
                    st.target_is_foreground = false;
                } else {
                    let is_min = unsafe { IsIconic(raw_hwnd).as_bool() };
                    st.target_is_minimized = is_min;
                    st.target_is_foreground = !is_min;
                    if !is_min {
                        let dpi = get_monitor_dpi_for_window(raw_hwnd);
                        if dpi > 0 && st.dpi != dpi {
                            st.dpi = dpi;
                            st.font = create_ui_font(dpi, 12, false);
                        }
                    }
                }
            } else {
                st.target_is_minimized = false;
                st.target_is_foreground = false;
            }
        }
        self.sync_visibility_and_position();
    }

    pub fn on_target_moved(
        &self,
        rect: [i32; 4],
        dpi: u32,
        is_foreground: bool,
        is_minimized: bool,
    ) {
        {
            let mut st = self.state.borrow_mut();
            if st.target_hwnd.is_none() && st.target_rect.is_none() {
                return;
            }
            if st.background_hidden
                && is_foreground
                && st.target_hwnd == Some(unsafe { GetForegroundWindow() }.0 as isize)
            {
                st.background_hidden = false;
            }
            if st.target_rect == Some(rect)
                && st.dpi == dpi
                && st.target_is_foreground == is_foreground
                && st.target_is_minimized == is_minimized
                && self.is_visible()
                    == (st.style.enabled
                        && !is_minimized
                        && !st.background_hidden
                        && !st.temporarily_hidden
                        && (!st.auto_hide_in_background || is_foreground))
            {
                return;
            }
            st.target_rect = Some(rect);
            if dpi > 0 && st.dpi != dpi {
                st.dpi = dpi;
                st.font = create_ui_font(dpi, 12, false);
            }
            st.target_is_foreground = is_foreground;
            st.target_is_minimized = is_minimized;
        }
        self.sync_visibility_and_position();
    }

    pub fn refresh_from_target_hwnd(&self) {
        let Some(raw) = self.state.borrow().target_hwnd else {
            return;
        };
        if !self.state.borrow().style.enabled {
            return;
        }
        let target = HWND(raw as *mut c_void);
        let mut pid = 0;
        // Window handles are recycled. Never reattach after a missed destroy
        // event to an unrelated process that happens to use the same handle.
        unsafe {
            GetWindowThreadProcessId(target, Some(&mut pid));
        }
        if pid == 0 || pid != self.state.borrow().target_pid {
            self.set_target_window(None, None);
            return;
        }
        // SAFETY: Query the current target only. A missed WinEvent must not
        // leave a visible bar over a minimized or closed window.
        let visible = unsafe {
            IsWindow(Some(target)).as_bool()
                && IsWindowVisible(target).as_bool()
                && !IsIconic(target).as_bool()
        };
        if !visible {
            self.state.borrow_mut().target_is_minimized = true;
            if self.is_visible() {
                self.hide();
            }
            return;
        }
        let fg = bar_foreground(target, self.hwnd());
        let rect = get_extended_frame_bounds(target).or(self.state.borrow().target_rect);
        if let Some(rect) = rect {
            let dpi = get_monitor_dpi_for_window(target);
            self.on_target_moved(rect, dpi, fg, false);
        }
    }

    pub fn show_no_activate(&self) {
        if self.state.borrow().style.enabled && !self.hwnd.0.is_null() {
            // SAFETY: `SW_SHOWNOACTIVATE` displays the bar without stealing focus.
            unsafe {
                let _ = ShowWindow(self.hwnd, SW_SHOWNOACTIVATE);
            }
            self.apply_screen_share_visibility();
        }
    }

    pub fn hide(&self) {
        if !self.hwnd.0.is_null() {
            // SAFETY: Hides our owned floating bar window.
            unsafe {
                let _ = ShowWindow(self.hwnd, SW_HIDE);
            }
        }
    }

    pub fn button_center_client(&self, action: FloatingBarAction) -> Option<(i32, i32)> {
        let mut rc = RECT::default();
        unsafe {
            if GetClientRect(self.hwnd, &mut rc).is_err() {
                return None;
            }
        }
        let st = self.state.borrow();
        st.layout()
            .slots(rc.right - rc.left, rc.bottom - rc.top, st.dpi)
            .find(|(a, _)| *a == action)
            .map(|(_, [l, t, r, b])| ((l + r) / 2, (t + b) / 2))
    }

    fn invalidate(&self) {
        if !self.hwnd.0.is_null() {
            // SAFETY: Requests repaint of the bar's client area.
            unsafe {
                let _ = InvalidateRect(Some(self.hwnd), None, false);
            }
        }
    }

    fn sync_visibility_and_position(&self) {
        let (
            has_target,
            bar_size,
            target_hwnd_raw,
            target_rect,
            auto_hide,
            is_fg,
            is_min,
            temp_hidden,
            bar_dpi,
            dragging,
            user_offset_logical,
        ) = {
            let st = self.state.borrow();
            (
                st.style.enabled && (st.target_hwnd.is_some() || st.target_rect.is_some()),
                st.layout().size,
                st.target_hwnd,
                st.target_rect,
                st.auto_hide_in_background,
                st.target_is_foreground,
                st.target_is_minimized,
                st.background_hidden || st.temporarily_hidden,
                st.dpi,
                st.dragging,
                st.user_offset_logical,
            )
        };

        if !has_target || is_min || temp_hidden || (auto_hide && !is_fg) {
            if dragging {
                self.state.borrow_mut().dragging = false;
                // SAFETY: A drag on this window acquired mouse capture.
                unsafe {
                    let _ = ReleaseCapture();
                }
            }
            if self.is_visible() {
                self.hide();
            }
            return;
        }
        if dragging {
            return;
        }

        if let Some(raw) = target_hwnd_raw {
            let raw_hwnd = HWND(raw as *mut c_void);
            if !unsafe { IsWindow(Some(raw_hwnd)).as_bool() && IsWindowVisible(raw_hwnd).as_bool() }
                || unsafe { IsIconic(raw_hwnd).as_bool() }
            {
                self.hide();
                return;
            }
        }

        let target_hwnd = target_hwnd_raw
            .map(|h| HWND(h as *mut c_void))
            .unwrap_or(self.hwnd);

        let effective_rect = target_rect
            .or_else(|| get_extended_frame_bounds(target_hwnd))
            .unwrap_or([100, 100, 900, 700]);

        let work_area = get_monitor_work_area(target_hwnd);
        let desired = compute_bar_rect_with_offset(
            effective_rect,
            work_area,
            bar_size,
            bar_dpi,
            user_offset_logical,
        );

        let was_visible = unsafe { IsWindowVisible(self.hwnd).as_bool() };
        let mut cur_rc = RECT::default();
        let has_cur_rc = unsafe { GetWindowRect(self.hwnd, &mut cur_rc).is_ok() };
        let size_changed = !has_cur_rc
            || cur_rc.right - cur_rc.left != desired[2] - desired[0]
            || cur_rc.bottom - cur_rc.top != desired[3] - desired[1];
        let geometry_changed =
            size_changed || cur_rc.left != desired[0] || cur_rc.top != desired[1];

        let should_move = if !geometry_changed && was_visible {
            false
        } else {
            let st = self.state.borrow();
            if st.in_reposition.get() {
                false
            } else {
                st.in_reposition.set(true);
                true
            }
        };

        if should_move {
            let w = (desired[2] - desired[0]).max(1);
            let h = (desired[3] - desired[1]).max(1);
            // Pure translations reuse the existing layered surface and z-order.
            let mut flags = SWP_NOACTIVATE;
            if !size_changed {
                flags |= SWP_NOSIZE;
            }
            if was_visible {
                flags |= SWP_NOZORDER;
            }
            unsafe {
                let _ = SetWindowPos(
                    self.hwnd,
                    (!was_visible).then_some(HWND_TOPMOST),
                    desired[0],
                    desired[1],
                    w,
                    h,
                    flags,
                );
            }
            // If moving to a monitor with a different DPI triggered WM_DPICHANGED while
            // `in_reposition` was set, re-sync bar dimensions once to match the actual DPI.
            let post_dpi = self.state.borrow().dpi;
            if post_dpi > 0 && post_dpi != bar_dpi {
                let desired2 = compute_bar_rect_with_offset(
                    effective_rect,
                    work_area,
                    bar_size,
                    post_dpi,
                    user_offset_logical,
                );
                let w2 = (desired2[2] - desired2[0]).max(1);
                let h2 = (desired2[3] - desired2[1]).max(1);
                unsafe {
                    let _ = SetWindowPos(
                        self.hwnd,
                        None,
                        desired2[0],
                        desired2[1],
                        w2,
                        h2,
                        SWP_NOACTIVATE | SWP_NOZORDER,
                    );
                }
            }
            self.state.borrow().in_reposition.set(false);
        }

        if !was_visible {
            self.show_no_activate();
            self.invalidate();
        } else if size_changed {
            self.invalidate();
        }
    }
}

impl Drop for FloatingBar {
    fn drop(&mut self) {
        if !self.hwnd.0.is_null() {
            // SAFETY: Destroys our owned window if it still exists.
            unsafe {
                if IsWindow(Some(self.hwnd)).as_bool() {
                    let _ = DestroyWindow(self.hwnd);
                }
            }
            self.hwnd = HWND::default();
        }
    }
}

fn compute_bar_rect_with_offset(
    target_rect: [i32; 4],
    work_area: [i32; 4],
    bar_size: (i32, i32),
    dpi: u32,
    user_offset_logical: Option<(i32, i32)>,
) -> [i32; 4] {
    if let Some((dx_log, dy_log)) = user_offset_logical {
        let bar_w = scale_for_dpi(bar_size.0, dpi).max(1);
        let bar_h = scale_for_dpi(bar_size.1, dpi).max(1);
        let raw_x = target_rect[0].saturating_add(scale_for_dpi(dx_log, dpi));
        let raw_y = target_rect[1].saturating_add(scale_for_dpi(dy_log, dpi));
        let clamp_work = get_monitor_work_area_for_point(
            raw_x.saturating_add(bar_w / 2),
            raw_y.saturating_add(bar_h / 2),
        );
        let avail_w = (clamp_work[2].saturating_sub(clamp_work[0])).max(1);
        let avail_h = (clamp_work[3].saturating_sub(clamp_work[1])).max(1);
        let final_w = bar_w.min(avail_w);
        let final_h = bar_h.min(avail_h);
        let max_x = clamp_work[2].saturating_sub(final_w).max(clamp_work[0]);
        let max_y = clamp_work[3].saturating_sub(final_h).max(clamp_work[1]);
        let x = raw_x.clamp(clamp_work[0], max_x);
        let y = raw_y.clamp(clamp_work[1], max_y);
        return [x, y, x.saturating_add(final_w), y.saturating_add(final_h)];
    }

    // Dock outside the frame when there is room. That keeps the desktop
    // fallback usable with a bar that remote viewers can see. Maximized
    // targets retain the existing caption-safe placement.
    let mut rect = compute_floating_bar_rect(target_rect, work_area, bar_size, dpi);
    let gap = scale_for_dpi(6, dpi);
    let height = rect[3] - rect[1];
    let above = target_rect[1].saturating_sub(gap).saturating_sub(height);
    let below = target_rect[3].saturating_add(gap);
    if let Some(y) = [above, below]
        .into_iter()
        .find(|y| *y >= work_area[1] && y.saturating_add(height) <= work_area[3])
    {
        rect[1] = y;
        rect[3] = y + height;
    }
    rect
}

const FLOATING_BAR_CLASS: &str = "MeetingCaptureFloatingBarClass";
static FLOATING_BAR_CLASS_REG: OnceLock<std::result::Result<(), String>> = OnceLock::new();

fn register_floating_bar_class() -> Result<()> {
    let res = FLOATING_BAR_CLASS_REG.get_or_init(|| {
        let class_name = utf16_null(FLOATING_BAR_CLASS);
        let hinstance = get_module_instance();
        // SAFETY: Registers the FloatingBar window class once per process.
        unsafe {
            let cursor = LoadCursorW(None, IDC_ARROW).unwrap_or_default();
            let (hicon, hicon_sm) = load_app_icons(hinstance);
            let wc = WNDCLASSEXW {
                cbSize: std::mem::size_of::<WNDCLASSEXW>() as u32,
                style: CS_HREDRAW | CS_VREDRAW | CS_DBLCLKS,
                lpfnWndProc: Some(floating_bar_wnd_proc),
                hInstance: hinstance,
                hIcon: hicon,
                hIconSm: hicon_sm,
                hCursor: cursor,
                lpszClassName: PCWSTR(class_name.as_ptr()),
                ..Default::default()
            };
            if RegisterClassExW(&wc) == 0 {
                return Err("RegisterClassExW(FloatingBar) failed".to_string());
            }
        }
        Ok(())
    });

    match res {
        Ok(()) => Ok(()),
        Err(msg) => Err(MeetingCaptureError::Win32(msg.clone())),
    }
}

unsafe extern "system" fn floating_bar_wnd_proc(
    hwnd: HWND,
    msg: u32,
    wparam: WPARAM,
    lparam: LPARAM,
) -> LRESULT {
    let res = std::panic::catch_unwind(|| unsafe {
        if msg == WM_NCCREATE {
            wnd_nccreate_install_rc::<RefCell<FloatingBarState>>(hwnd, lparam);
            return DefWindowProcW(hwnd, msg, wparam, lparam);
        }

        let Some(state_rc) = wnd_pin_rc::<RefCell<FloatingBarState>>(hwnd) else {
            return DefWindowProcW(hwnd, msg, wparam, lparam);
        };
        let state_cell = state_rc.as_ref();

        match msg {
            WM_MOUSEACTIVATE => {
                // Never activate or steal focus from the meeting window.
                LRESULT(MA_NOACTIVATE as isize)
            }
            WM_SETCURSOR => {
                let hit_area = (lparam.0 & 0xFFFF) as u32;
                if hit_area == HTCLIENT {
                    let mut pt = POINT::default();
                    let over_button = if GetCursorPos(&mut pt).is_ok()
                        && ScreenToClient(hwnd, &mut pt).as_bool()
                    {
                        let st = state_cell.borrow();
                        !st.dragging && st.hit_test(pt.x, pt.y).is_some()
                    } else {
                        false
                    };
                    let cursor_id = if over_button { IDC_HAND } else { IDC_SIZEALL };
                    if let Ok(cur) = LoadCursorW(None, cursor_id) {
                        SetCursor(Some(cur));
                        return LRESULT(1);
                    }
                }
                DefWindowProcW(hwnd, msg, wparam, lparam)
            }
            WM_ERASEBKGND => LRESULT(1),
            WM_PAINT => {
                paint_floating_bar(hwnd, state_cell);
                LRESULT(0)
            }
            WM_MOUSEMOVE => {
                let x = (lparam.0 & 0xFFFF) as i16 as i32;
                let y = ((lparam.0 >> 16) & 0xFFFF) as i16 as i32;
                let drag_info = {
                    let st = state_cell.borrow();
                    if st.dragging {
                        Some((
                            st.drag_start_cursor,
                            st.drag_start_origin,
                            st.target_hwnd,
                            st.target_rect,
                            st.dpi,
                        ))
                    } else {
                        None
                    }
                };
                if let Some((start_cur, start_orig, target_hwnd_raw, target_rect, dpi)) = drag_info
                {
                    let mut pt = POINT::default();
                    let mut wr = RECT::default();
                    if GetCursorPos(&mut pt).is_ok() && GetWindowRect(hwnd, &mut wr).is_ok() {
                        let win_w = (wr.right - wr.left).max(1);
                        let win_h = (wr.bottom - wr.top).max(1);
                        let raw_x = start_orig
                            .0
                            .saturating_add(pt.x.saturating_sub(start_cur.0));
                        let raw_y = start_orig
                            .1
                            .saturating_add(pt.y.saturating_sub(start_cur.1));
                        let work = get_monitor_work_area_for_point(pt.x, pt.y);
                        let max_x = work[2].saturating_sub(win_w).max(work[0]);
                        let max_y = work[3].saturating_sub(win_h).max(work[1]);
                        let clamped_x = raw_x.clamp(work[0], max_x);
                        let clamped_y = raw_y.clamp(work[1], max_y);

                        let _ = SetWindowPos(
                            hwnd,
                            None,
                            clamped_x,
                            clamped_y,
                            0,
                            0,
                            SWP_NOACTIVATE | SWP_NOZORDER | SWP_NOSIZE,
                        );

                        let effective_target = target_hwnd_raw
                            .and_then(|h| get_extended_frame_bounds(HWND(h as *mut c_void)))
                            .or(target_rect);
                        if let Some(tr) = effective_target {
                            let eff_dpi = dpi.max(96) as f64;
                            let dx_log = ((clamped_x.saturating_sub(tr[0]) as f64) * 96.0 / eff_dpi)
                                .round() as i32;
                            let dy_log = ((clamped_y.saturating_sub(tr[1]) as f64) * 96.0 / eff_dpi)
                                .round() as i32;
                            state_cell.borrow_mut().user_offset_logical = Some((dx_log, dy_log));
                        }
                    }
                    return LRESULT(0);
                }

                let changed = {
                    let mut st = state_cell.borrow_mut();
                    if !st.tracking_mouse {
                        let mut tme = TRACKMOUSEEVENT {
                            cbSize: std::mem::size_of::<TRACKMOUSEEVENT>() as u32,
                            dwFlags: TME_LEAVE,
                            hwndTrack: hwnd,
                            dwHoverTime: 0,
                        };
                        let _ = TrackMouseEvent(&mut tme);
                        st.tracking_mouse = true;
                    }
                    let hit = st.hit_test(x, y);
                    if st.hovered_button != hit {
                        st.hovered_button = hit;
                        true
                    } else {
                        false
                    }
                };
                if changed {
                    let _ = InvalidateRect(Some(hwnd), None, false);
                }
                LRESULT(0)
            }
            WM_MOUSELEAVE => {
                let changed = {
                    let mut st = state_cell.borrow_mut();
                    st.tracking_mouse = false;
                    let had = st.hovered_button.is_some() || st.pressed_button.is_some();
                    st.hovered_button = None;
                    st.pressed_button = None;
                    had
                };
                if changed {
                    let _ = InvalidateRect(Some(hwnd), None, false);
                }
                LRESULT(0)
            }
            WM_LBUTTONDOWN => {
                let x = (lparam.0 & 0xFFFF) as i16 as i32;
                let y = ((lparam.0 >> 16) & 0xFFFF) as i16 as i32;
                let hit = {
                    let mut st = state_cell.borrow_mut();
                    let h = st.hit_test(x, y);
                    st.pressed_button = h;
                    h
                };
                if hit.is_some() {
                    let _ = InvalidateRect(Some(hwnd), None, false);
                } else {
                    let mut pt = POINT::default();
                    let mut wr = RECT::default();
                    if GetCursorPos(&mut pt).is_ok() && GetWindowRect(hwnd, &mut wr).is_ok() {
                        {
                            let mut st = state_cell.borrow_mut();
                            st.dragging = true;
                            st.drag_start_cursor = (pt.x, pt.y);
                            st.drag_start_origin = (wr.left, wr.top);
                        }
                        let _ = SetCapture(hwnd);
                        if let Ok(cur) = LoadCursorW(None, IDC_SIZEALL) {
                            SetCursor(Some(cur));
                        }
                    }
                }
                LRESULT(0)
            }
            WM_LBUTTONUP => {
                let was_dragging = {
                    let mut st = state_cell.borrow_mut();
                    let d = st.dragging;
                    st.dragging = false;
                    d
                };
                if was_dragging {
                    let _ = ReleaseCapture();
                    return LRESULT(0);
                }
                let x = (lparam.0 & 0xFFFF) as i16 as i32;
                let y = ((lparam.0 >> 16) & 0xFFFF) as i16 as i32;
                let (triggered, cb_rc) = {
                    let mut st = state_cell.borrow_mut();
                    let up_hit = st.hit_test(x, y);
                    let down_hit = st.pressed_button.take();
                    let triggered = match (down_hit, up_hit) {
                        (Some(a), Some(b)) if a == b => Some(a),
                        _ => None,
                    };
                    (triggered, Rc::clone(&st.on_action))
                };
                let _ = InvalidateRect(Some(hwnd), None, false);
                if let Some(action) = triggered {
                    (cb_rc.borrow_mut())(action);
                }
                LRESULT(0)
            }
            WM_LBUTTONDBLCLK => {
                let x = (lparam.0 & 0xFFFF) as i16 as i32;
                let y = ((lparam.0 >> 16) & 0xFFFF) as i16 as i32;
                let snap_target = {
                    let mut st = state_cell.borrow_mut();
                    if st.hit_test(x, y).is_none() && st.user_offset_logical.is_some() {
                        st.user_offset_logical = None;
                        st.dragging = false;
                        Some((st.target_hwnd, st.target_rect, st.dpi, st.layout().size))
                    } else {
                        None
                    }
                };
                if let Some((target_hwnd_raw, target_rect, dpi, size)) = snap_target {
                    let target_hwnd = target_hwnd_raw
                        .map(|h| HWND(h as *mut c_void))
                        .unwrap_or(hwnd);
                    let effective_rect = target_hwnd_raw
                        .and_then(|h| get_extended_frame_bounds(HWND(h as *mut c_void)))
                        .or(target_rect)
                        .unwrap_or([100, 100, 900, 700]);
                    let work = get_monitor_work_area(target_hwnd);
                    let desired =
                        compute_bar_rect_with_offset(effective_rect, work, size, dpi, None);
                    let _ = SetWindowPos(
                        hwnd,
                        None,
                        desired[0],
                        desired[1],
                        (desired[2] - desired[0]).max(1),
                        (desired[3] - desired[1]).max(1),
                        SWP_NOACTIVATE | SWP_NOZORDER,
                    );
                }
                LRESULT(0)
            }
            WM_CAPTURECHANGED => {
                let mut st = state_cell.borrow_mut();
                st.dragging = false;
                st.pressed_button = None;
                LRESULT(0)
            }
            WM_DPICHANGED => {
                let new_dpi = (wparam.0 & 0xFFFF) as u32;
                let suggested = if lparam.0 != 0 {
                    Some(&*(lparam.0 as *const RECT))
                } else {
                    None
                };
                let should_move = {
                    let mut st = state_cell.borrow_mut();
                    if new_dpi > 0 && st.dpi != new_dpi {
                        st.dpi = new_dpi;
                        st.font = create_ui_font(new_dpi, 12, false);
                    }
                    if st.in_reposition.get() || suggested.is_none() {
                        false
                    } else {
                        st.in_reposition.set(true);
                        true
                    }
                };
                if should_move && let Some(suggested) = suggested {
                    let size = state_cell.borrow().layout().size;
                    let w = scale_for_dpi(size.0, new_dpi.max(96)).max(1);
                    let h = scale_for_dpi(size.1, new_dpi.max(96)).max(1);
                    let _ = SetWindowPos(
                        hwnd,
                        None,
                        suggested.left,
                        suggested.top,
                        w,
                        h,
                        SWP_NOACTIVATE | SWP_NOZORDER,
                    );
                    state_cell.borrow().in_reposition.set(false);
                }
                let _ = InvalidateRect(Some(hwnd), None, false);
                LRESULT(0)
            }
            WM_NCDESTROY => {
                wnd_ncdestroy_reclaim_rc::<RefCell<FloatingBarState>>(hwnd);
                DefWindowProcW(hwnd, msg, wparam, lparam)
            }
            _ => DefWindowProcW(hwnd, msg, wparam, lparam),
        }
    });
    res.unwrap_or(LRESULT(0))
}

#[cfg(windows)]
unsafe fn paint_floating_bar(hwnd: HWND, state_cell: &RefCell<FloatingBarState>) {
    let mut ps = PAINTSTRUCT::default();
    let hdc = unsafe { BeginPaint(hwnd, &mut ps) };
    if hdc.is_invalid() {
        return;
    }
    struct EndPaintGuard(HWND, PAINTSTRUCT);
    impl Drop for EndPaintGuard {
        fn drop(&mut self) {
            unsafe {
                let _ = EndPaint(self.0, &self.1);
            }
        }
    }
    let _paint_guard = EndPaintGuard(hwnd, ps);

    let Ok(st) = state_cell.try_borrow() else {
        return;
    };

    let mut rc = RECT::default();
    unsafe {
        let _ = GetClientRect(hwnd, &mut rc);
    }
    draw_bar(hdc, &st, rc);
}

fn draw_bar(hdc: windows::Win32::Graphics::Gdi::HDC, st: &FloatingBarState, rc: RECT) {
    let width = rc.right - rc.left;
    let height = rc.bottom - rc.top;

    let dpi = st.dpi;
    let colors = BarColors::new(st.style);
    let (status_label, dot_color) = st.status_badge(&colors);
    let layout = st.layout();
    let slots = layout.slots(width, height, dpi);

    // SAFETY: The paint cycle owns the DC, or a test has selected an offscreen
    // bitmap into it. Each GDI object is restored before it is deleted.
    unsafe {
        let bg_brush = CreateSolidBrush(color(colors.background));
        let _ = FillRect(hdc, &rc, bg_brush);
        let _ = DeleteObject(bg_brush.into());

        // Outer border
        let border_pen = CreatePen(PS_SOLID, 1, color(colors.border));
        let old_pen = SelectObject(hdc, border_pen.into());
        let hollow_brush = CreateSolidBrush(color(colors.background));
        let old_brush = SelectObject(hdc, hollow_brush.into());
        let _ = RoundRect(hdc, 0, 0, width, height, 8, 8);
        SelectObject(hdc, old_brush);
        SelectObject(hdc, old_pen);
        let _ = DeleteObject(hollow_brush.into());
        let _ = DeleteObject(border_pen.into());

        let old_font = if st.font.is_valid() {
            Some(SelectObject(hdc, st.font.0))
        } else {
            None
        };
        let _ = SetBkMode(hdc, TRANSPARENT);

        // Subtle 2x3 drag grip on far-left to signal free dragging (double-click resets anchor)
        let grip_brush = CreateSolidBrush(color(colors.grip));
        let grip_pen = CreatePen(PS_SOLID, 1, color(colors.grip));
        let gp_old = SelectObject(hdc, grip_pen.into());
        let gb_old = SelectObject(hdc, grip_brush.into());
        let grip_r = scale_for_dpi(1, dpi).max(1);
        let grip_x0 = scale_for_dpi(8, dpi);
        let grip_dx = scale_for_dpi(4, dpi).max(2);
        let grip_dy = scale_for_dpi(4, dpi).max(2);
        let cy_mid = height / 2;
        for row in [-1, 0, 1] {
            for col in [0, 1] {
                let gx = grip_x0 + col * grip_dx;
                let gy = cy_mid + row * grip_dy;
                let _ = Ellipse(
                    hdc,
                    gx - grip_r,
                    gy - grip_r,
                    gx + grip_r + 1,
                    gy + grip_r + 1,
                );
            }
        }
        SelectObject(hdc, gb_old);
        SelectObject(hdc, gp_old);
        let _ = DeleteObject(grip_brush.into());
        let _ = DeleteObject(grip_pen.into());

        // Status indicator dot
        let dot_r = scale_for_dpi(4, dpi);
        let dot_cx = scale_for_dpi(24, dpi);
        let dot_cy = height / 2;
        let dot_brush = CreateSolidBrush(dot_color);
        let dot_pen = CreatePen(PS_SOLID, 1, dot_color);
        let p_old = SelectObject(hdc, dot_pen.into());
        let b_old = SelectObject(hdc, dot_brush.into());
        let _ = Ellipse(
            hdc,
            dot_cx - dot_r,
            dot_cy - dot_r,
            dot_cx + dot_r,
            dot_cy + dot_r,
        );
        SelectObject(hdc, b_old);
        SelectObject(hdc, p_old);
        let _ = DeleteObject(dot_brush.into());
        let _ = DeleteObject(dot_pen.into());

        // Status text
        let _ = SetTextColor(hdc, color(colors.text));
        let mut status_rc = RECT {
            left: scale_for_dpi(34, dpi),
            top: 0,
            right: scale_for_dpi(layout.status_width, dpi),
            bottom: height,
        };
        let mut status_wide: Vec<u16> = status_label.encode_utf16().collect();
        let _ = DrawTextW(
            hdc,
            &mut status_wide,
            &mut status_rc,
            windows::Win32::Graphics::Gdi::DT_LEFT
                | windows::Win32::Graphics::Gdi::DT_END_ELLIPSIS
                | windows::Win32::Graphics::Gdi::DT_VCENTER
                | windows::Win32::Graphics::Gdi::DT_SINGLELINE,
        );

        // Buttons
        for (action, [l, t, r, b]) in slots {
            let (fill, text) = if st.pressed_button == Some(action) {
                ([33, 94, 208], [255; 3])
            } else if st.hovered_button == Some(action) {
                (colors.hover, colors.hover_text)
            } else {
                (colors.button, colors.button_text)
            };
            let _ = SetTextColor(hdc, color(text));
            let btn_brush = CreateSolidBrush(color(fill));
            let btn_pen = CreatePen(PS_SOLID, 1, color(colors.border));
            let op = SelectObject(hdc, btn_pen.into());
            let ob = SelectObject(hdc, btn_brush.into());
            let _ = RoundRect(hdc, l, t, r, b, 5, 5);
            SelectObject(hdc, ob);
            SelectObject(hdc, op);
            let _ = DeleteObject(btn_brush.into());
            let _ = DeleteObject(btn_pen.into());

            let mut btn_rc = RECT {
                left: l,
                top: t,
                right: r,
                bottom: b,
            };
            let mut label_wide: Vec<u16> = button_label(st.language, &st.status, action)
                .encode_utf16()
                .collect();
            let _ = DrawTextW(
                hdc,
                &mut label_wide,
                &mut btn_rc,
                windows::Win32::Graphics::Gdi::DT_CENTER
                    | windows::Win32::Graphics::Gdi::DT_VCENTER
                    | windows::Win32::Graphics::Gdi::DT_SINGLELINE,
            );
        }

        if let Some(prev) = old_font {
            SelectObject(hdc, prev);
        }
    }
}

#[cfg(test)]
mod tests;
