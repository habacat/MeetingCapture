use crate::config::types::{Language, MeetingCaptureError, NormalizedRoi, PixelRect, Result};
use crate::i18n::tr;
use crate::ui::dpi::{get_extended_frame_bounds, get_window_dpi, scale_for_dpi};
use crate::ui::win32_util::{
    OwnedGdiObject, WndCreateParams, apply_exclude_from_capture, create_ui_font,
    get_module_instance, set_control_font, set_window_text, utf16_null, wnd_nccreate_install_rc,
    wnd_ncdestroy_reclaim_rc, wnd_pin_rc,
};
use std::cell::{Cell, RefCell};
use std::rc::Rc;
use std::sync::OnceLock;

#[cfg(windows)]
use core::ffi::c_void;
#[cfg(windows)]
use windows::Win32::Foundation::{COLORREF, HWND, LPARAM, LRESULT, RECT, WPARAM};
#[cfg(windows)]
use windows::Win32::Graphics::Gdi::{
    BeginPaint, CreatePen, CreateSolidBrush, DeleteObject, DrawTextW, EndPaint, FillRect,
    InvalidateRect, PAINTSTRUCT, PS_SOLID, Rectangle, SelectObject, SetBkMode, SetTextColor,
    TRANSPARENT,
};
#[cfg(windows)]
use windows::Win32::UI::Input::KeyboardAndMouse::{ReleaseCapture, SetCapture, VK_ESCAPE};
#[cfg(windows)]
use windows::Win32::UI::WindowsAndMessaging::{
    BS_PUSHBUTTON, CS_HREDRAW, CS_VREDRAW, CreateWindowExW, DefWindowProcW, DestroyWindow,
    GetClientRect, IDC_CROSS, IsIconic, IsWindow, LWA_ALPHA, LoadCursorW, RegisterClassExW,
    SW_HIDE, SW_SHOWNA, SWP_NOACTIVATE, SWP_NOZORDER, SetForegroundWindow,
    SetLayeredWindowAttributes, SetWindowPos, ShowWindow, WM_CANCELMODE, WM_CAPTURECHANGED,
    WM_CLOSE, WM_COMMAND, WM_DPICHANGED, WM_ERASEBKGND, WM_KEYDOWN, WM_LBUTTONDOWN, WM_LBUTTONUP,
    WM_MOUSEMOVE, WM_NCCREATE, WM_NCDESTROY, WM_PAINT, WM_RBUTTONDOWN, WM_SIZE, WNDCLASSEXW,
    WS_CHILD, WS_EX_LAYERED, WS_EX_TOOLWINDOW, WS_EX_TOPMOST, WS_POPUP, WS_VISIBLE,
};
#[cfg(windows)]
use windows::core::PCWSTR;

const IDC_BTN_RESET_AUTO: i32 = 3001;
const IDC_BTN_CANCEL_ROI: i32 = 3002;

#[derive(Debug, Clone, Copy, PartialEq)]
pub enum RoiOverlayEvent {
    Selected(NormalizedRoi),
    ResetToAuto,
    Cancelled,
}

type RoiCallback = Rc<RefCell<Box<dyn FnMut(RoiOverlayEvent)>>>;

struct RoiOverlayState {
    hwnd: HWND,
    dpi: u32,
    language: Language,
    font: OwnedGdiObject,
    reset_btn: HWND,
    cancel_btn: HWND,
    in_reposition: Cell<bool>,
    dragging: bool,
    start_pt: (i32, i32),
    current_pt: (i32, i32),
    current_roi: NormalizedRoi,
    on_event: RoiCallback,
}

impl RoiOverlayState {
    fn drag_rect(&self) -> Option<[i32; 4]> {
        if !self.dragging {
            return None;
        }
        let l = self.start_pt.0.min(self.current_pt.0);
        let t = self.start_pt.1.min(self.current_pt.1);
        let r = self.start_pt.0.max(self.current_pt.0);
        let b = self.start_pt.1.max(self.current_pt.1);
        if (r - l) >= 8 && (b - t) >= 8 {
            Some([l, t, r, b])
        } else {
            None
        }
    }

