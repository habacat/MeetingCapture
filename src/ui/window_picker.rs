use crate::adapters::AdapterRegistry;
use crate::config::types::{BindingMode, MeetingCaptureError, Result, WindowIdentity};
use crate::ui::dpi::{get_window_dpi, scale_for_dpi};
use crate::ui::win32_util::{
    OwnedGdiObject, WndCreateParams, adjust_window_size_for_dpi, create_ui_font,
    ensure_common_controls_initialized, get_module_instance, get_window_text_nonblocking,
    load_app_icons, set_control_font, set_window_text, utf16_null, wnd_nccreate_install_rc,
    wnd_ncdestroy_reclaim_rc, wnd_pin_rc,
};
use crate::window::{Win32WindowEnumerator, WindowEnumerator};
use std::cell::RefCell;
use std::rc::Rc;
use std::sync::OnceLock;

#[cfg(windows)]
use core::ffi::c_void;
#[cfg(windows)]
use windows::Win32::Foundation::{HWND, LPARAM, LRESULT, POINT, RECT, WPARAM};
#[cfg(windows)]
use windows::Win32::Graphics::Gdi::{COLOR_WINDOW, HBRUSH};
#[cfg(windows)]
use windows::Win32::UI::Controls::{
    LVCF_FMT, LVCF_TEXT, LVCF_WIDTH, LVCFMT_LEFT, LVCOLUMNW, LVIF_TEXT, LVITEMW,
    LVM_DELETEALLITEMS, LVM_GETNEXTITEM, LVM_INSERTCOLUMNW, LVM_INSERTITEMW,
    LVM_SETEXTENDEDLISTVIEWSTYLE, LVM_SETITEMSTATE, LVNI_SELECTED, LVS_EX_FULLROWSELECT,
    LVS_EX_GRIDLINES, LVS_REPORT, LVS_SHOWSELALWAYS, LVS_SINGLESEL, WC_LISTVIEWW,
};
#[cfg(windows)]
use windows::Win32::UI::Input::KeyboardAndMouse::{ReleaseCapture, SetCapture, VK_ESCAPE};
#[cfg(windows)]
use windows::Win32::UI::WindowsAndMessaging::{
    BM_GETCHECK, BM_SETCHECK, BS_AUTOCHECKBOX, BS_DEFPUSHBUTTON, BS_PUSHBUTTON, CS_HREDRAW,
    CS_VREDRAW, CreateWindowExW, DefWindowProcW, DestroyWindow, GA_ROOT, GetAncestor,
    GetClientRect, GetCursorPos, IDC_ARROW, IDC_CROSS, IsWindow, LoadCursorW, RegisterClassExW,
    SW_HIDE, SW_SHOWNORMAL, SWP_NOACTIVATE, SWP_NOMOVE, SWP_NOZORDER, SendMessageW, SetCursor,
    SetForegroundWindow, SetWindowPos, ShowWindow, WM_CANCELMODE, WM_CAPTURECHANGED, WM_CLOSE,
    WM_COMMAND, WM_KEYDOWN, WM_LBUTTONUP, WM_MOUSEMOVE, WM_NCCREATE, WM_NCDESTROY, WM_RBUTTONDOWN,
    WNDCLASSEXW, WS_BORDER, WS_CAPTION, WS_CHILD, WS_EX_TOOLWINDOW, WS_OVERLAPPED, WS_SYSMENU,
    WS_TABSTOP, WS_VISIBLE, WindowFromPoint,
};
#[cfg(windows)]
use windows::core::PCWSTR;

const IDC_BANNER_STATIC: i32 = 2001;
const IDC_CANDIDATE_LIST: i32 = 2002;
const IDC_REMEMBER_CHECK: i32 = 2003;
const IDC_BTN_BIND: i32 = 2004;
const IDC_BTN_CROSSHAIR: i32 = 2005;
const IDC_BTN_REFRESH: i32 = 2006;
const IDC_BTN_CANCEL: i32 = 2007;

