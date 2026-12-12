use super::*;
use eframe::App;

fn sample_window() -> WindowIdentity {
    WindowIdentity {
        hwnd: 123,
        pid: 42,
        process_start_time_100ns: 1,
        exe_path: "wemeetapp.exe".into(),
        exe_name: "wemeetapp.exe".into(),
        class_name: "TXGuiFoundation".into(),
        title: "腾讯会议 - 产品设计周会".into(),
        rect: [0, 0, 1920, 1080],
        dpi: 96,
        ex_style: 0,
        is_tool_window: false,
        is_cloaked: false,
        is_visible: true,
        is_minimized: false,
    }
}

fn test_app(dir: &Path) -> MeetingCaptureWorkbenchApp {
    let ctx = egui::Context::default();
    let config = AppConfig::default();
    let orchestrator = AppOrchestrator::new(config.clone(), dir).unwrap();
    let app =
        MeetingCaptureWorkbenchApp::prepare(&ctx, config, dir.to_owned(), orchestrator).unwrap();
    let mut st = app.state.borrow_mut();
    let mut windows = vec![sample_window()];
    for (i, (exe, title)) in [
        ("POWERPNT.EXE", "产品规划与版本演示.pptx"),
        ("msedge.exe", "项目资料库 - Microsoft Edge"),
        ("Acrobat.exe", "季度报告.pdf"),
        ("EXCEL.EXE", "产品需求汇总.xlsx"),
    ]
    .into_iter()
    .enumerate()
    {
        windows.push(WindowIdentity {
            hwnd: i as isize + 200,
            exe_name: exe.into(),
            exe_path: exe.into(),
            title: title.into(),
            class_name: "Other".into(),
            ..sample_window()
        });
    }
    st.set_candidates(windows);
    st.show_other_windows = Some(true);
    drop(st);
    app
}

fn render(app: &mut MeetingCaptureWorkbenchApp, w: f32, h: f32) -> egui::FullOutput {
    let ctx = app.state.borrow().egui_ctx.clone();
    let input = egui::RawInput {
        screen_rect: Some(Rect::from_min_size(Pos2::ZERO, Vec2::new(w, h))),
        ..Default::default()
    };
    ctx.run(input, |ctx| {
        app.update(ctx, &mut eframe::Frame::_new_kittest())
    })
}

#[test]
fn minimum_window_shows_capture_actions_in_both_languages() {
    let mut app = test_app(&std::env::temp_dir().join("mc-layout-no-io"));
    for (lang, theme) in [
        (Language::ZhCn, UiTheme::Light),
        (Language::EnUs, UiTheme::Dark),
    ] {
        {
            let mut st = app.state.borrow_mut();
            st.config.language = lang;
            st.config.theme = theme;
            st.draft_config = st.config.clone();
        }
        let _ = render(&mut app, 840., 560.);
        let frame = render(&mut app, 840., 560.);
        let labels: Vec<_> = frame
            .shapes
            .iter()
            .filter_map(|clipped| {
                if let egui::Shape::Text(text) = &clipped.shape {
                    Some((text.galley.text(), text.visual_bounding_rect()))
                } else {
                    None
                }
            })
            .collect();
        let strings = tr(lang);
        for label in [
            strings.btn_start_capture,
            strings.btn_open_folder,
            strings.btn_crosshair_pick,
            strings.btn_refresh_windows,
        ] {
            let rect = labels
                .iter()
                .find(|(text, _)| *text == label)
                .unwrap_or_else(|| panic!("Missing {label}"))
                .1;
            assert!(
                rect.left() > 188. && rect.right() <= 840. && rect.bottom() < 525.,
                "{label} outside window: {rect:?}"
            );
        }
    }
}

