#[cfg(windows)]
use crate::config::types::{Language, MeetingCaptureError, PixelFormat, RawImageFrame, Result};
#[cfg(windows)]
use core::ffi::c_void;
#[cfg(windows)]
use std::path::Path;
#[cfg(windows)]
use std::path::PathBuf;
#[cfg(windows)]
use std::rc::Rc;
#[cfg(windows)]
use std::sync::OnceLock;
#[cfg(windows)]
use windows::Win32::Foundation::{GlobalFree, HGLOBAL, HINSTANCE, HWND, LPARAM, RECT, WPARAM};
#[cfg(windows)]
use windows::Win32::Graphics::Dwm::{DWMWINDOWATTRIBUTE, DwmSetWindowAttribute};
#[cfg(windows)]
use windows::Win32::Graphics::Gdi::{
    BI_RGB, BITMAPINFO, BITMAPINFOHEADER, CreateDIBSection, CreateFontW, DIB_RGB_COLORS,
    DeleteObject, FONT_CHARSET, FONT_CLIP_PRECISION, FONT_OUTPUT_PRECISION, FONT_QUALITY, HBITMAP,
    HGDIOBJ,
};
#[cfg(windows)]
use windows::Win32::System::Com::{CLSCTX_INPROC_SERVER, CoCreateInstance, CoTaskMemFree};
#[cfg(windows)]
use windows::Win32::System::DataExchange::{
    CloseClipboard, EmptyClipboard, OpenClipboard, SetClipboardData,
};
#[cfg(windows)]
use windows::Win32::System::LibraryLoader::GetModuleHandleW;
#[cfg(windows)]
use windows::Win32::System::Memory::{GMEM_MOVEABLE, GlobalAlloc, GlobalLock, GlobalUnlock};
#[cfg(windows)]
const CF_DIB_FORMAT: u32 = 8;
#[cfg(windows)]
use windows::Win32::System::Threading::GetCurrentProcessId;
#[cfg(windows)]
use windows::Win32::UI::Controls::Dialogs::{
    GetSaveFileNameW, OFN_NOCHANGEDIR, OFN_OVERWRITEPROMPT, OFN_PATHMUSTEXIST, OPENFILENAMEW,
};
#[cfg(windows)]
use windows::Win32::UI::Controls::{
    ICC_LISTVIEW_CLASSES, ICC_STANDARD_CLASSES, INITCOMMONCONTROLSEX, InitCommonControlsEx,
};
#[cfg(windows)]
use windows::Win32::UI::HiDpi::AdjustWindowRectExForDpi;
#[cfg(windows)]
use windows::Win32::UI::Shell::{
    FOS_FORCEFILESYSTEM, FOS_PICKFOLDERS, FileOpenDialog, IFileOpenDialog, SIGDN_FILESYSPATH,
    ShellExecuteW,
};
#[cfg(windows)]
use windows::Win32::UI::WindowsAndMessaging::{
    AdjustWindowRectEx, CREATESTRUCTW, EnumWindows, GWL_STYLE, GWLP_USERDATA, GetClassNameW,
    GetSystemMetrics, GetWindowLongPtrW, GetWindowLongW, GetWindowTextLengthW, GetWindowTextW,
    GetWindowThreadProcessId, HICON, IMAGE_ICON, IsIconic, IsWindowVisible, LR_DEFAULTCOLOR,
    LR_SHARED, LoadImageW, PostMessageW, PostQuitMessage, SM_CXICON, SM_CXSMICON, SM_CYICON,
    SM_CYSMICON, SMTO_ABORTIFHUNG, SW_RESTORE, SW_SHOW, SW_SHOWNORMAL, SWP_FRAMECHANGED,
    SWP_NOACTIVATE, SWP_NOMOVE, SWP_NOSIZE, SWP_NOZORDER, SendMessageTimeoutW, SendMessageW,
    SetForegroundWindow, SetWindowDisplayAffinity, SetWindowLongPtrW, SetWindowPos, SetWindowTextW,
    ShowWindow, WDA_EXCLUDEFROMCAPTURE, WINDOW_EX_STYLE, WINDOW_STYLE, WM_CLOSE, WM_GETTEXT,
    WM_SETFONT, WS_CAPTION, WS_CHILD,
};
#[cfg(windows)]
use windows::core::{BOOL, PCWSTR, PWSTR};

#[cfg(windows)]
pub fn utf16_null(s: &str) -> Vec<u16> {
    let mut wide: Vec<u16> = s.encode_utf16().collect();
    wide.push(0);
    wide
}

/// Copies `s` into `dst` as a NUL-terminated UTF-16 string, truncating on Unicode scalar
/// boundaries so UTF-16 surrogate pairs are never split across the buffer limit.
pub fn copy_utf16_z_truncated(dst: &mut [u16], s: &str) {
    if dst.is_empty() {
        return;
    }
    let limit = dst.len() - 1;
    let mut written = 0usize;
    let mut buf = [0u16; 2];
    for ch in s.chars() {
        let units = ch.encode_utf16(&mut buf);
        if written + units.len() > limit {
            break;
        }
        dst[written..written + units.len()].copy_from_slice(units);
        written += units.len();
    }
    dst[written] = 0;
}

/// Stack-allocated transfer envelope passed via `CreateWindowExW`'s `lpCreateParams` so
/// `WM_NCCREATE` moves an owned `Rc<T>` into `GWLP_USERDATA` with zero leaks or double-frees
/// regardless of whether `CreateWindowExW` fails before or after `WM_NCCREATE`.
#[cfg(windows)]
pub struct WndCreateParams<T>(Option<Rc<T>>);

