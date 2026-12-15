use super::UiWake;
use super::export_worker::{ExportJob, ExportQueue, Output};
use crate::adapters::AdapterRegistry;
use crate::app::analysis_worker::spawn_analysis_thread;
use crate::app::capture_worker::spawn_capture_thread;
use crate::app::types::{
    ANALYSIS_CTRL_CHANNEL_CAP, ANALYSIS_FRAME_CHANNEL_CAP, AnalysisControlCmd, AnalysisFrameMsg,
    CAPTURE_CTRL_CHANNEL_CAP, CaptureThreadCmd, SAVE_SLIDE_CHANNEL_CAP, SYSTEM_EVENT_CHANNEL_CAP,
    SaveSlideTask, SharedRuntimeState, SystemEvent, UI_CMD_CHANNEL_CAP, UI_EVENT_CHANNEL_CAP,
    WorkerContext,
};
use crate::app::writer_worker::spawn_writer_thread;
use crate::capture::{CaptureCapabilities, CaptureControlCmd};
use crate::config::types::{
    AppConfig, BindingMode, CaptureMode, CaptureReason, CaptureStatus, MeetingCaptureError,
    NormalizedRoi, PixelSize, Result, RoiSource, UiCommand, UiEvent, WindowIdentity,
};
use crate::diagnostics::{
    MetricsSnapshot, MetricsTracker, ProcessResourceSampler, ProcessResourceSnapshot,
};
use crate::storage::ThumbnailCache;
use crate::window::{AutoMatchResult, Win32WindowEnumerator, WindowEnumerator, WindowTracker};
use crossbeam_channel::{Receiver, Sender, bounded};
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::thread::JoinHandle;
use std::time::{Duration, Instant};

const UI_WORKER_SEND_TIMEOUT: Duration = Duration::from_millis(250);
const CAPTURE_JOIN_TIMEOUT: Duration = Duration::from_millis(1500);
const WRITER_JOIN_TIMEOUT: Duration = Duration::from_millis(2500);

pub struct AppOrchestrator {
    config: AppConfig,
    data_dir: PathBuf,
    metrics: Arc<MetricsTracker>,
    resource_sampler: ProcessResourceSampler,
    adapter_registry: AdapterRegistry,
    window_tracker: WindowTracker,
    window_enumerator: Arc<dyn WindowEnumerator>,
    thumbnail_cache: ThumbnailCache,
    shared: Arc<SharedRuntimeState>,
    ui_cmd_tx: Sender<UiCommand>,
    ui_cmd_rx: Receiver<UiCommand>,
    ui_event_tx: Sender<UiEvent>,
    ui_event_rx: Option<Receiver<UiEvent>>,
    ui_event_rx_peek: Receiver<UiEvent>,
    system_event_tx: Sender<SystemEvent>,
    system_event_rx: Receiver<SystemEvent>,
    capture_ctrl_tx: Option<Sender<CaptureThreadCmd>>,
    analysis_ctrl_tx: Option<Sender<AnalysisControlCmd>>,
    analysis_frame_tx: Option<Sender<AnalysisFrameMsg>>,
    writer_tx: Option<Sender<SaveSlideTask>>,
    folder_reply: Option<Receiver<Result<PathBuf>>>,
    capture_thread: Option<JoinHandle<()>>,
    analysis_thread: Option<JoinHandle<()>>,
    writer_thread: Option<JoinHandle<()>>,
    exports: Option<ExportQueue>,
    bound_target: Option<WindowIdentity>,
    pending_confirm_target: Option<WindowIdentity>,
    manual_roi: Option<NormalizedRoi>,
    current_status: CaptureStatus,
    config_dirty_for_ui: bool,
    exclude_self_pid: bool,
    is_shutdown: bool,
}

impl AppOrchestrator {
    pub fn new(config: AppConfig, data_dir: impl Into<PathBuf>) -> Result<Self> {
        Self::with_enumerator(config, data_dir, Arc::new(Win32WindowEnumerator::new()))
    }

    pub fn with_enumerator(
        config: AppConfig,
        data_dir: impl Into<PathBuf>,
        window_enumerator: Arc<dyn WindowEnumerator>,
    ) -> Result<Self> {
        let config = config.validated();
        let data_dir = data_dir.into();
        let metrics = Arc::new(MetricsTracker::new());
        let shared = Arc::new(SharedRuntimeState::new());
        let thumbnail_cache = ThumbnailCache::new(config.thumbnail_cache_bytes);

        let (ui_cmd_tx, ui_cmd_rx) = bounded(UI_CMD_CHANNEL_CAP);
        let (ui_event_tx, ui_event_rx) = bounded(UI_EVENT_CHANNEL_CAP);
        let ui_event_rx_peek = ui_event_rx.clone();
        let (system_event_tx, system_event_rx) = bounded(SYSTEM_EVENT_CHANNEL_CAP);

        let (capture_ctrl_tx, capture_ctrl_rx) = bounded(CAPTURE_CTRL_CHANNEL_CAP);
        let (analysis_frame_tx, analysis_frame_rx) = bounded(ANALYSIS_FRAME_CHANNEL_CAP);
        let (analysis_ctrl_tx, analysis_ctrl_rx) = bounded(ANALYSIS_CTRL_CHANNEL_CAP);
        let (writer_tx, writer_rx) = bounded(SAVE_SLIDE_CHANNEL_CAP);

        let worker_ctx = WorkerContext {
            shared: Arc::clone(&shared),
            metrics: Arc::clone(&metrics),
            ui_event_tx: ui_event_tx.clone(),
        };

        let exports = ExportQueue::start(worker_ctx.clone(), data_dir.clone())?;
        let writer_thread = spawn_writer_thread(
            worker_ctx.clone(),
            data_dir.clone(),
            writer_rx,
            analysis_ctrl_tx.clone(),
            config.image_resolution,
            config.image_quality,
        )?;

        let analysis_thread = match spawn_analysis_thread(
            worker_ctx.clone(),
            analysis_ctrl_rx,
            analysis_frame_rx.clone(),
            capture_ctrl_tx.clone(),
            writer_tx.clone(),
            config.clone(),
        ) {
            Ok(handle) => handle,
            Err(err) => {
                let _ = writer_tx.send(SaveSlideTask::Shutdown);
                let _ = writer_thread.join();
                return Err(err);
            }
        };

        let capture_thread = match spawn_capture_thread(
            worker_ctx,
            Arc::clone(&window_enumerator),
            capture_ctrl_rx,
            analysis_frame_tx.clone(),
            analysis_frame_rx,
            analysis_ctrl_tx.clone(),
            config.clone(),
        ) {
            Ok(handle) => handle,
            Err(err) => {
                let _ = analysis_ctrl_tx.send(AnalysisControlCmd::Shutdown);
                let _ = analysis_thread.join();
                let _ = writer_tx.send(SaveSlideTask::Shutdown);
                let _ = writer_thread.join();
                return Err(err);
            }
        };

        Ok(Self {
            config,
            data_dir,
            metrics,
            resource_sampler: ProcessResourceSampler::new(),
            adapter_registry: AdapterRegistry::new(),
            window_tracker: WindowTracker::new(),
            window_enumerator,
            thumbnail_cache,
            shared,
            ui_cmd_tx,
            ui_cmd_rx,
            ui_event_tx,
            ui_event_rx: Some(ui_event_rx),
            ui_event_rx_peek,
            system_event_tx,
            system_event_rx,
            capture_ctrl_tx: Some(capture_ctrl_tx),
            analysis_ctrl_tx: Some(analysis_ctrl_tx),
            analysis_frame_tx: Some(analysis_frame_tx),
            writer_tx: Some(writer_tx),
            folder_reply: None,
            capture_thread: Some(capture_thread),
            analysis_thread: Some(analysis_thread),
            writer_thread: Some(writer_thread),
            exports: Some(exports),
            bound_target: None,
            pending_confirm_target: None,
            manual_roi: None,
            current_status: CaptureStatus::Idle,
            config_dirty_for_ui: false,
            exclude_self_pid: false,
            is_shutdown: false,
        })
    }

