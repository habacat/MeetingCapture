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

fn wait_for_session(st: &mut SharedState) {
    let start = Instant::now();
    while st.library.pending() {
        st.finish_session_load();
        assert!(start.elapsed() < Duration::from_secs(5));
        std::thread::sleep(Duration::from_millis(1));
    }
}

#[test]
fn full_event_queue_recovers_recent_pages_after_capture_delete_and_stop() {
    use crate::app::{SaveSlideTask, UI_EVENT_CHANNEL_CAP};
    let root = std::env::temp_dir().join(format!(
        "mc-backpressure-{}-{}",
        std::process::id(),
        chrono::Utc::now().timestamp_micros()
    ));
    let app = test_app(&root);
    let (ctx, writer) = app.state.borrow().orchestrator.writer_fixture();
    let timeout = Duration::from_secs(8);
    let fill = || {
        for _ in 0..UI_EVENT_CHANNEL_CAP {
            ctx.ui_event_tx
                .try_send(UiEvent::TargetMoved {
                    rect: [0; 4],
                    dpi: 96,
                    is_foreground: false,
                    is_minimized: false,
                })
                .unwrap();
        }
        assert!(ctx.ui_event_tx.is_full());
    };
    let checkpoint = || {
        let (tx, rx) = crossbeam_channel::bounded(1);
        writer.send(SaveSlideTask::ExportCheckpoint(tx)).unwrap();
        rx.recv_timeout(timeout).unwrap()
    };
    let drain = || {
        app.state.borrow_mut().pump_orchestrator_and_events();
        checkpoint(); // the writer's snapshot must now be in the UI queue
        let mut st = app.state.borrow_mut();
        st.pump_orchestrator_and_events();
        wait_for_session(&mut st);
    };
    fill();
    let generation = ctx.shared.begin_new_generation(false);
    ctx.shared
        .update_for_generation(generation, &ctx.ui_event_tx, |_| {
            Some(CaptureStatus::Capturing)
        });
    writer
        .send(SaveSlideTask::CreateSession {
            generation,
            audio: AudioMode::Off,
            language: Language::ZhCn,
            meeting_name: "snapshot".into(),
            app_kind: crate::AppKind::Unknown,
            roi: NormalizedRoi::full(),
        })
        .unwrap();
    for slide_id in 1..=14 {
        writer
            .send(SaveSlideTask::SaveNewSlide {
                generation,
                record: SlideRecord {
                    slide_id,
                    ..Default::default()
                },
                frame: crate::RawImageFrame {
                    width: 4,
                    height: 3,
                    format: crate::PixelFormat::Rgba8,
                    data: vec![255; 48],
                },
            })
            .unwrap();
    }
    let session_id = checkpoint().unwrap();
    drain();
    {
        let st = app.state.borrow();
        assert_eq!(st.status, CaptureStatus::Capturing);
        assert_eq!(st.active_session_slide_count, 14);
        assert_eq!(st.displayed_slides.len(), 14);
        assert_eq!(st.recent_session_id.as_ref(), Some(&session_id));
        assert!(
            st.recent_slides
                .iter()
                .map(|s| s.slide_id)
                .eq((3..=14).rev())
        );
    }
    fill();
    writer
        .send(SaveSlideTask::DeleteSlides {
            session_id,
            slide_ids: vec![12, 14],
        })
        .unwrap();
    ctx.shared.stop_active_generation(&ctx.ui_event_tx, true);
    writer.send(SaveSlideTask::CompleteActiveSession).unwrap();
    assert!(checkpoint().is_none());
    drain();
    {
        let st = app.state.borrow();
        assert_eq!(st.status, CaptureStatus::Idle);
        assert_eq!(st.active_session_slide_count, 0);
        assert_eq!(st.displayed_slides.len(), 12);
        assert!(
            st.recent_slides
                .iter()
                .map(|s| s.slide_id)
                .eq((1..=13).rev().filter(|id| *id != 12))
        );
    }
    drop(app);
    std::fs::remove_dir_all(root).unwrap();
}