#[cfg(windows)]
impl<T> WndCreateParams<T> {
    pub fn new(state: &Rc<T>) -> Self {
        Self(Some(Rc::clone(state)))
    }

    pub fn as_lparam(&mut self) -> *const c_void {
        (self as *mut Self).cast::<c_void>()
    }
}

/// Installs the `Rc<T>` from `WndCreateParams<T>` into `hwnd`'s `GWLP_USERDATA` during `WM_NCCREATE`.
///
/// # Safety
/// Must be called during `WM_NCCREATE` for a window created with `WndCreateParams<T>::as_lparam()`.
#[cfg(windows)]
pub unsafe fn wnd_nccreate_install_rc<T>(hwnd: HWND, lparam: LPARAM) {
    if lparam.0 == 0 {
        return;
    }
    // SAFETY: Non-null `lparam` in `WM_NCCREATE` points to a valid `CREATESTRUCTW`.
    unsafe {
        let cs = &*(lparam.0 as *const CREATESTRUCTW);
        if !cs.lpCreateParams.is_null() {
            let params = &mut *(cs.lpCreateParams as *mut WndCreateParams<T>);
            if let Some(rc) = params.0.take() {
                let raw = Rc::into_raw(rc) as isize;
                let prev = SetWindowLongPtrW(hwnd, GWLP_USERDATA, raw);
                if prev != 0 {
                    // Defensive: reclaim any previous Rc if WM_NCCREATE were ever re-sent.
                    drop(Rc::from_raw(prev as *const T));
                }
            }
        }
    }
}

/// Pins a strong `Rc<T>` clone from `hwnd`'s `GWLP_USERDATA` for the duration of a `wnd_proc` call
/// so nested modal loops or re-entrant `DestroyWindow` calls can never cause use-after-free.
///
/// # Safety
/// `hwnd`'s `GWLP_USERDATA` must either be 0 or a raw pointer created via `wnd_nccreate_install_rc::<T>`.
#[cfg(windows)]
pub unsafe fn wnd_pin_rc<T>(hwnd: HWND) -> Option<Rc<T>> {
    // SAFETY: Reads `GWLP_USERDATA` and increments the strong count while `GWLP_USERDATA` owns one.
    unsafe {
        let ptr = GetWindowLongPtrW(hwnd, GWLP_USERDATA) as *const T;
        if ptr.is_null() {
            return None;
        }
        Rc::increment_strong_count(ptr);
        Some(Rc::from_raw(ptr))
    }
}

/// Clears `GWLP_USERDATA` and drops the window's owned `Rc<T>` during `WM_NCDESTROY`.
///
/// # Safety
/// Must only be called during `WM_NCDESTROY` for a window initialized via `wnd_nccreate_install_rc::<T>`.
#[cfg(windows)]
pub unsafe fn wnd_ncdestroy_reclaim_rc<T>(hwnd: HWND) {
    // SAFETY: Atomically zeroes `GWLP_USERDATA` on the UI thread and reclaims the stored `Rc<T>`.
    unsafe {
        let raw = SetWindowLongPtrW(hwnd, GWLP_USERDATA, 0) as *const T;
        if !raw.is_null() {
            drop(Rc::from_raw(raw));
        }
    }
}

/// Ensures Win32 Common Controls (ListView, standard controls) are registered once per process.
#[cfg(windows)]
pub fn ensure_common_controls_initialized() {
    static INIT: OnceLock<()> = OnceLock::new();
    INIT.get_or_init(|| {
        let icc = INITCOMMONCONTROLSEX {
            dwSize: std::mem::size_of::<INITCOMMONCONTROLSEX>() as u32,
            dwICC: ICC_LISTVIEW_CLASSES | ICC_STANDARD_CLASSES,
        };
        // SAFETY: Standard one-time Common Controls initialization.
        unsafe {
            let _ = InitCommonControlsEx(&icc);
        }
    });
}

/// Converts a desired logical client size `(client_w, client_h)` at `dpi` into outer window bounds.
#[cfg(windows)]
pub fn adjust_window_size_for_dpi(
    client_w: i32,
    client_h: i32,
    style: WINDOW_STYLE,
    ex_style: WINDOW_EX_STYLE,
    dpi: u32,
) -> (i32, i32) {
    let eff_dpi = dpi.max(96);
    let mut rc = RECT {
        left: 0,
        top: 0,
        right: crate::ui::dpi::scale_for_dpi(client_w.max(1), eff_dpi).max(1),
        bottom: crate::ui::dpi::scale_for_dpi(client_h.max(1), eff_dpi).max(1),
    };
    // SAFETY: `AdjustWindowRectExForDpi` / `AdjustWindowRectEx` operate purely on stack `RECT`.
    unsafe {
        if AdjustWindowRectExForDpi(&mut rc, style, false, ex_style, eff_dpi).is_err() {
            let _ = AdjustWindowRectEx(&mut rc, style, false, ex_style);
        }
    }
    ((rc.right - rc.left).max(1), (rc.bottom - rc.top).max(1))
}

/// Win32 resource ID assigned by `winres` (`1 ICON "..."`) for the embedded application icon.
pub const APP_ICON_RESOURCE_ID: u16 = 1;

