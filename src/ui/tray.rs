use crate::config::types::{
    ActiveGpuBackend, CaptureStatus, Language, MeetingCaptureError, Result,
};
use crate::i18n::{format_tray_tooltip, tr};
use std::collections::HashMap;

#[cfg(windows)]
use crate::ui::win32_util::{OwnedGdiObject, copy_utf16_z_truncated, utf16_null};
#[cfg(windows)]
use core::ffi::c_void;
#[cfg(windows)]
use windows::Win32::Foundation::{HWND, LPARAM, POINT, TRUE, WPARAM};
#[cfg(windows)]
use windows::Win32::Graphics::Gdi::{
    BI_RGB, BITMAPINFO, BITMAPINFOHEADER, CreateBitmap, CreateDIBSection, DIB_RGB_COLORS, HBITMAP,
};
#[cfg(windows)]
use windows::Win32::UI::Shell::{
    NIF_ICON, NIF_INFO, NIF_MESSAGE, NIF_TIP, NIIF_ERROR, NIIF_INFO, NIM_ADD, NIM_DELETE,
    NIM_MODIFY, NOTIFYICONDATAW, Shell_NotifyIconW,
};
#[cfg(windows)]
use windows::Win32::UI::WindowsAndMessaging::{
    AppendMenuW, CreateIconIndirect, CreatePopupMenu, DestroyIcon, DestroyMenu, GetCursorPos,
    HICON, ICONINFO, MF_GRAYED, MF_SEPARATOR, MF_STRING, PostMessageW, SetForegroundWindow,
    TPM_BOTTOMALIGN, TPM_LEFTALIGN, TPM_RETURNCMD, TPM_RIGHTBUTTON, TrackPopupMenu, WM_APP,
    WM_NULL,
};

#[cfg(windows)]
pub const WM_APP_TRAY_CALLBACK: u32 = WM_APP + 102;

const TRAY_ICON_UID: u32 = 1;

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum TrayIconKind {
    Idle,
    Capturing,
    Paused,
    DynamicVideo,
    ProtectedOrError,
}

impl TrayIconKind {
    pub fn from_status(status: &CaptureStatus) -> Self {
        match status {
            CaptureStatus::Idle
            | CaptureStatus::SelectingTarget
            | CaptureStatus::AwaitingFirstConfirm(_) => Self::Idle,
            CaptureStatus::Capturing => Self::Capturing,
            CaptureStatus::PausedByUser | CaptureStatus::PausedMinimized => Self::Paused,
            CaptureStatus::DynamicVideo => Self::DynamicVideo,
            CaptureStatus::ProtectedBlack
            | CaptureStatus::Reconnecting
            | CaptureStatus::Error(_) => Self::ProtectedOrError,
        }
    }