    fn layout_buttons(&self) {
        let mut rc = RECT::default();
        unsafe {
            if GetClientRect(self.hwnd, &mut rc).is_err() {
                return;
            }
        }
        let pad = scale_for_dpi(12, self.dpi);
        let btn_w = scale_for_dpi(120, self.dpi);
        let btn_h = scale_for_dpi(28, self.dpi);
        let gap = scale_for_dpi(8, self.dpi);
        let w = rc.right - rc.left;

        let cancel_x = (w - pad - btn_w).max(pad);
        let reset_x = (cancel_x - gap - btn_w).max(pad);

        unsafe {
            if !self.reset_btn.0.is_null() {
                let _ = windows::Win32::UI::WindowsAndMessaging::MoveWindow(
                    self.reset_btn,
                    reset_x,
                    pad,
                    btn_w,
                    btn_h,
                    true,
                );
            }
            if !self.cancel_btn.0.is_null() {
                let _ = windows::Win32::UI::WindowsAndMessaging::MoveWindow(
                    self.cancel_btn,
                    cancel_x,
                    pad,
                    btn_w,
                    btn_h,
                    true,
                );
            }
        }
    }
}

pub struct RoiOverlay {
    hwnd: HWND,
    state: Rc<RefCell<RoiOverlayState>>,
}

impl RoiOverlay {
    pub fn new<F>(on_event: F) -> Result<Self>
    where
        F: FnMut(RoiOverlayEvent) + 'static,
    {
        register_roi_overlay_class()?;

        let dpi = 96u32;
        let state = Rc::new(RefCell::new(RoiOverlayState {
            hwnd: HWND::default(),
            dpi,
            language: Language::default(),
            font: create_ui_font(dpi, 13, true),
            reset_btn: HWND::default(),
            cancel_btn: HWND::default(),
            in_reposition: Cell::new(false),
            dragging: false,
            start_pt: (0, 0),
            current_pt: (0, 0),
            current_roi: NormalizedRoi::full(),
            on_event: Rc::new(RefCell::new(Box::new(on_event))),
        }));

        let s = tr(Language::default());
        let class_name = utf16_null(ROI_OVERLAY_CLASS);
        let title = utf16_null(s.roi_overlay_title);
        let hinstance = get_module_instance();
        let mut create_params = WndCreateParams::new(&state);

        // SAFETY: Creates a layered topmost tool window without activating on creation.
        let hwnd = unsafe {
            CreateWindowExW(
                WS_EX_LAYERED | WS_EX_TOPMOST | WS_EX_TOOLWINDOW,
                PCWSTR(class_name.as_ptr()),
                PCWSTR(title.as_ptr()),
                WS_POPUP,
                100,
                100,
                800,
                600,
                None,
                None,
                Some(hinstance),
                Some(create_params.as_lparam()),
            )
            .map_err(|e| MeetingCaptureError::Win32(format!("CreateWindowExW RoiOverlay: {e}")))?
        };

        unsafe {
            let _ = SetLayeredWindowAttributes(hwnd, COLORREF(0), 140, LWA_ALPHA);
        }
        apply_exclude_from_capture(hwnd);

        let button_cls = utf16_null("BUTTON");
        let reset_txt = utf16_null(s.roi_overlay_reset);
        let cancel_txt = utf16_null(s.roi_overlay_cancel);
        let actual_dpi = get_window_dpi(hwnd);

        {
            let mut st = state.borrow_mut();
            st.hwnd = hwnd;
            st.dpi = actual_dpi;
            st.font = create_ui_font(actual_dpi, 13, true);

            unsafe {
                st.reset_btn = CreateWindowExW(
                    Default::default(),
                    PCWSTR(button_cls.as_ptr()),
                    PCWSTR(reset_txt.as_ptr()),
                    WS_CHILD
                        | WS_VISIBLE
                        | windows::Win32::UI::WindowsAndMessaging::WINDOW_STYLE(
                            BS_PUSHBUTTON as u32,
                        ),
                    0,
                    0,
                    120,
                    28,
                    Some(hwnd),
                    Some(windows::Win32::UI::WindowsAndMessaging::HMENU(
                        IDC_BTN_RESET_AUTO as isize as *mut c_void,
                    )),
                    Some(hinstance),
                    None,
                )
                .unwrap_or_default();

                st.cancel_btn = CreateWindowExW(
                    Default::default(),
                    PCWSTR(button_cls.as_ptr()),
                    PCWSTR(cancel_txt.as_ptr()),
                    WS_CHILD
                        | WS_VISIBLE
                        | windows::Win32::UI::WindowsAndMessaging::WINDOW_STYLE(
                            BS_PUSHBUTTON as u32,
                        ),
                    0,
                    0,
                    120,
                    28,
                    Some(hwnd),
                    Some(windows::Win32::UI::WindowsAndMessaging::HMENU(
                        IDC_BTN_CANCEL_ROI as isize as *mut c_void,
                    )),
                    Some(hinstance),
                    None,
                )
                .unwrap_or_default();
            }
            set_control_font(st.reset_btn, &st.font);
            set_control_font(st.cancel_btn, &st.font);
            st.layout_buttons();
        }

        Ok(Self { hwnd, state })
    }

