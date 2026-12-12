use meeting_capture::app::AppOrchestrator;
use meeting_capture::capture::{
    CaptureCapabilities, CaptureSessionConfig, RoInitGuard, WgcCaptureSession,
};
use meeting_capture::window::WindowEnumerator;
use meeting_capture::{AppConfig, GpuBackend, WindowIdentity};
use std::path::PathBuf;
use std::sync::Arc;
use std::time::{SystemTime, UNIX_EPOCH};
use windows::Win32::UI::WindowsAndMessaging::{
    CreateWindowExW, DestroyWindow, WS_OVERLAPPEDWINDOW,
};
use windows::core::PCWSTR;

struct TempDir(PathBuf);

impl TempDir {
    fn new(name: &str) -> Self {
        let nanos = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .map(|d| d.as_nanos())
            .unwrap_or(0);
        let p = std::env::temp_dir().join(format!(
            "mc_winrt_repro_{name}_{}_{}",
            std::process::id(),
            nanos
        ));
        let _ = std::fs::remove_dir_all(&p);
        std::fs::create_dir_all(&p).unwrap();
        Self(p)
    }
}

impl Drop for TempDir {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.0);
    }
}

struct EmptyEnumerator;

impl WindowEnumerator for EmptyEnumerator {
    fn enumerate_windows(&self) -> meeting_capture::Result<Vec<WindowIdentity>> {
        Ok(Vec::new())
    }

    fn query_window(&self, _hwnd: isize) -> meeting_capture::Result<Option<WindowIdentity>> {
        Ok(None)
    }

    fn foreground_hwnd(&self) -> Option<isize> {
        None
    }
}

/// Regression test for STATUS_ACCESS_VIOLATION (0xc0000005) when `RoInitGuard::drop`
/// calls `RoUninitialize()` and tears down WinRT while `windows` `FactoryCache`
/// retains static activation-factory pointers across sequential probes/sessions.
#[test]
fn winrt_factory_cache_survives_ro_uninit_and_reinit() {
    // 1. Consecutive capability probes on an uninitialized thread.
    let c0 = CaptureCapabilities::probe();
    assert!(c0.d3d11_supported);
    let c1 = CaptureCapabilities::probe_with_backend(GpuBackend::Direct3D11);
    assert!(c1.d3d11_supported);
    let c2 = CaptureCapabilities::probe_with_backend(GpuBackend::Direct3D12);
    assert!(c2.d3d11_supported);

    // 2. Cross-thread sequential capability probes.
    for _ in 0..2 {
        std::thread::spawn(|| {
            let caps = CaptureCapabilities::probe();
            assert!(caps.d3d11_supported);
        })
        .join()
        .expect("probe thread panicked");
    }

    // 3. Sequential AppOrchestrator create + startup + shutdown cycles without outer STA COM.
    for i in 0..2 {
        let dir = TempDir::new(&format!("orch_{i}"));
        let mut orch = AppOrchestrator::with_enumerator(
            AppConfig::default(),
            &dir.0,
            Arc::new(EmptyEnumerator),
        )
        .expect("AppOrchestrator::with_enumerator");
        orch.startup().expect("AppOrchestrator::startup");
        orch.shutdown();
    }

    // 4. Sequential WgcCaptureSession::start across RoInitGuard-scoped threads.
    for _ in 0..2 {
        std::thread::spawn(|| {
            let _ro = RoInitGuard::new().expect("RoInitGuard::new");
            let class_w: Vec<u16> = "STATIC\0".encode_utf16().collect();
            let title_w: Vec<u16> = "WinrtReinitWindow\0".encode_utf16().collect();
            let hwnd = unsafe {
                CreateWindowExW(
                    Default::default(),
                    PCWSTR(class_w.as_ptr()),
                    PCWSTR(title_w.as_ptr()),
                    WS_OVERLAPPEDWINDOW,
                    0,
                    0,
                    200,
                    200,
                    None,
                    None,
                    None,
                    None,
                )
                .expect("CreateWindowExW")
            };
            let (tx, _rx) = crossbeam_channel::bounded(2);
            // Whether CreateForWindow succeeds or returns E_INVALIDARG (0x80070057) on an unshown
            // window / non-Default desktop, it must never dereference a stale FactoryCache pointer.
            let res = WgcCaptureSession::start(
                hwnd.0 as isize,
                GpuBackend::Direct3D11,
                CaptureSessionConfig::default(),
                tx,
            );
            drop(res);
            unsafe {
                let _ = DestroyWindow(hwnd);
            }
        })
        .join()
        .expect("wgc thread panicked");
    }
}
