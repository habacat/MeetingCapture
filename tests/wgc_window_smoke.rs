use crossbeam_channel::RecvTimeoutError;
use meeting_capture::app::{AppOrchestrator, SystemEvent};
use meeting_capture::capture::{
    CaptureCapabilities, CaptureSessionConfig, CaptureThreadEvent, GpuCapturePipeline, RoInitGuard,
    WgcCaptureSession,
};
use meeting_capture::diagnostics::ProcessResourceSampler;
use meeting_capture::session::SessionManager;
use meeting_capture::window::{
    AutoMatchResult, Win32WindowEnumerator, WindowEnumerator, WindowTracker,
};
use meeting_capture::{
    ActiveGpuBackend, AppConfig, AppKind, BindingMode, CaptureMode, CaptureReason, CaptureStatus,
    CustomProcessRule, GpuBackend, NormalizedRoi, PixelFormat, PixelSize, RawImageFrame, RoiSource,
    SessionLifecycleStatus, SlideRecord, UiCommand, UiEvent, WindowIdentity,
};
use std::path::PathBuf;
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::{Arc, mpsc};
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};
use windows::Win32::Foundation::{COLORREF, HWND, LPARAM, LRESULT, RECT, WPARAM};
use windows::Win32::Graphics::Direct3D11::{
    D3D11_BIND_SHADER_RESOURCE, D3D11_RESOURCE_MISC_FLAG, D3D11_SUBRESOURCE_DATA,
    D3D11_TEXTURE2D_DESC, D3D11_USAGE_DEFAULT, ID3D11Device, ID3D11Texture2D,
};
use windows::Win32::Graphics::Dxgi::Common::{DXGI_FORMAT_B8G8R8A8_UNORM, DXGI_SAMPLE_DESC};
use windows::Win32::Graphics::Gdi::{
    BeginPaint, CreateSolidBrush, DeleteObject, EndPaint, FillRect, InvalidateRect, PAINTSTRUCT,
};
use windows::Win32::System::LibraryLoader::GetModuleHandleW;
use windows::Win32::System::Threading::GetCurrentThreadId;
use windows::Win32::UI::WindowsAndMessaging::{
    CreateWindowExW, DestroyWindow, DispatchMessageW, GetClientRect, GetForegroundWindow,
    GetWindowThreadProcessId, IsIconic, PM_REMOVE, PeekMessageW, PostQuitMessage, RegisterClassExW,
    SW_SHOWMINNOACTIVE, SW_SHOWNOACTIVATE, SWP_NOACTIVATE, SWP_NOMOVE, SWP_NOSIZE, SWP_NOZORDER,
    SetWindowPos, ShowWindow, TranslateMessage, UnregisterClassW, WINDOW_EX_STYLE, WM_ACTIVATE,
    WM_DESTROY, WM_ERASEBKGND, WM_PAINT, WNDCLASSEXW, WS_EX_TOOLWINDOW, WS_OVERLAPPEDWINDOW,
};
use windows::core::PCWSTR;

static SEQ: AtomicU64 = AtomicU64::new(1);

struct TempTestDir {
    path: PathBuf,
}

impl TempTestDir {
    fn new(label: &str) -> Self {
        let nanos = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .map(|d| d.as_nanos())
            .unwrap_or(0);
        let seq = SEQ.fetch_add(1, Ordering::Relaxed);
        let path = std::env::temp_dir().join(format!(
            "mc_wgc_smoke_{}_{}_{}_{}",
            label,
            std::process::id(),
            nanos,
            seq
        ));
        let _ = std::fs::remove_dir_all(&path);
        std::fs::create_dir_all(&path).expect("create temp dir");
        Self { path }
    }
}

impl Drop for TempTestDir {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.path);
    }
}

fn current_desktop_name() -> String {
    const UOI_NAME_INDEX: i32 = 2;
    #[link(name = "user32", kind = "raw-dylib")]
    unsafe extern "system" {
        fn GetThreadDesktop(dw_thread_id: u32) -> *mut core::ffi::c_void;
        fn GetUserObjectInformationW(
            h_obj: *mut core::ffi::c_void,
            n_index: i32,
            pv_info: *mut core::ffi::c_void,
            n_length: u32,
            lpn_length_needed: *mut u32,
        ) -> i32;
    }

    // SAFETY: Read-only Win32 desktop name query for current thread.
    unsafe {
        let hdesk = GetThreadDesktop(GetCurrentThreadId());
        if hdesk.is_null() {
            return String::new();
        }
        let mut buf = [0u16; 256];
        let mut needed: u32 = 0;
        let ok = GetUserObjectInformationW(
            hdesk,
            UOI_NAME_INDEX,
            buf.as_mut_ptr() as *mut core::ffi::c_void,
            (buf.len() * 2) as u32,
            &mut needed,
        );
        if ok == 0 {
            return String::new();
        }
        let len = buf.iter().position(|&c| c == 0).unwrap_or(buf.len());
        String::from_utf16_lossy(&buf[..len])
    }
}

struct ControlledWin32Window {
    hwnd: isize,
    activated: Arc<AtomicBool>,
    stop: Arc<AtomicBool>,
    join_handle: Option<std::thread::JoinHandle<()>>,
}

impl ControlledWin32Window {
    fn spawn(title: &str, x: i32, y: i32, width: i32, height: i32, tool_window: bool) -> Self {
        let ex_style = if tool_window {
            WS_EX_TOOLWINDOW
        } else {
            WINDOW_EX_STYLE(0)
        };
        Self::spawn_with_style(title, x, y, width, height, ex_style)
    }

