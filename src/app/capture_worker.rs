use crate::app::types::{
    AnalysisControlCmd, AnalysisFrameMsg, CaptureThreadCmd, WorkerContext, send_frame_drop_oldest,
};
use crate::capture::types::CaptureSessionConfig;
use crate::capture::{
    CaptureControlCmd, CaptureThreadEvent, RoInitGuard, WgcCaptureSession,
    build_analysis_frame_from_full, capture_window_full_print_window,
    capture_window_roi_print_window, capture_window_roi_unoccluded_desktop_bitblt,
    capture_window_unoccluded_desktop_bitblt, crop_raw_frame_to_roi,
};
use crate::config::types::{
    AppConfig, CaptureStatus, GpuBackend, MeetingCaptureError, NormalizedRoi, RawImageFrame,
    Result, UiEvent, WindowIdentity,
};
use crate::vision::metrics::{compute_phash, global_diff_metrics, phash_hamming};
use crate::vision::types::{DEFAULT_LOW_RES_MAX_SIDE, GrayFrame, LowResFrame};
use crate::window::{ReconnectBackoff, WindowEnumerator, WindowTracker};
use crossbeam_channel::{Receiver, Select, Sender, bounded};
use std::sync::Arc;
use std::time::{Duration, Instant};

const POLL_PENDING_INTERVAL: Duration = Duration::from_millis(50);
const WGC_STALL_FALLBACK_DELAY: Duration = Duration::from_millis(1500);
const WGC_DESKTOP_WATCHDOG_DELAY: Duration = Duration::from_millis(1500);
const WGC_DESKTOP_WATCHDOG_INTERVAL: Duration = Duration::from_millis(800);
const WATCHDOG_INITIAL_MAD_THRESHOLD: f32 = 8.0;
const WATCHDOG_INITIAL_PHASH_THRESHOLD: u32 = 8;
const WATCHDOG_SELF_MAD_THRESHOLD: f32 = 2.2;
const WATCHDOG_SELF_AREA_THRESHOLD: f32 = 0.012;
const WATCHDOG_SELF_PHASH_THRESHOLD: u32 = 6;
const WGC_EVENT_CHANNEL_CAP: usize = 8;
const DYNAMIC_VIDEO_HZ: f32 = 1.5;

struct ReconnectState {
    generation: u64,
    prev_target: WindowIdentity,
    backoff: ReconnectBackoff,
    next_attempt_at: Instant,
    remaining_on_suspend: Option<Duration>,
}

struct CaptureWorkerState {
    ctx: WorkerContext,
    enumerator: Arc<dyn WindowEnumerator>,
    tracker: WindowTracker,
    ctrl_rx: Receiver<CaptureThreadCmd>,
    analysis_frame_tx: Sender<AnalysisFrameMsg>,
    analysis_frame_evict_rx: Receiver<AnalysisFrameMsg>,
    analysis_ctrl_tx: Sender<AnalysisControlCmd>,
    wgc_event_tx: Sender<CaptureThreadEvent>,
    wgc_event_rx: Receiver<CaptureThreadEvent>,
    session: Option<WgcCaptureSession>,
    session_started_at: Option<Instant>,
    last_wgc_change_at: Option<Instant>,
    last_wgc_luma: Option<GrayFrame>,
    print_window_only_mode: bool,
    force_refresh_on_resume: bool,
    fallback_engaged: bool,
    /// When `true`, periodic fallback polling ONLY uses zero-flicker desktop `BitBlt` (never
    /// `PrintWindow(PW_RENDERFULLCONTENT)`) so Chromium/Electron/DingTalk windows never flicker.
    fallback_desktop_only: bool,
    fallback_baseline_wgc_luma: Option<GrayFrame>,
    last_fallback_poll: Option<Instant>,
    last_watchdog_probe: Option<Instant>,
    last_emitted_luma: Option<GrayFrame>,
    last_watchdog_luma: Option<GrayFrame>,
    logged_watchdog_skip: bool,
    fallback_latest_full: Option<RawImageFrame>,
    current_target: Option<WindowIdentity>,
    preexisting_sibling_hwnds: Vec<isize>,
    current_generation: u64,
    app_config: AppConfig,
    gpu_backend: GpuBackend,
    dynamic_video_active: bool,
    paused_by_user: bool,
    suspended_for_power: bool,
    was_active_before_suspend: bool,
    reconnect_state: Option<ReconnectState>,
    should_exit: bool,
}

impl CaptureWorkerState {
    fn build_session_config(&self) -> CaptureSessionConfig {
        let effective_hz = if self.dynamic_video_active {
            self.app_config.analysis_hz.min(DYNAMIC_VIDEO_HZ)
        } else {
            self.app_config.analysis_hz
        };
        CaptureSessionConfig {
            hide_cursor: self.app_config.hide_cursor,
            hide_border_when_supported: self.app_config.hide_border_when_supported,
            analysis_hz: effective_hz,
            analysis_max_side: DEFAULT_LOW_RES_MAX_SIDE,
            // Keep WGC analysis feed full-frame so RegionDetector always sees the whole window;
            // high-res ROI readback crops the exact ROI from `latest_full_tex`.
            roi: NormalizedRoi::full(),
        }
    }

    fn apply_effective_session_config(&self) {
        if let Some(session) = &self.session {
            session.update_config(self.build_session_config());
        }
    }

    fn is_current_gen(&self) -> bool {
        self.current_generation != 0
            && self.current_generation == self.ctx.shared.generation()
            && !self.ctx.shared.is_shutdown_requested()
    }

    /// Allocates a brand-new `(wgc_event_tx, wgc_event_rx)` pair so late WinRT `Closed` or
    /// `DeviceResetNeeded` callbacks from a previous session can never reach a new/rebuilt session.
    fn reset_wgc_event_channel(&mut self) {
        let (tx, rx) = bounded(WGC_EVENT_CHANNEL_CAP);
        self.wgc_event_tx = tx;
        self.wgc_event_rx = rx;
    }

    fn target_matches_live_process(&self, target: &WindowIdentity) -> bool {
        if target.hwnd == 0 {
            return false;
        }
        match self.enumerator.query_window(target.hwnd) {
            Ok(Some(live)) => {
                live.pid == target.pid
                    && (target.process_start_time_100ns == 0
                        || live.process_start_time_100ns == 0
                        || live.process_start_time_100ns == target.process_start_time_100ns)
            }
            _ => false,
        }
    }

    fn snapshot_preexisting_siblings(&self, target: &WindowIdentity) -> Vec<isize> {
        let Ok(windows) = self.enumerator.enumerate_windows() else {
            return Vec::new();
        };
        windows
            .into_iter()
            .filter(|w| w.hwnd != target.hwnd && w.pid == target.pid)
            .map(|w| w.hwnd)
            .collect()
    }

    fn reset_fallback_state(&mut self) {
        self.last_wgc_change_at = None;
        self.last_wgc_luma = None;
        self.print_window_only_mode = false;
        self.force_refresh_on_resume = false;
        self.fallback_engaged = false;
        self.fallback_desktop_only = false;
        self.fallback_baseline_wgc_luma = None;
        self.last_fallback_poll = None;
        self.last_watchdog_probe = None;
        self.last_emitted_luma = None;
        self.last_watchdog_luma = None;
        self.logged_watchdog_skip = false;
        self.fallback_latest_full = None;
    }