    pub fn set_exclude_self_pid(&mut self, exclude: bool) {
        self.exclude_self_pid = exclude;
    }

    fn enumerate_filtered_windows(&self) -> Result<Vec<WindowIdentity>> {
        let mut windows = self.window_enumerator.enumerate_windows()?;
        if self.exclude_self_pid {
            let self_pid = std::process::id();
            windows.retain(|w| w.pid != self_pid);
        }
        Ok(windows)
    }

    fn resolve_live_window(&self, expected: &WindowIdentity) -> Option<WindowIdentity> {
        let live = self
            .window_enumerator
            .query_window(expected.hwnd)
            .ok()
            .flatten()
            .or_else(|| {
                self.enumerate_filtered_windows()
                    .ok()
                    .and_then(|list| list.into_iter().find(|w| w.hwnd == expected.hwnd))
            })?;
        if self.exclude_self_pid && live.pid == std::process::id() {
            return None;
        }
        if is_same_process_instance(expected, &live) {
            Some(live)
        } else {
            None
        }
    }

    fn is_hwnd_foreground_for_target(&self, target: &WindowIdentity, fg_hwnd: isize) -> bool {
        if fg_hwnd == 0 {
            return false;
        }
        if fg_hwnd == target.hwnd {
            return true;
        }
        self.window_enumerator
            .query_window(fg_hwnd)
            .ok()
            .flatten()
            .is_some_and(|fg| is_same_process_instance(target, &fg))
    }

    pub fn config(&self) -> &AppConfig {
        &self.config
    }

    pub fn data_dir(&self) -> &Path {
        &self.data_dir
    }

    #[cfg(test)]
    pub(crate) fn simulate_recording_status(&self, mode: crate::AudioMode) {
        let generation = self.shared.begin_new_generation(false);
        self.shared.emit_event_for_generation(
            generation,
            &self.ui_event_tx,
            UiEvent::RecordingChanged(mode),
        );
    }

    #[cfg(test)]
    pub(crate) fn writer_fixture(&self) -> (WorkerContext, Sender<SaveSlideTask>) {
        (
            WorkerContext {
                shared: self.shared.clone(),
                metrics: self.metrics.clone(),
                ui_event_tx: self.ui_event_tx.clone(),
            },
            self.writer_tx.as_ref().unwrap().clone(),
        )
    }

    pub(crate) fn recording_mode(&self) -> crate::AudioMode {
        self.shared.recording_mode()
    }

    pub(crate) fn take_missed_status(&self) -> Option<CaptureStatus> {
        self.shared.take_missed_status()
    }

    pub(crate) fn latest_exportable(&self) -> Option<Receiver<Result<Option<String>>>> {
        let (send, reply) = bounded(1);
        if let Some(analysis) = &self.analysis_ctrl_tx
            && analysis
                .try_send(AnalysisControlCmd::LatestExportable(send))
                .is_ok()
        {
            return Some(reply);
        }
        self.report_busy();
        None
    }

    /// Called after draining UI events. A single writer-ordered scan reconciles
    /// any number of missed gallery deltas without blocking either thread.
    /// Returns false only when the caller should retry on the next frame.
    pub(crate) fn reconcile_gallery(&self) -> bool {
        if self.shared.take_gallery_dirty()
            && let Some(tx) = &self.writer_tx
            && let Err(crossbeam_channel::TrySendError::Full(_)) =
                tx.try_send(SaveSlideTask::ReconcileGallery)
        {
            self.shared.mark_gallery_dirty();
            return false;
        }
        true
    }

    pub(crate) fn active_session_id(&self) -> Option<String> {
        self.shared.active_session_id()
    }

    pub fn current_status(&self) -> &CaptureStatus {
        &self.current_status
    }

    pub fn bound_target(&self) -> Option<&WindowIdentity> {
        self.bound_target.as_ref()
    }

    pub fn metrics_snapshot(&self) -> MetricsSnapshot {
        self.metrics.snapshot()
    }

    pub fn sample_process_resources(&mut self) -> Result<ProcessResourceSnapshot> {
        self.resource_sampler.sample()
    }

    pub fn thumbnail_cache(&mut self) -> &mut ThumbnailCache {
        &mut self.thumbnail_cache
    }

    pub fn cmd_sender(&self) -> Sender<UiCommand> {
        self.ui_cmd_tx.clone()
    }

    pub fn system_event_sender(&self) -> Sender<SystemEvent> {
        self.system_event_tx.clone()
    }

    pub fn take_event_receiver(&mut self) -> Option<Receiver<UiEvent>> {
        self.ui_event_rx.take()
    }

    pub fn event_receiver(&self) -> &Receiver<UiEvent> {
        &self.ui_event_rx_peek
    }

    pub fn set_notifier(&self, notifier: impl UiWake) {
        self.shared.set_notifier(notifier);
    }

    pub fn take_updated_config_for_ui(&mut self) -> Option<AppConfig> {
        if self.config_dirty_for_ui {
            self.config_dirty_for_ui = false;
            Some(self.config.clone())
        } else {
            None
        }
    }

    pub fn startup(&self) -> Result<()> {
        // Recovery must precede any new recording or deletion. The writer FIFO
        // provides that ordering without blocking the first workbench frame.
        self.writer_tx
            .as_ref()
            .ok_or_else(|| MeetingCaptureError::Session("Writer unavailable".into()))?
            .try_send(SaveSlideTask::RecoverAndListSessions)
            .map_err(|err| {
                MeetingCaptureError::Session(format!("Cannot schedule recovery: {err}"))
            })?;
        let caps = CaptureCapabilities::probe_with_backend(self.config.gpu_backend);
        self.emit_event(UiEvent::CapabilitiesDetected(caps));
        Ok(())
    }