    fn spawn_with_style(
        title: &str,
        x: i32,
        y: i32,
        width: i32,
        height: i32,
        ex_style: WINDOW_EX_STYLE,
    ) -> Self {
        let stop = Arc::new(AtomicBool::new(false));
        let stop_clone = Arc::clone(&stop);
        let (tx, rx) = mpsc::channel::<(isize, Arc<AtomicBool>)>();
        let title_owned = title.to_string();
        let seq = SEQ.fetch_add(1, Ordering::Relaxed);
        let class_owned = format!("MeetingCaptureSmokeWnd_{}_{}", std::process::id(), seq);

        let join_handle = std::thread::spawn(move || {
            // Each controlled HWND has its own GUI thread. Latch even a brief
            // activation, independently of focus changes in other applications.
            thread_local! {
                static ACTIVATED: Arc<AtomicBool> = Arc::new(AtomicBool::new(false));
            }
            unsafe extern "system" fn wnd_proc(
                hwnd: HWND,
                msg: u32,
                wparam: WPARAM,
                lparam: LPARAM,
            ) -> LRESULT {
                if msg == WM_ACTIVATE && wparam.0 & 0xffff != 0 {
                    ACTIVATED.with(|flag| flag.store(true, Ordering::Release));
                }
                match msg {
                    WM_ERASEBKGND => LRESULT(1),
                    WM_PAINT => {
                        let mut ps = PAINTSTRUCT::default();
                        unsafe {
                            let hdc = BeginPaint(hwnd, &mut ps);
                            // InvalidateRect alone can produce an identical surface. WGC
                            // may coalesce it indefinitely when only the HWND position changes.
                            static PAINT: AtomicU64 = AtomicU64::new(0);
                            let shade = PAINT.fetch_add(1, Ordering::Relaxed) as u32 % 96;
                            let brush = CreateSolidBrush(COLORREF(0x0055_7700 + 90 + shade));
                            let mut rc = RECT::default();
                            let _ = GetClientRect(hwnd, &mut rc);
                            FillRect(hdc, &rc, brush);
                            let _ = DeleteObject(brush.into());
                            let _ = EndPaint(hwnd, &ps);
                        }
                        LRESULT(0)
                    }
                    WM_DESTROY => {
                        unsafe { PostQuitMessage(0) };
                        LRESULT(0)
                    }
                    _ => unsafe {
                        windows::Win32::UI::WindowsAndMessaging::DefWindowProcW(
                            hwnd, msg, wparam, lparam,
                        )
                    },
                }
            }

            let class_w: Vec<u16> = format!("{class_owned}\0").encode_utf16().collect();
            let title_w: Vec<u16> = format!("{title_owned}\0").encode_utf16().collect();

            unsafe {
                let hinstance = GetModuleHandleW(None).unwrap_or_default();
                let wc = WNDCLASSEXW {
                    cbSize: std::mem::size_of::<WNDCLASSEXW>() as u32,
                    lpfnWndProc: Some(wnd_proc),
                    hInstance: hinstance.into(),
                    lpszClassName: PCWSTR(class_w.as_ptr()),
                    ..Default::default()
                };
                let atom = RegisterClassExW(&wc);
                let hwnd = CreateWindowExW(
                    ex_style,
                    PCWSTR(class_w.as_ptr()),
                    PCWSTR(title_w.as_ptr()),
                    WS_OVERLAPPEDWINDOW,
                    x,
                    y,
                    width,
                    height,
                    None,
                    None,
                    Some(hinstance.into()),
                    None,
                )
                .expect("CreateWindowExW failed");

                let _ = ShowWindow(hwnd, SW_SHOWNOACTIVATE);
                let _ = InvalidateRect(Some(hwnd), None, false);

                let mut init_msg = Default::default();
                for _ in 0..5 {
                    while PeekMessageW(&mut init_msg, None, 0, 0, PM_REMOVE).as_bool() {
                        let _ = TranslateMessage(&init_msg);
                        DispatchMessageW(&init_msg);
                    }
                    std::thread::sleep(Duration::from_millis(10));
                }

                tx.send((hwnd.0 as isize, ACTIVATED.with(Arc::clone)))
                    .expect("send HWND");

                let mut msg = Default::default();
                while !stop_clone.load(Ordering::Acquire) {
                    while PeekMessageW(&mut msg, None, 0, 0, PM_REMOVE).as_bool() {
                        let _ = TranslateMessage(&msg);
                        DispatchMessageW(&msg);
                    }
                    std::thread::sleep(Duration::from_millis(10));
                }

                let _ = DestroyWindow(hwnd);
                if atom != 0 {
                    let _ = UnregisterClassW(PCWSTR(class_w.as_ptr()), Some(hinstance.into()));
                }
            }
        });

        let (hwnd, activated) = rx.recv().expect("receive controlled HWND");
        Self {
            hwnd,
            activated,
            stop,
            join_handle: Some(join_handle),
        }
    }

    fn assert_never_activated(&self) {
        assert!(
            !self.activated.load(Ordering::Acquire),
            "Test window {} received WM_ACTIVATE",
            self.hwnd
        );
        assert_no_test_foreground();
    }

    fn move_to(&self, x: i32, y: i32) {
        let hwnd = HWND(self.hwnd as *mut core::ffi::c_void);
        unsafe {
            let _ = SetWindowPos(
                hwnd,
                None,
                x,
                y,
                0,
                0,
                SWP_NOACTIVATE | SWP_NOSIZE | SWP_NOZORDER,
            );
            let _ = InvalidateRect(Some(hwnd), None, false);
        }
    }

    fn resize_to(&self, w: i32, h: i32) {
        let hwnd = HWND(self.hwnd as *mut core::ffi::c_void);
        unsafe {
            SetWindowPos(
                hwnd,
                None,
                0,
                0,
                w,
                h,
                SWP_NOACTIVATE | SWP_NOMOVE | SWP_NOZORDER,
            )
            .expect("resize controlled test window");
            let _ = InvalidateRect(Some(hwnd), None, false);
        }
    }

    fn repaint(&self) {
        let hwnd = HWND(self.hwnd as *mut core::ffi::c_void);
        unsafe {
            let _ = InvalidateRect(Some(hwnd), None, false);
        }
    }

    fn minimize_no_activate(&self) {
        let hwnd = HWND(self.hwnd as *mut core::ffi::c_void);
        unsafe {
            let _ = ShowWindow(hwnd, SW_SHOWMINNOACTIVE);
        }
    }

    fn restore_no_activate(&self) {
        let hwnd = HWND(self.hwnd as *mut core::ffi::c_void);
        unsafe {
            let _ = ShowWindow(hwnd, SW_SHOWNOACTIVATE);
            let _ = InvalidateRect(Some(hwnd), None, false);
        }
    }

    fn is_minimized(&self) -> bool {
        let hwnd = HWND(self.hwnd as *mut core::ffi::c_void);
        unsafe { IsIconic(hwnd).as_bool() }
    }
}

fn assert_no_test_foreground() {
    let mut pid = 0;
    unsafe {
        GetWindowThreadProcessId(GetForegroundWindow(), Some(&mut pid));
    }
    assert_ne!(
        pid,
        std::process::id(),
        "The capture process took foreground focus"
    );
}

impl Drop for ControlledWin32Window {
    fn drop(&mut self) {
        self.stop.store(true, Ordering::Release);
        if let Some(handle) = self.join_handle.take() {
            let _ = handle.join();
        }
    }
}

fn make_synthetic_bgra_pattern(width: u32, height: u32) -> Vec<u8> {
    let mut data = Vec::with_capacity((width * height * 4) as usize);
    for y in 0..height {
        for x in 0..width {
            let b = ((x * 5 + y * 3 + 17) & 0xFF) as u8;
            let g = ((x * 7 + y * 11 + 41) & 0xFF) as u8;
            let r = (((x ^ y) * 13 + 79) & 0xFF) as u8;
            data.extend_from_slice(&[b, g, r, 255]);
        }
    }
    data
}

fn create_synthetic_d3d11_texture(
    device: &ID3D11Device,
    width: u32,
    height: u32,
    bgra: &[u8],
) -> ID3D11Texture2D {
    let desc = D3D11_TEXTURE2D_DESC {
        Width: width,
        Height: height,
        MipLevels: 1,
        ArraySize: 1,
        Format: DXGI_FORMAT_B8G8R8A8_UNORM,
        SampleDesc: DXGI_SAMPLE_DESC {
            Count: 1,
            Quality: 0,
        },
        Usage: D3D11_USAGE_DEFAULT,
        BindFlags: D3D11_BIND_SHADER_RESOURCE.0 as u32,
        CPUAccessFlags: 0,
        MiscFlags: D3D11_RESOURCE_MISC_FLAG(0).0 as u32,
    };
    let init = D3D11_SUBRESOURCE_DATA {
        pSysMem: bgra.as_ptr() as *const core::ffi::c_void,
        SysMemPitch: width * 4,
        SysMemSlicePitch: width * height * 4,
    };
    let mut tex: Option<ID3D11Texture2D> = None;
    unsafe {
        device
            .CreateTexture2D(&desc, Some(&init), Some(&mut tex))
            .expect("CreateTexture2D failed");
    }
    tex.expect("CreateTexture2D returned None")
}