#[cfg(windows)]
pub fn get_module_instance() -> HINSTANCE {
    // SAFETY: `GetModuleHandleW(None)` retrieves the current module handle.
    unsafe { GetModuleHandleW(None).map(Into::into).unwrap_or_default() }
}

/// Loads the embedded large and small application icons (`RT_GROUP_ICON` #1) from the module
/// using `LR_SHARED` so Windows owns the cached handles with zero per-window resource leaks.
#[cfg(windows)]
pub fn load_app_icons(hinstance: HINSTANCE) -> (HICON, HICON) {
    // SAFETY: `GetSystemMetrics` and `LoadImageW` with `LR_SHARED` are safe for a valid module
    // handle. When invoked from a test harness binary without embedded resources, `LoadImageW`
    // gracefully returns an error and we fall back to `HICON::default()`.
    unsafe {
        let cx_big = GetSystemMetrics(SM_CXICON).max(32);
        let cy_big = GetSystemMetrics(SM_CYICON).max(32);
        let cx_small = GetSystemMetrics(SM_CXSMICON).max(16);
        let cy_small = GetSystemMetrics(SM_CYSMICON).max(16);
        let res_id = PCWSTR(usize::from(APP_ICON_RESOURCE_ID) as *const u16);
        let flags = LR_DEFAULTCOLOR | LR_SHARED;

        let big = LoadImageW(Some(hinstance), res_id, IMAGE_ICON, cx_big, cy_big, flags)
            .map(|h| HICON(h.0))
            .unwrap_or_default();
        let small = LoadImageW(
            Some(hinstance),
            res_id,
            IMAGE_ICON,
            cx_small,
            cy_small,
            flags,
        )
        .map(|h| HICON(h.0))
        .unwrap_or_default();
        (big, small)
    }
}

#[cfg(windows)]
pub fn get_window_text(hwnd: HWND) -> String {
    if hwnd.0.is_null() {
        return String::new();
    }
    // SAFETY: `GetWindowTextLengthW` and `GetWindowTextW` read into a stack/heap buffer.
    unsafe {
        let len = GetWindowTextLengthW(hwnd);
        if len <= 0 {
            return String::new();
        }
        let mut buf = vec![0u16; (len as usize) + 2];
        let copied = GetWindowTextW(hwnd, &mut buf);
        if copied <= 0 {
            String::new()
        } else {
            String::from_utf16_lossy(&buf[..copied as usize])
        }
    }
}

#[cfg(windows)]
pub fn get_window_text_nonblocking(hwnd: HWND, timeout_ms: u32) -> String {
    if hwnd.0.is_null() {
        return String::new();
    }
    let mut buf = [0u16; 512];
    let mut result_len: usize = 0;
    // SAFETY: `SendMessageTimeoutW` with `SMTO_ABORTIFHUNG` avoids blocking the UI thread if `hwnd` is hung.
    let ok = unsafe {
        SendMessageTimeoutW(
            hwnd,
            WM_GETTEXT,
            WPARAM(buf.len()),
            LPARAM(buf.as_mut_ptr() as isize),
            SMTO_ABORTIFHUNG,
            timeout_ms.max(10),
            Some(&mut result_len),
        )
        .0 != 0
    };
    if !ok || result_len == 0 {
        return String::new();
    }
    let end = buf
        .iter()
        .take(result_len.min(buf.len()))
        .position(|&c| c == 0)
        .unwrap_or_else(|| result_len.min(buf.len()));
    String::from_utf16_lossy(&buf[..end])
}

#[cfg(windows)]
pub fn get_window_class_name(hwnd: HWND) -> String {
    if hwnd.0.is_null() {
        return String::new();
    }
    let mut buf = [0u16; 256];
    // SAFETY: `GetClassNameW` reads kernel class metadata into `buf` without sending window messages.
    let copied = unsafe { GetClassNameW(hwnd, &mut buf) };
    if copied <= 0 {
        String::new()
    } else {
        String::from_utf16_lossy(&buf[..copied as usize])
    }
}

#[cfg(windows)]
fn is_auxiliary_owned_window_class(class_name: &str) -> bool {
    matches!(
        class_name,
        "MeetingCaptureBridgeClass"
            | "MeetingCaptureUiHostClass"
            | "MeetingCaptureFloatingBarClass"
            | "MeetingCaptureRoiOverlayClass"
            | "MeetingCaptureCrosshairClass"
            | "MeetingCaptureWindowPickerClass"
            | "MeetingCaptureSettingsDialogClass"
            | "MeetingCaptureHistoryGalleryClass"
            | "MeetingCapturePreviewPanelClass"
            | "#32770"
            | "tooltips_class32"
            | "IME"
            | "MSCTFIME UI"
            | "CicLoaderWndClass"
            | "MS_WebcheckMonitor"
            | "GDI+ Hook Window Class"
    )
}

#[cfg(windows)]
unsafe fn is_current_process_main_window_candidate(hwnd: HWND) -> bool {
    // SAFETY: Caller passes a valid top-level window enumerated by `EnumWindows`.
    unsafe {
        let style = GetWindowLongW(hwnd, GWL_STYLE) as u32;
        if (style & WS_CHILD.0) != 0 {
            return false;
        }
        // `WS_CAPTION` is a compound flag (`WS_BORDER | WS_DLGFRAME`), so check exact mask!
        if (style & WS_CAPTION.0) != WS_CAPTION.0 {
            return false;
        }
        let cls = get_window_class_name(hwnd);
        !is_auxiliary_owned_window_class(&cls)
    }
}

