use core::ffi::c_void;
use crossbeam_channel::bounded;
use meeting_capture::storage::{ThumbnailCache, encode_png_atomic};
use meeting_capture::ui::{
    BoundedThumbnailImageList, ComApartmentGuard, FloatingBar, FloatingBarAction,
    HistoryGalleryWindow, MAX_GALLERY_IMAGELIST_SLOTS, NativeUiHost, TrayIconKind, UiSystemHooks,
    compute_floating_bar_rect, create_status_hicon, parse_hotkey, scale_for_dpi,
};
use meeting_capture::{
    ActiveGpuBackend, AppConfig, CaptureStatus, GpuBackend, PixelFormat, RawImageFrame, UiEvent,
    WgcCapabilities, WindowIdentity,
};
use std::cell::Cell;
use std::path::PathBuf;
use std::rc::Rc;
use std::sync::atomic::{AtomicU64, Ordering};
use std::time::{SystemTime, UNIX_EPOCH};
use windows::Win32::Foundation::{HWND, LPARAM, WPARAM};
use windows::Win32::UI::WindowsAndMessaging::{
    CreateWindowExW, DestroyWindow, DispatchMessageW, GWL_EXSTYLE, GWL_STYLE, GetForegroundWindow,
    GetWindowLongW, MA_NOACTIVATE, PM_REMOVE, PeekMessageW, SW_SHOWNOACTIVATE, SendMessageW,
    ShowWindow, TranslateMessage, WM_LBUTTONDOWN, WM_LBUTTONUP, WM_MOUSEACTIVATE, WS_EX_NOACTIVATE,
    WS_EX_TOOLWINDOW, WS_EX_TOPMOST, WS_OVERLAPPEDWINDOW, WS_POPUP,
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
            "mc_ui_smoke_{}_{}_{}_{}",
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

fn pump_messages() {
    let mut msg = Default::default();
    unsafe {
        while PeekMessageW(&mut msg, None, 0, 0, PM_REMOVE).as_bool() {
            let _ = TranslateMessage(&msg);
            DispatchMessageW(&msg);
        }
    }
}

// ============================================================================
// 1. FloatingBar Styles & Zero-Focus-Steal Verification
// ============================================================================

#[test]
fn ac5_floating_bar_styles_noactivate_toolwindow_topmost_and_preserves_foreground() {
    let class_w: Vec<u16> = "STATIC\0".encode_utf16().collect();
    let title_w: Vec<u16> = "Ac5MockMeetingTarget\0".encode_utf16().collect();
    let dummy_hwnd = unsafe {
        CreateWindowExW(
            Default::default(),
            PCWSTR(class_w.as_ptr()),
            PCWSTR(title_w.as_ptr()),
            WS_OVERLAPPEDWINDOW,
            60,
            60,
            800,
            600,
            None,
            None,
            None,
            None,
        )
        .expect("CreateWindowExW dummy target")
    };
    unsafe {
        let _ = ShowWindow(dummy_hwnd, SW_SHOWNOACTIVATE);
    }
    pump_messages();

    let fg_before = unsafe { GetForegroundWindow() };

    let clicked = Rc::new(Cell::new(None));
    let clicked_clone = Rc::clone(&clicked);
    let bar = FloatingBar::new(true, move |action| {
        clicked_clone.set(Some(action));
    })
    .expect("FloatingBar::new");

    let bar_hwnd = HWND(bar.hwnd() as *mut c_void);
    let ex_style = unsafe { GetWindowLongW(bar_hwnd, GWL_EXSTYLE) as u32 };
    let style = unsafe { GetWindowLongW(bar_hwnd, GWL_STYLE) as u32 };

    assert_ne!(ex_style & WS_EX_NOACTIVATE.0, 0, "Missing WS_EX_NOACTIVATE");
    assert_ne!(ex_style & WS_EX_TOOLWINDOW.0, 0, "Missing WS_EX_TOOLWINDOW");
    assert_ne!(ex_style & WS_EX_TOPMOST.0, 0, "Missing WS_EX_TOPMOST");
    assert_ne!(style & WS_POPUP.0, 0, "Missing WS_POPUP");

    // Show & move floating bar anchored to target window
    bar.set_target_window(Some(dummy_hwnd.0 as isize), Some([60, 60, 860, 660]));
    bar.on_target_moved([100, 100, 900, 700], 144, true, false);
    pump_messages();
    assert!(bar.is_visible());

    let fg_after_show = unsafe { GetForegroundWindow() };
    assert_ne!(fg_after_show, bar_hwnd);
    if fg_before == dummy_hwnd {
        assert_eq!(fg_after_show, dummy_hwnd);
    }

    // Verify WM_MOUSEACTIVATE returns MA_NOACTIVATE and clicking button does not steal focus
    let ma = unsafe { SendMessageW(bar_hwnd, WM_MOUSEACTIVATE, None, None).0 };
    assert_eq!(ma, MA_NOACTIVATE as isize);

    let (cx, cy) = bar
        .button_center_client(FloatingBarAction::ManualSnapshot)
        .expect("ManualSnapshot button center");
    let packed = ((cy & 0xFFFF) << 16) | (cx & 0xFFFF);
    unsafe {
        let _ = SendMessageW(
            bar_hwnd,
            WM_LBUTTONDOWN,
            Some(WPARAM(1)),
            Some(LPARAM(packed as isize)),
        );
        let _ = SendMessageW(
            bar_hwnd,
            WM_LBUTTONUP,
            Some(WPARAM(0)),
            Some(LPARAM(packed as isize)),
        );
    }
    pump_messages();

    assert_eq!(clicked.get(), Some(FloatingBarAction::ManualSnapshot));
    let fg_after_click = unsafe { GetForegroundWindow() };
    assert_ne!(fg_after_click, bar_hwnd);
    if fg_after_show == dummy_hwnd {
        assert_eq!(fg_after_click, dummy_hwnd);
    }

    drop(bar);
    unsafe {
        let _ = DestroyWindow(dummy_hwnd);
    }
    pump_messages();
}

// ============================================================================
// 2. DPI Scaling (100%-200%) & Negative Multi-Monitor Clamping
// ============================================================================

#[test]
fn ac5_dpi_scaling_and_negative_multi_monitor_work_area_clamping() {
    for (dpi, expected_384, expected_34) in [
        (96u32, 384i32, 34i32), // 100%
        (120, 480, 43),         // 125%
        (144, 576, 51),         // 150%
        (168, 672, 60),         // 175%
        (192, 768, 68),         // 200%
    ] {
        let w = scale_for_dpi(384, dpi);
        let h = scale_for_dpi(34, dpi);
        assert!(
            (w - expected_384).abs() <= 1,
            "DPI {dpi} width {w} vs {expected_384}"
        );
        assert!(
            (h - expected_34).abs() <= 1,
            "DPI {dpi} height {h} vs {expected_34}"
        );
    }

    // Negative X & negative Y secondary monitor work area at 150% DPI
    let neg_work = [-2560, -1440, 0, -40];
    let target = [-2400, -1400, -200, -100];
    let rect = compute_floating_bar_rect(target, neg_work, (384, 34), 144);
    assert_eq!(rect[2] - rect[0], scale_for_dpi(384, 144));
    assert_eq!(rect[3] - rect[1], scale_for_dpi(34, 144));
    assert!(rect[0] >= neg_work[0] && rect[2] <= neg_work[2]);
    assert!(rect[1] >= neg_work[1] && rect[3] <= neg_work[3]);

    // Target overhanging off right/bottom on 200% DPI monitor -> clamped strictly inside
    let work_200 = [1920, 0, 3840, 2100];
    let offscreen = [3700, 2060, 4200, 2500];
    let clamped = compute_floating_bar_rect(offscreen, work_200, (384, 34), 192);
    assert_eq!(clamped[2] - clamped[0], 768);
    assert_eq!(clamped[3] - clamped[1], 68);
    assert_eq!(clamped[2], 3840);
    assert_eq!(clamped[3], 2100);
}

// ============================================================================
// 3. Tray Icons, Hotkey Parser, ThumbnailCache & Gallery ImageList
// ============================================================================

#[test]
fn ac5_tray_icons_hotkey_parser_and_thumbnail_cache_bounds() {
    let dummy = WindowIdentity {
        hwnd: 1,
        pid: 1,
        process_start_time_100ns: 1,
        exe_path: String::new(),
        exe_name: "wemeetapp.exe".into(),
        class_name: "TXGuiFoundation".into(),
        title: "Meeting".into(),
        rect: [0, 0, 1280, 720],
        dpi: 96,
        ex_style: 0,
        is_tool_window: false,
        is_cloaked: false,
        is_visible: true,
        is_minimized: false,
    };

    for status in [
        CaptureStatus::Idle,
        CaptureStatus::SelectingTarget,
        CaptureStatus::AwaitingFirstConfirm(dummy),
        CaptureStatus::Capturing,
        CaptureStatus::PausedByUser,
        CaptureStatus::PausedMinimized,
        CaptureStatus::DynamicVideo,
        CaptureStatus::ProtectedBlack,
        CaptureStatus::Reconnecting,
        CaptureStatus::Error("err".into()),
    ] {
        let icon =
            create_status_hicon(TrayIconKind::from_status(&status)).expect("create_status_hicon");
        assert!(icon.is_valid());
        drop(icon);
    }

    assert_eq!(parse_hotkey("Ctrl+Shift+S"), Some((2 | 4, b'S' as u32)));
    assert_eq!(parse_hotkey("Alt+F9"), Some((1, 0x78)));
    assert_eq!(parse_hotkey(""), None);
    assert_eq!(parse_hotkey("InvalidMod+S"), None);

    // ThumbnailCache byte-budget + BoundedThumbnailImageList 64-slot GDI bound
    let tmp = TempTestDir::new("gallery_cache");
    let slide_path = tmp.path.join("slide_0001.png");
    let thumb_path = tmp.path.join("thumb_0001.png");
    let frame = RawImageFrame {
        width: 32,
        height: 18,
        format: PixelFormat::Bgra8,
        data: vec![180; 32 * 18 * 4],
    };
    encode_png_atomic(&slide_path, &frame).unwrap();

    let budget = 5000usize;
    let mut cache = ThumbnailCache::new(budget).with_max_side(16);
    let mut himl = BoundedThumbnailImageList::new().expect("BoundedThumbnailImageList::new");
    for id in 1..=(MAX_GALLERY_IMAGELIST_SLOTS as u64 + 12) {
        let slot = himl.get_or_load_slot(id, &thumb_path, &slide_path, &mut cache);
        assert!(slot < MAX_GALLERY_IMAGELIST_SLOTS);
        assert!(himl.active_count() <= MAX_GALLERY_IMAGELIST_SLOTS);
        assert!(cache.total_bytes() <= budget);
    }
    drop(himl);
}

// ============================================================================
// 4. HistoryGalleryWindow & NativeUiHost Create/Pump/Destroy Leak-Free Smoke
// ============================================================================

#[test]
fn ac5_gallery_and_native_ui_host_create_pump_destroy_smoke() {
    let _com = ComApartmentGuard::new_sta().expect("ComApartmentGuard");
    let tmp = TempTestDir::new("host_smoke");

    // HistoryGalleryWindow create + pump + destroy
    let gallery = HistoryGalleryWindow::new(tmp.path.clone(), 8 * 1024 * 1024, |_act| {})
        .expect("HistoryGalleryWindow::new");
    assert_ne!(gallery.hwnd(), 0);
    gallery.refresh_from_disk();
    pump_messages();
    drop(gallery);
    pump_messages();

    // NativeUiHost create + process UiEvents + pump + destroy
    let (cmd_tx, _cmd_rx) = bounded(16);
    let (ev_tx, ev_rx) = bounded(16);
    let cfg = AppConfig {
        gpu_backend: GpuBackend::Auto,
        ..Default::default()
    };

    let host = NativeUiHost::new(
        cfg,
        tmp.path.clone(),
        cmd_tx,
        ev_rx,
        UiSystemHooks::default(),
    )
    .expect("NativeUiHost::new");
    assert_ne!(host.host_hwnd(), 0);

    let notifier = host.notifier();
    ev_tx
        .send(UiEvent::CapabilitiesDetected(WgcCapabilities {
            wgc_supported: true,
            d3d11_supported: true,
            d3d12_supported: true,
            active_gpu_backend: ActiveGpuBackend::Direct3D11Hardware,
            ..Default::default()
        }))
        .unwrap();
    ev_tx
        .send(UiEvent::StatusChanged(CaptureStatus::Capturing))
        .unwrap();
    notifier.notify();
    host.drain_pending_events();
    pump_messages();

    drop(host);
    pump_messages();
}