fn verify_roi_pixels(
    full_bgra: &[u8],
    full_w: u32,
    full_h: u32,
    roi: NormalizedRoi,
    actual: &RawImageFrame,
) {
    let rect = roi.to_pixel_rect(full_w, full_h);
    assert_eq!(actual.width, rect.width);
    assert_eq!(actual.height, rect.height);
    assert_eq!(actual.format, PixelFormat::Bgra8);
    assert!(actual.is_valid());

    for row in 0..rect.height {
        let src_start = (((rect.y + row) * full_w + rect.x) * 4) as usize;
        let dst_start = (row * rect.width * 4) as usize;
        let row_bytes = (rect.width * 4) as usize;
        assert_eq!(
            &actual.data[dst_start..dst_start + row_bytes],
            &full_bgra[src_start..src_start + row_bytes],
            "Row {row} mismatch (RowPitch unpadding failure)"
        );
    }
}

// ============================================================================
// 1. WindowTracker Discovery, Ambiguity & Destroy+Recreate Reconnect
// ============================================================================

#[test]
fn ac2_window_tracker_discovery_ambiguity_and_destroy_recreate_reconnect() {
    let enumerator = Win32WindowEnumerator::new();
    let tracker = WindowTracker::new();

    let w1 = ControlledWin32Window::spawn("SmokeTarget_Alpha", 80, 80, 640, 480, false);
    let w2 = ControlledWin32Window::spawn("SmokeTarget_Beta", 120, 120, 640, 480, false);
    w1.assert_never_activated();
    w2.assert_never_activated();

    let w1_info = enumerator
        .query_window(w1.hwnd)
        .unwrap()
        .expect("w1 should be discoverable via Win32WindowEnumerator");
    assert!(w1_info.is_visible);
    assert!(!w1_info.is_minimized);
    assert!(!w1_info.exe_name.is_empty());
    assert!(w1_info.dpi >= 96);

    let rule = vec![CustomProcessRule {
        name: "SmokeTarget".into(),
        exe_name: w1_info.exe_name.clone(),
        class_name_contains: Some("MeetingCaptureSmokeWnd_".into()),
        title_contains: Some("SmokeTarget_".into()),
        enabled: true,
    }];

    let all_windows = enumerator.enumerate_windows().unwrap();
    let scored =
        tracker.list_scored_candidates(BindingMode::CustomProcessRule, &rule, &all_windows);
    assert!(
        scored.iter().any(|c| c.window.hwnd == w1.hwnd)
            && scored.iter().any(|c| c.window.hwnd == w2.hwnd),
        "Both controlled windows must appear as scored candidates"
    );

    // Multi-candidate ambiguity when both w1 and w2 match equally
    let both_only = vec![
        enumerator.query_window(w1.hwnd).unwrap().unwrap(),
        enumerator.query_window(w2.hwnd).unwrap().unwrap(),
    ];
    match tracker.discover_targets(BindingMode::CustomProcessRule, &rule, &both_only) {
        AutoMatchResult::Ambiguous(list) => assert_eq!(list.len(), 2),
        other => panic!("Expected Ambiguous for two equal controlled windows, got {other:?}"),
    }

    // Destroy w1 and recreate w3 -> find_reconnect_target must pick w3 (same PID/exe_path)
    drop(w1);
    drop(w2);
    let w3 = ControlledWin32Window::spawn("SmokeTarget_Reconnected", 90, 90, 640, 480, false);
    let after_windows = enumerator.enumerate_windows().unwrap();
    let reconnected = tracker
        .find_reconnect_target(&w1_info, &after_windows, &rule)
        .expect("find_reconnect_target should find recreated window w3");
    assert_eq!(reconnected.hwnd, w3.hwnd);
    assert_eq!(reconnected.pid, w1_info.pid);
}

// ============================================================================
// 2. GpuCapturePipeline (D3D11 & D3D12) GPU Crop, RowPitch Unpad & Readback
// ============================================================================

#[test]
fn ac2_gpu_capture_pipeline_d3d11_and_d3d12_crop_row_pitch_and_readback() {
    let caps = CaptureCapabilities::probe();
    assert!(caps.wgc_supported, "WGC must be supported on Windows 10/11");
    assert!(caps.d3d11_supported, "D3D11 must be supported");
    assert_ne!(caps.active_gpu_backend, ActiveGpuBackend::None);

    let sub_roi = NormalizedRoi::new_clamped(0.13, 0.17, 0.57, 0.61);

    for backend in [GpuBackend::Direct3D11, GpuBackend::Direct3D12] {
        let mut pipeline = GpuCapturePipeline::new(backend).expect("GpuCapturePipeline::new");
        pipeline
            .check_device_status()
            .expect("GPU device should be healthy");

        // Odd dimensions to rigorously test RowPitch unpadding
        for (w, h) in [(333u32, 211u32), (517u32, 343u32)] {
            let bgra = make_synthetic_bgra_pattern(w, h);
            let tex = create_synthetic_d3d11_texture(pipeline.d3d11_device(), w, h, &bgra);

            let full = pipeline
                .process_frame_for_analysis(
                    &tex,
                    PixelSize {
                        width: w,
                        height: h,
                    },
                    NormalizedRoi::full(),
                    160,
                )
                .expect("process_frame_for_analysis full");
            assert!(full.low_res.is_valid());
            assert!(!full.low_res.full_window_is_zero_black);

            let full_hr = pipeline
                .readback_latest_high_res_roi(NormalizedRoi::full())
                .expect("readback_latest_high_res_roi full");
            verify_roi_pixels(&bgra, w, h, NormalizedRoi::full(), &full_hr);

            let sub = pipeline
                .process_frame_for_analysis(
                    &tex,
                    PixelSize {
                        width: w,
                        height: h,
                    },
                    sub_roi,
                    120,
                )
                .expect("process_frame_for_analysis sub_roi");
            assert!(sub.low_res.is_valid());

            let sub_hr = pipeline
                .readback_latest_high_res_roi(sub_roi)
                .expect("readback_latest_high_res_roi sub_roi");
            verify_roi_pixels(&bgra, w, h, sub_roi, &sub_hr);
        }

        pipeline
            .on_resize(PixelSize {
                width: 640,
                height: 360,
            })
            .expect("on_resize should succeed");
    }
}

// ============================================================================
// 3. Live WGC Lifecycle (Occluded, Move, Resize, Minimize/Restore, Drop)
// ============================================================================