#[cfg(windows)]
pub fn set_window_text(hwnd: HWND, text: &str) {
    if hwnd.0.is_null() {
        return;
    }
    let wide = utf16_null(text);
    // SAFETY: `wide` is null-terminated and lives across `SetWindowTextW`.
    unsafe {
        let _ = SetWindowTextW(hwnd, PCWSTR(wide.as_ptr()));
    }
}

#[cfg(windows)]
pub fn apply_exclude_from_capture(hwnd: HWND) {
    if hwnd.0.is_null() {
        return;
    }
    // Best-effort: unsupported on Windows builds < 2004; ignore errors cleanly.
    // SAFETY: `hwnd` is a valid top-level window owned by our process.
    unsafe {
        let _ = SetWindowDisplayAffinity(hwnd, WDA_EXCLUDEFROMCAPTURE);
    }
}

#[cfg(windows)]
#[derive(Debug)]
pub struct OwnedGdiObject(pub HGDIOBJ);

#[cfg(windows)]
impl OwnedGdiObject {
    pub fn is_valid(&self) -> bool {
        !self.0.is_invalid()
    }
}

#[cfg(windows)]
impl Drop for OwnedGdiObject {
    fn drop(&mut self) {
        if !self.0.is_invalid() {
            // SAFETY: `self.0` is a GDI object owned exclusively by this wrapper.
            unsafe {
                let _ = DeleteObject(self.0);
            }
            self.0 = HGDIOBJ::default();
        }
    }
}

#[cfg(windows)]
pub fn create_ui_font(dpi: u32, logical_px: i32, bold: bool) -> OwnedGdiObject {
    let scaled_height = -crate::ui::dpi::scale_for_dpi(logical_px.abs(), dpi).max(8);
    let weight = if bold { 600 } else { 400 };
    let face = utf16_null("Microsoft YaHei UI");
    // SAFETY: `face` is null-terminated and valid for `CreateFontW`.
    let hfont = unsafe {
        CreateFontW(
            scaled_height,
            0,
            0,
            0,
            weight,
            0,
            0,
            0,
            FONT_CHARSET(1), // DEFAULT_CHARSET
            FONT_OUTPUT_PRECISION(0),
            FONT_CLIP_PRECISION(0),
            FONT_QUALITY(5), // CLEARTYPE_QUALITY
            0,
            PCWSTR(face.as_ptr()),
        )
    };
    OwnedGdiObject(hfont.into())
}

#[cfg(windows)]
pub fn set_control_font(hwnd: HWND, font: &OwnedGdiObject) {
    if !hwnd.0.is_null() && font.is_valid() {
        // SAFETY: `WM_SETFONT` with valid `HFONT` stored in `WPARAM`.
        unsafe {
            let _ = SendMessageW(
                hwnd,
                WM_SETFONT,
                Some(WPARAM(font.0.0 as usize)),
                Some(LPARAM(1)),
            );
        }
    }
}

/// Creates a 32-bpp top-down DIB `HBITMAP` from `RawImageFrame` (`Rgba8` or `Bgra8`).
#[cfg(windows)]
pub fn frame_to_dib_hbitmap(frame: &RawImageFrame) -> Option<OwnedGdiObject> {
    if frame.width == 0 || frame.height == 0 || !frame.is_valid() {
        return None;
    }

    let bmi = BITMAPINFO {
        bmiHeader: BITMAPINFOHEADER {
            biSize: std::mem::size_of::<BITMAPINFOHEADER>() as u32,
            biWidth: frame.width as i32,
            biHeight: -(frame.height as i32), // top-down
            biPlanes: 1,
            biBitCount: 32,
            biCompression: BI_RGB.0,
            ..Default::default()
        },
        ..Default::default()
    };

    let mut bits_ptr: *mut c_void = core::ptr::null_mut();
    // SAFETY: `CreateDIBSection` allocates a top-down 32bpp DIB and returns `bits_ptr`.
    let hbmp: HBITMAP = unsafe {
        match CreateDIBSection(None, &bmi, DIB_RGB_COLORS, &mut bits_ptr, None, 0) {
            Ok(b) => b,
            Err(_) => return None,
        }
    };
    if hbmp.is_invalid() || bits_ptr.is_null() {
        if !hbmp.is_invalid() {
            unsafe {
                let _ = DeleteObject(hbmp.into());
            }
        }
        return None;
    }

    let pixel_count = (frame.width as usize) * (frame.height as usize);
    let byte_len = pixel_count * 4;
    // SAFETY: `bits_ptr` points to `pixel_count * 4` writable bytes owned by `hbmp`.
    let dst = unsafe { std::slice::from_raw_parts_mut(bits_ptr as *mut u8, byte_len) };

    match frame.format {
        PixelFormat::Bgra8 => {
            dst.copy_from_slice(&frame.data);
        }
        PixelFormat::Rgba8 => {
            for (src_px, dst_px) in frame
                .data
                .as_chunks::<4>()
                .0
                .iter()
                .zip(dst.as_chunks_mut::<4>().0.iter_mut())
            {
                dst_px[0] = src_px[2]; // B
                dst_px[1] = src_px[1]; // G
                dst_px[2] = src_px[0]; // R
                dst_px[3] = src_px[3]; // A
            }
        }
    }

    Some(OwnedGdiObject(hbmp.into()))
}

/// Owns an unlocked, movable global allocation until the OS takes ownership.
/// Discarding a superseded background decode also releases its allocation.
#[cfg(windows)]
pub(super) struct ClipboardDib(HGLOBAL);