#[test]
fn failed_session_load_preserves_previous_selection() {
    let app = test_app(&std::env::temp_dir().join("mc-missing-session"));
    let mut st = app.state.borrow_mut();
    st.selected_session_id = Some("original".into());
    st.displayed_slides.push(SlideRecord {
        slide_id: 6,
        ..Default::default()
    });
    st.preview_slide_id = Some(6);
    st.selected_slide_ids.insert(6);
    assert!(!st.load_session_slides("../missing"));
    assert_eq!(st.selected_session_id.as_deref(), Some("original"));
    assert_eq!(st.preview_slide_id, Some(6));
    assert_eq!(st.displayed_slides.len(), 1);
    assert!(st.selected_slide_ids.contains(&6));
    assert!(st.toast.as_ref().unwrap().is_error);
}

#[path = "render_tests.rs"]
mod render_tests;

#[test]
fn changing_slides_cues_marker_once_and_leaves_unmarked_slides_alone() {
    let mut app = test_app(&std::env::temp_dir().join("mc-layout-transport"));
    let ctx = app.state.borrow().egui_ctx.clone();
    let pal = app.sync_theme(&ctx, UiTheme::Light);
    let mut st = app.state.borrow_mut();
    st.player = Some(crate::audio::player::Player::new(Path::new("."), 10_000));
    st.displayed_slides = [(1, Some(3100)), (2, Some(6000)), (3, None)]
        .map(|(slide_id, audio_offset_ms)| SlideRecord {
            slide_id,
            audio_offset_ms,
            ..Default::default()
        })
        .to_vec();
    let mut draw = |id: u64, seek: Option<u64>| {
        st.preview_slide_id = Some(id);
        if let Some(ms) = seek {
            st.player.as_mut().unwrap().seek(ms).unwrap();
        }
        let _ = ctx.run(Default::default(), |ctx| {
            egui::CentralPanel::default()
                .show(ctx, |ui| audio_controls::transport(ui, &mut st, &pal));
        });
        st.player.as_ref().unwrap().position()
    };
    assert_eq!(draw(1, None), 3100);
    assert_eq!(draw(1, Some(4010)), 4010);
    assert_eq!(draw(2, None), 6000);
    assert_eq!(draw(3, None), 6000);
}

#[test]
fn floating_bar_settings_click_save_and_quick_switch_preserve_draft() {
    let dir = std::env::temp_dir().join(format!(
        "mc-bar-settings-{}-{}",
        std::process::id(),
        chrono::Utc::now().timestamp_micros()
    ));
    let mut app = test_app(&dir);
    let ctx = app.state.borrow().egui_ctx.clone();
    app.state.borrow_mut().active_tab = WorkbenchTab::Settings;
    click(&mut app, &ctx, "精简");
    assert!(app.state.borrow().draft_config.floating_bar.compact);
    assert!(!app.state.borrow().config.floating_bar.compact);
    click(&mut app, &ctx, "切到其他应用时隐藏");
    click(&mut app, &ctx, "在远控和共享屏幕中显示");
    click(&mut app, &ctx, "保存设置");
    let saved = AppConfig::load_from_dir(&dir).unwrap();
    assert!(saved.floating_bar.compact && saved.auto_hide_bar_in_background);
    assert!(!saved.floating_bar.visible_in_screen_share);
    {
        let mut st = app.state.borrow_mut();
        st.bound_target = Some(sample_window());
        st.active_tab = WorkbenchTab::Workspace;
        st.draft_config.floating_bar.background = [81, 99, 71];
        st.settings_dirty = true;
    }
    click(&mut app, &ctx, "悬浮窗 · 精简");
    click(&mut app, &ctx, "在远控和共享屏幕中显示");
    assert!(
        AppConfig::load_from_dir(&dir)
            .unwrap()
            .floating_bar
            .visible_in_screen_share
    );
    // Checkboxes keep the popup open. Dismiss it outside before choosing a mode.
    click(&mut app, &ctx, "采集工作台");
    click(&mut app, &ctx, "悬浮窗 · 精简");
    click(&mut app, &ctx, "关闭");
    assert!(!AppConfig::load_from_dir(&dir).unwrap().floating_bar.enabled);
    click(&mut app, &ctx, "悬浮窗 · 关闭");
    click(&mut app, &ctx, "完整");
    let config = AppConfig::load_from_dir(&dir).unwrap();
    assert!(config.floating_bar.enabled && !config.floating_bar.compact);
    assert_eq!(
        config.floating_bar.background,
        saved.floating_bar.background
    );
    assert_eq!(
        app.state.borrow().draft_config.floating_bar.background,
        [81, 99, 71]
    );
    drop(app);
    std::fs::remove_dir_all(dir).unwrap();
}