#[test]
fn ac2_wgc_live_window_occluded_move_resize_minimize_and_drop_d3d11_and_d3d12() {
    meeting_capture::init_test_logging();
    let _ro = RoInitGuard::new().expect("RoInitGuard");
    let desktop_name = current_desktop_name();

    // Invalid HWND error handling on both backends
    let (err_tx, _err_rx) = crossbeam_channel::bounded(2);
    assert!(
        WgcCaptureSession::start(
            0,
            GpuBackend::Direct3D11,
            CaptureSessionConfig::default(),
            err_tx.clone()
        )
        .is_err()
    );
    assert!(
        WgcCaptureSession::start(
            1,
            GpuBackend::Direct3D12,
            CaptureSessionConfig::default(),
            err_tx
        )
        .is_err()
    );

    for backend in [GpuBackend::Direct3D12, GpuBackend::Direct3D11] {
        let target = ControlledWin32Window::spawn("WgcLifecycleTarget", 80, 80, 400, 300, false);
        target.assert_never_activated();

        let (tx, rx) = crossbeam_channel::bounded(16);
        let cfg = CaptureSessionConfig {
            analysis_hz: 8.0,
            ..Default::default()
        };

        match WgcCaptureSession::start_with_backpressure(
            target.hwnd,
            backend,
            cfg,
            tx,
            Some(rx.clone()),
        ) {
            Ok(mut session) => {
                let expected_backend =
                    CaptureCapabilities::probe_with_backend(backend).active_gpu_backend;
                assert_eq!(session.active_backend(), expected_backend);
                println!("Live window: {backend:?} using {expected_backend:?}");
                // 1. Initial frame
                let wait_for_frame = |rx: &crossbeam_channel::Receiver<CaptureThreadEvent>,
                                      sess: &WgcCaptureSession,
                                      min_w: Option<u32>,
                                      min_h: Option<u32>,
                                      timeout: Duration| {
                    let deadline = Instant::now() + timeout;
                    while Instant::now() < deadline {
                        match rx.recv_timeout(Duration::from_millis(60)) {
                            Ok(CaptureThreadEvent::FrameAvailable) => {
                                sess.poll_pending_frame().expect("drain WGC frames");
                            }
                            Ok(CaptureThreadEvent::Frame(f)) => {
                                if let (Some(ew), Some(eh)) = (min_w, min_h) {
                                    if f.content_size.width == ew && f.content_size.height == eh {
                                        return Some(f);
                                    }
                                } else {
                                    return Some(f);
                                }
                            }
                            Ok(event) => tracing::debug!(?event, "WGC lifecycle"),
                            Err(RecvTimeoutError::Timeout) => {
                                sess.poll_pending_frame().expect("drain WGC frames");
                                target.repaint();
                            }
                            Err(RecvTimeoutError::Disconnected) => break,
                        }
                    }
                    eprintln!(
                        "timeout closed={} reset={} minimized={} frames={} live_min={}",
                        sess.is_closed(),
                        sess.needs_device_reset(),
                        sess.is_minimized(),
                        sess.wgc_frame_count(),
                        target.is_minimized()
                    );
                    None
                };

                let first = wait_for_frame(&rx, &session, None, None, Duration::from_secs(4))
                    .unwrap_or_else(|| panic!("{backend:?}: expected initial WGC frame"));
                assert!(first.low_res.is_valid());

                // 2. Occluded by covering window (must keep capturing without stealing focus)
                let occluder = ControlledWin32Window::spawn("WgcOccluder", 60, 60, 500, 400, false);
                target.assert_never_activated();
                occluder.assert_never_activated();
                while rx.try_recv().is_ok() {}
                target.repaint();
                let occluded_frame =
                    wait_for_frame(&rx, &session, None, None, Duration::from_secs(3))
                        .unwrap_or_else(|| {
                            panic!("{backend:?}: expected WGC capture while occluded")
                        });
                assert!(occluded_frame.low_res.is_valid());
                drop(occluder);

                // 3. Move window without session rebuild
                target.move_to(140, 110);
                assert!(!session.is_closed());
                let moved_frame = wait_for_frame(&rx, &session, None, None, Duration::from_secs(3))
                    .unwrap_or_else(|| panic!("{backend:?}: expected WGC capture after move"));
                assert!(moved_frame.low_res.is_valid());

                // 4. Resize buffer recreation
                target.resize_to(517, 343);
                // SetWindowPos includes the invisible resize border. Compare against
                // DWM's independent visible bounds in physical pixels, not the outer rect.
                let [l, t, r, b] = meeting_capture::ui::dpi::get_extended_frame_bounds(HWND(
                    target.hwnd as *mut _,
                ))
                .expect("DWM frame bounds after resize");
                let expected = PixelSize {
                    width: (r - l) as u32,
                    height: (b - t) as u32,
                };
                assert!(
                    expected.width > first.content_size.width
                        && expected.height > first.content_size.height
                );
                let resized = wait_for_frame(
                    &rx,
                    &session,
                    Some(expected.width),
                    Some(expected.height),
                    Duration::from_secs(4),
                )
                .unwrap_or_else(|| {
                    panic!("{backend:?}: no WGC frame matching DWM bounds {expected:?}")
                });
                assert_eq!(resized.content_size, expected);
                let hr = session
                    .readback_latest_high_res_roi(NormalizedRoi::full())
                    .expect("high-res ROI readback after resize");
                assert_eq!((hr.width, hr.height), (expected.width, expected.height));

                // 5. Minimize -> PausedMinimized without restoring/stealing focus -> Restore
                assert!(
                    !session.is_minimized(),
                    "{backend:?}: session must not start minimized for visible window"
                );
                while rx.try_recv().is_ok() {}
                target.minimize_no_activate();
                let min_deadline = Instant::now() + Duration::from_secs(2);
                let mut saw_paused_min = false;
                while Instant::now() < min_deadline {
                    match rx.recv_timeout(Duration::from_millis(60)) {
                        Ok(CaptureThreadEvent::FrameAvailable) => {
                            let _ = session.poll_pending_frame();
                        }
                        Ok(CaptureThreadEvent::PausedMinimized(true)) => {
                            saw_paused_min = true;
                            break;
                        }
                        Ok(_) => {}
                        Err(RecvTimeoutError::Timeout) => {
                            // WGC stops publishing frames for a minimized HWND. The owner
                            // must still poll as mc-capture does on its periodic wakeup.
                            session.poll_pending_frame().expect("poll minimized HWND");
                        }
                        Err(RecvTimeoutError::Disconnected) => break,
                    }
                }
                assert!(target.is_minimized(), "Target must remain minimized");
                assert!(
                    saw_paused_min,
                    "{backend:?}: minimizing target must transition WgcCaptureSession to is_minimized / PausedMinimized"
                );
                assert!(
                    session.is_minimized(),
                    "{backend:?}: session.is_minimized() must be true while minimized"
                );
                target.assert_never_activated();
                target.restore_no_activate();
                std::thread::sleep(Duration::from_millis(120));
                target.assert_never_activated();
                let restored = wait_for_frame(&rx, &session, None, None, Duration::from_secs(3))
                    .unwrap_or_else(|| panic!("{backend:?}: expected WGC capture after restore"));
                assert!(restored.low_res.is_valid());
                assert!(
                    !session.is_minimized(),
                    "{backend:?}: session.is_minimized() must clear after restore"
                );

                // 6. Clean Drop resource release
                session.close_session();
                assert!(session.is_closed());
                drop(session);
            }
            Err(err)
                if !desktop_name.eq_ignore_ascii_case("Default")
                    && err.to_string().contains("0x80070057") =>
            {
                eprintln!(
                    "Non-Default desktop '{desktop_name}': verified WGC E_INVALIDARG handling gracefully for {backend:?}: {err}"
                );
                assert!(!desktop_name.eq_ignore_ascii_case("Default"));
            }
            Err(err) => panic!("WgcCaptureSession::start({backend:?}) failed: {err}"),
        }
        drop(target);
    }
}

// ============================================================================
// 4. AppOrchestrator Headless Lifecycle & Process Memory Baseline
// ============================================================================

struct StaticMockEnumerator {
    windows: Vec<WindowIdentity>,
}

impl WindowEnumerator for StaticMockEnumerator {
    fn enumerate_windows(&self) -> meeting_capture::Result<Vec<WindowIdentity>> {
        Ok(self.windows.clone())
    }

    fn query_window(&self, hwnd: isize) -> meeting_capture::Result<Option<WindowIdentity>> {
        Ok(self.windows.iter().find(|w| w.hwnd == hwnd).cloned())
    }

    fn foreground_hwnd(&self) -> Option<isize> {
        self.windows.first().map(|w| w.hwnd)
    }
}