// SAFETY: GlobalAlloc memory is owned by the process. The constructor unlocks
// it before returning, and ownership moves exclusively to the receiving thread.
#[cfg(windows)]
unsafe impl Send for ClipboardDib {}

#[cfg(windows)]
impl Drop for ClipboardDib {
    fn drop(&mut self) {
        if !self.0.0.is_null() {
            // SAFETY: Only the owner of an unpublished block reaches this path.
            unsafe {
                let _ = GlobalFree(Some(self.0));
            }
        }
    }
}

#[cfg(windows)]
pub(super) fn clipboard_sequence() -> u32 {
    // SAFETY: This reads the change counter only, without clipboard contents.
    unsafe { windows::Win32::System::DataExchange::GetClipboardSequenceNumber() }
}

#[cfg(windows)]
pub(super) enum ClipboardResult {
    Copied,
    Changed,
    Busy,
}

#[cfg(windows)]
impl ClipboardDib {
    pub(super) fn prepare(frame: &RawImageFrame) -> Result<Self> {
        if frame.width == 0
            || frame.height == 0
            || !frame.is_valid()
            || frame.data.len() > u32::MAX as usize
        {
            return Err(MeetingCaptureError::InvalidArgument(
                "Cannot copy empty or invalid image to clipboard".into(),
            ));
        }

        let header_size = std::mem::size_of::<BITMAPINFOHEADER>();
        let pixel_bytes = (frame.width as usize) * (frame.height as usize) * 4;
        let total_size = header_size.checked_add(pixel_bytes).ok_or_else(|| {
            MeetingCaptureError::InvalidArgument("Clipboard image too large".into())
        })?;

        let header = BITMAPINFOHEADER {
            biSize: header_size as u32,
            biWidth: frame.width as i32,
            biHeight: frame.height as i32, // bottom-up DIB for broad CF_DIB compatibility
            biPlanes: 1,
            biBitCount: 32,
            biCompression: BI_RGB.0,
            biSizeImage: pixel_bytes as u32,
            ..Default::default()
        };

        // SAFETY: `GlobalAlloc(GMEM_MOVEABLE)` + `GlobalLock` allocates movable memory for clipboard ownership.
        let hglobal: HGLOBAL = unsafe {
            GlobalAlloc(GMEM_MOVEABLE, total_size).map_err(|e| {
                MeetingCaptureError::Win32(format!("GlobalAlloc for clipboard DIB failed: {e}"))
            })?
        };

        let locked = unsafe { GlobalLock(hglobal) };
        if locked.is_null() {
            unsafe {
                let _ = GlobalFree(Some(hglobal));
            }
            return Err(MeetingCaptureError::Win32(
                "GlobalLock failed for clipboard DIB".into(),
            ));
        }

        // SAFETY: `locked` points to `total_size` bytes.
        unsafe {
            core::ptr::copy_nonoverlapping(
                &header as *const BITMAPINFOHEADER as *const u8,
                locked as *mut u8,
                header_size,
            );
            let dst_pixels =
                std::slice::from_raw_parts_mut((locked as *mut u8).add(header_size), pixel_bytes);
            let row_bytes = (frame.width as usize) * 4;
            let h = frame.height as usize;
            for y in 0..h {
                let src_row = &frame.data[y * row_bytes..(y + 1) * row_bytes];
                let dst_row = &mut dst_pixels[(h - 1 - y) * row_bytes..(h - y) * row_bytes];
                match frame.format {
                    PixelFormat::Bgra8 => {
                        for (s, d) in src_row
                            .as_chunks::<4>()
                            .0
                            .iter()
                            .zip(dst_row.as_chunks_mut::<4>().0.iter_mut())
                        {
                            d[0] = s[0];
                            d[1] = s[1];
                            d[2] = s[2];
                            d[3] = 255;
                        }
                    }
                    PixelFormat::Rgba8 => {
                        for (s, d) in src_row
                            .as_chunks::<4>()
                            .0
                            .iter()
                            .zip(dst_row.as_chunks_mut::<4>().0.iter_mut())
                        {
                            d[0] = s[2];
                            d[1] = s[1];
                            d[2] = s[0];
                            d[3] = 255;
                        }
                    }
                }
            }
            let _ = GlobalUnlock(hglobal);
        }

        Ok(Self(hglobal))
    }

    /// Called on the owner thread with no application state borrowed. Check
    /// the sequence under the clipboard lock before replacing any content.
    pub(super) fn try_publish(&mut self, owner: HWND, sequence: u32) -> Result<ClipboardResult> {
        if self.0.0.is_null() || owner.0.is_null() {
            return Err(MeetingCaptureError::Win32(
                "Missing clipboard owner or image".into(),
            ));
        }
        // SAFETY: The HWND belongs to the workbench. Every successful open is
        // paired with CloseClipboard. Only successful publication transfers ownership.
        unsafe {
            if OpenClipboard(Some(owner)).is_err() {
                return Ok(ClipboardResult::Busy);
            }
            let result = if sequence != clipboard_sequence() {
                Ok(ClipboardResult::Changed)
            } else {
                EmptyClipboard()
                    .and_then(|()| {
                        SetClipboardData(
                            CF_DIB_FORMAT,
                            Some(windows::Win32::Foundation::HANDLE(self.0.0)),
                        )
                    })
                    .map(|_| {
                        self.0 = HGLOBAL::default();
                        ClipboardResult::Copied
                    })
                    .map_err(|e| {
                        MeetingCaptureError::Win32(format!(
                            "Could not publish clipboard image: {e}"
                        ))
                    })
            };
            let _ = CloseClipboard();
            result
        }
    }
}

