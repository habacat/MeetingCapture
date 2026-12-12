use crate::capture::types::{
    CapturedAnalysisFrame, is_bgra_bytes_zero_black, monotonic_ms, normalize_bgra_opaque_alpha,
    repair_win11_rounded_corners,
};
use crate::config::types::{
    ActiveGpuBackend, MeetingCaptureError, NormalizedRoi, PixelFormat, PixelSize, RawImageFrame,
    Result,
};
use crate::vision::{GrayFrame, LowResFrame};
use core::ffi::c_void;
use windows::Win32::Foundation::{HWND, RECT};
use windows::Win32::Graphics::Dwm::{
    DWMWA_CLOAKED, DWMWA_EXTENDED_FRAME_BOUNDS, DwmGetWindowAttribute,
};
use windows::Win32::Graphics::Gdi::{
    BI_RGB, BITMAPINFO, BITMAPINFOHEADER, BitBlt, CreateCompatibleDC, CreateDIBSection,
    DIB_RGB_COLORS, DeleteDC, DeleteObject, GdiFlush, GetDC, GetMonitorInfoW, HBITMAP, HDC,
    HGDIOBJ, MONITOR_DEFAULTTONEAREST, MONITORINFO, MonitorFromWindow, ReleaseDC, SRCCOPY,
    SelectObject,
};
use windows::Win32::Storage::Xps::{PRINT_WINDOW_FLAGS, PrintWindow};
use windows::Win32::UI::WindowsAndMessaging::{
    GW_HWNDPREV, GW_OWNER, GWL_EXSTYLE, GetClassNameW, GetLayeredWindowAttributes,
    GetSystemMetrics, GetWindow, GetWindowDisplayAffinity, GetWindowLongW, GetWindowRect, IsIconic,
    IsWindow, IsWindowVisible, LWA_ALPHA, SM_CXVIRTUALSCREEN, SM_CYVIRTUALSCREEN,
    SM_XVIRTUALSCREEN, SM_YVIRTUALSCREEN, WS_EX_LAYERED, WS_EX_NOACTIVATE, WS_EX_TRANSPARENT,
};

/// `PW_RENDERFULLCONTENT = 2`: captures DWM-composited Direct3D / Chromium / Electron windows
/// even when occluded by other windows, while still strictly honoring OS/app screenshot
/// protection (`SetWindowDisplayAffinity` `WDA_EXCLUDEFROMCAPTURE` / `WDA_MONITOR` renders black).
const PW_RENDERFULLCONTENT: PRINT_WINDOW_FLAGS = PRINT_WINDOW_FLAGS(2);
const MAX_PRINT_WINDOW_SIDE: u32 = 16_384;

struct OwnedMemDc(HDC);

impl Drop for OwnedMemDc {
    fn drop(&mut self) {
        if !self.0.0.is_null() {
            // SAFETY: Matches `CreateCompatibleDC`.
            unsafe {
                let _ = DeleteDC(self.0);
            }
        }
    }
}

struct OwnedScreenDc(HDC);

impl Drop for OwnedScreenDc {
    fn drop(&mut self) {
        if !self.0.0.is_null() {
            // SAFETY: Matches `GetDC(None)`.
            unsafe {
                let _ = ReleaseDC(None, self.0);
            }
        }
    }
}

struct OwnedBitmap(HBITMAP);

impl Drop for OwnedBitmap {
    fn drop(&mut self) {
        if !self.0.0.is_null() {
            // SAFETY: Matches `CreateDIBSection`.
            unsafe {
                let _ = DeleteObject(HGDIOBJ(self.0.0));
            }
        }
    }
}

struct SelectedGdiGuard {
    dc: HDC,
    prev: HGDIOBJ,
}

impl Drop for SelectedGdiGuard {
    fn drop(&mut self) {
        if !self.dc.0.is_null() && !self.prev.0.is_null() {
            // SAFETY: Restores previous GDI bitmap before DC/bitmap destruction.
            unsafe {
                let _ = SelectObject(self.dc, self.prev);
            }
        }
    }
}