#[derive(Debug, Clone)]
pub enum WindowPickerEvent {
    BindWindow(WindowIdentity),
    ConfirmTarget { hwnd: isize, remember_app: bool },
    CancelTargetConfirm,
    RequestRefresh,
}

#[derive(Debug, Clone)]
enum PickerMode {
    Browse,
    ConfirmFirstTarget(WindowIdentity),
}

type PickerCallback = Rc<RefCell<Box<dyn FnMut(WindowPickerEvent)>>>;

struct WindowPickerState {
    hwnd: HWND,
    dpi: u32,
    font: OwnedGdiObject,
    banner_hwnd: HWND,
    list_hwnd: HWND,
    remember_chk: HWND,
    bind_btn: HWND,
    crosshair_btn: HWND,
    refresh_btn: HWND,
    cancel_btn: HWND,
    mode: PickerMode,
    candidates: Vec<WindowIdentity>,
    crosshair_active: bool,
    on_event: PickerCallback,
}

impl WindowPickerState {
    fn layout(&self) {
        let mut rc = RECT::default();
        // SAFETY: `self.hwnd` is valid when laying out child controls.
        unsafe {
            if GetClientRect(self.hwnd, &mut rc).is_err() {
                return;
            }
        }
        let w = rc.right - rc.left;
        let h = rc.bottom - rc.top;
        let pad = scale_for_dpi(12, self.dpi);
        let banner_h = scale_for_dpi(38, self.dpi);
        let btn_h = scale_for_dpi(28, self.dpi);
        let chk_h = scale_for_dpi(22, self.dpi);
        let gap = scale_for_dpi(8, self.dpi);

        let list_top = pad + banner_h + gap;
        let footer_top = (h - pad - btn_h - gap - chk_h).max(list_top + 80);
        let list_h = (footer_top - list_top - gap).max(60);

        let move_ctrl = |ctrl: HWND, x: i32, y: i32, cw: i32, ch: i32| {
            if !ctrl.0.is_null() {
                unsafe {
                    let _ = windows::Win32::UI::WindowsAndMessaging::MoveWindow(
                        ctrl, x, y, cw, ch, true,
                    );
                }
            }
        };

        move_ctrl(self.banner_hwnd, pad, pad, (w - pad * 2).max(100), banner_h);
        move_ctrl(
            self.list_hwnd,
            pad,
            list_top,
            (w - pad * 2).max(100),
            list_h,
        );
        move_ctrl(
            self.remember_chk,
            pad,
            footer_top,
            (w - pad * 2).max(100),
            chk_h,
        );

        let btn_y = footer_top + chk_h + gap;
        let btn_w = scale_for_dpi(110, self.dpi);
        let wide_btn_w = scale_for_dpi(140, self.dpi);
        move_ctrl(self.crosshair_btn, pad, btn_y, wide_btn_w, btn_h);
        move_ctrl(
            self.refresh_btn,
            pad + wide_btn_w + gap,
            btn_y,
            btn_w,
            btn_h,
        );

        let cancel_x = (w - pad - btn_w).max(pad);
        let bind_x = (cancel_x - gap - btn_w).max(pad);
        move_ctrl(self.bind_btn, bind_x, btn_y, btn_w, btn_h);
        move_ctrl(self.cancel_btn, cancel_x, btn_y, btn_w, btn_h);
    }

