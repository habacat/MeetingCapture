use crate::config::types::{MeetingCaptureError, Result, WindowIdentity};

pub trait WindowEnumerator: Send + Sync {
    fn enumerate_windows(&self) -> Result<Vec<WindowIdentity>>;
    fn query_window(&self, hwnd: isize) -> Result<Option<WindowIdentity>>;
    fn foreground_hwnd(&self) -> Option<isize>;
}

#[derive(Debug, Default, Clone, Copy)]
pub struct Win32WindowEnumerator;

impl Win32WindowEnumerator {
    pub fn new() -> Self {
        Self
    }
}

/// Read-only diagnostic helper querying `GetWindowDisplayAffinity`.
/// Returns `None` if `hwnd` is invalid or the Win32 call fails.
pub fn get_window_display_affinity(hwnd: isize) -> Option<u32> {
    #[cfg(windows)]
    {
        use windows::Win32::Foundation::HWND;
        use windows::Win32::UI::WindowsAndMessaging::{GetWindowDisplayAffinity, IsWindow};

        if hwnd == 0 {
            return None;
        }
        let raw_hwnd = HWND(hwnd as *mut core::ffi::c_void);
        // SAFETY: `raw_hwnd` is validated with `IsWindow` before calling `GetWindowDisplayAffinity`.
        unsafe {
            if !IsWindow(Some(raw_hwnd)).as_bool() {
                return None;
            }
            let mut affinity: u32 = 0;
            GetWindowDisplayAffinity(raw_hwnd, &mut affinity)
                .ok()
                .map(|()| affinity)
        }
    }
    #[cfg(not(windows))]
    {
        let _ = hwnd;
        None
    }
}

impl WindowEnumerator for Win32WindowEnumerator {
    fn enumerate_windows(&self) -> Result<Vec<WindowIdentity>> {
        #[cfg(windows)]
        {
            win32_impl::enumerate_all_windows()
        }
        #[cfg(not(windows))]
        {
            Ok(Vec::new())
        }
    }

    fn query_window(&self, hwnd: isize) -> Result<Option<WindowIdentity>> {
        #[cfg(windows)]
        {
            Ok(win32_impl::query_single_window(hwnd))
        }
        #[cfg(not(windows))]
        {
            let _ = hwnd;
            Ok(None)
        }
    }

    fn foreground_hwnd(&self) -> Option<isize> {
        #[cfg(windows)]
        {
            use windows::Win32::UI::WindowsAndMessaging::GetForegroundWindow;
            // SAFETY: `GetForegroundWindow` takes no arguments and returns a handle or null.
            let hwnd = unsafe { GetForegroundWindow() };
            if hwnd.0.is_null() {
                None
            } else {
                Some(hwnd.0 as isize)
            }
        }
        #[cfg(not(windows))]
        {
            None
        }
    }
}

#[cfg(windows)]
mod win32_impl {
    use super::*;
    use std::ffi::c_void;
    use std::path::Path;
    use windows::Win32::Foundation::{
        CloseHandle, FILETIME, HANDLE, HWND, LPARAM, RECT, SetLastError, TRUE, WIN32_ERROR, WPARAM,
    };
    use windows::Win32::Graphics::Dwm::{
        DWMWA_CLOAKED, DWMWA_EXTENDED_FRAME_BOUNDS, DwmGetWindowAttribute,
    };
    use windows::Win32::System::Threading::{
        GetCurrentProcessId, GetProcessTimes, OpenProcess, PROCESS_NAME_WIN32,
        PROCESS_QUERY_LIMITED_INFORMATION, QueryFullProcessImageNameW,
    };
    use windows::Win32::UI::HiDpi::GetDpiForWindow;
    use windows::Win32::UI::WindowsAndMessaging::{
        EnumWindows, GWL_EXSTYLE, GetClassNameW, GetWindowLongW, GetWindowPlacement, GetWindowRect,
        GetWindowTextW, GetWindowThreadProcessId, IsIconic, IsWindow, IsWindowVisible,
        SMTO_ABORTIFHUNG, SMTO_BLOCK, SendMessageTimeoutW, WINDOWPLACEMENT, WM_GETTEXT,
        WS_EX_TOOLWINDOW,
    };
    use windows::core::{BOOL, PWSTR};

    struct OwnedHandle(HANDLE);

    impl Drop for OwnedHandle {
        fn drop(&mut self) {
            if !self.0.is_invalid() {
                // SAFETY: `self.0` is a valid Win32 handle owned by this wrapper.
                unsafe {
                    let _ = CloseHandle(self.0);
                }
            }
        }
    }