/// Captures the full visual area of `hwnd` via Win32 `PrintWindow(PW_RENDERFULLCONTENT)`
/// without activating, focusing, or restoring the target window.
///
/// Used strictly as:
/// 1. An immediate on-demand capture when the user triggers a manual snapshot before WGC has
///    delivered its first `FrameArrived` event; and
/// 2. An automatic stall fallback when WGC delivers zero frames (e.g. virtual display adapters,
///    hybrid-GPU Electron swapchain mismatches, or completely static windows).
pub fn capture_window_full_print_window(hwnd: isize) -> Result<RawImageFrame> {
    if hwnd == 0 {
        return Err(MeetingCaptureError::InvalidArgument(
            "Target HWND cannot be 0".to_string(),
        ));
    }
    let raw_hwnd = HWND(hwnd as *mut c_void);
    // SAFETY: `IsWindow` / `IsIconic` / `GetWindowRect` are read-only HWND queries.
    unsafe {
        if !IsWindow(Some(raw_hwnd)).as_bool() {
            return Err(MeetingCaptureError::Capture(format!(
                "Target HWND 0x{hwnd:X} is no longer valid"
            )));
        }
        if IsIconic(raw_hwnd).as_bool() {
            return Err(MeetingCaptureError::Capture(
                "Target window is minimized".to_string(),
            ));
        }
        if !IsWindowVisible(raw_hwnd).as_bool() {
            return Err(MeetingCaptureError::Capture(
                "Target window is hidden".to_string(),
            ));
        }
        let mut cloaked: u32 = 0;
        if DwmGetWindowAttribute(
            raw_hwnd,
            DWMWA_CLOAKED,
            (&mut cloaked as *mut u32).cast::<c_void>(),
            std::mem::size_of::<u32>() as u32,
        )
        .is_ok()
            && cloaked != 0
        {
            return Err(MeetingCaptureError::Capture(
                "Target window is cloaked".to_string(),
            ));
        }
    }

    let mut win_rect = RECT::default();
    let mut ext_rect = RECT::default();
    // SAFETY: Query both `GetWindowRect` and `DWMWA_EXTENDED_FRAME_BOUNDS` immediately before
    // `PrintWindow` so window motion during `PrintWindow` cannot desynchronize crop offsets.
    let has_ext = unsafe {
        GetWindowRect(raw_hwnd, &mut win_rect)
            .map_err(|e| MeetingCaptureError::Capture(format!("GetWindowRect failed: {e}")))?;
        if IsIconic(raw_hwnd).as_bool() || win_rect.left <= -30_000 || win_rect.top <= -30_000 {
            return Err(MeetingCaptureError::Capture(
                "Target window is minimized".to_string(),
            ));
        }
        DwmGetWindowAttribute(
            raw_hwnd,
            DWMWA_EXTENDED_FRAME_BOUNDS,
            (&mut ext_rect as *mut RECT).cast::<c_void>(),
            std::mem::size_of::<RECT>() as u32,
        )
        .is_ok()
    };
    let full_w = win_rect.right.saturating_sub(win_rect.left).max(0) as u32;
    let full_h = win_rect.bottom.saturating_sub(win_rect.top).max(0) as u32;
    if full_w == 0 || full_h == 0 {
        return Err(MeetingCaptureError::Capture(
            "Target window has zero area".to_string(),
        ));
    }
    if full_w > MAX_PRINT_WINDOW_SIDE || full_h > MAX_PRINT_WINDOW_SIDE {
        return Err(MeetingCaptureError::Capture(format!(
            "Target window dimensions ({full_w}x{full_h}) exceed safe PrintWindow limit"
        )));
    }

    // SAFETY: Standard GDI memory DC and top-down 32-bpp BGRA DIB allocation with RAII cleanup.
    let raw_pixels = unsafe {
        let mem_dc = CreateCompatibleDC(None);
        if mem_dc.0.is_null() {
            return Err(MeetingCaptureError::Capture(
                "CreateCompatibleDC failed for PrintWindow capture".to_string(),
            ));
        }
        let _dc_guard = OwnedMemDc(mem_dc);

        let bmi = BITMAPINFO {
            bmiHeader: BITMAPINFOHEADER {
                biSize: std::mem::size_of::<BITMAPINFOHEADER>() as u32,
                biWidth: full_w as i32,
                biHeight: -(full_h as i32), // Top-down DIB
                biPlanes: 1,
                biBitCount: 32,
                biCompression: BI_RGB.0,
                ..Default::default()
            },
            ..Default::default()
        };

        let mut bits_ptr: *mut c_void = std::ptr::null_mut();
        let hbmp = CreateDIBSection(Some(mem_dc), &bmi, DIB_RGB_COLORS, &mut bits_ptr, None, 0)
            .map_err(|e| MeetingCaptureError::Capture(format!("CreateDIBSection failed: {e}")))?;
        let _bmp_guard = OwnedBitmap(hbmp);
        if bits_ptr.is_null() {
            return Err(MeetingCaptureError::Capture(
                "CreateDIBSection returned null pixel pointer".to_string(),
            ));
        }

        let prev = SelectObject(mem_dc, HGDIOBJ(hbmp.0));
        if prev.0.is_null() || prev.0 as isize == -1 {
            return Err(MeetingCaptureError::Capture(
                "SelectObject failed for PrintWindow DIB".to_string(),
            ));
        }
        let _sel_guard = SelectedGdiGuard { dc: mem_dc, prev };

        let full_content_ok = PrintWindow(raw_hwnd, mem_dc, PW_RENDERFULLCONTENT).as_bool();
        let legacy_ok = if full_content_ok {
            false
        } else {
            PrintWindow(raw_hwnd, mem_dc, PRINT_WINDOW_FLAGS(0)).as_bool()
        };
        if !full_content_ok && !legacy_ok {
            return Err(MeetingCaptureError::Capture(
                "PrintWindow returned FALSE for target window".to_string(),
            ));
        }
        // Flush any batched GDI drawing commands into the DIB section before CPU readback.
        let _ = GdiFlush();

        let byte_len = (full_w as usize)
            .checked_mul(full_h as usize)
            .and_then(|px| px.checked_mul(4))
            .ok_or_else(|| {
                MeetingCaptureError::Capture("PrintWindow buffer size overflow".to_string())
            })?;
        let mut pixels = vec![0u8; byte_len];
        std::ptr::copy_nonoverlapping(bits_ptr as *const u8, pixels.as_mut_ptr(), byte_len);

        // If `PW_RENDERFULLCONTENT` failed and legacy `PrintWindow(0)` left the DIB all-zero black,
        // verify whether the window actually has display-affinity capture protection; otherwise
        // `PrintWindow(0)` simply could not render a GPU-composited window and must not trigger a
        // false DRM ProtectedBlack alarm.
        if !full_content_ok && legacy_ok && is_bgra_bytes_zero_black(&pixels) {
            let mut affinity = 0u32;
            let has_protection =
                GetWindowDisplayAffinity(raw_hwnd, &mut affinity).is_ok() && affinity != 0;
            if !has_protection {
                return Err(MeetingCaptureError::Capture(
                    "PrintWindow(PW_RENDERFULLCONTENT) unavailable and legacy PrintWindow produced an empty frame"
                        .to_string(),
                ));
            }
        }
        pixels
    };

    // Trim Windows 10/11 invisible drop-shadow margins only when `DWMWA_EXTENDED_FRAME_BOUNDS`
    // is strictly contained within `win_rect` (rejecting negative offsets that would shift the crop).
    let mut frame = if has_ext
        && ext_rect.left >= win_rect.left
        && ext_rect.top >= win_rect.top
        && ext_rect.right <= win_rect.right
        && ext_rect.bottom <= win_rect.bottom
    {
        let off_x = (ext_rect.left - win_rect.left) as u32;
        let off_y = (ext_rect.top - win_rect.top) as u32;
        let ext_w = ext_rect.right.saturating_sub(ext_rect.left).max(0) as u32;
        let ext_h = ext_rect.bottom.saturating_sub(ext_rect.top).max(0) as u32;
        if ext_w > 0
            && ext_h > 0
            && off_x.saturating_add(ext_w) <= full_w
            && off_y.saturating_add(ext_h) <= full_h
            && (ext_w < full_w || ext_h < full_h)
        {
            let cropped = crop_bgra_rect(&raw_pixels, full_w, off_x, off_y, ext_w, ext_h);
            RawImageFrame {
                width: ext_w,
                height: ext_h,
                format: PixelFormat::Bgra8,
                data: cropped,
            }
        } else {
            RawImageFrame {
                width: full_w,
                height: full_h,
                format: PixelFormat::Bgra8,
                data: raw_pixels,
            }
        }
    } else {
        RawImageFrame {
            width: full_w,
            height: full_h,
            format: PixelFormat::Bgra8,
            data: raw_pixels,
        }
    };

    // Repair Win11 rounded-corner transparent/black cutouts BEFORE normalizing alpha to 0xFF
    // (legacy GDI windows may leave alpha = 0 across the entire window).
    repair_win11_rounded_corners(&mut frame);
    normalize_bgra_opaque_alpha(&mut frame.data);
    Ok(frame)
}