#[cfg(windows)]
pub fn copy_frame_to_clipboard_cf_dib(hwnd_owner: HWND, frame: &RawImageFrame) -> Result<()> {
    let sequence = clipboard_sequence();
    let mut dib = ClipboardDib::prepare(frame)?;
    for attempt in 0..3 {
        match dib.try_publish(hwnd_owner, sequence)? {
            ClipboardResult::Copied => return Ok(()),
            ClipboardResult::Changed => break,
            ClipboardResult::Busy if attempt < 2 => {
                std::thread::sleep(std::time::Duration::from_millis(15))
            }
            ClipboardResult::Busy => break,
        }
    }
    Err(MeetingCaptureError::Win32(
        "Clipboard changed or busy".into(),
    ))
}

#[cfg(test)]
#[test]
fn clipboard_image_is_bottom_up_bgra_without_touching_the_system_clipboard() {
    for format in [PixelFormat::Rgba8, PixelFormat::Bgra8] {
        let frame = RawImageFrame {
            width: 1,
            height: 2,
            format,
            data: vec![10, 20, 30, 0, 40, 50, 60, 90],
        };
        let dib = ClipboardDib::prepare(&frame).unwrap();
        // SAFETY: The allocation is alive and holds the header and two pixels.
        let bytes = unsafe {
            let ptr = GlobalLock(dib.0).cast::<u8>();
            assert!(!ptr.is_null());
            let bytes = ptr
                .add(std::mem::size_of::<BITMAPINFOHEADER>())
                .cast::<[u8; 8]>()
                .read_unaligned();
            let _ = GlobalUnlock(dib.0);
            bytes
        };
        assert_eq!(
            bytes,
            if format == PixelFormat::Rgba8 {
                [60, 50, 40, 255, 30, 20, 10, 255]
            } else {
                [40, 50, 60, 255, 10, 20, 30, 255]
            }
        );
    }
}

#[cfg(windows)]
pub fn open_path_in_shell(path: &Path) -> Result<()> {
    let op = utf16_null("open");
    let target = utf16_null(&path.to_string_lossy());
    // SAFETY: Both `op` and `target` are null-terminated UTF-16 buffers.
    let res = unsafe {
        ShellExecuteW(
            None,
            PCWSTR(op.as_ptr()),
            PCWSTR(target.as_ptr()),
            PCWSTR::null(),
            PCWSTR::null(),
            SW_SHOWNORMAL,
        )
    };
    if (res.0 as isize) <= 32 {
        Err(MeetingCaptureError::Win32(format!(
            "ShellExecuteW failed for '{}' (code={})",
            path.display(),
            res.0 as isize
        )))
    } else {
        Ok(())
    }
}

/// Opens Windows Explorer at `path` (highlighting/selecting the file via `/select,"..."` when
/// `path` is a file, or opening the directory directly when `path` is a folder).
#[cfg(windows)]
pub fn reveal_path_in_explorer(path: &Path) -> Result<()> {
    if path.is_dir() {
        return open_path_in_shell(path);
    }
    let op = utf16_null("open");
    let exe = utf16_null("explorer.exe");
    let params = utf16_null(&format!("/select,\"{}\"", path.display()));
    // SAFETY: All strings are null-terminated UTF-16 buffers.
    let res = unsafe {
        ShellExecuteW(
            None,
            PCWSTR(op.as_ptr()),
            PCWSTR(exe.as_ptr()),
            PCWSTR(params.as_ptr()),
            PCWSTR::null(),
            SW_SHOWNORMAL,
        )
    };
    if (res.0 as isize) <= 32 {
        if let Some(parent) = path.parent() {
            return open_path_in_shell(parent);
        }
        Err(MeetingCaptureError::Win32(format!(
            "ShellExecuteW explorer /select failed for '{}' (code={})",
            path.display(),
            res.0 as isize
        )))
    } else {
        Ok(())
    }
}

/// Opens a native folder picker dialog (`IFileOpenDialog` with `FOS_PICKFOLDERS`).
#[cfg(windows)]
pub fn pick_folder_dialog(owner: HWND, title: &str) -> Option<PathBuf> {
    // SAFETY: Standard COM `IFileOpenDialog` invocation on STA UI thread.
    unsafe {
        let dialog: IFileOpenDialog =
            CoCreateInstance(&FileOpenDialog, None, CLSCTX_INPROC_SERVER).ok()?;
        let mut opts = dialog.GetOptions().ok()?;
        opts |= FOS_PICKFOLDERS | FOS_FORCEFILESYSTEM;
        let _ = dialog.SetOptions(opts);
        let wide_title = utf16_null(title);
        let _ = dialog.SetTitle(PCWSTR(wide_title.as_ptr()));
        let owner_opt = if owner.0.is_null() { None } else { Some(owner) };
        if dialog.Show(owner_opt).is_err() {
            return None;
        }
        let item = dialog.GetResult().ok()?;
        let pwstr = item.GetDisplayName(SIGDN_FILESYSPATH).ok()?;
        let path_str = pwstr.to_string().ok();
        CoTaskMemFree(Some(pwstr.0 as *const c_void));
        path_str.map(PathBuf::from)
    }
}