    fn stop_active_session(&mut self) {
        if let Some(mut sess) = self.session.take() {
            sess.close_session();
        }
        self.reset_wgc_event_channel();
        self.session_started_at = None;
        self.reset_fallback_state();
        self.reconnect_state = None;
        self.dynamic_video_active = false;
        self.paused_by_user = false;
        let generation = self.current_generation;
        if generation != 0 {
            self.ctx
                .shared
                .update_for_generation(generation, &self.ctx.ui_event_tx, |st| {
                    st.capture_active = false;
                    st.reconnecting = false;
                    st.paused_minimized = false;
                    st.dynamic_video = false;
                    st.protected_black = false;
                    None
                });
        }
    }

    fn start_session_for_target(
        &mut self,
        generation: u64,
        target: WindowIdentity,
        gpu_backend: GpuBackend,
        config: AppConfig,
        in_place_restart: bool,
    ) {
        if in_place_restart {
            if let Some(mut sess) = self.session.take() {
                sess.close_session();
            }
            self.reset_wgc_event_channel();
            self.session_started_at = None;
            self.reset_fallback_state();
            self.reconnect_state = None;
        } else {
            self.stop_active_session();
        }

        if generation == 0
            || generation != self.ctx.shared.generation()
            || self.ctx.shared.is_shutdown_requested()
        {
            return;
        }
        self.current_generation = generation;
        if !in_place_restart {
            self.preexisting_sibling_hwnds = self.snapshot_preexisting_siblings(&target);
            self.suspended_for_power = false;
            self.was_active_before_suspend = false;
        }
        self.current_target = Some(target.clone());
        self.gpu_backend = gpu_backend;
        self.app_config = config;

        let sess_cfg = self.build_session_config();
        match WgcCaptureSession::start_with_backpressure(
            target.hwnd,
            gpu_backend,
            sess_cfg,
            self.wgc_event_tx.clone(),
            Some(self.wgc_event_rx.clone()),
        ) {
            Ok(mut sess) => {
                if !self.is_current_gen() {
                    sess.close_session();
                    self.current_target = None;
                    return;
                }
                if self.paused_by_user {
                    sess.set_paused(true);
                }
                let caps = sess.capabilities();
                let is_min = sess.is_minimized();
                let paused = self.paused_by_user;
                self.session = Some(sess);
                self.session_started_at = Some(Instant::now());
                self.reset_fallback_state();

                let applied = self.ctx.shared.update_for_generation(
                    generation,
                    &self.ctx.ui_event_tx,
                    |st| Some(st.target_ready(is_min, paused)),
                );
                if !applied {
                    if let Some(mut s) = self.session.take() {
                        s.close_session();
                    }
                    self.current_target = None;
                    return;
                }

                let _ = self
                    .analysis_ctrl_tx
                    .try_send(AnalysisControlCmd::SetPausedMinimized(is_min));
                self.ctx.shared.emit_event_for_generation(
                    generation,
                    &self.ctx.ui_event_tx,
                    UiEvent::CapabilitiesDetected(caps),
                );
            }
            Err(err) => {
                // If WGC session creation failed on a genuinely live Win32 window (e.g. virtual
                // display adapter / remote session), engage PrintWindow-only capture mode instead
                // of aborting capture.
                if self.target_matches_live_process(&target)
                    && hwnd_is_live_window(target.hwnd)
                    && (hwnd_is_iconic(target.hwnd)
                        || capture_window_full_print_window(target.hwnd).is_ok())
                {
                    let is_min = hwnd_is_iconic(target.hwnd);
                    let paused = self.paused_by_user;
                    tracing::warn!(
                        hwnd = format_args!("0x{:X}", target.hwnd),
                        error = %err,
                        "WgcCaptureSession start failed on live window; engaging PrintWindow fallback mode"
                    );
                    self.reset_fallback_state();
                    self.print_window_only_mode = true;
                    self.fallback_engaged = true;
                    self.session_started_at = Some(Instant::now());
                    let applied = self.ctx.shared.update_for_generation(
                        generation,
                        &self.ctx.ui_event_tx,
                        |st| Some(st.target_ready(is_min, paused)),
                    );
                    if !applied {
                        self.print_window_only_mode = false;
                        self.current_target = None;
                        return;
                    }
                    let _ = self
                        .analysis_ctrl_tx
                        .try_send(AnalysisControlCmd::SetPausedMinimized(is_min));
                    return;
                }

                tracing::error!(hwnd = target.hwnd, error = %err, "Failed to start WgcCaptureSession");
                self.current_target = None;
                let err_msg = err.to_string();
                let applied = self.ctx.shared.update_for_generation(
                    generation,
                    &self.ctx.ui_event_tx,
                    |st| {
                        st.capture_active = false;
                        st.reconnecting = false;
                        st.paused_by_user = false;
                        st.paused_minimized = false;
                        Some(CaptureStatus::Error(err_msg.clone()))
                    },
                );
                if applied {
                    let _ = self
                        .analysis_ctrl_tx
                        .try_send(AnalysisControlCmd::StopSessionForGeneration(generation));
                    self.ctx.shared.emit_ui_event(
                        &self.ctx.ui_event_tx,
                        UiEvent::Notification {
                            title: "Capture Start Failed".to_string(),
                            message: err_msg,
                            is_error: true,
                        },
                    );
                }
            }
        }
    }

    fn enter_reconnecting(&mut self) {
        if let Some(mut sess) = self.session.take() {
            sess.close_session();
        }
        self.reset_wgc_event_channel();
        self.reset_fallback_state();

        if !self.is_current_gen() {
            return;
        }
        let generation = self.current_generation;

        let Some(prev_target) = self.current_target.clone() else {
            self.ctx
                .shared
                .update_for_generation(generation, &self.ctx.ui_event_tx, |st| {
                    st.capture_active = false;
                    st.reconnecting = false;
                    Some(CaptureStatus::Idle)
                });
            return;
        };

        let mut backoff = ReconnectBackoff::new();
        let Some(first_delay) = backoff.next_delay() else {
            self.ctx
                .shared
                .update_for_generation(generation, &self.ctx.ui_event_tx, |st| {
                    st.capture_active = false;
                    st.reconnecting = false;
                    Some(CaptureStatus::Idle)
                });
            return;
        };

        if !self
            .ctx
            .shared
            .update_for_generation(generation, &self.ctx.ui_event_tx, |st| {
                st.reconnecting = true;
                st.paused_minimized = false;
                Some(CaptureStatus::Reconnecting)
            })
        {
            return;
        }

        self.reconnect_state = Some(ReconnectState {
            generation,
            prev_target,
            backoff,
            next_attempt_at: Instant::now() + first_delay,
            remaining_on_suspend: None,
        });
    }