#[test]
fn tray_export_uses_writer_order_even_when_the_gallery_is_stale() {
    let root = std::env::temp_dir().join(format!(
        "mc-tray-lookup-{}-{}",
        std::process::id(),
        chrono::Utc::now().timestamp_micros()
    ));
    let mut mgr = SessionManager::new(&root);
    let mut ids = Vec::new();
    for name in ["older", "newer"] {
        let session = mgr
            .create_session(name, crate::AppKind::Unknown, NormalizedRoi::full())
            .unwrap();
        mgr.append_slide(
            SlideRecord {
                slide_id: 1,
                ..Default::default()
            },
            &crate::RawImageFrame {
                width: 2,
                height: 2,
                format: crate::PixelFormat::Rgba8,
                data: vec![255; 16],
            },
        )
        .unwrap();
        mgr.complete_active_session().unwrap();
        ids.push(session.manifest.session_id);
    }
    let list = mgr.list_sessions().unwrap();
    let latest = list[0].session_id.clone();
    let previous = list[1].session_id.clone();
    let app = test_app(&root);
    {
        let mut st = app.state.borrow_mut();
        let (_, tx) = st.orchestrator.writer_fixture();
        st.sessions = list;
        tx.send(crate::app::SaveSlideTask::DeleteSlides {
            session_id: latest,
            slide_ids: vec![1],
        })
        .unwrap();
        st.tray_export = TrayExport::Requested;
        let deadline = Instant::now() + Duration::from_secs(4);
        let req = loop {
            if let Some(req) = st.poll_tray_export() {
                break req;
            }
            assert!(Instant::now() < deadline);
            std::thread::sleep(Duration::from_millis(1));
        };
        assert_eq!(req.session_ids, [previous]);
        assert!(st.poll_tray_export().is_none());
        let (reply, rx) = crossbeam_channel::bounded(1);
        tx.send(crate::app::SaveSlideTask::ResolveFolder {
            session_id: Some(ids[0].clone()),
            reply,
        })
        .unwrap();
        assert_eq!(
            rx.recv_timeout(Duration::from_secs(4)).unwrap().unwrap(),
            mgr.sessions_dir().join(&ids[0])
        );
        assert!(mgr.folder_to_open(Some("missing")).is_err());
        assert!(!mgr.sessions_dir().join("missing").exists());
        let copy = mgr.sessions_dir().join("backup");
        std::fs::create_dir(&copy).unwrap();
        std::fs::copy(
            mgr.sessions_dir()
                .join(&req.session_ids[0])
                .join("session.json"),
            copy.join("session.json"),
        )
        .unwrap();
        let (reply, rx) = crossbeam_channel::bounded(1);
        tx.send(crate::app::SaveSlideTask::LatestExportable(reply))
            .unwrap();
        assert!(rx.recv_timeout(Duration::from_secs(4)).unwrap().is_err());
    }
    drop(app);
    std::fs::remove_dir_all(root).unwrap();
}

#[test]
fn late_slide_does_not_revive_the_idle_counter_or_hide_earlier_export_results() {
    let app = test_app(&std::env::temp_dir().join("mc-late-event-no-io"));
    let mut st = app.state.borrow_mut();
    let (ctx, _) = st.orchestrator.writer_fixture();
    for event in [
        UiEvent::StatusChanged(CaptureStatus::Idle),
        UiEvent::SlideCaptured {
            session_id: "just-stopped".into(),
            slide: SlideRecord {
                slide_id: 3,
                ..Default::default()
            },
        },
        UiEvent::ExportCompleted {
            output_path: "first.pdf".into(),
            page_count: 2,
        },
        UiEvent::ExportFailed("full disk".into()),
        UiEvent::ExportCompleted {
            output_path: "last.pdf".into(),
            page_count: 1,
        },
    ] {
        ctx.shared.emit_ui_event(&ctx.ui_event_tx, event);
    }
    st.pump_orchestrator_and_events();
    assert_eq!(st.active_session_slide_count, 0);
    assert_eq!(st.recent_slides[0].slide_id, 3);
    assert_eq!(st.export_feedback.len(), 3);
    assert_eq!(st.export_feedback[0].as_ref().unwrap().page_count, 2);
    assert_eq!(st.export_feedback[1].as_ref().unwrap_err(), "full disk");
    assert_eq!(st.export_feedback[2].as_ref().unwrap().page_count, 1);
}