/// Captures `hwnd` via `PrintWindow` and crops to `roi` at native pixel resolution.
pub fn capture_window_roi_print_window(hwnd: isize, roi: NormalizedRoi) -> Result<RawImageFrame> {
    let full = capture_window_full_print_window(hwnd)?;
    Ok(if roi == NormalizedRoi::full() {
        full
    } else {
        crop_raw_frame_to_roi(&full, roi)
    })
}

fn query_extended_or_window_rect(raw_hwnd: HWND) -> Option<RECT> {
    let mut ext = RECT::default();
    // SAFETY: Read-only DWM / Win32 bounds query.
    unsafe {
        if DwmGetWindowAttribute(
            raw_hwnd,
            DWMWA_EXTENDED_FRAME_BOUNDS,
            (&mut ext as *mut RECT).cast::<c_void>(),
            std::mem::size_of::<RECT>() as u32,
        )
        .is_ok()
            && ext.right > ext.left
            && ext.bottom > ext.top
        {
            return Some(ext);
        }
        let mut wr = RECT::default();
        if GetWindowRect(raw_hwnd, &mut wr).is_ok() && wr.right > wr.left && wr.bottom > wr.top {
            return Some(wr);
        }
    }
    None
}

fn is_window_cloaked(raw_hwnd: HWND) -> bool {
    let mut cloaked: u32 = 0;
    // SAFETY: Read-only DWM attribute query.
    unsafe {
        DwmGetWindowAttribute(
            raw_hwnd,
            DWMWA_CLOAKED,
            (&mut cloaked as *mut u32).cast::<c_void>(),
            std::mem::size_of::<u32>() as u32,
        )
        .is_ok()
            && cloaked != 0
    }
}

