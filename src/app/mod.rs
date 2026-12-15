pub mod analysis_worker;
pub mod capture_worker;
mod export_worker;
mod lifecycle;
pub use lifecycle::UiWake;
pub mod orchestrator;
pub mod types;
pub mod writer_worker;

pub use orchestrator::AppOrchestrator;
pub use types::{
    ANALYSIS_CTRL_CHANNEL_CAP, ANALYSIS_FRAME_CHANNEL_CAP, AnalysisControlCmd, AnalysisFrameMsg,
    CAPTURE_CTRL_CHANNEL_CAP, CaptureThreadCmd, SAVE_SLIDE_CHANNEL_CAP, SYSTEM_EVENT_CHANNEL_CAP,
    SaveSlideTask, SharedRuntimeState, SystemEvent, UI_CMD_CHANNEL_CAP, UI_EVENT_CHANNEL_CAP,
    send_frame_drop_oldest,
};

#[cfg(test)]
mod tests {
    use super::*;
    use crate::config::types::{
        AppConfig, CaptureMode, CaptureReason, CaptureStatus, GpuBackend, NormalizedRoi,
        PdfLayoutMode, PixelFormat, RawImageFrame, Result, RoiSource, SessionLifecycleStatus,
        SlideRecord, UiCommand, UiEvent, WindowIdentity,
    };
    use crate::diagnostics::MetricsTracker;
    use crate::session::SessionManager;
    use crate::window::WindowEnumerator;
    use chrono::Utc;
    use crossbeam_channel::bounded;
    use std::path::PathBuf;
    use std::sync::Arc;
    use std::time::Duration;

    struct MockWindowEnumerator {
        windows: Vec<WindowIdentity>,
    }

    impl WindowEnumerator for MockWindowEnumerator {
        fn enumerate_windows(&self) -> Result<Vec<WindowIdentity>> {
            Ok(self.windows.clone())
        }

        fn query_window(&self, hwnd: isize) -> Result<Option<WindowIdentity>> {
            Ok(self.windows.iter().find(|w| w.hwnd == hwnd).cloned())
        }

        fn foreground_hwnd(&self) -> Option<isize> {
            self.windows.first().map(|w| w.hwnd)
        }
    }

    fn unique_temp_dir(label: &str) -> PathBuf {
        let nanos = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .map(|d| d.as_nanos())
            .unwrap_or(0);
        let dir = std::env::temp_dir().join(format!(
            "mc_app_test_{}_{}_{}",
            label,
            std::process::id(),
            nanos
        ));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        dir
    }

    fn make_mock_tencent_window(hwnd: isize) -> WindowIdentity {
        WindowIdentity {
            hwnd,
            pid: 4242,
            process_start_time_100ns: 12345,
            exe_path: r"C:\Program Files\Tencent\WeMeet\wemeetapp.exe".to_string(),
            exe_name: "wemeetapp.exe".to_string(),
            class_name: "TXGuiFoundation".to_string(),
            title: "腾讯会议 - 架构评审".to_string(),
            rect: [0, 0, 1920, 1080],
            dpi: 96,
            ex_style: 0,
            is_tool_window: false,
            is_cloaked: false,
            is_visible: true,
            is_minimized: false,
        }
    }

    fn make_test_frame(width: u32, height: u32, seed: u8) -> RawImageFrame {
        let mut data = Vec::with_capacity((width * height * 4) as usize);
        for y in 0..height {
            for x in 0..width {
                data.push(seed.wrapping_add((x % 200) as u8));
                data.push(seed.wrapping_add((y % 200) as u8));
                data.push(seed.wrapping_add(((x + y) % 200) as u8));
                data.push(255);
            }
        }
        RawImageFrame {
            width,
            height,
            format: PixelFormat::Bgra8,
            data,
        }
    }