    fn populate_list(&self) {
        if self.list_hwnd.0.is_null() {
            return;
        }
        // SAFETY: Populates ListView items from `self.candidates`.
        unsafe {
            let _ = SendMessageW(self.list_hwnd, LVM_DELETEALLITEMS, None, None);
            let registry = AdapterRegistry::new();

            for (idx, win) in self.candidates.iter().enumerate() {
                let (app_kind, score) = registry.score_all(win, BindingMode::Auto, &[]);
                let recommended = if score >= 200 {
                    format!("Recommended ({app_kind:?})")
                } else if score >= 0 {
                    format!("Candidate ({app_kind:?})")
                } else {
                    "Other".to_string()
                };

                let mut exe_wide = utf16_null(&win.exe_name);
                let mut item = LVITEMW {
                    mask: LVIF_TEXT,
                    iItem: idx as i32,
                    iSubItem: 0,
                    pszText: windows::core::PWSTR(exe_wide.as_mut_ptr()),
                    ..Default::default()
                };
                let inserted = SendMessageW(
                    self.list_hwnd,
                    LVM_INSERTITEMW,
                    None,
                    Some(LPARAM(&mut item as *mut LVITEMW as isize)),
                )
                .0 as i32;
                if inserted < 0 {
                    continue;
                }

                let w = (win.rect[2] - win.rect[0]).max(0);
                let h = (win.rect[3] - win.rect[1]).max(0);
                let size_str = format!("{w}x{h}");
                let subitems = [
                    win.title.as_str(),
                    win.class_name.as_str(),
                    size_str.as_str(),
                    recommended.as_str(),
                ];

                for (col, text) in subitems.iter().enumerate() {
                    let mut wide = utf16_null(text);
                    let mut sub = LVITEMW {
                        mask: LVIF_TEXT,
                        iItem: inserted,
                        iSubItem: (col + 1) as i32,
                        pszText: windows::core::PWSTR(wide.as_mut_ptr()),
                        ..Default::default()
                    };
                    let _ = SendMessageW(
                        self.list_hwnd,
                        windows::Win32::UI::Controls::LVM_SETITEMTEXTW,
                        Some(WPARAM(inserted as usize)),
                        Some(LPARAM(&mut sub as *mut LVITEMW as isize)),
                    );
                }
            }

            if !self.candidates.is_empty() {
                let mut sel = LVITEMW {
                    stateMask: windows::Win32::UI::Controls::LIST_VIEW_ITEM_STATE_FLAGS(
                        windows::Win32::UI::Controls::LVIS_SELECTED.0
                            | windows::Win32::UI::Controls::LVIS_FOCUSED.0,
                    ),
                    state: windows::Win32::UI::Controls::LIST_VIEW_ITEM_STATE_FLAGS(
                        windows::Win32::UI::Controls::LVIS_SELECTED.0
                            | windows::Win32::UI::Controls::LVIS_FOCUSED.0,
                    ),
                    ..Default::default()
                };
                let _ = SendMessageW(
                    self.list_hwnd,
                    LVM_SETITEMSTATE,
                    Some(WPARAM(0)),
                    Some(LPARAM(&mut sel as *mut LVITEMW as isize)),
                );
            }
        }
    }

    fn selected_candidate(&self) -> Option<WindowIdentity> {
        if self.list_hwnd.0.is_null() {
            return None;
        }
        // SAFETY: Queries selected row index in our ListView.
        let idx = unsafe {
            SendMessageW(
                self.list_hwnd,
                LVM_GETNEXTITEM,
                Some(WPARAM(usize::MAX)),
                Some(LPARAM(LVNI_SELECTED as isize)),
            )
            .0 as isize
        };
        if idx >= 0 {
            self.candidates.get(idx as usize).cloned()
        } else {
            None
        }
    }

    fn is_remember_checked(&self) -> bool {
        if self.remember_chk.0.is_null() {
            return false;
        }
        // SAFETY: Queries checkbox state via `BM_GETCHECK`.
        let state = unsafe { SendMessageW(self.remember_chk, BM_GETCHECK, None, None).0 };
        state == 1 // BST_CHECKED
    }
}

pub struct WindowPickerDialog {
    hwnd: HWND,
    state: Rc<RefCell<WindowPickerState>>,
}