fn window_class_name_short(raw_hwnd: HWND) -> String {
    let mut buf = [0u16; 128];
    // SAFETY: Read-only class name query into stack buffer.
    let len = unsafe { GetClassNameW(raw_hwnd, &mut buf) };
    if len <= 0 {
        return String::new();
    }
    String::from_utf16_lossy(&buf[..len as usize])
}

pub(super) fn find_occluding_window_on_desktop(
    target_hwnd: isize,
    cap_rect: [i32; 4],
) -> Option<String> {
    if target_hwnd == 0 {
        return Some("invalid target hwnd".to_string());
    }
    let raw_target = HWND(target_hwnd as *mut c_void);
    // SAFETY: Read-only Z-order and window attribute traversal.
    unsafe {
        let mut cur = match GetWindow(raw_target, GW_HWNDPREV) {
            Ok(h) => h,
            Err(_) => return None,
        };
        let mut steps = 0usize;
        while !cur.0.is_null() && steps < 512 {
            steps += 1;
            if cur != raw_target
                && IsWindowVisible(cur).as_bool()
                && !IsIconic(cur).as_bool()
                && !is_window_cloaked(cur)
            {
                let owned_by_target = GetWindow(cur, GW_OWNER).ok() == Some(raw_target);

                let mut affinity: u32 = 0;
                let capture_excluded =
                    GetWindowDisplayAffinity(cur, &mut affinity).is_ok() && affinity != 0;

                let ex_style = GetWindowLongW(cur, GWL_EXSTYLE) as u32;
                let clickthrough_overlay = (ex_style & WS_EX_TRANSPARENT.0) != 0
                    && ((ex_style & WS_EX_LAYERED.0) != 0 || (ex_style & WS_EX_NOACTIVATE.0) != 0);
                let invisible_layered = if (ex_style & WS_EX_LAYERED.0) != 0 {
                    let mut alpha: u8 = 255;
                    let mut flags =
                        windows::Win32::UI::WindowsAndMessaging::LAYERED_WINDOW_ATTRIBUTES_FLAGS(0);
                    GetLayeredWindowAttributes(cur, None, Some(&mut alpha), Some(&mut flags))
                        .is_ok()
                        && (flags.0 & LWA_ALPHA.0) != 0
                        && alpha < 20
                } else {
                    false
                };

                if !owned_by_target
                    && !capture_excluded
                    && !clickthrough_overlay
                    && !invisible_layered
                    && let Some(rc) = query_extended_or_window_rect(cur)
                {
                    let inter_l = rc.left.max(cap_rect[0]);
                    let inter_t = rc.top.max(cap_rect[1]);
                    let inter_r = rc.right.min(cap_rect[2]);
                    let inter_b = rc.bottom.min(cap_rect[3]);
                    let inter_w = inter_r - inter_l;
                    let inter_h = inter_b - inter_t;
                    // Even a thin sliver of a visible layered control bar can
                    // corrupt a slide when it is dragged across the frame edge.
                    let overlay =
                        ex_style & WS_EX_LAYERED.0 != 0 && ex_style & WS_EX_NOACTIVATE.0 != 0;
                    let threshold = if overlay { 0 } else { 16 };
                    if inter_w > threshold && inter_h > threshold {
                        let cls = window_class_name_short(cur);
                        let is_system_helper = matches!(
                            cls.as_str(),
                            "IME"
                                | "MSCTFIME UI"
                                | "EdgeUiInputTopWndClass"
                                | "DummyDWMListenerWindow"
                                | "ForegroundStaging"
                                | "ApplicationFrameInputSinkWindow"
                        );
                        if !is_system_helper {
                            return Some(format!(
                                "hwnd=0x{:X} class='{cls}' overlap={}x{}",
                                cur.0 as usize, inter_w, inter_h
                            ));
                        }
                    }
                }
            }
            cur = match GetWindow(cur, GW_HWNDPREV) {
                Ok(h) => h,
                Err(_) => break,
            };
        }
    }
    None
}

