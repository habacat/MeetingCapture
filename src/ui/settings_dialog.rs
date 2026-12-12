use crate::config::types::{
    ActiveGpuBackend, AppConfig, BindingMode, CaptureMode, GpuBackend, MeetingCaptureError, Result,
    WgcCapabilities,
};
use crate::ui::dpi::{get_window_dpi, scale_for_dpi};
use crate::ui::win32_util::{
    OwnedGdiObject, WndCreateParams, adjust_window_size_for_dpi, create_ui_font,
    get_module_instance, get_window_text, load_app_icons, set_control_font, set_window_text,
    utf16_null, wnd_nccreate_install_rc, wnd_ncdestroy_reclaim_rc, wnd_pin_rc,
};
use std::cell::RefCell;
use std::rc::Rc;
use std::sync::OnceLock;

#[cfg(windows)]
use core::ffi::c_void;
#[cfg(windows)]
use windows::Win32::Foundation::{HWND, LPARAM, LRESULT, RECT, WPARAM};
#[cfg(windows)]
use windows::Win32::Graphics::Gdi::{COLOR_WINDOW, HBRUSH};
#[cfg(windows)]
use windows::Win32::UI::WindowsAndMessaging::{
    BM_GETCHECK, BM_SETCHECK, BS_AUTOCHECKBOX, BS_DEFPUSHBUTTON, BS_PUSHBUTTON, CB_ADDSTRING,
    CB_GETCURSEL, CB_SETCURSEL, CBS_DROPDOWNLIST, CS_HREDRAW, CS_VREDRAW, CreateWindowExW,
    DefWindowProcW, DestroyWindow, ES_AUTOHSCROLL, GetClientRect, IDC_ARROW, IsWindow, LoadCursorW,
    RegisterClassExW, SW_HIDE, SW_SHOWNORMAL, SWP_NOACTIVATE, SWP_NOMOVE, SWP_NOZORDER,
    SendMessageW, SetForegroundWindow, SetWindowPos, ShowWindow, WM_CLOSE, WM_COMMAND, WM_NCCREATE,
    WM_NCDESTROY, WM_SIZE, WNDCLASSEXW, WS_BORDER, WS_CAPTION, WS_CHILD, WS_EX_TOOLWINDOW,
    WS_OVERLAPPED, WS_SYSMENU, WS_TABSTOP, WS_VISIBLE,
};
#[cfg(windows)]
use windows::core::PCWSTR;

const IDC_COMBO_CAPTURE_MODE: i32 = 4001;
const IDC_COMBO_BINDING_MODE: i32 = 4002;
const IDC_COMBO_GPU_BACKEND: i32 = 4003;
const IDC_EDIT_ANALYSIS_HZ: i32 = 4004;
const IDC_EDIT_STABILITY_MS: i32 = 4005;
const IDC_EDIT_HOTKEY: i32 = 4006;
const IDC_CHK_HIDE_CURSOR: i32 = 4007;
const IDC_CHK_HIDE_BORDER: i32 = 4008;
const IDC_CHK_AUTO_HIDE_BAR: i32 = 4009;
const IDC_CHK_DEDUP: i32 = 4010;
const IDC_CHK_MANUAL_BYPASS: i32 = 4011;
const IDC_BTN_SAVE: i32 = 4012;
const IDC_BTN_CANCEL: i32 = 4013;

type SaveConfigCallback = Rc<RefCell<Box<dyn FnMut(AppConfig)>>>;

struct SettingsDialogState {
    hwnd: HWND,
    dpi: u32,
    font: OwnedGdiObject,
    config: AppConfig,
    capabilities: WgcCapabilities,
    labels: Vec<HWND>,
    combo_capture_mode: HWND,
    combo_binding_mode: HWND,
    combo_gpu_backend: HWND,
    label_active_gpu: HWND,
    edit_analysis_hz: HWND,
    edit_stability_ms: HWND,
    edit_hotkey: HWND,
    chk_hide_cursor: HWND,
    chk_hide_border: HWND,
    chk_auto_hide_bar: HWND,
    chk_dedup: HWND,
    chk_manual_bypass: HWND,
    btn_save: HWND,
    btn_cancel: HWND,
    on_save: SaveConfigCallback,
}