    fn attempt_reconnect(&mut self) {
        let Some(mut state) = self.reconnect_state.take() else {
            return;
        };
        if state.generation == 0
            || state.generation != self.ctx.shared.generation()
            || self.ctx.shared.is_shutdown_requested()
        {
            return;
        }

        // 1. If the original HWND itself is still alive and belongs to the exact same process
        //    instance (e.g. transient GPU TDR / DisplayChange rebuild failure), reconnect to it first!
        let same_live_hwnd = self
            .enumerator
            .query_window(state.prev_target.hwnd)
            .ok()
            .flatten()
            .filter(|live| {
                live.is_visible
                    && !live.is_cloaked
                    && live.pid == state.prev_target.pid
                    && (state.prev_target.process_start_time_100ns == 0
                        || live.process_start_time_100ns == 0
                        || live.process_start_time_100ns
                            == state.prev_target.process_start_time_100ns)
            });

        // 2. Otherwise search for a newly created meeting window from the same process/exe,
        //    strictly excluding sibling HWNDs (like IM chat/lobby windows) that were already open
        //    before capture began.
        let candidate_opt = same_live_hwnd.or_else(|| match self.enumerator.enumerate_windows() {
            Ok(windows) => self.tracker.find_reconnect_target_excluding(
                &state.prev_target,
                &windows,
                &self.app_config.custom_process_rules,
                &self.preexisting_sibling_hwnds,
            ),
            Err(err) => {
                tracing::warn!(error = %err, "Window enumeration failed during reconnect");
                None
            }
        });

        if let Some(new_target) = candidate_opt {
            // Allocate fresh WGC event channel before reconnecting so zero stale events survive.
            self.reset_wgc_event_channel();
            let sess_cfg = self.build_session_config();
            match WgcCaptureSession::start_with_backpressure(
                new_target.hwnd,
                self.gpu_backend,
                sess_cfg,
                self.wgc_event_tx.clone(),
                Some(self.wgc_event_rx.clone()),
            ) {
                Ok(mut sess) => {
                    if state.generation != self.ctx.shared.generation()
                        || self.ctx.shared.is_shutdown_requested()
                    {
                        sess.close_session();
                        return;
                    }
                    if self.paused_by_user {
                        sess.set_paused(true);
                    }
                    let caps = sess.capabilities();
                    let is_min = sess.is_minimized();
                    let paused = self.paused_by_user;
                    let target_for_state = new_target.clone();
                    let applied = self.ctx.shared.update_for_generation(
                        state.generation,
                        &self.ctx.ui_event_tx,
                        |st| {
                            st.reconnected_target = Some(target_for_state);
                            Some(st.target_ready(is_min, paused))
                        },
                    );
                    if !applied {
                        sess.close_session();
                        return;
                    }
                    self.session = Some(sess);
                    self.session_started_at = Some(Instant::now());
                    self.reset_fallback_state();
                    self.preexisting_sibling_hwnds =
                        self.snapshot_preexisting_siblings(&new_target);
                    self.current_target = Some(new_target.clone());

                    let _ = self
                        .analysis_ctrl_tx
                        .try_send(AnalysisControlCmd::SetPausedMinimized(is_min));
                    self.ctx.shared.emit_event_for_generation(
                        state.generation,
                        &self.ctx.ui_event_tx,
                        UiEvent::TargetBound(new_target),
                    );
                    self.ctx.shared.emit_event_for_generation(
                        state.generation,
                        &self.ctx.ui_event_tx,
                        UiEvent::CapabilitiesDetected(caps),
                    );
                    tracing::info!("Reconnected WGC capture session to target window");
                    return;
                }
                Err(err) => {
                    // Fallback to PrintWindow-only mode during reconnect on virtual display / RDP
                    // sessions if the replacement window is genuinely live and capturable.
                    if hwnd_is_live_window(new_target.hwnd)
                        && (hwnd_is_iconic(new_target.hwnd)
                            || capture_window_full_print_window(new_target.hwnd).is_ok())
                    {
                        let is_min = hwnd_is_iconic(new_target.hwnd);
                        let paused = self.paused_by_user;
                        let target_for_state = new_target.clone();
                        let applied = self.ctx.shared.update_for_generation(
                            state.generation,
                            &self.ctx.ui_event_tx,
                            |st| {
                                st.reconnected_target = Some(target_for_state);
                                Some(st.target_ready(is_min, paused))
                            },
                        );
                        if !applied {
                            return;
                        }
                        self.reset_fallback_state();
                        self.print_window_only_mode = true;
                        self.fallback_engaged = true;
                        self.session_started_at = Some(Instant::now());
                        self.preexisting_sibling_hwnds =
                            self.snapshot_preexisting_siblings(&new_target);
                        self.current_target = Some(new_target.clone());
                        let _ = self
                            .analysis_ctrl_tx
                            .try_send(AnalysisControlCmd::SetPausedMinimized(is_min));
                        self.ctx.shared.emit_event_for_generation(
                            state.generation,
                            &self.ctx.ui_event_tx,
                            UiEvent::TargetBound(new_target),
                        );
                        tracing::warn!(
                            error = %err,
                            "Reconnected target window in PrintWindow-only fallback mode"
                        );
                        return;
                    }
                    tracing::debug!(error = %err, "Reconnect start_with_backpressure failed; will retry");
                }
            }
        }

        if state.generation != self.ctx.shared.generation()
            || self.ctx.shared.is_shutdown_requested()
        {
            return;
        }

        if let Some(delay) = state.backoff.next_delay() {
            state.next_attempt_at = Instant::now() + delay;
            self.reconnect_state = Some(state);
        } else {
            tracing::warn!(
                attempts = state.backoff.attempts(),
                elapsed_ms = state.backoff.elapsed().as_millis() as u64,
                "Target window reconnect exhausted"
            );
            let applied = self.ctx.shared.update_for_generation(
                state.generation,
                &self.ctx.ui_event_tx,
                |st| {
                    st.reconnecting = false;
                    st.capture_active = false;
                    st.paused_by_user = false;
                    st.paused_minimized = false;
                    st.worker_terminated_capture = true;
                    Some(CaptureStatus::Idle)
                },
            );
            self.current_target = None;
            if applied {
                let _ =
                    self.analysis_ctrl_tx
                        .try_send(AnalysisControlCmd::StopSessionForGeneration(
                            state.generation,
                        ));
                self.ctx.shared.emit_event_for_generation(
                    state.generation,
                    &self.ctx.ui_event_tx,
                    UiEvent::TargetUnbound,
                );
                self.ctx.shared.emit_ui_event(
                    &self.ctx.ui_event_tx,
                    UiEvent::Notification {
                        title: "Capture Target Closed".to_string(),
                        message:
                            "Target meeting window could not be reconnected within 30 seconds."
                                .to_string(),
                        is_error: false,
                    },
                );
            }
        }
    }