    pub fn hwnd(&self) -> isize {
        self.hwnd.0 as isize
    }

    pub fn set_language(&self, language: Language) {
        let s = tr(language);
        let (reset_btn, cancel_btn) = {
            let mut st = self.state.borrow_mut();
            st.language = language;
            (st.reset_btn, st.cancel_btn)
        };
        set_window_text(self.hwnd, s.roi_overlay_title);
        set_window_text(reset_btn, s.roi_overlay_reset);
        set_window_text(cancel_btn, s.roi_overlay_cancel);
        unsafe {
            let _ = InvalidateRect(Some(self.hwnd), None, false);
        }
    }

    pub fn show_for_target(
        &self,
        target_hwnd: Option<isize>,
        fallback_rect: Option<[i32; 4]>,
        current_roi: NormalizedRoi,
    ) -> bool {
        if let Some(h) = target_hwnd {
            let raw = HWND(h as *mut c_void);
            let available = unsafe { IsWindow(Some(raw)).as_bool() && !IsIconic(raw).as_bool() };
            if !available {
                return false;
            }
        }

        let rect = target_hwnd
            .and_then(|h| get_extended_frame_bounds(HWND(h as *mut c_void)))
            .or(fallback_rect)
            .unwrap_or([100, 100, 1100, 700]);

        let w = (rect[2] - rect[0]).max(200);
        let h = (rect[3] - rect[1]).max(160);

        {
            let mut st = self.state.borrow_mut();
            st.dragging = false;
            st.current_roi = current_roi;
            st.in_reposition.set(true);
        }

        // SAFETY: Aligns overlay to target's exact extended frame bounds while guarding
        // `WM_DPICHANGED` from overriding those bounds with a DPI-scaled rect.
        unsafe {
            let _ = SetWindowPos(self.hwnd, None, rect[0], rect[1], w, h, SWP_NOACTIVATE);
            self.state.borrow().in_reposition.set(false);
            let new_dpi = get_window_dpi(self.hwnd);
            {
                let mut st = self.state.borrow_mut();
                if new_dpi > 0 && st.dpi != new_dpi {
                    st.dpi = new_dpi;
                    // Keep the old HFONT alive until both controls switch to the new font.
                    let _old_font =
                        std::mem::replace(&mut st.font, create_ui_font(new_dpi, 13, true));
                    set_control_font(st.reset_btn, &st.font);
                    set_control_font(st.cancel_btn, &st.font);
                }
            }
            self.state.borrow().layout_buttons();
            let _ = ShowWindow(self.hwnd, SW_SHOWNA);
            let _ = SetForegroundWindow(self.hwnd);
            let _ = InvalidateRect(Some(self.hwnd), None, false);
        }
        true
    }

    pub fn hide(&self) {
        if !self.hwnd.0.is_null() {
            unsafe {
                let _ = ShowWindow(self.hwnd, SW_HIDE);
            }
        }
    }
}