impl SettingsDialogState {
    fn layout(&self) {
        let mut rc = RECT::default();
        unsafe {
            if GetClientRect(self.hwnd, &mut rc).is_err() {
                return;
            }
        }
        let w = rc.right - rc.left;
        let h = rc.bottom - rc.top;
        let pad = scale_for_dpi(14, self.dpi);
        let label_w = scale_for_dpi(170, self.dpi);
        let row_h = scale_for_dpi(26, self.dpi);
        let row_gap = scale_for_dpi(8, self.dpi);
        let ctrl_x = pad + label_w + scale_for_dpi(8, self.dpi);
        let ctrl_w = (w - ctrl_x - pad).max(120);

        let move_ctrl = |ctrl: HWND, x: i32, y: i32, cw: i32, ch: i32| {
            if !ctrl.0.is_null() {
                unsafe {
                    let _ = windows::Win32::UI::WindowsAndMessaging::MoveWindow(
                        ctrl, x, y, cw, ch, true,
                    );
                }
            }
        };

        let mut y = pad;
        let rows: [(Option<HWND>, HWND, i32); 12] = [
            (
                self.labels.first().copied(),
                self.combo_capture_mode,
                scale_for_dpi(120, self.dpi),
            ),
            (
                self.labels.get(1).copied(),
                self.combo_binding_mode,
                scale_for_dpi(120, self.dpi),
            ),
            (
                self.labels.get(2).copied(),
                self.combo_gpu_backend,
                scale_for_dpi(120, self.dpi),
            ),
            (None, self.label_active_gpu, row_h),
            (self.labels.get(3).copied(), self.edit_analysis_hz, row_h),
            (self.labels.get(4).copied(), self.edit_stability_ms, row_h),
            (self.labels.get(5).copied(), self.edit_hotkey, row_h),
            (None, self.chk_hide_cursor, row_h),
            (None, self.chk_hide_border, row_h),
            (None, self.chk_auto_hide_bar, row_h),
            (None, self.chk_dedup, row_h),
            (None, self.chk_manual_bypass, row_h),
        ];

        for (lbl, ctrl, ch) in rows {
            if let Some(l) = lbl {
                move_ctrl(l, pad, y + scale_for_dpi(3, self.dpi), label_w, row_h);
                move_ctrl(ctrl, ctrl_x, y, ctrl_w, ch);
            } else {
                move_ctrl(ctrl, pad, y, (w - pad * 2).max(160), row_h);
            }
            y += row_h + row_gap;
        }

        let btn_w = scale_for_dpi(96, self.dpi);
        let btn_h = scale_for_dpi(28, self.dpi);
        let btn_y = (h - pad - btn_h).max(y);
        let cancel_x = (w - pad - btn_w).max(pad);
        let save_x = (cancel_x - scale_for_dpi(8, self.dpi) - btn_w).max(pad);
        move_ctrl(self.btn_save, save_x, btn_y, btn_w, btn_h);
        move_ctrl(self.btn_cancel, cancel_x, btn_y, btn_w, btn_h);
    }

    fn populate_from_config(&self, cfg: &AppConfig) {
        let cap_idx = match cfg.capture_mode {
            CaptureMode::Smart => 0,
            CaptureMode::FullPage => 1,
            CaptureMode::HighSensitivity => 2,
        };
        let bind_idx = match cfg.binding_mode {
            BindingMode::Auto => 0,
            BindingMode::ManualWindow => 1,
            BindingMode::CustomProcessRule => 2,
        };
        let gpu_idx = match cfg.gpu_backend {
            GpuBackend::Auto => 0,
            GpuBackend::Direct3D11 => 1,
            GpuBackend::Direct3D12 => 2,
        };
        unsafe {
            let _ = SendMessageW(
                self.combo_capture_mode,
                CB_SETCURSEL,
                Some(WPARAM(cap_idx)),
                None,
            );
            let _ = SendMessageW(
                self.combo_binding_mode,
                CB_SETCURSEL,
                Some(WPARAM(bind_idx)),
                None,
            );
            let _ = SendMessageW(
                self.combo_gpu_backend,
                CB_SETCURSEL,
                Some(WPARAM(gpu_idx)),
                None,
            );
        }
        self.update_active_gpu_label();
        set_window_text(self.edit_analysis_hz, &format!("{:.1}", cfg.analysis_hz));
        set_window_text(self.edit_stability_ms, &cfg.stability_wait_ms.to_string());
        set_window_text(self.edit_hotkey, &cfg.hotkey);

        let set_chk = |hwnd: HWND, checked: bool| unsafe {
            let _ = SendMessageW(
                hwnd,
                BM_SETCHECK,
                Some(WPARAM(if checked { 1 } else { 0 })),
                None,
            );
        };
        set_chk(self.chk_hide_cursor, cfg.hide_cursor);
        set_chk(self.chk_hide_border, cfg.hide_border_when_supported);
        set_chk(self.chk_auto_hide_bar, cfg.auto_hide_bar_in_background);
        set_chk(self.chk_dedup, cfg.dedup_enabled);
        set_chk(self.chk_manual_bypass, cfg.manual_bypass_dedup);
    }

