use crate::config::types::{MeetingCaptureError, Result};
use std::marker::PhantomData;
use std::sync::OnceLock;
use windows::Win32::Foundation::RPC_E_CHANGED_MODE;
use windows::Win32::Graphics::Dxgi::{
    DXGI_ERROR_DEVICE_HUNG, DXGI_ERROR_DEVICE_REMOVED, DXGI_ERROR_DEVICE_RESET,
    DXGI_ERROR_DRIVER_INTERNAL_ERROR,
};
use windows::Win32::System::Com::CoIncrementMTAUsage;
use windows::Win32::System::WinRT::{RO_INIT_MULTITHREADED, RoInitialize, RoUninitialize};
use windows::core::Error as WinError;

/// Process-lifetime MTA anchor keeping COM/WinRT activation factories alive
/// while `windows::core::imp::FactoryCache` statics retain raw factory pointers
/// across per-thread `RoInitialize` / `RoUninitialize` cycles.
static PROCESS_MTA_ANCHOR: OnceLock<usize> = OnceLock::new();

fn ensure_process_mta_anchor() {
    let _ = PROCESS_MTA_ANCHOR.get_or_init(|| {
        // SAFETY: `CoIncrementMTAUsage` increments the process-wide MTA usage count
        // without altering the calling thread's apartment. The cookie is intentionally
        // kept for the lifetime of the process to match `windows`'s `'static FactoryCache`.
        unsafe { CoIncrementMTAUsage().map(|c| c.0 as usize).unwrap_or(0) }
    });
}

/// RAII guard for WinRT apartment initialization (`RO_INIT_MULTITHREADED`).
///
/// Calls `RoInitialize(RO_INIT_MULTITHREADED)` on creation and `RoUninitialize()`
/// on drop when the call incremented the thread's WinRT initialization count
/// (`S_OK` or `S_FALSE`). If the thread was already initialized in a different
/// apartment mode (`RPC_E_CHANGED_MODE`), construction still succeeds without
/// calling `RoUninitialize()` on drop.
#[derive(Debug)]
pub struct RoInitGuard {
    should_uninit: bool,
    changed_mode: bool,
    _not_send_sync: PhantomData<*const ()>,
}

impl RoInitGuard {
    pub fn new() -> Result<Self> {
        ensure_process_mta_anchor();
        // SAFETY: `RoInitialize` initializes WinRT for the current thread.
        let res = unsafe { RoInitialize(RO_INIT_MULTITHREADED) };
        match res {
            Ok(()) => Ok(Self {
                should_uninit: true,
                changed_mode: false,
                _not_send_sync: PhantomData,
            }),
            Err(err) if err.code() == RPC_E_CHANGED_MODE => Ok(Self {
                should_uninit: false,
                changed_mode: true,
                _not_send_sync: PhantomData,
            }),
            Err(err) => Err(MeetingCaptureError::Capture(format!(
                "RoInitialize(RO_INIT_MULTITHREADED) failed: {err}"
            ))),
        }
    }

    pub fn changed_mode(&self) -> bool {
        self.changed_mode
    }
}

impl Drop for RoInitGuard {
    fn drop(&mut self) {
        if self.should_uninit {
            // SAFETY: Matches a preceding successful `RoInitialize` on this thread.
            unsafe {
                RoUninitialize();
            }
        }
    }
}

pub(crate) fn win_err(context: &str, err: WinError) -> MeetingCaptureError {
    MeetingCaptureError::Capture(format!("{context}: {err} (0x{:08X})", err.code().0 as u32))
}

pub(crate) fn is_device_lost_error(err: &WinError) -> bool {
    let code = err.code();
    code == DXGI_ERROR_DEVICE_REMOVED
        || code == DXGI_ERROR_DEVICE_RESET
        || code == DXGI_ERROR_DEVICE_HUNG
        || code == DXGI_ERROR_DRIVER_INTERNAL_ERROR
}
