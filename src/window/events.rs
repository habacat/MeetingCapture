use crate::config::types::{MeetingCaptureError, Result};
use crossbeam_channel::Sender;
use std::marker::PhantomData;
use std::sync::Arc;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum WindowLifecycleEvent {
    LocationChanged { hwnd: isize },
    Minimized { hwnd: isize },
    Restored { hwnd: isize },
    Destroyed { hwnd: isize },
    ForegroundChanged { hwnd: isize },
}

/// Watches Win32 lifecycle events for a target process/window using `SetWinEventHook`.
///
/// Must be created and dropped on the UI thread running the Win32 message loop (`!Send`, `!Sync`).
pub struct WinEventWatcher {
    target_pid: u32,
    target_hwnd: isize,
    hook_handles: Vec<isize>,
    _not_send_sync: PhantomData<*const ()>,
}

impl std::fmt::Debug for WinEventWatcher {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("WinEventWatcher")
            .field("target_pid", &self.target_pid)
            .field("target_hwnd", &self.target_hwnd)
            .field("hook_count", &self.hook_handles.len())
            .finish()
    }
}

impl WinEventWatcher {
    pub fn target_pid(&self) -> u32 {
        self.target_pid
    }

    pub fn target_hwnd(&self) -> isize {
        self.target_hwnd
    }

    pub fn start(
        target_pid: u32,
        target_hwnd: isize,
        sender: Sender<WindowLifecycleEvent>,
    ) -> Result<Self> {
        Self::start_with_wakeup(target_pid, target_hwnd, sender, None)
    }

    /// Starts watching target window lifecycle events and optionally invokes `on_event` after
    /// enqueuing an event so an idle UI message loop wakes immediately without polling lag.
    pub fn start_with_wakeup(
        target_pid: u32,
        target_hwnd: isize,
        sender: Sender<WindowLifecycleEvent>,
        on_event: Option<Arc<dyn Fn() + Send + Sync>>,
    ) -> Result<Self> {
        if target_pid == 0 || target_hwnd == 0 {
            return Err(MeetingCaptureError::InvalidArgument(
                "WinEventWatcher requires non-zero target_pid and target_hwnd".to_string(),
            ));
        }

        #[cfg(windows)]
        {
            win32_hooks::register_hooks(target_pid, target_hwnd, sender, on_event)
        }
        #[cfg(not(windows))]
        {
            let _ = (sender, on_event);
            Ok(Self {
                target_pid,
                target_hwnd,
                hook_handles: Vec::new(),
                _not_send_sync: PhantomData,
            })
        }
    }
}

impl Drop for WinEventWatcher {
    fn drop(&mut self) {
        #[cfg(windows)]
        {
            win32_hooks::unregister_hooks(&mut self.hook_handles);
        }
    }
}

#[cfg(windows)]
mod win32_hooks {
    use super::*;
    use std::collections::HashMap;
    use std::sync::atomic::{AtomicU32, Ordering};
    use std::sync::{Arc, OnceLock, RwLock};
    use windows::Win32::Foundation::HWND;
    use windows::Win32::UI::Accessibility::{HWINEVENTHOOK, SetWinEventHook, UnhookWinEvent};
    use windows::Win32::UI::WindowsAndMessaging::{
        CHILDID_SELF, EVENT_OBJECT_DESTROY, EVENT_OBJECT_LOCATIONCHANGE, EVENT_SYSTEM_FOREGROUND,
        EVENT_SYSTEM_MINIMIZEEND, EVENT_SYSTEM_MINIMIZESTART, EVENT_SYSTEM_MOVESIZEEND,
        OBJID_WINDOW, WINEVENT_OUTOFCONTEXT, WINEVENT_SKIPOWNPROCESS,
    };

    struct WatcherState {
        target_hwnd: isize,
        sender: Sender<WindowLifecycleEvent>,
        last_location_ms: AtomicU32,
        on_event: Option<Arc<dyn Fn() + Send + Sync>>,
    }