/// Checks whether `cap_rect` of `target_hwnd` is unobstructed on the composited desktop by any
/// other visible, opaque, capture-included window higher in Z-order.
///
/// Explicitly skips windows with `WDA_EXCLUDEFROMCAPTURE` / `WDA_MONITOR` (such as our own
/// ROI selector and floating bars configured as local-only), click-through layered
/// overlays (e.g. corporate screen watermarks / HUDs), invisible/cloaked/zero-alpha windows,
/// Windows IME/system helpers, and owned popups of `target_hwnd`.
pub fn is_window_rect_unoccluded_on_desktop(target_hwnd: isize, cap_rect: [i32; 4]) -> bool {
    find_occluding_window_on_desktop(target_hwnd, cap_rect).is_none()
}

/// Captures an **unoccluded** live window directly from the DWM composited desktop via read-only
/// `GetDC(None) + BitBlt(..., SRCCOPY)`.
///
/// Unlike `PrintWindow(PW_RENDERFULLCONTENT)`, desktop `BitBlt` NEVER sends `WM_PRINT`, NEVER
/// forces a synchronous DirectComposition surface redirection, and causes **zero flicker** on
/// Chromium / Electron / DingTalk / GPU-composited windows while still strictly honoring
/// `WDA_EXCLUDEFROMCAPTURE` when set. A shareable control bar is a real occluder.
///
/// Returns `Err` whenever the target window is minimized, cloaked, display-affinity protected,
/// dragged off-screen, or occluded by another application's window.
pub fn capture_window_unoccluded_desktop_bitblt(hwnd: isize) -> Result<RawImageFrame> {
    if hwnd == 0 {
        return Err(MeetingCaptureError::InvalidArgument(
            "Target HWND cannot be 0".to_string(),
        ));
    }
    let raw_hwnd = HWND(hwnd as *mut c_void);
    // SAFETY: Read-only window state and bounds queries.
    let (cap_rect, original_bounds) = unsafe {
        if !IsWindow(Some(raw_hwnd)).as_bool() {
            return Err(MeetingCaptureError::Capture(format!(
                "Target HWND 0x{hwnd:X} is no longer valid"
            )));
        }
        if IsIconic(raw_hwnd).as_bool() {
            return Err(MeetingCaptureError::Capture(
                "Target window is minimized".to_string(),
            ));
        }
        if !IsWindowVisible(raw_hwnd).as_bool() {
            return Err(MeetingCaptureError::Capture(
                "Target window is hidden".to_string(),
            ));
        }
        if is_window_cloaked(raw_hwnd) {
            return Err(MeetingCaptureError::Capture(
                "Target window is cloaked".to_string(),
            ));
        }
        // Never leak the desktop wallpaper behind a DRM / display-affinity protected window.
        let mut target_aff: u32 = 0;
        if GetWindowDisplayAffinity(raw_hwnd, &mut target_aff).is_ok() && target_aff != 0 {
            return Err(MeetingCaptureError::Capture(
                "Target window has display-affinity protection".to_string(),
            ));
        }

        let ext = query_extended_or_window_rect(raw_hwnd).ok_or_else(|| {
            MeetingCaptureError::Capture("Failed to query target window bounds".to_string())
        })?;
        if ext.left <= -30_000 || ext.top <= -30_000 {
            return Err(MeetingCaptureError::Capture(
                "Target window is minimized".to_string(),
            ));
        }
        let ext_w = ext.right.saturating_sub(ext.left).max(0) as u64;
        let ext_h = ext.bottom.saturating_sub(ext.top).max(0) as u64;
        if ext_w < 16 || ext_h < 16 {
            return Err(MeetingCaptureError::Capture(
                "Target window area is too small".to_string(),
            ));
        }

        // Clamp minor maximized-window border overhang (<= 16px) cleanly to the monitor rect, or
        // intersect with the virtual screen for multi-monitor spanned windows.
        let hmon = MonitorFromWindow(raw_hwnd, MONITOR_DEFAULTTONEAREST);
        let mut mi = MONITORINFO {
            cbSize: std::mem::size_of::<MONITORINFO>() as u32,
            ..Default::default()
        };
        let bounds = if !hmon.0.is_null()
            && GetMonitorInfoW(hmon, &mut mi).as_bool()
            && ext.left >= mi.rcMonitor.left - 16
            && ext.top >= mi.rcMonitor.top - 16
            && ext.right <= mi.rcMonitor.right + 16
            && ext.bottom <= mi.rcMonitor.bottom + 16
        {
            mi.rcMonitor
        } else {
            let vx = GetSystemMetrics(SM_XVIRTUALSCREEN);
            let vy = GetSystemMetrics(SM_YVIRTUALSCREEN);
            let vw = GetSystemMetrics(SM_CXVIRTUALSCREEN);
            let vh = GetSystemMetrics(SM_CYVIRTUALSCREEN);
            RECT {
                left: vx,
                top: vy,
                right: vx.saturating_add(vw),
                bottom: vy.saturating_add(vh),
            }
        };

        let cl = ext.left.max(bounds.left);
        let ct = ext.top.max(bounds.top);
        let cr = ext.right.min(bounds.right);
        let cb = ext.bottom.min(bounds.bottom);
        let cw = cr.saturating_sub(cl).max(0) as u64;
        let ch = cb.saturating_sub(ct).max(0) as u64;
        if cw < 16 || ch < 16 || cw * ch * 100 < ext_w * ext_h * 95 {
            return Err(MeetingCaptureError::Capture(
                "Target window is partially off-screen".to_string(),
            ));
        }
        ([cl, ct, cr, cb], ext)
    };

    if let Some(occluder) = find_occluding_window_on_desktop(hwnd, cap_rect) {
        return Err(MeetingCaptureError::Capture(format!(
            "Target window is occluded by another window ({occluder})"
        )));
    }

    let cap_w = (cap_rect[2] - cap_rect[0]) as u32;
    let cap_h = (cap_rect[3] - cap_rect[1]) as u32;
    if cap_w > MAX_PRINT_WINDOW_SIDE || cap_h > MAX_PRINT_WINDOW_SIDE {
        return Err(MeetingCaptureError::Capture(format!(
            "Target window dimensions ({cap_w}x{cap_h}) exceed safe desktop BitBlt limit"
        )));
    }

    // SAFETY: Read-only desktop BitBlt into an owned top-down 32-bpp BGRA DIB with RAII cleanup.
    let pixels = unsafe {
        let screen_dc = GetDC(None);
        if screen_dc.0.is_null() {
            return Err(MeetingCaptureError::Capture(
                "GetDC(None) failed for desktop BitBlt".to_string(),
            ));
        }
        let _screen_guard = OwnedScreenDc(screen_dc);

        let mem_dc = CreateCompatibleDC(Some(screen_dc));
        if mem_dc.0.is_null() {
            return Err(MeetingCaptureError::Capture(
                "CreateCompatibleDC failed for desktop BitBlt".to_string(),
            ));
        }
        let _dc_guard = OwnedMemDc(mem_dc);

        let bmi = BITMAPINFO {
            bmiHeader: BITMAPINFOHEADER {
                biSize: std::mem::size_of::<BITMAPINFOHEADER>() as u32,
                biWidth: cap_w as i32,
                biHeight: -(cap_h as i32), // Top-down DIB
                biPlanes: 1,
                biBitCount: 32,
                biCompression: BI_RGB.0,
                ..Default::default()
            },
            ..Default::default()
        };

        let mut bits_ptr: *mut c_void = std::ptr::null_mut();
        let hbmp = CreateDIBSection(Some(mem_dc), &bmi, DIB_RGB_COLORS, &mut bits_ptr, None, 0)
            .map_err(|e| MeetingCaptureError::Capture(format!("CreateDIBSection failed: {e}")))?;
        let _bmp_guard = OwnedBitmap(hbmp);
        if bits_ptr.is_null() {
            return Err(MeetingCaptureError::Capture(
                "CreateDIBSection returned null pixel pointer".to_string(),
            ));
        }

        let prev = SelectObject(mem_dc, HGDIOBJ(hbmp.0));
        if prev.0.is_null() || prev.0 as isize == -1 {
            return Err(MeetingCaptureError::Capture(
                "SelectObject failed for desktop BitBlt DIB".to_string(),
            ));
        }
        let _sel_guard = SelectedGdiGuard { dc: mem_dc, prev };

        BitBlt(
            mem_dc,
            0,
            0,
            cap_w as i32,
            cap_h as i32,
            Some(screen_dc),
            cap_rect[0],
            cap_rect[1],
            SRCCOPY,
        )
        .map_err(|e| MeetingCaptureError::Capture(format!("Desktop BitBlt failed: {e}")))?;
        let _ = GdiFlush();

        let byte_len = (cap_w as usize)
            .checked_mul(cap_h as usize)
            .and_then(|px| px.checked_mul(4))
            .ok_or_else(|| {
                MeetingCaptureError::Capture("Desktop BitBlt buffer size overflow".to_string())
            })?;
        let mut buf = vec![0u8; byte_len];
        std::ptr::copy_nonoverlapping(bits_ptr as *const u8, buf.as_mut_ptr(), byte_len);
        buf
    };

    // A move can expose unrelated pixels even if nothing ends up above
    // the window. Reject the whole sample if either check has changed.
    if query_extended_or_window_rect(raw_hwnd) != Some(original_bounds) {
        return Err(MeetingCaptureError::Capture(
            "Target window moved during desktop BitBlt".to_string(),
        ));
    }
    if !is_window_rect_unoccluded_on_desktop(hwnd, cap_rect) {
        return Err(MeetingCaptureError::Capture(
            "Target window became occluded during desktop BitBlt".to_string(),
        ));
    }

    let mut frame = RawImageFrame {
        width: cap_w,
        height: cap_h,
        format: PixelFormat::Bgra8,
        data: pixels,
    };
    normalize_bgra_opaque_alpha(&mut frame.data);
    repair_win11_rounded_corners(&mut frame);
    Ok(frame)
}