    pub fn process_pending_commands(&mut self) -> bool {
        let mut processed_any = false;
        self.current_status = self.shared.latest_status();

        if let Some(reconnected) = self.shared.take_reconnected_target() {
            self.bound_target = Some(reconnected);
            processed_any = true;
        }
        if self.shared.take_worker_terminated_capture() {
            let had_target = self.bound_target.take().is_some();
            self.current_status = self.shared.latest_status();
            // Wake a paused capture worker so it releases its session even with no new frames.
            if let Some(tx) = &self.capture_ctrl_tx {
                let _ = tx.try_send(CaptureThreadCmd::Control(CaptureControlCmd::Stop));
            }
            if had_target {
                self.emit_event(UiEvent::TargetUnbound);
            }
            processed_any = true;
        }

        while let Ok(sys_ev) = self.system_event_rx.try_recv() {
            self.handle_system_event(sys_ev);
            processed_any = true;
        }

        while let Ok(cmd) = self.ui_cmd_rx.try_recv() {
            self.handle_command(cmd);
            processed_any = true;
            if self.is_shutdown {
                break;
            }
        }

        if !self.is_shutdown
            && let Some(reply) = &self.folder_reply
        {
            match reply.try_recv() {
                Ok(folder) => {
                    self.folder_reply = None;
                    if let Err(err) = folder.and_then(|path| open_folder_in_os(&path)) {
                        self.emit_event(UiEvent::Notification {
                            title: String::new(),
                            message: err.to_string(),
                            is_error: true,
                        });
                    }
                    processed_any = true;
                }
                Err(crossbeam_channel::TryRecvError::Disconnected) => {
                    self.folder_reply = None;
                    self.report_busy();
                    processed_any = true;
                }
                Err(crossbeam_channel::TryRecvError::Empty) => {}
            }
        }
        self.current_status = self.shared.latest_status();
        processed_any
    }

    pub fn handle_system_event(&mut self, ev: SystemEvent) {
        if self.is_shutdown {
            return;
        }
        match ev {
            SystemEvent::PowerSuspend => {
                self.shared.set_suspended(true);
                if let Some(tx) = &self.capture_ctrl_tx
                    && let Err(err) =
                        tx.send_timeout(CaptureThreadCmd::SuspendForPower, UI_WORKER_SEND_TIMEOUT)
                {
                    tracing::warn!(error = %err, "Failed to deliver SuspendForPower to mc-capture");
                }
            }
            SystemEvent::PowerResume => {
                self.shared.set_suspended(false);
                if let Some(tx) = &self.capture_ctrl_tx
                    && let Err(err) =
                        tx.send_timeout(CaptureThreadCmd::ResumeFromPower, UI_WORKER_SEND_TIMEOUT)
                {
                    tracing::warn!(error = %err, "Failed to deliver ResumeFromPower to mc-capture");
                }
                self.refresh_bound_target_bounds();
            }
            SystemEvent::DisplayChange => {
                if let Some(tx) = &self.capture_ctrl_tx
                    && let Err(err) =
                        tx.send_timeout(CaptureThreadCmd::RebuildSession, UI_WORKER_SEND_TIMEOUT)
                {
                    tracing::warn!(error = %err, "Failed to deliver RebuildSession to mc-capture");
                }
                self.refresh_bound_target_bounds();
            }
            SystemEvent::TargetLocationChanged(hwnd) => {
                if self.bound_target.as_ref().is_some_and(|t| t.hwnd == hwnd) {
                    self.refresh_bound_target_bounds();
                }
            }
            SystemEvent::TargetForegroundChanged(fg_hwnd) => {
                if let Some(target_snapshot) = self.bound_target.clone() {
                    let is_foreground =
                        self.is_hwnd_foreground_for_target(&target_snapshot, fg_hwnd);
                    let mut restored_from_min = false;
                    if let Some(target) = self.bound_target.as_mut() {
                        if let Ok(Some(updated)) = self.window_enumerator.query_window(target.hwnd)
                            && is_same_process_instance(target, &updated)
                        {
                            target.rect = updated.rect;
                            target.dpi = updated.dpi;
                            target.is_minimized = updated.is_minimized;
                            if !updated.is_minimized
                                && self.shared.is_capture_active()
                                && self.shared.is_paused_minimized()
                            {
                                restored_from_min = true;
                            }
                        }
                        let rect = target.rect;
                        let dpi = target.dpi;
                        let is_minimized = target.is_minimized;
                        self.emit_event(UiEvent::TargetMoved {
                            rect,
                            dpi,
                            is_foreground,
                            is_minimized,
                        });
                    }
                    if restored_from_min {
                        self.clear_paused_minimized_if_active();
                    }
                }
            }
            SystemEvent::TargetMinimized(hwnd) => {
                if let Some(target) = self.bound_target.as_mut()
                    && target.hwnd == hwnd
                {
                    target.is_minimized = true;
                    if self.shared.is_capture_active() {
                        self.shared.set_paused_minimized(true);
                        if let Some(tx) = &self.analysis_ctrl_tx
                            && let Err(err) = tx.send_timeout(
                                AnalysisControlCmd::SetPausedMinimized(true),
                                UI_WORKER_SEND_TIMEOUT,
                            )
                        {
                            tracing::warn!(error = %err, "Failed to send SetPausedMinimized(true)");
                        }
                        if !self.shared.is_paused_by_user() && !self.shared.is_reconnecting() {
                            self.emit_status(CaptureStatus::PausedMinimized);
                        }
                    } else {
                        let rect = target.rect;
                        let dpi = target.dpi;
                        self.emit_event(UiEvent::TargetMoved {
                            rect,
                            dpi,
                            is_foreground: false,
                            is_minimized: true,
                        });
                    }
                }
            }
            SystemEvent::TargetRestored(hwnd) => {
                if let Some(target) = self.bound_target.as_mut()
                    && target.hwnd == hwnd
                {
                    target.is_minimized = false;
                    if self.shared.is_capture_active() {
                        self.shared.set_paused_minimized(false);
                        if let Some(tx) = &self.analysis_ctrl_tx
                            && let Err(err) = tx.send_timeout(
                                AnalysisControlCmd::SetPausedMinimized(false),
                                UI_WORKER_SEND_TIMEOUT,
                            )
                        {
                            tracing::warn!(error = %err, "Failed to send SetPausedMinimized(false)");
                        }
                        if !self.shared.is_paused_by_user()
                            && !self.shared.is_reconnecting()
                            && let Some(next_status) = self.shared.active_status_for_resume()
                        {
                            self.emit_status(next_status);
                        }
                    }
                    self.refresh_bound_target_bounds();
                }
            }
            SystemEvent::TargetDestroyed(hwnd) => {
                if !self.shared.is_capture_active()
                    && self.bound_target.as_ref().is_some_and(|w| w.hwnd == hwnd)
                {
                    self.bound_target = None;
                    self.emit_event(UiEvent::TargetUnbound);
                }
                // When capture IS active, `WgcCaptureSession` Closed / PrintWindow poll transitions
                // to `Reconnecting` and will emit `TargetUnbound` if reconnect exhausts.
            }
        }
    }

