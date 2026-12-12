use super::dpi::{compute_floating_bar_rect, parse_hotkey, scale_for_dpi};
use super::floating_bar::{FloatingBar, FloatingBarAction};
use super::tray::{TrayIconKind, create_status_hicon};
use crate::config::types::{CaptureStatus, WindowIdentity};

#[test]
fn dpi_scaling_covers_100_to_200_percent_within_one_pixel() {
    // 100% (96 DPI)
    assert_eq!(scale_for_dpi(100, 96), 100);
    assert_eq!(scale_for_dpi(34, 96), 34);
    assert_eq!(scale_for_dpi(0, 96), 0);
    assert_eq!(scale_for_dpi(100, 0), 100);

    // 125% (120 DPI)
    assert!((scale_for_dpi(100, 120) - 125).abs() <= 1);
    assert!((scale_for_dpi(34, 120) - 43).abs() <= 1);

    // 150% (144 DPI)
    assert!((scale_for_dpi(100, 144) - 150).abs() <= 1);
    assert!((scale_for_dpi(34, 144) - 51).abs() <= 1);

    // 175% (168 DPI)
    assert!((scale_for_dpi(100, 168) - 175).abs() <= 1);

    // 200% (192 DPI)
    assert_eq!(scale_for_dpi(100, 192), 200);
    assert_eq!(scale_for_dpi(384, 192), 768);
}

#[test]
fn floating_bar_rect_anchors_and_clamps_across_multi_monitor_work_areas() {
    // 1. Primary 1080p monitor at 100% DPI: reserves 160px right clearance for Min/Max/Close buttons
    let rect_100 = compute_floating_bar_rect([0, 0, 1920, 1080], [0, 0, 1920, 1040], (384, 34), 96);
    assert_eq!(rect_100[2] - rect_100[0], 384);
    assert_eq!(rect_100[3] - rect_100[1], 34);
    assert!(rect_100[0] >= 0 && rect_100[2] <= 1920);
    assert!(rect_100[1] >= 0 && rect_100[3] <= 1040);
    assert_eq!(rect_100[2], 1920 - 160);
    assert_eq!(rect_100[1], 6);

    // 1b. Narrow window (< bar_w + 160 + 12) drops below titlebar so caption buttons stay clear
    let rect_narrow =
        compute_floating_bar_rect([100, 50, 600, 550], [0, 0, 1920, 1040], (384, 34), 96);
    assert_eq!(rect_narrow[2] - rect_narrow[0], 384);
    assert_eq!(rect_narrow[3] - rect_narrow[1], 34);
    assert_eq!(rect_narrow[1], 50 + 40);
    assert_eq!(rect_narrow[2], 600 - 12);

    // 2. Left monitor with negative X coordinates at 150% DPI
    let work_neg = [-2560, 0, 0, 1400];
    let target_neg = [-2500, -15, 20, 1420];
    let rect_neg = compute_floating_bar_rect(target_neg, work_neg, (384, 34), 144);
    assert_eq!(rect_neg[2] - rect_neg[0], scale_for_dpi(384, 144));
    assert_eq!(rect_neg[3] - rect_neg[1], scale_for_dpi(34, 144));
    assert!(rect_neg[0] >= work_neg[0]);
    assert!(rect_neg[1] >= work_neg[1]);
    assert!(rect_neg[2] <= work_neg[2]);
    assert!(rect_neg[3] <= work_neg[3]);

    // 3. Target pushed off bottom-right edge at 200% DPI -> clamped strictly inside work_area
    let work_200 = [1920, 0, 3840, 2100];
    let target_off = [3600, 2080, 4100, 2600];
    let rect_200 = compute_floating_bar_rect(target_off, work_200, (384, 34), 192);
    assert_eq!(rect_200[2] - rect_200[0], 768);
    assert_eq!(rect_200[3] - rect_200[1], 68);
    assert_eq!(rect_200[2], 3840);
    assert_eq!(rect_200[3], 2100);
}