impl WindowPickerDialog {
    pub fn new<F>(on_event: F) -> Result<Self>
    where
        F: FnMut(WindowPickerEvent) + 'static,
    {
        ensure_common_controls_initialized();
        register_picker_class()?;

        let dpi = 96u32;
        let state = Rc::new(RefCell::new(WindowPickerState {
            hwnd: HWND::default(),
            dpi,
            font: create_ui_font(dpi, 13, false),
            banner_hwnd: HWND::default(),
            list_hwnd: HWND::default(),
            remember_chk: HWND::default(),
            bind_btn: HWND::default(),
            crosshair_btn: HWND::default(),
            refresh_btn: HWND::default(),
            cancel_btn: HWND::default(),
            mode: PickerMode::Browse,
            candidates: Vec::new(),
            crosshair_active: false,
            on_event: Rc::new(RefCell::new(Box::new(on_event))),
        }));

        let class_name = utf16_null(PICKER_CLASS);
        let title = utf16_null("MeetingCapture - Select Meeting Window");
        let hinstance = get_module_instance();
        let mut create_params = WndCreateParams::new(&state);

        // SAFETY: Creates hidden top-level tool/dialog window owned by our thread.
        let hwnd = unsafe {
            CreateWindowExW(
                WS_EX_TOOLWINDOW,
                PCWSTR(class_name.as_ptr()),
                PCWSTR(title.as_ptr()),
                WS_OVERLAPPED | WS_CAPTION | WS_SYSMENU,
                160,
                160,
                scale_for_dpi(720, dpi),
                scale_for_dpi(460, dpi),
                None,
                None,
                Some(hinstance),
                Some(create_params.as_lparam()),
            )
            .map_err(|e| {
                MeetingCaptureError::Win32(format!("CreateWindowExW WindowPickerDialog: {e}"))
            })?
        };

        let actual_dpi = get_window_dpi(hwnd);
        if actual_dpi != dpi {
            let (win_w, win_h) = adjust_window_size_for_dpi(
                720,
                460,
                WS_OVERLAPPED | WS_CAPTION | WS_SYSMENU,
                WS_EX_TOOLWINDOW,
                actual_dpi,
            );
            unsafe {
                let _ = SetWindowPos(
                    hwnd,
                    None,
                    0,
                    0,
                    win_w,
                    win_h,
                    SWP_NOMOVE | SWP_NOZORDER | SWP_NOACTIVATE,
                );
            }
        }
        {
            let mut st = state.borrow_mut();
            st.hwnd = hwnd;
            if actual_dpi != st.dpi {
                st.dpi = actual_dpi;
                st.font = create_ui_font(actual_dpi, 13, false);
            }
            create_picker_controls(&mut st, hinstance);
            st.layout();
        }

        Ok(Self { hwnd, state })
    }

    pub fn hwnd(&self) -> isize {
        self.hwnd.0 as isize
    }

    pub fn show_candidates(&self, windows: Vec<WindowIdentity>, banner: Option<&str>) {
        {
            let mut st = self.state.borrow_mut();
            st.mode = PickerMode::Browse;
            st.candidates = windows;
            let text = banner.unwrap_or(
                "Select the meeting window to capture, or use 'Pick from Screen' crosshair.",
            );
            set_window_text(st.banner_hwnd, text);
            set_window_text(st.bind_btn, "Bind Selected");
            unsafe {
                let _ = ShowWindow(st.remember_chk, SW_HIDE);
            }
            st.populate_list();
        }
        self.show_and_focus();
    }

    pub fn show_confirm_target(&self, target: WindowIdentity) {
        {
            let mut st = self.state.borrow_mut();
            let msg = format!(
                "Confirm binding to '{}' ({} - {}x{})? Check below to remember this app.",
                target.title,
                target.exe_name,
                (target.rect[2] - target.rect[0]).max(0),
                (target.rect[3] - target.rect[1]).max(0)
            );
            st.mode = PickerMode::ConfirmFirstTarget(target.clone());
            st.candidates = vec![target];
            set_window_text(st.banner_hwnd, &msg);
            set_window_text(st.bind_btn, "Confirm & Start");
            unsafe {
                let _ = ShowWindow(st.remember_chk, SW_SHOWNORMAL);
                let _ = SendMessageW(st.remember_chk, BM_SETCHECK, Some(WPARAM(1)), None);
            }
            st.populate_list();
        }
        self.show_and_focus();
    }