    fn read_updated_config(&self) -> AppConfig {
        let mut next = self.config.clone();

        unsafe {
            let cap_sel =
                SendMessageW(self.combo_capture_mode, CB_GETCURSEL, None, None).0 as isize;
            next.capture_mode = match cap_sel {
                1 => CaptureMode::FullPage,
                2 => CaptureMode::HighSensitivity,
                _ => CaptureMode::Smart,
            };

            let bind_sel =
                SendMessageW(self.combo_binding_mode, CB_GETCURSEL, None, None).0 as isize;
            next.binding_mode = match bind_sel {
                1 => BindingMode::ManualWindow,
                2 => BindingMode::CustomProcessRule,
                _ => BindingMode::Auto,
            };

            let gpu_sel = SendMessageW(self.combo_gpu_backend, CB_GETCURSEL, None, None).0 as isize;
            next.gpu_backend = match gpu_sel {
                1 => GpuBackend::Direct3D11,
                2 => GpuBackend::Direct3D12,
                _ => GpuBackend::Auto,
            };
        }

        if let Ok(hz) = get_window_text(self.edit_analysis_hz).trim().parse::<f32>() {
            next.analysis_hz = hz;
        }
        if let Ok(ms) = get_window_text(self.edit_stability_ms)
            .trim()
            .parse::<u64>()
        {
            next.stability_wait_ms = ms;
        }
        let hotkey_txt = get_window_text(self.edit_hotkey);
        if crate::ui::dpi::parse_hotkey(&hotkey_txt).is_some() {
            next.hotkey = hotkey_txt.trim().to_string();
        }

        let is_chk =
            |hwnd: HWND| -> bool { unsafe { SendMessageW(hwnd, BM_GETCHECK, None, None).0 == 1 } };
        next.hide_cursor = is_chk(self.chk_hide_cursor);
        next.hide_border_when_supported = is_chk(self.chk_hide_border);
        next.auto_hide_bar_in_background = is_chk(self.chk_auto_hide_bar);
        next.dedup_enabled = is_chk(self.chk_dedup);
        next.manual_bypass_dedup = is_chk(self.chk_manual_bypass);

        next.validated()
    }

    fn update_active_gpu_label(&self) {
        let active_str = match self.capabilities.active_gpu_backend {
            ActiveGpuBackend::None => "Not initialized",
            ActiveGpuBackend::Direct3D11Hardware => "Direct3D 11 (Hardware)",
            ActiveGpuBackend::Direct3D11Warp => "Direct3D 11 (WARP)",
            ActiveGpuBackend::Direct3D12Hardware => "Direct3D 12 (Hardware)",
            ActiveGpuBackend::Direct3D12Warp => "Direct3D 12 (WARP)",
        };
        let msg = format!(
            "Active GPU: {active_str}  [D3D11: {} | D3D12: {}]",
            if self.capabilities.d3d11_supported {
                "Yes"
            } else {
                "No"
            },
            if self.capabilities.d3d12_supported {
                "Yes"
            } else {
                "No"
            }
        );
        set_window_text(self.label_active_gpu, &msg);
    }
}

pub struct SettingsDialog {
    hwnd: HWND,
    state: Rc<RefCell<SettingsDialogState>>,
}