/// Opens a native Save As dialog (`GetSaveFileNameW`) for PDF export.
#[cfg(windows)]
pub fn save_pdf_dialog(owner: HWND, default_name: &str) -> Option<PathBuf> {
    save_pdf_dialog_localized(owner, default_name, Language::default())
}

/// Opens a localized native Save As dialog (`GetSaveFileNameW`) for PDF export.
#[cfg(windows)]
pub fn save_pdf_dialog_localized(
    owner: HWND,
    default_name: &str,
    language: Language,
) -> Option<PathBuf> {
    let mut file_buf = vec![0u16; 1024];
    copy_utf16_z_truncated(&mut file_buf, default_name);

    let (filter_spec, title_spec) = match language {
        Language::ZhCn => (
            "PDF 文档 (*.pdf)\0*.pdf\0所有文件 (*.*)\0*.*\0\0",
            "导出 PPT 幻灯片为 PDF",
        ),
        Language::EnUs => (
            "PDF Files (*.pdf)\0*.pdf\0All Files (*.*)\0*.*\0\0",
            "Export Slides to PDF",
        ),
    };
    let filter: Vec<u16> = filter_spec.encode_utf16().collect();
    let def_ext = utf16_null("pdf");
    let title = utf16_null(title_spec);

    let mut ofn = OPENFILENAMEW {
        lStructSize: std::mem::size_of::<OPENFILENAMEW>() as u32,
        hwndOwner: owner,
        lpstrFilter: PCWSTR(filter.as_ptr()),
        nFilterIndex: 1,
        lpstrFile: PWSTR(file_buf.as_mut_ptr()),
        nMaxFile: file_buf.len() as u32,
        lpstrTitle: PCWSTR(title.as_ptr()),
        lpstrDefExt: PCWSTR(def_ext.as_ptr()),
        Flags: OFN_OVERWRITEPROMPT | OFN_PATHMUSTEXIST | OFN_NOCHANGEDIR,
        ..Default::default()
    };

    // SAFETY: All pointers in `ofn` remain valid for the duration of `GetSaveFileNameW`.
    let ok = unsafe { GetSaveFileNameW(&mut ofn).as_bool() };
    if !ok {
        return None;
    }

    let end = file_buf
        .iter()
        .position(|&c| c == 0)
        .unwrap_or(file_buf.len());
    if end == 0 {
        None
    } else {
        Some(PathBuf::from(String::from_utf16_lossy(&file_buf[..end])))
    }
}

/// Applies Windows 10 20H1+ / Windows 11 native immersive dark title bar (`DWMWA_USE_IMMERSIVE_DARK_MODE`)
/// to top-level captioned windows owned by the current process so Dark Mode has a seamless native frame.
#[cfg(windows)]
pub fn set_current_process_dark_titlebar(dark: bool) {
    struct DarkCtx {
        pid: u32,
        dark: BOOL,
    }

    unsafe extern "system" fn enum_proc(hwnd: HWND, lparam: LPARAM) -> BOOL {
        std::panic::catch_unwind(|| {
            // SAFETY: `lparam` points to stack-allocated `DarkCtx` during synchronous `EnumWindows`.
            unsafe {
                let ctx = &*(lparam.0 as *const DarkCtx);
                let mut wpid: u32 = 0;
                GetWindowThreadProcessId(hwnd, Some(&mut wpid));
                if wpid == ctx.pid && is_current_process_main_window_candidate(hwnd) {
                    let attr_20 = DWMWINDOWATTRIBUTE(20);
                    let size = std::mem::size_of::<BOOL>() as u32;
                    if DwmSetWindowAttribute(
                        hwnd,
                        attr_20,
                        (&ctx.dark as *const BOOL).cast::<c_void>(),
                        size,
                    )
                    .is_err()
                    {
                        let attr_19 = DWMWINDOWATTRIBUTE(19);
                        let _ = DwmSetWindowAttribute(
                            hwnd,
                            attr_19,
                            (&ctx.dark as *const BOOL).cast::<c_void>(),
                            size,
                        );
                    }
                    let _ = SetWindowPos(
                        hwnd,
                        None,
                        0,
                        0,
                        0,
                        0,
                        SWP_NOMOVE | SWP_NOSIZE | SWP_NOZORDER | SWP_NOACTIVATE | SWP_FRAMECHANGED,
                    );
                }
                BOOL(1)
            }
        })
        .unwrap_or(BOOL(1))
    }

    // SAFETY: `GetCurrentProcessId` and synchronous `EnumWindows` with stack-owned `DarkCtx`.
    unsafe {
        let ctx = DarkCtx {
            pid: GetCurrentProcessId(),
            dark: BOOL::from(dark),
        };
        let _ = EnumWindows(Some(enum_proc), LPARAM((&ctx as *const DarkCtx) as isize));
    }
}

