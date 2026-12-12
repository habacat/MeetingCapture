use super::{CaptureStatus, Win32PlatformBridge, Win32WindowEnumerator, WindowEnumerator};
use crate::WindowIdentity;
use windows::Win32::Foundation::HWND;
use windows::Win32::UI::WindowsAndMessaging::{
    HWND_BOTTOM, SWP_ASYNCWINDOWPOS, SWP_NOACTIVATE, SWP_NOMOVE, SWP_NOOWNERZORDER, SWP_NOSIZE,
    SetWindowPos, WS_EX_TOPMOST,
};

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum BackgroundError {
    TrayUnavailable,
    TargetUnavailable,
    AlwaysOnTop,
    ReorderFailed,
}

impl Win32PlatformBridge {
    pub(crate) fn tray_available(&self) -> bool {
        self.inner
            .borrow()
            .tray_icon
            .as_ref()
            .is_some_and(|tray| tray.is_shell_attached())
    }

    /// A one-shot z-order change, never a timer that fights the user for focus.
    /// Keep the meeting drawable and leave its size and position intact.
    pub(crate) fn background_capture(&self) -> Result<(), BackgroundError> {
        if !self.tray_available() {
            return Err(BackgroundError::TrayUnavailable);
        }
        let (target, bar) = {
            let state = self.inner.borrow();
            if !matches!(
                state.status,
                CaptureStatus::Capturing | CaptureStatus::DynamicVideo
            ) {
                return Err(BackgroundError::TargetUnavailable);
            }
            (
                state
                    .bound_target
                    .clone()
                    .ok_or(BackgroundError::TargetUnavailable)?,
                state.floating_bar.clone(),
            )
        };
        lower_target(&target)?;
        if let Some(bar) = bar {
            bar.set_background_hidden(true);
        }
        Ok(())
    }

    pub(crate) fn leave_background(&self) {
        let bar = self.inner.borrow().floating_bar.clone();
        if let Some(bar) = bar {
            bar.set_background_hidden(false);
        }
    }
}

fn lower_target(target: &WindowIdentity) -> Result<(), BackgroundError> {
    let live = Win32WindowEnumerator::new()
        .query_window(target.hwnd)
        .ok()
        .flatten()
        .ok_or(BackgroundError::TargetUnavailable)?;
    if live.pid != target.pid
        || (target.process_start_time_100ns != 0
            && live.process_start_time_100ns != target.process_start_time_100ns)
        || live.is_minimized
        || live.is_cloaked
        || !live.is_visible
    {
        return Err(BackgroundError::TargetUnavailable);
    }
    // HWND_BOTTOM would silently unpin an always-on-top window.
    if live.ex_style & WS_EX_TOPMOST.0 != 0 {
        return Err(BackgroundError::AlwaysOnTop);
    }
    // SAFETY: this is the freshly checked bound HWND. A foreign UI thread
    // processes the request asynchronously, without activation or resizing.
    unsafe {
        SetWindowPos(
            HWND(live.hwnd as *mut _),
            Some(HWND_BOTTOM),
            0,
            0,
            0,
            0,
            SWP_NOACTIVATE | SWP_NOMOVE | SWP_NOSIZE | SWP_NOOWNERZORDER | SWP_ASYNCWINDOWPOS,
        )
    }
    .map_err(|error| {
        tracing::warn!(%error, "Could not send the meeting window to the back");
        BackgroundError::ReorderFailed
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use windows::Win32::UI::WindowsAndMessaging::{
        CreateWindowExW, DestroyWindow, IsIconic, SW_SHOWMINNOACTIVE, SW_SHOWNOACTIVATE,
        ShowWindow, WS_OVERLAPPEDWINDOW,
    };
    use windows::core::w;

    #[test]
    fn background_rejects_recycled_pinned_and_minimized_targets() {
        let hwnd = unsafe {
            let hwnd = CreateWindowExW(
                WS_EX_TOPMOST,
                w!("STATIC"),
                w!("Pinned meeting test"),
                WS_OVERLAPPEDWINDOW,
                80,
                80,
                480,
                360,
                None,
                None,
                None,
                None,
            )
            .unwrap();
            let _ = ShowWindow(hwnd, SW_SHOWNOACTIVATE);
            hwnd
        };
        let en = Win32WindowEnumerator::new();
        let win = en.query_window(hwnd.0 as isize).unwrap().unwrap();
        assert_ne!(win.ex_style & WS_EX_TOPMOST.0, 0);
        let mut previous = win.clone();
        previous.process_start_time_100ns = win.process_start_time_100ns.saturating_add(1);
        assert_eq!(
            lower_target(&previous),
            Err(BackgroundError::TargetUnavailable)
        );
        assert_eq!(lower_target(&win), Err(BackgroundError::AlwaysOnTop));
        assert_ne!(
            en.query_window(win.hwnd).unwrap().unwrap().ex_style & WS_EX_TOPMOST.0,
            0
        );
        unsafe {
            let _ = ShowWindow(hwnd, SW_SHOWMINNOACTIVE);
        }
        assert_eq!(lower_target(&win), Err(BackgroundError::TargetUnavailable));
        assert!(unsafe { IsIconic(hwnd).as_bool() });
        unsafe {
            DestroyWindow(hwnd).unwrap();
        }
    }
}
