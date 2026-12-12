#![cfg_attr(not(debug_assertions), windows_subsystem = "windows")]

use meeting_capture::app::AppOrchestrator;
use meeting_capture::config::types::{AppConfig, Result};
use meeting_capture::ui::{notify_running_instance_show_main_for_dir, run_workbench_app};
use meeting_capture::{init_logging, resolve_data_dir};
use std::process::ExitCode;

#[cfg(windows)]
struct SingleInstanceGuard {
    handle: windows::Win32::Foundation::HANDLE,
}

#[cfg(windows)]
impl SingleInstanceGuard {
    fn acquire(data_dir: &std::path::Path) -> Result<Option<Self>> {
        use core::ffi::c_void;
        use windows::Win32::Foundation::{
            CloseHandle, ERROR_ACCESS_DENIED, ERROR_ALREADY_EXISTS, GetLastError, HANDLE,
        };

        #[link(name = "kernel32")]
        unsafe extern "system" {
            fn CreateMutexW(
                lp_mutex_attributes: *const c_void,
                b_initial_owner: i32,
                lp_name: *const u16,
            ) -> *mut c_void;
        }

        // Scope mutex by overridden MEETING_CAPTURE_DATA_DIR (matching `resolve_data_dir`'s
        // quote-stripping) so isolated smoke/packaging runs never collide with a user's running
        // tray instance, while normal launches share one mutex.
        let mutex_label = match std::env::var("MEETING_CAPTURE_DATA_DIR") {
            Ok(val) if !val.trim().trim_matches('"').trim().is_empty() => {
                let norm = data_dir.to_string_lossy().to_ascii_lowercase();
                let hash = blake3::hash(norm.as_bytes()).to_hex();
                format!("Local\\MeetingCapture_SingleInstance_{}", &hash[..16])
            }
            _ => "Local\\MeetingCapture_SingleInstance_Mutex".to_string(),
        };
        let mut mutex_wide: Vec<u16> = mutex_label.encode_utf16().collect();
        mutex_wide.push(0);

        // SAFETY: `CreateMutexW` creates or opens a named local mutex with a null-terminated UTF-16 name.
        let raw_ptr = unsafe { CreateMutexW(std::ptr::null(), 0, mutex_wide.as_ptr()) };
        // SAFETY: `GetLastError` queries the thread-local Win32 error immediately following `CreateMutexW`.
        let last_err = unsafe { GetLastError() };
        if raw_ptr.is_null() {
            // Per MSDN: if a higher-integrity (elevated) instance already created the named
            // mutex in `Local\`, `CreateMutexW` fails with `ERROR_ACCESS_DENIED` (5), which
            // means another instance is already running.
            if last_err == ERROR_ACCESS_DENIED {
                return Ok(None);
            }
            return Err(meeting_capture::MeetingCaptureError::Win32(format!(
                "CreateMutexW single-instance check failed: 0x{:08X}",
                last_err.0
            )));
        }
        let handle = HANDLE(raw_ptr);

        if last_err == ERROR_ALREADY_EXISTS {
            // SAFETY: Close the duplicate handle before exiting cleanly.
            unsafe {
                let _ = CloseHandle(handle);
            }
            return Ok(None);
        }

        Ok(Some(Self { handle }))
    }
}

#[cfg(windows)]
impl Drop for SingleInstanceGuard {
    fn drop(&mut self) {
        if !self.handle.is_invalid() {
            // SAFETY: `self.handle` is owned exclusively by this guard.
            unsafe {
                let _ = windows::Win32::Foundation::CloseHandle(self.handle);
            }
            self.handle = windows::Win32::Foundation::HANDLE::default();
        }
    }
}

#[cfg(windows)]
fn run_app(logging_guard: &mut Option<meeting_capture::LoggingGuard>) -> Result<()> {
    let data_dir = resolve_data_dir();

    // Acquire single-instance guard BEFORE opening log files so a duplicate launch never contends
    // on the active rolling log file, and retry FindWindowW briefly in case instance #1 is still
    // initializing its Win32PlatformBridge HWND.
    let Some(_instance_guard) = SingleInstanceGuard::acquire(&data_dir)? else {
        for attempt in 0..8 {
            if notify_running_instance_show_main_for_dir(&data_dir) {
                break;
            }
            if attempt < 7 {
                std::thread::sleep(std::time::Duration::from_millis(75));
            }
        }
        return Ok(());
    };

    *logging_guard = init_logging(&data_dir.join("logs"))?;

    let config = match AppConfig::load_from_dir(&data_dir) {
        Ok(cfg) => cfg,
        Err(err @ meeting_capture::MeetingCaptureError::TomlDeserialize(_)) => {
            tracing::error!(
                error = %err,
                "Failed to parse config.toml; backing up corrupt file and falling back to defaults"
            );
            let cfg_path = data_dir.join("config.toml");
            let fallback = AppConfig::default().validated();
            if cfg_path.exists() {
                let ts = chrono::Utc::now().format("%Y%m%d_%H%M%S");
                let backup = data_dir.join(format!("config.toml.corrupt.{ts}"));
                match std::fs::rename(&cfg_path, &backup) {
                    Ok(()) => {
                        let _ = fallback.save_to_dir(&data_dir);
                    }
                    Err(rename_err) => {
                        tracing::error!(
                            error = %rename_err,
                            "Unable to back up corrupt config.toml; using in-memory defaults without overwriting disk"
                        );
                    }
                }
            } else {
                let _ = fallback.save_to_dir(&data_dir);
            }
            fallback
        }
        Err(err) => {
            tracing::error!(
                error = %err,
                "Transient I/O error reading config.toml; using in-memory defaults without overwriting disk"
            );
            AppConfig::default().validated()
        }
    };
    let orchestrator = AppOrchestrator::new(config.clone(), &data_dir)?;

    run_workbench_app(config, data_dir, orchestrator)?;
    tracing::info!("MeetingCapture exited cleanly");
    Ok(())
}

#[cfg(not(windows))]
fn run_app(_logging_guard: &mut Option<meeting_capture::LoggingGuard>) -> Result<()> {
    Err(meeting_capture::MeetingCaptureError::Win32(
        "MeetingCapture GUI requires Windows".to_string(),
    ))
}

fn main() -> ExitCode {
    // Hold the logging guard in `main` so fatal startup/runtime errors are flushed to disk
    // before the background log writer shuts down.
    let mut logging_guard = None;
    let res = run_app(&mut logging_guard);
    if let Err(err) = res {
        tracing::error!(error = %err, "MeetingCapture fatal error");
        let msg = format!("MeetingCapture failed to start:\n\n{err}");
        eprintln!("{msg}");
        #[cfg(all(windows, not(debug_assertions)))]
        {
            use windows::Win32::UI::WindowsAndMessaging::{MB_ICONERROR, MB_OK, MessageBoxW};
            use windows::core::{PCWSTR, w};
            let mut wide: Vec<u16> = msg.encode_utf16().collect();
            wide.push(0);
            // SAFETY: Displays a modal error message when stderr is detached (`windows_subsystem = "windows"`).
            unsafe {
                let _ = MessageBoxW(
                    None,
                    PCWSTR(wide.as_ptr()),
                    w!("MeetingCapture Fatal Error"),
                    MB_OK | MB_ICONERROR,
                );
            }
        }
        drop(logging_guard);
        return ExitCode::FAILURE;
    }
    drop(logging_guard);
    ExitCode::SUCCESS
}