#[test]
fn hotkey_parser_parses_valid_specs_and_rejects_invalid() {
    // MOD_ALT=1, MOD_CONTROL=2, MOD_SHIFT=4, MOD_WIN=8
    assert_eq!(parse_hotkey("Ctrl+Shift+S"), Some((2 | 4, b'S' as u32)));
    assert_eq!(parse_hotkey("  control + alt + f10 "), Some((2 | 1, 0x79)));
    assert_eq!(parse_hotkey("Win+Shift+1"), Some((8 | 4, b'1' as u32)));
    assert_eq!(parse_hotkey("Alt+Space"), Some((1, 0x20)));
    assert_eq!(parse_hotkey("F12"), Some((0, 0x7B)));
    assert_eq!(parse_hotkey("PrintScreen"), Some((0, 0x2C)));
    assert_eq!(parse_hotkey("Pause"), Some((0, 0x13)));
    assert_eq!(parse_hotkey("Ctrl+PrintScreen"), Some((2, 0x2C)));

    // Unmodified typing/navigation keys must be rejected so normal input cannot be hijacked globally
    assert_eq!(parse_hotkey("S"), None);
    assert_eq!(parse_hotkey("1"), None);
    assert_eq!(parse_hotkey("Space"), None);
    assert_eq!(parse_hotkey("Enter"), None);
    assert_eq!(parse_hotkey("Esc"), None);
    assert_eq!(parse_hotkey("Tab"), None);

    assert_eq!(parse_hotkey(""), None);
    assert_eq!(parse_hotkey("   "), None);
    assert_eq!(parse_hotkey("Ctrl+Shift"), None);
    assert_eq!(parse_hotkey("Ctrl+"), None);
    assert_eq!(parse_hotkey("Ctrl+A+B"), None);
    assert_eq!(parse_hotkey("UnknownMod+S"), None);
}

