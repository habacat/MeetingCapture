use super::*;

impl SharedState {
    /// Moving the target does not change the workbench. Only its dimensions
    /// are displayed, and the bridge already moved the separate Win32 bar.
    pub(super) fn apply_target_geometry(
        &mut self,
        hwnd: isize,
        pid: u32,
        rect: [i32; 4],
        dpi: u32,
    ) -> bool {
        let Some(target) = self
            .bound_target
            .as_mut()
            .filter(|t| t.hwnd == hwnd && t.pid == pid)
        else {
            return false;
        };
        let size = |[l, t, r, b]: [i32; 4]| (r.saturating_sub(l), b.saturating_sub(t));
        let resized = size(rect) != size(target.rect) || target.is_minimized || target.dpi != dpi;
        target.rect = rect;
        target.dpi = dpi;
        target.is_minimized = false;
        self.orchestrator
            .update_bound_geometry(hwnd, pid, rect, dpi);
        resized
    }

    pub(super) fn sync_config(&mut self) -> bool {
        if let Some(updated_cfg) = self.orchestrator.take_updated_config_for_ui() {
            let lang_changed = self.config.language != updated_cfg.language;
            let regroup = lang_changed
                || self.config.binding_mode != updated_cfg.binding_mode
                || self.config.custom_process_rules != updated_cfg.custom_process_rules;
            self.config = updated_cfg.clone();
            if regroup {
                let windows = self.candidates.drain(..).map(|item| item.window).collect();
                self.set_candidates(windows);
            }
            if !self.settings_dirty {
                self.draft_config = updated_cfg.clone();
            } else {
                self.draft_config
                    .region_memories
                    .clone_from(&updated_cfg.region_memories);
                self.draft_config
                    .confirmed_apps
                    .clone_from(&updated_cfg.confirmed_apps);
                self.draft_config.first_bind_confirmed = updated_cfg.first_bind_confirmed;
            }
            self.thumb_textures
                .set_max_bytes(updated_cfg.thumbnail_cache_bytes);
            if let Some(bridge) = &self.bridge {
                self.hotkey_registered = bridge.set_hotkey(&updated_cfg.hotkey);
                bridge.apply_floating_bar(&updated_cfg);
                if lang_changed {
                    bridge.set_language(updated_cfg.language);
                }
            }
            if lang_changed {
                self.egui_ctx.send_viewport_cmd(ViewportCommand::Title(
                    tr(updated_cfg.language).window_title_main.to_string(),
                ));
            }
            return true;
        }
        false
    }