    pub fn handle_command(&mut self, cmd: UiCommand) {
        if self.is_shutdown && !matches!(cmd, UiCommand::Shutdown) {
            return;
        }

        match cmd {
            UiCommand::AutoBindTarget => self.handle_auto_bind_target(),
            UiCommand::BindWindow(win) => {
                self.pending_confirm_target = None;
                if let Some(live) = self.resolve_live_window(&win) {
                    self.start_capture_for_window(live);
                } else {
                    let (title, message) = match self.config.language {
                        crate::config::types::Language::ZhCn => (
                            "目标窗口不可用",
                            "所选窗口已关闭或无法访问，请刷新列表后重新选择。",
                        ),
                        crate::config::types::Language::EnUs => (
                            "Target Window Unavailable",
                            "The selected window is closed or inaccessible. Please refresh and pick another.",
                        ),
                    };
                    self.emit_event(UiEvent::Notification {
                        title: title.to_string(),
                        message: message.to_string(),
                        is_error: true,
                    });
                }
            }
            UiCommand::ConfirmTarget { hwnd, remember_app } => {
                self.handle_confirm_target(hwnd, remember_app);
            }
            UiCommand::CancelTargetConfirm => {
                self.pending_confirm_target = None;
                let restored = self
                    .shared
                    .active_status_for_resume()
                    .unwrap_or(CaptureStatus::Idle);
                self.emit_status(restored);
            }
            UiCommand::StartCapture => {
                if self.shared.is_paused_by_user() && self.bound_target.is_some() {
                    self.resume_capture();
                } else if let Some(target) = self.bound_target.clone() {
                    if !self.shared.is_capture_active() {
                        if let Some(live) = self.resolve_live_window(&target) {
                            self.start_capture_for_window(live);
                        } else {
                            self.bound_target = None;
                            self.emit_event(UiEvent::TargetUnbound);
                            self.handle_auto_bind_target();
                        }
                    }
                } else {
                    self.handle_auto_bind_target();
                }
            }
            UiCommand::PauseCapture => {
                if self.shared.is_capture_active() {
                    self.shared.set_paused_by_user(true);
                    if let Some(tx) = &self.capture_ctrl_tx
                        && let Err(err) = tx.send_timeout(
                            CaptureThreadCmd::Control(CaptureControlCmd::Pause),
                            UI_WORKER_SEND_TIMEOUT,
                        )
                    {
                        tracing::warn!(error = %err, "Failed to send Pause to mc-capture");
                    }
                    if let Some(tx) = &self.analysis_ctrl_tx
                        && let Err(err) = tx.send_timeout(
                            AnalysisControlCmd::SetPausedByUser(true),
                            UI_WORKER_SEND_TIMEOUT,
                        )
                    {
                        tracing::warn!(error = %err, "Failed to send SetPausedByUser(true)");
                    }
                    self.emit_status(CaptureStatus::PausedByUser);
                }
            }
            UiCommand::ResumeCapture => {
                self.resume_capture();
            }
            UiCommand::StopCapture => {
                self.stop_active_capture();
            }
            UiCommand::ManualSnapshot => {
                self.handle_manual_snapshot_cmd(CaptureReason::ManualUiButton);
            }
            UiCommand::ManualHotkeySnapshot => {
                self.handle_manual_snapshot_cmd(CaptureReason::ManualHotkey);
            }
            UiCommand::SetCaptureMode(mode) => {
                let old_mode = self.config.capture_mode;
                self.config.capture_mode = mode;
                self.persist_config_best_effort();
                self.config_dirty_for_ui = true;
                if let Some(tx) = &self.analysis_ctrl_tx
                    && let Err(err) = tx.send_timeout(
                        AnalysisControlCmd::SetCaptureMode(mode),
                        UI_WORKER_SEND_TIMEOUT,
                    )
                {
                    tracing::warn!(error = %err, "Failed to send SetCaptureMode");
                }
                self.sync_ui_roi_for_mode_change(old_mode, mode);
            }
            UiCommand::SetManualRoi(raw_roi) => {
                let roi =
                    NormalizedRoi::new_clamped(raw_roi.x, raw_roi.y, raw_roi.width, raw_roi.height);
                self.manual_roi = Some(roi);
                if let Some(target) = &self.bound_target {
                    let key = target.exe_name.trim().to_ascii_lowercase();
                    if !key.is_empty() {
                        self.config.region_memories.insert(key, roi);
                        self.persist_config_best_effort();
                        self.config_dirty_for_ui = true;
                    }
                }
                if let Some(tx) = &self.capture_ctrl_tx {
                    let _ = tx.send_timeout(
                        CaptureThreadCmd::Control(CaptureControlCmd::UpdateRoi(roi)),
                        UI_WORKER_SEND_TIMEOUT,
                    );
                }
                if let Some(tx) = &self.analysis_ctrl_tx {
                    let _ = tx.send_timeout(
                        AnalysisControlCmd::SetManualRoi(Some(roi)),
                        UI_WORKER_SEND_TIMEOUT,
                    );
                }
                if self.config.capture_mode != CaptureMode::FullPage {
                    self.shared.set_effective_roi(roi);
                    self.emit_event(UiEvent::RoiUpdated {
                        roi,
                        source: RoiSource::Manual,
                    });
                }
            }
            UiCommand::ResetRoiToAuto => {
                self.manual_roi = None;
                if let Some(target) = &self.bound_target {
                    let key = target.exe_name.trim().to_ascii_lowercase();
                    if !key.is_empty() && self.config.region_memories.remove(&key).is_some() {
                        self.persist_config_best_effort();
                        self.config_dirty_for_ui = true;
                    }
                }
                let (roi, source) = self
                    .bound_target
                    .as_ref()
                    .map(|w| self.resolve_initial_roi(w, None))
                    .unwrap_or((NormalizedRoi::full(), RoiSource::FullFrameFallback));
                self.shared.set_effective_roi(roi);
                if let Some(tx) = &self.capture_ctrl_tx {
                    let _ = tx.send_timeout(
                        CaptureThreadCmd::Control(CaptureControlCmd::UpdateRoi(
                            NormalizedRoi::full(),
                        )),
                        UI_WORKER_SEND_TIMEOUT,
                    );
                }
                if let Some(tx) = &self.analysis_ctrl_tx {
                    let _ = tx.send_timeout(
                        AnalysisControlCmd::SetManualRoi(None),
                        UI_WORKER_SEND_TIMEOUT,
                    );
                }
                self.emit_event(UiEvent::RoiUpdated { roi, source });
            }
            UiCommand::DeleteSlides {
                session_id,
                slide_ids,
            } => {
                for id in &slide_ids {
                    self.thumbnail_cache
                        .invalidate_for_session(&session_id, *id);
                    self.thumbnail_cache.invalidate(*id);
                }
                self.enqueue_writer(SaveSlideTask::DeleteSlides {
                    session_id,
                    slide_ids,
                });
            }
            UiCommand::DeleteSession { session_id } => {
                if self.shared.active_session_id().as_deref() == Some(session_id.as_str()) {
                    let (title, message) = match self.config.language {
                        crate::config::types::Language::ZhCn => (
                            "无法删除进行中的会话",
                            "该会话正在采集中，请先停止采集后再删除。",
                        ),
                        crate::config::types::Language::EnUs => (
                            "Session Active",
                            "Stop active capture before deleting this session.",
                        ),
                    };
                    self.emit_event(UiEvent::Notification {
                        title: title.to_string(),
                        message: message.to_string(),
                        is_error: true,
                    });
                } else {
                    self.thumbnail_cache.invalidate_session(&session_id);
                    self.enqueue_writer(SaveSlideTask::DeleteSession { session_id });
                }
            }
            UiCommand::CleanEmptySessions => self.enqueue_writer(SaveSlideTask::CleanEmptySessions),
            UiCommand::ExportPdf {
                session_ids,
                slide_ids,
                output_path,
                layout,
            } => {
                self.queue_export(ExportJob {
                    sessions: session_ids,
                    selection: slide_ids,
                    dest: output_path,
                    output: Output::Pdf(layout),
                });
            }
            UiCommand::ExportImages {
                session_id,
                slide_ids,
                output_dir,
            } => {
                self.queue_export(ExportJob {
                    sessions: vec![session_id],
                    selection: (!slide_ids.is_empty()).then_some(slide_ids),
                    dest: output_dir,
                    output: Output::Images,
                });
            }
            UiCommand::OpenSessionFolder(session_id) => {
                let (reply, rx) = bounded(1);
                if let Some(tx) = &self.writer_tx
                    && tx
                        .try_send(SaveSlideTask::ResolveFolder { session_id, reply })
                        .is_ok()
                {
                    self.folder_reply = Some(rx);
                } else {
                    self.report_busy();
                }
            }
            UiCommand::UpdateConfig(new_cfg) => {
                if let Err(err) = self.update_config(new_cfg) {
                    self.emit_event(UiEvent::Notification {
                        title: match self.config.language {
                            crate::config::types::Language::ZhCn => "设置未保存",
                            crate::config::types::Language::EnUs => "Settings not saved",
                        }
                        .into(),
                        message: err.to_string(),
                        is_error: true,
                    });
                }
            }
            UiCommand::RequestWindowList => match self.enumerate_filtered_windows() {
                Ok(all_windows) => {
                    let candidates = self.window_tracker.list_candidate_windows(
                        BindingMode::ManualWindow,
                        &self.config.custom_process_rules,
                        &all_windows,
                    );
                    self.emit_event(UiEvent::WindowListUpdated(candidates));
                }
                Err(err) => {
                    self.emit_event(UiEvent::Notification {
                        title: "Window Enumeration Failed".to_string(),
                        message: err.to_string(),
                        is_error: true,
                    });
                }
            },
            UiCommand::RequestGalleryRefresh(_session_id) => {
                // Route through mc-writer in strict FIFO order so gallery refreshes always observe
                // prior queued saves/deletes and never overwrite newer state with a stale scan.
                self.enqueue_writer(SaveSlideTask::RefreshSessions);
            }
            UiCommand::Shutdown => {
                self.shutdown();
            }
        }
    }