#[cfg(windows)]
#[test]
fn status_hicons_create_and_destroy_cleanly() {
    let dummy_win = WindowIdentity {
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

    let statuses = [
        CaptureStatus::Idle,
        CaptureStatus::Capturing,
        CaptureStatus::PausedByUser,
        CaptureStatus::PausedMinimized,
        CaptureStatus::DynamicVideo,
        CaptureStatus::ProtectedBlack,
        CaptureStatus::Reconnecting,
        CaptureStatus::Error("test".into()),
        CaptureStatus::AwaitingFirstConfirm(dummy_win),
    ];

    for status in &statuses {
        let kind = TrayIconKind::from_status(status);
        let icon = create_status_hicon(kind).expect("status HICON creation should succeed");
        assert!(icon.is_valid());
        drop(icon);
    }
}

#[cfg(windows)]
#[test]
fn floating_bar_styles_and_zero_focus_steal_on_show_and_click() {
    use core::ffi::c_void;
    use std::cell::Cell;
    use std::rc::Rc;
    use windows::Win32::Foundation::{HWND, LPARAM, WPARAM};
    use windows::Win32::UI::WindowsAndMessaging::{
        CreateWindowExW, DestroyWindow, GWL_EXSTYLE, GWL_STYLE, GetForegroundWindow,
        GetWindowLongW, MA_NOACTIVATE, SW_SHOW, SendMessageW, SetForegroundWindow, ShowWindow,
        WM_LBUTTONDOWN, WM_LBUTTONUP, WM_MOUSEACTIVATE, WS_EX_NOACTIVATE, WS_EX_TOOLWINDOW,
        WS_EX_TOPMOST, WS_OVERLAPPEDWINDOW, WS_POPUP,
    };
    use windows::core::PCWSTR;

    // Create a dummy target window and make it foreground if possible.
    let class_w: Vec<u16> = "STATIC\0".encode_utf16().collect();
    let title_w: Vec<u16> = "DummyMeetingTarget\0".encode_utf16().collect();
    let dummy_hwnd = unsafe {
        CreateWindowExW(
            Default::default(),
            PCWSTR(class_w.as_ptr()),
            PCWSTR(title_w.as_ptr()),
            WS_OVERLAPPEDWINDOW,
            40,
            40,
            800,
            600,
            None,
            None,
            None,
            None,
        )
        .expect("dummy window should create")
    };
    unsafe {
        let _ = ShowWindow(dummy_hwnd, SW_SHOW);
        let _ = SetForegroundWindow(dummy_hwnd);
    }
    let fg_before = unsafe { GetForegroundWindow() };

    let clicked_action = Rc::new(Cell::new(None));
    let clicked_clone = Rc::clone(&clicked_action);
    let bar = FloatingBar::new(true, move |act| {
        clicked_clone.set(Some(act));
    })
    .expect("FloatingBar should create cleanly");

    let bar_hwnd = HWND(bar.hwnd() as *mut c_void);
    let ex_style = unsafe { GetWindowLongW(bar_hwnd, GWL_EXSTYLE) as u32 };
    let style = unsafe { GetWindowLongW(bar_hwnd, GWL_STYLE) as u32 };

    assert_ne!(ex_style & WS_EX_NOACTIVATE.0, 0);
    assert_ne!(ex_style & WS_EX_TOOLWINDOW.0, 0);
    assert_ne!(ex_style & WS_EX_TOPMOST.0, 0);
    assert_ne!(style & WS_POPUP.0, 0);

    // Show floating bar anchored to dummy window without activating.
    bar.set_target_window(Some(dummy_hwnd.0 as isize), Some([40, 40, 840, 640]));
    assert!(bar.is_visible());

    let fg_after_show = unsafe { GetForegroundWindow() };
    assert_ne!(fg_after_show, bar_hwnd);
    if fg_before == dummy_hwnd {
        assert_eq!(fg_after_show, dummy_hwnd);
    }

    // Simulate WM_MOUSEACTIVATE and click on ManualSnapshot button.
    let ma_res = unsafe { SendMessageW(bar_hwnd, WM_MOUSEACTIVATE, None, None).0 };
    assert_eq!(ma_res, MA_NOACTIVATE as isize);

    let (cx, cy) = bar
        .button_center_client(FloatingBarAction::ManualSnapshot)
        .expect("ManualSnapshot button center should exist");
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

    assert_eq!(
        clicked_action.get(),
        Some(FloatingBarAction::ManualSnapshot)
    );
    let fg_after_click = unsafe { GetForegroundWindow() };
    assert_ne!(fg_after_click, bar_hwnd);
    if fg_after_show == dummy_hwnd {
        assert_eq!(fg_after_click, dummy_hwnd);
    }

    drop(bar);
    unsafe {
        let _ = DestroyWindow(dummy_hwnd);
    }
}

#[cfg(windows)]
#[test]
fn gallery_image_list_enforces_64_slot_bound_and_lru_eviction() {
    use super::gallery::{BoundedThumbnailImageList, MAX_GALLERY_IMAGELIST_SLOTS};
    use crate::config::types::{PixelFormat, RawImageFrame};
    use crate::storage::{ThumbnailCache, encode_png_atomic};

    let dir = std::env::temp_dir().join(format!("mc_ui_himl_test_{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&dir);
    std::fs::create_dir_all(&dir).unwrap();

    let mut himl = BoundedThumbnailImageList::new().expect("ImageList should initialize");
    let mut cache = ThumbnailCache::new(16 * 1024 * 1024);

    let slide_path = dir.join("slide_1.png");
    let thumb_path = dir.join("thumb_1.png");
    let frame = RawImageFrame {
        width: 32,
        height: 18,
        format: PixelFormat::Bgra8,
        data: vec![120; 32 * 18 * 4],
    };
    encode_png_atomic(&slide_path, &frame).unwrap();

    for id in 1..=(MAX_GALLERY_IMAGELIST_SLOTS as u64 + 10) {
        let slot = himl.get_or_load_slot(id, &thumb_path, &slide_path, &mut cache);
        assert!(slot < MAX_GALLERY_IMAGELIST_SLOTS);
        assert!(himl.active_count() <= MAX_GALLERY_IMAGELIST_SLOTS);
    }
    assert_eq!(himl.active_count(), MAX_GALLERY_IMAGELIST_SLOTS);
    assert!(!himl.contains(1));
    assert!(himl.contains((MAX_GALLERY_IMAGELIST_SLOTS + 10) as u64));

    drop(himl);
    let _ = std::fs::remove_dir_all(&dir);
}

#[cfg(windows)]
#[test]
fn native_ui_host_initializes_processes_events_and_cleans_up() {
    use super::host::{NativeUiHost, SystemPowerEvent, UiSystemHooks, WM_APP_UI_EVENT};
    use crate::config::types::{
        ActiveGpuBackend, AppConfig, GpuBackend, UiCommand, UiEvent, WgcCapabilities,
    };
    use core::ffi::c_void;
    use crossbeam_channel::bounded;
    use std::cell::Cell;
    use std::rc::Rc;
    use windows::Win32::Foundation::{HWND, LPARAM, WPARAM};
    use windows::Win32::UI::WindowsAndMessaging::{
        PBT_APMRESUMEAUTOMATIC, SendMessageW, WM_DISPLAYCHANGE, WM_HOTKEY, WM_POWERBROADCAST,
    };

    let dir = std::env::temp_dir().join(format!("mc_ui_host_test_{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&dir);
    std::fs::create_dir_all(&dir).unwrap();

    let (cmd_tx, cmd_rx) = bounded(16);
    let (ev_tx, ev_rx) = bounded(16);

    let power_resumed = Rc::new(Cell::new(false));
    let display_changed = Rc::new(Cell::new(false));
    let pr = Rc::clone(&power_resumed);
    let dc = Rc::clone(&display_changed);

    let cfg = AppConfig {
        gpu_backend: GpuBackend::Direct3D12,
        ..Default::default()
    };

    let host = NativeUiHost::new(
        cfg,
        dir.clone(),
        cmd_tx,
        ev_rx,
        UiSystemHooks {
            on_power_event: Some(Box::new(move |ev| {
                if ev == SystemPowerEvent::Resume {
                    pr.set(true);
                }
            })),
            on_display_change: Some(Box::new(move || dc.set(true))),
            on_window_lifecycle: None,
        },
    )
    .expect("NativeUiHost should initialize");

    assert_ne!(host.host_hwnd(), 0);
    let host_hwnd = HWND(host.host_hwnd() as *mut c_void);
    let notifier = host.notifier();

    ev_tx
        .send(UiEvent::CapabilitiesDetected(WgcCapabilities {
            wgc_supported: true,
            d3d11_supported: true,
            d3d12_supported: true,
            active_gpu_backend: ActiveGpuBackend::Direct3D12Hardware,
            ..Default::default()
        }))
        .unwrap();
    ev_tx
        .send(UiEvent::StatusChanged(CaptureStatus::Capturing))
        .unwrap();
    notifier.notify();

    unsafe {
        let _ = SendMessageW(host_hwnd, WM_APP_UI_EVENT, None, None);
        let _ = SendMessageW(host_hwnd, WM_HOTKEY, Some(WPARAM(1)), Some(LPARAM(0)));
        let _ = SendMessageW(
            host_hwnd,
            WM_POWERBROADCAST,
            Some(WPARAM(PBT_APMRESUMEAUTOMATIC as usize)),
            None,
        );
        let _ = SendMessageW(host_hwnd, WM_DISPLAYCHANGE, None, None);
    }
    host.drain_pending_events();

    assert_eq!(
        cmd_rx.try_recv().ok(),
        Some(UiCommand::ManualHotkeySnapshot)
    );
    assert!(power_resumed.get());
    assert!(display_changed.get());

    drop(host);
    let _ = std::fs::remove_dir_all(&dir);
}

#[test]
fn svg_app_icon_source_exists_and_is_pure_vector() {
    let svg_path = std::path::Path::new(env!("CARGO_MANIFEST_DIR"))
        .join("assets")
        .join("app.svg");
    let svg = std::fs::read_to_string(&svg_path).expect("assets/app.svg must exist and be UTF-8");
    assert!(
        svg.contains("<svg"),
        "assets/app.svg must contain <svg root"
    );
    assert!(
        svg.contains("viewBox=\"0 0 256 256\""),
        "assets/app.svg must use 256x256 viewBox"
    );
    assert!(
        !svg.contains("<text"),
        "assets/app.svg must avoid <text> elements for deterministic font-free rendering"
    );
}

#[cfg(windows)]
#[test]
fn load_app_icons_handles_module_without_panicking() {
    use super::win32_util::{APP_ICON_RESOURCE_ID, get_module_instance, load_app_icons};

    assert_eq!(APP_ICON_RESOURCE_ID, 1);
    let (_big, _small) = load_app_icons(get_module_instance());
}

#[test]
fn language_and_theme_config_defaults_and_legacy_toml_backcompat() {
    use crate::config::types::{AppConfig, Language, UiTheme};

    let def = AppConfig::default();
    assert_eq!(def.language, Language::ZhCn);
    assert_eq!(def.theme, UiTheme::System);
    assert!(def.show_main_window_on_startup);

    // Legacy TOML missing language/theme/show_main_window_on_startup must deserialize safely to zh-CN defaults.
    let legacy_toml = "schema_version = 1\nanalysis_hz = 5.0\n";
    let parsed: AppConfig = toml::from_str(legacy_toml).expect("legacy TOML should parse");
    assert_eq!(parsed.language, Language::ZhCn);
    assert_eq!(parsed.theme, UiTheme::System);
    assert!(parsed.show_main_window_on_startup);

    let en_cfg = AppConfig {
        language: Language::EnUs,
        theme: UiTheme::Dark,
        show_main_window_on_startup: false,
        ..Default::default()
    };
    let serialized = toml::to_string_pretty(&en_cfg).expect("serialize should succeed");
    assert!(serialized.contains("language = \"en-US\""));
    let roundtrip: AppConfig = toml::from_str(&serialized).expect("roundtrip should parse");
    assert_eq!(roundtrip.language, Language::EnUs);
    assert_eq!(roundtrip.theme, UiTheme::Dark);
    assert!(!roundtrip.show_main_window_on_startup);
}

#[cfg(windows)]
#[test]
fn win32_platform_bridge_and_cjk_fonts_initialize_cleanly() {
    use super::bridge::Win32PlatformBridge;
    use super::host::WM_APP_UI_EVENT;
    use super::workbench::install_chinese_fonts;
    use crate::config::types::{ActiveGpuBackend, Language};
    use core::ffi::c_void;
    use windows::Win32::Foundation::HWND;
    use windows::Win32::UI::WindowsAndMessaging::SendMessageW;

    let ctx = eframe::egui::Context::default();
    install_chinese_fonts(&ctx);

    let wake_count = std::rc::Rc::new(std::cell::Cell::new(0usize));
    let wc = std::rc::Rc::clone(&wake_count);
    let bridge = Win32PlatformBridge::new(Language::ZhCn, "Ctrl+Shift+S", true, move || {
        wc.set(wc.get() + 1);
    })
    .expect("Win32PlatformBridge should initialize");
    assert_ne!(bridge.hwnd(), 0);
    bridge.set_language(Language::EnUs);
    bridge.set_language(Language::ZhCn);
    bridge.set_status(CaptureStatus::Capturing);
    bridge.set_active_gpu(ActiveGpuBackend::Direct3D12Hardware);
    bridge.set_slide_count(3);

    // Regression: synchronous WM_APP_UI_EVENT + WM_TIMER must queue cleanly without RefCell
    // double-borrow panics, and prepare_for_quit must cleanly remove tray & hooks.
    unsafe {
        let hwnd = HWND(bridge.hwnd() as *mut c_void);
        let _ = SendMessageW(hwnd, WM_APP_UI_EVENT, None, None);
    }
    assert!(wake_count.get() >= 1);
    let events = bridge.take_pending_events();
    assert!(!events.is_empty());
    let _ = bridge.drain_lifecycle_events();
    bridge.prepare_for_quit();
    drop(bridge);
}

#[cfg(windows)]
#[test]
fn visible_gallery_window_handles_reentrant_updates_without_refcell_panic() {
    use super::dpi::ComApartmentGuard;
    use super::gallery::HistoryGalleryWindow;
    use crate::config::types::{
        AppKind, CaptureReason, NormalizedRoi, PixelFormat, RawImageFrame, RoiSource, SlideRecord,
    };
    use crate::session::SessionManager;
    use windows::Win32::UI::WindowsAndMessaging::{
        DispatchMessageW, MSG, PM_REMOVE, PeekMessageW, TranslateMessage,
    };

    let _com = ComApartmentGuard::new_sta().expect("ComApartmentGuard");
    let dir = std::env::temp_dir().join(format!("mc_ui_gallery_reentrant_{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&dir);
    std::fs::create_dir_all(&dir).unwrap();

    let mut mgr = SessionManager::new(&dir);
    let active = mgr
        .create_session(
            "Visible Reentrant Session",
            AppKind::Teams,
            NormalizedRoi::full(),
        )
        .unwrap();
    let sid = active.session_id().to_string();
    let frame = RawImageFrame {
        width: 64,
        height: 36,
        format: PixelFormat::Bgra8,
        data: vec![180; 64 * 36 * 4],
    };
    let rec1 = SlideRecord {
        slide_id: 1,
        index: 1,
        filename: "slide_0001.png".into(),
        thumbnail_filename: "thumb_0001.png".into(),
        width: 64,
        height: 36,
        captured_at_utc: "2026-12-10T10:00:00Z".into(),
        captured_mono_ms: 1000,
        blake3_hex: "abc".into(),
        phash: 1,
        capture_reason: CaptureReason::AutoSlideChange,
        roi_used: NormalizedRoi::full(),
        roi_source: RoiSource::FullFrameFallback,
        audio_offset_ms: None,
        reappearances: Vec::new(),
    };
    mgr.append_slide(rec1.clone(), &frame).unwrap();

    let gallery = HistoryGalleryWindow::new(dir.clone(), 8 * 1024 * 1024, |_act| {})
        .expect("HistoryGalleryWindow::new");
    // Showing the window forces ListView SendMessageW (LVM_SETITEMSTATE, LVM_SETITEMCOUNT) to
    // synchronously re-enter gallery_wnd_proc with LVN_ITEMCHANGED and LVN_GETDISPINFOW.
    gallery.show();
    gallery.refresh_from_disk();

    let mut rec2 = rec1.clone();
    rec2.slide_id = 2;
    rec2.index = 2;
    rec2.filename = "slide_0002.png".into();
    rec2.thumbnail_filename = "thumb_0002.png".into();
    mgr.append_slide(rec2.clone(), &frame).unwrap();
    gallery.on_slide_captured(&sid, rec2);
    gallery.on_slides_deleted(&sid, &[1]);

    unsafe {
        let mut msg = MSG::default();
        while PeekMessageW(&mut msg, None, 0, 0, PM_REMOVE).as_bool() {
            let _ = TranslateMessage(&msg);
            DispatchMessageW(&msg);
        }
    }

    gallery.hide();
    drop(gallery);
    let _ = std::fs::remove_dir_all(&dir);
}

#[test]
fn copy_utf16_z_truncated_preserves_surrogate_pairs_and_nul_termination() {
    use super::win32_util::copy_utf16_z_truncated;

    // "A🎉B" encodes in UTF-16 as [0x0041, 0xD83C, 0xDF89, 0x0042] (4 code units).
    // A 3-element buffer (limit=2 code units + NUL) cannot fit 'A' + surrogate pair (3 units),
    // so it must stop after 'A' instead of writing an unpaired high surrogate 0xD83C!
    let mut buf3 = [0xFFFFu16; 3];
    copy_utf16_z_truncated(&mut buf3, "A🎉B");
    assert_eq!(buf3[0], b'A' as u16);
    assert_eq!(buf3[1], 0);

    // A 4-element buffer (limit=3 code units + NUL) fits "A🎉\0" cleanly.
    let mut buf4 = [0xFFFFu16; 4];
    copy_utf16_z_truncated(&mut buf4, "A🎉B");
    assert_eq!(buf4[3], 0);
    assert_eq!(String::from_utf16(&buf4[..3]).unwrap(), "A🎉");

    // 1-element buffer only writes NUL; 0-element buffer does not panic.
    let mut buf1 = [0xFFFFu16; 1];
    copy_utf16_z_truncated(&mut buf1, "Hello");
    assert_eq!(buf1[0], 0);
    let mut buf0: [u16; 0] = [];
    copy_utf16_z_truncated(&mut buf0, "Hello");
}

#[cfg(windows)]
#[test]
fn floating_bar_drag_handle_and_dblclick_preserve_zero_focus_steal() {
    use core::ffi::c_void;
    use std::cell::Cell;
    use std::rc::Rc;
    use windows::Win32::Foundation::{HWND, LPARAM, WPARAM};
    use windows::Win32::UI::WindowsAndMessaging::{
        GetForegroundWindow, SendMessageW, WM_LBUTTONDBLCLK, WM_LBUTTONDOWN, WM_LBUTTONUP,
    };

    let fired = Rc::new(Cell::new(false));
    let fired_clone = Rc::clone(&fired);
    let bar = FloatingBar::new(false, move |_| fired_clone.set(true)).expect("FloatingBar::new");
    bar.set_target_window(None, Some([100, 100, 1200, 800]));

    let bar_hwnd = HWND(bar.hwnd() as *mut c_void);
    let fg_before = unsafe { GetForegroundWindow() };

    // Left-click and release on the far-left drag grip (x=12, y=18) must not fire any button
    // callback and must never steal foreground focus.
    let grip_lparam = LPARAM(((18 << 16) | 12) as isize);
    unsafe {
        let _ = SendMessageW(bar_hwnd, WM_LBUTTONDOWN, Some(WPARAM(1)), Some(grip_lparam));
        let _ = SendMessageW(bar_hwnd, WM_LBUTTONUP, Some(WPARAM(0)), Some(grip_lparam));
        let _ = SendMessageW(
            bar_hwnd,
            WM_LBUTTONDBLCLK,
            Some(WPARAM(1)),
            Some(grip_lparam),
        );
    }

    assert!(
        !fired.get(),
        "Dragging/double-clicking grip must not trigger action buttons"
    );
    let fg_after = unsafe { GetForegroundWindow() };
    assert_ne!(fg_after, bar_hwnd);
    if !fg_before.0.is_null() {
        assert_eq!(fg_after, fg_before);
    }
    drop(bar);
}

#[test]
fn lightbox_zoom_pan_clamping_and_step_navigation_invariants() {
    use super::workbench::{
        lightbox_clamp_pan, lightbox_fit_scale, lightbox_step_index, lightbox_zoom_at_point,
    };
    use eframe::egui::{Pos2, Vec2};

    let canvas = Vec2::new(1000.0, 600.0);
    let tex = Vec2::new(1920.0, 1080.0);
    let fit = lightbox_fit_scale(canvas, tex);
    let base_fit = tex * fit;
    assert!(base_fit.x <= canvas.x && base_fit.y <= canvas.y);

    // At fit zoom, image is smaller than canvas so pan clamps tightly to (0, 0).
    assert_eq!(
        lightbox_clamp_pan(Vec2::new(120.0, -80.0), canvas, base_fit),
        Vec2::ZERO
    );

    // Cursor-anchored 2× zoom keeps the pixel under the cursor pinned in place.
    let center = Pos2::new(500.0, 300.0);
    let anchor = Pos2::new(620.0, 260.0);
    let (z2, pan2) = lightbox_zoom_at_point(1.0, 2.0, Vec2::ZERO, center, anchor, canvas, base_fit);
    assert!((z2 - 2.0).abs() < 1e-4);
    assert!((pan2.x - (-120.0)).abs() < 1e-2);
    assert!((pan2.y - 40.0).abs() < 1e-2);

    // Extreme pan is clamped strictly so the slide can never be dragged off-screen.
    let clamped = lightbox_clamp_pan(Vec2::new(5000.0, -5000.0), canvas, base_fit * 2.0);
    let max_x = ((base_fit.x * 2.0 - canvas.x) * 0.5).max(0.0);
    let max_y = ((base_fit.y * 2.0 - canvas.y) * 0.5).max(0.0);
    assert!((clamped.x - max_x).abs() < 1e-4);
    assert!((clamped.y + max_y).abs() < 1e-4);

    // Step navigation clamps cleanly at first/last slide and returns None on no-op.
    assert_eq!(lightbox_step_index(0, 5, -1), None);
    assert_eq!(lightbox_step_index(0, 5, 1), Some(1));
    assert_eq!(lightbox_step_index(4, 5, 1), None);
    assert_eq!(lightbox_step_index(4, 5, -1), Some(3));
    assert_eq!(lightbox_step_index(0, 0, 1), None);
}
