use super::*;
use windows::Win32::Graphics::Gdi::{
    BITMAPINFO, BITMAPINFOHEADER, CreateCompatibleDC, CreateDIBSection, DIB_RGB_COLORS, DeleteDC,
    GdiFlush, GetPixel,
};
use windows::Win32::UI::WindowsAndMessaging::{
    GetLayeredWindowAttributes, GetWindowDisplayAffinity, SW_SHOWMINNOACTIVE, SendMessageW,
    WDA_EXCLUDEFROMCAPTURE, WS_OVERLAPPEDWINDOW,
};
use windows::core::w;

struct Target(HWND);
impl Drop for Target {
    fn drop(&mut self) {
        unsafe {
            let _ = DestroyWindow(self.0);
        }
    }
}

fn width(hwnd: HWND) -> i32 {
    let mut rc = RECT::default();
    unsafe {
        GetWindowRect(hwnd, &mut rc).unwrap();
    }
    rc.right - rc.left
}

#[test]
fn floating_bar_can_switch_modes_while_bound_and_recover_missed_events() {
    let target = Target(unsafe {
        CreateWindowExW(
            Default::default(),
            w!("STATIC"),
            w!("MeetingCapture test target"),
            WS_OVERLAPPEDWINDOW,
            40,
            40,
            930,
            520,
            None,
            None,
            None,
            None,
        )
        .unwrap()
    });
    unsafe {
        let _ = ShowWindow(target.0, SW_SHOWNOACTIVATE);
    }
    let clicked = Rc::new(Cell::new(None));
    let sink = clicked.clone();
    let bar = FloatingBar::new(false, move |a| sink.set(Some(a))).unwrap();
    let style = FloatingBarSettings::default();
    let disabled = FloatingBarSettings {
        enabled: false,
        ..style
    };
    let compact = FloatingBarSettings {
        compact: true,
        transparency: 35,
        background: [219, 241, 253],
        ..style
    };
    bar.apply_settings(disabled, false);
    bar.set_target_window(
        Some(target.0.0 as isize),
        get_extended_frame_bounds(target.0),
    );
    bar.set_status(CaptureStatus::Capturing);
    bar.refresh_from_target_hwnd();
    assert!(!bar.is_visible());

    bar.apply_settings(style, false);
    assert!(bar.is_visible());
    let full_width = width(bar.hwnd);
    assert!(
        bar.button_center_client(FloatingBarAction::SelectRoi)
            .is_some()
    );
    bar.apply_settings(compact, false);
    assert!(bar.is_visible() && width(bar.hwnd) < full_width);
    assert!(
        bar.button_center_client(FloatingBarAction::SelectRoi)
            .is_none()
    );
    let mut alpha = 0;
    let mut affinity = 0;
    unsafe {
        GetLayeredWindowAttributes(bar.hwnd, None, Some(&mut alpha), None).unwrap();
        GetWindowDisplayAffinity(bar.hwnd, &mut affinity).unwrap();
    }
    assert_eq!(alpha, 166);
    assert_eq!(
        affinity, WDA_NONE.0,
        "Existing configs must work for remote viewers"
    );
    // This switch changes only the display affinity, without recreating the
    // HWND, changing transparency, reselecting or restarting capture.
    let local_only = FloatingBarSettings {
        visible_in_screen_share: false,
        ..compact
    };
    bar.apply_settings(local_only, false);
    assert_eq!(
        crate::window::get_window_display_affinity(bar.hwnd()),
        Some(WDA_EXCLUDEFROMCAPTURE.0)
    );
    bar.apply_settings(
        FloatingBarSettings {
            transparency: 18,
            ..local_only
        },
        false,
    );
    assert_eq!(
        crate::window::get_window_display_affinity(bar.hwnd()),
        Some(WDA_EXCLUDEFROMCAPTURE.0)
    );
    let (x, y) = bar
        .button_center_client(FloatingBarAction::ManualSnapshot)
        .unwrap();
    let pos = LPARAM(((y << 16) | x) as isize);
    unsafe {
        let _ = SendMessageW(bar.hwnd, WM_LBUTTONDOWN, Some(WPARAM(1)), Some(pos));
        let _ = SendMessageW(bar.hwnd, WM_LBUTTONUP, Some(WPARAM(0)), Some(pos));
    }
    assert_eq!(clicked.get(), Some(FloatingBarAction::ManualSnapshot));
    bar.set_recording(crate::AudioMode::SystemAndMic);
    let badge = bar.state.borrow().status_badge(&BarColors::new(compact));
    assert_eq!(badge.0, "混录中");

    bar.set_temporarily_hidden(true);
    bar.apply_settings(
        FloatingBarSettings {
            visible_in_screen_share: false,
            ..style
        },
        false,
    );
    bar.refresh_from_target_hwnd();
    assert!(!bar.is_visible());
    bar.set_temporarily_hidden(false);
    assert!(bar.is_visible());
    assert_eq!(width(bar.hwnd), full_width);
    unsafe {
        GetWindowDisplayAffinity(bar.hwnd, &mut affinity).unwrap();
        assert_eq!(affinity, WDA_EXCLUDEFROMCAPTURE.0);
        GetLayeredWindowAttributes(bar.hwnd, None, Some(&mut alpha), None).unwrap();
        assert_eq!(alpha, style.alpha());
    }
    bar.apply_settings(style, false);
    assert_eq!(
        crate::window::get_window_display_affinity(bar.hwnd()),
        Some(WDA_NONE.0)
    );
    unsafe {
        let _ = ShowWindow(target.0, SW_SHOWMINNOACTIVE);
    }
    bar.refresh_from_target_hwnd();
    assert!(!bar.is_visible());
    unsafe {
        let _ = ShowWindow(target.0, SW_SHOWNOACTIVATE);
    }
    bar.refresh_from_target_hwnd();
    assert!(bar.is_visible());
    bar.hide();
    bar.refresh_from_target_hwnd();
    assert!(bar.is_visible(), "Lost show notification should self-heal");
    assert_eq!(
        crate::window::get_window_display_affinity(bar.hwnd()),
        Some(WDA_NONE.0)
    );
    bar.apply_settings(disabled, false);
    bar.set_temporarily_hidden(true);
    bar.set_temporarily_hidden(false);
    bar.on_target_moved([30, 30, 1000, 600], 96, true, false);
    assert!(!bar.is_visible());
    bar.set_target_window(None, None);
    bar.apply_settings(style, false);
    bar.on_target_moved([30, 30, 1000, 600], 96, true, false);
    assert!(
        !bar.is_visible(),
        "A stale move cannot reattach a closed target"
    );
}