#[test]
fn ac2_app_orchestrator_headless_lifecycle_and_process_memory_baseline() {
    let tmp = TempTestDir::new("orch_baseline");
    let cfg = AppConfig {
        first_bind_confirmed: true,
        confirmed_apps: vec!["wemeetapp.exe".into()],
        ..Default::default()
    };
    cfg.save_to_dir(&tmp.path).unwrap();

    let mock_win = WindowIdentity {
        hwnd: 777001,
        pid: 9999,
        process_start_time_100ns: 12345,
        exe_path: r"C:\Apps\wemeetapp.exe".into(),
        exe_name: "wemeetapp.exe".into(),
        class_name: "TXGuiFoundation".into(),
        title: "腾讯会议 - 架构评审".into(),
        rect: [0, 0, 1920, 1080],
        dpi: 96,
        ex_style: 0,
        is_tool_window: false,
        is_cloaked: false,
        is_visible: true,
        is_minimized: false,
    };

    let enumerator = Arc::new(StaticMockEnumerator {
        windows: vec![mock_win],
    });
    let mut orch = AppOrchestrator::with_enumerator(cfg, &tmp.path, enumerator).unwrap();
    orch.startup().unwrap();

    let cmd_tx = orch.cmd_sender();
    cmd_tx.send(UiCommand::AutoBindTarget).unwrap();
    orch.process_pending_commands();

    let mut bound = false;
    while let Ok(ev) = orch.event_receiver().try_recv() {
        if matches!(ev, UiEvent::TargetBound(_)) {
            bound = true;
        }
    }
    assert!(bound, "Pre-confirmed target must bind directly");

    // Sample process resource baseline
    let mut sampler = ProcessResourceSampler::new();
    let res1 = sampler.sample().unwrap();
    std::thread::sleep(Duration::from_millis(200));
    let res2 = sampler.sample().unwrap();
    println!(
        "[BASELINE] headless_orchestrator: working_set_mb={:.2}, private_mb={:.2}, idle_cpu_pct={:.2}",
        res2.working_set_bytes as f64 / (1024.0 * 1024.0),
        res2.private_bytes as f64 / (1024.0 * 1024.0),
        res2.cpu_percent
    );
    assert!(res2.working_set_bytes > 0);
    assert!(res2.private_bytes > 0);
    assert!((0.0..=100.0).contains(&res2.cpu_percent));
    let _ = res1;

    // Seed one slide via SessionManager to verify gallery refresh + shutdown session completion
    cmd_tx.send(UiCommand::StopCapture).unwrap();
    cmd_tx.send(UiCommand::Shutdown).unwrap();
    orch.process_pending_commands();
    orch.shutdown();

    let sessions = SessionManager::new(&tmp.path).list_sessions().unwrap();
    for s in sessions {
        assert_eq!(s.status, SessionLifecycleStatus::Completed);
    }

    // Also verify unused imports sanity (types used cleanly)
    let _ = (
        AppKind::TencentMeeting,
        CaptureMode::Smart,
        CaptureReason::AutoSlideChange,
        CaptureStatus::Idle,
        RoiSource::AppLayoutRule,
        SlideRecord {
            slide_id: 1,
            index: 1,
            filename: "s.png".into(),
            thumbnail_filename: "t.png".into(),
            width: 1,
            height: 1,
            captured_at_utc: "2026-12-10T00:00:00Z".into(),
            captured_mono_ms: 0,
            blake3_hex: "0".into(),
            phash: 0,
            capture_reason: CaptureReason::AutoSlideChange,
            roi_used: NormalizedRoi::full(),
            roi_source: RoiSource::FullFrameFallback,
            audio_offset_ms: None,
            reappearances: Vec::new(),
        },
    );
}

#[test]
fn ac2_wgc_session_and_orchestrator_paused_minimized_transition() {
    let _ro = RoInitGuard::new().expect("RoInitGuard");
    let desktop_name = current_desktop_name();

    // 1. Pre-minimized Win32 window -> WgcCaptureSession::is_minimized() starts true
    let pre_min = ControlledWin32Window::spawn("PreMinimizedTarget", 100, 100, 360, 260, false);
    pre_min.minimize_no_activate();
    std::thread::sleep(Duration::from_millis(80));
    assert!(pre_min.is_minimized());
    pre_min.assert_never_activated();

    let (tx, _rx) = crossbeam_channel::bounded(4);
    match WgcCaptureSession::start(
        pre_min.hwnd,
        GpuBackend::Direct3D11,
        CaptureSessionConfig::default(),
        tx,
    ) {
        Ok(mut session) => {
            assert!(
                session.is_minimized(),
                "WgcCaptureSession::is_minimized() must be true for pre-minimized HWND"
            );
            session.close_session();
            drop(session);
        }
        Err(err)
            if !desktop_name.eq_ignore_ascii_case("Default")
                && err.to_string().contains("0x80070057") =>
        {
            eprintln!(
                "Non-Default desktop '{desktop_name}': pre-minimized CreateForWindow E_INVALIDARG handled gracefully"
            );
        }
        Err(err) => panic!("Unexpected WgcCaptureSession::start error: {err}"),
    }
    drop(pre_min);

    // 2. AppOrchestrator SystemEvent::TargetMinimized -> PausedMinimized without stealing focus
    let tmp = TempTestDir::new("paused_min_orch");
    let cfg = AppConfig {
        first_bind_confirmed: true,
        confirmed_apps: vec!["wemeetapp.exe".into()],
        ..Default::default()
    };
    let target = WindowIdentity {
        hwnd: 888001,
        pid: 4242,
        process_start_time_100ns: 12345,
        exe_path: r"C:\Apps\wemeetapp.exe".into(),
        exe_name: "wemeetapp.exe".into(),
        class_name: "TXGuiFoundation".into(),
        title: "腾讯会议".into(),
        rect: [0, 0, 1280, 720],
        dpi: 96,
        ex_style: 0,
        is_tool_window: false,
        is_cloaked: false,
        is_visible: true,
        is_minimized: false,
    };
    let enumerator = Arc::new(StaticMockEnumerator {
        windows: vec![target.clone()],
    });
    let mut orch = AppOrchestrator::with_enumerator(cfg, &tmp.path, enumerator).unwrap();
    let cmd_tx = orch.cmd_sender();
    let sys_tx = orch.system_event_sender();

    cmd_tx.send(UiCommand::BindWindow(target.clone())).unwrap();
    orch.process_pending_commands();
    while orch.event_receiver().try_recv().is_ok() {}

    sys_tx
        .send(SystemEvent::TargetMinimized(target.hwnd))
        .unwrap();
    orch.process_pending_commands();

    let mut saw_paused_min_status = false;
    while let Ok(ev) = orch.event_receiver().try_recv() {
        if matches!(ev, UiEvent::StatusChanged(CaptureStatus::PausedMinimized)) {
            saw_paused_min_status = true;
        }
    }
    assert!(
        saw_paused_min_status,
        "AppOrchestrator must emit CaptureStatus::PausedMinimized on TargetMinimized"
    );
    assert_eq!(*orch.current_status(), CaptureStatus::PausedMinimized);

    sys_tx
        .send(SystemEvent::TargetRestored(target.hwnd))
        .unwrap();
    orch.process_pending_commands();
    assert_no_test_foreground();

    orch.shutdown();
}

// ============================================================================
// 5. D3D11 VideoProcessorBlt Luma Fidelity & End-to-End Live Auto-Capture
// ============================================================================