    pub fn enumerate_all_windows() -> Result<Vec<WindowIdentity>> {
        let mut last_err = None;
        for _attempt in 0..3 {
            let mut results: Vec<WindowIdentity> = Vec::with_capacity(64);
            let lparam = LPARAM((&mut results as *mut Vec<WindowIdentity>) as isize);

            // Clear stale thread-local error before EnumWindows; Win32 returns FALSE with
            // ERROR_SUCCESS (0) when the current desktop has zero top-level windows.
            // SAFETY: `SetLastError` and `EnumWindows` are called with valid stack pointer `lparam`.
            let enum_res = unsafe {
                SetLastError(WIN32_ERROR(0));
                EnumWindows(Some(enum_windows_proc), lparam)
            };

            match enum_res {
                Ok(()) => return Ok(results),
                Err(e) => {
                    if e.code().0 == 0 {
                        return Ok(results);
                    }
                    last_err = Some(e);
                }
            }
        }

        Err(MeetingCaptureError::Win32(format!(
            "EnumWindows failed: {}",
            last_err
                .map(|e| e.to_string())
                .unwrap_or_else(|| "unknown error".to_string())
        )))
    }

    pub fn query_single_window(hwnd: isize) -> Option<WindowIdentity> {
        if hwnd == 0 {
            return None;
        }
        let raw_hwnd = HWND(hwnd as *mut c_void);
        // SAFETY: `IsWindow` safely validates whether `raw_hwnd` currently refers to a window.
        unsafe {
            if !IsWindow(Some(raw_hwnd)).as_bool() {
                return None;
            }
        }
        inspect_hwnd(raw_hwnd)
    }

    unsafe extern "system" fn enum_windows_proc(hwnd: HWND, lparam: LPARAM) -> BOOL {
        let res = std::panic::catch_unwind(|| {
            if lparam.0 == 0 {
                return TRUE;
            }
            // SAFETY: `lparam` points to the `Vec<WindowIdentity>` on the caller's stack.
            let out = unsafe { &mut *(lparam.0 as *mut Vec<WindowIdentity>) };
            if let Some(identity) = inspect_hwnd(hwnd) {
                out.push(identity);
            }
            TRUE
        });
        res.unwrap_or(TRUE)
    }