/// Posts `WM_CLOSE` to top-level captioned windows owned by the current process (including when
/// hidden in the system tray via `SW_HIDE`) so `eframe` / `winit` always receives close requests.
#[cfg(windows)]
pub fn post_close_to_current_process_main_windows() -> usize {
    struct CloseCtx {
        pid: u32,
        posted: usize,
    }

    unsafe extern "system" fn enum_proc(hwnd: HWND, lparam: LPARAM) -> BOOL {
        std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
            // SAFETY: `lparam` points to stack-allocated `CloseCtx` during synchronous `EnumWindows`.
            unsafe {
                let ctx = &mut *(lparam.0 as *mut CloseCtx);
                let mut wpid: u32 = 0;
                GetWindowThreadProcessId(hwnd, Some(&mut wpid));
                if wpid == ctx.pid && is_current_process_main_window_candidate(hwnd) {
                    let _ = PostMessageW(Some(hwnd), WM_CLOSE, WPARAM(0), LPARAM(0));
                    ctx.posted += 1;
                }
                BOOL(1)
            }
        }))
        .unwrap_or(BOOL(1))
    }

    // SAFETY: `GetCurrentProcessId` and synchronous `EnumWindows` with stack-owned `CloseCtx`.
    unsafe {
        let mut ctx = CloseCtx {
            pid: GetCurrentProcessId(),
            posted: 0,
        };
        let _ = EnumWindows(
            Some(enum_proc),
            LPARAM((&mut ctx as *mut CloseCtx) as isize),
        );
        ctx.posted
    }
}

/// Restores, unhides (`SW_SHOW` / `SW_RESTORE`), and focuses top-level captioned workbench
/// windows owned by the current process. Necessary because `eframe`/`winit` suspends
/// `ViewportCommand` pumping while a window is hidden in the system tray via `SW_HIDE`.
#[cfg(windows)]
pub fn show_and_focus_current_process_main_windows() -> usize {
    struct ShowCtx {
        pid: u32,
        shown: usize,
    }

    unsafe extern "system" fn enum_proc(hwnd: HWND, lparam: LPARAM) -> BOOL {
        std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
            // SAFETY: `lparam` points to stack-allocated `ShowCtx` during synchronous `EnumWindows`.
            unsafe {
                let ctx = &mut *(lparam.0 as *mut ShowCtx);
                let mut wpid: u32 = 0;
                GetWindowThreadProcessId(hwnd, Some(&mut wpid));
                if wpid == ctx.pid && is_current_process_main_window_candidate(hwnd) {
                    let cmd = if IsIconic(hwnd).as_bool() {
                        SW_RESTORE
                    } else {
                        SW_SHOW
                    };
                    let _ = ShowWindow(hwnd, cmd);
                    let _ = SetForegroundWindow(hwnd);
                    ctx.shown += 1;
                }
                BOOL(1)
            }
        }))
        .unwrap_or(BOOL(1))
    }

    // SAFETY: `GetCurrentProcessId` and synchronous `EnumWindows` with stack-owned `ShowCtx`.
    unsafe {
        let mut ctx = ShowCtx {
            pid: GetCurrentProcessId(),
            shown: 0,
        };
        let _ = EnumWindows(Some(enum_proc), LPARAM((&mut ctx as *mut ShowCtx) as isize));
        ctx.shown
    }
}

/// Finds the primary visible (or hidden fallback) main workbench `HWND` owned by the current
/// process so modal Win32 dialogs (`GetSaveFileNameW`, `IFileOpenDialog`) have a proper visible
/// owner window instead of the hidden 0x0 bridge HWND.
#[cfg(windows)]
pub fn find_current_process_main_window_hwnd() -> Option<HWND> {
    struct FindCtx {
        pid: u32,
        visible_match: Option<HWND>,
        hidden_match: Option<HWND>,
    }

    unsafe extern "system" fn enum_proc(hwnd: HWND, lparam: LPARAM) -> BOOL {
        std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
            // SAFETY: `lparam` points to stack-allocated `FindCtx` during synchronous `EnumWindows`.
            unsafe {
                let ctx = &mut *(lparam.0 as *mut FindCtx);
                let mut wpid: u32 = 0;
                GetWindowThreadProcessId(hwnd, Some(&mut wpid));
                if wpid == ctx.pid && is_current_process_main_window_candidate(hwnd) {
                    if IsWindowVisible(hwnd).as_bool() {
                        ctx.visible_match = Some(hwnd);
                        return BOOL(0);
                    } else if ctx.hidden_match.is_none() {
                        ctx.hidden_match = Some(hwnd);
                    }
                }
                BOOL(1)
            }
        }))
        .unwrap_or(BOOL(1))
    }

    // SAFETY: `GetCurrentProcessId` and synchronous `EnumWindows` with stack-owned `FindCtx`.
    unsafe {
        let mut ctx = FindCtx {
            pid: GetCurrentProcessId(),
            visible_match: None,
            hidden_match: None,
        };
        let _ = EnumWindows(Some(enum_proc), LPARAM((&mut ctx as *mut FindCtx) as isize));
        ctx.visible_match.or(ctx.hidden_match)
    }
}

/// Restores a minimized target window (`SW_RESTORE`) if it is still a live iconic HWND.
#[cfg(windows)]
pub fn restore_window_if_minimized(hwnd: isize) -> bool {
    if hwnd == 0 {
        return false;
    }
    let raw = HWND(hwnd as *mut c_void);
    // SAFETY: Checks live iconic window handle before calling `ShowWindow(SW_RESTORE)`.
    unsafe {
        if windows::Win32::UI::WindowsAndMessaging::IsWindow(Some(raw)).as_bool()
            && IsIconic(raw).as_bool()
        {
            let _ = ShowWindow(raw, SW_RESTORE);
            return true;
        }
    }
    false
}

/// Posts `WM_QUIT` on the calling UI thread as a clean fallback exit signal.
#[cfg(windows)]
pub fn post_quit_message(code: i32) {
    // SAFETY: Standard Win32 thread-queue exit signal.
    unsafe {
        PostQuitMessage(code);
    }
}
