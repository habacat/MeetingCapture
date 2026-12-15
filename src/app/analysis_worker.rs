use crate::adapters::AdapterRegistry;
use crate::app::types::{
    AnalysisControlCmd, AnalysisFrameMsg, CaptureThreadCmd, SaveSlideTask, WorkerContext,
};
use crate::capture::{CaptureControlCmd, monotonic_ms};
use crate::config::types::{
    AppConfig, AppKind, CaptureMode, CaptureStatus, MeetingCaptureError, NormalizedRoi,
    PixelFormat, RawImageFrame, ReappearanceEvent, Result, RoiSource, SlideRecord, UiEvent,
};
use crate::vision::{
    DEFAULT_LOW_RES_MAX_SIDE, DedupDecision, Deduplicator, DetectorAction, GrayFrame,
    RegionDecision, RegionDetector, SlideCandidate, SlideDetector, blake3_hex_bytes,
};
use chrono::Utc;
use crossbeam_channel::{Receiver, RecvTimeoutError, Select, SendTimeoutError, Sender, bounded};
use std::time::{Duration, Instant};

const ANALYSIS_TICK_INTERVAL: Duration = Duration::from_millis(50);
const HIGH_RES_REPLY_TIMEOUT: Duration = Duration::from_millis(2000);

struct AnalysisWorkerState {
    ctx: WorkerContext,
    ctrl_rx: Receiver<AnalysisControlCmd>,
    frame_rx: Receiver<AnalysisFrameMsg>,
    capture_ctrl_tx: Sender<CaptureThreadCmd>,
    writer_tx: Sender<SaveSlideTask>,
    config: AppConfig,
    adapter_registry: AdapterRegistry,
    region_detector: RegionDetector,
    slide_detector: SlideDetector,
    deduplicator: Deduplicator,
    reference_slide_id: Option<u64>,
    current_app_kind: AppKind,
    manual_roi: Option<NormalizedRoi>,
    last_reported_roi: Option<(NormalizedRoi, RoiSource)>,
    active_generation: u64,
    session_running: bool,
    paused_by_user: bool,
    paused_minimized: bool,
    logged_first_frame: bool,
    next_high_res_req_id: u64,
    should_exit: bool,
}

impl AnalysisWorkerState {
    fn request_high_res_from_capture(
        &mut self,
        generation: u64,
        roi: NormalizedRoi,
    ) -> std::result::Result<RawImageFrame, String> {
        if generation == 0
            || generation != self.active_generation
            || generation != self.ctx.shared.generation()
            || self.ctx.shared.is_shutdown_requested()
        {
            return Err("capture session generation changed".to_string());
        }
        let req_id = self.next_high_res_req_id;
        self.next_high_res_req_id = self.next_high_res_req_id.wrapping_add(1);

        let (reply_tx, reply_rx) = bounded(1);
        let mut cmd = CaptureThreadCmd::Control(CaptureControlCmd::RequestHighResRoi {
            request_id: req_id,
            generation,
            roi,
            reply: reply_tx,
        });
        // Queueing and readback share a single deadline. Periodically verify
        // ownership even when a driver stalls and retains the reply sender.
        let deadline = Instant::now() + HIGH_RES_REPLY_TIMEOUT;
        let wait_slice = || {
            if generation != self.ctx.shared.generation() || self.ctx.shared.is_shutdown_requested()
            {
                return Err("capture session generation changed".to_owned());
            }
            let left = deadline.saturating_duration_since(Instant::now());
            if left.is_zero() {
                return Err("capture thread timed out waiting for frame".to_owned());
            }
            Ok(left.min(Duration::from_millis(25)))
        };
        loop {
            match self.capture_ctrl_tx.send_timeout(cmd, wait_slice()?) {
                Ok(()) => break,
                Err(SendTimeoutError::Timeout(retry)) => cmd = retry,
                Err(SendTimeoutError::Disconnected(_)) => {
                    return Err("capture thread stopped".into());
                }
            }
        }
        loop {
            match reply_rx.recv_timeout(wait_slice()?) {
                Ok(result) => {
                    wait_slice()?;
                    return result.map_err(|err| err.to_string());
                }
                Err(RecvTimeoutError::Timeout) => continue,
                Err(RecvTimeoutError::Disconnected) => {
                    return Err("capture thread stopped before readback".into());
                }
            }
        }
    }

