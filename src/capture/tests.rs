use super::*;
use crate::capture::types::{
    build_low_res_from_bgra, compute_downscaled_dims, is_bgra_bytes_zero_black, unpad_bgra_rows,
};
use crate::config::types::{ActiveGpuBackend, GpuBackend, NormalizedRoi, PixelFormat, PixelSize};
use crossbeam_channel::RecvTimeoutError;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, mpsc};
use std::time::{Duration, Instant};
use windows::Win32::Foundation::{HWND, LPARAM, LRESULT, RECT, WPARAM};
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
    CreateWindowExW, DestroyWindow, DispatchMessageW, GetForegroundWindow, PM_REMOVE, PeekMessageW,
    PostQuitMessage, RegisterClassExW, SW_SHOWNOACTIVATE, SWP_NOACTIVATE, SWP_NOMOVE, SWP_NOZORDER,
    SetWindowPos, ShowWindow, TranslateMessage, UnregisterClassW, WINDOW_EX_STYLE, WM_DESTROY,
    WM_ERASEBKGND, WM_PAINT, WNDCLASSEXW, WS_OVERLAPPEDWINDOW,
};
use windows::core::PCWSTR;

fn make_synthetic_bgra_pattern(width: u32, height: u32) -> Vec<u8> {
    let mut data = Vec::with_capacity((width * height * 4) as usize);
    for y in 0..height {
        for x in 0..width {
            let b = ((x * 3 + y * 5 + 11) & 0xFF) as u8;
            let g = ((x * 7 + y * 2 + 37) & 0xFF) as u8;
            let r = (((x ^ y) * 13 + 73) & 0xFF) as u8;
            let a = 255u8;
            data.extend_from_slice(&[b, g, r, a]);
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
    assert_eq!(bgra.len(), (width * height * 4) as usize);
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
    // SAFETY: Valid `desc` and `init` pointing to `bgra` for synchronous texture creation.
    unsafe {
        device
            .CreateTexture2D(&desc, Some(&init), Some(&mut tex))
            .expect("CreateTexture2D synthetic failed");
    }
    tex.expect("CreateTexture2D returned None")
}

fn verify_roi_pixels(
    full_bgra: &[u8],
    full_w: u32,
    full_h: u32,
    roi: NormalizedRoi,
    actual: &crate::config::types::RawImageFrame,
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
            "Row {row} mismatch (possible RowPitch skew)"
        );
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

#[test]
fn ro_init_guard_handles_reentrancy_and_fresh_thread() {
    let g1 = RoInitGuard::new().expect("RoInitGuard::new should succeed");
    let g2 =
        RoInitGuard::new().expect("Nested RoInitGuard::new should handle S_FALSE/changed mode");
    drop(g2);
    drop(g1);

    let handle = std::thread::spawn(|| {
        let guard = RoInitGuard::new().expect("RoInitGuard on dedicated thread should succeed");
        assert!(!guard.changed_mode());
    });
    handle.join().expect("Worker thread panicked");
}

#[test]
fn capture_capabilities_probe_detects_wgc_and_both_d3d_backends() {
    let caps = CaptureCapabilities::probe();
    assert!(
        caps.wgc_supported,
        "WGC should be supported on Windows 10/11"
    );
    assert!(caps.d3d11_supported, "D3D11 should be supported");
    assert_ne!(caps.active_gpu_backend, ActiveGpuBackend::None);

    let caps_d3d11 = CaptureCapabilities::probe_with_backend(GpuBackend::Direct3D11);
    assert!(matches!(
        caps_d3d11.active_gpu_backend,
        ActiveGpuBackend::Direct3D11Hardware | ActiveGpuBackend::Direct3D11Warp
    ));

    let caps_d3d12 = CaptureCapabilities::probe_with_backend(GpuBackend::Direct3D12);
    if caps.d3d12_supported {
        assert!(matches!(
            caps_d3d12.active_gpu_backend,
            ActiveGpuBackend::Direct3D12Hardware | ActiveGpuBackend::Direct3D12Warp
        ));
    }
}

#[test]
fn unpad_bgra_rows_and_downscale_helpers_are_exact() {
    let width = 7u32;
    let height = 5u32;
    let raw = make_synthetic_bgra_pattern(width, height);
    let pitch = 256usize; // Forced 256-byte D3D12-style row alignment padding.
    let mut padded = vec![0xAAu8; pitch * height as usize];
    for y in 0..height as usize {
        let src = &raw[y * (width as usize * 4)..(y + 1) * (width as usize * 4)];
        padded[y * pitch..y * pitch + (width as usize * 4)].copy_from_slice(src);
    }

    // SAFETY: `padded` has `height * pitch` valid bytes.
    let unpadded = unsafe { unpad_bgra_rows(padded.as_ptr(), pitch, width, height) };
    assert_eq!(unpadded, raw);
    assert!(!is_bgra_bytes_zero_black(&unpadded));
    assert!(is_bgra_bytes_zero_black(&[0u8; 16]));
    assert_eq!(compute_downscaled_dims(1920, 1080, 320), (320, 180));
    assert_eq!(compute_downscaled_dims(1080, 1920, 320), (180, 320));
    let low = build_low_res_from_bgra(unpadded, width, height, 320, false, 42).unwrap();
    assert_eq!((low.width, low.height), (width, height));
    assert_eq!(low.mono_ms, 42);
}

#[test]
fn d3d11_pipeline_odd_width_row_pitch_unpadding_and_roi_crop() {
    let mut pipeline = D3D11Pipeline::new().expect("D3D11Pipeline::new should succeed");
    let width = 333u32;
    let height = 211u32;
    let bgra = make_synthetic_bgra_pattern(width, height);
    let tex = create_synthetic_d3d11_texture(pipeline.device(), width, height, &bgra);

    let full_analysis = pipeline
        .process_frame_for_analysis(
            &tex,
            PixelSize { width, height },
            NormalizedRoi::full(),
            160,
        )
        .expect("process_frame_for_analysis full failed");
    assert!(!full_analysis.low_res.full_window_is_zero_black);
    assert!(full_analysis.low_res.width <= 160);
    assert!(full_analysis.low_res.height <= 160);
    assert!(full_analysis.low_res.is_valid());

    let full_readback = pipeline
        .readback_latest_high_res_roi(NormalizedRoi::full())
        .expect("readback_latest_high_res_roi full failed");
    verify_roi_pixels(&bgra, width, height, NormalizedRoi::full(), &full_readback);

    let sub_roi = NormalizedRoi::new_clamped(0.13, 0.17, 0.57, 0.61);
    let sub_analysis = pipeline
        .process_frame_for_analysis(&tex, PixelSize { width, height }, sub_roi, 120)
        .expect("process_frame_for_analysis sub-ROI failed");
    assert!(!sub_analysis.low_res.full_window_is_zero_black);
    assert!(sub_analysis.low_res.width <= 120);
    assert!(sub_analysis.low_res.height <= 120);

    let sub_readback = pipeline
        .readback_latest_high_res_roi(sub_roi)
        .expect("readback_latest_high_res_roi sub-ROI failed");
    verify_roi_pixels(&bgra, width, height, sub_roi, &sub_readback);

    // Also verify WARP CPU box-filter fallback explicitly.
    let mut warp_pipeline =
        D3D11Pipeline::new_warp().expect("D3D11Pipeline::new_warp should succeed");
    assert!(warp_pipeline.is_warp());
    assert!(!warp_pipeline.gpu_scaler_available());
    let warp_tex = create_synthetic_d3d11_texture(warp_pipeline.device(), width, height, &bgra);
    let warp_analysis = warp_pipeline
        .process_frame_for_analysis(&warp_tex, PixelSize { width, height }, sub_roi, 120)
        .expect("WARP process_frame_for_analysis failed");
    assert!(!warp_analysis.used_gpu_scaler);
    assert!(!warp_analysis.low_res.full_window_is_zero_black);
    let warp_readback = warp_pipeline
        .readback_latest_high_res_roi(sub_roi)
        .expect("WARP readback_latest_high_res_roi failed");
    verify_roi_pixels(&bgra, width, height, sub_roi, &warp_readback);
}

#[test]
fn d3d12_pipeline_odd_width_row_pitch_unpadding_and_roi_crop() {
    let mut pipeline = D3D12Pipeline::new().expect("D3D12Pipeline::new should succeed");
    let width = 333u32;
    let height = 211u32;
    let bgra = make_synthetic_bgra_pattern(width, height);
    let tex = create_synthetic_d3d11_texture(pipeline.d3d11_device(), width, height, &bgra);

    // Frame 1: full frame
    let full_analysis = pipeline
        .process_frame_for_analysis(
            &tex,
            PixelSize { width, height },
            NormalizedRoi::full(),
            160,
        )
        .expect("D3D12 process_frame_for_analysis full failed");
    assert!(!full_analysis.low_res.full_window_is_zero_black);
    assert!(full_analysis.low_res.width <= 160);
    assert!(full_analysis.low_res.height <= 160);
    assert!(full_analysis.low_res.is_valid());

    let full_readback = pipeline
        .readback_latest_high_res_roi(NormalizedRoi::full())
        .expect("D3D12 readback_latest_high_res_roi full failed");
    verify_roi_pixels(&bgra, width, height, NormalizedRoi::full(), &full_readback);

    // Frame 2: cropped odd-width sub-ROI (verifies COPY_SOURCE -> COPY_DEST barrier + 256-byte RowPitch unpadding)
    let sub_roi = NormalizedRoi::new_clamped(0.13, 0.17, 0.57, 0.61);
    let sub_analysis = pipeline
        .process_frame_for_analysis(&tex, PixelSize { width, height }, sub_roi, 120)
        .expect("D3D12 process_frame_for_analysis sub-ROI failed");
    assert!(!sub_analysis.low_res.full_window_is_zero_black);
    assert!(sub_analysis.low_res.width <= 120);
    assert!(sub_analysis.low_res.height <= 120);

    let sub_readback = pipeline
        .readback_latest_high_res_roi(sub_roi)
        .expect("D3D12 readback_latest_high_res_roi sub-ROI failed");
    verify_roi_pixels(&bgra, width, height, sub_roi, &sub_readback);

    // Explicit WARP D3D12 check as well.
    let mut warp_p12 = D3D12Pipeline::new_warp().expect("D3D12Pipeline::new_warp should succeed");
    assert_eq!(warp_p12.active_backend(), ActiveGpuBackend::Direct3D12Warp);
    let warp_tex = create_synthetic_d3d11_texture(warp_p12.d3d11_device(), width, height, &bgra);
    let _ = warp_p12
        .process_frame_for_analysis(&warp_tex, PixelSize { width, height }, sub_roi, 120)
        .expect("D3D12 WARP process_frame_for_analysis failed");
    let warp_readback = warp_p12
        .readback_latest_high_res_roi(sub_roi)
        .expect("D3D12 WARP readback failed");
    verify_roi_pixels(&bgra, width, height, sub_roi, &warp_readback);
}

#[test]
fn full_window_is_zero_black_distinguishes_protected_black_from_dark_roi() {
    for backend in [GpuBackend::Direct3D11, GpuBackend::Direct3D12] {
        let mut pipeline = GpuCapturePipeline::new(backend).expect("Pipeline init should succeed");
        let w = 160u32;
        let h = 90u32;
        let roi = NormalizedRoi::new_clamped(0.2, 0.2, 0.6, 0.6);

        // Case 1: Entire window is zero-black (protected frame).
        let all_black = vec![0u8; (w * h * 4) as usize];
        let black_tex = create_synthetic_d3d11_texture(pipeline.d3d11_device(), w, h, &all_black);
        let res_black = pipeline
            .process_frame_for_analysis(
                &black_tex,
                PixelSize {
                    width: w,
                    height: h,
                },
                roi,
                160,
            )
            .expect("black frame process failed");
        assert!(
            res_black.low_res.full_window_is_zero_black,
            "{backend:?}: full zero-black frame must report full_window_is_zero_black=true"
        );

        // Case 2: Center ROI is zero-black (dark PPT slide), outer toolbar pixels are bright.
        let mut dark_slide_with_ui = vec![0u8; (w * h * 4) as usize];
        for y in 0..8u32 {
            for x in 0..w {
                let off = ((y * w + x) * 4) as usize;
                dark_slide_with_ui[off] = 240;
                dark_slide_with_ui[off + 1] = 240;
                dark_slide_with_ui[off + 2] = 240;
                dark_slide_with_ui[off + 3] = 255;
            }
        }
        let ui_tex =
            create_synthetic_d3d11_texture(pipeline.d3d11_device(), w, h, &dark_slide_with_ui);
        let res_ui = pipeline
            .process_frame_for_analysis(
                &ui_tex,
                PixelSize {
                    width: w,
                    height: h,
                },
                roi,
                160,
            )
            .expect("dark slide with UI border process failed");
        assert!(
            !res_ui.low_res.full_window_is_zero_black,
            "{backend:?}: dark ROI with non-black window UI must report full_window_is_zero_black=false"
        );
    }
}

#[test]
fn gpu_capture_pipeline_resize_sequence_and_reset_both_backends() {
    for backend in [
        GpuBackend::Auto,
        GpuBackend::Direct3D11,
        GpuBackend::Direct3D12,
    ] {
        let mut pipeline = GpuCapturePipeline::new(backend).expect("Pipeline init should succeed");
        assert_ne!(pipeline.active_backend(), ActiveGpuBackend::None);
        pipeline
            .check_device_status()
            .expect("Device should be healthy");

        for (w, h) in [(333u32, 211u32), (411u32, 277u32), (197u32, 113u32)] {
            let bgra = make_synthetic_bgra_pattern(w, h);
            let tex = create_synthetic_d3d11_texture(pipeline.d3d11_device(), w, h, &bgra);
            let analysis = pipeline
                .process_frame_for_analysis(
                    &tex,
                    PixelSize {
                        width: w,
                        height: h,
                    },
                    NormalizedRoi::full(),
                    160,
                )
                .expect("process_frame_for_analysis resize failed");
            assert!(analysis.low_res.is_valid());
            assert_eq!(
                pipeline.latest_full_size(),
                Some(PixelSize {
                    width: w,
                    height: h
                })
            );
            let readback = pipeline
                .readback_latest_high_res_roi(NormalizedRoi::full())
                .expect("readback after resize failed");
            verify_roi_pixels(&bgra, w, h, NormalizedRoi::full(), &readback);
        }

        pipeline.reset().expect("reset should succeed");
        pipeline
            .check_device_status()
            .expect("Device should be healthy after reset");
    }
}

pub(crate) struct DummyWin32Window {
    pub(crate) hwnd: isize,
    stop: Arc<AtomicBool>,
    join_handle: Option<std::thread::JoinHandle<()>>,
}

impl DummyWin32Window {
    pub(crate) fn spawn(width: i32, height: i32) -> Self {
        Self::spawn_on(width, height, None)
    }

    fn spawn_on(width: i32, height: i32, desktop: Option<isize>) -> Self {
        let stop = Arc::new(AtomicBool::new(false));
        let stop_clone = Arc::clone(&stop);
        let (tx, rx) = mpsc::channel::<isize>();

        let join_handle = std::thread::spawn(move || {
            if let Some(raw) = desktop {
                use windows::Win32::System::StationsAndDesktops::{HDESK, SetThreadDesktop};
                // SAFETY: The test owns the desktop until both window threads have joined.
                unsafe {
                    SetThreadDesktop(HDESK(raw as *mut _)).unwrap();
                }
            }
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
                            use windows::Win32::UI::WindowsAndMessaging::{
                                GWLP_USERDATA, GetWindowLongPtrW,
                            };
                            let slide = GetWindowLongPtrW(hwnd, GWLP_USERDATA);
                            let color = match slide {
                                1 => 0x00EE_EEEE,
                                2 => 0x0020_2020,
                                _ => 0x0044_88CC,
                            };
                            let brush =
                                CreateSolidBrush(windows::Win32::Foundation::COLORREF(color));
                            let mut rc = RECT::default();
                            let _ = windows::Win32::UI::WindowsAndMessaging::GetClientRect(
                                hwnd, &mut rc,
                            );
                            FillRect(hdc, &rc, brush);
                            let _ = DeleteObject(brush.into());
                            if slide != 0 {
                                let mark = CreateSolidBrush(windows::Win32::Foundation::COLORREF(
                                    0x00CC_7733,
                                ));
                                let x = if slide == 1 { 20 } else { rc.right / 2 };
                                let stripe = RECT {
                                    left: x,
                                    top: 36,
                                    right: x + rc.right / 3,
                                    bottom: rc.bottom / 3,
                                };
                                FillRect(hdc, &stripe, mark);
                                let _ = DeleteObject(mark.into());
                            }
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

            let class_name_wide: Vec<u16> = "MeetingCaptureWgcTestWnd\0".encode_utf16().collect();
            let title_wide: Vec<u16> = "WGC Smoke Test\0".encode_utf16().collect();

            unsafe {
                let hinstance = GetModuleHandleW(None).unwrap_or_default();
                let wc = WNDCLASSEXW {
                    cbSize: std::mem::size_of::<WNDCLASSEXW>() as u32,
                    lpfnWndProc: Some(wnd_proc),
                    hInstance: hinstance.into(),
                    lpszClassName: PCWSTR(class_name_wide.as_ptr()),
                    ..Default::default()
                };
                let atom = RegisterClassExW(&wc);

                let hwnd = CreateWindowExW(
                    WINDOW_EX_STYLE(0),
                    PCWSTR(class_name_wide.as_ptr()),
                    PCWSTR(title_wide.as_ptr()),
                    WS_OVERLAPPEDWINDOW,
                    64,
                    64,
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

                tx.send(hwnd.0 as isize).expect("Send HWND failed");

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
                    let _ =
                        UnregisterClassW(PCWSTR(class_name_wide.as_ptr()), Some(hinstance.into()));
                }
            }
        });

        let hwnd = rx.recv().expect("Receive dummy window HWND failed");
        Self {
            hwnd,
            stop,
            join_handle: Some(join_handle),
        }
    }

    pub(crate) fn slide(&self, index: isize) {
        use windows::Win32::UI::WindowsAndMessaging::{GWLP_USERDATA, SetWindowLongPtrW};
        let hwnd = HWND(self.hwnd as *mut _);
        unsafe {
            SetWindowLongPtrW(hwnd, GWLP_USERDATA, index);
            let _ = InvalidateRect(Some(hwnd), None, false);
        }
    }

    fn resize(&self, new_w: i32, new_h: i32) {
        let hwnd = HWND(self.hwnd as *mut core::ffi::c_void);
        unsafe {
            let _ = SetWindowPos(
                hwnd,
                None,
                0,
                0,
                new_w,
                new_h,
                SWP_NOACTIVATE | SWP_NOMOVE | SWP_NOZORDER,
            );
            let _ = InvalidateRect(Some(hwnd), None, false);
        }
    }
}

impl Drop for DummyWin32Window {
    fn drop(&mut self) {
        self.stop.store(true, Ordering::Release);
        if let Some(handle) = self.join_handle.take() {
            let _ = handle.join();
        }
    }
}

#[test]
fn wgc_capture_session_smoke_d3d11_and_d3d12() {
    let _ro = RoInitGuard::new().expect("RoInitGuard failed");
    let desktop_name = current_desktop_name();
    let fg_before = unsafe { GetForegroundWindow() };

    let (invalid_tx, _invalid_rx) = crossbeam_channel::bounded(2);
    assert!(
        WgcCaptureSession::start(
            0,
            GpuBackend::Direct3D11,
            CaptureSessionConfig::default(),
            invalid_tx.clone(),
        )
        .is_err()
    );
    assert!(
        WgcCaptureSession::start(
            1,
            GpuBackend::Direct3D12,
            CaptureSessionConfig::default(),
            invalid_tx,
        )
        .is_err()
    );

    for backend in [GpuBackend::Direct3D11, GpuBackend::Direct3D12] {
        let win = DummyWin32Window::spawn(320, 240);
        let fg_after = unsafe { GetForegroundWindow() };
        assert_eq!(
            fg_before, fg_after,
            "Dummy test window must not steal focus"
        );

        let (tx, rx) = crossbeam_channel::bounded(8);
        let config = CaptureSessionConfig::default();

        match WgcCaptureSession::start_with_backpressure(
            win.hwnd,
            backend,
            config,
            tx,
            Some(rx.clone()),
        ) {
            Ok(mut session) => {
                let deadline = Instant::now() + Duration::from_secs(4);
                let mut first_frame = None;
                while Instant::now() < deadline {
                    match rx.recv_timeout(Duration::from_millis(100)) {
                        Ok(CaptureThreadEvent::FrameAvailable) => {
                            let _ = session.poll_pending_frame();
                        }
                        Ok(CaptureThreadEvent::Frame(f)) => {
                            first_frame = Some(f);
                            break;
                        }
                        Ok(_) => {}
                        Err(RecvTimeoutError::Timeout) => {
                            let _ = session.poll_pending_frame();
                        }
                        Err(RecvTimeoutError::Disconnected) => break,
                    }
                }

                let frame = first_frame.unwrap_or_else(|| {
                    panic!("{backend:?}: expected >= 1 WGC captured frame from dummy Win32 window")
                });
                assert!(frame.low_res.is_valid());
                assert!(frame.content_size.width > 0 && frame.content_size.height > 0);

                let high_res = session
                    .readback_latest_high_res_roi(NormalizedRoi::full())
                    .expect("High-res ROI readback should succeed");
                assert!(high_res.is_valid());

                // Resize to odd dimensions and verify WGC pool Recreate + D3D resize runs cleanly.
                win.resize(411, 277);
                let [l, t, r, b] =
                    crate::ui::dpi::get_extended_frame_bounds(HWND(win.hwnd as *mut _))
                        .expect("DWM visible region after resize");
                let expected = ((r - l) as u32, (b - t) as u32);
                let mut resized = false;
                let resize_deadline = Instant::now() + Duration::from_secs(2);
                while Instant::now() < resize_deadline {
                    match rx.recv_timeout(Duration::from_millis(80)) {
                        Ok(CaptureThreadEvent::FrameAvailable) => {
                            let _ = session.poll_pending_frame();
                        }
                        Ok(CaptureThreadEvent::Frame(f))
                            if (f.content_size.width, f.content_size.height) == expected =>
                        {
                            resized = true;
                            break;
                        }
                        Ok(_) => {}
                        Err(_) => {
                            let _ = session.poll_pending_frame();
                        }
                    }
                }

                assert!(resized, "{backend:?}: missing resized frame {expected:?}");
                session.close_session();
                assert!(session.is_closed());
                drop(session);
            }
            Err(err)
                if !desktop_name.eq_ignore_ascii_case("Default")
                    && err.to_string().contains("0x80070057") =>
            {
                // WGC `CreateForWindow` requires the active input `WinSta0\Default` desktop
                // (secondary sandbox desktops like `exebox-*` are not DWM-composited for WGC).
                eprintln!(
                    "Skipping live WGC frame loop for {backend:?} on non-Default desktop '{desktop_name}': {err}"
                );
            }
            Err(err) => panic!("WgcCaptureSession::start({backend:?}) failed unexpectedly: {err}"),
        }

        drop(win);
    }
}

#[test]
fn print_window_fallback_captures_live_window_and_crops_roi() {
    use crate::capture::print_window::{
        build_analysis_frame_from_full, capture_window_full_print_window,
        capture_window_roi_print_window,
    };

    // Invalid HWND must return Err cleanly.
    assert!(capture_window_full_print_window(0).is_err());

    let win = DummyWin32Window::spawn(320, 240);
    std::thread::sleep(Duration::from_millis(80));

    let full = capture_window_full_print_window(win.hwnd)
        .expect("PrintWindow fallback must capture live visible Win32 window");
    assert!(full.is_valid());
    assert!(full.width >= 100 && full.height >= 100);
    // Alpha must be normalized to opaque 0xFF.
    assert_eq!(full.data[3], 0xFF);

    let roi = NormalizedRoi::new_clamped(0.25, 0.25, 0.5, 0.5);
    let cropped = capture_window_roi_print_window(win.hwnd, roi)
        .expect("PrintWindow ROI capture must succeed");
    assert!(cropped.is_valid());
    assert!(cropped.width <= full.width && cropped.height <= full.height);

    let analysis = build_analysis_frame_from_full(
        &full,
        NormalizedRoi::full(),
        320,
        ActiveGpuBackend::Direct3D11Hardware,
    )
    .expect("build_analysis_frame_from_full should produce LowResFrame");
    assert!(analysis.low_res.is_valid());

    drop(win);
}

#[test]
fn repair_win11_rounded_corners_fixes_black_and_alpha_cutouts_without_touching_squares() {
    use crate::capture::types::repair_win11_rounded_corners;
    use crate::config::types::RawImageFrame;

    let w = 200u32;
    let h = 140u32;
    let bg = [247u8, 245, 244, 255]; // BGRA off-white DingTalk chrome

    // 1. Opaque black Win11 rounded-corner cutouts + anti-aliased fringe at all 4 corners.
    let mut opaque_data = vec![0u8; (w * h * 4) as usize];
    for px in opaque_data.as_chunks_mut::<4>().0 {
        px.copy_from_slice(&bg);
    }
    let radius = 10.0_f32;
    let apply_corner =
        |buf: &mut [u8], ox: usize, oy: usize, sx: isize, sy: isize, alpha_mode: bool| {
            for dy in 0..=12usize {
                for dx in 0..=12usize {
                    let dist = (radius - dx as f32).hypot(radius - dy as f32);
                    if dist >= radius - 1.0 {
                        let x = (ox as isize + sx * dx as isize) as usize;
                        let y = (oy as isize + sy * dy as isize) as usize;
                        let o = (y * w as usize + x) * 4;
                        let cov = (radius - dist).clamp(0.0, 1.0);
                        if alpha_mode {
                            let a = (cov * 255.0).round() as u8;
                            buf[o] = (bg[0] as f32 * cov).round() as u8;
                            buf[o + 1] = (bg[1] as f32 * cov).round() as u8;
                            buf[o + 2] = (bg[2] as f32 * cov).round() as u8;
                            buf[o + 3] = a;
                        } else {
                            buf[o] = (bg[0] as f32 * cov).round() as u8;
                            buf[o + 1] = (bg[1] as f32 * cov).round() as u8;
                            buf[o + 2] = (bg[2] as f32 * cov).round() as u8;
                            buf[o + 3] = 255;
                        }
                    }
                }
            }
        };
    for &(ox, oy, sx, sy) in &[
        (0usize, 0usize, 1isize, 1isize),
        (w as usize - 1, 0, -1, 1),
        (0, h as usize - 1, 1, -1),
        (w as usize - 1, h as usize - 1, -1, -1),
    ] {
        apply_corner(&mut opaque_data, ox, oy, sx, sy, false);
    }
    let mut opaque_frame = RawImageFrame {
        width: w,
        height: h,
        format: PixelFormat::Bgra8,
        data: opaque_data,
    };
    repair_win11_rounded_corners(&mut opaque_frame);
    for &(x, y) in &[(0, 0), (w - 1, 0), (0, h - 1), (w - 1, h - 1)] {
        let o = ((y * w + x) * 4) as usize;
        assert_eq!(
            &opaque_frame.data[o..o + 4],
            &bg,
            "opaque Win11 corner ({x},{y}) should be cleanly repaired"
        );
    }

    // 2. Premultiplied-alpha Win11 rounded corners must composite seamlessly without dark halo.
    let mut alpha_data = vec![0u8; (w * h * 4) as usize];
    for px in alpha_data.as_chunks_mut::<4>().0 {
        px.copy_from_slice(&bg);
    }
    apply_corner(
        &mut alpha_data,
        w as usize - 1,
        h as usize - 1,
        -1,
        -1,
        true,
    );
    let mut alpha_frame = RawImageFrame {
        width: w,
        height: h,
        format: PixelFormat::Bgra8,
        data: alpha_data,
    };
    repair_win11_rounded_corners(&mut alpha_frame);
    let br = (((h - 1) * w + (w - 1)) * 4) as usize;
    assert_eq!(&alpha_frame.data[br..br + 4], &bg);

    // 3. Solid black square icon in bottom-right corner must NOT be erased!
    let mut sq_data = vec![0u8; (w * h * 4) as usize];
    for px in sq_data.as_chunks_mut::<4>().0 {
        px.copy_from_slice(&bg);
    }
    for y in (h - 12)..h {
        for x in (w - 12)..w {
            let o = ((y * w + x) * 4) as usize;
            sq_data[o..o + 4].copy_from_slice(&[0, 0, 0, 255]);
        }
    }
    let mut sq_frame = RawImageFrame {
        width: w,
        height: h,
        format: PixelFormat::Bgra8,
        data: sq_data,
    };
    repair_win11_rounded_corners(&mut sq_frame);
    assert_eq!(
        &sq_frame.data[br..br + 4],
        &[0, 0, 0, 255],
        "solid square black corner icon must be preserved"
    );

    // 4. All-black DRM frame must remain completely untouched.
    let mut drm_frame = RawImageFrame {
        width: w,
        height: h,
        format: PixelFormat::Bgra8,
        data: vec![0u8; (w * h * 4) as usize],
    };
    repair_win11_rounded_corners(&mut drm_frame);
    assert!(drm_frame.data.iter().all(|&b| b == 0));
}

#[test]
fn desktop_bitblt_captures_unoccluded_window_ignores_capture_excluded_bar_and_rejects_occluder() {
    use crate::capture::print_window::{
        capture_window_unoccluded_desktop_bitblt, is_window_rect_unoccluded_on_desktop,
    };
    use windows::Win32::UI::WindowsAndMessaging::{
        GetWindowRect, HWND_TOPMOST, SWP_NOMOVE, SWP_NOSIZE, SetWindowDisplayAffinity,
        SetWindowPos, WDA_EXCLUDEFROMCAPTURE,
    };

    assert!(capture_window_unoccluded_desktop_bitblt(0).is_err());

    // Do not compete with the user's windows or other tests for the topmost slot.
    // This desktop is never shown or switched to on the interactive display.
    use windows::Win32::System::StationsAndDesktops::*;
    struct Desktop(HDESK, HDESK);
    impl Drop for Desktop {
        fn drop(&mut self) {
            unsafe {
                let _ = SetThreadDesktop(self.1);
                let _ = CloseDesktop(self.0);
            }
        }
    }
    let name: Vec<u16> = format!("MeetingCaptureTest-{}-{}\0", std::process::id(), unsafe {
        GetCurrentThreadId()
    })
    .encode_utf16()
    .collect();
    let desktop = unsafe {
        let original = GetThreadDesktop(GetCurrentThreadId()).unwrap();
        let rights = DESKTOP_CREATEWINDOW.0
            | DESKTOP_READOBJECTS.0
            | DESKTOP_WRITEOBJECTS.0
            | DESKTOP_CREATEMENU.0
            | DESKTOP_ENUMERATE.0;
        let guard = Desktop(
            CreateDesktopW(
                PCWSTR(name.as_ptr()),
                None,
                None,
                DESKTOP_CONTROL_FLAGS(0),
                rights,
                None,
            )
            .unwrap(),
            original,
        );
        SetThreadDesktop(guard.0).unwrap();
        guard
    };
    let target = DummyWin32Window::spawn_on(320, 240, Some(desktop.0.0 as isize));
    std::thread::sleep(Duration::from_millis(80));
    let target_hwnd = HWND(target.hwnd as *mut core::ffi::c_void);
    // The interactive shell may reorder topmost windows during their show animation.
    // Arrange our own windows, then verify the actual Z-order and overlap before sampling.
    let arrange = |overlay: Option<HWND>| {
        use windows::Win32::UI::WindowsAndMessaging::{GW_HWNDPREV, GetWindow, IsWindowVisible};
        let deadline = Instant::now() + Duration::from_secs(3);
        loop {
            let mut target_rc = RECT::default();
            unsafe {
                SetWindowPos(
                    target_hwnd,
                    Some(HWND_TOPMOST),
                    80,
                    80,
                    320,
                    240,
                    SWP_NOACTIVATE,
                )
                .unwrap();
                if let Some(hwnd) = overlay {
                    SetWindowPos(hwnd, Some(HWND_TOPMOST), 120, 120, 200, 120, SWP_NOACTIVATE)
                        .unwrap();
                    SetWindowPos(
                        target_hwnd,
                        Some(hwnd),
                        0,
                        0,
                        0,
                        0,
                        SWP_NOACTIVATE | SWP_NOMOVE | SWP_NOSIZE,
                    )
                    .unwrap();
                }
                std::thread::sleep(Duration::from_millis(25));
                GetWindowRect(target_hwnd, &mut target_rc).unwrap();
            }
            let rect = [
                target_rc.left,
                target_rc.top,
                target_rc.right,
                target_rc.bottom,
            ];
            let above = unsafe { GetWindow(target_hwnd, GW_HWNDPREV) }.ok();
            let ready = match overlay {
                Some(hwnd) => {
                    let mut rc = RECT::default();
                    unsafe {
                        GetWindowRect(hwnd, &mut rc).unwrap();
                        let mut prev = above;
                        for _ in 0..64 {
                            if prev.is_none() || prev == Some(hwnd) {
                                break;
                            }
                            prev = GetWindow(prev.unwrap(), GW_HWNDPREV).ok();
                        }
                        prev == Some(hwnd)
                            && IsWindowVisible(hwnd).as_bool()
                            && rc.right.min(target_rc.right) - rc.left.max(target_rc.left) > 16
                            && rc.bottom.min(target_rc.bottom) - rc.top.max(target_rc.top) > 16
                    }
                }
                None => is_window_rect_unoccluded_on_desktop(target.hwnd, rect),
            };
            if ready {
                return rect;
            }
            assert!(
                Instant::now() < deadline,
                "Could not arrange test windows: above={above:?}, expected={overlay:?}, occluder={:?}",
                super::print_window::find_occluding_window_on_desktop(target.hwnd, rect)
            );
        }
    };
    let rect_arr = arrange(None);
    assert!(is_window_rect_unoccluded_on_desktop(target.hwnd, rect_arr));

    // On interactive desktops, `BitBlt(GetDC(None))` returns a crisp opaque frame; on non-interactive
    // sandbox/locked desktops, Win32 `BitBlt` returns `ERROR_INVALID_HANDLE` cleanly without panicking.
    match capture_window_unoccluded_desktop_bitblt(target.hwnd) {
        Ok(unoccluded) => {
            assert!(unoccluded.is_valid());
            assert!(unoccluded.width >= 100 && unoccluded.height >= 100);
            assert_eq!(unoccluded.data[3], 0xFF);
        }
        Err(err) => {
            let msg = err.to_string();
            assert!(
                msg.contains("Desktop BitBlt failed") || msg.contains("GetDC"),
                "unexpected error on unoccluded desktop BitBlt: {msg}"
            );
        }
    }

    // Spawn an overlapping window ABOVE target: while opaque & NOT capture-excluded, it MUST
    // register as occluding target and block `capture_window_unoccluded_desktop_bitblt`.
    let overlay = DummyWin32Window::spawn_on(200, 120, Some(desktop.0.0 as isize));
    std::thread::sleep(Duration::from_millis(60));
    let overlay_hwnd = HWND(overlay.hwnd as *mut core::ffi::c_void);
    let rect_arr = arrange(Some(overlay_hwnd));
    assert!(
        !is_window_rect_unoccluded_on_desktop(target.hwnd, rect_arr),
        "opaque overlapping window above target must be detected as occluding"
    );
    let occluded_err = capture_window_unoccluded_desktop_bitblt(target.hwnd)
        .expect_err("desktop BitBlt must refuse to capture while target is occluded");
    assert!(
        occluded_err.to_string().contains("occluded"),
        "expected occlusion error, got: {occluded_err}"
    );

    // Once marked WDA_EXCLUDEFROMCAPTURE (as in local-only floating bar mode), occlusion check must pass.
    let exclude_applied =
        unsafe { SetWindowDisplayAffinity(overlay_hwnd, WDA_EXCLUDEFROMCAPTURE).is_ok() };
    if exclude_applied {
        let rect_arr = arrange(Some(overlay_hwnd));
        assert!(
            is_window_rect_unoccluded_on_desktop(target.hwnd, rect_arr),
            "WDA_EXCLUDEFROMCAPTURE overlay above target must be ignored by occlusion guard"
        );
    }

    drop(overlay);
    drop(target);
}

#[test]
fn pending_frame_is_fresh_for_manual_capture_and_the_next_analysis_tick() {
    let _ro = RoInitGuard::new().unwrap();
    for backend in [GpuBackend::Direct3D11, GpuBackend::Direct3D12] {
        let target = DummyWin32Window::spawn(480, 320);
        target.slide(1);
        let (tx, rx) = crossbeam_channel::bounded(12);
        let session = WgcCaptureSession::start(
            target.hwnd,
            backend,
            CaptureSessionConfig {
                analysis_hz: 1.,
                ..Default::default()
            },
            tx,
        )
        .unwrap();
        let wait_for_sample = |bright: bool| {
            let deadline = Instant::now() + Duration::from_secs(4);
            while Instant::now() < deadline {
                session.poll_pending_frame().unwrap();
                for ev in rx.try_iter() {
                    if let CaptureThreadEvent::Frame(f) = ev {
                        let luma = f
                            .low_res
                            .as_gray_view()
                            .pixel(f.low_res.width / 2, f.low_res.height / 2);
                        if if bright { luma > 205 } else { luma < 60 } {
                            return;
                        }
                    }
                }
                std::thread::sleep(Duration::from_millis(10));
            }
            panic!("{backend:?}: no matching slide, bright={bright}");
        };
        wait_for_sample(true);
        let count = session.wgc_frame_count();
        target.slide(2);
        let until = Instant::now() + Duration::from_millis(850);
        loop {
            assert!(
                Instant::now() < until,
                "{backend:?} manual capture returned the old slide"
            );
            std::thread::sleep(Duration::from_millis(30));
            session.poll_pending_frame().unwrap();
            let roi = NormalizedRoi::new_clamped(0.45, 0.45, 0.1, 0.1);
            let raw = session.readback_latest_high_res_roi(roi).unwrap();
            if raw.data[0] < 60 {
                break;
            }
        }
        assert_eq!(
            count,
            session.wgc_frame_count(),
            "manual readback must not bypass the analysis interval"
        );
        wait_for_sample(false);
        session.set_paused(true);
        target.slide(1);
        session.poll_pending_frame().unwrap();
        session.set_paused(false);
        wait_for_sample(true);
    }
}

#[test]
fn fallback_roi_matches_cropped_luma_and_checks_black_across_the_whole_window() {
    use crate::vision::GrayFrame;
    use crate::{ActiveGpuBackend, RawImageFrame};
    for format in [PixelFormat::Bgra8, PixelFormat::Rgba8] {
        let mut raw = RawImageFrame {
            width: 131,
            height: 73,
            format,
            data: make_synthetic_bgra_pattern(131, 73),
        };
        let roi = NormalizedRoi::new_clamped(0.2, 0.1, 0.74, 0.81);
        let sample = |raw: &RawImageFrame| {
            build_analysis_frame_from_full(raw, roi, 39, ActiveGpuBackend::None)
                .unwrap()
                .low_res
        };
        let expected =
            GrayFrame::from_raw_downscaled(&crop_raw_frame_to_roi(&raw, roi), 39).unwrap();
        assert_eq!(sample(&raw).to_gray_frame(), expected);
        raw.data.fill(0);
        assert!(sample(&raw).full_window_is_zero_black);
        raw.data[0] = 1;
        assert!(!sample(&raw).full_window_is_zero_black);
    }
}