#[test]
fn target_translations_do_not_repaint_or_enqueue_workbench_commands() {
    let app = test_app(&std::env::temp_dir().join("mc-geometry-no-io"));
    let mut st = app.state.borrow_mut();
    st.bound_target = Some(sample_window());
    for x in 1..=100 {
        assert!(!st.apply_target_geometry(123, 42, [x, 20, x + 1920, 1100], 96));
    }
    assert!(!st.pump_orchestrator_and_events());
    assert!(!st.apply_target_geometry(123, 101, [0; 4], 144));
    assert_eq!(
        st.bound_target.as_ref().unwrap().rect,
        [100, 20, 2020, 1100]
    );
    assert!(st.apply_target_geometry(123, 42, [100, 20, 1720, 1100], 96));
    assert!(st.apply_target_geometry(123, 42, [100, 20, 1720, 1100], 144));
}

fn click(
    app: &mut MeetingCaptureWorkbenchApp,
    ctx: &egui::Context,
    label: &str,
) -> Vec<ViewportCommand> {
    let mut run = |events| {
        let raw = egui::RawInput {
            screen_rect: Some(Rect::from_min_size(Pos2::ZERO, Vec2::new(840., 780.))),
            events,
            ..Default::default()
        };
        ctx.run(raw, |ctx| {
            app.update(ctx, &mut eframe::Frame::_new_kittest())
        })
    };
    run(Vec::new());
    let frame = run(Vec::new());
    let pos = frame
        .shapes
        .iter()
        .find_map(|s| {
            if let egui::Shape::Text(t) = &s.shape
                && t.galley.text() == label
            {
                return Some(t.visual_bounding_rect().center());
            }
            None
        })
        .unwrap_or_else(|| panic!("Missing control {label}"));
    let mut commands = Vec::new();
    for pressed in [true, false] {
        let mut out = run(vec![
            egui::Event::PointerMoved(pos),
            egui::Event::PointerButton {
                pos,
                button: egui::PointerButton::Primary,
                pressed,
                modifiers: Default::default(),
            },
        ]);
        commands.append(
            &mut out
                .viewport_output
                .get_mut(&egui::ViewportId::ROOT)
                .unwrap()
                .commands,
        );
    }
    commands
}