    #[test]
    fn analysis_frame_drop_oldest_evicts_stale_frames_and_tracks_metrics() {
        let (tx, rx) = bounded::<u32>(ANALYSIS_FRAME_CHANNEL_CAP);
        let metrics = MetricsTracker::new();

        assert!(send_frame_drop_oldest(&tx, &rx, 1, &metrics));
        assert!(send_frame_drop_oldest(&tx, &rx, 2, &metrics));
        assert_eq!(metrics.snapshot().frames_dropped_backpressure, 0);

        // Queue is full (cap=2). Sending 3 and 4 must evict 1 and 2, keeping [3, 4].
        assert!(send_frame_drop_oldest(&tx, &rx, 3, &metrics));
        assert!(send_frame_drop_oldest(&tx, &rx, 4, &metrics));
        assert_eq!(metrics.snapshot().frames_dropped_backpressure, 2);

        assert_eq!(rx.try_recv().unwrap(), 3);
        assert_eq!(rx.try_recv().unwrap(), 4);
        assert!(rx.try_recv().is_err());
    }

    #[test]
    fn auto_bind_requires_first_confirm_then_persists_remembered_app() {
        let dir = unique_temp_dir("auto_bind_confirm");
        let win = make_mock_tencent_window(99001);
        let enumerator = Arc::new(MockWindowEnumerator {
            windows: vec![win.clone()],
        });

        {
            let mut orch =
                AppOrchestrator::with_enumerator(AppConfig::default(), &dir, enumerator.clone())
                    .unwrap();
            orch.startup().unwrap();

            let cmd_tx = orch.cmd_sender();
            cmd_tx.send(UiCommand::AutoBindTarget).unwrap();
            orch.process_pending_commands();

            let mut saw_awaiting = false;
            let mut saw_confirm_req = false;
            while let Ok(ev) = orch.event_receiver().try_recv() {
                match ev {
                    UiEvent::StatusChanged(CaptureStatus::AwaitingFirstConfirm(w)) => {
                        assert_eq!(w.hwnd, win.hwnd);
                        saw_awaiting = true;
                    }
                    UiEvent::ConfirmTargetRequired(w) => {
                        assert_eq!(w.hwnd, win.hwnd);
                        saw_confirm_req = true;
                    }
                    _ => {}
                }
            }
            assert!(saw_awaiting);
            assert!(saw_confirm_req);

            // Canceling confirm returns cleanly to Idle without persisting config.
            cmd_tx.send(UiCommand::CancelTargetConfirm).unwrap();
            orch.process_pending_commands();
            assert_eq!(orch.current_status(), &CaptureStatus::Idle);

            // Re-run AutoBindTarget and confirm with remember_app = true.
            cmd_tx.send(UiCommand::AutoBindTarget).unwrap();
            orch.process_pending_commands();
            while orch.event_receiver().try_recv().is_ok() {}

            cmd_tx
                .send(UiCommand::ConfirmTarget {
                    hwnd: win.hwnd,
                    remember_app: true,
                })
                .unwrap();
            orch.process_pending_commands();

            let mut saw_bound = false;
            while let Ok(ev) = orch.event_receiver().try_recv() {
                if let UiEvent::TargetBound(bound) = ev {
                    assert_eq!(bound.hwnd, win.hwnd);
                    saw_bound = true;
                }
            }
            assert!(saw_bound);

            // Give mc-writer a brief moment to create the session before shutdown completes it.
            std::thread::sleep(Duration::from_millis(50));
            cmd_tx.send(UiCommand::Shutdown).unwrap();
            orch.process_pending_commands();
        }

        let persisted = AppConfig::load_from_dir(&dir).unwrap();
        assert!(persisted.first_bind_confirmed);
        assert_eq!(persisted.confirmed_apps, vec!["wemeetapp.exe".to_string()]);

        // Verify the created session was marked Completed on clean shutdown.
        let sessions = SessionManager::new(&dir).list_sessions().unwrap();
        assert_eq!(sessions.len(), 1);
        assert_eq!(sessions[0].status, SessionLifecycleStatus::Completed);
        assert!(sessions[0].end_time_utc.is_some());

        // Second run with persisted config skips first-confirm prompt.
        let mut orch2 = AppOrchestrator::with_enumerator(persisted, &dir, enumerator).unwrap();
        orch2.cmd_sender().send(UiCommand::AutoBindTarget).unwrap();
        orch2.process_pending_commands();

        let mut saw_bound_2 = false;
        let mut saw_confirm_2 = false;
        while let Ok(ev) = orch2.event_receiver().try_recv() {
            match ev {
                UiEvent::TargetBound(_) => saw_bound_2 = true,
                UiEvent::ConfirmTargetRequired(_) => saw_confirm_2 = true,
                _ => {}
            }
        }
        assert!(saw_bound_2);
        assert!(!saw_confirm_2);
        orch2.shutdown();

        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn set_manual_roi_and_reset_persist_region_memory_and_emit_roi_updated() {
        let dir = unique_temp_dir("manual_roi");
        let win = make_mock_tencent_window(88002);
        let enumerator = Arc::new(MockWindowEnumerator {
            windows: vec![win.clone()],
        });

        let mut orch =
            AppOrchestrator::with_enumerator(AppConfig::default(), &dir, enumerator).unwrap();
        let cmd_tx = orch.cmd_sender();

        cmd_tx.send(UiCommand::BindWindow(win)).unwrap();
        orch.process_pending_commands();
        while orch.event_receiver().try_recv().is_ok() {}

        let custom_roi = NormalizedRoi::new_clamped(0.1, 0.12, 0.7, 0.75);
        cmd_tx.send(UiCommand::SetManualRoi(custom_roi)).unwrap();
        orch.process_pending_commands();

        let mut saw_manual_roi = false;
        while let Ok(ev) = orch.event_receiver().try_recv() {
            if let UiEvent::RoiUpdated { roi, source } = ev
                && source == RoiSource::Manual
            {
                assert!((roi.x - 0.1).abs() < 1e-5);
                assert!((roi.width - 0.7).abs() < 1e-5);
                saw_manual_roi = true;
            }
        }
        assert!(saw_manual_roi);

        let loaded = AppConfig::load_from_dir(&dir).unwrap();
        assert!(loaded.region_memories.contains_key("wemeetapp.exe"));

        cmd_tx.send(UiCommand::ResetRoiToAuto).unwrap();
        orch.process_pending_commands();

        let mut saw_auto_roi = false;
        while let Ok(ev) = orch.event_receiver().try_recv() {
            if let UiEvent::RoiUpdated { source, .. } = ev
                && source == RoiSource::AppLayoutRule
            {
                saw_auto_roi = true;
            }
        }
        assert!(saw_auto_roi);

        let loaded_after_reset = AppConfig::load_from_dir(&dir).unwrap();
        assert!(
            !loaded_after_reset
                .region_memories
                .contains_key("wemeetapp.exe")
        );

        orch.shutdown();
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn delete_slides_gallery_refresh_update_config_and_export_pdf_via_bounded_channels() {
        let dir = unique_temp_dir("commands_e2e");
        let mut mgr = SessionManager::new(&dir);
        let session = mgr
            .create_session(
                "Weekly Sync",
                crate::config::types::AppKind::TencentMeeting,
                NormalizedRoi::full(),
            )
            .unwrap();
        let session_id = session.manifest.session_id.clone();

        for idx in 1..=2u64 {
            mgr.append_slide(
                SlideRecord {
                    slide_id: idx,
                    index: idx as u32,
                    filename: format!("slide_{idx:04}.png"),
                    thumbnail_filename: format!("thumb_{idx:04}.png"),
                    width: 0,
                    height: 0,
                    captured_at_utc: Utc::now().to_rfc3339(),
                    captured_mono_ms: idx * 1000,
                    blake3_hex: format!("h_{idx}"),
                    phash: idx,
                    capture_reason: CaptureReason::AutoSlideChange,
                    roi_used: NormalizedRoi::full(),
                    roi_source: RoiSource::FullFrameFallback,
                    audio_offset_ms: None,
                    reappearances: Vec::new(),
                },
                &make_test_frame(64, 36, (idx * 40) as u8),
            )
            .unwrap();
        }
        mgr.complete_active_session().unwrap();
        drop(mgr);

        let enumerator = Arc::new(MockWindowEnumerator {
            windows: Vec::new(),
        });
        let mut orch =
            AppOrchestrator::with_enumerator(AppConfig::default(), &dir, enumerator).unwrap();
        let cmd_tx = orch.cmd_sender();

        // 1. RequestGalleryRefresh
        cmd_tx.send(UiCommand::RequestGalleryRefresh(None)).unwrap();
        orch.process_pending_commands();
        let ev = orch
            .event_receiver()
            .recv_timeout(Duration::from_secs(2))
            .unwrap();
        match ev {
            UiEvent::SessionsUpdated(list) => {
                assert_eq!(list.len(), 1);
                assert_eq!(list[0].slide_count, 2);
            }
            other => panic!("expected SessionsUpdated, got {other:?}"),
        }

        // 2. UpdateConfig
        let mut updated_cfg = orch.config().clone();
        updated_cfg.capture_mode = CaptureMode::HighSensitivity;
        updated_cfg.gpu_backend = GpuBackend::Direct3D11;
        cmd_tx.send(UiCommand::UpdateConfig(updated_cfg)).unwrap();
        orch.process_pending_commands();
        let loaded_cfg = AppConfig::load_from_dir(&dir).unwrap();
        assert_eq!(loaded_cfg.capture_mode, CaptureMode::HighSensitivity);
        assert_eq!(loaded_cfg.gpu_backend, GpuBackend::Direct3D11);
        while orch.event_receiver().try_recv().is_ok() {}

        // 3. ExportPdf on the bounded export worker
        let pdf_out = dir.join("export_test.pdf");
        cmd_tx
            .send(UiCommand::ExportPdf {
                session_ids: vec![session_id.clone()],
                slide_ids: None,
                output_path: pdf_out.clone(),
                layout: PdfLayoutMode::OriginalAspect,
            })
            .unwrap();
        orch.process_pending_commands();

        let export_ev = orch
            .event_receiver()
            .recv_timeout(Duration::from_secs(5))
            .unwrap();
        match export_ev {
            UiEvent::ExportCompleted {
                output_path,
                page_count,
            } => {
                assert_eq!(output_path, pdf_out);
                assert_eq!(page_count, 2);
                assert!(pdf_out.exists());
            }
            other => panic!("expected ExportCompleted, got {other:?}"),
        }

        // 3b. ExportPdf with empty session_ids falls back to latest/active session
        let pdf_fallback_out = dir.join("export_fallback_test.pdf");
        cmd_tx
            .send(UiCommand::ExportPdf {
                session_ids: Vec::new(),
                slide_ids: None,
                output_path: pdf_fallback_out.clone(),
                layout: PdfLayoutMode::OriginalAspect,
            })
            .unwrap();
        orch.process_pending_commands();

        let fallback_ev = orch
            .event_receiver()
            .recv_timeout(Duration::from_secs(5))
            .unwrap();
        match fallback_ev {
            UiEvent::ExportCompleted {
                output_path,
                page_count,
            } => {
                assert_eq!(output_path, pdf_fallback_out);
                assert_eq!(page_count, 2);
                assert!(pdf_fallback_out.exists());
            }
            other => panic!("expected ExportCompleted for empty session_ids, got {other:?}"),
        }

        // 4. DeleteSlides via mc-writer
        cmd_tx
            .send(UiCommand::DeleteSlides {
                session_id: session_id.clone(),
                slide_ids: vec![1],
            })
            .unwrap();
        // Queue the export immediately, before even processing the delete.
        // A stale manifest would still contain slide 1.
        let selected_dir = dir.join("selected_png");
        cmd_tx
            .send(UiCommand::ExportImages {
                session_id: session_id.clone(),
                slide_ids: vec![2, 1, 2],
                output_dir: selected_dir.clone(),
            })
            .unwrap();
        orch.process_pending_commands();

        let mut saw_deleted = false;
        let deadline = std::time::Instant::now() + Duration::from_secs(3);
        while std::time::Instant::now() < deadline {
            if let Ok(ev) = orch
                .event_receiver()
                .recv_timeout(Duration::from_millis(200))
                && let UiEvent::SlidesDeleted {
                    session_id: sid,
                    slide_ids,
                } = ev
            {
                assert_eq!(sid, session_id);
                assert_eq!(slide_ids, vec![1]);
                saw_deleted = true;
                break;
            }
        }
        assert!(saw_deleted);
        loop {
            match orch
                .event_receiver()
                .recv_timeout(Duration::from_secs(5))
                .unwrap()
            {
                UiEvent::ExportCompleted {
                    output_path,
                    page_count,
                } => {
                    assert_eq!(output_path, selected_dir);
                    assert_eq!(page_count, 1);
                    let png = std::fs::read_dir(&selected_dir)
                        .unwrap()
                        .next()
                        .unwrap()
                        .unwrap()
                        .path();
                    let expected = crate::storage::decode_png_to_rgba(
                        &session.slides_dir.join("slide_0002.png"),
                    )
                    .unwrap();
                    assert_eq!(crate::storage::decode_png_to_rgba(&png).unwrap(), expected);
                    break;
                }
                UiEvent::ExportFailed(err) => panic!("selected export failed: {err}"),
                _ => {}
            }
        }

        let reloaded = SessionManager::new(&dir).load_session(&session_id).unwrap();
        assert_eq!(reloaded.slides.len(), 1);
        assert_eq!(reloaded.slides[0].slide_id, 2);

        // 5. Deterministic shutdown
        cmd_tx.send(UiCommand::Shutdown).unwrap();
        orch.process_pending_commands();
        orch.shutdown();

        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn delete_session_clean_empty_and_vision_threshold_hot_update_via_orchestrator() {
        let dir = unique_temp_dir("delete_session_and_thresholds");

        // Pre-populate 3 completed sessions: 2 empty, 1 with a slide
        let mut mgr = SessionManager::new(&dir);
        let empty_a = mgr
            .create_session(
                "Empty A",
                crate::config::types::AppKind::Unknown,
                NormalizedRoi::full(),
            )
            .unwrap()
            .manifest
            .session_id;
        mgr.complete_active_session().unwrap();

        let empty_b = mgr
            .create_session(
                "Empty B",
                crate::config::types::AppKind::Unknown,
                NormalizedRoi::full(),
            )
            .unwrap()
            .manifest
            .session_id;
        mgr.complete_active_session().unwrap();

        let filled_c = mgr
            .create_session(
                "Filled C",
                crate::config::types::AppKind::TencentMeeting,
                NormalizedRoi::full(),
            )
            .unwrap()
            .manifest
            .session_id;
        let frame = make_test_frame(64, 64, 180);
        mgr.append_slide(
            SlideRecord {
                slide_id: 1,
                index: 1,
                filename: String::new(),
                thumbnail_filename: String::new(),
                width: 64,
                height: 64,
                captured_at_utc: Utc::now().to_rfc3339(),
                captured_mono_ms: 100,
                blake3_hex: "c1".to_string(),
                phash: 11,
                capture_reason: CaptureReason::ManualUiButton,
                roi_used: NormalizedRoi::full(),
                roi_source: RoiSource::FullFrameFallback,
                audio_offset_ms: None,
                reappearances: Vec::new(),
            },
            &frame,
        )
        .unwrap();
        mgr.complete_active_session().unwrap();

        let cfg = AppConfig::default();
        let enumerator = Arc::new(MockWindowEnumerator {
            windows: Vec::new(),
        });
        let mut orch = AppOrchestrator::with_enumerator(cfg.clone(), &dir, enumerator).unwrap();
        orch.startup().unwrap();
        let cmd_tx = orch.cmd_sender();

        // Drain startup events
        while orch.event_receiver().try_recv().is_ok() {}

        // 1. Delete one specific session (`empty_a`)
        cmd_tx
            .send(UiCommand::DeleteSession {
                session_id: empty_a.clone(),
            })
            .unwrap();
        orch.process_pending_commands();

        let deadline = std::time::Instant::now() + Duration::from_secs(3);
        let mut remaining_ids: Vec<String> = Vec::new();
        while std::time::Instant::now() < deadline {
            if let Ok(UiEvent::SessionsUpdated(list)) = orch
                .event_receiver()
                .recv_timeout(Duration::from_millis(200))
            {
                remaining_ids = list.into_iter().map(|s| s.session_id).collect();
                if remaining_ids.len() == 2 {
                    break;
                }
            }
        }
        assert_eq!(remaining_ids.len(), 2);
        assert!(!remaining_ids.contains(&empty_a));
        assert!(remaining_ids.contains(&empty_b));
        assert!(remaining_ids.contains(&filled_c));

        // 2. Clean remaining empty sessions (`empty_b` removed, `filled_c` preserved)
        cmd_tx.send(UiCommand::CleanEmptySessions).unwrap();
        orch.process_pending_commands();

        let deadline = std::time::Instant::now() + Duration::from_secs(3);
        while std::time::Instant::now() < deadline {
            if let Ok(UiEvent::SessionsUpdated(list)) = orch
                .event_receiver()
                .recv_timeout(Duration::from_millis(200))
            {
                remaining_ids = list.into_iter().map(|s| s.session_id).collect();
                if remaining_ids.len() == 1 {
                    break;
                }
            }
        }
        assert_eq!(remaining_ids, vec![filled_c]);

        // 3. Hot-update custom VisionThresholds & verify config.toml persistence
        let mut tuned = cfg;
        tuned.vision_thresholds.global_mad_threshold = 2.5;
        tuned.vision_thresholds.changed_area_threshold = 0.008;
        tuned.vision_thresholds.phash_hamming_threshold = 3;
        tuned.vision_thresholds.ssim_threshold = 0.992;
        tuned.vision_thresholds.grid_block_mad_threshold = 4.0;
        tuned.vision_thresholds.grid_changed_blocks_threshold = 1;
        tuned.vision_thresholds.high_res_detail_threshold = 5.5;
        cmd_tx.send(UiCommand::UpdateConfig(tuned)).unwrap();
        orch.process_pending_commands();

        let reloaded = AppConfig::load_from_dir(&dir).unwrap();
        assert!((reloaded.vision_thresholds.global_mad_threshold - 2.5).abs() < 1e-4);
        assert!((reloaded.vision_thresholds.changed_area_threshold - 0.008).abs() < 1e-4);
        assert_eq!(reloaded.vision_thresholds.phash_hamming_threshold, 3);
        assert!((reloaded.vision_thresholds.ssim_threshold - 0.992).abs() < 1e-4);
        assert!((reloaded.vision_thresholds.grid_block_mad_threshold - 4.0).abs() < 1e-4);
        assert_eq!(reloaded.vision_thresholds.grid_changed_blocks_threshold, 1);
        assert!((reloaded.vision_thresholds.high_res_detail_threshold - 5.5).abs() < 1e-4);

        orch.shutdown();
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn idle_target_minimized_does_not_pause_and_idle_target_destroyed_unbinds() {
        let dir = unique_temp_dir("idle_lifecycle_events");
        let win = make_mock_tencent_window(77001);
        let enumerator = Arc::new(MockWindowEnumerator {
            windows: vec![win.clone()],
        });

        let mut orch =
            AppOrchestrator::with_enumerator(AppConfig::default(), &dir, enumerator).unwrap();
        let cmd_tx = orch.cmd_sender();
        let sys_tx = orch.system_event_sender();

        // Bind target and immediately stop capture so target remains bound while Idle.
        cmd_tx.send(UiCommand::BindWindow(win.clone())).unwrap();
        orch.process_pending_commands();
        cmd_tx.send(UiCommand::StopCapture).unwrap();
        orch.process_pending_commands();
        while orch.event_receiver().try_recv().is_ok() {}
        assert_eq!(orch.current_status(), &CaptureStatus::Idle);
        assert_eq!(orch.bound_target().map(|t| t.hwnd), Some(win.hwnd));

        // TargetMinimized while Idle must NOT enter PausedMinimized.
        sys_tx.send(SystemEvent::TargetMinimized(win.hwnd)).unwrap();
        orch.process_pending_commands();
        assert_eq!(orch.current_status(), &CaptureStatus::Idle);

        // TargetDestroyed while Idle must unbind bound_target and emit UiEvent::TargetUnbound.
        sys_tx.send(SystemEvent::TargetDestroyed(win.hwnd)).unwrap();
        orch.process_pending_commands();
        assert!(orch.bound_target().is_none());
        let mut saw_unbound = false;
        while let Ok(ev) = orch.event_receiver().try_recv() {
            if matches!(ev, UiEvent::TargetUnbound) {
                saw_unbound = true;
            }
        }
        assert!(
            saw_unbound,
            "Expected UiEvent::TargetUnbound on idle target destroy"
        );

        orch.shutdown();
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn failed_config_commit_keeps_runtime_settings_and_draft_independent() {
        let dir = unique_temp_dir("cfg_durable");
        std::fs::create_dir_all(dir.join("config.toml")).unwrap();
        let mut app = AppOrchestrator::new(AppConfig::default(), &dir).unwrap();
        let mut draft = app.config().clone();
        draft.stability_wait_ms = 2300;
        assert!(app.update_config(draft.clone()).is_err());
        assert_eq!(app.config().stability_wait_ms, 800);
        assert!(app.take_updated_config_for_ui().is_none());
        std::fs::remove_dir(dir.join("config.toml")).unwrap();
        app.update_config(draft).unwrap();
        assert_eq!(
            app.take_updated_config_for_ui().unwrap().stability_wait_ms,
            2300
        );
        app.shutdown();
        std::fs::remove_dir_all(dir).unwrap();
    }

    #[test]
    fn failed_session_start_rejects_late_capture_and_allows_a_new_generation() {
        let dir = unique_temp_dir("writer_failure");
        std::fs::create_dir_all(&dir).unwrap();
        std::fs::write(dir.join("sessions"), b"not a directory").unwrap();
        let state = Arc::new(SharedRuntimeState::new());
        let (tx, events) = bounded(16);
        let (writer, rx) = bounded(8);
        let (analysis, _rx) = bounded(4);
        let handle = writer_worker::spawn_writer_thread(
            types::WorkerContext {
                shared: state.clone(),
                metrics: Arc::new(MetricsTracker::new()),
                ui_event_tx: tx.clone(),
            },
            dir.clone(),
            rx,
            analysis,
            Default::default(),
            Default::default(),
        )
        .unwrap();
        let start = |generation| {
            writer
                .send(SaveSlideTask::CreateSession {
                    generation,
                    audio: crate::AudioMode::Off,
                    language: crate::Language::ZhCn,
                    meeting_name: "Retry".into(),
                    app_kind: crate::AppKind::Unknown,
                    roi: NormalizedRoi::full(),
                })
                .unwrap()
        };
        let generation = state.begin_new_generation(false);
        start(generation);
        assert!(matches!(
            events.recv_timeout(Duration::from_secs(3)).unwrap(),
            UiEvent::StatusChanged(CaptureStatus::Error(_))
        ));
        assert!(!state.is_capture_active());
        assert!(!state.update_for_generation(generation, &tx, |_| Some(CaptureStatus::Capturing)));
        assert!(state.active_session_id().is_none());
        std::fs::remove_file(dir.join("sessions")).unwrap();
        let next = state.begin_new_generation(false);
        start(next);
        assert!(!state.fail_generation(generation, &tx, "stale failure".into()));
        let (ack, recv) = bounded(1);
        writer.send(SaveSlideTask::ExportCheckpoint(ack)).unwrap();
        assert!(recv.recv_timeout(Duration::from_secs(3)).unwrap().is_some());
        assert!(state.is_capture_active());
        writer.send(SaveSlideTask::Shutdown).unwrap();
        handle.join().unwrap();
        std::fs::remove_dir_all(dir).unwrap();
    }

    #[test]
    fn failed_first_write_retries_identical_frame_and_stop_cancels_stalled_readback() {
        use crate::capture::{CaptureControlCmd, CapturedAnalysisFrame, monotonic_ms};
        use crate::vision::LowResFrame;
        let dir = unique_temp_dir("retry-identical");
        let state = Arc::new(SharedRuntimeState::new());
        let generation = state.begin_new_generation(false);
        let (events_tx, events) = bounded(32);
        let ctx = types::WorkerContext {
            shared: state.clone(),
            metrics: Arc::new(MetricsTracker::new()),
            ui_event_tx: events_tx.clone(),
        };
        let (writer_tx, writer_rx) = bounded(8);
        let (ctrl_tx, ctrl_rx) = bounded(8);
        let (frames_tx, frames_rx) = bounded(2);
        let (capture_tx, capture_rx) = bounded(4);
        let timeout = Duration::from_secs(6);
        let config = AppConfig {
            capture_mode: CaptureMode::FullPage,
            stability_wait_ms: 300,
            ..Default::default()
        };
        let writer = writer_worker::spawn_writer_thread(
            ctx.clone(),
            dir.clone(),
            writer_rx,
            ctrl_tx.clone(),
            Default::default(),
            Default::default(),
        )
        .unwrap();
        let analysis = analysis_worker::spawn_analysis_thread(
            ctx,
            ctrl_rx,
            frames_rx,
            capture_tx,
            writer_tx.clone(),
            config.clone(),
        )
        .unwrap();
        ctrl_tx
            .send(AnalysisControlCmd::ResetSession {
                generation,
                meeting_name: "test".into(),
                app_kind: crate::AppKind::Unknown,
                manual_roi: None,
                initial_roi: NormalizedRoi::full(),
                initial_roi_source: RoiSource::FullFrameFallback,
                config,
            })
            .unwrap();
        let sid = loop {
            if let UiEvent::SessionsUpdated(list) = events.recv_timeout(timeout).unwrap() {
                break list[0].session_id.clone();
            }
        };
        let manifest = dir.join("sessions").join(&sid).join("session.json");
        let saved = std::fs::read(&manifest).unwrap();
        std::fs::remove_file(&manifest).unwrap();
        std::fs::create_dir(&manifest).unwrap();
        let pixels = make_test_frame(160, 90, 115);
        let readback = || {
            let CaptureThreadCmd::Control(CaptureControlCmd::RequestHighResRoi { reply, .. }) =
                capture_rx
                    .recv_timeout(timeout)
                    .expect("expected a fresh HD request")
            else {
                panic!("unexpected capture command")
            };
            reply
        };
        let manual = || {
            ctrl_tx
                .send(AnalysisControlCmd::ManualSnapshot {
                    generation,
                    reason: CaptureReason::ManualUiButton,
                })
                .unwrap()
        };
        manual();
        readback().send(Ok(pixels.clone())).unwrap();
        loop {
            if let UiEvent::Notification { is_error: true, .. } =
                events.recv_timeout(timeout).unwrap()
            {
                break;
            }
        }
        std::fs::remove_dir(&manifest).unwrap();
        std::fs::write(&manifest, saved).unwrap();
        frames_tx
            .send(AnalysisFrameMsg {
                generation,
                frame: CapturedAnalysisFrame {
                    low_res: LowResFrame::from_raw(&pixels, monotonic_ms(), 320).unwrap(),
                    content_size: crate::PixelSize {
                        width: 160,
                        height: 90,
                    },
                    roi_used: NormalizedRoi::full(),
                    active_backend: Default::default(),
                    used_gpu_scaler: false,
                },
            })
            .unwrap();
        readback().send(Ok(pixels)).unwrap();
        loop {
            if let UiEvent::SlideCaptured { slide, .. } = events.recv_timeout(timeout).unwrap() {
                assert_eq!((slide.slide_id, slide.index), (2, 1));
                break;
            }
        }
        // Hold the GPU reply open until after the writer checkpoint. This
        // reproduces a stalled backend without sleeping in a fake driver.
        manual();
        let held = readback();
        state.stop_active_generation(&events_tx, true);
        ctrl_tx.send(AnalysisControlCmd::StopSession).unwrap();
        let (ack, done) = bounded(1);
        ctrl_tx
            .send(AnalysisControlCmd::ExportCheckpoint(ack))
            .unwrap();
        assert_eq!(
            done.recv_timeout(Duration::from_millis(1250)).unwrap(),
            None
        );
        assert!(held.send(Ok(make_test_frame(160, 90, 180))).is_err());
        ctrl_tx.send(AnalysisControlCmd::Shutdown).unwrap();
        analysis.join().unwrap();
        writer_tx.send(SaveSlideTask::Shutdown).unwrap();
        writer.join().unwrap();
        let persisted = SessionManager::new(&dir).load_session(&sid).unwrap();
        assert_eq!(persisted.slides.len(), 1);
        assert_eq!(persisted.status, SessionLifecycleStatus::Completed);
        std::fs::remove_dir_all(dir).unwrap();
    }
}