impl SettingsDialog {
    pub fn new<F>(initial_config: AppConfig, on_save: F) -> Result<Self>
    where
        F: FnMut(AppConfig) + 'static,
    {
        register_settings_class()?;

        let dpi = 96u32;
        let state = Rc::new(RefCell::new(SettingsDialogState {
            hwnd: HWND::default(),
            dpi,
            font: create_ui_font(dpi, 13, false),
            config: initial_config.clone(),
            capabilities: WgcCapabilities::default(),
            labels: Vec::new(),
            combo_capture_mode: HWND::default(),
            combo_binding_mode: HWND::default(),
            combo_gpu_backend: HWND::default(),
            label_active_gpu: HWND::default(),
            edit_analysis_hz: HWND::default(),
            edit_stability_ms: HWND::default(),
            edit_hotkey: HWND::default(),
            chk_hide_cursor: HWND::default(),
            chk_hide_border: HWND::default(),
            chk_auto_hide_bar: HWND::default(),
            chk_dedup: HWND::default(),
            chk_manual_bypass: HWND::default(),
            btn_save: HWND::default(),
            btn_cancel: HWND::default(),
            on_save: Rc::new(RefCell::new(Box::new(on_save))),
        }));

        let class_name = utf16_null(SETTINGS_CLASS);
        let title = utf16_null("MeetingCapture - Settings");
        let hinstance = get_module_instance();
        let mut create_params = WndCreateParams::new(&state);

        // SAFETY: Creates hidden settings window owned by UI thread.
        let hwnd = unsafe {
            CreateWindowExW(
                WS_EX_TOOLWINDOW,
                PCWSTR(class_name.as_ptr()),
                PCWSTR(title.as_ptr()),
                WS_OVERLAPPED | WS_CAPTION | WS_SYSMENU,
                220,
                160,
                scale_for_dpi(480, dpi),
                scale_for_dpi(495, dpi),
                None,
                None,
                Some(hinstance),
                Some(create_params.as_lparam()),
            )
            .map_err(|e| {
                MeetingCaptureError::Win32(format!("CreateWindowExW SettingsDialog: {e}"))
            })?
        };

        let actual_dpi = get_window_dpi(hwnd);
        if actual_dpi != dpi {
            let (win_w, win_h) = adjust_window_size_for_dpi(
                480,
                495,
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
            create_settings_controls(&mut st, hinstance);
            st.populate_from_config(&initial_config);
            st.layout();
        }

        Ok(Self { hwnd, state })
    }

    pub fn hwnd(&self) -> isize {
        self.hwnd.0 as isize
    }

    pub fn set_config(&self, config: AppConfig) {
        let mut st = self.state.borrow_mut();
        st.config = config.clone();
        st.populate_from_config(&config);
    }

    pub fn set_capabilities(&self, caps: WgcCapabilities) {
        let mut st = self.state.borrow_mut();
        st.capabilities = caps;
        st.update_active_gpu_label();
    }

    pub fn show(&self, current_config: &AppConfig) {
        {
            let mut st = self.state.borrow_mut();
            st.config = current_config.clone();
            st.populate_from_config(current_config);
        }
        unsafe {
            let _ = ShowWindow(self.hwnd, SW_SHOWNORMAL);
            let _ = SetForegroundWindow(self.hwnd);
        }
    }

    pub fn hide(&self) {
        if !self.hwnd.0.is_null() {
            unsafe {
                let _ = ShowWindow(self.hwnd, SW_HIDE);
            }
        }
    }
}

impl Drop for SettingsDialog {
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

#[cfg(windows)]
fn create_settings_controls(
    st: &mut SettingsDialogState,
    hinstance: windows::Win32::Foundation::HINSTANCE,
) {
    let static_cls = utf16_null("STATIC");
    let combo_cls = utf16_null("COMBOBOX");
    let edit_cls = utf16_null("EDIT");
    let btn_cls = utf16_null("BUTTON");

    unsafe {
        let make_label = |text: &str| -> HWND {
            let w = utf16_null(text);
            let h = CreateWindowExW(
                Default::default(),
                PCWSTR(static_cls.as_ptr()),
                PCWSTR(w.as_ptr()),
                WS_CHILD | WS_VISIBLE,
                0,
                0,
                160,
                22,
                Some(st.hwnd),
                None,
                Some(hinstance),
                None,
            )
            .unwrap_or_default();
            set_control_font(h, &st.font);
            h
        };

        let make_combo = |id: i32, items: &[&str]| -> HWND {
            let h = CreateWindowExW(
                Default::default(),
                PCWSTR(combo_cls.as_ptr()),
                PCWSTR::null(),
                WS_CHILD
                    | WS_VISIBLE
                    | WS_TABSTOP
                    | windows::Win32::UI::WindowsAndMessaging::WINDOW_STYLE(
                        CBS_DROPDOWNLIST as u32,
                    ),
                0,
                0,
                180,
                120,
                Some(st.hwnd),
                Some(windows::Win32::UI::WindowsAndMessaging::HMENU(
                    id as isize as *mut c_void,
                )),
                Some(hinstance),
                None,
            )
            .unwrap_or_default();
            set_control_font(h, &st.font);
            for item in items {
                let w = utf16_null(item);
                let _ = SendMessageW(h, CB_ADDSTRING, None, Some(LPARAM(w.as_ptr() as isize)));
            }
            h
        };

        let make_edit = |id: i32| -> HWND {
            let h = CreateWindowExW(
                Default::default(),
                PCWSTR(edit_cls.as_ptr()),
                PCWSTR::null(),
                WS_CHILD
                    | WS_VISIBLE
                    | WS_BORDER
                    | WS_TABSTOP
                    | windows::Win32::UI::WindowsAndMessaging::WINDOW_STYLE(ES_AUTOHSCROLL as u32),
                0,
                0,
                180,
                24,
                Some(st.hwnd),
                Some(windows::Win32::UI::WindowsAndMessaging::HMENU(
                    id as isize as *mut c_void,
                )),
                Some(hinstance),
                None,
            )
            .unwrap_or_default();
            set_control_font(h, &st.font);
            h
        };

        let make_check = |id: i32, text: &str| -> HWND {
            let w = utf16_null(text);
            let h = CreateWindowExW(
                Default::default(),
                PCWSTR(btn_cls.as_ptr()),
                PCWSTR(w.as_ptr()),
                WS_CHILD
                    | WS_VISIBLE
                    | WS_TABSTOP
                    | windows::Win32::UI::WindowsAndMessaging::WINDOW_STYLE(BS_AUTOCHECKBOX as u32),
                0,
                0,
                320,
                24,
                Some(st.hwnd),
                Some(windows::Win32::UI::WindowsAndMessaging::HMENU(
                    id as isize as *mut c_void,
                )),
                Some(hinstance),
                None,
            )
            .unwrap_or_default();
            set_control_font(h, &st.font);
            h
        };

        let make_btn = |id: i32, text: &str, def: bool| -> HWND {
            let w = utf16_null(text);
            let style_extra = if def { BS_DEFPUSHBUTTON } else { BS_PUSHBUTTON };
            let h = CreateWindowExW(
                Default::default(),
                PCWSTR(btn_cls.as_ptr()),
                PCWSTR(w.as_ptr()),
                WS_CHILD
                    | WS_VISIBLE
                    | WS_TABSTOP
                    | windows::Win32::UI::WindowsAndMessaging::WINDOW_STYLE(style_extra as u32),
                0,
                0,
                96,
                28,
                Some(st.hwnd),
                Some(windows::Win32::UI::WindowsAndMessaging::HMENU(
                    id as isize as *mut c_void,
                )),
                Some(hinstance),
                None,
            )
            .unwrap_or_default();
            set_control_font(h, &st.font);
            h
        };

        st.labels = vec![
            make_label("Capture Mode:"),
            make_label("Window Binding Mode:"),
            make_label("GPU Render Backend:"),
            make_label("Analysis Frequency (Hz):"),
            make_label("Stability Wait (ms):"),
            make_label("Manual Snapshot Hotkey:"),
        ];
        st.combo_capture_mode = make_combo(
            IDC_COMBO_CAPTURE_MODE,
            &["Smart (Auto ROI)", "Full Page", "High Sensitivity"],
        );
        st.combo_binding_mode = make_combo(
            IDC_COMBO_BINDING_MODE,
            &["Auto Detect", "Manual Window", "Custom Process Rule"],
        );
        st.combo_gpu_backend = make_combo(
            IDC_COMBO_GPU_BACKEND,
            &["Auto (Recommended)", "Direct3D 11", "Direct3D 12"],
        );
        st.label_active_gpu = make_label("Active GPU: Not initialized");
        st.edit_analysis_hz = make_edit(IDC_EDIT_ANALYSIS_HZ);
        st.edit_stability_ms = make_edit(IDC_EDIT_STABILITY_MS);
        st.edit_hotkey = make_edit(IDC_EDIT_HOTKEY);

        st.chk_hide_cursor = make_check(IDC_CHK_HIDE_CURSOR, "Hide mouse cursor when supported");
        st.chk_hide_border = make_check(
            IDC_CHK_HIDE_BORDER,
            "Hide yellow capture border when supported",
        );
        st.chk_auto_hide_bar = make_check(
            IDC_CHK_AUTO_HIDE_BAR,
            "Auto-hide floating bar when target is in background",
        );
        st.chk_dedup = make_check(IDC_CHK_DEDUP, "Enable 3-level slide deduplication");
        st.chk_manual_bypass = make_check(
            IDC_CHK_MANUAL_BYPASS,
            "Always save manual snapshots (bypass dedup)",
        );

        st.btn_save = make_btn(IDC_BTN_SAVE, "Save", true);
        st.btn_cancel = make_btn(IDC_BTN_CANCEL, "Cancel", false);
    }
}

const SETTINGS_CLASS: &str = "MeetingCaptureSettingsDialogClass";
static SETTINGS_CLASS_REG: OnceLock<std::result::Result<(), String>> = OnceLock::new();

fn register_settings_class() -> Result<()> {
    let res = SETTINGS_CLASS_REG.get_or_init(|| {
        let class_name = utf16_null(SETTINGS_CLASS);
        let hinstance = get_module_instance();
        unsafe {
            let cursor = LoadCursorW(None, IDC_ARROW).unwrap_or_default();
            let (hicon, hicon_sm) = load_app_icons(hinstance);
            let wc = WNDCLASSEXW {
                cbSize: std::mem::size_of::<WNDCLASSEXW>() as u32,
                style: CS_HREDRAW | CS_VREDRAW,
                lpfnWndProc: Some(settings_wnd_proc),
                hInstance: hinstance,
                hIcon: hicon,
                hIconSm: hicon_sm,
                hCursor: cursor,
                hbrBackground: HBRUSH((COLOR_WINDOW.0 + 1) as isize as *mut c_void),
                lpszClassName: PCWSTR(class_name.as_ptr()),
                ..Default::default()
            };
            if RegisterClassExW(&wc) == 0 {
                return Err("RegisterClassExW(SettingsDialog) failed".to_string());
            }
        }
        Ok(())
    });

    match res {
        Ok(()) => Ok(()),
        Err(msg) => Err(MeetingCaptureError::Win32(msg.clone())),
    }
}

unsafe extern "system" fn settings_wnd_proc(
    hwnd: HWND,
    msg: u32,
    wparam: WPARAM,
    lparam: LPARAM,
) -> LRESULT {
    let res = std::panic::catch_unwind(|| unsafe {
        if msg == WM_NCCREATE {
            wnd_nccreate_install_rc::<RefCell<SettingsDialogState>>(hwnd, lparam);
            return DefWindowProcW(hwnd, msg, wparam, lparam);
        }

        let Some(state_rc) = wnd_pin_rc::<RefCell<SettingsDialogState>>(hwnd) else {
            return DefWindowProcW(hwnd, msg, wparam, lparam);
        };
        let state_cell = state_rc.as_ref();

        match msg {
            WM_SIZE => {
                if let Ok(st) = state_cell.try_borrow() {
                    st.layout();
                }
                LRESULT(0)
            }
            WM_CLOSE => {
                let _ = ShowWindow(hwnd, SW_HIDE);
                LRESULT(0)
            }
            WM_COMMAND => {
                let ctrl_id = (wparam.0 & 0xFFFF) as i32;
                match ctrl_id {
                    IDC_BTN_SAVE => {
                        let (updated, cb) = {
                            let mut st = state_cell.borrow_mut();
                            let cfg = st.read_updated_config();
                            st.config = cfg.clone();
                            (cfg, Rc::clone(&st.on_save))
                        };
                        let _ = ShowWindow(hwnd, SW_HIDE);
                        (cb.borrow_mut())(updated);
                    }
                    IDC_BTN_CANCEL => {
                        let _ = ShowWindow(hwnd, SW_HIDE);
                    }
                    _ => {}
                }
                LRESULT(0)
            }
            WM_NCDESTROY => {
                wnd_ncdestroy_reclaim_rc::<RefCell<SettingsDialogState>>(hwnd);
                DefWindowProcW(hwnd, msg, wparam, lparam)
            }
            _ => DefWindowProcW(hwnd, msg, wparam, lparam),
        }
    });
    res.unwrap_or(LRESULT(0))
}