    pub(super) fn pump_orchestrator_and_events(&mut self) -> bool {
        let mut changed = self.orchestrator.process_pending_commands();

        changed |= self.sync_config();

        let mut events: Vec<UiEvent> = self.event_rx.try_iter().collect();
        if let Some(status) = self.orchestrator.take_missed_status() {
            events.push(UiEvent::StatusChanged(status));
        }
        changed |= !events.is_empty();
        for ev in events {
            match ev {
                UiEvent::RecordingChanged(mode) => {
                    if mode != AudioMode::Off {
                        self.stop_playback();
                    }
                    self.set_recording(mode);
                }
                UiEvent::StatusChanged(status) => {
                    if matches!(status, CaptureStatus::Idle | CaptureStatus::Error(_)) {
                        self.set_recording(AudioMode::Off);
                        self.active_session_slide_count = 0;
                        self.pending_confirm = None;
                        if let Some(bridge) = &self.bridge {
                            bridge.set_slide_count(0);
                        }
                    }
                    if !self.window_visible
                        && status == CaptureStatus::PausedMinimized
                        && self.status != status
                        && let Some(bridge) = &self.bridge
                    {
                        let (title, hint) = match self.lang() {
                            Language::ZhCn => (
                                "会议窗口已最小化，采集暂停",
                                "还原会议窗口即可继续。要在后台截图，请使用工作台的“后台采集”。",
                            ),
                            Language::EnUs => (
                                "Meeting minimized. Capture paused.",
                                "Restore the meeting to resume. Use Background in the workspace to keep capturing.",
                            ),
                        };
                        bridge.show_tray_balloon(title, hint, false);
                    }
                    self.status = status.clone();
                    if let Some(bridge) = &self.bridge {
                        bridge.set_status(status);
                    }
                }
                UiEvent::CapabilitiesDetected(caps) => {
                    self.capabilities = caps;
                    if let Some(bridge) = &self.bridge {
                        bridge.set_active_gpu(caps.active_gpu_backend);
                    }
                }
                UiEvent::SessionStarted => {
                    self.stop_playback();
                    self.recent_session_id = None;
                    self.recent_session_dir = None;
                    self.recent_slides.clear();
                    self.set_recording(AudioMode::Off);
                    self.active_session_slide_count = 0;
                    if let Some(bridge) = &self.bridge {
                        bridge.set_slide_count(0);
                    }
                }
                UiEvent::TargetBound(win) => {
                    self.pending_confirm = None;
                    self.ambiguous_notice = false;
                    self.crosshair_picking = false;
                    self.bound_target = Some(win.clone());
                    if let Some(bridge) = &self.bridge {
                        bridge.set_bound_target(Some(win));
                    }
                }
                UiEvent::TargetUnbound => {
                    self.set_recording(AudioMode::Off);
                    self.bound_target = None;
                    self.pending_confirm = None;
                    self.active_session_slide_count = 0;
                    if let Some(bridge) = &self.bridge {
                        bridge.set_slide_count(0);
                        bridge.set_bound_target(None);
                    }
                }
                UiEvent::ConfirmTargetRequired(win) => {
                    self.pending_confirm = Some(win);
                    self.ambiguous_notice = false;
                    self.remember_confirm_app = true;
                    self.show_main_window(Some(WorkbenchTab::Workspace));
                }
                UiEvent::AmbiguousTargets(list) => {
                    self.set_candidates(list);
                    self.pending_confirm = None;
                    self.ambiguous_notice = true;
                    self.show_main_window(Some(WorkbenchTab::Workspace));
                }
                UiEvent::WindowListUpdated(list) => {
                    self.set_candidates(list);
                    self.ambiguous_notice = false;
                }
                UiEvent::TargetMoved {
                    rect,
                    dpi,
                    is_foreground,
                    is_minimized,
                } => {
                    if let Some(win) = &mut self.bound_target {
                        win.rect = rect;
                        win.dpi = dpi;
                        win.is_minimized = is_minimized;
                    }
                    if let Some(bridge) = &self.bridge {
                        bridge.on_target_moved(rect, dpi, is_foreground, is_minimized);
                    }
                }
                UiEvent::RoiUpdated { roi, source } => {
                    self.current_roi = roi;
                    self.roi_source = source;
                }
                UiEvent::SlideCaptured { session_id, slide } => {
                    // A final buffered page may commit after the Stop event.
                    if !matches!(self.status, CaptureStatus::Idle | CaptureStatus::Error(_))
                        && self.orchestrator.active_session_id().as_ref() == Some(&session_id)
                    {
                        self.active_session_slide_count =
                            self.active_session_slide_count.saturating_add(1);
                        if let Some(bridge) = &self.bridge {
                            bridge.set_slide_count(self.active_session_slide_count);
                        }
                    }
                    self.on_slide_captured(&session_id, slide);
                }
                UiEvent::SlideReappeared {
                    session_id,
                    slide_id,
                    event,
                } => self.on_slide_reappeared(&session_id, slide_id, event),
                UiEvent::SlidesDeleted {
                    session_id,
                    slide_ids,
                } => {
                    self.on_slides_deleted(&session_id, &slide_ids);
                    self.push_toast(tr(self.lang()).gallery_deleted_toast, false);
                }
                UiEvent::SessionDeleted { session_id } => {
                    self.cancel_session_load(&session_id);
                    self.thumb_textures.invalidate_session(&session_id);
                    self.push_toast(tr(self.lang()).gallery_session_deleted_toast, false);
                }
                UiEvent::EmptySessionsCleaned { count } => {
                    if count > 0 {
                        self.push_toast(tr(self.lang()).gallery_empty_cleaned_toast, false);
                    }
                }
                UiEvent::SessionsUpdated(sessions) => self.reload_sessions(sessions),
                UiEvent::GalleryReconciled { sessions, recent } => {
                    // Apply the forced reload only to the requested snapshot. An
                    // older list may still have been in flight when we requested it.
                    self.force_reload_gallery = true;
                    self.thumb_textures.clear();
                    self.preview.clear();
                    self.recent_session_dir = None;
                    let (id, slides) = recent.unzip();
                    self.recent_session_id = id;
                    self.recent_slides = slides.unwrap_or_default();
                    self.reload_sessions(sessions);
                }
                UiEvent::ExportCompleted {
                    output_path,
                    page_count,
                } => {
                    let is_directory = output_path.is_dir();
                    self.export_feedback.push_back(Ok(ExportDonePrompt {
                        output_path,
                        page_count,
                        is_directory,
                    }));
                }
                UiEvent::ExportFailed(err) => {
                    self.export_feedback.push_back(Err(err));
                }
                UiEvent::Notification {
                    title,
                    message,
                    is_error,
                } => {
                    let text = if title.is_empty() {
                        message
                    } else {
                        format!("{title}: {message}")
                    };
                    self.push_toast(text, is_error);
                }
            }
        }

        if !self.orchestrator.reconcile_gallery() {
            self.egui_ctx
                .request_repaint_after(Duration::from_millis(50));
        }
        // Even an empty drain can follow a dropped notification during a dialog.
        let actual = self.orchestrator.recording_mode();
        if self.recording_mode != actual {
            if actual != AudioMode::Off {
                self.stop_playback();
            }
            self.set_recording(actual);
            changed = true;
        }
        if changed && (self.window_visible || self.quit_requested) {
            self.egui_ctx.request_repaint();
        }
        changed
    }
}