#[test]
#[ignore = "Uses a Windows taskbar and live WGC windows"]
fn background_capture_continues_behind_another_window_without_egui_frames() {
    use crate::capture::DummyWin32Window;
    use crate::window::{Win32WindowEnumerator, WindowEnumerator};
    use windows::Win32::Foundation::HWND;
    use windows::Win32::UI::WindowsAndMessaging::{
        DispatchMessageW, GW_HWNDPREV, GetWindow, IsIconic, PM_REMOVE, PeekMessageW,
        TranslateMessage,
    };
    let _com = ComApartmentGuard::new_sta().unwrap();
    let root = PathBuf::from("target/ui-review").join(format!(
        "background-{}-{}",
        std::process::id(),
        chrono::Utc::now().timestamp_micros()
    ));
    std::fs::create_dir_all(&root).unwrap();
    let cover = DummyWin32Window::spawn(880, 640);
    let target = DummyWin32Window::spawn(800, 600);
    target.slide(1);
    let enumerator = Win32WindowEnumerator::new();
    let win = enumerator.query_window(target.hwnd).unwrap().unwrap();
    let ctx = egui::Context::default();
    let cc = eframe::CreationContext::_new_kittest(ctx.clone());
    let config = AppConfig {
        hotkey: "Ctrl+Alt+F10".into(),
        auto_hide_bar_in_background: false,
        stability_wait_ms: 400,
        analysis_hz: 6.0,
        ..AppConfig::default()
    };
    let orch = AppOrchestrator::new(config.clone(), &root).unwrap();
    let mut app = MeetingCaptureWorkbenchApp::new(&cc, config, root.clone(), orch).unwrap();
    {
        let mut st = app.state.borrow_mut();
        st.orchestrator.set_exclude_self_pid(false);
        st.send_cmd(UiCommand::BindWindow(win.clone()));
        st.pump_orchestrator_and_events();
    }
    // Leave only the same native message pump that runs with a hidden viewport.
    let pump_until = |ready: &dyn Fn() -> bool| {
        let limit = Instant::now() + Duration::from_secs(7);
        loop {
            unsafe {
                let mut msg = Default::default();
                while PeekMessageW(&mut msg, None, 0, 0, PM_REMOVE).as_bool() {
                    let _ = TranslateMessage(&msg);
                    DispatchMessageW(&msg);
                }
            }
            if ready() {
                break;
            }
            assert!(Instant::now() < limit, "background operation timed out");
            std::thread::sleep(Duration::from_millis(10));
        }
    };
    let state = app.state.clone();
    pump_until(&|| state.borrow().active_session_slide_count == 1);
    let was_bound = state.borrow().recent_session_id.clone();
    let commands = click(&mut app, &ctx, "后台采集");
    assert!(
        commands
            .iter()
            .any(|v| matches!(v, ViewportCommand::Visible(false)))
    );
    assert!(
        !state.borrow().window_visible,
        "{}",
        state.borrow().toast.as_ref().map_or("", |t| &t.text)
    );
    let raw = HWND(target.hwnd as *mut _);
    pump_until(&|| {
        let mut prev = raw;
        for _ in 0..512 {
            let Ok(next) = (unsafe { GetWindow(prev, GW_HWNDPREV) }) else {
                break;
            };
            if next.0 as isize == cover.hwnd {
                return true;
            }
            prev = next;
        }
        false
    });
    assert!(!unsafe { IsIconic(raw).as_bool() });
    assert_eq!(
        enumerator.query_window(target.hwnd).unwrap().unwrap().rect,
        win.rect
    );
    target.slide(2);
    pump_until(&|| state.borrow().active_session_slide_count >= 2);
    assert!(!state.borrow().window_visible);
    assert_eq!(state.borrow().recent_session_id, was_bound);
    assert_eq!(state.borrow().status, CaptureStatus::Capturing);
    {
        let st = state.borrow();
        let dir = st.recent_session_dir.as_ref().unwrap().join("slides");
        let center = |page: &SlideRecord| {
            let image = decode_png_to_rgba(&dir.join(&page.filename)).unwrap();
            let index = ((image.height / 2 * image.width + image.width / 2) * 4) as usize;
            image.data[index]
        };
        assert!(
            center(&st.recent_slides[1]) > 210,
            "first slide should be bright"
        );
        assert!(
            center(&st.recent_slides[0]) < 60,
            "background slide should be dark, not the cover window"
        );
    }
    state.borrow_mut().send_cmd(UiCommand::ManualSnapshot);
    pump_until(&|| state.borrow().active_session_slide_count >= 3);
    assert_eq!(
        state.borrow().recent_slides[0].capture_reason,
        crate::CaptureReason::ManualUiButton
    );
    println!(
        "[BACKGROUND] target behind cover, same session, second slide and manual snapshot received with no workbench rendering"
    );
    state.borrow_mut().send_cmd(UiCommand::StopCapture);
    pump_until(&|| state.borrow().status == CaptureStatus::Idle);
    drop(app);
    drop(state);
    std::fs::remove_dir_all(root).unwrap();
}
