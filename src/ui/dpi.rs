use crate::config::types::{MeetingCaptureError, Result};

#[cfg(windows)]
use windows::Win32::Foundation::RPC_E_CHANGED_MODE;
#[cfg(windows)]
use windows::Win32::System::Com::{COINIT_APARTMENTTHREADED, CoInitializeEx, CoUninitialize};

/// RAII guard for Single-Threaded Apartment (STA) COM initialization on the UI thread.
#[derive(Debug)]
pub struct ComApartmentGuard {
    should_uninitialize: bool,
    // Force `!Send + !Sync` so `CoUninitialize` always runs on the initializing STA thread.
    _not_send_sync: std::marker::PhantomData<*const ()>,
}

impl ComApartmentGuard {
    pub fn new_sta() -> Result<Self> {
        #[cfg(windows)]
        {
            // SAFETY: `CoInitializeEx` is called with valid flags on the current thread.
            let hr = unsafe { CoInitializeEx(None, COINIT_APARTMENTTHREADED) };
            if hr.is_ok() {
                Ok(Self {
                    should_uninitialize: true,
                    _not_send_sync: std::marker::PhantomData,
                })
            } else if hr == RPC_E_CHANGED_MODE {
                tracing::warn!(
                    "COM already initialized on UI thread with a different apartment model"
                );
                Ok(Self {
                    should_uninitialize: false,
                    _not_send_sync: std::marker::PhantomData,
                })
            } else {
                Err(MeetingCaptureError::Win32(format!(
                    "CoInitializeEx(COINIT_APARTMENTTHREADED) failed: 0x{:08X}",
                    hr.0 as u32
                )))
            }
        }
        #[cfg(not(windows))]
        {
            Ok(Self {
                should_uninitialize: false,
                _not_send_sync: std::marker::PhantomData,
            })
        }
    }
}

impl Drop for ComApartmentGuard {
    fn drop(&mut self) {
        #[cfg(windows)]
        if self.should_uninitialize {
            // SAFETY: Paired with a successful `CoInitializeEx` on the same thread.
            unsafe {
                CoUninitialize();
            }
        }
    }
}

/// Scales a 96-DPI logical pixel value to the target DPI with <= 1px rounding.
pub fn scale_for_dpi(px: i32, dpi: u32) -> i32 {
    let effective_dpi = if dpi == 0 { 96 } else { dpi };
    ((px as f64) * (effective_dpi as f64) / 96.0).round() as i32
}

/// Computes the floating bar screen rectangle anchored near the top edge of
/// `target_extended_rect`, intentionally clearing the top-right window caption buttons
/// (Minimize / Maximize / Close) and clamped strictly within `work_area` (`rcWork`).
///
/// `bar_size` is specified in 96-DPI logical pixels `(width, height)`.
pub fn compute_floating_bar_rect(
    target_extended_rect: [i32; 4],
    work_area: [i32; 4],
    bar_size: (i32, i32),
    dpi: u32,
) -> [i32; 4] {
    let bar_w = scale_for_dpi(bar_size.0.max(1), dpi).max(1);
    let bar_h = scale_for_dpi(bar_size.1.max(1), dpi).max(1);
    // Reserve ~160 logical px on the top-right so Minimize / Maximize / Close caption buttons
    // remain unobstructed. If the target window is too narrow to fit both the bar and caption
    // buttons side by side, drop the bar cleanly below the titlebar (~40 logical px).
    let caption_clearance = scale_for_dpi(160, dpi);
    let margin_edge = scale_for_dpi(12, dpi);
    let margin_top = scale_for_dpi(6, dpi);
    let below_titlebar_y = scale_for_dpi(40, dpi);

    let [t_left, t_top, t_right, _t_bottom] = target_extended_rect;
    let [w_left, w_top, w_right, w_bottom] = work_area;

    let avail_w = (w_right.saturating_sub(w_left)).max(1);
    let avail_h = (w_bottom.saturating_sub(w_top)).max(1);
    let final_w = bar_w.min(avail_w);
    let final_h = bar_h.min(avail_h);

    let target_w = t_right.saturating_sub(t_left);
    let (desired_x, desired_y) = if target_w
        >= final_w
            .saturating_add(caption_clearance)
            .saturating_add(margin_edge)
    {
        (
            t_right
                .saturating_sub(final_w)
                .saturating_sub(caption_clearance),
            t_top.saturating_add(margin_top),
        )
    } else {
        (
            t_right.saturating_sub(final_w).saturating_sub(margin_edge),
            t_top.saturating_add(below_titlebar_y),
        )
    };

    let max_x = w_right.saturating_sub(final_w);
    let max_y = w_bottom.saturating_sub(final_h);

    let x = desired_x.clamp(w_left, max_x.max(w_left));
    let y = desired_y.clamp(w_top, max_y.max(w_top));

    [x, y, x.saturating_add(final_w), y.saturating_add(final_h)]
}

pub use crate::config::hotkey::parse_hotkey;

#[cfg(windows)]
pub fn get_window_dpi(hwnd: windows::Win32::Foundation::HWND) -> u32 {
    use windows::Win32::UI::HiDpi::GetDpiForWindow;
    // SAFETY: `GetDpiForWindow` returns 0 if `hwnd` is invalid.
    let dpi = unsafe { GetDpiForWindow(hwnd) };
    if dpi == 0 { 96 } else { dpi }
}