    fn inspect_hwnd(hwnd: HWND) -> Option<WindowIdentity> {
        // SAFETY: All Win32 calls inspect stack-allocated buffers and read-only window/process metadata.
        unsafe {
            let mut pid: u32 = 0;
            GetWindowThreadProcessId(hwnd, Some(&mut pid));
            if pid == 0 {
                return None;
            }
            let own_pid = GetCurrentProcessId();

            let is_visible = IsWindowVisible(hwnd).as_bool();
            let is_minimized = IsIconic(hwnd).as_bool();
            let ex_style = GetWindowLongW(hwnd, GWL_EXSTYLE) as u32;
            let is_tool_window = (ex_style & WS_EX_TOOLWINDOW.0) != 0;

            let mut cloaked: u32 = 0;
            let is_cloaked = DwmGetWindowAttribute(
                hwnd,
                DWMWA_CLOAKED,
                &mut cloaked as *mut u32 as *mut c_void,
                std::mem::size_of::<u32>() as u32,
            )
            .is_ok()
                && cloaked != 0;

            let mut rect = RECT::default();
            let dwm_ok = DwmGetWindowAttribute(
                hwnd,
                DWMWA_EXTENDED_FRAME_BOUNDS,
                &mut rect as *mut RECT as *mut c_void,
                std::mem::size_of::<RECT>() as u32,
            )
            .is_ok()
                && rect.right > rect.left
                && rect.bottom > rect.top;
            if !dwm_ok && GetWindowRect(hwnd, &mut rect).is_err() {
                return None;
            }

            // Minimized windows on Windows report iconic coordinates (-32000, -32000) with a
            // ~160x28 titlebar stub. Substitute `rcNormalPosition` from `GetWindowPlacement`
            // so minimized meeting windows retain their true restored dimensions for discovery.
            if is_minimized
                && (rect.right.saturating_sub(rect.left) < 320
                    || rect.bottom.saturating_sub(rect.top) < 240)
            {
                let mut wp = WINDOWPLACEMENT {
                    length: std::mem::size_of::<WINDOWPLACEMENT>() as u32,
                    ..Default::default()
                };
                if GetWindowPlacement(hwnd, &mut wp).is_ok() {
                    let norm_w = wp
                        .rcNormalPosition
                        .right
                        .saturating_sub(wp.rcNormalPosition.left);
                    let norm_h = wp
                        .rcNormalPosition
                        .bottom
                        .saturating_sub(wp.rcNormalPosition.top);
                    if norm_w >= 320 && norm_h >= 240 {
                        rect = wp.rcNormalPosition;
                    }
                }
            }

            let raw_dpi = GetDpiForWindow(hwnd);
            let dpi = if raw_dpi == 0 { 96 } else { raw_dpi };

            let mut class_buf = [0u16; 256];
            let class_len = GetClassNameW(hwnd, &mut class_buf);
            let class_name = if class_len > 0 {
                String::from_utf16_lossy(&class_buf[..class_len as usize])
            } else {
                String::new()
            };

            // Note: `GetWindowTextW` sends a synchronous `WM_GETTEXT` message ONLY to windows
            // owned by the CURRENT process (for cross-process HWNDs it reads the kernel header
            // directly without blocking). When `pid == own_pid`, use `SendMessageTimeoutW` with
            // a 50ms timeout so cross-thread calls can never deadlock.
            let mut title_buf = [0u16; 512];
            let title = if pid == own_pid {
                let mut copied: usize = 0;
                let ok = SendMessageTimeoutW(
                    hwnd,
                    WM_GETTEXT,
                    WPARAM(title_buf.len()),
                    LPARAM(title_buf.as_mut_ptr() as isize),
                    SMTO_ABORTIFHUNG | SMTO_BLOCK,
                    50,
                    Some(&mut copied),
                );
                if ok.0 != 0 && copied > 0 {
                    let len = copied.min(title_buf.len());
                    let actual = title_buf[..len].iter().position(|&c| c == 0).unwrap_or(len);
                    String::from_utf16_lossy(&title_buf[..actual])
                } else {
                    String::new()
                }
            } else {
                let title_len = GetWindowTextW(hwnd, &mut title_buf);
                if title_len > 0 {
                    String::from_utf16_lossy(&title_buf[..title_len as usize])
                } else {
                    String::new()
                }
            };

            let (exe_path, exe_name, process_start_time_100ns) = query_process_identity(pid);

            Some(WindowIdentity {
                hwnd: hwnd.0 as isize,
                pid,
                process_start_time_100ns,
                exe_path,
                exe_name,
                class_name,
                title,
                rect: [rect.left, rect.top, rect.right, rect.bottom],
                dpi,
                ex_style,
                is_tool_window,
                is_cloaked,
                is_visible,
                is_minimized,
            })
        }
    }

    fn query_process_identity(pid: u32) -> (String, String, u64) {
        // SAFETY: `OpenProcess` with `PROCESS_QUERY_LIMITED_INFORMATION` is read-only.
        // Protected/elevated processes returning `ERROR_ACCESS_DENIED` gracefully degrade to empty strings and 0.
        let Ok(raw_handle) =
            (unsafe { OpenProcess(PROCESS_QUERY_LIMITED_INFORMATION, false, pid) })
        else {
            return (String::new(), String::new(), 0);
        };
        let handle = OwnedHandle(raw_handle);

        let mut path_buf = [0u16; 1024];
        let mut size = path_buf.len() as u32;
        let exe_path = if unsafe {
            QueryFullProcessImageNameW(
                handle.0,
                PROCESS_NAME_WIN32,
                PWSTR(path_buf.as_mut_ptr()),
                &mut size,
            )
        }
        .is_ok()
        {
            String::from_utf16_lossy(&path_buf[..size as usize])
        } else {
            String::new()
        };

        let exe_name = if exe_path.is_empty() {
            String::new()
        } else {
            Path::new(&exe_path)
                .file_name()
                .map(|n| n.to_string_lossy().to_ascii_lowercase())
                .unwrap_or_default()
        };

        let mut creation = FILETIME::default();
        let mut exit = FILETIME::default();
        let mut kernel = FILETIME::default();
        let mut user = FILETIME::default();
        let start_time = unsafe {
            if GetProcessTimes(handle.0, &mut creation, &mut exit, &mut kernel, &mut user).is_ok() {
                ((creation.dwHighDateTime as u64) << 32) | (creation.dwLowDateTime as u64)
            } else {
                0
            }
        };

        (exe_path, exe_name, start_time)
    }
}