    fn effective_roi_and_source(&self) -> (NormalizedRoi, RoiSource) {
        if self.config.capture_mode == CaptureMode::FullPage {
            return (NormalizedRoi::full(), RoiSource::FullFrameFallback);
        }
        if let Some(m) = self.manual_roi {
            return (m, RoiSource::Manual);
        }
        if let Some((roi, source)) = self.last_reported_roi {
            return (roi, source);
        }
        (NormalizedRoi::full(), RoiSource::FullFrameFallback)
    }

    fn process_detector_actions(
        &mut self,
        actions: Vec<DetectorAction>,
        pre_cropped_roi: Option<NormalizedRoi>,
        generation: u64,
    ) {
        for action in actions {
            if generation == 0
                || generation != self.active_generation
                || generation != self.ctx.shared.generation()
                || !self.session_running
                || self.ctx.shared.is_shutdown_requested()
            {
                return;
            }
            match action {
                DetectorAction::None => {}
                DetectorAction::StateChanged(status) => {
                    let is_dynamic = status == CaptureStatus::DynamicVideo;
                    let is_black = status == CaptureStatus::ProtectedBlack;
                    let paused_by_user = self.paused_by_user;
                    let paused_minimized = self.paused_minimized;
                    let mut dyn_changed = false;

                    self.ctx.shared.update_for_generation(
                        generation,
                        &self.ctx.ui_event_tx,
                        |st| {
                            if st.dynamic_video != is_dynamic {
                                st.dynamic_video = is_dynamic;
                                dyn_changed = true;
                            }
                            st.protected_black = is_black;
                            if !paused_by_user
                                && !paused_minimized
                                && !st.paused_by_user
                                && !st.paused_minimized
                                && !st.reconnecting
                                && st.capture_active
                            {
                                Some(status)
                            } else {
                                None
                            }
                        },
                    );
                    if dyn_changed {
                        tracing::info!(
                            dynamic_video = is_dynamic,
                            "Detector dynamic video state changed"
                        );
                        let _ = self
                            .capture_ctrl_tx
                            .try_send(CaptureThreadCmd::SetDynamicVideo(is_dynamic));
                    }
                    if is_black {
                        tracing::warn!(
                            "Detector entered ProtectedBlack state (zero-black DRM frames)"
                        );
                    }
                }
                DetectorAction::RequestHighResCompare { request_id, roi } => {
                    let actual_roi = pre_cropped_roi.unwrap_or(roi);
                    if let Ok(raw) = self.request_high_res_from_capture(generation, actual_roi) {
                        if generation != self.active_generation
                            || generation != self.ctx.shared.generation()
                            || !self.session_running
                            || self.ctx.shared.is_shutdown_requested()
                        {
                            return;
                        }
                        let follow =
                            self.slide_detector
                                .provide_high_res(request_id, raw, monotonic_ms());
                        self.process_detector_actions(follow, pre_cropped_roi, generation);
                    }
                }
                DetectorAction::CandidateReady(mut candidate) => {
                    if let Some(real_roi) = pre_cropped_roi {
                        candidate.roi_used = real_roi;
                    }
                    if candidate.high_res.is_none() {
                        if self.ctx.shared.is_capture_active()
                            && let Ok(raw) =
                                self.request_high_res_from_capture(generation, candidate.roi_used)
                        {
                            candidate.blake3_hex = blake3_hex_bytes(&raw.data);
                            self.slide_detector
                                .set_confirmed_reference_high_res(raw.clone());
                            candidate.high_res = Some(raw);
                        } else {
                            // Never persist a blurry 320p grayscale thumbnail fallback if the
                            // target window minimized/closed/timed out before high-res readback
                            // completed — revert the detector's confirmed_reference so the next
                            // available frame re-triggers slide capture instead of silently losing it.
                            self.slide_detector
                                .revert_failed_candidate(candidate.candidate_id);
                            tracing::warn!(
                                candidate_id = candidate.candidate_id,
                                "Skipping auto-capture candidate without high-res payload and reverting reference"
                            );
                            continue;
                        }
                    }
                    // A candidate that already has a full image was committed by
                    // the detector. Its high-res reference is already installed.
                    if generation != self.active_generation
                        || generation != self.ctx.shared.generation()
                        || !self.session_running
                        || self.ctx.shared.is_shutdown_requested()
                    {
                        return;
                    }
                    self.handle_candidate(candidate, false, generation);
                }
            }
        }
    }