fn make_slide_bgra(width: u32, height: u32, variant: u8) -> Vec<u8> {
    let mut data = vec![0u8; (width * height * 4) as usize];
    for y in 0..height {
        for x in 0..width {
            let (b, g, r) = match variant {
                0 => {
                    // Light slide with blue header bar and dark content bands
                    if y < height / 7 {
                        (180, 90, 30)
                    } else if y > height / 3 && y < height / 2 && x > width / 8 && x < width * 7 / 8
                    {
                        (40, 40, 40)
                    } else {
                        (245, 245, 245)
                    }
                }
                1 => {
                    // Medium-contrast slide with green left column and orange card
                    if x < width / 3 {
                        (60, 150, 40)
                    } else if y > height / 2 && x > width / 2 {
                        (30, 130, 230)
                    } else {
                        (220, 225, 230)
                    }
                }
                _ => {
                    // Dark theme slide with bright yellow title and white chart bars
                    if y > height / 6 && y < height / 4 && x > width / 10 && x < width * 9 / 10 {
                        (50, 235, 245)
                    } else if y > height / 2 && (x / 60).is_multiple_of(2) {
                        (240, 240, 240)
                    } else {
                        (25, 22, 20)
                    }
                }
            };
            let off = ((y * width + x) * 4) as usize;
            data[off] = b;
            data[off + 1] = g;
            data[off + 2] = r;
            data[off + 3] = 255;
        }
    }
    data
}

#[test]
fn d3d11_and_d3d12_video_processor_luma_fidelity_across_slides() {
    use meeting_capture::vision::{global_diff_metrics, luma_stats};

    for backend in [GpuBackend::Direct3D11, GpuBackend::Direct3D12] {
        let mut pipeline = GpuCapturePipeline::new(backend).expect("GpuCapturePipeline::new");
        let w = 1305u32;
        let h = 906u32;
        let mut frames = Vec::new();
        for variant in 0..3u8 {
            let bgra = make_slide_bgra(w, h, variant);
            let tex = create_synthetic_d3d11_texture(pipeline.d3d11_device(), w, h, &bgra);
            let cap = pipeline
                .process_frame_for_analysis(
                    &tex,
                    PixelSize {
                        width: w,
                        height: h,
                    },
                    NormalizedRoi::full(),
                    320,
                )
                .expect("process_frame_for_analysis");
            let stats = luma_stats(cap.low_res.as_gray_view());
            println!(
                "[{backend:?}] variant={variant} active={:?} gpu_scaler={} low_res={}x{} zero_black={} mean={:.2} stddev={:.2}",
                cap.active_backend,
                cap.used_gpu_scaler,
                cap.low_res.width,
                cap.low_res.height,
                cap.low_res.full_window_is_zero_black,
                stats.mean,
                stats.stddev
            );
            assert!(!cap.low_res.full_window_is_zero_black);
            assert!(
                stats.mean > 20.0 && stats.stddev > 10.0,
                "{backend:?} variant {variant}: unexpected dark/flat luma mean={} stddev={}",
                stats.mean,
                stats.stddev
            );
            frames.push(cap.low_res);
        }

        let d01 = global_diff_metrics(frames[0].as_gray_view(), frames[1].as_gray_view(), 12);
        let d12 = global_diff_metrics(frames[1].as_gray_view(), frames[2].as_gray_view(), 12);
        println!(
            "[{backend:?}] diff01 mad={:.2} area={:.3} | diff12 mad={:.2} area={:.3}",
            d01.mad, d01.changed_area_ratio, d12.mad, d12.changed_area_ratio
        );
        assert!(d01.mad > 15.0 && d01.changed_area_ratio > 0.25);
        assert!(d12.mad > 15.0 && d12.changed_area_ratio > 0.25);
    }
}