    fn restart_target_or_reconnect(&mut self, target: WindowIdentity) {
        if !self.is_current_gen() {
            return;
        }
        let generation = self.current_generation;
        self.reset_wgc_event_channel();
        let sess_cfg = self.build_session_config();
        match WgcCaptureSession::start_with_backpressure(
            target.hwnd,
            self.gpu_backend,
            sess_cfg,
            self.wgc_event_tx.clone(),
            Some(self.wgc_event_rx.clone()),
        ) {
            Ok(mut sess) => {
                if !self.is_current_gen() {
                    sess.close_session();
                    return;
                }
                if self.paused_by_user {
                    sess.set_paused(true);
                }
                let caps = sess.capabilities();
                let is_min = sess.is_minimized();
                let paused = self.paused_by_user;
                self.session = Some(sess);
                self.session_started_at = Some(Instant::now());
                self.reset_fallback_state();
                let applied = self.ctx.shared.update_for_generation(
                    generation,
                    &self.ctx.ui_event_tx,
                    |st| Some(st.target_ready(is_min, paused)),
                );
                if applied {
                    let _ = self
                        .analysis_ctrl_tx
                        .try_send(AnalysisControlCmd::SetPausedMinimized(is_min));
                    self.ctx.shared.emit_event_for_generation(
                        generation,
                        &self.ctx.ui_event_tx,
                        UiEvent::CapabilitiesDetected(caps),
                    );
                } else if let Some(mut s) = self.session.take() {
                    s.close_session();
                }
            }
            Err(err) => {
                tracing::warn!(
                    error = %err,
                    "WGC restart failed after power/display transition; entering Reconnecting"
                );
                self.enter_reconnecting();
            }
        }
    }

    fn handle_rebuild_session(&mut self) {
        if !self.is_current_gen() {
            return;
        }
        let generation = self.current_generation;
        if let Some(session) = self.session.as_mut() {
            match session.rebuild_session() {
                Ok(()) => {
                    // Drain any duplicate DeviceResetNeeded queued right before rebuild completed.
                    while self.wgc_event_rx.try_recv().is_ok() {}
                    let caps = session.capabilities();
                    let is_min = session.is_minimized();
                    let paused = self.paused_by_user;
                    if paused {
                        session.set_paused(true);
                    }
                    self.session_started_at = Some(Instant::now());
                    self.reset_fallback_state();
                    let applied = self.ctx.shared.update_for_generation(
                        generation,
                        &self.ctx.ui_event_tx,
                        |st| Some(st.target_ready(is_min, paused)),
                    );
                    if !applied {
                        return;
                    }
                    let _ = self
                        .analysis_ctrl_tx
                        .try_send(AnalysisControlCmd::SetPausedMinimized(is_min));
                    self.ctx.shared.emit_event_for_generation(
                        generation,
                        &self.ctx.ui_event_tx,
                        UiEvent::CapabilitiesDetected(caps),
                    );
                }
                Err(err) => {
                    tracing::warn!(error = %err, "WGC rebuild_session failed; checking reconnect");
                    self.enter_reconnecting();
                }
            }
        } else if !self.suspended_for_power
            && self.was_active_before_suspend
            && let Some(target) = self.current_target.clone()
        {
            self.was_active_before_suspend = false;
            self.restart_target_or_reconnect(target);
        }
    }

    fn handle_cmd(&mut self, cmd: CaptureThreadCmd) {
        match cmd {
            CaptureThreadCmd::StartTarget {
                generation,
                target,
                gpu_backend,
                config,
            } => {
                self.start_session_for_target(generation, target, gpu_backend, config, false);
            }
            CaptureThreadCmd::Control(ctrl) => match ctrl {
                CaptureControlCmd::RequestHighResRoi {
                    generation,
                    roi,
                    reply,
                    ..
                } => {
                    let res = if generation == 0
                        || generation != self.current_generation
                        || generation != self.ctx.shared.generation()
                        || self.ctx.shared.is_shutdown_requested()
                    {
                        Err(MeetingCaptureError::Capture(
                            "Stale session generation for RequestHighResRoi".to_string(),
                        ))
                    } else if self.suspended_for_power || self.reconnect_state.is_some() {
                        Err(MeetingCaptureError::Capture(
                            "Target capture is suspended or reconnecting".to_string(),
                        ))
                    } else if let Some(sess) = self.session.as_ref() {
                        let target_live_ok = !self.ctx.shared.is_protected_black()
                            && !sess.is_minimized()
                            && hwnd_is_live_window(sess.hwnd())
                            && !hwnd_is_iconic(sess.hwnd())
                            && self
                                .current_target
                                .as_ref()
                                .is_some_and(|t| self.target_matches_live_process(t));

                        if !self.fallback_engaged && sess.wgc_frame_count() > 0 {
                            match sess.readback_latest_high_res_roi(roi) {
                                Ok(frame) => Ok(frame),
                                Err(err) if target_live_ok => {
                                    capture_window_roi_unoccluded_desktop_bitblt(sess.hwnd(), roi)
                                        .or_else(|_| {
                                            capture_window_roi_print_window(sess.hwnd(), roi)
                                        })
                                        .or(Err(err))
                                }
                                Err(err) => Err(err),
                            }
                        } else if self.fallback_engaged || self.fallback_latest_full.is_some() {
                            // Prefer zero-flicker desktop BitBlt first when unoccluded; fall back
                            // to cached fresh fallback frame (never triggering PrintWindow flicker
                            // during desktop-only fallback!), and use PrintWindow only when
                            // desktop BitBlt & cache are both unavailable.
                            let desktop_res = if target_live_ok {
                                capture_window_roi_unoccluded_desktop_bitblt(sess.hwnd(), roi)
                            } else {
                                Err(MeetingCaptureError::Capture(
                                    "Target window not eligible for desktop BitBlt".to_string(),
                                ))
                            };
                            match desktop_res {
                                Ok(frame) => Ok(frame),
                                Err(desktop_err) => {
                                    if let Some(full) = &self.fallback_latest_full
                                        && target_live_ok
                                    {
                                        Ok(crop_raw_frame_to_roi(full, roi))
                                    } else if !self.fallback_desktop_only && target_live_ok {
                                        capture_window_roi_print_window(sess.hwnd(), roi).or_else(
                                            |pw_err| {
                                                if sess.wgc_frame_count() > 0 {
                                                    sess.readback_latest_high_res_roi(roi)
                                                } else {
                                                    Err(pw_err)
                                                }
                                            },
                                        )
                                    } else if sess.wgc_frame_count() > 0 {
                                        sess.readback_latest_high_res_roi(roi)
                                    } else if target_live_ok {
                                        capture_window_roi_print_window(sess.hwnd(), roi)
                                    } else {
                                        Err(desktop_err)
                                    }
                                }
                            }
                        } else {
                            match sess.readback_latest_high_res_roi(roi) {
                                Ok(frame) => Ok(frame),
                                Err(err) if target_live_ok => {
                                    capture_window_roi_unoccluded_desktop_bitblt(sess.hwnd(), roi)
                                        .or_else(|_| {
                                            capture_window_roi_print_window(sess.hwnd(), roi)
                                        })
                                        .or(Err(err))
                                }
                                Err(err) => Err(err),
                            }
                        }
                    } else if self.print_window_only_mode
                        && let Some(target) = &self.current_target
                        && self.target_matches_live_process(target)
                    {
                        capture_window_roi_unoccluded_desktop_bitblt(target.hwnd, roi)
                            .or_else(|_| capture_window_roi_print_window(target.hwnd, roi))
                    } else {
                        Err(MeetingCaptureError::Capture(
                            "No active capture target".to_string(),
                        ))
                    };
                    let _ = reply.send(res);
                }
                CaptureControlCmd::Pause => {
                    self.paused_by_user = true;
                    self.force_refresh_on_resume = false;
                    if let Some(sess) = &self.session {
                        sess.set_paused(true);
                    }
                }
                CaptureControlCmd::Resume => {
                    self.paused_by_user = false;
                    // Only trigger an immediate PrintWindow refresh on resume when WGC is not yet
                    // streaming frames (`wgc_frame_count == 0`) or fallback mode is active; calling
                    // `PrintWindow(PW_RENDERFULLCONTENT)` on an active Electron/Chromium/DComp WGC
                    // window causes visible screen flicker.
                    let wgc_streaming = !self.fallback_engaged
                        && !self.print_window_only_mode
                        && self
                            .session
                            .as_ref()
                            .is_some_and(|s| s.wgc_frame_count() > 0);
                    self.force_refresh_on_resume = !wgc_streaming;
                    if let Some(sess) = &self.session {
                        sess.set_paused(false);
                    }
                }
                CaptureControlCmd::Stop => {
                    self.stop_active_session();
                    self.current_target = None;
                    self.preexisting_sibling_hwnds.clear();
                }
                CaptureControlCmd::UpdateRoi(_) => {
                    // Keep WGC analysis stream full-frame; ROI cropping happens in RegionDetector/SlideDetector
                    // and during `RequestHighResRoi`.
                }
                CaptureControlCmd::UpdateConfig(cfg) => {
                    self.app_config.hide_cursor = cfg.hide_cursor;
                    self.app_config.hide_border_when_supported = cfg.hide_border_when_supported;
                    self.app_config.analysis_hz = cfg.analysis_hz;
                    self.apply_effective_session_config();
                }
            },
            CaptureThreadCmd::UpdateAppConfig(new_cfg) => {
                let backend_changed = new_cfg.gpu_backend != self.gpu_backend;
                self.app_config = new_cfg.clone();
                if backend_changed {
                    self.gpu_backend = new_cfg.gpu_backend;
                    if (self.session.is_some() || self.print_window_only_mode)
                        && self.is_current_gen()
                        && let Some(target) = self.current_target.clone()
                    {
                        self.start_session_for_target(
                            self.current_generation,
                            target,
                            self.gpu_backend,
                            new_cfg,
                            true,
                        );
                        return;
                    }
                }
                self.apply_effective_session_config();
            }
            CaptureThreadCmd::SetDynamicVideo(active) => {
                if self.dynamic_video_active != active {
                    self.dynamic_video_active = active;
                    self.apply_effective_session_config();
                }
            }
            CaptureThreadCmd::RebuildSession => {
                self.handle_rebuild_session();
            }
            CaptureThreadCmd::SuspendForPower => {
                if !self.suspended_for_power {
                    self.suspended_for_power = true;
                    self.was_active_before_suspend =
                        self.session.is_some() || self.print_window_only_mode;
                    if let Some(mut sess) = self.session.take() {
                        sess.close_session();
                    }
                    self.reset_wgc_event_channel();
                    self.print_window_only_mode = false;
                    if let Some(reconn) = self.reconnect_state.as_mut() {
                        reconn.remaining_on_suspend = Some(
                            reconn
                                .next_attempt_at
                                .saturating_duration_since(Instant::now()),
                        );
                    }
                }
            }
            CaptureThreadCmd::ResumeFromPower => {
                self.suspended_for_power = false;
                if let Some(reconn) = self.reconnect_state.as_mut()
                    && let Some(rem) = reconn.remaining_on_suspend.take()
                {
                    reconn.next_attempt_at = Instant::now() + rem;
                }
                if self.was_active_before_suspend && self.is_current_gen() {
                    self.was_active_before_suspend = false;
                    if let Some(target) = self.current_target.clone() {
                        self.restart_target_or_reconnect(target);
                    }
                }
            }
            CaptureThreadCmd::Shutdown => {
                self.stop_active_session();
                self.current_target = None;
                self.should_exit = true;
            }
        }
    }