    pub fn hide(&self) {
        if !self.hwnd.0.is_null() {
            // SAFETY: Hides our owned picker dialog.
            unsafe {
                let _ = ShowWindow(self.hwnd, SW_HIDE);
            }
        }
    }

    fn show_and_focus(&self) {
        if !self.hwnd.0.is_null() {
            // SAFETY: Shows picker dialog explicitly requested by user or confirmation prompt.
            unsafe {
                let _ = ShowWindow(self.hwnd, SW_SHOWNORMAL);
                let _ = SetForegroundWindow(self.hwnd);
            }
        }
    }
}

impl Drop for WindowPickerDialog {
    fn drop(&mut self) {
        if !self.hwnd.0.is_null() {
            // SAFETY: Destroys our owned window on drop.
            unsafe {
                if IsWindow(Some(self.hwnd)).as_bool() {
                    let _ = DestroyWindow(self.hwnd);
                }
            }
            self.hwnd = HWND::default();
        }
    }
}

#[cfg(windows)]
fn create_picker_controls(
    st: &mut WindowPickerState,
    hinstance: windows::Win32::Foundation::HINSTANCE,
) {
    let static_cls = utf16_null("STATIC");
    let button_cls = utf16_null("BUTTON");
    let banner_txt = utf16_null("Select a meeting window to capture.");
    let chk_txt = utf16_null("Remember this app (skip confirmation next time)");
    let bind_txt = utf16_null("Bind Selected");
    let cross_txt = utf16_null("Pick from Screen");
    let refresh_txt = utf16_null("Refresh");
    let cancel_txt = utf16_null("Cancel");

    // SAFETY: Creates standard Win32 child controls parented to `st.hwnd`.
    unsafe {
        st.banner_hwnd = CreateWindowExW(
            Default::default(),
            PCWSTR(static_cls.as_ptr()),
            PCWSTR(banner_txt.as_ptr()),
            WS_CHILD | WS_VISIBLE,
            0,
            0,
            100,
            24,
            Some(st.hwnd),
            Some(windows::Win32::UI::WindowsAndMessaging::HMENU(
                IDC_BANNER_STATIC as isize as *mut c_void,
            )),
            Some(hinstance),
            None,
        )
        .unwrap_or_default();

        st.list_hwnd = CreateWindowExW(
            Default::default(),
            WC_LISTVIEWW,
            PCWSTR::null(),
            WS_CHILD
                | WS_VISIBLE
                | WS_BORDER
                | WS_TABSTOP
                | windows::Win32::UI::WindowsAndMessaging::WINDOW_STYLE(
                    LVS_REPORT | LVS_SINGLESEL | LVS_SHOWSELALWAYS,
                ),
            0,
            0,
            100,
            100,
            Some(st.hwnd),
            Some(windows::Win32::UI::WindowsAndMessaging::HMENU(
                IDC_CANDIDATE_LIST as isize as *mut c_void,
            )),
            Some(hinstance),
            None,
        )
        .unwrap_or_default();

        if !st.list_hwnd.0.is_null() {
            let ex = (LVS_EX_FULLROWSELECT | LVS_EX_GRIDLINES) as isize;
            let _ = SendMessageW(
                st.list_hwnd,
                LVM_SETEXTENDEDLISTVIEWSTYLE,
                Some(WPARAM(ex as usize)),
                Some(LPARAM(ex)),
            );
            let cols = [
                ("Process", scale_for_dpi(120, st.dpi)),
                ("Title", scale_for_dpi(240, st.dpi)),
                ("Class", scale_for_dpi(130, st.dpi)),
                ("Size", scale_for_dpi(80, st.dpi)),
                ("Match", scale_for_dpi(120, st.dpi)),
            ];
            for (i, (label, cw)) in cols.iter().enumerate() {
                let mut wide = utf16_null(label);
                let mut col = LVCOLUMNW {
                    mask: LVCF_TEXT | LVCF_WIDTH | LVCF_FMT,
                    fmt: LVCFMT_LEFT,
                    cx: *cw,
                    pszText: windows::core::PWSTR(wide.as_mut_ptr()),
                    ..Default::default()
                };
                let _ = SendMessageW(
                    st.list_hwnd,
                    LVM_INSERTCOLUMNW,
                    Some(WPARAM(i)),
                    Some(LPARAM(&mut col as *mut LVCOLUMNW as isize)),
                );
            }
        }

        let make_btn = |id: i32, text: &[u16], style_extra: u32| -> HWND {
            CreateWindowExW(
                Default::default(),
                PCWSTR(button_cls.as_ptr()),
                PCWSTR(text.as_ptr()),
                WS_CHILD
                    | WS_VISIBLE
                    | WS_TABSTOP
                    | windows::Win32::UI::WindowsAndMessaging::WINDOW_STYLE(style_extra),
                0,
                0,
                100,
                28,
                Some(st.hwnd),
                Some(windows::Win32::UI::WindowsAndMessaging::HMENU(
                    id as isize as *mut c_void,
                )),
                Some(hinstance),
                None,
            )
            .unwrap_or_default()
        };

        st.remember_chk = make_btn(IDC_REMEMBER_CHECK, &chk_txt, BS_AUTOCHECKBOX as u32);
        let _ = ShowWindow(st.remember_chk, SW_HIDE);
        st.bind_btn = make_btn(IDC_BTN_BIND, &bind_txt, BS_DEFPUSHBUTTON as u32);
        st.crosshair_btn = make_btn(IDC_BTN_CROSSHAIR, &cross_txt, BS_PUSHBUTTON as u32);
        st.refresh_btn = make_btn(IDC_BTN_REFRESH, &refresh_txt, BS_PUSHBUTTON as u32);
        st.cancel_btn = make_btn(IDC_BTN_CANCEL, &cancel_txt, BS_PUSHBUTTON as u32);

        for ctrl in [
            st.banner_hwnd,
            st.list_hwnd,
            st.remember_chk,
            st.bind_btn,
            st.crosshair_btn,
            st.refresh_btn,
            st.cancel_btn,
        ] {
            set_control_font(ctrl, &st.font);
        }
    }
}