impl Drop for RoiOverlay {
    fn drop(&mut self) {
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

const ROI_OVERLAY_CLASS: &str = "MeetingCaptureRoiOverlayClass";
static ROI_CLASS_REG: OnceLock<std::result::Result<(), String>> = OnceLock::new();

fn register_roi_overlay_class() -> Result<()> {
    let res = ROI_CLASS_REG.get_or_init(|| {
        let class_name = utf16_null(ROI_OVERLAY_CLASS);
        let hinstance = get_module_instance();
        unsafe {
            let cursor = LoadCursorW(None, IDC_CROSS).unwrap_or_default();
            let wc = WNDCLASSEXW {
                cbSize: std::mem::size_of::<WNDCLASSEXW>() as u32,
                style: CS_HREDRAW | CS_VREDRAW,
                lpfnWndProc: Some(roi_overlay_wnd_proc),
                hInstance: hinstance,
                hCursor: cursor,
                lpszClassName: PCWSTR(class_name.as_ptr()),
                ..Default::default()
            };
            if RegisterClassExW(&wc) == 0 {
                return Err("RegisterClassExW(RoiOverlay) failed".to_string());
            }
        }
        Ok(())
    });

    match res {
        Ok(()) => Ok(()),
        Err(msg) => Err(MeetingCaptureError::Win32(msg.clone())),
    }
}

unsafe extern "system" fn roi_overlay_wnd_proc(
    hwnd: HWND,
    msg: u32,
    wparam: WPARAM,
    lparam: LPARAM,
) -> LRESULT {
    let res = std::panic::catch_unwind(|| unsafe {
        if msg == WM_NCCREATE {
            wnd_nccreate_install_rc::<RefCell<RoiOverlayState>>(hwnd, lparam);
            return DefWindowProcW(hwnd, msg, wparam, lparam);
        }

        let Some(state_rc) = wnd_pin_rc::<RefCell<RoiOverlayState>>(hwnd) else {
            return DefWindowProcW(hwnd, msg, wparam, lparam);
        };
        let state_cell = state_rc.as_ref();

        match msg {
            WM_ERASEBKGND => LRESULT(1),
            WM_SIZE => {
                if let Ok(st) = state_cell.try_borrow() {
                    st.layout_buttons();
                }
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
                        let _old_font =
                            std::mem::replace(&mut st.font, create_ui_font(new_dpi, 13, true));
                        set_control_font(st.reset_btn, &st.font);
                        set_control_font(st.cancel_btn, &st.font);
                    }
                    !st.in_reposition.get() && suggested.is_some()
                };
                if should_move && let Some(suggested) = suggested {
                    let _ = SetWindowPos(
                        hwnd,
                        None,
                        suggested.left,
                        suggested.top,
                        (suggested.right - suggested.left).max(200),
                        (suggested.bottom - suggested.top).max(160),
                        SWP_NOACTIVATE | SWP_NOZORDER,
                    );
                }
                if let Ok(st) = state_cell.try_borrow() {
                    st.layout_buttons();
                }
                let _ = InvalidateRect(Some(hwnd), None, false);
                LRESULT(0)
            }
            WM_CANCELMODE | WM_CAPTURECHANGED => {
                let was_dragging = {
                    let mut st = state_cell.borrow_mut();
                    let d = st.dragging;
                    st.dragging = false;
                    d
                };
                if was_dragging {
                    let _ = InvalidateRect(Some(hwnd), None, false);
                }
                LRESULT(0)
            }
            WM_CLOSE => {
                let cb = Rc::clone(&state_cell.borrow().on_event);
                let _ = ShowWindow(hwnd, SW_HIDE);
                (cb.borrow_mut())(RoiOverlayEvent::Cancelled);
                LRESULT(0)
            }
            WM_COMMAND => {
                let ctrl_id = (wparam.0 & 0xFFFF) as i32;
                let cb = Rc::clone(&state_cell.borrow().on_event);
                match ctrl_id {
                    IDC_BTN_RESET_AUTO => {
                        let _ = ShowWindow(hwnd, SW_HIDE);
                        (cb.borrow_mut())(RoiOverlayEvent::ResetToAuto);
                    }
                    IDC_BTN_CANCEL_ROI => {
                        let _ = ShowWindow(hwnd, SW_HIDE);
                        (cb.borrow_mut())(RoiOverlayEvent::Cancelled);
                    }
                    _ => {}
                }
                LRESULT(0)
            }
            WM_LBUTTONDOWN => {
                let x = (lparam.0 & 0xFFFF) as i16 as i32;
                let y = ((lparam.0 >> 16) & 0xFFFF) as i16 as i32;
                {
                    let mut st = state_cell.borrow_mut();
                    st.dragging = true;
                    st.start_pt = (x, y);
                    st.current_pt = (x, y);
                }
                SetCapture(hwnd);
                let _ = InvalidateRect(Some(hwnd), None, false);
                LRESULT(0)
            }
            WM_MOUSEMOVE => {
                let x = (lparam.0 & 0xFFFF) as i16 as i32;
                let y = ((lparam.0 >> 16) & 0xFFFF) as i16 as i32;
                let is_dragging = {
                    let mut st = state_cell.borrow_mut();
                    if st.dragging {
                        st.current_pt = (x, y);
                        true
                    } else {
                        false
                    }
                };
                if is_dragging {
                    let _ = InvalidateRect(Some(hwnd), None, false);
                }
                LRESULT(0)
            }
            WM_LBUTTONUP => {
                let x = (lparam.0 & 0xFFFF) as i16 as i32;
                let y = ((lparam.0 >> 16) & 0xFFFF) as i16 as i32;
                let (drag_rect, cb) = {
                    let mut st = state_cell.borrow_mut();
                    if st.dragging {
                        st.current_pt = (x, y);
                    }
                    let rect = st.drag_rect();
                    st.dragging = false;
                    (rect, Rc::clone(&st.on_event))
                };
                let _ = ReleaseCapture();

                if let Some([l, t, r, b]) = drag_rect {
                    let mut rc = RECT::default();
                    let _ = GetClientRect(hwnd, &mut rc);
                    let cw_i = (rc.right - rc.left).max(1);
                    let ch_i = (rc.bottom - rc.top).max(1);
                    let x0 = l.clamp(0, cw_i);
                    let y0 = t.clamp(0, ch_i);
                    let x1 = r.clamp(0, cw_i);
                    let y1 = b.clamp(0, ch_i);
                    if (x1 - x0) >= 8 && (y1 - y0) >= 8 {
                        let px_rect = PixelRect {
                            x: x0 as u32,
                            y: y0 as u32,
                            width: (x1 - x0) as u32,
                            height: (y1 - y0) as u32,
                        };
                        if let Some(norm) =
                            NormalizedRoi::from_pixel_rect(px_rect, cw_i as u32, ch_i as u32)
                        {
                            let _ = ShowWindow(hwnd, SW_HIDE);
                            (cb.borrow_mut())(RoiOverlayEvent::Selected(norm));
                            return LRESULT(0);
                        }
                    }
                }
                let _ = InvalidateRect(Some(hwnd), None, false);
                LRESULT(0)
            }
            WM_RBUTTONDOWN => {
                {
                    let mut st = state_cell.borrow_mut();
                    st.dragging = false;
                }
                let _ = ReleaseCapture();
                let cb = Rc::clone(&state_cell.borrow().on_event);
                let _ = ShowWindow(hwnd, SW_HIDE);
                (cb.borrow_mut())(RoiOverlayEvent::Cancelled);
                LRESULT(0)
            }
            WM_KEYDOWN => {
                let vk = wparam.0 as u16;
                if vk == VK_ESCAPE.0 {
                    state_cell.borrow_mut().dragging = false;
                    let _ = ReleaseCapture();
                    let cb = Rc::clone(&state_cell.borrow().on_event);
                    let _ = ShowWindow(hwnd, SW_HIDE);
                    (cb.borrow_mut())(RoiOverlayEvent::Cancelled);
                } else if vk == b'R' as u16 {
                    state_cell.borrow_mut().dragging = false;
                    let _ = ReleaseCapture();
                    let cb = Rc::clone(&state_cell.borrow().on_event);
                    let _ = ShowWindow(hwnd, SW_HIDE);
                    (cb.borrow_mut())(RoiOverlayEvent::ResetToAuto);
                }
                LRESULT(0)
            }
            WM_PAINT => {
                paint_roi_overlay(hwnd, state_cell);
                LRESULT(0)
            }
            WM_NCDESTROY => {
                wnd_ncdestroy_reclaim_rc::<RefCell<RoiOverlayState>>(hwnd);
                DefWindowProcW(hwnd, msg, wparam, lparam)
            }
            _ => DefWindowProcW(hwnd, msg, wparam, lparam),
        }
    });
    res.unwrap_or(LRESULT(0))
}