    fn apply_writer_feedback(&mut self) {
        for notice in self.ctx.shared.take_invalidations(self.active_generation) {
            self.deduplicator.remove_slides(&notice.ids);
            if notice.failed_write
                && self
                    .reference_slide_id
                    .is_some_and(|id| notice.ids.contains(&id))
            {
                self.slide_detector.forget_unsaved_reference();
                self.reference_slide_id = None;
            }
        }
    }

    fn handle_candidate(&mut self, candidate: SlideCandidate, is_manual: bool, generation: u64) {
        if generation != self.active_generation || !self.session_running {
            return;
        }

        self.slide_detector.finish_readback();
        // Move the buffers into the fingerprint and then on to the writer.
        let fp = crate::vision::SlideFingerprintInput {
            blake3_hex: candidate.blake3_hex,
            phash: candidate.phash,
            low_res: candidate.low_res,
            high_res: candidate.high_res,
            block_luma_means: candidate.block_luma_means,
            mono_ms: candidate.mono_ms,
        };
        let decision = self.deduplicator.check_and_register(
            &fp,
            &self.config.vision_thresholds,
            self.config.dedup_enabled,
            self.config.manual_bypass_dedup,
            is_manual,
        );

        // Manual snapshots only seed the detector when no reference exists.
        if !is_manual || self.reference_slide_id.is_none() {
            self.reference_slide_id = self.deduplicator.active_slide_id();
        }
        match decision {
            DedupDecision::AcceptNew { slide_id } => {
                let frame = fp
                    .high_res
                    .unwrap_or_else(|| gray_to_rgba_frame(&fp.low_res));
                tracing::info!(
                    slide_id,
                    width = frame.width,
                    height = frame.height,
                    reason = ?candidate.reason,
                    is_manual,
                    "Accepted slide candidate for persistence"
                );
                let record = SlideRecord {
                    slide_id,
                    index: 0,
                    filename: String::new(),
                    thumbnail_filename: String::new(),
                    width: frame.width,
                    height: frame.height,
                    captured_at_utc: Utc::now().to_rfc3339(),
                    captured_mono_ms: candidate.mono_ms,
                    blake3_hex: fp.blake3_hex,
                    phash: candidate.phash,
                    capture_reason: candidate.reason,
                    roi_used: candidate.roi_used,
                    roi_source: candidate.roi_source,
                    audio_offset_ms: None,
                    reappearances: Vec::new(),
                };
                if self
                    .writer_tx
                    .send(SaveSlideTask::SaveNewSlide {
                        generation,
                        record,
                        frame,
                    })
                    .is_err()
                {
                    self.should_exit = true;
                }
            }
            DedupDecision::SkipDuplicate {
                matched_slide_id,
                level,
            } => {
                tracing::info!(
                    matched_slide_id,
                    level = ?level,
                    reason = ?candidate.reason,
                    "Skipped duplicate slide candidate"
                );
                self.ctx.metrics.record_slide_deduped();
            }
            DedupDecision::RecordReappearance { matched_slide_id } => {
                tracing::info!(
                    matched_slide_id,
                    reason = ?candidate.reason,
                    "Recorded reappearance of historical slide"
                );
                self.ctx.metrics.record_slide_deduped();
                let event = ReappearanceEvent {
                    timestamp_utc: Utc::now().to_rfc3339(),
                    mono_ms: candidate.mono_ms,
                };
                if self
                    .writer_tx
                    .send(SaveSlideTask::RecordReappearance {
                        generation,
                        slide_id: matched_slide_id,
                        event,
                    })
                    .is_err()
                {
                    self.should_exit = true;
                }
            }
        }
    }