#[test]
fn floating_bar_background_policy_respects_explicit_visibility() {
    let bar = FloatingBar::new(true, |_| {}).unwrap();
    let rect = [100, 100, 1100, 700];
    bar.set_target_window(None, Some(rect));
    bar.on_target_moved(rect, 96, true, false);
    assert!(bar.is_visible());
    bar.on_target_moved(rect, 96, false, false);
    assert!(!bar.is_visible());
    bar.set_auto_hide_in_background(false);
    assert!(bar.is_visible());
    bar.set_background_hidden(true);
    bar.set_temporarily_hidden(true);
    bar.set_temporarily_hidden(false);
    bar.on_target_moved(rect, 96, false, false);
    assert!(
        !bar.is_visible(),
        "finishing a selection must not leave background mode"
    );
    bar.set_background_hidden(false);
    assert!(bar.is_visible());
    bar.on_target_moved(rect, 96, true, true);
    assert!(!bar.is_visible());
}

#[test]
fn floating_bar_native_paint_uses_custom_rgb_and_contrasting_text() {
    let bar = FloatingBar::new(false, |_| {}).unwrap();
    bar.set_status(CaptureStatus::Capturing);
    for (compact, background, lang) in [
        (false, [29, 38, 53], Language::ZhCn),
        (true, [233, 245, 255], Language::EnUs),
        (true, [14, 104, 98], Language::ZhCn),
    ] {
        let style = FloatingBarSettings {
            compact,
            background,
            ..Default::default()
        };
        bar.apply_settings(style, false);
        bar.set_language(lang);
        let st = bar.state.borrow();
        let (w, h) = st.layout().size;
        let info = BITMAPINFO {
            bmiHeader: BITMAPINFOHEADER {
                biSize: std::mem::size_of::<BITMAPINFOHEADER>() as u32,
                biWidth: w,
                biHeight: -h,
                biPlanes: 1,
                biBitCount: 32,
                ..Default::default()
            },
            ..Default::default()
        };
        let mut bits = std::ptr::null_mut();
        let surface = unsafe {
            // The bitmap is local to this test. No desktop pixels are read.
            let dc = CreateCompatibleDC(None);
            let bitmap =
                CreateDIBSection(Some(dc), &info, DIB_RGB_COLORS, &mut bits, None, 0).unwrap();
            let old = SelectObject(dc, bitmap.into());
            draw_bar(
                dc,
                &st,
                RECT {
                    left: 0,
                    top: 0,
                    right: w,
                    bottom: h,
                },
            );
            let _ = GdiFlush();
            let pixel = GetPixel(dc, w / 2, 2);
            SelectObject(dc, old);
            let _ = DeleteObject(bitmap.into());
            let _ = DeleteDC(dc);
            pixel
        };
        assert_eq!(surface, color(background));
        assert_eq!(BarColors::new(style).text[0] < 128, background[0] > 200);
    }
}

#[test]
fn floating_bar_docks_outside_the_slide_when_space_allows() {
    for dpi in [96, 120, 144, 192] {
        for compact in [false, true] {
            let size = BarLayout::new(compact).size;
            let work = [-1920, 0, 0, 1080];
            let dock = |target| compute_bar_rect_with_offset(target, work, size, dpi, None);
            let above = dock([-1740, 150, -120, 900]);
            assert!(above[3] < 150 && above[1] >= 0);
            let below = dock([-1740, 0, -120, 820]);
            assert!(below[1] > 820 && below[3] <= 1080);
            let full = dock(work);
            assert!(full[1] >= 0 && full[3] < 100 && full[2] <= -160);
        }
    }
}