#[cfg(windows)]
unsafe fn paint_roi_overlay(hwnd: HWND, state_cell: &RefCell<RoiOverlayState>) {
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
    let w = (rc.right - rc.left).max(1);
    let h = (rc.bottom - rc.top).max(1);

    let dpi = st.dpi;
    let drag_rect = st.drag_rect();
    let current_px = st.current_roi.to_pixel_rect(w as u32, h as u32);

    unsafe {
        let bg_brush = CreateSolidBrush(COLORREF(0x0018_1412));
        let _ = FillRect(hdc, &rc, bg_brush);
        let _ = DeleteObject(bg_brush.into());

        // Draw current active ROI outline in muted cyan
        let cur_pen = CreatePen(PS_SOLID, 2, COLORREF(0x00D4_B606));
        let null_brush = windows::Win32::Graphics::Gdi::GetStockObject(
            windows::Win32::Graphics::Gdi::NULL_BRUSH,
        );
        let old_pen = SelectObject(hdc, cur_pen.into());
        let old_brush = SelectObject(hdc, null_brush);
        let _ = Rectangle(
            hdc,
            current_px.x as i32,
            current_px.y as i32,
            (current_px.x + current_px.width) as i32,
            (current_px.y + current_px.height) as i32,
        );

        // Draw active drag selection in bright yellow
        if let Some([l, t, r, b]) = drag_rect {
            let drag_brush = CreateSolidBrush(COLORREF(0x0050_5020));
            let drag_rc = RECT {
                left: l,
                top: t,
                right: r,
                bottom: b,
            };
            let _ = FillRect(hdc, &drag_rc, drag_brush);
            let _ = DeleteObject(drag_brush.into());

            let drag_pen = CreatePen(PS_SOLID, 3, COLORREF(0x003B_EBFF));
            SelectObject(hdc, drag_pen.into());
            let _ = Rectangle(hdc, l, t, r, b);
            SelectObject(hdc, old_pen);
            let _ = DeleteObject(drag_pen.into());
        } else {
            SelectObject(hdc, old_pen);
        }

        SelectObject(hdc, old_brush);
        let _ = DeleteObject(cur_pen.into());

        let old_font = if st.font.is_valid() {
            Some(SelectObject(hdc, st.font.0))
        } else {
            None
        };
        let _ = SetBkMode(hdc, TRANSPARENT);
        let _ = SetTextColor(hdc, COLORREF(0x00FF_FFFF));

        let mut text_rc = RECT {
            left: scale_for_dpi(16, dpi),
            top: scale_for_dpi(14, dpi),
            right: (w - scale_for_dpi(280, dpi)).max(200),
            bottom: scale_for_dpi(48, dpi),
        };
        let mut msg: Vec<u16> = tr(st.language).roi_overlay_banner.encode_utf16().collect();
        let _ = DrawTextW(
            hdc,
            &mut msg,
            &mut text_rc,
            windows::Win32::Graphics::Gdi::DT_LEFT
                | windows::Win32::Graphics::Gdi::DT_VCENTER
                | windows::Win32::Graphics::Gdi::DT_SINGLELINE,
        );

        if let Some(prev) = old_font {
            SelectObject(hdc, prev);
        }
    }
}