    fn enqueue_writer(&self, task: SaveSlideTask) {
        if let Some(tx) = &self.writer_tx
            && let Err(err) = tx.try_send(task)
        {
            tracing::warn!(error = %err, "Writer command rejected");
            self.report_busy();
        }
    }

    fn report_busy(&self) {
        self.emit_event(UiEvent::Notification {
            title: String::new(),
            message: match self.config.language {
                crate::config::types::Language::ZhCn => "操作未完成，请稍后重试。",
                crate::config::types::Language::EnUs => {
                    "Could not complete the action. Please try again."
                }
            }
            .into(),
            is_error: true,
        });
    }

    fn handle_manual_snapshot_cmd(&mut self, reason: CaptureReason) {
        if !self.shared.is_capture_active() {
            let (title, message) = match self.config.language {
                crate::config::types::Language::ZhCn => (
                    "提示",
                    "请先在工作台绑定会议窗口并开始采集，再使用手动截图。",
                ),
                crate::config::types::Language::EnUs => (
                    "Manual Snapshot",
                    "Bind and start capturing a window before taking a snapshot.",
                ),
            };
            self.emit_event(UiEvent::Notification {
                title: title.to_string(),
                message: message.to_string(),
                is_error: false,
            });
            return;
        }
        let generation = self.shared.generation();
        if let Some(tx) = &self.analysis_ctrl_tx
            && tx
                .try_send(AnalysisControlCmd::ManualSnapshot { generation, reason })
                .is_err()
        {
            self.report_busy();
        }
    }

    fn handle_auto_bind_target(&mut self) {
        let was_active = self.shared.is_capture_active();
        if !was_active {
            self.emit_status(CaptureStatus::SelectingTarget);
        }

        let all_windows = match self.enumerate_filtered_windows() {
            Ok(w) => w,
            Err(err) => {
                if was_active {
                    if let Some(restored) = self.shared.active_status_for_resume() {
                        self.emit_status(restored);
                    }
                } else {
                    self.emit_status(CaptureStatus::Error(err.to_string()));
                }
                self.emit_event(UiEvent::Notification {
                    title: "Window Discovery Failed".to_string(),
                    message: err.to_string(),
                    is_error: true,
                });
                return;
            }
        };

        let discovery = self.window_tracker.discover_targets(
            self.config.binding_mode,
            &self.config.custom_process_rules,
            &all_windows,
        );

        match discovery {
            AutoMatchResult::Unique(win) => {
                let exe_lower = win.exe_name.trim().to_ascii_lowercase();
                let confirmed = self.config.first_bind_confirmed
                    && !exe_lower.is_empty()
                    && self.config.confirmed_apps.contains(&exe_lower);
                if confirmed {
                    self.pending_confirm_target = None;
                    self.start_capture_for_window(win);
                } else {
                    self.pending_confirm_target = Some(win.clone());
                    self.emit_status(CaptureStatus::AwaitingFirstConfirm(win.clone()));
                    self.emit_event(UiEvent::ConfirmTargetRequired(win));
                }
            }
            AutoMatchResult::Ambiguous(list) => {
                self.pending_confirm_target = None;
                let restored = self
                    .shared
                    .active_status_for_resume()
                    .unwrap_or(CaptureStatus::Idle);
                self.emit_status(restored);
                self.emit_event(UiEvent::AmbiguousTargets(list));
            }
            AutoMatchResult::NotFound => {
                self.pending_confirm_target = None;
                let restored = self
                    .shared
                    .active_status_for_resume()
                    .unwrap_or(CaptureStatus::Idle);
                self.emit_status(restored);
                let manual_list = self.window_tracker.list_candidate_windows(
                    BindingMode::ManualWindow,
                    &self.config.custom_process_rules,
                    &all_windows,
                );
                self.emit_event(UiEvent::WindowListUpdated(manual_list));
                let (title, message) = match self.config.language {
                    crate::config::types::Language::ZhCn => (
                        "未检测到会议窗口",
                        "请从下方窗口列表手动点击绑定，或使用「十字准星拾取」点选目标窗口。",
                    ),
                    crate::config::types::Language::EnUs => (
                        "No Meeting Window Found",
                        "No supported meeting window was detected. Pick a window from the list below or use Crosshair Picker.",
                    ),
                };
                self.emit_event(UiEvent::Notification {
                    title: title.to_string(),
                    message: message.to_string(),
                    is_error: false,
                });
            }
        }
    }