#[test]
fn copied_meeting_interrupts_preview_and_cleanup_until_the_backup_moves() {
    let root = std::env::temp_dir().join(format!(
        "mc-copy-conflict-{}-{}",
        std::process::id(),
        chrono::Utc::now().timestamp_micros()
    ));
    let mut mgr = SessionManager::new(&root);
    let original = mgr
        .create_session("Demo", crate::AppKind::Unknown, NormalizedRoi::full())
        .unwrap();
    mgr.complete_active_session().unwrap();
    let id = original.session_id();
    let app = test_app(&root);
    {
        let mut st = app.state.borrow_mut();
        st.reload_sessions(mgr.list_sessions().unwrap());
        wait_for_session(&mut st);
        assert_eq!(st.selected_session_id.as_deref(), Some(id));
        st.request_session(id, true, None);
        st.recent_session_id = Some(id.to_owned());
        let copy = mgr.sessions_dir().join("other");
        std::fs::create_dir(&copy).unwrap();
        std::fs::copy(&original.manifest_path, copy.join("session.json")).unwrap();
        st.reload_sessions(mgr.list_sessions().unwrap());
        wait_for_session(&mut st);
        assert_eq!(st.sessions.len(), 2);
        assert!(st.selected_session_id.is_none());
        assert!(st.recent_session_dir.is_none());
        st.load_session_slides(id);
        assert!(!st.library.pending());
        assert!(st.toast.as_ref().is_some_and(|t| t.is_error));
        assert!(mgr.folder_to_open(Some(id)).is_err());
        assert_eq!(mgr.folder_to_open(None).unwrap(), mgr.sessions_dir());
        assert!(mgr.load_session(id).is_err());
        assert_eq!(mgr.clean_empty_sessions().unwrap(), 0);
        assert!(original.manifest_path.exists());
        std::fs::rename(copy, root.join("backup")).unwrap();
        st.reload_sessions(mgr.list_sessions().unwrap());
        wait_for_session(&mut st);
        assert_eq!(
            st.selected_session_dir.as_ref(),
            Some(&original.session_dir)
        );
    }
    drop(app);
    std::fs::remove_dir_all(root).unwrap();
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
    st.load_session_slides("../missing");
    wait_for_session(&mut st);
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
    st.apply_sort();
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
fn failed_lightbox_delete_keeps_selection_and_confirmed_delete_uses_neighbor() {
    let mut app = test_app(&std::env::temp_dir().join("mc-delete-ui-no-io"));
    let ctx = app.state.borrow().egui_ctx.clone();
    {
        let mut st = app.state.borrow_mut();
        st.selected_session_id = Some("gone".into());
        st.displayed_slides = (1..=5)
            .map(|slide_id| SlideRecord {
                slide_id,
                index: slide_id as u32,
                ..Default::default()
            })
            .collect();
        st.apply_sort();
        st.open_lightbox_for_slide(3);
        st.selected_slide_ids.insert(3);
        st.lightbox.confirm_delete_slide_id = Some(3);
    }
    click(&mut app, &ctx, "确认删除");
    let mut st = app.state.borrow_mut();
    assert_eq!(st.lightbox.confirm_delete_slide_id, None);
    assert_eq!(st.preview_slide_id, Some(3));
    assert!(st.selected_slide_ids.contains(&3));
    st.on_slides_deleted("gone", &[3, 4]);
    assert_eq!(st.preview_slide_id, Some(5));
    assert!(st.selected_slide_ids.is_empty());
    st.on_slides_deleted("gone", &[5]);
    assert_eq!(st.preview_slide_id, Some(2));
    st.on_slides_deleted("gone", &[1, 2]);
    assert!(!st.lightbox.open);
    assert_eq!(st.preview_slide_id, None);
}

#[test]
fn disk_read_ahead_of_an_event_does_not_duplicate_history_or_seek_past_audio() {
    let root = std::env::temp_dir().join(format!(
        "mc-read-ahead-{}-{}",
        std::process::id(),
        chrono::Utc::now().timestamp_micros()
    ));
    let mut manager = SessionManager::new(&root);
    let session = manager
        .create_session("audio", crate::AppKind::Unknown, NormalizedRoi::full())
        .unwrap();
    let event = crate::ReappearanceEvent {
        timestamp_utc: "2026-01-01T00:00:01Z".into(),
        mono_ms: 1000,
    };
    let mut manifest = session.manifest;
    manifest.audio = Some(crate::session::AudioTrack {
        source: AudioMode::System,
        duration_ms: 5000,
    });
    manifest.slides = [4999, 5000, 6400]
        .into_iter()
        .enumerate()
        .map(|(i, ms)| SlideRecord {
            index: (i + 1) as u32,
            slide_id: (i + 1) as u64,
            audio_offset_ms: Some(ms),
            reappearances: vec![event.clone()],
            ..Default::default()
        })
        .collect();
    crate::storage::write_json_atomic(&session.manifest_path, &manifest).unwrap();
    let app = test_app(&root);
    {
        let mut st = app.state.borrow_mut();
        st.reload_sessions(manager.list_sessions().unwrap());
        wait_for_session(&mut st);
        assert_eq!(
            st.displayed_slides
                .iter()
                .map(|s| s.audio_offset_ms)
                .collect::<Vec<_>>(),
            [Some(4999), None, None]
        );
        st.on_slide_reappeared(&manifest.session_id, 1, event.clone());
        st.on_slide_reappeared(
            &manifest.session_id,
            1,
            crate::ReappearanceEvent {
                mono_ms: 1200,
                ..event
            },
        );
        assert_eq!(st.displayed_slides[0].reappearances.len(), 2);
        assert_eq!(
            manager.load_session(&manifest.session_id).unwrap().slides[2].audio_offset_ms,
            Some(6400)
        );
    }
    drop(app);
    std::fs::remove_dir_all(root).unwrap();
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

/// Measure CPU work in egui updates and time until all six 1080p originals
/// have produced visible thumbnails. No GPU present or disk cache flush.
#[test]
#[ignore = "Release-mode timing probe for a gallery missing all thumbnails"]
fn gallery_cold_thumbnails_timing() {
    let root = std::env::temp_dir().join(format!(
        "mc-gallery-bench-{}-{}",
        std::process::id(),
        chrono::Utc::now().timestamp_micros()
    ));
    let mut app = test_app(&root);
    let mut manager = SessionManager::new(&root);
    let active = manager
        .create_session("example", crate::AppKind::Unknown, NormalizedRoi::full())
        .unwrap();
    let frame = crate::RawImageFrame {
        width: 1920,
        height: 1080,
        format: crate::PixelFormat::Rgba8,
        data: (0..1920 * 1080)
            .flat_map(|i| [(i / 1920) as u8, (i / 4) as u8, 100, 255])
            .collect(),
    };
    let png =
        crate::storage::encode_png_bytes_with_quality(&frame, ImageQuality::Lossless).unwrap();
    let mut manifest = active.manifest;
    for index in 1..=6 {
        let filename = format!("slide_{index}.png");
        std::fs::write(active.slides_dir.join(&filename), &png).unwrap();
        manifest.slides.push(SlideRecord {
            index,
            slide_id: index.into(),
            filename,
            thumbnail_filename: format!("thumb_{index}.png"),
            width: frame.width,
            height: frame.height,
            ..Default::default()
        });
    }
    crate::storage::write_json_atomic(&active.manifest_path, &manifest).unwrap();
    let _ = render(&mut app, 1440., 920.);
    {
        let mut st = app.state.borrow_mut();
        st.active_tab = WorkbenchTab::Gallery;
        st.sessions = vec![manifest.to_summary()];
        st.selected_session_id = Some(manifest.session_id);
        st.selected_session_dir = Some(active.session_dir);
        st.displayed_slides = manifest.slides;
        st.apply_sort();
        st.preview_slide_id = Some(1);
    }
    let start = Instant::now();
    let mut frames = Vec::new();
    let mut uploads = 0;
    while uploads < 6 {
        let begin = Instant::now();
        let out = render(&mut app, 1440., 920.);
        frames.push(begin.elapsed());
        uploads += out
            .textures_delta
            .set
            .iter()
            .filter(|(_, d)| d.image.size() == [320, 180])
            .count();
        assert!(
            start.elapsed() < Duration::from_secs(30),
            "only {uploads} thumbnails"
        );
        if uploads < 6 {
            std::thread::sleep(Duration::from_millis(4));
        }
    }
    println!(
        "cold gallery: first={:?} worst={:?} ready={:?} frames={} uploads={uploads}",
        frames[0],
        frames.iter().max().unwrap(),
        start.elapsed(),
        frames.len()
    );
    assert_eq!(uploads, 6);
    drop(app);
    std::fs::remove_dir_all(root).unwrap();
}

#[test]
fn rapid_switch_refresh_delete_and_late_results_keep_the_right_meeting() {
    let root = std::env::temp_dir().join(format!(
        "mc-library-{}-{}",
        std::process::id(),
        chrono::Utc::now().timestamp_micros()
    ));
    let mut mgr = SessionManager::new(&root);
    let mut ids = Vec::new();
    for name in ["A", "B"] {
        let active = mgr
            .create_session(name, crate::AppKind::Unknown, NormalizedRoi::full())
            .unwrap();
        ids.push(active.manifest.session_id.clone());
        for id in 1..=3 {
            mgr.append_slide(
                SlideRecord {
                    slide_id: id,
                    index: id as u32,
                    ..Default::default()
                },
                &crate::RawImageFrame {
                    width: 4,
                    height: 3,
                    format: crate::PixelFormat::Rgba8,
                    data: vec![255; 48],
                },
            )
            .unwrap();
        }
        mgr.complete_active_session().unwrap();
    }
    std::fs::rename(
        mgr.sessions_dir().join(&ids[0]),
        mgr.sessions_dir().join("renamed"),
    )
    .unwrap();
    let mut app = test_app(&root);
    {
        let mut st = app.state.borrow_mut();
        st.reload_sessions(mgr.list_sessions().unwrap());
        st.load_session_slides(&ids[1]);
        st.request_session(&ids[0], false, Some(2));
        st.reload_sessions(mgr.list_sessions().unwrap());
        wait_for_session(&mut st);
        assert_eq!(st.selected_session_id.as_ref(), Some(&ids[0]));
        assert!(
            st.selected_session_dir
                .as_ref()
                .unwrap()
                .ends_with("renamed")
        );
        assert!(st.lightbox.open);
        assert_eq!(st.preview_slide().unwrap().index, 2);
        st.lightbox.close();
        st.selected_slide_ids.extend([1, 2]);
        st.request_session(&ids[0], true, None);
        mgr.delete_slides(&ids[0], &[1]).unwrap();
        st.on_slides_deleted(&ids[0], &[1]);
        st.sort_ascending = false;
        st.apply_sort();
        wait_for_session(&mut st);
        assert_eq!(st.preview_slide().unwrap().index, 2);
        assert_eq!(st.preview_index(), Some(1));
        assert_eq!(st.selected_slide_ids, HashSet::from([2]));
        assert_eq!(st.displayed_slides.len(), 2);
        st.request_session(&ids[1], false, None);
        mgr.delete_session(&ids[1]).unwrap();
        st.reload_sessions(mgr.list_sessions().unwrap());
        wait_for_session(&mut st);
        assert_eq!(st.selected_session_id.as_ref(), Some(&ids[0]));
        st.active_tab = WorkbenchTab::Gallery;
    }
    let _ = render(&mut app, 1060., 700.);
    drop(app);
    std::fs::remove_dir_all(&root).unwrap();
}