    fn handle_frame(&mut self, msg: AnalysisFrameMsg) {
        if !self.session_running
            || msg.generation == 0
            || msg.generation != self.active_generation
            || msg.generation != self.ctx.shared.generation()
            || self.paused_by_user
            || self.ctx.shared.is_shutdown_requested()
        {
            return;
        }

        // Self-heal stuck `paused_minimized`: `mc-capture` only emits frames after verifying
        // `!IsIconic(hwnd)` and non-zero content size. If a brief minimize / tray-restore missed
        // `EVENT_SYSTEM_MINIMIZEEND`, recover automatically instead of dropping auto-capture frames
        // forever while manual snapshots keep working.
        if self.paused_minimized {
            tracing::warn!(
                generation = msg.generation,
                "Received live non-minimized frame while paused_minimized was true; resuming auto analysis"
            );
            self.paused_minimized = false;
            let paused_by_user = self.paused_by_user;
            self.ctx
                .shared
                .update_for_generation(msg.generation, &self.ctx.ui_event_tx, |st| {
                    st.paused_minimized = false;
                    if !paused_by_user
                        && !st.paused_by_user
                        && !st.reconnecting
                        && st.capture_active
                    {
                        let next_status = if st.protected_black {
                            CaptureStatus::ProtectedBlack
                        } else if st.dynamic_video {
                            CaptureStatus::DynamicVideo
                        } else {
                            CaptureStatus::Capturing
                        };
                        Some(next_status)
                    } else {
                        None
                    }
                });
        }

        self.apply_writer_feedback();
        self.ctx.metrics.record_frame_analyzed();

        let (decision, detector_roi, pre_cropped_roi) =
            if msg.frame.roi_used != NormalizedRoi::full() {
                (
                    RegionDecision {
                        roi: msg.frame.roi_used,
                        source: RoiSource::Manual,
                        confidence: 1.0,
                    },
                    NormalizedRoi::full(),
                    Some(msg.frame.roi_used),
                )
            } else if msg.frame.low_res.full_window_is_zero_black {
                // Skip ROI re-detection during DRM/HDCP zero-black frames so black frames do not
                // corrupt RegionDetector's temporal smoothing buffer or shrink the active ROI.
                let (roi, source) = self.effective_roi_and_source();
                (
                    RegionDecision {
                        roi,
                        source,
                        confidence: 1.0,
                    },
                    roi,
                    None,
                )
            } else {
                let adapter_hint = self.adapter_registry.suggest_roi(
                    &self.current_app_kind,
                    msg.frame.content_size,
                    None,
                );
                let view = msg.frame.low_res.as_gray_view();
                let d = self.region_detector.detect_region(
                    &view,
                    msg.frame.content_size,
                    self.config.capture_mode,
                    adapter_hint,
                    self.manual_roi,
                );
                (d.clone(), d.roi, None)
            };

        if self.last_reported_roi != Some((decision.roi, decision.source)) {
            self.last_reported_roi = Some((decision.roi, decision.source));
            self.ctx.shared.set_effective_roi(decision.roi);
            self.ctx.shared.emit_event_for_generation(
                msg.generation,
                &self.ctx.ui_event_tx,
                UiEvent::RoiUpdated {
                    roi: decision.roi,
                    source: decision.source,
                },
            );
        }

        if !self.logged_first_frame {
            self.logged_first_frame = true;
            tracing::info!(
                generation = msg.generation,
                width = msg.frame.content_size.width,
                height = msg.frame.content_size.height,
                low_res_w = msg.frame.low_res.width,
                low_res_h = msg.frame.low_res.height,
                roi = ?decision.roi,
                roi_source = ?decision.source,
                mode = ?self.config.capture_mode,
                "First frame analyzed in capture session"
            );
        }

        let actions =
            self.slide_detector
                .on_frame(&msg.frame.low_res, detector_roi, decision.source, None);
        self.process_detector_actions(actions, pre_cropped_roi, msg.generation);
    }

