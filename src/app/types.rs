use crate::capture::CaptureControlCmd;
use crate::capture::types::CapturedAnalysisFrame;
use crate::config::types::{
    AppConfig, AppKind, CaptureMode, CaptureReason, GpuBackend, ImageQuality, ImageResolution,
    NormalizedRoi, RawImageFrame, ReappearanceEvent, RoiSource, SlideRecord, UiEvent,
    WindowIdentity,
};
use crate::diagnostics::MetricsTracker;
use crossbeam_channel::{Receiver, Sender, TrySendError};
use std::sync::Arc;

pub const UI_CMD_CHANNEL_CAP: usize = 64;
pub const UI_EVENT_CHANNEL_CAP: usize = 512;
pub(crate) const RECENT_SLIDE_LIMIT: usize = 12;
pub const CAPTURE_CTRL_CHANNEL_CAP: usize = 32;
pub const ANALYSIS_FRAME_CHANNEL_CAP: usize = 2;
pub const ANALYSIS_CTRL_CHANNEL_CAP: usize = 64;
pub const SAVE_SLIDE_CHANNEL_CAP: usize = 32;
pub const SYSTEM_EVENT_CHANNEL_CAP: usize = 64;

pub use super::lifecycle::{RuntimeLifecycleState, SharedRuntimeState};

/// Sends a frame onto a bounded channel (`cap = 2`) using drop-oldest backpressure.
pub fn send_frame_drop_oldest<T>(
    tx: &Sender<T>,
    evict_rx: &Receiver<T>,
    frame: T,
    metrics: &MetricsTracker,
) -> bool {
    match tx.try_send(frame) {
        Ok(()) => true,
        Err(TrySendError::Full(newest)) => {
            if evict_rx.try_recv().is_ok() {
                metrics.record_frame_dropped_backpressure();
            }
            match tx.try_send(newest) {
                Ok(()) => true,
                Err(TrySendError::Full(_)) => {
                    metrics.record_frame_dropped_backpressure();
                    false
                }
                Err(TrySendError::Disconnected(_)) => false,
            }
        }
        Err(TrySendError::Disconnected(_)) => false,
    }
}

/// Frame envelope passed from `mc-capture` -> `mc-analysis` (`cap = 2`, drop-oldest).
#[derive(Debug, Clone)]
pub struct AnalysisFrameMsg {
    pub generation: u64,
    pub frame: CapturedAnalysisFrame,
}

/// Commands sent to `mc-capture` (`cap = 32`).
#[derive(Debug, Clone)]
pub enum CaptureThreadCmd {
    StartTarget {
        generation: u64,
        target: WindowIdentity,
        gpu_backend: GpuBackend,
        config: AppConfig,
    },
    Control(CaptureControlCmd),
    UpdateAppConfig(AppConfig),
    SetDynamicVideo(bool),
    RebuildSession,
    SuspendForPower,
    ResumeFromPower,
    Shutdown,
}

/// Control commands sent to `mc-analysis` (never dropped by frame backpressure).
#[derive(Debug, Clone)]
pub enum AnalysisControlCmd {
    ResetSession {
        generation: u64,
        meeting_name: String,
        app_kind: AppKind,
        manual_roi: Option<NormalizedRoi>,
        initial_roi: NormalizedRoi,
        initial_roi_source: RoiSource,
        config: AppConfig,
    },
    UpdateConfig(AppConfig),
    SetCaptureMode(CaptureMode),
    SetManualRoi(Option<NormalizedRoi>),
    SetPausedByUser(bool),
    SetPausedMinimized(bool),
    ManualSnapshot {
        generation: u64,
        reason: CaptureReason,
    },
    RemoveDedupSlides {
        generation: u64,
        slide_ids: Vec<u64>,
    },
    StopSession,
    StopSessionForGeneration(u64),
    ExportCheckpoint(Sender<Option<String>>),
    LatestExportable(Sender<crate::Result<Option<String>>>),
    Shutdown,
}

/// Tasks sent from `mc-analysis` -> `mc-writer` (`cap = 32`, never dropped).
#[derive(Debug, Clone)]
#[allow(clippy::large_enum_variant)]
pub enum SaveSlideTask {
    CreateSession {
        generation: u64,
        audio: crate::AudioMode,
        language: crate::Language,
        meeting_name: String,
        app_kind: AppKind,
        roi: NormalizedRoi,
    },
    SaveNewSlide {
        generation: u64,
        record: SlideRecord,
        frame: RawImageFrame,
    },
    RecordReappearance {
        generation: u64,
        slide_id: u64,
        event: ReappearanceEvent,
    },
    DeleteSlides {
        session_id: String,
        slide_ids: Vec<u64>,
    },
    DeleteSession {
        session_id: String,
    },
    CleanEmptySessions,
    RecoverAndListSessions,
    RefreshSessions,
    ReconcileGallery,
    LatestExportable(Sender<crate::Result<Option<String>>>),
    ResolveFolder {
        session_id: Option<String>,
        reply: Sender<crate::Result<std::path::PathBuf>>,
    },
    ExportCheckpoint(Sender<Option<String>>),
    UpdateImageOptions {
        resolution: ImageResolution,
        quality: ImageQuality,
    },
    CompleteActiveSession,
    Shutdown,
}

/// System/lifecycle events forwarded from `NativeUiHost` hooks to `AppOrchestrator`.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum SystemEvent {
    PowerSuspend,
    PowerResume,
    DisplayChange,
    TargetLocationChanged(isize),
    TargetForegroundChanged(isize),
    TargetMinimized(isize),
    TargetRestored(isize),
    TargetDestroyed(isize),
}

/// Shared worker dependencies bundle.
#[derive(Clone)]
pub struct WorkerContext {
    pub shared: Arc<SharedRuntimeState>,
    pub metrics: Arc<MetricsTracker>,
    pub ui_event_tx: Sender<UiEvent>,
}