    fn handle_confirm_target(&mut self, hwnd: isize, remember_app: bool) {
        let live_queried = self
            .window_enumerator
            .query_window(hwnd)
            .ok()
            .flatten()
            .filter(|w| !self.exclude_self_pid || w.pid != std::process::id())
            .or_else(|| {
                self.enumerate_filtered_windows()
                    .ok()
                    .and_then(|list| list.into_iter().find(|w| w.hwnd == hwnd))
            });

        let target = if let Some(pending) = self.pending_confirm_target.take()
            && pending.hwnd == hwnd
        {
            // Verify the HWND still exists and has not been recycled to a different process.
            live_queried.filter(|live| is_same_process_instance(&pending, live))
        } else {
            live_queried
        };

        let Some(win) = target else {
            let restored = self
                .shared
                .active_status_for_resume()
                .unwrap_or(CaptureStatus::Idle);
            self.emit_status(restored);
            let (title, message) = match self.config.language {
                crate::config::types::Language::ZhCn => (
                    "目标窗口不可用",
                    "所选会议窗口已关闭或不可访问，请重新选择。",
                ),
                crate::config::types::Language::EnUs => (
                    "Target Window Unavailable",
                    "The selected meeting window is no longer available.",
                ),
            };
            self.emit_event(UiEvent::Notification {
                title: title.to_string(),
                message: message.to_string(),
                is_error: true,
            });
            return;
        };

        if remember_app {
            self.config.first_bind_confirmed = true;
            let exe_lower = win.exe_name.trim().to_ascii_lowercase();
            if !exe_lower.is_empty() && !self.config.confirmed_apps.contains(&exe_lower) {
                self.config.confirmed_apps.push(exe_lower);
            }
            self.persist_config_best_effort();
            self.config_dirty_for_ui = true;
        }

        self.start_capture_for_window(win);
    }

    fn start_capture_for_window(&mut self, win: WindowIdentity) {
        if self.shared.is_capture_active()
            && self.bound_target.as_ref().is_some_and(|bound| {
                bound.hwnd == win.hwnd && is_same_process_instance(bound, &win)
            })
        {
            return;
        }
        let generation = self.shared.begin_new_generation(win.is_minimized);

        let app_kind = self
            .adapter_registry
            .match_app_kind(&win, &self.config.custom_process_rules);

        let exe_lower = win.exe_name.trim().to_ascii_lowercase();
        let remembered = self.config.region_memories.get(&exe_lower).copied();
        self.manual_roi = remembered;
        let (roi, roi_source) = self.resolve_initial_roi(&win, remembered);

        let meeting_name = if !win.title.trim().is_empty() {
            win.title.trim().to_string()
        } else if !win.exe_name.trim().is_empty() {
            win.exe_name.trim().to_string()
        } else {
            "Meeting".to_string()
        };

        // Route ResetSession through mc-analysis -> mc-writer (CreateSession) in strict FIFO
        // pipeline order so any pending slide from the prior session flushes before CreateSession.
        // If mc-analysis cannot accept ResetSession, abort BEFORE emitting TargetBound or starting
        // mc-capture so the UI and workers never diverge into a half-started generation.
        if let Some(tx) = &self.analysis_ctrl_tx
            && let Err(err) = tx.send_timeout(
                AnalysisControlCmd::ResetSession {
                    generation,
                    meeting_name,
                    app_kind,
                    manual_roi: remembered,
                    initial_roi: roi,
                    initial_roi_source: roi_source,
                    config: self.config.clone(),
                },
                UI_WORKER_SEND_TIMEOUT,
            )
        {
            tracing::error!(error = %err, "Timed out sending ResetSession to mc-analysis; aborting bind");
            self.shared.stop_active_generation(&self.ui_event_tx, true);
            self.current_status = CaptureStatus::Idle;
            self.emit_event(UiEvent::Notification {
                title: "Capture Start Failed".to_string(),
                message: format!("Analysis worker busy: {err}"),
                is_error: true,
            });
            return;
        }

        self.bound_target = Some(win.clone());
        self.shared.set_effective_roi(roi);

        let is_foreground = self
            .window_enumerator
            .foreground_hwnd()
            .is_some_and(|fg| self.is_hwnd_foreground_for_target(&win, fg));
        self.emit_event(UiEvent::TargetBound(win.clone()));
        self.emit_event(UiEvent::TargetMoved {
            rect: win.rect,
            dpi: win.dpi,
            is_foreground,
            is_minimized: win.is_minimized,
        });
        self.emit_event(UiEvent::RoiUpdated {
            roi,
            source: roi_source,
        });

        if let Some(tx) = &self.capture_ctrl_tx
            && let Err(err) = tx.send_timeout(
                CaptureThreadCmd::StartTarget {
                    generation,
                    target: win,
                    gpu_backend: self.config.gpu_backend,
                    config: self.config.clone(),
                },
                UI_WORKER_SEND_TIMEOUT,
            )
        {
            tracing::error!(error = %err, "Timed out sending StartTarget to mc-capture; rolling back");
            self.stop_active_capture();
            self.emit_event(UiEvent::Notification {
                title: "Capture Start Failed".to_string(),
                message: format!("Capture worker busy: {err}"),
                is_error: true,
            });
        }
    }

    fn resolve_initial_roi(
        &self,
        win: &WindowIdentity,
        manual_override: Option<NormalizedRoi>,
    ) -> (NormalizedRoi, RoiSource) {
        if self.config.capture_mode == CaptureMode::FullPage {
            return (NormalizedRoi::full(), RoiSource::FullFrameFallback);
        }
        if let Some(roi) = manual_override {
            return (roi, RoiSource::Manual);
        }
        let app_kind = self
            .adapter_registry
            .match_app_kind(win, &self.config.custom_process_rules);
        let win_size = PixelSize {
            width: (win.rect[2] - win.rect[0]).max(1) as u32,
            height: (win.rect[3] - win.rect[1]).max(1) as u32,
        };
        if let Some(proposal) = self.adapter_registry.suggest_roi(&app_kind, win_size, None) {
            (proposal.roi, RoiSource::AppLayoutRule)
        } else {
            (NormalizedRoi::full(), RoiSource::FullFrameFallback)
        }
    }