    fn handle_tick(&mut self) {
        if !self.session_running
            || self.paused_by_user
            || self.paused_minimized
            || self.active_generation == 0
            || self.active_generation != self.ctx.shared.generation()
            || self.ctx.shared.is_shutdown_requested()
        {
            return;
        }

        let now_ms = monotonic_ms();
        self.apply_writer_feedback();
        let actions = self.slide_detector.tick(now_ms, None);
        let generation = self.active_generation;
        self.process_detector_actions(actions, None, generation);
    }

    fn flush_pending_before_stop(&mut self) {
        if !self.session_running {
            return;
        }
        let generation = self.active_generation;
        self.apply_writer_feedback();
        let flush_actions = self.slide_detector.flush_pending(monotonic_ms(), None);
        for action in flush_actions {
            if let DetectorAction::CandidateReady(candidate) = action {
                // Only flush candidates that already hold a buffered high-res frame so stopping
                // capture never blocks on a stopped mc-capture thread or writes a blurry low-res frame.
                if candidate.high_res.is_some() {
                    self.handle_candidate(candidate, false, generation);
                }
            }
        }
    }

    fn stop_session_and_complete_writer(&mut self) {
        self.flush_pending_before_stop();
        self.session_running = false;
        self.logged_first_frame = false;
        self.slide_detector.reset();
        self.region_detector.reset();
        self.deduplicator.clear();
        self.reference_slide_id = None;
        while self.frame_rx.try_recv().is_ok() {}
        let _ = self.writer_tx.send(SaveSlideTask::CompleteActiveSession);
    }

    fn sync_roi_after_mode_change(&mut self, old_mode: CaptureMode, new_mode: CaptureMode) {
        if old_mode == new_mode {
            return;
        }
        if new_mode == CaptureMode::FullPage {
            let roi = NormalizedRoi::full();
            let source = RoiSource::FullFrameFallback;
            self.last_reported_roi = Some((roi, source));
            self.ctx.shared.set_effective_roi(roi);
            if self.session_running {
                self.ctx.shared.emit_event_for_generation(
                    self.active_generation,
                    &self.ctx.ui_event_tx,
                    UiEvent::RoiUpdated { roi, source },
                );
            }
        } else if old_mode == CaptureMode::FullPage {
            if let Some(m) = self.manual_roi {
                self.last_reported_roi = Some((m, RoiSource::Manual));
                self.ctx.shared.set_effective_roi(m);
                if self.session_running {
                    self.ctx.shared.emit_event_for_generation(
                        self.active_generation,
                        &self.ctx.ui_event_tx,
                        UiEvent::RoiUpdated {
                            roi: m,
                            source: RoiSource::Manual,
                        },
                    );
                }
            } else {
                self.last_reported_roi = None;
                self.region_detector.reset();
            }
        }
    }

