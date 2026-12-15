use crate::config::types::{AudioMode, CaptureStatus, NormalizedRoi, UiEvent, WindowIdentity};
use crossbeam_channel::{Sender, TrySendError};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex, RwLock};

/// A platform adapter wakes its event loop. Workers never own UI or HWND objects.
pub trait UiWake: std::fmt::Debug + Send + Sync + 'static {
    fn notify(&self);
}

/// The writer cannot wait on the analysis queue: analysis may itself be
/// waiting for a writer slot. Drain these small notices before considering a
/// new frame. A generation change discards all notices from the old recording.
#[derive(Debug, Clone)]
pub(super) struct Invalidation {
    pub ids: Vec<u64>,
    pub failed_write: bool,
}

/// Consolidated lifecycle state protected by a single mutex so generation checks, flag
/// transitions, and `UiEvent::StatusChanged` emission are atomic with zero TOCTOU windows.
#[derive(Debug, Clone)]
pub struct RuntimeLifecycleState {
    pub generation: u64,
    pub capture_active: bool,
    pub paused_by_user: bool,
    pub paused_minimized: bool,
    pub dynamic_video: bool,
    pub protected_black: bool,
    pub reconnecting: bool,
    pub shutdown_requested: bool,
    pub suspended: bool,
    pub target_started: bool,
    recording_mode: AudioMode,
    invalidations: Vec<Invalidation>,
    // Latch interruptions shorter than the audio worker's polling interval.
    audio_pause_pending: bool,
    pub latest_status: CaptureStatus,
    pub reconnected_target: Option<WindowIdentity>,
    pub worker_terminated_capture: bool,
}

impl Default for RuntimeLifecycleState {
    fn default() -> Self {
        Self {
            generation: 0,
            capture_active: false,
            paused_by_user: false,
            paused_minimized: false,
            dynamic_video: false,
            protected_black: false,
            reconnecting: false,
            shutdown_requested: false,
            suspended: false,
            target_started: false,
            recording_mode: AudioMode::Off,
            invalidations: Vec::new(),
            audio_pause_pending: false,
            latest_status: CaptureStatus::Idle,
            reconnected_target: None,
            worker_terminated_capture: false,
        }
    }
}

impl RuntimeLifecycleState {
    /// Initial start, device rebuild and reconnect all publish the same state.
    pub(crate) fn target_ready(&mut self, minimized: bool, worker_paused: bool) -> CaptureStatus {
        self.capture_active = true;
        self.target_started = true;
        self.reconnecting = false;
        self.paused_minimized = minimized;
        self.running_status(worker_paused)
    }

    fn audio_paused(&self) -> bool {
        !self.target_started
            || self.paused_by_user
            || self.paused_minimized
            || self.suspended
            || self.reconnecting
    }

    fn running_status(&self, worker_paused: bool) -> CaptureStatus {
        if self.reconnecting {
            CaptureStatus::Reconnecting
        } else if worker_paused || self.paused_by_user {
            CaptureStatus::PausedByUser
        } else if self.paused_minimized {
            CaptureStatus::PausedMinimized
        } else if self.protected_black {
            CaptureStatus::ProtectedBlack
        } else if self.dynamic_video {
            CaptureStatus::DynamicVideo
        } else {
            CaptureStatus::Capturing
        }
    }
}

/// Shared lightweight state coordinated across the UI, capture, analysis, and writer threads.
#[derive(Debug)]
pub struct SharedRuntimeState {
    notifier: RwLock<Option<Arc<dyn UiWake>>>,
    lifecycle: Mutex<RuntimeLifecycleState>,
    effective_roi: Mutex<NormalizedRoi>,
    active_session_id: Mutex<Option<String>>,
    gallery_dirty: AtomicBool,
    status_dirty: AtomicBool,
}

impl Default for SharedRuntimeState {
    fn default() -> Self {
        Self::new()
    }
}