    fn sync_ui_roi_for_mode_change(&self, old_mode: CaptureMode, new_mode: CaptureMode) {
        if old_mode == new_mode {
            return;
        }
        if new_mode == CaptureMode::FullPage {
            let roi = NormalizedRoi::full();
            self.shared.set_effective_roi(roi);
            self.emit_event(UiEvent::RoiUpdated {
                roi,
                source: RoiSource::FullFrameFallback,
            });
        } else if old_mode == CaptureMode::FullPage {
            let (roi, source) = self
                .bound_target
                .as_ref()
                .map(|w| self.resolve_initial_roi(w, self.manual_roi))
                .unwrap_or_else(|| {
                    self.manual_roi
                        .map(|r| (r, RoiSource::Manual))
                        .unwrap_or((NormalizedRoi::full(), RoiSource::FullFrameFallback))
                });
            self.shared.set_effective_roi(roi);
            self.emit_event(UiEvent::RoiUpdated { roi, source });
        }
    }

    fn resume_capture(&mut self) {
        if !self.shared.is_capture_active() {
            return;
        }
        self.shared.set_paused_by_user(false);
        if let Some(tx) = &self.capture_ctrl_tx
            && let Err(err) = tx.send_timeout(
                CaptureThreadCmd::Control(CaptureControlCmd::Resume),
                UI_WORKER_SEND_TIMEOUT,
            )
        {
            tracing::warn!(error = %err, "Failed to send Resume to mc-capture");
        }
        if let Some(tx) = &self.analysis_ctrl_tx
            && let Err(err) = tx.send_timeout(
                AnalysisControlCmd::SetPausedByUser(false),
                UI_WORKER_SEND_TIMEOUT,
            )
        {
            tracing::warn!(error = %err, "Failed to send SetPausedByUser(false)");
        }
        if let Some(status) = self.shared.active_status_for_resume() {
            self.emit_status(status);
        }
    }

    fn stop_active_capture(&mut self) {
        self.shared.stop_active_generation(&self.ui_event_tx, true);
        self.current_status = CaptureStatus::Idle;

        // Route StopSession through mc-analysis first (flushing any buffered final slide and
        // forwarding CompleteActiveSession to mc-writer in FIFO order), then stop mc-capture.
        if let Some(tx) = &self.analysis_ctrl_tx
            && let Err(err) =
                tx.send_timeout(AnalysisControlCmd::StopSession, UI_WORKER_SEND_TIMEOUT)
        {
            tracing::warn!(error=%err, "Analysis busy, generation check will complete the session");
        }
        if let Some(tx) = &self.capture_ctrl_tx
            && let Err(err) = tx.send_timeout(
                CaptureThreadCmd::Control(CaptureControlCmd::Stop),
                UI_WORKER_SEND_TIMEOUT,
            )
        {
            tracing::warn!(error=%err, "Capture busy, stale generation will release the target");
        }
    }

    /// Persist before publishing the new configuration. On failure the caller
    /// can keep editing its draft without rolling back any worker state.
    pub(crate) fn update_config(&mut self, new_cfg: AppConfig) -> Result<()> {
        let validated = new_cfg.validated();
        let old_mode = self.config.capture_mode;
        let backend_changed = validated.gpu_backend != self.config.gpu_backend;
        let thumb_budget_changed =
            validated.thumbnail_cache_bytes != self.config.thumbnail_cache_bytes;

        validated.save_to_dir(&self.data_dir)?;
        // Pure overlay edits must not reconfigure the live frame pipeline
        // or wait behind a backlog of image writes.
        self.config.floating_bar = validated.floating_bar;
        self.config.auto_hide_bar_in_background = validated.auto_hide_bar_in_background;
        self.config_dirty_for_ui = true;
        if self.config == validated {
            return Ok(());
        }
        self.config = validated.clone();

        if thumb_budget_changed {
            self.thumbnail_cache
                .set_max_bytes(validated.thumbnail_cache_bytes);
        }
        if backend_changed {
            let caps = CaptureCapabilities::probe_with_backend(validated.gpu_backend);
            self.emit_event(UiEvent::CapabilitiesDetected(caps));
        }

        let mut pending = false;
        if let Some(tx) = &self.capture_ctrl_tx {
            pending |= tx
                .send_timeout(
                    CaptureThreadCmd::UpdateAppConfig(validated.clone()),
                    UI_WORKER_SEND_TIMEOUT,
                )
                .is_err();
        }
        if let Some(tx) = &self.analysis_ctrl_tx {
            pending |= tx
                .send_timeout(
                    AnalysisControlCmd::UpdateConfig(validated.clone()),
                    UI_WORKER_SEND_TIMEOUT,
                )
                .is_err();
        }
        if let Some(tx) = &self.writer_tx {
            pending |= tx
                .send_timeout(
                    SaveSlideTask::UpdateImageOptions {
                        resolution: validated.image_resolution,
                        quality: validated.image_quality,
                    },
                    UI_WORKER_SEND_TIMEOUT,
                )
                .is_err();
        }
        if pending {
            tracing::warn!("Some workers missed the configuration change");
            self.emit_event(UiEvent::Notification {
                title: String::new(),
                message: match self.config.language {
                    crate::Language::ZhCn => "设置已保存，部分更改需要重启程序后生效。",
                    crate::Language::EnUs => {
                        "Settings saved. Restart the app to apply all changes."
                    }
                }
                .into(),
                is_error: true,
            });
        }
        self.sync_ui_roi_for_mode_change(old_mode, validated.capture_mode);
        Ok(())
    }

    fn queue_export(&self, job: ExportJob) {
        if let (Some(queue), Some(analysis)) = (&self.exports, &self.analysis_ctrl_tx)
            && let Err(message) = queue.submit(analysis, job, &self.config)
        {
            self.emit_event(UiEvent::ExportFailed(message.into()));
        }
    }

    /// A position notification already measured by the native bridge. This
    /// updates geometry only and cannot bind or change a window's identity.
    pub(crate) fn update_bound_geometry(
        &mut self,
        hwnd: isize,
        pid: u32,
        rect: [i32; 4],
        dpi: u32,
    ) {
        if let Some(target) = self.bound_target.as_mut()
            && target.hwnd == hwnd
            && target.pid == pid
        {
            target.rect = rect;
            target.dpi = dpi;
            target.is_minimized = false;
            self.clear_paused_minimized_if_active();
        }
    }