const PICKER_CLASS: &str = "MeetingCaptureWindowPickerClass";
static PICKER_CLASS_REG: OnceLock<std::result::Result<(), String>> = OnceLock::new();

fn register_picker_class() -> Result<()> {
    let res = PICKER_CLASS_REG.get_or_init(|| {
        let class_name = utf16_null(PICKER_CLASS);
        let hinstance = get_module_instance();
        // SAFETY: Registers WindowPickerDialog class once per process.
        unsafe {
            let cursor = LoadCursorW(None, IDC_ARROW).unwrap_or_default();
            let (hicon, hicon_sm) = load_app_icons(hinstance);
            let wc = WNDCLASSEXW {
                cbSize: std::mem::size_of::<WNDCLASSEXW>() as u32,
                style: CS_HREDRAW | CS_VREDRAW,
                lpfnWndProc: Some(picker_wnd_proc),
                hInstance: hinstance,
                hIcon: hicon,
                hIconSm: hicon_sm,
                hCursor: cursor,
                hbrBackground: HBRUSH((COLOR_WINDOW.0 + 1) as isize as *mut c_void),
                lpszClassName: PCWSTR(class_name.as_ptr()),
                ..Default::default()
            };
            if RegisterClassExW(&wc) == 0 {
                return Err("RegisterClassExW(WindowPicker) failed".to_string());
            }
        }
        Ok(())
    });

    match res {
        Ok(()) => Ok(()),
        Err(msg) => Err(MeetingCaptureError::Win32(msg.clone())),
    }
}