    fn discard_pending_on_pause(&mut self) {
        let was_dynamic = self.slide_detector.is_dynamic_video();
        self.slide_detector.discard_pending_keep_reference();
        if was_dynamic && self.session_running {
            self.ctx.shared.update_for_generation(
                self.active_generation,
                &self.ctx.ui_event_tx,
                |st| {
                    st.dynamic_video = false;
                    None
                },
            );
            let _ = self
                .capture_ctrl_tx
                .try_send(CaptureThreadCmd::SetDynamicVideo(false));
        }
    }

    fn handle_ctrl(&mut self, cmd: AnalysisControlCmd) {
        match cmd {
            AnalysisControlCmd::ResetSession {
                generation,
                meeting_name,
                app_kind,
                manual_roi,
                initial_roi,
                initial_roi_source,
                config,
            } => {
                if self.session_running {
                    self.flush_pending_before_stop();
                }
                self.active_generation = generation;
                self.session_running = true;
                self.current_app_kind = app_kind.clone();
                self.manual_roi = manual_roi;
                self.last_reported_roi = Some((initial_roi, initial_roi_source));
                self.paused_by_user = false;
                self.paused_minimized = false;
                self.logged_first_frame = false;
                self.config = config.clone();
                self.region_detector = RegionDetector::with_thresholds(&config.vision_thresholds);
                self.slide_detector = SlideDetector::from_config(&config);
                self.deduplicator.clear();
                self.reference_slide_id = None;
                while self.frame_rx.try_recv().is_ok() {}
                if self
                    .writer_tx
                    .send(SaveSlideTask::CreateSession {
                        generation,
                        audio: config.audio_mode,
                        language: config.language,
                        meeting_name,
                        app_kind,
                        roi: initial_roi,
                    })
                    .is_err()
                {
                    self.should_exit = true;
                }
            }
            AnalysisControlCmd::UpdateConfig(new_cfg) => {
                let old_mode = self.config.capture_mode;
                self.config = new_cfg.clone();
                self.slide_detector.set_mode(new_cfg.capture_mode);
                self.slide_detector
                    .set_stability_wait_ms(new_cfg.stability_wait_ms);
                self.slide_detector
                    .set_thresholds(new_cfg.vision_thresholds.clone());
                self.slide_detector.set_candidate_buffer_limits(
                    new_cfg.max_candidate_frames,
                    new_cfg.max_candidate_cache_bytes,
                );
                self.region_detector
                    .set_roi_stability_frames(new_cfg.vision_thresholds.roi_stability_frames);
                self.sync_roi_after_mode_change(old_mode, new_cfg.capture_mode);
            }
            AnalysisControlCmd::SetCaptureMode(mode) => {
                let old_mode = self.config.capture_mode;
                self.config.capture_mode = mode;
                self.slide_detector.set_mode(mode);
                self.sync_roi_after_mode_change(old_mode, mode);
            }
            AnalysisControlCmd::SetManualRoi(roi) => {
                self.manual_roi = roi;
                if self.config.capture_mode != CaptureMode::FullPage {
                    if let Some(r) = roi {
                        self.last_reported_roi = Some((r, RoiSource::Manual));
                        self.ctx.shared.set_effective_roi(r);
                    } else {
                        self.last_reported_roi = None;
                        self.region_detector.reset();
                    }
                }
            }
            AnalysisControlCmd::SetPausedByUser(paused) => {
                self.paused_by_user = paused;
                if paused {
                    self.discard_pending_on_pause();
                }
            }
            AnalysisControlCmd::SetPausedMinimized(minimized) => {
                self.paused_minimized = minimized;
                if minimized {
                    self.discard_pending_on_pause();
                }
            }
            AnalysisControlCmd::ManualSnapshot { generation, reason } => {
                if !self.session_running
                    || generation == 0
                    || generation != self.active_generation
                    || generation != self.ctx.shared.generation()
                    || self.ctx.shared.is_shutdown_requested()
                {
                    return;
                }
                let (roi, roi_source) = self.effective_roi_and_source();
                let snapshot_at = monotonic_ms();
                let raw = match self.request_high_res_from_capture(generation, roi) {
                    Ok(frame) => frame,
                    Err(detail) => {
                        let (title, message) = match self.config.language {
                            crate::config::types::Language::ZhCn => {
                                let hint = if detail.contains("minimized") {
                                    "目标窗口已最小化，请先恢复窗口显示后再手动截图。".to_string()
                                } else {
                                    format!("暂未获取到目标窗口画面（{detail}）")
                                };
                                ("手动截图失败", hint)
                            }
                            crate::config::types::Language::EnUs => (
                                "Manual Snapshot Failed",
                                format!("Unable to capture frame from target window ({detail})."),
                            ),
                        };
                        self.ctx.shared.emit_event_for_generation(
                            generation,
                            &self.ctx.ui_event_tx,
                            UiEvent::Notification {
                                title: title.to_string(),
                                message,
                                is_error: true,
                            },
                        );
                        return;
                    }
                };
                if !self.session_running
                    || generation != self.active_generation
                    || generation != self.ctx.shared.generation()
                    || self.ctx.shared.is_shutdown_requested()
                {
                    return;
                }
                // Scale manual snapshot's low_res target side by `max(roi.width, roi.height)` so its
                // resolution matches automatic ROI crops of a `DEFAULT_LOW_RES_MAX_SIDE` window frame.
                let roi_longest_norm = roi.width.max(roi.height).clamp(0.1, 1.0);
                let target_low_side =
                    ((DEFAULT_LOW_RES_MAX_SIDE as f32) * roi_longest_norm).round() as u32;
                let Some(low_res) = GrayFrame::from_raw_downscaled(&raw, target_low_side.max(32))
                else {
                    return;
                };
                self.apply_writer_feedback();
                let candidate = self.slide_detector.make_manual_candidate(
                    low_res,
                    Some(raw),
                    roi,
                    roi_source,
                    snapshot_at,
                    reason,
                );
                self.handle_candidate(candidate, true, generation);
            }
            AnalysisControlCmd::RemoveDedupSlides {
                generation,
                slide_ids,
            } => {
                if self.session_running && generation == self.active_generation {
                    self.deduplicator.remove_slides(&slide_ids);
                }
            }
            AnalysisControlCmd::ExportCheckpoint(ack) => {
                // Order export after pending manual snapshots and the final slide on stop.
                let _ = self.writer_tx.send(SaveSlideTask::ExportCheckpoint(ack));
            }
            AnalysisControlCmd::LatestExportable(reply) => {
                let _ = self.writer_tx.send(SaveSlideTask::LatestExportable(reply));
            }
            AnalysisControlCmd::StopSession => {
                if self.session_running {
                    self.stop_session_and_complete_writer();
                }
            }
            AnalysisControlCmd::StopSessionForGeneration(target_gen) => {
                if self.session_running && self.active_generation == target_gen {
                    self.stop_session_and_complete_writer();
                }
            }
            AnalysisControlCmd::Shutdown => {
                if self.session_running {
                    self.flush_pending_before_stop();
                }
                self.session_running = false;
                self.should_exit = true;
            }
        }
    }