pub(super) fn drain_bridge_and_orchestrator(state_rc: &Rc<RefCell<SharedState>>) -> bool {
    let Ok(mut st) = state_rc.try_borrow_mut() else {
        return false;
    };

    let events = st
        .bridge
        .as_ref()
        .map(Win32PlatformBridge::take_pending_events)
        .unwrap_or_default();

    let mut needs_repaint = false;

    for event in events {
        if st.quit_requested && !matches!(event, BridgeEvent::SystemShutdown) {
            continue;
        }
        match event {
            BridgeEvent::UiWakeup => {}
            BridgeEvent::ShowMainWindow => {
                needs_repaint = true;
                st.show_main_window(None);
                st.send_cmd(UiCommand::RequestGalleryRefresh(None));
            }
            BridgeEvent::TrayAction(action) => {
                needs_repaint = true;
                if st.modal_dialog_open && !matches!(action, TrayMenuAction::Exit) {
                    continue;
                }
                match action {
                    TrayMenuAction::OpenMain | TrayMenuAction::BindWindow => {
                        st.show_main_window(Some(WorkbenchTab::Workspace));
                        st.send_cmd(UiCommand::RequestWindowList);
                    }
                    TrayMenuAction::StartCapture => st.send_cmd(UiCommand::StartCapture),
                    TrayMenuAction::PauseCapture => st.send_cmd(UiCommand::PauseCapture),
                    TrayMenuAction::ResumeCapture => st.resume_or_restore_target(),
                    TrayMenuAction::StopCapture => st.send_cmd(UiCommand::StopCapture),
                    TrayMenuAction::ManualSnapshot => st.send_cmd(UiCommand::ManualSnapshot),
                    TrayMenuAction::OpenGallery => {
                        st.show_main_window(Some(WorkbenchTab::Gallery));
                        st.send_cmd(UiCommand::RequestGalleryRefresh(None));
                    }
                    TrayMenuAction::OpenSessionFolder => {
                        st.send_cmd(UiCommand::OpenSessionFolder(None));
                    }
                    TrayMenuAction::ExportPdf => {
                        st.tray_export = TrayExport::Requested;
                        st.show_main_window(Some(WorkbenchTab::Gallery));
                    }
                    TrayMenuAction::OpenSettings => {
                        st.show_main_window(Some(WorkbenchTab::Settings));
                    }
                    TrayMenuAction::Exit => {
                        st.request_quit();
                    }
                }
            }
            BridgeEvent::FloatingBarAction(act) => {
                needs_repaint = true;
                if st.modal_dialog_open {
                    continue;
                }
                match act {
                    FloatingBarAction::ToggleCapture => st.toggle_capture_action(),
                    FloatingBarAction::ManualSnapshot => st.send_cmd(UiCommand::ManualSnapshot),
                    FloatingBarAction::SelectRoi => {
                        st.open_roi();
                    }
                    FloatingBarAction::OpenGallery => {
                        st.show_main_window(Some(WorkbenchTab::Gallery));
                        st.send_cmd(UiCommand::RequestGalleryRefresh(None));
                    }
                    FloatingBarAction::BindWindow => {
                        st.show_main_window(Some(WorkbenchTab::Workspace));
                        st.send_cmd(UiCommand::RequestWindowList);
                    }
                }
            }
            BridgeEvent::RoiEvent(ev) => {
                needs_repaint = true;
                match ev {
                    RoiOverlayEvent::Selected(roi) => {
                        st.current_roi = roi;
                        st.roi_source = RoiSource::Manual;
                        st.send_cmd(UiCommand::SetManualRoi(roi));
                    }
                    RoiOverlayEvent::ResetToAuto => {
                        st.current_roi = NormalizedRoi::full();
                        st.send_cmd(UiCommand::ResetRoiToAuto);
                    }
                    RoiOverlayEvent::Cancelled => {}
                }
            }
            BridgeEvent::CrosshairPicked(win) => {
                needs_repaint = true;
                st.crosshair_picking = false;
                st.pending_confirm = None;
                st.send_cmd(UiCommand::BindWindow(win));
                st.show_main_window(Some(WorkbenchTab::Workspace));
            }
            BridgeEvent::CrosshairCancelled => {
                needs_repaint = true;
                st.crosshair_picking = false;
                st.show_main_window(Some(WorkbenchTab::Workspace));
            }
            BridgeEvent::HotkeySnapshot => {
                needs_repaint = true;
                st.send_cmd(UiCommand::ManualHotkeySnapshot);
            }
            BridgeEvent::PowerEvent(ev) => {
                needs_repaint = true;
                let sys_ev = match ev {
                    SystemPowerEvent::Suspend => SystemEvent::PowerSuspend,
                    SystemPowerEvent::Resume => SystemEvent::PowerResume,
                };
                let _ = st.sys_tx.try_send(sys_ev);
            }
            BridgeEvent::DisplayChanged => {
                needs_repaint = true;
                let _ = st.sys_tx.try_send(SystemEvent::DisplayChange);
            }
            BridgeEvent::TargetGeometry {
                hwnd,
                pid,
                rect,
                dpi,
            } => {
                needs_repaint |= st.apply_target_geometry(hwnd, pid, rect, dpi);
            }
            BridgeEvent::WindowLifecycle(ev) => {
                let sys_ev = match ev {
                    WindowLifecycleEvent::LocationChanged { hwnd } => {
                        SystemEvent::TargetLocationChanged(hwnd)
                    }
                    WindowLifecycleEvent::ForegroundChanged { hwnd } => {
                        SystemEvent::TargetForegroundChanged(hwnd)
                    }
                    WindowLifecycleEvent::Minimized { hwnd } => SystemEvent::TargetMinimized(hwnd),
                    WindowLifecycleEvent::Restored { hwnd } => SystemEvent::TargetRestored(hwnd),
                    WindowLifecycleEvent::Destroyed { hwnd } => SystemEvent::TargetDestroyed(hwnd),
                };
                let _ = st.sys_tx.try_send(sys_ev);
            }
            BridgeEvent::SystemShutdown => {
                // Synchronous teardown inside WM_ENDSESSION so Windows shutdown/reboot never
                // terminates the process before mc-writer flushes and completes the active session.
                needs_repaint = true;
                tracing::info!(
                    "System shutdown (WM_ENDSESSION): synchronously completing sessions"
                );
                st.quit_requested = true;
                st.quit_requested_at = Some(Instant::now());
                st.quit_post_sent = true;
                if let Some(bridge) = &st.bridge {
                    bridge.prepare_for_quit();
                }
                st.orchestrator.shutdown();
                st.quit_post_sent_at = Some(Instant::now());
                let _ = post_close_to_current_process_main_windows();
                post_quit_message(0);
                st.egui_ctx.send_viewport_cmd(ViewportCommand::Close);
            }
        }
    }

    if !st.quit_requested && st.pump_orchestrator_and_events() {
        needs_repaint = true;
    }
    st.check_forced_quit_fallback();
    needs_repaint || st.quit_requested
}