/// Queries the physical monitor's effective DPI for `hwnd` (`GetDpiForMonitor`).
/// Unlike `GetDpiForWindow(target_hwnd)` — which returns 96 for DPI-unaware target apps even on
/// 150%–200% displays — this always reflects the monitor's true DPI for our Per-Monitor V2 overlays.
#[cfg(windows)]
pub fn get_monitor_dpi_for_window(hwnd: windows::Win32::Foundation::HWND) -> u32 {
    use windows::Win32::Graphics::Gdi::{MONITOR_DEFAULTTONEAREST, MonitorFromWindow};
    use windows::Win32::UI::HiDpi::{GetDpiForMonitor, MDT_EFFECTIVE_DPI};

    // SAFETY: Queries monitor handle and effective DPI for the monitor containing `hwnd`.
    unsafe {
        if !hwnd.0.is_null() {
            let hmon = MonitorFromWindow(hwnd, MONITOR_DEFAULTTONEAREST);
            if !hmon.is_invalid() {
                let mut dpi_x: u32 = 0;
                let mut dpi_y: u32 = 0;
                if GetDpiForMonitor(hmon, MDT_EFFECTIVE_DPI, &mut dpi_x, &mut dpi_y).is_ok()
                    && dpi_x >= 96
                {
                    return dpi_x;
                }
            }
        }
    }
    get_window_dpi(hwnd)
}

#[cfg(windows)]
pub fn get_extended_frame_bounds(hwnd: windows::Win32::Foundation::HWND) -> Option<[i32; 4]> {
    use core::ffi::c_void;
    use windows::Win32::Foundation::RECT;
    use windows::Win32::Graphics::Dwm::{DWMWA_EXTENDED_FRAME_BOUNDS, DwmGetWindowAttribute};
    use windows::Win32::UI::WindowsAndMessaging::{GetWindowRect, IsWindow};

    if hwnd.0.is_null() {
        return None;
    }
    // SAFETY: `IsWindow` validates `hwnd` before querying DWM or window rect.
    unsafe {
        if !IsWindow(Some(hwnd)).as_bool() {
            return None;
        }
        let mut rect = RECT::default();
        if DwmGetWindowAttribute(
            hwnd,
            DWMWA_EXTENDED_FRAME_BOUNDS,
            &mut rect as *mut RECT as *mut c_void,
            std::mem::size_of::<RECT>() as u32,
        )
        .is_ok()
            && rect.right > rect.left
            && rect.bottom > rect.top
        {
            return Some([rect.left, rect.top, rect.right, rect.bottom]);
        }
        if GetWindowRect(hwnd, &mut rect).is_ok() {
            return Some([rect.left, rect.top, rect.right, rect.bottom]);
        }
    }
    None
}

#[cfg(windows)]
pub fn get_monitor_work_area(hwnd: windows::Win32::Foundation::HWND) -> [i32; 4] {
    use windows::Win32::Graphics::Gdi::{
        GetMonitorInfoW, MONITOR_DEFAULTTONEAREST, MONITORINFO, MonitorFromWindow,
    };
    use windows::Win32::UI::WindowsAndMessaging::{SPI_GETWORKAREA, SystemParametersInfoW};

    // SAFETY: `MonitorFromWindow` and `GetMonitorInfoW` operate on stack-allocated `MONITORINFO`.
    unsafe {
        if !hwnd.0.is_null() {
            let hmon = MonitorFromWindow(hwnd, MONITOR_DEFAULTTONEAREST);
            if !hmon.is_invalid() {
                let mut info = MONITORINFO {
                    cbSize: std::mem::size_of::<MONITORINFO>() as u32,
                    ..Default::default()
                };
                if GetMonitorInfoW(hmon, &mut info).as_bool() {
                    let rc = info.rcWork;
                    return [rc.left, rc.top, rc.right, rc.bottom];
                }
            }
        }
        let mut rc = windows::Win32::Foundation::RECT::default();
        if SystemParametersInfoW(
            SPI_GETWORKAREA,
            0,
            Some(&mut rc as *mut _ as *mut core::ffi::c_void),
            Default::default(),
        )
        .is_ok()
        {
            return [rc.left, rc.top, rc.right, rc.bottom];
        }
    }
    [0, 0, 1920, 1040]
}

/// Returns the monitor work area (`rcWork`) containing screen point `(x, y)`.
#[cfg(windows)]
pub fn get_monitor_work_area_for_point(x: i32, y: i32) -> [i32; 4] {
    use windows::Win32::Foundation::POINT;
    use windows::Win32::Graphics::Gdi::{
        GetMonitorInfoW, MONITOR_DEFAULTTONEAREST, MONITORINFO, MonitorFromPoint,
    };

    // SAFETY: `MonitorFromPoint` and `GetMonitorInfoW` operate on stack-allocated structs.
    unsafe {
        let hmon = MonitorFromPoint(POINT { x, y }, MONITOR_DEFAULTTONEAREST);
        if !hmon.is_invalid() {
            let mut info = MONITORINFO {
                cbSize: std::mem::size_of::<MONITORINFO>() as u32,
                ..Default::default()
            };
            if GetMonitorInfoW(hmon, &mut info).as_bool() {
                let rc = info.rcWork;
                return [rc.left, rc.top, rc.right, rc.bottom];
            }
        }
    }
    get_monitor_work_area(windows::Win32::Foundation::HWND::default())
}