unsafe extern "system" fn picker_wnd_proc(
    hwnd: HWND,
    msg: u32,
    wparam: WPARAM,
    lparam: LPARAM,
) -> LRESULT {
    let res = std::panic::catch_unwind(|| unsafe {
        if msg == WM_NCCREATE {
            wnd_nccreate_install_rc::<RefCell<WindowPickerState>>(hwnd, lparam);
            return DefWindowProcW(hwnd, msg, wparam, lparam);
        }

        let Some(state_rc) = wnd_pin_rc::<RefCell<WindowPickerState>>(hwnd) else {
            return DefWindowProcW(hwnd, msg, wparam, lparam);
        };
        let state_cell = state_rc.as_ref();

        match msg {
            windows::Win32::UI::WindowsAndMessaging::WM_SIZE => {
                if let Ok(st) = state_cell.try_borrow() {
                    st.layout();
                }
                LRESULT(0)
            }
            WM_CLOSE => {
                let (was_confirm, cb) = {
                    let mut st = state_cell.borrow_mut();
                    if st.crosshair_active {
                        st.crosshair_active = false;
                        let _ = ReleaseCapture();
                    }
                    let confirm = matches!(st.mode, PickerMode::ConfirmFirstTarget(_));
                    st.mode = PickerMode::Browse;
                    (confirm, Rc::clone(&st.on_event))
                };
                let _ = ShowWindow(hwnd, SW_HIDE);
                if was_confirm {
                    (cb.borrow_mut())(WindowPickerEvent::CancelTargetConfirm);
                }
                LRESULT(0)
            }
            WM_COMMAND => {
                let ctrl_id = (wparam.0 & 0xFFFF) as i32;
                match ctrl_id {
                    IDC_BTN_BIND => {
                        let (ev, cb) = {
                            let mut st = state_cell.borrow_mut();
                            let cb = Rc::clone(&st.on_event);
                            let ev = match &st.mode {
                                PickerMode::ConfirmFirstTarget(target) => {
                                    let remember = st.is_remember_checked();
                                    let hwnd_val = target.hwnd;
                                    st.mode = PickerMode::Browse;
                                    Some(WindowPickerEvent::ConfirmTarget {
                                        hwnd: hwnd_val,
                                        remember_app: remember,
                                    })
                                }
                                PickerMode::Browse => {
                                    st.selected_candidate().map(WindowPickerEvent::BindWindow)
                                }
                            };
                            (ev, cb)
                        };
                        if let Some(event) = ev {
                            let _ = ShowWindow(hwnd, SW_HIDE);
                            (cb.borrow_mut())(event);
                        }
                    }
                    IDC_BTN_CANCEL => {
                        let (was_confirm, was_crosshair, cb) = {
                            let mut st = state_cell.borrow_mut();
                            let ch = st.crosshair_active;
                            st.crosshair_active = false;
                            let confirm = matches!(st.mode, PickerMode::ConfirmFirstTarget(_));
                            st.mode = PickerMode::Browse;
                            (confirm, ch, Rc::clone(&st.on_event))
                        };
                        if was_crosshair {
                            let _ = ReleaseCapture();
                        }
                        let _ = ShowWindow(hwnd, SW_HIDE);
                        if was_confirm {
                            (cb.borrow_mut())(WindowPickerEvent::CancelTargetConfirm);
                        }
                    }
                    IDC_BTN_REFRESH => {
                        let cb = Rc::clone(&state_cell.borrow().on_event);
                        (cb.borrow_mut())(WindowPickerEvent::RequestRefresh);
                    }
                    IDC_BTN_CROSSHAIR => {
                        {
                            let mut st = state_cell.borrow_mut();
                            st.crosshair_active = true;
                            set_window_text(
                                st.banner_hwnd,
                                "Crosshair active: click any target window on screen (Right-click or Esc to cancel)...",
                            );
                        }
                        SetCapture(hwnd);
                        if let Ok(cross) = LoadCursorW(None, IDC_CROSS) {
                            SetCursor(Some(cross));
                        }
                    }
                    _ => {}
                }
                LRESULT(0)
            }
            WM_MOUSEMOVE => {
                let active = state_cell.borrow().crosshair_active;
                if active {
                    if let Ok(cross) = LoadCursorW(None, IDC_CROSS) {
                        SetCursor(Some(cross));
                    }
                    let mut pt = POINT::default();
                    if GetCursorPos(&mut pt).is_ok() {
                        let hovered = WindowFromPoint(pt);
                        if !hovered.0.is_null() {
                            let root = GetAncestor(hovered, GA_ROOT);
                            let target = if !root.0.is_null() { root } else { hovered };
                            if target != hwnd {
                                let title = get_window_text_nonblocking(target, 30);
                                let banner_hwnd = state_cell.borrow().banner_hwnd;
                                set_window_text(
                                    banner_hwnd,
                                    &format!("Target under cursor: {title}"),
                                );
                            }
                        }
                    }
                }
                LRESULT(0)
            }
            WM_LBUTTONUP => {
                let active = {
                    let mut st = state_cell.borrow_mut();
                    let was = st.crosshair_active;
                    st.crosshair_active = false;
                    was
                };
                if active {
                    let _ = ReleaseCapture();
                    if let Ok(arrow) = LoadCursorW(None, IDC_ARROW) {
                        SetCursor(Some(arrow));
                    }
                    let mut pt = POINT::default();
                    if GetCursorPos(&mut pt).is_ok() {
                        let hovered = WindowFromPoint(pt);
                        if !hovered.0.is_null() {
                            let root = GetAncestor(hovered, GA_ROOT);
                            let target = if !root.0.is_null() { root } else { hovered };
                            if target != hwnd {
                                let enumerator = Win32WindowEnumerator::new();
                                if let Ok(Some(identity)) =
                                    enumerator.query_window(target.0 as isize)
                                    && identity.pid != std::process::id()
                                {
                                    let cb = Rc::clone(&state_cell.borrow().on_event);
                                    let _ = ShowWindow(hwnd, SW_HIDE);
                                    (cb.borrow_mut())(WindowPickerEvent::BindWindow(identity));
                                    return LRESULT(0);
                                }
                            }
                        }
                    }
                    set_window_text(
                        state_cell.borrow().banner_hwnd,
                        "Crosshair cancelled or invalid window; select from list or try again.",
                    );
                }
                LRESULT(0)
            }
            WM_RBUTTONDOWN => {
                let active = {
                    let mut st = state_cell.borrow_mut();
                    let was = st.crosshair_active;
                    st.crosshair_active = false;
                    was
                };
                if active {
                    let _ = ReleaseCapture();
                    set_window_text(state_cell.borrow().banner_hwnd, "Crosshair cancelled.");
                }
                LRESULT(0)
            }
            WM_KEYDOWN => {
                if wparam.0 as u16 == VK_ESCAPE.0 {
                    let active = {
                        let mut st = state_cell.borrow_mut();
                        let was = st.crosshair_active;
                        st.crosshair_active = false;
                        was
                    };
                    if active {
                        let _ = ReleaseCapture();
                        set_window_text(state_cell.borrow().banner_hwnd, "Crosshair cancelled.");
                    }
                }
                LRESULT(0)
            }
            WM_CANCELMODE | WM_CAPTURECHANGED => {
                let banner_opt = {
                    let mut st = state_cell.borrow_mut();
                    if st.crosshair_active {
                        st.crosshair_active = false;
                        Some(st.banner_hwnd)
                    } else {
                        None
                    }
                };
                if let Some(banner_hwnd) = banner_opt {
                    set_window_text(banner_hwnd, "Crosshair cancelled.");
                }
                LRESULT(0)
            }
            WM_NCDESTROY => {
                wnd_ncdestroy_reclaim_rc::<RefCell<WindowPickerState>>(hwnd);
                DefWindowProcW(hwnd, msg, wparam, lparam)
            }
            _ => DefWindowProcW(hwnd, msg, wparam, lparam),
        }
    });
    res.unwrap_or(LRESULT(0))
}