    fn run(mut self) {
        let mut last_tick = Instant::now();
        while !self.should_exit {
            if self.ctx.shared.is_shutdown_requested() {
                while let Ok(cmd) = self.ctrl_rx.try_recv() {
                    self.handle_ctrl(cmd);
                    if self.should_exit {
                        break;
                    }
                }
                break;
            }

            // Stop may have timed out behind a full control queue. Once earlier
            // commands drain, close the invalidated generation in writer order.
            if self.session_running
                && self.active_generation != self.ctx.shared.generation()
                && self.ctrl_rx.is_empty()
            {
                self.stop_session_and_complete_writer();
            }

            let should_tick = self.session_running
                && !self.paused_by_user
                && !self.paused_minimized
                && self.slide_detector.needs_tick();

            let mut next_ctrl = None;
            let mut next_frame = None;
            let mut timed_out = false;

            {
                let mut sel = Select::new();
                let ctrl_idx = sel.recv(&self.ctrl_rx);
                let frame_idx = sel.recv(&self.frame_rx);

                if should_tick {
                    let wait = ANALYSIS_TICK_INTERVAL.saturating_sub(last_tick.elapsed());
                    match sel.select_timeout(wait) {
                        Ok(oper) => {
                            let idx = oper.index();
                            if idx == ctrl_idx {
                                next_ctrl = Some(oper.recv(&self.ctrl_rx));
                            } else if idx == frame_idx {
                                next_frame = Some(oper.recv(&self.frame_rx));
                            }
                        }
                        Err(_) => timed_out = true,
                    }
                } else {
                    let oper = sel.select();
                    let idx = oper.index();
                    if idx == ctrl_idx {
                        next_ctrl = Some(oper.recv(&self.ctrl_rx));
                    } else {
                        next_frame = Some(oper.recv(&self.frame_rx));
                    }
                }
            }

            if let Some(res) = next_ctrl {
                match res {
                    Ok(cmd) => self.handle_ctrl(cmd),
                    Err(_) => self.should_exit = true,
                }
            } else if let Some(res) = next_frame {
                match res {
                    Ok(msg) => self.handle_frame(msg),
                    Err(_) => {
                        // Frame channel closed during shutdown: drain any queued control commands
                        // (e.g. StopSession / Shutdown) before exiting so final slides flush cleanly.
                        while let Ok(cmd) = self.ctrl_rx.try_recv() {
                            self.handle_ctrl(cmd);
                        }
                        self.should_exit = true;
                    }
                }
            }

            if should_tick
                && !self.should_exit
                && (timed_out || last_tick.elapsed() >= ANALYSIS_TICK_INTERVAL)
            {
                last_tick = Instant::now();
                self.handle_tick();
            }
        }

        if self.session_running {
            self.flush_pending_before_stop();
            self.session_running = false;
        }
    }
}