    fn hook_registry() -> &'static RwLock<HashMap<isize, Arc<WatcherState>>> {
        static REGISTRY: OnceLock<RwLock<HashMap<isize, Arc<WatcherState>>>> = OnceLock::new();
        REGISTRY.get_or_init(|| RwLock::new(HashMap::new()))
    }

    pub fn register_hooks(
        target_pid: u32,
        target_hwnd: isize,
        sender: Sender<WindowLifecycleEvent>,
        on_event: Option<Arc<dyn Fn() + Send + Sync>>,
    ) -> Result<WinEventWatcher> {
        let state = Arc::new(WatcherState {
            target_hwnd,
            sender,
            last_location_ms: AtomicU32::new(0),
            on_event,
        });
        let target_flags = WINEVENT_OUTOFCONTEXT | WINEVENT_SKIPOWNPROCESS;
        // Do NOT pass WINEVENT_SKIPOWNPROCESS for EVENT_SYSTEM_FOREGROUND so switching focus
        // from the meeting app onto MeetingCapture itself still notifies auto-hide bar logic.
        let fg_flags = WINEVENT_OUTOFCONTEXT;
        let mut hook_handles: Vec<isize> = Vec::with_capacity(5);

        let ranges = [
            (
                EVENT_SYSTEM_MINIMIZESTART,
                EVENT_SYSTEM_MINIMIZEEND,
                target_pid,
                target_flags,
            ),
            (
                EVENT_SYSTEM_MOVESIZEEND,
                EVENT_SYSTEM_MOVESIZEEND,
                target_pid,
                target_flags,
            ),
            (
                EVENT_OBJECT_DESTROY,
                EVENT_OBJECT_DESTROY,
                target_pid,
                target_flags,
            ),
            (
                EVENT_OBJECT_LOCATIONCHANGE,
                EVENT_OBJECT_LOCATIONCHANGE,
                target_pid,
                target_flags,
            ),
            (
                EVENT_SYSTEM_FOREGROUND,
                EVENT_SYSTEM_FOREGROUND,
                0,
                fg_flags,
            ),
        ];

        for (min_ev, max_ev, pid_filter, flags) in ranges {
            // SAFETY: `SetWinEventHook` with `WINEVENT_OUTOFCONTEXT` does not inject a DLL;
            // `winevent_proc` is a plain `extern "system"` callback registered in our static map.
            let hook = unsafe {
                SetWinEventHook(
                    min_ev,
                    max_ev,
                    None,
                    Some(winevent_proc),
                    pid_filter,
                    0,
                    flags,
                )
            };
            if hook.is_invalid() {
                unregister_hooks(&mut hook_handles);
                return Err(MeetingCaptureError::Win32(format!(
                    "SetWinEventHook failed for range 0x{min_ev:X}..=0x{max_ev:X}"
                )));
            }
            let raw = hook.0 as isize;
            let mut guard = hook_registry()
                .write()
                .unwrap_or_else(|poisoned| poisoned.into_inner());
            guard.insert(raw, Arc::clone(&state));
            hook_handles.push(raw);
        }

        Ok(WinEventWatcher {
            target_pid,
            target_hwnd,
            hook_handles,
            _not_send_sync: PhantomData,
        })
    }

    pub fn unregister_hooks(hook_handles: &mut Vec<isize>) {
        {
            let mut guard = hook_registry()
                .write()
                .unwrap_or_else(|poisoned| poisoned.into_inner());
            for &raw in hook_handles.iter() {
                guard.remove(&raw);
            }
        }
        for raw in hook_handles.drain(..) {
            if raw != 0 {
                let hook = HWINEVENTHOOK(raw as *mut core::ffi::c_void);
                // SAFETY: `hook` was returned by `SetWinEventHook` on this thread and has not been unhooked yet.
                unsafe {
                    let _ = UnhookWinEvent(hook);
                }
            }
        }
    }

    unsafe extern "system" fn winevent_proc(
        hwineventhook: HWINEVENTHOOK,
        event: u32,
        hwnd: HWND,
        id_object: i32,
        id_child: i32,
        _id_event_thread: u32,
        dwms_event_time: u32,
    ) {
        let _ = std::panic::catch_unwind(|| {
            if id_object != OBJID_WINDOW.0 || id_child != CHILDID_SELF as i32 || hwnd.0.is_null() {
                return;
            }

            // Never block inside WINEVENTPROC.
            let state = {
                let guard = match hook_registry().try_read() {
                    Ok(g) => g,
                    Err(std::sync::TryLockError::Poisoned(p)) => p.into_inner(),
                    Err(std::sync::TryLockError::WouldBlock) => return,
                };
                let Some(st) = guard.get(&(hwineventhook.0 as isize)) else {
                    return;
                };
                Arc::clone(st)
            };

            let raw_hwnd = hwnd.0 as isize;
            let lifecycle_event = match event {
                EVENT_SYSTEM_FOREGROUND => {
                    Some(WindowLifecycleEvent::ForegroundChanged { hwnd: raw_hwnd })
                }
                EVENT_OBJECT_LOCATIONCHANGE if raw_hwnd == state.target_hwnd => {
                    // Throttle high-frequency drag/resize location floods and reserve half the
                    // channel capacity so critical Destroyed/Minimized/Restored events never drop.
                    if state
                        .sender
                        .capacity()
                        .is_some_and(|cap| state.sender.len().saturating_mul(2) >= cap)
                    {
                        return;
                    }
                    let prev_ms = state.last_location_ms.load(Ordering::Relaxed);
                    if prev_ms != 0 && dwms_event_time.wrapping_sub(prev_ms) < 16 {
                        return;
                    }
                    state
                        .last_location_ms
                        .store(dwms_event_time, Ordering::Relaxed);
                    Some(WindowLifecycleEvent::LocationChanged { hwnd: raw_hwnd })
                }
                EVENT_SYSTEM_MOVESIZEEND if raw_hwnd == state.target_hwnd => {
                    // Always deliver the final resting geometry unthrottled after drag/resize/snap.
                    state
                        .last_location_ms
                        .store(dwms_event_time, Ordering::Relaxed);
                    Some(WindowLifecycleEvent::LocationChanged { hwnd: raw_hwnd })
                }
                EVENT_SYSTEM_MINIMIZESTART if raw_hwnd == state.target_hwnd => {
                    Some(WindowLifecycleEvent::Minimized { hwnd: raw_hwnd })
                }
                EVENT_SYSTEM_MINIMIZEEND if raw_hwnd == state.target_hwnd => {
                    Some(WindowLifecycleEvent::Restored { hwnd: raw_hwnd })
                }
                EVENT_OBJECT_DESTROY if raw_hwnd == state.target_hwnd => {
                    Some(WindowLifecycleEvent::Destroyed { hwnd: raw_hwnd })
                }
                _ => None,
            };

            if let Some(ev) = lifecycle_event
                && state.sender.try_send(ev).is_ok()
                && let Some(wake) = &state.on_event
            {
                wake();
            }
        });
    }
}