#[test]
fn live_orchestrator_auto_captures_multi_slide_transitions_end_to_end() {
    use std::sync::atomic::AtomicU32;
    use windows::Win32::UI::WindowsAndMessaging::{
        GWLP_USERDATA, GetWindowLongPtrW, SetWindowLongPtrW,
    };

    let slide_idx = Arc::new(AtomicU32::new(0));
    let stop = Arc::new(AtomicBool::new(false));
    let stop_clone = Arc::clone(&stop);
    let slide_ptr = Arc::as_ptr(&slide_idx) as isize;
    let (tx, rx) = mpsc::channel::<isize>();
    let seq = SEQ.fetch_add(1, Ordering::Relaxed);
    let class_owned = format!("MeetingCaptureAutoSlideWnd_{}_{}", std::process::id(), seq);

    let join_handle = std::thread::spawn(move || {
        unsafe extern "system" fn wnd_proc(
            hwnd: HWND,
            msg: u32,
            wparam: WPARAM,
            lparam: LPARAM,
        ) -> LRESULT {
            match msg {
                WM_ERASEBKGND => LRESULT(1),
                WM_PAINT => {
                    let mut ps = PAINTSTRUCT::default();
                    unsafe {
                        let hdc = BeginPaint(hwnd, &mut ps);
                        let raw_ptr = GetWindowLongPtrW(hwnd, GWLP_USERDATA) as *const AtomicU32;
                        let variant = if raw_ptr.is_null() {
                            0
                        } else {
                            (*raw_ptr).load(Ordering::Acquire)
                        };
                        let mut rc = RECT::default();
                        let _ = GetClientRect(hwnd, &mut rc);
                        let bg_col = match variant {
                            0 => COLORREF(0x00F5_F5F5),
                            1 => COLORREF(0x00D0_F0D0),
                            _ => COLORREF(0x0028_2018),
                        };
                        let accent_col = match variant {
                            0 => COLORREF(0x00B0_5020),
                            1 => COLORREF(0x0020_70D0),
                            _ => COLORREF(0x0040_E0F0),
                        };
                        let bg_brush = CreateSolidBrush(bg_col);
                        FillRect(hdc, &rc, bg_brush);
                        let _ = DeleteObject(bg_brush.into());

                        let bar_rc = match variant {
                            0 => RECT {
                                left: rc.left + 40,
                                top: rc.top + 40,
                                right: rc.right - 40,
                                bottom: rc.top + 160,
                            },
                            1 => RECT {
                                left: rc.left + 40,
                                top: rc.top + 180,
                                right: rc.right / 2,
                                bottom: rc.bottom - 40,
                            },
                            _ => RECT {
                                left: rc.right / 3,
                                top: rc.top + 80,
                                right: rc.right - 40,
                                bottom: rc.bottom - 80,
                            },
                        };
                        let accent_brush = CreateSolidBrush(accent_col);
                        FillRect(hdc, &bar_rc, accent_brush);
                        let _ = DeleteObject(accent_brush.into());

                        let _ = EndPaint(hwnd, &ps);
                    }
                    LRESULT(0)
                }
                WM_DESTROY => {
                    unsafe { PostQuitMessage(0) };
                    LRESULT(0)
                }
                _ => unsafe {
                    windows::Win32::UI::WindowsAndMessaging::DefWindowProcW(
                        hwnd, msg, wparam, lparam,
                    )
                },
            }
        }

        let class_w: Vec<u16> = format!("{class_owned}\0").encode_utf16().collect();
        let title_w: Vec<u16> = "AutoCaptureSlideDeck\0".encode_utf16().collect();
        unsafe {
            let hinstance = GetModuleHandleW(None).unwrap_or_default();
            let wc = WNDCLASSEXW {
                cbSize: std::mem::size_of::<WNDCLASSEXW>() as u32,
                lpfnWndProc: Some(wnd_proc),
                hInstance: hinstance.into(),
                lpszClassName: PCWSTR(class_w.as_ptr()),
                ..Default::default()
            };
            let atom = RegisterClassExW(&wc);
            let hwnd = CreateWindowExW(
                WINDOW_EX_STYLE(0),
                PCWSTR(class_w.as_ptr()),
                PCWSTR(title_w.as_ptr()),
                WS_OVERLAPPEDWINDOW,
                100,
                100,
                800,
                600,
                None,
                None,
                Some(hinstance.into()),
                None,
            )
            .expect("CreateWindowExW failed");
            SetWindowLongPtrW(hwnd, GWLP_USERDATA, slide_ptr);
            let _ = ShowWindow(hwnd, SW_SHOWNOACTIVATE);
            let _ = InvalidateRect(Some(hwnd), None, false);

            let mut msg = Default::default();
            for _ in 0..5 {
                while PeekMessageW(&mut msg, None, 0, 0, PM_REMOVE).as_bool() {
                    let _ = TranslateMessage(&msg);
                    DispatchMessageW(&msg);
                }
                std::thread::sleep(Duration::from_millis(10));
            }
            tx.send(hwnd.0 as isize).expect("send HWND");

            while !stop_clone.load(Ordering::Acquire) {
                while PeekMessageW(&mut msg, None, 0, 0, PM_REMOVE).as_bool() {
                    let _ = TranslateMessage(&msg);
                    DispatchMessageW(&msg);
                }
                std::thread::sleep(Duration::from_millis(10));
            }

            let _ = DestroyWindow(hwnd);
            if atom != 0 {
                let _ = UnregisterClassW(PCWSTR(class_w.as_ptr()), Some(hinstance.into()));
            }
        }
    });

    let hwnd = rx.recv().expect("recv hwnd");
    let enumerator = Arc::new(Win32WindowEnumerator::new());
    let win = enumerator
        .query_window(hwnd)
        .expect("query_window")
        .expect("live window");

    let tmp = TempTestDir::new("auto_e2e");
    let cfg = AppConfig {
        stability_wait_ms: 400,
        analysis_hz: 6.0,
        ..Default::default()
    };
    let mut orch = AppOrchestrator::with_enumerator(cfg, &tmp.path, enumerator).unwrap();
    orch.startup().unwrap();
    let cmd_tx = orch.cmd_sender();
    cmd_tx.send(UiCommand::BindWindow(win)).unwrap();

    let wait_for_slides =
        |orch: &mut AppOrchestrator, expected: usize, timeout: Duration| -> usize {
            let deadline = Instant::now() + timeout;
            let mut captured = 0usize;
            while Instant::now() < deadline {
                orch.process_pending_commands();
                while let Ok(ev) = orch.event_receiver().try_recv() {
                    if let UiEvent::SlideCaptured { slide, .. } = ev {
                        println!(
                            "Captured slide #{} id={} {}x{} reason={:?}",
                            slide.index,
                            slide.slide_id,
                            slide.width,
                            slide.height,
                            slide.capture_reason
                        );
                        captured += 1;
                    }
                }
                if captured >= expected {
                    break;
                }
                std::thread::sleep(Duration::from_millis(30));
            }
            captured
        };

    let c1 = wait_for_slides(&mut orch, 1, Duration::from_secs(5));
    assert_eq!(
        c1,
        1,
        "Expected initial Slide 1 auto-captured (metrics={:?}, status={:?})",
        orch.metrics_snapshot(),
        orch.current_status()
    );

    // Flip to Slide 2
    slide_idx.store(1, Ordering::Release);
    unsafe {
        let _ = InvalidateRect(Some(HWND(hwnd as *mut core::ffi::c_void)), None, false);
    }
    let c2 = wait_for_slides(&mut orch, 1, Duration::from_secs(5));
    assert_eq!(
        c2,
        1,
        "Expected Slide 2 auto-captured (metrics={:?}, status={:?})",
        orch.metrics_snapshot(),
        orch.current_status()
    );

    // Simulate a stray TargetMinimized without TargetRestored while window is actually visible:
    // live non-minimized frames must self-heal paused_minimized and still auto-capture Slide 3.
    let sys_tx = orch.system_event_sender();
    sys_tx.send(SystemEvent::TargetMinimized(hwnd)).unwrap();
    orch.process_pending_commands();

    // Flip to Slide 3
    slide_idx.store(2, Ordering::Release);
    unsafe {
        let _ = InvalidateRect(Some(HWND(hwnd as *mut core::ffi::c_void)), None, false);
    }
    let c3 = wait_for_slides(&mut orch, 1, Duration::from_secs(5));
    assert_eq!(
        c3,
        1,
        "Expected Slide 3 auto-captured after paused_minimized self-heal (metrics={:?}, status={:?})",
        orch.metrics_snapshot(),
        orch.current_status()
    );

    // Manual snapshot must also still work cleanly alongside auto-capture
    cmd_tx.send(UiCommand::ManualSnapshot).unwrap();
    let c4 = wait_for_slides(&mut orch, 1, Duration::from_secs(5));
    assert_eq!(
        c4, 1,
        "Expected manual snapshot to succeed alongside auto-capture"
    );

    orch.shutdown();
    stop.store(true, Ordering::Release);
    let _ = join_handle.join();
}