    pub fn label(self) -> &'static str {
        match self {
            Self::Idle => "Idle",
            Self::Capturing => "Capturing",
            Self::Paused => "Paused",
            Self::DynamicVideo => "Dynamic Video",
            Self::ProtectedOrError => "Protected / Error",
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum TrayMenuAction {
    OpenMain,
    BindWindow,
    StartCapture,
    PauseCapture,
    ResumeCapture,
    StopCapture,
    ManualSnapshot,
    OpenGallery,
    OpenSessionFolder,
    ExportPdf,
    OpenSettings,
    Exit,
}

#[cfg(windows)]
#[derive(Debug)]
pub struct OwnedIcon {
    handle: HICON,
}

#[cfg(windows)]
impl OwnedIcon {
    pub fn handle(&self) -> HICON {
        self.handle
    }

    pub fn is_valid(&self) -> bool {
        !self.handle.is_invalid()
    }
}

#[cfg(windows)]
impl Drop for OwnedIcon {
    fn drop(&mut self) {
        if !self.handle.is_invalid() {
            // SAFETY: `self.handle` is an `HICON` owned exclusively by `OwnedIcon`.
            unsafe {
                let _ = DestroyIcon(self.handle);
            }
            self.handle = HICON::default();
        }
    }
}

#[cfg(windows)]
pub fn create_status_hicon(kind: TrayIconKind) -> Result<OwnedIcon> {
    const SIZE: i32 = 32;
    let bmi = BITMAPINFO {
        bmiHeader: BITMAPINFOHEADER {
            biSize: std::mem::size_of::<BITMAPINFOHEADER>() as u32,
            biWidth: SIZE,
            biHeight: -SIZE, // top-down
            biPlanes: 1,
            biBitCount: 32,
            biCompression: BI_RGB.0,
            ..Default::default()
        },
        ..Default::default()
    };

    let mut bits_ptr: *mut c_void = core::ptr::null_mut();
    // SAFETY: Creates a 32x32 32-bpp DIB section for the icon color bitmap.
    let color_bmp: HBITMAP = unsafe {
        CreateDIBSection(None, &bmi, DIB_RGB_COLORS, &mut bits_ptr, None, 0).map_err(|e| {
            MeetingCaptureError::Win32(format!("CreateDIBSection for tray HICON failed: {e}"))
        })?
    };
    let _color_guard = OwnedGdiObject(color_bmp.into());

    if bits_ptr.is_null() {
        return Err(MeetingCaptureError::Win32(
            "CreateDIBSection returned null pixel pointer".into(),
        ));
    }

    let (bg_r, bg_g, bg_b) = match kind {
        TrayIconKind::Idle => (82u8, 98u8, 122u8),
        TrayIconKind::Capturing => (22u8, 163u8, 74u8),
        TrayIconKind::Paused => (217u8, 119u8, 6u8),
        TrayIconKind::DynamicVideo => (2u8, 132u8, 199u8),
        TrayIconKind::ProtectedOrError => (220u8, 38u8, 38u8),
    };

    // SAFETY: `bits_ptr` points to 32 * 32 * 4 bytes.
    let pixels =
        unsafe { std::slice::from_raw_parts_mut(bits_ptr as *mut u8, (SIZE * SIZE * 4) as usize) };

    render_badge_pixels(pixels, SIZE as usize, kind, (bg_r, bg_g, bg_b));

    // SAFETY: Creates a zero-initialized 1-bpp AND mask bitmap (WORD-aligned scanlines);
    // per-pixel alpha in the 32-bpp color DIB defines transparency.
    let mask_bits = [0u8; ((SIZE * SIZE) / 8) as usize];
    let mask_bmp = unsafe { CreateBitmap(SIZE, SIZE, 1, 1, Some(mask_bits.as_ptr().cast())) };
    if mask_bmp.is_invalid() {
        return Err(MeetingCaptureError::Win32(
            "CreateBitmap mask for tray HICON failed".into(),
        ));
    }
    let _mask_guard = OwnedGdiObject(mask_bmp.into());

    let icon_info = ICONINFO {
        fIcon: TRUE,
        xHotspot: 0,
        yHotspot: 0,
        hbmMask: mask_bmp,
        hbmColor: color_bmp,
    };

    // SAFETY: `icon_info` holds valid temporary GDI bitmaps which are freed when guards drop.
    let hicon = unsafe {
        CreateIconIndirect(&icon_info).map_err(|e| {
            MeetingCaptureError::Win32(format!("CreateIconIndirect failed for {kind:?}: {e}"))
        })?
    };
    if hicon.is_invalid() {
        return Err(MeetingCaptureError::Win32(format!(
            "CreateIconIndirect returned invalid HICON for {kind:?}"
        )));
    }

    Ok(OwnedIcon { handle: hicon })
}

#[cfg(windows)]
fn rounded_rect_sdf(px: f32, py: f32, cx: f32, cy: f32, half_w: f32, half_h: f32, r: f32) -> f32 {
    let qx = (px - cx).abs() - (half_w - r);
    let qy = (py - cy).abs() - (half_h - r);
    let outside = qx.max(0.0).hypot(qy.max(0.0));
    let inside = qx.max(qy).min(0.0);
    outside + inside - r
}

#[cfg(windows)]
fn blend_over(dst: &mut [f32; 4], src_r: f32, src_g: f32, src_b: f32, src_a: f32) {
    let a = src_a.clamp(0.0, 1.0);
    if a <= 0.0 {
        return;
    }
    let out_a = a + dst[3] * (1.0 - a);
    if out_a <= 0.0 {
        *dst = [0.0; 4];
        return;
    }
    dst[0] = (src_r * a + dst[0] * dst[3] * (1.0 - a)) / out_a;
    dst[1] = (src_g * a + dst[1] * dst[3] * (1.0 - a)) / out_a;
    dst[2] = (src_b * a + dst[2] * dst[3] * (1.0 - a)) / out_a;
    dst[3] = out_a;
}

#[cfg(windows)]
fn render_badge_pixels(pixels: &mut [u8], size: usize, kind: TrayIconKind, bg: (u8, u8, u8)) {
    let scale = size as f32 / 32.0;
    let badge_cx = 23.0 * scale;
    let badge_cy = 23.0 * scale;
    let badge_ring_r = 8.4 * scale;
    let badge_inner_r = 6.6 * scale;

    for y in 0..size {
        for x in 0..size {
            let px = x as f32 + 0.5;
            let py = y as f32 + 0.5;
            let mut col = [0.0f32; 4]; // straight RGBA in 0..255 (alpha 0..1)

            // 1. MeetingCapture cobalt rounded-square tile matching assets/app.svg
            let tile_d = rounded_rect_sdf(
                px,
                py,
                16.0 * scale,
                16.0 * scale,
                14.0 * scale,
                14.0 * scale,
                6.5 * scale,
            );
            let tile_cov = (0.5 - tile_d).clamp(0.0, 1.0);
            if tile_cov > 0.0 {
                let t = ((px + py) / (64.0 * scale)).clamp(0.0, 1.0);
                let tr = 59.0 * (1.0 - t) + 30.0 * t;
                let tg = 130.0 * (1.0 - t) + 58.0 * t;
                let tb = 246.0 * (1.0 - t) + 138.0 * t;
                blend_over(&mut col, tr, tg, tb, tile_cov);
            }

            // 2. White PPT slide card inside the tile
            let slide_d = rounded_rect_sdf(
                px,
                py,
                15.0 * scale,
                14.5 * scale,
                9.5 * scale,
                7.2 * scale,
                2.2 * scale,
            );
            let slide_cov = (0.5 - slide_d).clamp(0.0, 1.0);
            if slide_cov > 0.0 {
                blend_over(&mut col, 255.0, 255.0, 255.0, slide_cov);
            }

            // 3. Slide header bar & content lines
            let header_d = rounded_rect_sdf(
                px,
                py,
                13.5 * scale,
                10.6 * scale,
                5.8 * scale,
                1.4 * scale,
                0.9 * scale,
            );
            let header_cov = (0.5 - header_d).clamp(0.0, 1.0);
            if header_cov > 0.0 {
                blend_over(&mut col, 37.0, 99.0, 235.0, header_cov);
            }

            let line1_d = rounded_rect_sdf(
                px,
                py,
                12.0 * scale,
                14.8 * scale,
                4.2 * scale,
                0.95 * scale,
                0.6 * scale,
            );
            let line1_cov = (0.5 - line1_d).clamp(0.0, 1.0);
            if line1_cov > 0.0 {
                blend_over(&mut col, 100.0, 116.0, 139.0, line1_cov);
            }

            let line2_d = rounded_rect_sdf(
                px,
                py,
                11.0 * scale,
                18.0 * scale,
                3.2 * scale,
                0.95 * scale,
                0.6 * scale,
            );
            let line2_cov = (0.5 - line2_d).clamp(0.0, 1.0);
            if line2_cov > 0.0 {
                blend_over(&mut col, 148.0, 163.0, 184.0, line2_cov);
            }

            // 4. Bottom-right live status badge (white ring + status color + glyph)
            let dx = px - badge_cx;
            let dy = py - badge_cy;
            let dist = dx.hypot(dy);
            let ring_cov = (badge_ring_r + 0.5 - dist).clamp(0.0, 1.0);
            if ring_cov > 0.0 {
                blend_over(&mut col, 255.0, 255.0, 255.0, ring_cov);
            }

            let inner_cov = (badge_inner_r + 0.5 - dist).clamp(0.0, 1.0);
            if inner_cov > 0.0 {
                blend_over(
                    &mut col,
                    f32::from(bg.0),
                    f32::from(bg.1),
                    f32::from(bg.2),
                    inner_cov,
                );

                let ndx = dx / scale;
                let ndy = dy / scale;
                let ndist = dist / scale;
                let in_glyph = match kind {
                    TrayIconKind::Idle => (2.1..=3.8).contains(&ndist),
                    TrayIconKind::Capturing => ndist <= 3.0,
                    TrayIconKind::Paused => (1.0..=2.7).contains(&ndx.abs()) && ndy.abs() <= 3.1,
                    TrayIconKind::DynamicVideo => {
                        (-2.0..=3.0).contains(&ndx) && ndy.abs() <= (3.0 - ndx) * 0.65
                    }
                    TrayIconKind::ProtectedOrError => {
                        (ndx.abs() <= 1.0 && (-3.4..=0.7).contains(&ndy))
                            || (ndx.abs() <= 1.0 && (1.8..=3.4).contains(&ndy))
                    }
                };
                if in_glyph {
                    blend_over(&mut col, 255.0, 255.0, 255.0, inner_cov);
                }
            }

            let idx = (y * size + x) * 4;
            let a = (col[3] * 255.0).round().clamp(0.0, 255.0) as u8;
            // Win32 32-bpp HICON expects BGRA premultiplied alpha bytes.
            let premul = col[3].clamp(0.0, 1.0);
            pixels[idx] = (col[2] * premul).round().clamp(0.0, 255.0) as u8;
            pixels[idx + 1] = (col[1] * premul).round().clamp(0.0, 255.0) as u8;
            pixels[idx + 2] = (col[0] * premul).round().clamp(0.0, 255.0) as u8;
            pixels[idx + 3] = a;
        }
    }
}

/// Manages the Win32 notification area (`Shell_NotifyIconW`) tray icon and context menu.
#[cfg(windows)]
pub struct TrayIcon {
    owner_hwnd: HWND,
    icons: HashMap<TrayIconKind, OwnedIcon>,
    current_kind: TrayIconKind,
    active_gpu: ActiveGpuBackend,
    language: Language,
    tooltip: String,
    recording: crate::AudioMode,
    added: bool,
}

#[cfg(windows)]
impl TrayIcon {
    pub fn new(owner_hwnd: HWND, initial_status: &CaptureStatus) -> Result<Self> {
        Self::new_with_language(owner_hwnd, initial_status, Language::default())
    }

    pub fn new_with_language(
        owner_hwnd: HWND,
        initial_status: &CaptureStatus,
        language: Language,
    ) -> Result<Self> {
        let mut icons = HashMap::with_capacity(5);
        for kind in [
            TrayIconKind::Idle,
            TrayIconKind::Capturing,
            TrayIconKind::Paused,
            TrayIconKind::DynamicVideo,
            TrayIconKind::ProtectedOrError,
        ] {
            icons.insert(kind, create_status_hicon(kind)?);
        }

        let current_kind = TrayIconKind::from_status(initial_status);
        let active_gpu = ActiveGpuBackend::None;
        let tooltip = format_tray_tooltip(language, initial_status, active_gpu);

        let mut tray = Self {
            owner_hwnd,
            icons,
            current_kind,
            active_gpu,
            language,
            tooltip,
            recording: crate::AudioMode::Off,
            added: false,
        };
        if let Err(err) = tray.add_to_shell() {
            tracing::warn!(
                error = %err,
                "Shell_NotifyIconW(NIM_ADD) failed; continuing without active shell tray icon"
            );
        }
        Ok(tray)
    }

    pub fn is_shell_attached(&self) -> bool {
        self.added
    }

    pub fn current_kind(&self) -> TrayIconKind {
        self.current_kind
    }

    pub fn language(&self) -> Language {
        self.language
    }

    pub fn set_recording(&mut self, mode: crate::AudioMode, status: &CaptureStatus) {
        self.recording = mode;
        self.refresh_tooltip(status);
        self.sync_shell_icon();
    }

    fn refresh_tooltip(&mut self, status: &CaptureStatus) {
        self.tooltip = format_tray_tooltip(self.language, status, self.active_gpu);
        let prefix = match (self.language, self.recording) {
            (_, crate::AudioMode::Off) => return,
            (Language::ZhCn, crate::AudioMode::System) => "正在录制系统声音",
            (Language::ZhCn, crate::AudioMode::SystemAndMic) => "正在录制系统声音和麦克风",
            (Language::EnUs, crate::AudioMode::System) => "Recording system audio",
            (Language::EnUs, crate::AudioMode::SystemAndMic) => {
                "Recording system audio and microphone"
            }
        };
        self.tooltip = format!("{prefix}\n{}", self.tooltip);
    }

    pub fn set_language(&mut self, language: Language, status: &CaptureStatus) {
        self.language = language;
        self.refresh_tooltip(status);
        self.sync_shell_icon();
    }

    pub fn update_status(&mut self, status: &CaptureStatus) {
        self.current_kind = TrayIconKind::from_status(status);
        self.refresh_tooltip(status);
        self.sync_shell_icon();
    }

    pub fn update_active_gpu(&mut self, status: &CaptureStatus, active_gpu: ActiveGpuBackend) {
        self.active_gpu = active_gpu;
        self.refresh_tooltip(status);
        self.sync_shell_icon();
    }

    /// Re-registers the tray icon after Windows `explorer.exe` restarts (`TaskbarCreated`).
    pub fn readd_to_shell(&mut self) {
        self.added = false;
        if let Err(err) = self.add_to_shell() {
            tracing::warn!(error = %err, "Failed to re-add tray icon on TaskbarCreated");
        }
    }

    fn sync_shell_icon(&mut self) {
        if self.added {
            if self.modify_in_shell().is_err() {
                self.added = false;
                let _ = self.add_to_shell();
            }
        } else {
            let _ = self.add_to_shell();
        }
    }

    pub fn show_balloon(&self, title: &str, body: &str, is_error: bool) {
        if !self.added {
            return;
        }
        let mut nid = self.build_notify_data();
        nid.uFlags |= NIF_INFO;
        nid.dwInfoFlags = if is_error { NIIF_ERROR } else { NIIF_INFO };

        copy_utf16_z_truncated(&mut nid.szInfoTitle, title);
        copy_utf16_z_truncated(&mut nid.szInfo, body);

        // SAFETY: `nid` holds valid null-terminated UTF-16 strings for `NIM_MODIFY` balloon tip.
        unsafe {
            let _ = Shell_NotifyIconW(NIM_MODIFY, &nid);
        }
    }

    pub fn show_context_menu(&self, status: &CaptureStatus) -> Option<TrayMenuAction> {
        Self::show_context_menu_for_hwnd(self.owner_hwnd, status, self.language)
    }

    pub fn show_context_menu_for_hwnd(
        owner_hwnd: HWND,
        status: &CaptureStatus,
        language: Language,
    ) -> Option<TrayMenuAction> {
        // SAFETY: Creates a popup menu, positions it at the cursor, and uses the
        // `SetForegroundWindow` + `WM_NULL` Win32 tray workaround so clicking outside dismisses it.
        unsafe {
            let Ok(hmenu) = CreatePopupMenu() else {
                return None;
            };

            const ID_OPEN_MAIN: u32 = 1000;
            const ID_BIND: u32 = 1001;
            const ID_START: u32 = 1002;
            const ID_PAUSE: u32 = 1003;
            const ID_RESUME: u32 = 1004;
            const ID_STOP: u32 = 1005;
            const ID_SNAPSHOT: u32 = 1006;
            const ID_GALLERY: u32 = 1007;
            const ID_FOLDER: u32 = 1008;
            const ID_EXPORT_PDF: u32 = 1009;
            const ID_SETTINGS: u32 = 1010;
            const ID_EXIT: u32 = 1011;

            let s = tr(language);
            let append = |id: u32, label: &str, disabled: bool| {
                let wide = utf16_null(label);
                let flags = if disabled {
                    MF_STRING | MF_GRAYED
                } else {
                    MF_STRING
                };
                let _ = AppendMenuW(
                    hmenu,
                    flags,
                    id as usize,
                    windows::core::PCWSTR(wide.as_ptr()),
                );
            };

            append(ID_OPEN_MAIN, s.tray_open_main, false);
            let _ = AppendMenuW(hmenu, MF_SEPARATOR, 0, windows::core::PCWSTR::null());
            append(ID_BIND, s.tray_bind_window, false);
            match status {
                CaptureStatus::Idle
                | CaptureStatus::SelectingTarget
                | CaptureStatus::AwaitingFirstConfirm(_)
                | CaptureStatus::Error(_) => {
                    append(ID_START, s.tray_start, false);
                }
                CaptureStatus::PausedByUser | CaptureStatus::PausedMinimized => {
                    append(ID_RESUME, s.tray_resume, false);
                    append(ID_STOP, s.tray_stop, false);
                }
                CaptureStatus::Capturing
                | CaptureStatus::DynamicVideo
                | CaptureStatus::ProtectedBlack
                | CaptureStatus::Reconnecting => {
                    append(ID_PAUSE, s.tray_pause, false);
                    append(ID_STOP, s.tray_stop, false);
                }
            }

            let can_snapshot = matches!(
                status,
                CaptureStatus::Capturing
                    | CaptureStatus::DynamicVideo
                    | CaptureStatus::ProtectedBlack
                    | CaptureStatus::PausedByUser
            );
            append(ID_SNAPSHOT, s.tray_snapshot, !can_snapshot);
            let _ = AppendMenuW(hmenu, MF_SEPARATOR, 0, windows::core::PCWSTR::null());
            append(ID_GALLERY, s.nav_gallery, false);
            append(ID_FOLDER, s.tray_open_folder, false);
            append(ID_EXPORT_PDF, s.tray_export_pdf, false);
            append(ID_SETTINGS, s.tray_settings, false);
            let _ = AppendMenuW(hmenu, MF_SEPARATOR, 0, windows::core::PCWSTR::null());
            append(ID_EXIT, s.tray_exit, false);

            let mut pt = POINT::default();
            let _ = GetCursorPos(&mut pt);

            // Standard Win32 tray menu convention on our own hidden host HWND (never activates target).
            let _ = SetForegroundWindow(owner_hwnd);
            let cmd = TrackPopupMenu(
                hmenu,
                TPM_RETURNCMD | TPM_RIGHTBUTTON | TPM_LEFTALIGN | TPM_BOTTOMALIGN,
                pt.x,
                pt.y,
                Some(0),
                owner_hwnd,
                None,
            );
            let _ = PostMessageW(Some(owner_hwnd), WM_NULL, WPARAM(0), LPARAM(0));
            let _ = DestroyMenu(hmenu);

            match cmd.0 as u32 {
                ID_OPEN_MAIN => Some(TrayMenuAction::OpenMain),
                ID_BIND => Some(TrayMenuAction::BindWindow),
                ID_START => Some(TrayMenuAction::StartCapture),
                ID_PAUSE => Some(TrayMenuAction::PauseCapture),
                ID_RESUME => Some(TrayMenuAction::ResumeCapture),
                ID_STOP => Some(TrayMenuAction::StopCapture),
                ID_SNAPSHOT => Some(TrayMenuAction::ManualSnapshot),
                ID_GALLERY => Some(TrayMenuAction::OpenGallery),
                ID_FOLDER => Some(TrayMenuAction::OpenSessionFolder),
                ID_EXPORT_PDF => Some(TrayMenuAction::ExportPdf),
                ID_SETTINGS => Some(TrayMenuAction::OpenSettings),
                ID_EXIT => Some(TrayMenuAction::Exit),
                _ => None,
            }
        }
    }

    fn build_notify_data(&self) -> NOTIFYICONDATAW {
        let mut nid = NOTIFYICONDATAW {
            cbSize: std::mem::size_of::<NOTIFYICONDATAW>() as u32,
            hWnd: self.owner_hwnd,
            uID: TRAY_ICON_UID,
            uFlags: NIF_MESSAGE | NIF_ICON | NIF_TIP,
            uCallbackMessage: WM_APP_TRAY_CALLBACK,
            hIcon: self
                .icons
                .get(&self.current_kind)
                .map(|i| i.handle())
                .unwrap_or_default(),
            ..Default::default()
        };
        copy_utf16_z_truncated(&mut nid.szTip, &self.tooltip);
        nid
    }

    fn add_to_shell(&mut self) -> Result<()> {
        let nid = self.build_notify_data();
        // SAFETY: `nid` is initialized with `cbSize` and valid `hWnd` / `hIcon`.
        let ok = unsafe { Shell_NotifyIconW(NIM_ADD, &nid).as_bool() };
        if !ok {
            return Err(MeetingCaptureError::Win32(
                "Shell_NotifyIconW(NIM_ADD) failed".into(),
            ));
        }
        self.added = true;
        Ok(())
    }

    fn modify_in_shell(&self) -> Result<()> {
        let nid = self.build_notify_data();
        // SAFETY: `nid` updates an already-added tray icon.
        let ok = unsafe { Shell_NotifyIconW(NIM_MODIFY, &nid).as_bool() };
        if !ok {
            return Err(MeetingCaptureError::Win32(
                "Shell_NotifyIconW(NIM_MODIFY) failed".into(),
            ));
        }
        Ok(())
    }
}

#[cfg(windows)]
impl Drop for TrayIcon {
    fn drop(&mut self) {
        if self.added {
            let nid = NOTIFYICONDATAW {
                cbSize: std::mem::size_of::<NOTIFYICONDATAW>() as u32,
                hWnd: self.owner_hwnd,
                uID: TRAY_ICON_UID,
                ..Default::default()
            };
            // SAFETY: Removes tray icon before `OwnedIcon` entries are dropped.
            unsafe {
                let _ = Shell_NotifyIconW(NIM_DELETE, &nid);
            }
            self.added = false;
        }
        self.icons.clear();
    }
}