impl SharedRuntimeState {
    pub fn new() -> Self {
        Self {
            notifier: RwLock::new(None),
            lifecycle: Mutex::new(RuntimeLifecycleState::default()),
            effective_roi: Mutex::new(NormalizedRoi::full()),
            active_session_id: Mutex::new(None),
            gallery_dirty: AtomicBool::new(false),
            status_dirty: AtomicBool::new(false),
        }
    }

    fn lock_lifecycle(&self) -> std::sync::MutexGuard<'_, RuntimeLifecycleState> {
        self.lifecycle
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner())
    }

    pub fn set_notifier(&self, notifier: impl UiWake) {
        if let Ok(mut guard) = self.notifier.write() {
            *guard = Some(Arc::new(notifier));
        }
    }

    pub fn notify_ui(&self) {
        let notifier = self.notifier.read().ok().and_then(|guard| guard.clone());
        if let Some(notifier) = notifier {
            notifier.notify();
        }
    }

    /// A failed session cannot be allowed to become live again when WGC finishes starting.
    /// Invalidate its generation under the same lock as the status transition.
    pub fn fail_generation(&self, generation: u64, tx: &Sender<UiEvent>, message: String) -> bool {
        self.update_for_generation(generation, tx, |st| {
            *st = RuntimeLifecycleState {
                generation: st.generation.saturating_add(1),
                worker_terminated_capture: true,
                ..Default::default()
            };
            Some(CaptureStatus::Error(message))
        })
    }

    pub fn emit_ui_event(&self, tx: &Sender<UiEvent>, event: UiEvent) {
        let wake = if let UiEvent::StatusChanged(ref status) = event {
            let mut guard = self.lock_lifecycle();
            guard.latest_status = status.clone();
            self.queue_ui_event(tx, event)
        } else {
            self.queue_ui_event(tx, event)
        };
        if wake {
            self.notify_ui();
        }
    }

    /// May be called under the lifecycle lock. Wake the platform only after
    /// releasing it, including when the UI drained the queue during overflow.
    fn queue_ui_event(&self, tx: &Sender<UiEvent>, event: UiEvent) -> bool {
        match tx.try_send(event) {
            Ok(()) | Err(TrySendError::Full(UiEvent::RecordingChanged(_))) => true,
            Err(TrySendError::Full(UiEvent::StatusChanged(_))) => {
                self.status_dirty.store(true, Ordering::Release);
                true
            }
            Err(TrySendError::Full(
                UiEvent::SessionStarted
                | UiEvent::SlideCaptured { .. }
                | UiEvent::SlideReappeared { .. }
                | UiEvent::SlidesDeleted { .. }
                | UiEvent::SessionDeleted { .. }
                | UiEvent::EmptySessionsCleaned { .. }
                | UiEvent::GalleryReconciled { .. }
                | UiEvent::SessionsUpdated(_),
            )) => {
                self.mark_gallery_dirty();
                true
            }
            Err(_) => false,
        }
    }

    pub(super) fn take_missed_status(&self) -> Option<CaptureStatus> {
        self.status_dirty
            .swap(false, Ordering::AcqRel)
            .then(|| self.latest_status())
    }

    pub(super) fn mark_gallery_dirty(&self) {
        self.gallery_dirty.store(true, Ordering::Release);
    }

    pub(super) fn take_gallery_dirty(&self) -> bool {
        self.gallery_dirty.swap(false, Ordering::AcqRel)
    }

    pub(super) fn invalidate_slides(&self, generation: u64, ids: Vec<u64>, failed_write: bool) {
        let mut st = self.lock_lifecycle();
        if generation != 0 && st.generation == generation && !st.shutdown_requested {
            st.invalidations.push(Invalidation { ids, failed_write });
        }
    }

    pub(super) fn take_invalidations(&self, generation: u64) -> Vec<Invalidation> {
        let mut st = self.lock_lifecycle();
        if generation == st.generation {
            std::mem::take(&mut st.invalidations)
        } else {
            Vec::new()
        }
    }

    /// Atomically verifies `expected_gen == current_generation && !shutdown_requested`, runs
    /// `mutate`, and optionally updates `latest_status` + sends `UiEvent::StatusChanged` under
    /// the same lock so stale worker threads can never overwrite a newer generation's status.
    pub fn update_for_generation<F>(
        &self,
        expected_gen: u64,
        tx: &Sender<UiEvent>,
        mutate: F,
    ) -> bool
    where
        F: FnOnce(&mut RuntimeLifecycleState) -> Option<CaptureStatus>,
    {
        let mut sent = false;
        let matched = {
            let mut st = self.lock_lifecycle();
            if expected_gen != 0 && st.generation == expected_gen && !st.shutdown_requested {
                let paused = st.audio_paused();
                let status = mutate(&mut st);
                if !paused && st.audio_paused() {
                    st.audio_pause_pending = true;
                }
                if let Some(status) = status {
                    st.latest_status = status.clone();
                    sent = self.queue_ui_event(tx, UiEvent::StatusChanged(status));
                }
                true
            } else {
                false
            }
        };
        if sent {
            self.notify_ui();
        }
        matched
    }

    /// Atomically verifies `expected_gen == current_generation && !shutdown_requested` before
    /// emitting a generation-scoped `UiEvent` (such as `TargetBound`, `RoiUpdated`, `TargetUnbound`).
    pub fn emit_event_for_generation(
        &self,
        expected_gen: u64,
        tx: &Sender<UiEvent>,
        event: UiEvent,
    ) -> bool {
        let mut sent = false;
        let matched = {
            let mut st = self.lock_lifecycle();
            if expected_gen != 0 && st.generation == expected_gen && !st.shutdown_requested {
                match &event {
                    UiEvent::StatusChanged(status) => st.latest_status = status.clone(),
                    UiEvent::RecordingChanged(mode) => st.recording_mode = *mode,
                    _ => {}
                }
                sent = self.queue_ui_event(tx, event);
                true
            } else {
                false
            }
        };
        if sent {
            self.notify_ui();
        }
        matched
    }

    pub fn begin_new_generation(&self, is_minimized: bool) -> u64 {
        let mut st = self.lock_lifecycle();
        *st = RuntimeLifecycleState {
            generation: st.generation.saturating_add(1),
            shutdown_requested: st.shutdown_requested,
            suspended: st.suspended,
            paused_minimized: is_minimized,
            capture_active: true,
            latest_status: CaptureStatus::SelectingTarget,
            ..Default::default()
        };
        st.generation
    }

    pub fn stop_active_generation(&self, tx: &Sender<UiEvent>, emit_idle: bool) -> u64 {
        let mut sent = false;
        let generation = {
            let mut st = self.lock_lifecycle();
            *st = RuntimeLifecycleState {
                generation: st.generation.saturating_add(1),
                shutdown_requested: st.shutdown_requested,
                suspended: st.suspended,
                latest_status: st.latest_status.clone(),
                ..Default::default()
            };
            if emit_idle {
                st.latest_status = CaptureStatus::Idle;
                sent = self.queue_ui_event(tx, UiEvent::StatusChanged(CaptureStatus::Idle));
            }
            st.generation
        };
        if sent {
            self.notify_ui();
        }
        generation
    }

    pub fn request_shutdown(&self) {
        let mut st = self.lock_lifecycle();
        st.shutdown_requested = true;
        st.recording_mode = AudioMode::Off;
        st.generation = st.generation.saturating_add(1);
        st.capture_active = false;
        st.reconnecting = false;
    }

    pub fn is_shutdown_requested(&self) -> bool {
        self.lock_lifecycle().shutdown_requested
    }

    pub fn set_suspended(&self, suspended: bool) {
        let mut st = self.lock_lifecycle();
        st.audio_pause_pending |= suspended;
        st.suspended = suspended;
    }

    pub fn recording_mode(&self) -> AudioMode {
        self.lock_lifecycle().recording_mode
    }

    /// The single recorder for this generation consumes any pending interruption.
    pub fn poll_audio_gate(&self, generation: u64) -> crate::audio::Gate {
        use crate::audio::Gate;
        let mut st = self.lock_lifecycle();
        if st.generation != generation
            || st.shutdown_requested
            || (!st.capture_active && !st.reconnecting)
        {
            Gate::Stop
        } else if std::mem::take(&mut st.audio_pause_pending) || st.audio_paused() {
            Gate::Pause
        } else {
            Gate::Run
        }
    }

    pub fn latest_status(&self) -> CaptureStatus {
        self.lock_lifecycle().latest_status.clone()
    }

    pub fn active_status_for_resume(&self) -> Option<CaptureStatus> {
        let st = self.lock_lifecycle();
        if !st.capture_active {
            return None;
        }
        Some(st.running_status(false))
    }

    pub fn is_capture_active(&self) -> bool {
        self.lock_lifecycle().capture_active
    }

    pub fn set_capture_active(&self, active: bool) {
        self.lock_lifecycle().capture_active = active;
    }

    pub fn is_paused_by_user(&self) -> bool {
        self.lock_lifecycle().paused_by_user
    }

    pub fn set_paused_by_user(&self, paused: bool) {
        let mut st = self.lock_lifecycle();
        st.audio_pause_pending |= paused;
        st.paused_by_user = paused;
    }

    pub fn is_paused_minimized(&self) -> bool {
        self.lock_lifecycle().paused_minimized
    }

    pub fn set_paused_minimized(&self, minimized: bool) {
        let mut st = self.lock_lifecycle();
        st.audio_pause_pending |= minimized;
        st.paused_minimized = minimized;
    }

    pub fn is_dynamic_video(&self) -> bool {
        self.lock_lifecycle().dynamic_video
    }

    pub fn set_dynamic_video(&self, dynamic: bool) {
        self.lock_lifecycle().dynamic_video = dynamic;
    }

    pub fn is_protected_black(&self) -> bool {
        self.lock_lifecycle().protected_black
    }

    pub fn set_protected_black(&self, black: bool) {
        self.lock_lifecycle().protected_black = black;
    }

    pub fn is_reconnecting(&self) -> bool {
        self.lock_lifecycle().reconnecting
    }

    pub fn set_reconnecting(&self, reconnecting: bool) {
        let mut st = self.lock_lifecycle();
        st.audio_pause_pending |= reconnecting;
        st.reconnecting = reconnecting;
    }

    pub fn generation(&self) -> u64 {
        self.lock_lifecycle().generation
    }

    pub fn bump_generation(&self) -> u64 {
        let mut st = self.lock_lifecycle();
        st.generation = st.generation.saturating_add(1);
        st.invalidations.clear();
        st.generation
    }

    pub fn effective_roi(&self) -> NormalizedRoi {
        self.effective_roi
            .lock()
            .map(|r| *r)
            .unwrap_or_else(|_| NormalizedRoi::full())
    }

    pub fn set_effective_roi(&self, roi: NormalizedRoi) {
        if let Ok(mut guard) = self.effective_roi.lock() {
            *guard = roi;
        }
    }

    pub fn active_session_id(&self) -> Option<String> {
        self.active_session_id.lock().ok().and_then(|g| g.clone())
    }

    pub fn set_active_session_id(&self, session_id: Option<String>) {
        if let Ok(mut guard) = self.active_session_id.lock() {
            *guard = session_id;
        }
    }

    pub fn set_reconnected_target(&self, target: Option<WindowIdentity>) {
        self.lock_lifecycle().reconnected_target = target;
    }

    pub fn take_reconnected_target(&self) -> Option<WindowIdentity> {
        self.lock_lifecycle().reconnected_target.take()
    }

    pub fn mark_worker_terminated_capture(&self) {
        self.lock_lifecycle().worker_terminated_capture = true;
    }

    pub fn clear_worker_terminated_capture(&self) {
        self.lock_lifecycle().worker_terminated_capture = false;
    }

    pub fn take_worker_terminated_capture(&self) -> bool {
        let mut st = self.lock_lifecycle();
        let was = st.worker_terminated_capture;
        st.worker_terminated_capture = false;
        was
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::audio::Gate;

    #[test]
    fn recording_follows_generation_and_never_starts_before_target() {
        let shared = SharedRuntimeState::new();
        let (tx, _rx) = crossbeam_channel::bounded(8);
        let first = shared.begin_new_generation(false);
        assert_eq!(shared.poll_audio_gate(first), Gate::Pause);
        shared.update_for_generation(first, &tx, |st| Some(st.target_ready(false, false)));
        assert_eq!(shared.poll_audio_gate(first), Gate::Run);
        shared.set_dynamic_video(true);
        assert_eq!(shared.poll_audio_gate(first), Gate::Run);
        shared.set_paused_minimized(true);
        shared.set_paused_by_user(true);
        shared.set_paused_minimized(false);
        assert_eq!(shared.poll_audio_gate(first), Gate::Pause);
        shared.set_paused_by_user(false);
        shared.set_reconnecting(true);
        assert_eq!(shared.poll_audio_gate(first), Gate::Pause);
        shared.set_reconnecting(false);
        shared.set_suspended(true);
        assert_eq!(shared.poll_audio_gate(first), Gate::Pause);
        shared.set_suspended(false);
        assert_eq!(shared.poll_audio_gate(first), Gate::Run);
        shared.set_paused_by_user(true);
        shared.set_paused_by_user(false);
        assert_eq!(shared.poll_audio_gate(first), Gate::Pause);
        assert_eq!(shared.poll_audio_gate(first), Gate::Run);
        let second = shared.begin_new_generation(false);
        assert_eq!(shared.poll_audio_gate(first), Gate::Stop);
        assert_eq!(shared.poll_audio_gate(second), Gate::Pause);
        shared.request_shutdown();
        assert_eq!(shared.poll_audio_gate(second), Gate::Stop);
    }

    #[test]
    fn recording_status_survives_full_ui_queue_and_rejects_late_events() {
        let shared = SharedRuntimeState::new();
        let (tx, _rx) = crossbeam_channel::bounded(1);
        let first = shared.begin_new_generation(false);
        shared.update_for_generation(first, &tx, |st| Some(st.target_ready(false, false)));
        assert!(tx.is_full());
        shared.emit_event_for_generation(first, &tx, UiEvent::RecordingChanged(AudioMode::System));
        assert_eq!(shared.recording_mode(), AudioMode::System);
        shared.begin_new_generation(false);
        assert!(!shared.emit_event_for_generation(
            first,
            &tx,
            UiEvent::RecordingChanged(AudioMode::SystemAndMic)
        ));
        assert_eq!(shared.recording_mode(), AudioMode::Off);
    }

    #[test]
    fn congested_ui_coalesces_rescan_and_invalidations_stay_in_their_generation() {
        let state = SharedRuntimeState::new();
        let (tx, _rx) = crossbeam_channel::bounded(1);
        tx.send(UiEvent::SessionStarted).unwrap();
        for _ in 0..30 {
            state.emit_ui_event(&tx, UiEvent::SessionsUpdated(Vec::new()));
        }
        assert!(state.take_gallery_dirty());
        assert!(!state.take_gallery_dirty());
        let old = state.begin_new_generation(false);
        state.invalidate_slides(old, vec![1], true);
        let current = state.begin_new_generation(false);
        state.invalidate_slides(old, vec![2], true);
        state.invalidate_slides(current, vec![1, 3], false);
        assert!(state.take_invalidations(old).is_empty());
        let updates = state.take_invalidations(current);
        assert_eq!(updates.len(), 1);
        assert_eq!(updates[0].ids, [1, 3]);
        assert!(!updates[0].failed_write);
        assert!(state.take_invalidations(current).is_empty());
    }
}