fn gray_to_rgba_frame(gray: &GrayFrame) -> RawImageFrame {
    let mut data = Vec::with_capacity(gray.luma.len() * 4);
    for &y in &gray.luma {
        data.push(y);
        data.push(y);
        data.push(y);
        data.push(255);
    }
    RawImageFrame {
        width: gray.width,
        height: gray.height,
        format: PixelFormat::Rgba8,
        data,
    }
}

pub fn spawn_analysis_thread(
    ctx: WorkerContext,
    ctrl_rx: Receiver<AnalysisControlCmd>,
    frame_rx: Receiver<AnalysisFrameMsg>,
    capture_ctrl_tx: Sender<CaptureThreadCmd>,
    writer_tx: Sender<SaveSlideTask>,
    initial_config: AppConfig,
) -> Result<std::thread::JoinHandle<()>> {
    std::thread::Builder::new()
        .name("mc-analysis".to_string())
        .spawn(move || {
            let region_detector =
                RegionDetector::with_thresholds(&initial_config.vision_thresholds);
            let slide_detector = SlideDetector::from_config(&initial_config);
            let worker = AnalysisWorkerState {
                ctx,
                ctrl_rx,
                frame_rx,
                capture_ctrl_tx,
                writer_tx,
                config: initial_config,
                adapter_registry: AdapterRegistry::new(),
                region_detector,
                slide_detector,
                deduplicator: Deduplicator::new(),
                reference_slide_id: None,
                current_app_kind: AppKind::Unknown,
                manual_roi: None,
                last_reported_roi: None,
                active_generation: 0,
                session_running: false,
                paused_by_user: false,
                paused_minimized: false,
                logged_first_frame: false,
                next_high_res_req_id: 1,
                should_exit: false,
            };
            worker.run();
        })
        .map_err(|e| {
            MeetingCaptureError::Capture(format!("Failed to spawn mc-analysis thread: {e}"))
        })
}