/// Captures an unoccluded live window via zero-flicker desktop `BitBlt` and crops to `roi`.
pub fn capture_window_roi_unoccluded_desktop_bitblt(
    hwnd: isize,
    roi: NormalizedRoi,
) -> Result<RawImageFrame> {
    let full = capture_window_unoccluded_desktop_bitblt(hwnd)?;
    Ok(if roi == NormalizedRoi::full() {
        full
    } else {
        crop_raw_frame_to_roi(&full, roi)
    })
}

/// Crops an already captured full-window `RawImageFrame` (BGRA8 or RGBA8) to `roi`.
pub fn crop_raw_frame_to_roi(full: &RawImageFrame, roi: NormalizedRoi) -> RawImageFrame {
    let rect = roi.to_pixel_rect(full.width, full.height);
    if rect.x == 0 && rect.y == 0 && rect.width == full.width && rect.height == full.height {
        return full.clone();
    }
    let data = crop_bgra_rect(
        &full.data,
        full.width,
        rect.x,
        rect.y,
        rect.width,
        rect.height,
    );
    RawImageFrame {
        width: rect.width,
        height: rect.height,
        format: full.format,
        data,
    }
}

/// Builds a `CapturedAnalysisFrame` from a full-window `RawImageFrame` for fallback polling.
pub fn build_analysis_frame_from_full(
    full: &RawImageFrame,
    roi: NormalizedRoi,
    analysis_max_side: u32,
    active_backend: ActiveGpuBackend,
) -> Option<CapturedAnalysisFrame> {
    // Convert only the requested pixels. A full-size BGRA clone here used
    // to allocate another 32 MiB for every 4K fallback/watchdog sample.
    let gray = GrayFrame::from_raw_roi_downscaled(full, roi, analysis_max_side.max(16))?;
    let full_is_black = is_bgra_bytes_zero_black(&full.data);
    let low_res = LowResFrame {
        width: gray.width,
        height: gray.height,
        luma: gray.luma,
        full_window_is_zero_black: full_is_black,
        mono_ms: monotonic_ms(),
    };
    Some(CapturedAnalysisFrame {
        low_res,
        content_size: PixelSize {
            width: full.width,
            height: full.height,
        },
        roi_used: roi,
        active_backend,
        used_gpu_scaler: false,
    })
}

fn crop_bgra_rect(src: &[u8], src_w: u32, x: u32, y: u32, w: u32, h: u32) -> Vec<u8> {
    let src_stride = (src_w as usize) * 4;
    let dst_stride = (w as usize) * 4;
    let mut out = vec![0u8; dst_stride * (h as usize)];
    for row in 0..h as usize {
        let src_start = (y as usize + row) * src_stride + (x as usize) * 4;
        let dst_start = row * dst_stride;
        if src_start + dst_stride <= src.len() {
            out[dst_start..dst_start + dst_stride]
                .copy_from_slice(&src[src_start..src_start + dst_stride]);
        }
    }
    out
}