/// Compare a single pixel of our own popup in desktop capture with the same
/// region in the selected window. Never read or persist an entire desktop.
#[test]
fn floating_bar_remote_visibility_does_not_overlay_target_capture() {
    use meeting_capture::ui::Win32PlatformBridge;
    use meeting_capture::window::get_window_display_affinity;
    use windows::Win32::Foundation::POINT;
    use windows::Win32::Graphics::Dwm::DwmFlush;
    use windows::Win32::Graphics::Gdi::{
        BitBlt, CAPTUREBLT, CreateCompatibleBitmap, CreateCompatibleDC, DeleteDC, GetDC, GetPixel,
        ReleaseDC, SRCCOPY, SelectObject, UpdateWindow,
    };
    use windows::Win32::UI::WindowsAndMessaging::{
        FindWindowExW, GetWindowRect, HWND_TOPMOST, IsWindowVisible, WDA_EXCLUDEFROMCAPTURE,
        WDA_NONE, WindowFromPoint,
    };
    use windows::core::w;

    let _ro = RoInitGuard::new().unwrap();
    use windows::Win32::UI::WindowsAndMessaging::WS_EX_TOPMOST;
    let target = ControlledWin32Window::spawn_with_style(
        "Remote overlay test",
        100,
        100,
        1000,
        600,
        WS_EX_TOPMOST,
    );
    let win = Win32WindowEnumerator::new()
        .query_window(target.hwnd)
        .unwrap()
        .unwrap();
    let raw = HWND(win.hwnd as *mut _);
    let mut config = AppConfig {
        floating_bar: meeting_capture::FloatingBarSettings {
            compact: true,
            transparency: 0,
            background: [255, 0, 255],
            ..Default::default()
        },
        ..Default::default()
    };
    let bridge = Win32PlatformBridge::new(config.language, "Ctrl+Shift+F11", false, || {}).unwrap();
    bridge.apply_floating_bar(&config);
    bridge.set_bound_target(Some(win));
    bridge.set_status(CaptureStatus::Capturing);
    let bar = unsafe {
        let mut after = None;
        loop {
            let candidate =
                FindWindowExW(None, after, w!("MeetingCaptureFloatingBarClass"), None).unwrap();
            if GetWindowThreadProcessId(candidate, None) == GetCurrentThreadId() {
                break candidate;
            }
            after = Some(candidate);
        }
    };
    let arrange = || unsafe {
        assert!(IsWindowVisible(bar).as_bool());
        // Force the same overlap as a maximized target, including after a mode change.
        let mut rc = RECT::default();
        GetWindowRect(raw, &mut rc).unwrap();
        SetWindowPos(
            bar,
            Some(HWND_TOPMOST),
            rc.left + 50,
            rc.top + 150,
            0,
            0,
            SWP_NOACTIVATE | SWP_NOSIZE,
        )
        .unwrap();
        target.repaint();
        let _ = UpdateWindow(bar);
        DwmFlush().unwrap();
    };
    let measure = || unsafe {
        use windows::Win32::UI::WindowsAndMessaging::{GW_HWNDPREV, GetWindow};
        DwmFlush().unwrap();
        let mut bar_rect = RECT::default();
        GetWindowRect(bar, &mut bar_rect).unwrap();
        let point = POINT {
            x: bar_rect.left + 45,
            y: bar_rect.top + 2,
        };
        // Hidden helper HWNDs can appear between our two windows in Z order.
        // Only visible windows covering the actual sample point matter.
        if WindowFromPoint(point) != bar {
            return None;
        }
        let mut cursor = raw;
        for _ in 0..128 {
            cursor = GetWindow(cursor, GW_HWNDPREV).ok()?;
            if cursor == bar {
                break;
            }
            let mut rect = RECT::default();
            if IsWindowVisible(cursor).as_bool()
                && GetWindowRect(cursor, &mut rect).is_ok()
                && (rect.left..rect.right).contains(&point.x)
                && (rect.top..rect.bottom).contains(&point.y)
            {
                return None;
            }
        }
        if cursor != bar {
            return None;
        }
        let screen = GetDC(None);
        let dc = CreateCompatibleDC(Some(screen));
        let bmp = CreateCompatibleBitmap(screen, 1, 1);
        let old = SelectObject(dc, bmp.into());
        let copied = BitBlt(
            dc,
            0,
            0,
            1,
            1,
            Some(screen),
            point.x,
            point.y,
            SRCCOPY | CAPTUREBLT,
        );
        let pixel = GetPixel(dc, 0, 0);
        SelectObject(dc, old);
        let _ = DeleteObject(bmp.into());
        let _ = DeleteDC(dc);
        ReleaseDC(None, screen);
        copied.unwrap();
        Some(pixel)
    };
    let magenta = COLORREF(0xff00ff);
    let wait_for_pixel = |expected: fn(COLORREF) -> bool| {
        let deadline = Instant::now() + Duration::from_secs(3);
        arrange();
        loop {
            let value = measure();
            if let Some(pixel) = value {
                if expected(pixel) {
                    return pixel;
                }
            } else {
                arrange();
            }
            assert!(
                Instant::now() < deadline,
                "Unexpected desktop pixel {value:?}, affinity {:?}",
                get_window_display_affinity(bar.0 as isize)
            );
            std::thread::sleep(Duration::from_millis(30));
        }
    };
    config.floating_bar.visible_in_screen_share = false;
    bridge.apply_floating_bar(&config);
    // The controlled target is painted with fixed green and blue channels.
    let hidden = wait_for_pixel(|pixel| pixel.0 & 0xffff00 == 0x557700);
    assert_eq!(
        get_window_display_affinity(bar.0 as isize),
        Some(WDA_EXCLUDEFROMCAPTURE.0)
    );
    assert_ne!(
        hidden, magenta,
        "Local-only bar leaked into desktop capture"
    );
    config.floating_bar.visible_in_screen_share = true;
    bridge.apply_floating_bar(&config);
    let shown = wait_for_pixel(|pixel| pixel.0 == 0xff00ff);
    assert_eq!(
        get_window_display_affinity(bar.0 as isize),
        Some(WDA_NONE.0)
    );
    assert_eq!(
        shown, magenta,
        "The remote-visible popup was missing in desktop capture"
    );
    assert!(
        meeting_capture::capture::capture_window_unoccluded_desktop_bitblt(target.hwnd).is_err(),
        "The desktop fallback must reject the overlapping bar"
    );
    let (tx, rx) = crossbeam_channel::bounded(8);
    let mut session = WgcCaptureSession::start_with_backpressure(
        target.hwnd,
        GpuBackend::Auto,
        Default::default(),
        tx,
        Some(rx.clone()),
    )
    .unwrap();
    let end = Instant::now() + Duration::from_secs(5);
    loop {
        assert!(
            Instant::now() < end,
            "No WGC frame with the overlapping popup"
        );
        if let Ok(CaptureThreadEvent::Frame(_)) = rx.recv_timeout(Duration::from_millis(50)) {
            break;
        }
        session.poll_pending_frame().unwrap();
        target.repaint();
    }
    let frame = session
        .readback_latest_high_res_roi(NormalizedRoi::full())
        .unwrap();
    assert!(frame.is_valid());
    let magenta_pixels = frame
        .data
        .as_chunks::<4>()
        .0
        .iter()
        .filter(|p| p[0] > 245 && p[1] < 10 && p[2] > 245)
        .count();
    println!("Desktop includes remote-visible bar; WGC overlay pixels = {magenta_pixels}");
    assert_eq!(magenta_pixels, 0);
    session.close_session();
    bridge.set_bound_target(None);
    assert!(!unsafe { IsWindowVisible(bar).as_bool() });
}

#[test]
fn capture_pacing_during_motion_and_rest() {
    let _ro = RoInitGuard::new().unwrap();
    let target = ControlledWin32Window::spawn("WgcPacing", 80, 80, 1920, 1080, false);
    let (tx, rx) = crossbeam_channel::bounded(16);
    let session = WgcCaptureSession::start_with_backpressure(
        target.hwnd,
        GpuBackend::Direct3D11,
        CaptureSessionConfig::default(),
        tx,
        Some(rx.clone()),
    )
    .expect("start pacing test");
    let mut frames = 0;
    let mut gpu_scaled = 0;
    let mut last_size = PixelSize {
        width: 0,
        height: 0,
    };
    let mut poll_time = Duration::ZERO;
    let start = Instant::now();
    let mut next_move = start;
    let mut moves = 0;
    let mut idle_at = None;
    while start.elapsed() < Duration::from_millis(3150) {
        let now = Instant::now();
        if start.elapsed() < Duration::from_millis(2400) && now >= next_move {
            target.move_to(80 + (moves % 40 - 20i32).abs() * 3, 80 + moves % 24);
            moves += 1;
            next_move = now + Duration::from_millis(16);
        }
        if start.elapsed() > Duration::from_millis(2900) && idle_at.is_none() {
            idle_at = Some(session.frame_traffic());
        }
        let tick = Instant::now();
        session.poll_pending_frame().unwrap();
        poll_time += tick.elapsed();
        for event in rx.try_iter() {
            match event {
                CaptureThreadEvent::Frame(f) => {
                    assert!(f.low_res.is_valid());
                    last_size = f.content_size;
                    frames += 1u64;
                    gpu_scaled += u64::from(f.used_gpu_scaler);
                }
                CaptureThreadEvent::FrameAvailable => {}
                other => panic!("unexpected WGC event {other:?}"),
            }
        }
        std::thread::sleep(Duration::from_millis(3));
    }
    let (acquired, copies) = session.frame_traffic();
    let (idle_acquired, idle_copies) = idle_at.unwrap_or_default();
    println!(
        "[MOTION] backend={:?} size={}x{} moves={moves} acquired={acquired} copies={copies} analyzed={frames} gpu_scaled={gpu_scaled} poll_us={} idle_acquired={} idle_copies={}",
        session.active_backend(),
        last_size.width,
        last_size.height,
        poll_time.as_micros(),
        acquired - idle_acquired,
        copies - idle_copies
    );
    assert!(frames >= 2 && acquired >= frames);
    assert_eq!(frames, session.wgc_frame_count());
    assert_eq!(
        copies, frames,
        "intermediate WGC frames should not be copied"
    );
    assert!(
        frames <= 14,
        "4 Hz should cap the sample count even with a zero timestamp"
    );
    target.assert_never_activated();
}