    fn refresh_bound_target_bounds(&mut self) {
        let Some(target_snapshot) = self.bound_target.clone() else {
            return;
        };
        if let Ok(Some(updated)) = self.window_enumerator.query_window(target_snapshot.hwnd)
            && is_same_process_instance(&target_snapshot, &updated)
        {
            let fg = self
                .window_enumerator
                .foreground_hwnd()
                .is_some_and(|fg_hwnd| self.is_hwnd_foreground_for_target(&updated, fg_hwnd));
            if let Some(target) = self.bound_target.as_mut() {
                target.rect = updated.rect;
                target.dpi = updated.dpi;
                target.is_minimized = updated.is_minimized;
            }
            if !updated.is_minimized
                && self.shared.is_capture_active()
                && self.shared.is_paused_minimized()
            {
                self.clear_paused_minimized_if_active();
            }
            self.emit_event(UiEvent::TargetMoved {
                rect: updated.rect,
                dpi: updated.dpi,
                is_foreground: fg,
                is_minimized: updated.is_minimized,
            });
        }
    }

    fn clear_paused_minimized_if_active(&mut self) {
        if !self.shared.is_capture_active() || !self.shared.is_paused_minimized() {
            return;
        }
        self.shared.set_paused_minimized(false);
        if let Some(tx) = &self.analysis_ctrl_tx
            && let Err(err) = tx.send_timeout(
                AnalysisControlCmd::SetPausedMinimized(false),
                UI_WORKER_SEND_TIMEOUT,
            )
        {
            tracing::warn!(error = %err, "Failed to send SetPausedMinimized(false)");
        }
        if !self.shared.is_paused_by_user()
            && !self.shared.is_reconnecting()
            && let Some(next_status) = self.shared.active_status_for_resume()
        {
            self.emit_status(next_status);
        }
    }

    fn persist_config_best_effort(&self) {
        if let Err(err) = self.config.save_to_dir(&self.data_dir) {
            tracing::error!(error = %err, "Failed to persist config.toml");
            self.emit_event(UiEvent::Notification {
                title: "Config Save Failed".to_string(),
                message: err.to_string(),
                is_error: true,
            });
        }
    }

    fn emit_status(&mut self, status: CaptureStatus) {
        self.current_status = status.clone();
        self.emit_event(UiEvent::StatusChanged(status));
    }

    fn emit_event(&self, event: UiEvent) {
        self.shared.emit_ui_event(&self.ui_event_tx, event);
    }

    pub fn stop_capture_only(&mut self) {
        self.shared.stop_active_generation(&self.ui_event_tx, false);
        if let Some(tx) = &self.capture_ctrl_tx {
            let _ = tx.send_timeout(
                CaptureThreadCmd::Control(CaptureControlCmd::Stop),
                UI_WORKER_SEND_TIMEOUT,
            );
        }
    }

    pub fn shutdown(&mut self) {
        if self.is_shutdown {
            return;
        }
        self.is_shutdown = true;
        self.current_status = CaptureStatus::Idle;

        self.shared.request_shutdown();

        // 1. Stop capture & join mc-capture first (bounded so a stuck GPU/WGC driver call
        //    can never wedge process termination).
        if let Some(tx) = self.capture_ctrl_tx.take() {
            let _ = tx.send_timeout(CaptureThreadCmd::Shutdown, UI_WORKER_SEND_TIMEOUT);
        }
        if let Some(handle) = self.capture_thread.take() {
            join_thread_bounded(handle, CAPTURE_JOIN_TIMEOUT, "mc-capture");
        }

        // 2. Send Shutdown to mc-analysis BEFORE closing analysis_frame_tx so mc-analysis receives
        //    an explicit Shutdown and flushes any buffered final slide cleanly before exiting.
        if let Some(tx) = self.analysis_ctrl_tx.take() {
            let _ = tx.send_timeout(AnalysisControlCmd::Shutdown, UI_WORKER_SEND_TIMEOUT);
        }
        self.analysis_frame_tx.take();
        if let Some(handle) = self.analysis_thread.take() {
            join_thread_bounded(handle, CAPTURE_JOIN_TIMEOUT, "mc-analysis");
        }

        // 3. Shut down & join mc-writer (completes any active session on disk).
        if let Some(tx) = self.writer_tx.take() {
            let _ = tx.send_timeout(SaveSlideTask::Shutdown, UI_WORKER_SEND_TIMEOUT);
        }
        if let Some(handle) = self.writer_thread.take() {
            join_thread_bounded(handle, WRITER_JOIN_TIMEOUT, "mc-writer");
        }

        // Closing the sender drains queued exports after the writer has acknowledged them.
        if let Some(exports) = self.exports.take() {
            join_thread_bounded(exports.close(), WRITER_JOIN_TIMEOUT, "mc-export");
        }
    }
}

fn is_same_process_instance(expected: &WindowIdentity, candidate: &WindowIdentity) -> bool {
    expected.pid == candidate.pid
        && (expected.process_start_time_100ns == 0
            || candidate.process_start_time_100ns == 0
            || expected.process_start_time_100ns == candidate.process_start_time_100ns)
}

fn join_thread_bounded(handle: JoinHandle<()>, timeout: Duration, name: &str) {
    let deadline = Instant::now() + timeout;
    while !handle.is_finished() && Instant::now() < deadline {
        std::thread::sleep(Duration::from_millis(10));
    }
    if handle.is_finished() {
        let _ = handle.join();
    } else {
        tracing::warn!(
            thread = name,
            timeout_ms = timeout.as_millis() as u64,
            "Worker thread did not exit within shutdown timeout; detaching to prevent hang"
        );
    }
}

impl Drop for AppOrchestrator {
    fn drop(&mut self) {
        self.shutdown();
    }
}

fn open_folder_in_os(path: &Path) -> Result<()> {
    #[cfg(windows)]
    {
        use windows::Win32::UI::Shell::ShellExecuteW;
        use windows::Win32::UI::WindowsAndMessaging::SW_SHOWNORMAL;
        use windows::core::PCWSTR;

        let op: Vec<u16> = "open\0".encode_utf16().collect();
        let mut target: Vec<u16> = path.to_string_lossy().encode_utf16().collect();
        target.push(0);

        // SAFETY: Both `op` and `target` are null-terminated UTF-16 strings.
        let res = unsafe {
            ShellExecuteW(
                None,
                PCWSTR(op.as_ptr()),
                PCWSTR(target.as_ptr()),
                PCWSTR::null(),
                PCWSTR::null(),
                SW_SHOWNORMAL,
            )
        };
        if (res.0 as isize) <= 32 {
            return Err(MeetingCaptureError::Win32(format!(
                "ShellExecuteW failed for '{}' (code={})",
                path.display(),
                res.0 as isize
            )));
        }
        Ok(())
    }
    #[cfg(not(windows))]
    {
        let _ = path;
        Ok(())
    }
}