    fn handle_wgc_event(&mut self, ev: CaptureThreadEvent) {
        match ev {
            CaptureThreadEvent::FrameAvailable => {
                let mut needs_reset = false;
                let mut target_closed = false;
                if let Some(session) = &self.session {
                    if let Err(err) = session.poll_pending_frame() {
                        tracing::warn!(error = %err, "poll_pending_frame on FrameAvailable failed");
                    }
                    needs_reset = session.needs_device_reset();
                    target_closed = session.is_closed();
                }
                if target_closed {
                    self.enter_reconnecting();
                } else if needs_reset {
                    self.handle_rebuild_session();
                }
            }
            CaptureThreadEvent::Frame(captured) => {
                self.force_refresh_on_resume = false;
                let frame_gray = captured.low_res.to_gray_frame();
                let wgc_content_changed = !captured.low_res.full_window_is_zero_black
                    && match self.last_wgc_luma.as_ref() {
                        None => true,
                        Some(prev) => frames_differ_significantly(prev, &captured.low_res),
                    };
                if wgc_content_changed {
                    self.last_wgc_change_at = Some(Instant::now());
                    self.last_wgc_luma = Some(frame_gray.clone());
                }

                if self.fallback_engaged && !self.print_window_only_mode {
                    // Only disengage desktop/PrintWindow fallback if WGC genuinely resumed
                    // delivering *updated* non-black frames rather than repeating a frozen frame.
                    let wgc_resumed_fresh = !captured.low_res.full_window_is_zero_black
                        && match self.fallback_baseline_wgc_luma.as_ref() {
                            None => true,
                            Some(base) => frames_differ_significantly(base, &captured.low_res),
                        };
                    if wgc_resumed_fresh {
                        tracing::info!(
                            "WGC resumed delivering updated frames; disengaging fallback polling"
                        );
                        self.fallback_engaged = false;
                        self.fallback_desktop_only = false;
                        self.fallback_baseline_wgc_luma = None;
                        self.fallback_latest_full = None;
                        self.last_watchdog_luma = None;
                    } else {
                        // Ignore frozen/duplicate WGC frame while fallback is actively streaming.
                        return;
                    }
                }
                if self.paused_by_user || self.ctx.shared.is_paused_by_user() {
                    return;
                }
                self.last_emitted_luma = Some(frame_gray);
                self.last_watchdog_luma = None;
                self.ctx.metrics.record_frame_received();
                let msg = AnalysisFrameMsg {
                    generation: self.current_generation,
                    frame: captured,
                };
                send_frame_drop_oldest(
                    &self.analysis_frame_tx,
                    &self.analysis_frame_evict_rx,
                    msg,
                    &self.ctx.metrics,
                );
            }
            CaptureThreadEvent::PausedMinimized(minimized) => {
                let generation = self.current_generation;
                let paused = self.paused_by_user;
                let applied = self.ctx.shared.update_for_generation(
                    generation,
                    &self.ctx.ui_event_tx,
                    |st| {
                        st.paused_minimized = minimized;
                        if !paused && !st.paused_by_user && !st.reconnecting && st.capture_active {
                            let next_status = if minimized {
                                CaptureStatus::PausedMinimized
                            } else if st.protected_black {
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
                    },
                );
                if applied {
                    let _ = self
                        .analysis_ctrl_tx
                        .try_send(AnalysisControlCmd::SetPausedMinimized(minimized));
                }
            }
            CaptureThreadEvent::TargetClosed => {
                tracing::info!("Target window closed; entering Reconnecting state");
                self.enter_reconnecting();
            }
            CaptureThreadEvent::DeviceResetNeeded(reason) => {
                tracing::warn!(reason = %reason, "WGC device reset requested; rebuilding session");
                self.handle_rebuild_session();
            }
            CaptureThreadEvent::Error(msg) => {
                tracing::warn!(error = %msg, "WGC capture session error");
            }
        }
    }

    fn run(mut self) {
        let mut last_poll_tick = Instant::now();
        while !self.should_exit && !self.ctx.shared.is_shutdown_requested() {
            // A writer failure can invalidate a generation independently of the capture queue.
            if self.current_generation != 0 && !self.is_current_gen() {
                self.stop_active_session();
                self.current_generation = 0;
                self.current_target = None;
                self.preexisting_sibling_hwnds.clear();
            }
            if let Some(ref reconn) = self.reconnect_state {
                if self.suspended_for_power {
                    match self.ctrl_rx.recv() {
                        Ok(cmd) => self.handle_cmd(cmd),
                        Err(_) => self.should_exit = true,
                    }
                    continue;
                }
                let wait = reconn
                    .next_attempt_at
                    .saturating_duration_since(Instant::now());
                match self.ctrl_rx.recv_timeout(wait) {
                    Ok(cmd) => self.handle_cmd(cmd),
                    Err(crossbeam_channel::RecvTimeoutError::Timeout) => {
                        self.attempt_reconnect();
                    }
                    Err(crossbeam_channel::RecvTimeoutError::Disconnected) => {
                        self.should_exit = true;
                    }
                }
                continue;
            }

            let needs_poll =
                (self.session.is_some() || self.print_window_only_mode) && !self.paused_by_user;
            let mut next_ctrl = None;
            let mut next_wgc = None;
            let mut timed_out = false;

            {
                let mut sel = Select::new();
                let ctrl_idx = sel.recv(&self.ctrl_rx);
                let wgc_idx = sel.recv(&self.wgc_event_rx);

                if needs_poll {
                    let wait = POLL_PENDING_INTERVAL.saturating_sub(last_poll_tick.elapsed());
                    match sel.select_timeout(wait) {
                        Ok(oper) => {
                            let idx = oper.index();
                            if idx == ctrl_idx {
                                next_ctrl = Some(oper.recv(&self.ctrl_rx));
                            } else if idx == wgc_idx {
                                next_wgc = Some(oper.recv(&self.wgc_event_rx));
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
                        next_wgc = Some(oper.recv(&self.wgc_event_rx));
                    }
                }
            }

            if let Some(res) = next_ctrl {
                match res {
                    Ok(cmd) => self.handle_cmd(cmd),
                    Err(_) => self.should_exit = true,
                }
            } else if let Some(Ok(ev)) = next_wgc {
                self.handle_wgc_event(ev);
            }

            // Always run periodic WGC pool-drain, zero-frame fallback, and zero-flicker desktop
            // BitBlt watchdog checks on schedule even when `wgc_event_rx` or `ctrl_rx` has traffic.
            //
            // Key flicker-prevention invariant:
            // - When WGC has already started (`wgc_count > 0`) on a Chromium/Electron/DirectComposition
            //   window (e.g. DingTalk), WGC may stall on child surface updates. Probing with
            //   `PrintWindow(PW_RENDERFULLCONTENT)` causes visible flickering, so we NEVER call
            //   `PrintWindow` in the watchdog or desktop-only fallback — we ONLY use read-only,
            //   strictly occlusion-checked `GetDC(None) + BitBlt(..., SRCCOPY)`.
            if needs_poll
                && !self.should_exit
                && self.reconnect_state.is_none()
                && (timed_out || last_poll_tick.elapsed() >= POLL_PENDING_INTERVAL)
            {
                last_poll_tick = Instant::now();
                let mut needs_reset = false;
                let mut target_closed = false;
                let mut try_fallback_poll = false;
                let mut run_desktop_watchdog = false;
                let mut active_backend = crate::config::types::ActiveGpuBackend::None;

                if let Some(session) = &self.session {
                    if let Err(err) = session.poll_pending_frame() {
                        tracing::debug!(error = %err, "poll_pending_frame failed");
                    }
                    needs_reset = session.needs_device_reset();
                    target_closed = session.is_closed();
                    let wgc_count = session.wgc_frame_count();
                    let can_poll_window = !needs_reset
                        && !target_closed
                        && !session.is_paused()
                        && !session.is_minimized()
                        && !hwnd_is_iconic(session.hwnd());

                    if self.fallback_engaged {
                        if can_poll_window {
                            try_fallback_poll = true;
                            active_backend = session.active_backend();
                        }
                    } else if can_poll_window
                        && should_poll_initial_fallback(
                            self.fallback_engaged,
                            self.force_refresh_on_resume,
                            wgc_count,
                            self.session_started_at
                                .map(|t| t.elapsed())
                                .unwrap_or(Duration::ZERO),
                        )
                    {
                        try_fallback_poll = true;
                        active_backend = session.active_backend();
                    } else if can_poll_window
                        && wgc_count > 0
                        && !self.ctx.shared.is_protected_black()
                    {
                        let stale_since = self.last_wgc_change_at.or(self.session_started_at);
                        if stale_since.is_some_and(|t| t.elapsed() >= WGC_DESKTOP_WATCHDOG_DELAY)
                            && self
                                .last_watchdog_probe
                                .is_none_or(|p| p.elapsed() >= WGC_DESKTOP_WATCHDOG_INTERVAL)
                        {
                            run_desktop_watchdog = true;
                            active_backend = session.active_backend();
                        }
                    }
                } else if self.print_window_only_mode
                    && let Some(ref target) = self.current_target
                {
                    if !hwnd_is_live_window(target.hwnd) {
                        target_closed = true;
                    } else if !hwnd_is_iconic(target.hwnd) {
                        try_fallback_poll = true;
                    }
                }

                if target_closed {
                    self.enter_reconnecting();
                } else if needs_reset {
                    self.handle_rebuild_session();
                } else if try_fallback_poll && let Some(target) = self.current_target.as_ref() {
                    let eff_hz = if self.dynamic_video_active {
                        self.app_config.analysis_hz.min(DYNAMIC_VIDEO_HZ)
                    } else {
                        self.app_config.analysis_hz
                    }
                    .clamp(1.0, 10.0);
                    let interval = Duration::from_millis((1000.0 / eff_hz).round() as u64);
                    let due = self.force_refresh_on_resume
                        || self
                            .last_fallback_poll
                            .is_none_or(|last| last.elapsed() >= interval);
                    if due && !interactive_move_in_progress() {
                        // Verify the process before each actual fallback sample,
                        // not on every 50 ms housekeeping tick.
                        if !self.target_matches_live_process(target) {
                            self.enter_reconnecting();
                            continue;
                        }
                        let was_resume_refresh = self.force_refresh_on_resume;
                        self.force_refresh_on_resume = false;
                        self.last_fallback_poll = Some(Instant::now());
                        if !was_resume_refresh && !self.fallback_engaged {
                            self.fallback_engaged = true;
                            self.fallback_desktop_only = false;
                            self.fallback_baseline_wgc_luma = self.last_wgc_luma.clone();
                            tracing::warn!(
                                hwnd = format_args!("0x{:X}", target.hwnd),
                                "WGC delivered 0 frames after 1500ms; engaging desktop BitBlt / PrintWindow fallback while WGC stays listening"
                            );
                        }
                        // Always try zero-flicker desktop BitBlt first when unoccluded; only fall
                        // back to PrintWindow when `fallback_desktop_only == false` (0-frame WGC
                        // or PrintWindow-only virtual adapter mode).
                        let captured_full =
                            match capture_window_unoccluded_desktop_bitblt(target.hwnd) {
                                Ok(full) => Ok(full),
                                Err(desktop_err) if self.fallback_desktop_only => Err(desktop_err),
                                Err(_) => capture_window_full_print_window(target.hwnd),
                            };
                        match captured_full {
                            Ok(full) => {
                                if let Some(captured) = build_analysis_frame_from_full(
                                    &full,
                                    NormalizedRoi::full(),
                                    DEFAULT_LOW_RES_MAX_SIDE,
                                    active_backend,
                                ) {
                                    if self.fallback_engaged {
                                        self.fallback_latest_full = Some(full);
                                    }
                                    self.last_emitted_luma = Some(captured.low_res.to_gray_frame());
                                    self.ctx.metrics.record_frame_received();
                                    let msg = AnalysisFrameMsg {
                                        generation: self.current_generation,
                                        frame: captured,
                                    };
                                    send_frame_drop_oldest(
                                        &self.analysis_frame_tx,
                                        &self.analysis_frame_evict_rx,
                                        msg,
                                        &self.ctx.metrics,
                                    );
                                }
                            }
                            Err(err) => {
                                tracing::debug!(error = %err, "Fallback poll skipped");
                            }
                        }
                    }
                } else if run_desktop_watchdog
                    && !interactive_move_in_progress()
                    && let Some(target) = self.current_target.as_ref()
                {
                    self.last_watchdog_probe = Some(Instant::now());
                    // Zero-flicker read-only desktop BitBlt probe (strictly requires target window
                    // to be unoccluded; NEVER calls PrintWindow).
                    match capture_window_unoccluded_desktop_bitblt(target.hwnd) {
                        Ok(full) => {
                            self.logged_watchdog_skip = false;
                            if let Some(captured) = build_analysis_frame_from_full(
                                &full,
                                NormalizedRoi::full(),
                                DEFAULT_LOW_RES_MAX_SIDE,
                                active_backend,
                            ) && !captured.low_res.full_window_is_zero_black
                            {
                                let changed = watchdog_frame_indicates_wgc_stall(
                                    self.last_watchdog_luma.as_ref(),
                                    self.last_emitted_luma.as_ref(),
                                    &captured.low_res,
                                );
                                self.last_watchdog_luma = Some(captured.low_res.to_gray_frame());
                                if changed {
                                    tracing::warn!(
                                        hwnd = format_args!("0x{:X}", target.hwnd),
                                        "WGC stalled while unoccluded window visibly changed; engaging zero-flicker desktop BitBlt fallback"
                                    );
                                    self.fallback_engaged = true;
                                    self.fallback_desktop_only = true;
                                    self.fallback_baseline_wgc_luma = self.last_wgc_luma.clone();
                                    self.last_fallback_poll = Some(Instant::now());
                                    self.fallback_latest_full = Some(full);
                                    self.last_emitted_luma = Some(captured.low_res.to_gray_frame());
                                    self.ctx.metrics.record_frame_received();
                                    let msg = AnalysisFrameMsg {
                                        generation: self.current_generation,
                                        frame: captured,
                                    };
                                    send_frame_drop_oldest(
                                        &self.analysis_frame_tx,
                                        &self.analysis_frame_evict_rx,
                                        msg,
                                        &self.ctx.metrics,
                                    );
                                }
                            }
                        }
                        Err(err) => {
                            if !self.logged_watchdog_skip {
                                self.logged_watchdog_skip = true;
                                tracing::info!(
                                    hwnd = format_args!("0x{:X}", target.hwnd),
                                    reason = %err,
                                    "Desktop BitBlt watchdog probe skipped"
                                );
                            }
                        }
                    }
                }
            }
        }

        self.stop_active_session();
    }
}

pub fn spawn_capture_thread(
    ctx: WorkerContext,
    enumerator: Arc<dyn WindowEnumerator>,
    ctrl_rx: Receiver<CaptureThreadCmd>,
    analysis_frame_tx: Sender<AnalysisFrameMsg>,
    analysis_frame_evict_rx: Receiver<AnalysisFrameMsg>,
    analysis_ctrl_tx: Sender<AnalysisControlCmd>,
    initial_config: AppConfig,
) -> Result<std::thread::JoinHandle<()>> {
    std::thread::Builder::new()
        .name("mc-capture".to_string())
        .spawn(move || {
            let _ro_guard = match RoInitGuard::new() {
                Ok(g) => Some(g),
                Err(err) => {
                    tracing::error!(error = %err, "RoInitGuard failed on mc-capture thread");
                    None
                }
            };

            let (wgc_event_tx, wgc_event_rx) = bounded(WGC_EVENT_CHANNEL_CAP);
            let worker = CaptureWorkerState {
                ctx,
                enumerator,
                tracker: WindowTracker::new(),
                ctrl_rx,
                analysis_frame_tx,
                analysis_frame_evict_rx,
                analysis_ctrl_tx,
                wgc_event_tx,
                wgc_event_rx,
                session: None,
                session_started_at: None,
                last_wgc_change_at: None,
                last_wgc_luma: None,
                print_window_only_mode: false,
                force_refresh_on_resume: false,
                fallback_engaged: false,
                fallback_desktop_only: false,
                fallback_baseline_wgc_luma: None,
                last_fallback_poll: None,
                last_watchdog_probe: None,
                last_emitted_luma: None,
                last_watchdog_luma: None,
                logged_watchdog_skip: false,
                fallback_latest_full: None,
                current_target: None,
                preexisting_sibling_hwnds: Vec::new(),
                current_generation: 0,
                gpu_backend: initial_config.gpu_backend,
                app_config: initial_config,
                dynamic_video_active: false,
                paused_by_user: false,
                suspended_for_power: false,
                was_active_before_suspend: false,
                reconnect_state: None,
                should_exit: false,
            };
            worker.run();
        })
        .map_err(|e| {
            MeetingCaptureError::Capture(format!("Failed to spawn mc-capture thread: {e}"))
        })
}

/// Synchronous GDI sampling can compete with a foreground drag for the
/// compositor. Only postpone automatic probes. WGC and explicit snapshots
/// stay live, and the next tick retries after the user releases the window.
fn interactive_move_in_progress() -> bool {
    use windows::Win32::UI::WindowsAndMessaging::{
        GUI_INMOVESIZE, GUITHREADINFO, GetGUIThreadInfo,
    };
    let mut info = GUITHREADINFO {
        cbSize: std::mem::size_of::<GUITHREADINFO>() as u32,
        ..Default::default()
    };
    // Thread 0 queries the current foreground input queue. Failure is benign.
    unsafe { GetGUIThreadInfo(0, &mut info).is_ok() && info.flags.contains(GUI_INMOVESIZE) }
}

fn hwnd_is_live_window(hwnd: isize) -> bool {
    if hwnd == 0 {
        return false;
    }
    #[cfg(windows)]
    {
        use windows::Win32::Foundation::HWND;
        use windows::Win32::UI::WindowsAndMessaging::IsWindow;
        unsafe { IsWindow(Some(HWND(hwnd as *mut core::ffi::c_void))).as_bool() }
    }
    #[cfg(not(windows))]
    {
        false
    }
}

fn hwnd_is_iconic(hwnd: isize) -> bool {
    if hwnd == 0 {
        return false;
    }
    #[cfg(windows)]
    {
        use windows::Win32::Foundation::HWND;
        use windows::Win32::UI::WindowsAndMessaging::IsIconic;
        unsafe { IsIconic(HWND(hwnd as *mut core::ffi::c_void)).as_bool() }
    }
    #[cfg(not(windows))]
    {
        false
    }
}

/// Determines whether initial zero-frame fallback polling should engage.
fn should_poll_initial_fallback(
    fallback_engaged: bool,
    force_refresh_on_resume: bool,
    wgc_frame_count: u64,
    session_elapsed: Duration,
) -> bool {
    if fallback_engaged || force_refresh_on_resume {
        return true;
    }
    wgc_frame_count == 0 && session_elapsed >= WGC_STALL_FALLBACK_DELAY
}

/// Returns `true` when `next` differs meaningfully from `prev` (filtering out frozen/repeat frames).
fn frames_differ_significantly(prev: &GrayFrame, next: &LowResFrame) -> bool {
    if !next.is_valid() || next.full_window_is_zero_black {
        return false;
    }
    let next_view = next.as_gray_view();
    let diff = global_diff_metrics(next_view, prev.as_view(), 12);
    if diff.mad > WATCHDOG_SELF_MAD_THRESHOLD
        || diff.changed_area_ratio > WATCHDOG_SELF_AREA_THRESHOLD
    {
        return true;
    }
    if diff.changed_area_ratio > 0.005 {
        let ph = phash_hamming(compute_phash(next_view), compute_phash(prev.as_view()));
        return ph >= WATCHDOG_SELF_PHASH_THRESHOLD;
    }
    false
}

/// Evaluates whether a zero-flicker desktop `BitBlt` watchdog probe shows the target window
/// visibly changed while WGC stayed silent or frozen.
fn watchdog_frame_indicates_wgc_stall(
    last_watchdog: Option<&GrayFrame>,
    last_emitted: Option<&GrayFrame>,
    probe: &LowResFrame,
) -> bool {
    if !probe.is_valid() || probe.full_window_is_zero_black {
        return false;
    }
    if let Some(prev_pw) = last_watchdog {
        return frames_differ_significantly(prev_pw, probe);
    }
    if let Some(prev_wgc) = last_emitted {
        let probe_view = probe.as_gray_view();
        let diff = global_diff_metrics(probe_view, prev_wgc.as_view(), 12);
        let phash_dist =
            phash_hamming(compute_phash(probe_view), compute_phash(prev_wgc.as_view()));
        return diff.mad > WATCHDOG_INITIAL_MAD_THRESHOLD
            || (diff.changed_area_ratio > 0.01
                && diff.mad > 1.8
                && phash_dist >= WATCHDOG_INITIAL_PHASH_THRESHOLD);
    }
    false
}

#[cfg(test)]
mod tests {
    use super::*;

    fn solid_gray(w: u32, h: u32, val: u8) -> GrayFrame {
        GrayFrame::new(w, h, vec![val; (w * h) as usize]).unwrap()
    }

    fn solid_low_res(w: u32, h: u32, val: u8, zero_black: bool) -> LowResFrame {
        LowResFrame {
            width: w,
            height: h,
            luma: vec![val; (w * h) as usize],
            full_window_is_zero_black: zero_black,
            mono_ms: 1000,
        }
    }

    #[test]
    fn desktop_watchdog_policy_avoids_false_triggers_and_catches_stalled_wgc() {
        // Initial fallback never triggers before stall delay or once WGC delivered frames.
        assert!(!should_poll_initial_fallback(
            false,
            false,
            1,
            Duration::from_secs(60)
        ));
        assert!(!should_poll_initial_fallback(
            false,
            false,
            0,
            Duration::from_millis(500)
        ));
        assert!(should_poll_initial_fallback(
            false,
            false,
            0,
            WGC_STALL_FALLBACK_DELAY
        ));

        // Probe #1 ignores slight WGC-vs-Desktop uniform offset & 1px border shift, catches sparse slide flip.
        let wgc_flat = solid_gray(320, 180, 200);
        let minor_shift = solid_low_res(320, 180, 203, false);
        assert!(!watchdog_frame_indicates_wgc_stall(
            None,
            Some(&wgc_flat),
            &minor_shift
        ));

        let mut slide_a = vec![245_u8; 320 * 180];
        let mut slide_a_1px = vec![245_u8; 320 * 180];
        let mut slide_b = vec![245_u8; 320 * 180];
        for y in 20..36 {
            for x in 20..180 {
                slide_a[y * 320 + x] = 30;
                slide_a_1px[y * 320 + (x + 1)] = 30;
            }
        }
        for y in 120..140 {
            for x in 130..300 {
                slide_b[y * 320 + x] = 30;
            }
        }
        let wgc_a = GrayFrame::new(320, 180, slide_a).unwrap();
        let probe_1px = LowResFrame {
            width: 320,
            height: 180,
            luma: slide_a_1px,
            full_window_is_zero_black: false,
            mono_ms: 2000,
        };
        assert!(!watchdog_frame_indicates_wgc_stall(
            None,
            Some(&wgc_a),
            &probe_1px
        ));
        let probe_b = LowResFrame {
            width: 320,
            height: 180,
            luma: slide_b,
            full_window_is_zero_black: false,
            mono_ms: 2000,
        };
        assert!(watchdog_frame_indicates_wgc_stall(
            None,
            Some(&wgc_a),
            &probe_b
        ));

        // Frozen WGC repeat frame must NOT count as a content change.
        let repeat_a = LowResFrame {
            width: 320,
            height: 180,
            luma: wgc_a.luma.clone(),
            full_window_is_zero_black: false,
            mono_ms: 3000,
        };
        assert!(!frames_differ_significantly(&wgc_a, &repeat_a));
        assert!(frames_differ_significantly(&wgc_a, &probe_b));
    }
}
