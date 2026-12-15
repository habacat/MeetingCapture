use crate::config::types::{
    AppConfig, CaptureMode, CaptureReason, CaptureStatus, NormalizedRoi, RawImageFrame, RoiSource,
    VisionThresholds,
};
use crate::vision::metrics::{
    compute_block_luma_means, compute_phash, compute_ssim, global_diff_metrics, grid_block_metrics,
    luma_stats, phash_hamming, verify_gray_detail, verify_high_res_detail,
};
use crate::vision::types::{
    DetectorAction, GRID_BLOCKS, GrayFrame, LowResFrame, SlideCandidate, blake3_hex_bytes,
};
use std::collections::VecDeque;

#[derive(Debug, Clone)]
struct BufferedHighRes {
    request_id: u64,
    frame: RawImageFrame,
    mono_ms: u64,
    byte_len: usize,
}

/// Bounded ring buffer protecting high-resolution candidate payloads during rapid slide flips.
#[derive(Debug, Clone)]
pub struct CandidateRingBuffer {
    max_frames: usize,
    max_bytes: usize,
    total_bytes: usize,
    entries: VecDeque<BufferedHighRes>,
}

impl Default for CandidateRingBuffer {
    fn default() -> Self {
        let cfg = AppConfig::default();
        Self::new(cfg.max_candidate_frames, cfg.max_candidate_cache_bytes)
    }
}

impl CandidateRingBuffer {
    pub fn new(max_frames: usize, max_bytes: usize) -> Self {
        Self {
            max_frames: max_frames.max(1),
            max_bytes: max_bytes.max(1024),
            total_bytes: 0,
            entries: VecDeque::new(),
        }
    }

    pub fn len(&self) -> usize {
        self.entries.len()
    }

    pub fn is_empty(&self) -> bool {
        self.entries.is_empty()
    }

    pub fn total_bytes(&self) -> usize {
        self.total_bytes
    }

    pub fn max_frames(&self) -> usize {
        self.max_frames
    }

    pub fn max_bytes(&self) -> usize {
        self.max_bytes
    }

    pub fn clear(&mut self) {
        self.entries.clear();
        self.total_bytes = 0;
    }

    pub fn set_limits(&mut self, max_frames: usize, max_bytes: usize) {
        self.max_frames = max_frames.max(1);
        self.max_bytes = max_bytes.max(1024);
        while self.entries.len() > self.max_frames || self.total_bytes > self.max_bytes {
            let Some(evicted) = self.entries.pop_front() else {
                break;
            };
            self.total_bytes = self.total_bytes.saturating_sub(evicted.byte_len);
        }
    }

    pub fn push(&mut self, request_id: u64, frame: RawImageFrame, mono_ms: u64) -> bool {
        let byte_len = frame.data.len();
        if !frame.is_valid() || byte_len == 0 {
            return false;
        }

        // Replace existing entry if same request_id already exists.
        if let Some(pos) = self.entries.iter().position(|e| e.request_id == request_id)
            && let Some(removed) = self.entries.remove(pos)
        {
            self.total_bytes = self.total_bytes.saturating_sub(removed.byte_len);
        }

        // Reject oversized frames when the buffer already holds valid frames, OR when the single
        // frame exceeds the budget (note: if the caller's budget is smaller than a single frame
        // such as a 4K/5K capture on a 4 MB budget, callers handle `false` by clearing
        // `pending_request_id` so high-res fallback readback still works cleanly).
        if byte_len > self.max_bytes {
            return false;
        }

        while self.entries.len() >= self.max_frames
            || self.total_bytes.saturating_add(byte_len) > self.max_bytes
        {
            let Some(evicted) = self.entries.pop_front() else {
                break;
            };
            self.total_bytes = self.total_bytes.saturating_sub(evicted.byte_len);
        }

        self.total_bytes += byte_len;
        self.entries.push_back(BufferedHighRes {
            request_id,
            frame,
            mono_ms,
            byte_len,
        });
        true
    }

    pub fn get(&self, request_id: u64) -> Option<&RawImageFrame> {
        self.entries
            .iter()
            .rev()
            .find(|e| e.request_id == request_id)
            .map(|e| &e.frame)
    }

    pub fn take(&mut self, request_id: u64) -> Option<RawImageFrame> {
        let pos = self
            .entries
            .iter()
            .position(|e| e.request_id == request_id)?;
        let removed = self.entries.remove(pos)?;
        self.total_bytes = self.total_bytes.saturating_sub(removed.byte_len);
        Some(removed.frame)
    }

    pub fn latest(&self) -> Option<&RawImageFrame> {
        self.entries.back().map(|e| &e.frame)
    }

    pub fn latest_mono_ms(&self) -> Option<u64> {
        self.entries.back().map(|e| e.mono_ms)
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum DetectorState {
    Idle,
    Stabilizing,
    DynamicVideo,
    ProtectedBlack,
}

#[derive(Debug, Clone, Copy)]
struct ScaledThresholds {
    global_mad: f32,
    changed_area: f32,
    pixel_diff_eps: u8,
    phash_hamming: u32,
    ssim: f32,
    grid_block_mad: f32,
    grid_blocks_min: usize,
    high_res_detail: f32,
    grid_consecutive_required: usize,
    cursor_ignore_radius_px: u32,
}

#[derive(Debug, Clone)]
struct ConfirmedReferenceSnapshot {
    confirmed_reference: Option<GrayFrame>,
    confirmed_reference_full_low_res: Option<GrayFrame>,
    confirmed_reference_roi: NormalizedRoi,
    confirmed_reference_phash: u64,
    confirmed_reference_high_res: Option<RawImageFrame>,
}

/// 3-layer slide change detector and monotonic stability state machine.
#[derive(Debug, Clone)]
pub struct SlideDetector {
    mode: CaptureMode,
    stability_wait_ms: u64,
    thresholds: VisionThresholds,
    state: DetectorState,
    confirmed_reference: Option<GrayFrame>,
    confirmed_reference_full_low_res: Option<GrayFrame>,
    confirmed_reference_roi: NormalizedRoi,
    confirmed_reference_phash: u64,
    confirmed_reference_high_res: Option<RawImageFrame>,
    last_committed_snapshot: Option<(u64, ConfirmedReferenceSnapshot)>,
    prev_frame: Option<GrayFrame>,
    prev_frame_full_low_res: Option<GrayFrame>,
    prev_frame_phash: u64,
    pending_frame: Option<GrayFrame>,
    pending_full_low_res: Option<GrayFrame>,
    pending_roi: NormalizedRoi,
    pending_roi_source: RoiSource,
    pending_reason: CaptureReason,
    pending_local_only: bool,
    pending_changed_blocks: Vec<usize>,
    transition_motion_blocks: [bool; GRID_BLOCKS],
    hot_block_streaks: [u8; GRID_BLOCKS],
    stable_since_ms: Option<u64>,
    transition_start_ms: Option<u64>,
    last_change_ms: Option<u64>,
    last_frame_roi: NormalizedRoi,
    last_frame_roi_source: RoiSource,
    consecutive_grid_change_frames: usize,
    consecutive_zero_black_frames: usize,
    high_res_requested_for_pending: bool,
    pending_request_id: Option<u64>,
    next_request_id: u64,
    next_candidate_id: u64,
    ring_buffer: CandidateRingBuffer,
}

impl Default for SlideDetector {
    fn default() -> Self {
        Self::from_config(&AppConfig::default())
    }
}

impl SlideDetector {
    pub fn new(
        mode: CaptureMode,
        stability_wait_ms: u64,
        thresholds: VisionThresholds,
        max_candidate_frames: usize,
        max_candidate_cache_bytes: usize,
    ) -> Self {
        Self {
            mode,
            stability_wait_ms: stability_wait_ms.max(1),
            thresholds,
            state: DetectorState::Idle,
            confirmed_reference: None,
            confirmed_reference_full_low_res: None,
            confirmed_reference_roi: NormalizedRoi::full(),
            confirmed_reference_phash: 0,
            confirmed_reference_high_res: None,
            last_committed_snapshot: None,
            prev_frame: None,
            prev_frame_full_low_res: None,
            prev_frame_phash: 0,
            pending_frame: None,
            pending_full_low_res: None,
            pending_roi: NormalizedRoi::full(),
            pending_roi_source: RoiSource::FullFrameFallback,
            pending_reason: CaptureReason::AutoSlideChange,
            pending_local_only: false,
            pending_changed_blocks: Vec::new(),
            transition_motion_blocks: [false; GRID_BLOCKS],
            hot_block_streaks: [0; GRID_BLOCKS],
            stable_since_ms: None,
            transition_start_ms: None,
            last_change_ms: None,
            last_frame_roi: NormalizedRoi::full(),
            last_frame_roi_source: RoiSource::FullFrameFallback,
            consecutive_grid_change_frames: 0,
            consecutive_zero_black_frames: 0,
            high_res_requested_for_pending: false,
            pending_request_id: None,
            next_request_id: 1,
            next_candidate_id: 1,
            ring_buffer: CandidateRingBuffer::new(max_candidate_frames, max_candidate_cache_bytes),
        }
    }

    pub fn from_config(config: &AppConfig) -> Self {
        let validated = config.clone().validated();
        Self::new(
            validated.capture_mode,
            validated.stability_wait_ms,
            validated.vision_thresholds,
            validated.max_candidate_frames,
            validated.max_candidate_cache_bytes,
        )
    }

    pub fn set_mode(&mut self, mode: CaptureMode) {
        self.mode = mode;
    }

    pub fn set_stability_wait_ms(&mut self, stability_wait_ms: u64) {
        self.stability_wait_ms = stability_wait_ms.max(1);
    }

    pub fn set_thresholds(&mut self, thresholds: VisionThresholds) {
        self.thresholds = thresholds;
    }

    pub fn set_candidate_buffer_limits(&mut self, max_frames: usize, max_bytes: usize) {
        self.ring_buffer.set_limits(max_frames, max_bytes);
    }

    pub fn set_confirmed_reference_high_res(&mut self, frame: RawImageFrame) {
        if frame.is_valid() {
            self.confirmed_reference_high_res = Some(frame);
        }
    }

    pub fn mode(&self) -> CaptureMode {
        self.mode
    }

    pub fn is_dynamic_video(&self) -> bool {
        self.state == DetectorState::DynamicVideo
    }

    pub fn is_protected_black(&self) -> bool {
        self.state == DetectorState::ProtectedBlack
    }

    pub fn needs_tick(&self) -> bool {
        matches!(
            self.state,
            DetectorState::Stabilizing | DetectorState::DynamicVideo
        )
    }

    /// Discards any in-flight stabilization / dynamic-video state when capture pauses or the
    /// target window minimizes, preserving `confirmed_reference` so resuming never finalizes a
    /// stale pre-pause animation frame or attaches fresh pixels to old low-res hashes.
    pub fn discard_pending_keep_reference(&mut self) {
        self.clear_pending_state();
        self.ring_buffer.clear();
        self.consecutive_zero_black_frames = 0;
        if matches!(
            self.state,
            DetectorState::Stabilizing | DetectorState::DynamicVideo
        ) {
            self.state = DetectorState::Idle;
        }
    }

    /// Reverts `confirmed_reference` if high-res readback failed for `candidate_id` after
    /// `CandidateReady` was emitted, so the next available frame re-triggers slide capture instead
    /// of silently losing the slide forever.
    pub fn revert_failed_candidate(&mut self, candidate_id: u64) {
        if let Some((saved_id, snap)) = self.last_committed_snapshot.take() {
            if saved_id == candidate_id {
                self.confirmed_reference = snap.confirmed_reference;
                self.confirmed_reference_full_low_res = snap.confirmed_reference_full_low_res;
                self.confirmed_reference_roi = snap.confirmed_reference_roi;
                self.confirmed_reference_phash = snap.confirmed_reference_phash;
                self.confirmed_reference_high_res = snap.confirmed_reference_high_res;
                self.prev_frame = self.confirmed_reference.clone();
                self.prev_frame_full_low_res = self.confirmed_reference_full_low_res.clone();
                self.prev_frame_phash = self.confirmed_reference_phash;
            } else {
                self.last_committed_snapshot = Some((saved_id, snap));
            }
        }
    }

    /// Once the candidate owns valid high-res pixels the readback rollback
    /// snapshot (possibly an entire previous 4K page) is no longer needed.
    pub(crate) fn finish_readback(&mut self) {
        self.last_committed_snapshot = None;
    }

    /// A failed durable write must not suppress the next matching frame. Leave
    /// any newer transition and its buffered high-resolution pixels intact.
    pub(crate) fn forget_unsaved_reference(&mut self) {
        self.confirmed_reference = None;
        self.confirmed_reference_full_low_res = None;
        self.confirmed_reference_high_res = None;
        self.confirmed_reference_phash = 0;
        self.last_committed_snapshot = None;
    }

    pub fn confirmed_reference(&self) -> Option<&GrayFrame> {
        self.confirmed_reference.as_ref()
    }

    pub fn candidate_buffer(&self) -> &CandidateRingBuffer {
        &self.ring_buffer
    }

    pub fn reset(&mut self) {
        self.state = DetectorState::Idle;
        self.confirmed_reference = None;
        self.confirmed_reference_full_low_res = None;
        self.confirmed_reference_roi = NormalizedRoi::full();
        self.confirmed_reference_phash = 0;
        self.confirmed_reference_high_res = None;
        self.last_committed_snapshot = None;
        self.prev_frame = None;
        self.prev_frame_full_low_res = None;
        self.prev_frame_phash = 0;
        self.pending_frame = None;
        self.pending_full_low_res = None;
        self.pending_changed_blocks.clear();
        self.transition_motion_blocks = [false; GRID_BLOCKS];
        self.hot_block_streaks = [0; GRID_BLOCKS];
        self.stable_since_ms = None;
        self.transition_start_ms = None;
        self.last_change_ms = None;
        self.consecutive_grid_change_frames = 0;
        self.consecutive_zero_black_frames = 0;
        self.high_res_requested_for_pending = false;
        self.pending_request_id = None;
        self.ring_buffer.clear();
    }

    fn scaled_thresholds(&self) -> ScaledThresholds {
        let t = &self.thresholds;
        match self.mode {
            CaptureMode::Smart | CaptureMode::FullPage => ScaledThresholds {
                global_mad: t.global_mad_threshold,
                changed_area: t.changed_area_threshold,
                pixel_diff_eps: t.pixel_diff_eps,
                phash_hamming: t.phash_hamming_threshold,
                ssim: t.ssim_threshold,
                grid_block_mad: t.grid_block_mad_threshold,
                grid_blocks_min: t.grid_changed_blocks_threshold,
                high_res_detail: t.high_res_detail_threshold,
                grid_consecutive_required: 2,
                cursor_ignore_radius_px: t.cursor_ignore_radius_px,
            },
            CaptureMode::HighSensitivity => ScaledThresholds {
                global_mad: t.global_mad_threshold * 0.6,
                changed_area: t.changed_area_threshold * 0.5,
                pixel_diff_eps: t.pixel_diff_eps,
                phash_hamming: t.phash_hamming_threshold,
                ssim: t.ssim_threshold,
                grid_block_mad: t.grid_block_mad_threshold * 0.6,
                grid_blocks_min: 1,
                high_res_detail: t.high_res_detail_threshold * 0.6,
                grid_consecutive_required: 1,
                cursor_ignore_radius_px: t.cursor_ignore_radius_px,
            },
        }
    }

    fn alloc_request_id(&mut self) -> u64 {
        let id = self.next_request_id;
        self.next_request_id += 1;
        id
    }

    fn alloc_candidate_id(&mut self) -> u64 {
        let id = self.next_candidate_id;
        self.next_candidate_id += 1;
        id
    }

    /// Processes a new low-resolution frame (with optional synchronous high-resolution ROI frame).
    pub fn on_frame(
        &mut self,
        frame: &LowResFrame,
        roi: NormalizedRoi,
        roi_source: RoiSource,
        high_res: Option<&RawImageFrame>,
    ) -> Vec<DetectorAction> {
        let mut actions = Vec::new();
        if !frame.is_valid() {
            return actions;
        }

        // 1. ProtectedBlack detection: ONLY from full_window_is_zero_black >= 3 consecutive frames.
        if frame.full_window_is_zero_black {
            self.consecutive_zero_black_frames += 1;
            if self.consecutive_zero_black_frames >= 3
                && self.state != DetectorState::ProtectedBlack
            {
                self.state = DetectorState::ProtectedBlack;
                self.clear_pending_state();
                actions.push(DetectorAction::StateChanged(CaptureStatus::ProtectedBlack));
            }
            return actions;
        }

        self.consecutive_zero_black_frames = 0;
        if self.state == DetectorState::ProtectedBlack {
            self.state = DetectorState::Idle;
            actions.push(DetectorAction::StateChanged(CaptureStatus::Capturing));
        }

        let roi_gray = frame.as_gray_view().crop_roi(roi);
        if !roi_gray.is_valid() {
            return actions;
        }

        // 2. Dark/black loading screen filter inside ROI (never corrupts confirmed_reference).
        let stats = luma_stats(roi_gray.as_view());
        if stats.mean < self.thresholds.black_luma_threshold
            && stats.stddev < self.thresholds.black_stddev_threshold
        {
            if self.state == DetectorState::Stabilizing {
                self.clear_pending_state();
                self.state = DetectorState::Idle;
            } else if self.state == DetectorState::DynamicVideo {
                // Video faded to black / screen share ended to a black canvas: exit DynamicVideo
                // cleanly to Idle instead of letting `tick()` finalize a black frame.
                self.clear_pending_state();
                self.state = DetectorState::Idle;
                actions.push(DetectorAction::StateChanged(CaptureStatus::Capturing));
            }
            return actions;
        }

        self.last_frame_roi = roi;
        self.last_frame_roi_source = roi_source;
        let now_ms = frame.mono_ms;
        let full_low_res = frame.to_gray_frame();
        let cur_phash = if self.prev_frame.as_ref() == Some(&roi_gray) {
            self.prev_frame_phash
        } else {
            compute_phash(roi_gray.as_view())
        };

        // 3. First non-black frame establishing the initial slide candidate & reference.
        if self.confirmed_reference.is_none() {
            self.handle_initial_frame(
                roi_gray,
                full_low_res,
                cur_phash,
                roi,
                roi_source,
                now_ms,
                high_res,
                &mut actions,
            );
            return actions;
        }

        // Re-crop `confirmed_reference` (and `prev_frame`) whenever the effective ROI shifts
        // mid-session (e.g. toggling Smart <-> FullPage or adjusting manual ROI) so static slides
        // do not spuriously look like brand-new slide transitions solely due to coordinate shifts.
        if !rois_nearly_equal(roi, self.confirmed_reference_roi)
            && let Some(ref ref_full) = self.confirmed_reference_full_low_res
        {
            let recropped = ref_full.as_view().crop_roi(roi);
            if recropped.is_valid() {
                self.confirmed_reference_phash = compute_phash(recropped.as_view());
                self.confirmed_reference = Some(recropped);
                self.confirmed_reference_roi = roi;
                self.confirmed_reference_high_res = None;
            }
            if let Some(ref prev_full) = self.prev_frame_full_low_res {
                let prev_recropped = prev_full.as_view().crop_roi(roi);
                if prev_recropped.is_valid() {
                    self.prev_frame_phash = compute_phash(prev_recropped.as_view());
                    self.prev_frame = Some(prev_recropped);
                }
            }
        }

        let scaled = self.scaled_thresholds();
        let ref_gray = self.confirmed_reference.as_ref().expect("checked is_some");
        let (prev_gray, prev_phash) = match self.prev_frame.as_ref() {
            Some(prev) => (prev, self.prev_frame_phash),
            None => (ref_gray, self.confirmed_reference_phash),
        };

        // Compare against previous frame (frame-to-frame motion) and against confirmed reference.
        let f2f_global = global_diff_metrics(
            roi_gray.as_view(),
            prev_gray.as_view(),
            scaled.pixel_diff_eps,
        );
        let f2f_phash_dist = phash_hamming(cur_phash, prev_phash);
        let f2f_ssim = compute_ssim(roi_gray.as_view(), prev_gray.as_view());
        let f2f_grid = grid_block_metrics(
            roi_gray.as_view(),
            prev_gray.as_view(),
            scaled.grid_block_mad,
        );

        let f2f_global_changed = f2f_global.mad > scaled.global_mad
            || f2f_global.changed_area_ratio > scaled.changed_area
            || f2f_phash_dist > scaled.phash_hamming
            || f2f_ssim < scaled.ssim;
        let f2f_grid_changed = f2f_grid.changed_blocks_count >= scaled.grid_blocks_min;

        let ref_global = global_diff_metrics(
            roi_gray.as_view(),
            ref_gray.as_view(),
            scaled.pixel_diff_eps,
        );
        let ref_phash_dist = phash_hamming(cur_phash, self.confirmed_reference_phash);
        let ref_ssim = compute_ssim(roi_gray.as_view(), ref_gray.as_view());
        let ref_grid = grid_block_metrics(
            roi_gray.as_view(),
            ref_gray.as_view(),
            scaled.grid_block_mad,
        );

        let ref_global_changed = ref_global.mad > scaled.global_mad
            || ref_global.changed_area_ratio > scaled.changed_area
            || ref_phash_dist > scaled.phash_hamming
            || ref_ssim < scaled.ssim;
        let ref_grid_changed = ref_grid.changed_blocks_count >= scaled.grid_blocks_min;

        if ref_grid_changed || f2f_grid_changed {
            self.consecutive_grid_change_frames += 1;
        } else {
            self.consecutive_grid_change_frames = 0;
        }

        // Update per-block continuous motion streak counter to detect fixed small corner
        // speaker-webcam PiPs / small localized GIFs (<= 9 active blocks, <= 12 hot blocks total).
        for idx in 0..GRID_BLOCKS {
            if f2f_grid.block_mads[idx] > scaled.grid_block_mad {
                self.hot_block_streaks[idx] = self.hot_block_streaks[idx].saturating_add(1);
            } else {
                self.hot_block_streaks[idx] = self.hot_block_streaks[idx].saturating_sub(1);
            }
        }
        let hot_pip_count = self.hot_block_streaks.iter().filter(|&&s| s >= 3).count();
        let has_confined_pip_profile = hot_pip_count > 0 && hot_pip_count <= 12;

        match self.state {
            DetectorState::ProtectedBlack => unreachable!("handled above"),
            DetectorState::DynamicVideo => {
                // Allow DynamicVideo to exit cleanly when a video stops and ONLY a persistent,
                // small corner webcam PiP continues animating.
                let only_pip_moving_in_video = has_confined_pip_profile
                    && f2f_global.changed_area_ratio <= 0.08
                    && f2f_grid.changed_blocks_count <= 9
                    && !f2f_grid.changed_block_indices.is_empty()
                    && f2f_grid
                        .changed_block_indices
                        .iter()
                        .all(|&idx| self.hot_block_streaks[idx] >= 3);

                if (f2f_global_changed || f2f_grid_changed) && !only_pip_moving_in_video {
                    self.last_change_ms = Some(now_ms);
                    self.prev_frame = Some(roi_gray);
                    self.prev_frame_full_low_res = Some(full_low_res);
                    self.prev_frame_phash = cur_phash;
                    if let Some(hr) = high_res {
                        let req_id = self.alloc_request_id();
                        if self.ring_buffer.push(req_id, hr.clone(), now_ms) {
                            self.pending_request_id = Some(req_id);
                        } else {
                            self.pending_request_id = None;
                        }
                    }
                } else {
                    self.prev_frame = Some(roi_gray.clone());
                    self.prev_frame_full_low_res = Some(full_low_res.clone());
                    self.prev_frame_phash = cur_phash;
                    if let Some(hr) = high_res {
                        let req_id = self
                            .pending_request_id
                            .unwrap_or_else(|| self.alloc_request_id());
                        if self.ring_buffer.push(req_id, hr.clone(), now_ms) {
                            self.pending_request_id = Some(req_id);
                        } else {
                            self.pending_request_id = None;
                        }
                    }
                    let last_chg = self.last_change_ms.unwrap_or(now_ms);
                    if now_ms.saturating_sub(last_chg) >= self.stability_wait_ms {
                        self.exit_dynamic_video(
                            roi_gray,
                            full_low_res,
                            roi,
                            roi_source,
                            now_ms,
                            high_res,
                            &mut actions,
                        );
                    }
                }
            }
            DetectorState::Idle => {
                // If the ONLY blocks differing from `confirmed_reference` belong to a persistent,
                // small localized corner PiP (<= 12 hot blocks, <= 8% area, non-empty hot ref
                // diffs, and negligible non-hot block MAD), ignore the PiP motion in Idle.
                let non_hot_max_mad = ref_grid
                    .block_mads
                    .iter()
                    .enumerate()
                    .filter(|&(idx, _)| self.hot_block_streaks[idx] < 3)
                    .map(|(_, &m)| m)
                    .fold(0.0_f32, f32::max);
                let only_pip_moved_in_idle = has_confined_pip_profile
                    && !ref_grid.changed_block_indices.is_empty()
                    && ref_global.changed_area_ratio <= 0.08
                    && f2f_global.changed_area_ratio <= 0.08
                    && ref_grid.changed_blocks_count <= 12
                    && non_hot_max_mad <= scaled.grid_block_mad * 0.5
                    && ref_grid
                        .changed_block_indices
                        .iter()
                        .all(|&idx| self.hot_block_streaks[idx] >= 3)
                    && f2f_grid
                        .changed_block_indices
                        .iter()
                        .all(|&idx| self.hot_block_streaks[idx] >= 3);

                if !only_pip_moved_in_idle {
                    if ref_global_changed || f2f_global_changed {
                        self.start_stabilizing(
                            roi_gray.clone(),
                            full_low_res.clone(),
                            roi,
                            roi_source,
                            CaptureReason::AutoSlideChange,
                            false,
                            ref_grid.changed_block_indices,
                            now_ms,
                            true,
                            high_res,
                            &mut actions,
                        );
                    } else if ref_grid_changed || f2f_grid_changed {
                        let trigger_hr_now =
                            self.consecutive_grid_change_frames >= scaled.grid_consecutive_required;
                        self.start_stabilizing(
                            roi_gray.clone(),
                            full_low_res.clone(),
                            roi,
                            roi_source,
                            CaptureReason::AutoLocalDetailChange,
                            true,
                            ref_grid.changed_block_indices,
                            now_ms,
                            trigger_hr_now,
                            high_res,
                            &mut actions,
                        );
                    }
                }
                self.prev_frame = Some(roi_gray);
                self.prev_frame_full_low_res = Some(full_low_res);
                self.prev_frame_phash = cur_phash;
            }
            DetectorState::Stabilizing => {
                // Only accumulate `transition_motion_blocks` for blocks that could belong to a
                // persistent confined PiP; full-slide animation steps / rapid flips reset
                // `transition_motion_blocks` inside `refresh_stabilizing` so a 2-frame slide
                // transition with a corner PiP never permanently locks into `DynamicVideo`.
                let all_f2f_blocks_are_persistent_hot = !f2f_grid.changed_block_indices.is_empty()
                    && f2f_grid
                        .changed_block_indices
                        .iter()
                        .all(|&idx| self.hot_block_streaks[idx] >= 3);
                if all_f2f_blocks_are_persistent_hot
                    && f2f_grid.changed_blocks_count <= 9
                    && f2f_global.changed_area_ratio <= 0.08
                {
                    for &idx in &f2f_grid.changed_block_indices {
                        if idx < GRID_BLOCKS {
                            self.transition_motion_blocks[idx] = true;
                        }
                    }
                }
                let union_motion_blocks =
                    self.transition_motion_blocks.iter().filter(|&&b| b).count();
                let non_pip_ref_changed = ref_grid
                    .changed_block_indices
                    .iter()
                    .filter(|&&idx| !self.transition_motion_blocks[idx])
                    .count();
                // Confined corner PiP/GIF while an underlying static slide transition stabilizes:
                // every moving block must have a persistent hot-block streak (>= 3) so one-off
                // progressive bullet reveals are never misclassified as PiP noise.
                let confined_pip_over_static_slide = (f2f_global_changed || f2f_grid_changed)
                    && all_f2f_blocks_are_persistent_hot
                    && f2f_grid.changed_blocks_count <= 9
                    && union_motion_blocks <= 12
                    && f2f_global.changed_area_ratio <= 0.08
                    && non_pip_ref_changed >= scaled.grid_blocks_min;

                if (f2f_global_changed || f2f_grid_changed) && !confined_pip_over_static_slide {
                    self.last_change_ms = Some(now_ms);
                    let trans_start = self.transition_start_ms.unwrap_or(now_ms);
                    if now_ms.saturating_sub(trans_start)
                        >= self.thresholds.dynamic_video_duration_ms
                    {
                        self.state = DetectorState::DynamicVideo;
                        self.pending_frame = None;
                        self.pending_full_low_res = None;
                        self.stable_since_ms = None;
                        self.high_res_requested_for_pending = false;
                        self.pending_request_id = None;
                        self.transition_motion_blocks = [false; GRID_BLOCKS];
                        self.prev_frame = Some(roi_gray);
                        self.prev_frame_full_low_res = Some(full_low_res);
                        self.prev_frame_phash = cur_phash;
                        actions.push(DetectorAction::StateChanged(CaptureStatus::DynamicVideo));
                        return actions;
                    }

                    // Reference reversion check: tooltip/hover/glitch vanished back to reference.
                    if !ref_global_changed && !ref_grid_changed {
                        self.clear_pending_state();
                        self.state = DetectorState::Idle;
                        self.prev_frame = Some(roi_gray);
                        self.prev_frame_full_low_res = Some(full_low_res);
                        self.prev_frame_phash = cur_phash;
                        return actions;
                    }

                    // Rapid flip or animation step: update pending candidate and restart stability window.
                    let local_only =
                        self.pending_local_only && !ref_global_changed && !f2f_global_changed;
                    let reason = if local_only {
                        CaptureReason::AutoLocalDetailChange
                    } else {
                        CaptureReason::AutoSlideChange
                    };
                    let trigger_hr = !local_only
                        || self.consecutive_grid_change_frames >= scaled.grid_consecutive_required;
                    self.refresh_stabilizing(
                        roi_gray.clone(),
                        full_low_res.clone(),
                        roi,
                        roi_source,
                        reason,
                        local_only,
                        ref_grid.changed_block_indices,
                        now_ms,
                        trigger_hr,
                        high_res,
                        &mut actions,
                    );
                    self.prev_frame = Some(roi_gray);
                    self.prev_frame_full_low_res = Some(full_low_res);
                    self.prev_frame_phash = cur_phash;
                } else {
                    // Frame matches prev_frame (static, or static outside confined corner PiP!).
                    if !ref_global_changed && !ref_grid_changed {
                        self.clear_pending_state();
                        self.state = DetectorState::Idle;
                        self.prev_frame = Some(roi_gray);
                        self.prev_frame_full_low_res = Some(full_low_res);
                        self.prev_frame_phash = cur_phash;
                        return actions;
                    }

                    let roi_shifted = !rois_nearly_equal(roi, self.pending_roi);
                    self.pending_frame = Some(roi_gray.clone());
                    self.pending_full_low_res = Some(full_low_res.clone());
                    self.pending_roi = roi;
                    self.pending_roi_source = roi_source;
                    let mut just_requested_async_hr = false;
                    if roi_shifted {
                        // Invalidate any previously cached high-res frame captured under the old ROI
                        // and request a fresh high-res frame for the updated ROI.
                        self.pending_request_id = None;
                        self.high_res_requested_for_pending = false;
                    }
                    if let Some(hr) = high_res {
                        let req_id = self
                            .pending_request_id
                            .unwrap_or_else(|| self.alloc_request_id());
                        if self.ring_buffer.push(req_id, hr.clone(), now_ms) {
                            self.pending_request_id = Some(req_id);
                        } else {
                            self.pending_request_id = None;
                        }
                    } else if roi_shifted
                        || (self.pending_local_only
                            && !self.high_res_requested_for_pending
                            && self.consecutive_grid_change_frames
                                >= scaled.grid_consecutive_required)
                    {
                        let req_id = self.alloc_request_id();
                        self.pending_request_id = Some(req_id);
                        self.high_res_requested_for_pending = true;
                        just_requested_async_hr = true;
                        actions.push(DetectorAction::RequestHighResCompare {
                            request_id: req_id,
                            roi,
                        });
                    }

                    self.prev_frame = Some(roi_gray);
                    self.prev_frame_full_low_res = Some(full_low_res);
                    self.prev_frame_phash = cur_phash;

                    if !just_requested_async_hr
                        && let Some(since) = self.stable_since_ms
                        && now_ms.saturating_sub(since) >= self.stability_wait_ms
                    {
                        self.finalize_pending_candidate(high_res, now_ms, &mut actions);
                    }
                }
            }
        }

        actions
    }

    /// Monotonic timer tick to advance `Stabilizing` or `DynamicVideo` even when WGC stops
    /// sending frames after a static 1-frame slide flip.
    pub fn tick(&mut self, now_ms: u64, high_res: Option<&RawImageFrame>) -> Vec<DetectorAction> {
        let mut actions = Vec::new();
        // Do not finalize a stabilizing candidate or exit DynamicVideo while consecutive DRM
        // zero-black frames are arriving (before frame 3 triggers `ProtectedBlack`).
        if self.consecutive_zero_black_frames > 0 {
            return actions;
        }

        match self.state {
            DetectorState::Idle | DetectorState::ProtectedBlack => {}
            DetectorState::DynamicVideo => {
                let last_chg = self.last_change_ms.unwrap_or(now_ms);
                if now_ms.saturating_sub(last_chg) >= self.stability_wait_ms {
                    if let Some(prev) = self.prev_frame.clone() {
                        let prev_full = self
                            .prev_frame_full_low_res
                            .clone()
                            .unwrap_or_else(|| prev.clone());
                        let roi = self.last_frame_roi;
                        let roi_source = self.last_frame_roi_source;
                        self.exit_dynamic_video(
                            prev,
                            prev_full,
                            roi,
                            roi_source,
                            now_ms,
                            high_res,
                            &mut actions,
                        );
                    } else {
                        self.state = DetectorState::Idle;
                        actions.push(DetectorAction::StateChanged(CaptureStatus::Capturing));
                    }
                }
            }
            DetectorState::Stabilizing => {
                if let Some(hr) = high_res {
                    let req_id = self
                        .pending_request_id
                        .unwrap_or_else(|| self.alloc_request_id());
                    if self.ring_buffer.push(req_id, hr.clone(), now_ms) {
                        self.pending_request_id = Some(req_id);
                    } else {
                        self.pending_request_id = None;
                    }
                }

                let Some(since) = self.stable_since_ms else {
                    return actions;
                };
                let elapsed = now_ms.saturating_sub(since);
                let has_buffered_hr = self
                    .pending_request_id
                    .is_some_and(|id| self.ring_buffer.get(id).is_some());
                if self.pending_local_only
                    && !self.high_res_requested_for_pending
                    && !has_buffered_hr
                    && high_res.is_none()
                    && elapsed >= self.stability_wait_ms / 2
                {
                    let req_id = self.alloc_request_id();
                    self.pending_request_id = Some(req_id);
                    self.high_res_requested_for_pending = true;
                    actions.push(DetectorAction::RequestHighResCompare {
                        request_id: req_id,
                        roi: self.pending_roi,
                    });
                } else if elapsed >= self.stability_wait_ms {
                    self.finalize_pending_candidate(high_res, now_ms, &mut actions);
                }
            }
        }

        actions
    }

    /// Supplies an asynchronous high-resolution ROI frame in response to `RequestHighResCompare`.
    pub fn provide_high_res(
        &mut self,
        request_id: u64,
        high_res: RawImageFrame,
        now_ms: u64,
    ) -> Vec<DetectorAction> {
        let mut actions = Vec::new();
        let matched_pending = self.pending_request_id == Some(request_id);
        let fits_ring = high_res.is_valid()
            && !high_res.data.is_empty()
            && high_res.data.len() <= self.ring_buffer.max_bytes();

        if fits_ring {
            if !self.ring_buffer.push(request_id, high_res, now_ms) && matched_pending {
                self.pending_request_id = None;
            }
            if self.state == DetectorState::Stabilizing
                && self.pending_request_id == Some(request_id)
                && let Some(since) = self.stable_since_ms
                && now_ms.saturating_sub(since) >= self.stability_wait_ms
            {
                self.finalize_pending_candidate(None, now_ms, &mut actions);
            }
        } else {
            if matched_pending {
                self.pending_request_id = None;
            }
            // Oversized 4K/5K frame exceeded ring buffer cache budget: finalize immediately with
            // the frame directly when stability has already elapsed instead of dropping it.
            if self.state == DetectorState::Stabilizing
                && matched_pending
                && high_res.is_valid()
                && !high_res.data.is_empty()
                && let Some(since) = self.stable_since_ms
                && now_ms.saturating_sub(since) >= self.stability_wait_ms
            {
                self.finalize_pending_candidate(Some(&high_res), now_ms, &mut actions);
            }
        }

        actions
    }

    /// Flushes any currently `Stabilizing` candidate immediately upon user Stop / session switch
    /// so the final slide of a presentation is not discarded if capture ends slightly before
    /// `stability_wait_ms` finishes.
    pub fn flush_pending(
        &mut self,
        now_ms: u64,
        high_res: Option<&RawImageFrame>,
    ) -> Vec<DetectorAction> {
        let mut actions = Vec::new();
        if self.state == DetectorState::Stabilizing && self.pending_frame.is_some() {
            self.finalize_pending_candidate(high_res, now_ms, &mut actions);
        }
        actions
    }

    /// Creates a `SlideCandidate` for manual hotkey / UI capture without waiting on stability.
    pub fn make_manual_candidate(
        &mut self,
        low_res: GrayFrame,
        high_res: Option<RawImageFrame>,
        roi_used: NormalizedRoi,
        roi_source: RoiSource,
        mono_ms: u64,
        reason: CaptureReason,
    ) -> SlideCandidate {
        let blake3_hex = match &high_res {
            Some(hr) => blake3_hex_bytes(&hr.data),
            None => blake3_hex_bytes(&low_res.luma),
        };
        let phash = compute_phash(low_res.as_view());
        let block_luma_means = compute_block_luma_means(low_res.as_view());
        if self.confirmed_reference.is_none() && low_res.is_valid() {
            self.confirmed_reference = Some(low_res.clone());
            self.confirmed_reference_full_low_res =
                (roi_used == NormalizedRoi::full()).then(|| low_res.clone());
            self.confirmed_reference_roi = roi_used;
            self.confirmed_reference_phash = phash;
            self.confirmed_reference_high_res = high_res.clone();
            self.prev_frame = Some(low_res.clone());
            self.prev_frame_full_low_res =
                (roi_used == NormalizedRoi::full()).then(|| low_res.clone());
            self.prev_frame_phash = phash;
            if self.state == DetectorState::Stabilizing {
                self.clear_pending_state();
                self.state = DetectorState::Idle;
            }
        }
        let candidate_id = self.alloc_candidate_id();
        SlideCandidate {
            candidate_id,
            low_res,
            high_res,
            blake3_hex,
            phash,
            block_luma_means,
            roi_used,
            roi_source,
            mono_ms,
            reason,
        }
    }

    #[allow(clippy::too_many_arguments)]
    fn handle_initial_frame(
        &mut self,
        roi_gray: GrayFrame,
        full_low_res: GrayFrame,
        cur_phash: u64,
        roi: NormalizedRoi,
        roi_source: RoiSource,
        now_ms: u64,
        high_res: Option<&RawImageFrame>,
        actions: &mut Vec<DetectorAction>,
    ) {
        let scaled = self.scaled_thresholds();
        if self.state == DetectorState::DynamicVideo {
            let Some(prev) = self.prev_frame.as_ref() else {
                self.state = DetectorState::Idle;
                return;
            };
            let f2f =
                global_diff_metrics(roi_gray.as_view(), prev.as_view(), scaled.pixel_diff_eps);
            let f2f_phash = phash_hamming(cur_phash, self.prev_frame_phash);
            let f2f_ssim = compute_ssim(roi_gray.as_view(), prev.as_view());
            let f2f_grid =
                grid_block_metrics(roi_gray.as_view(), prev.as_view(), scaled.grid_block_mad);
            for idx in 0..GRID_BLOCKS {
                if f2f_grid.block_mads[idx] > scaled.grid_block_mad {
                    self.hot_block_streaks[idx] = self.hot_block_streaks[idx].saturating_add(1);
                } else {
                    self.hot_block_streaks[idx] = self.hot_block_streaks[idx].saturating_sub(1);
                }
            }
            let hot_pip_count = self.hot_block_streaks.iter().filter(|&&s| s >= 3).count();
            let only_pip = hot_pip_count > 0
                && hot_pip_count <= 12
                && f2f.changed_area_ratio <= 0.08
                && f2f_grid.changed_blocks_count <= 9
                && !f2f_grid.changed_block_indices.is_empty()
                && f2f_grid
                    .changed_block_indices
                    .iter()
                    .all(|&idx| self.hot_block_streaks[idx] >= 3);
            let changed = (f2f.mad > scaled.global_mad
                || f2f.changed_area_ratio > scaled.changed_area
                || f2f_phash > scaled.phash_hamming
                || f2f_ssim < scaled.ssim
                || f2f_grid.changed_blocks_count >= scaled.grid_blocks_min)
                && !only_pip;
            if changed {
                self.last_change_ms = Some(now_ms);
                self.prev_frame = Some(roi_gray);
                self.prev_frame_full_low_res = Some(full_low_res);
                self.prev_frame_phash = cur_phash;
            } else {
                self.prev_frame = Some(roi_gray.clone());
                self.prev_frame_full_low_res = Some(full_low_res.clone());
                self.prev_frame_phash = cur_phash;
                let last_chg = self.last_change_ms.unwrap_or(now_ms);
                if now_ms.saturating_sub(last_chg) >= self.stability_wait_ms {
                    self.exit_dynamic_video(
                        roi_gray,
                        full_low_res,
                        roi,
                        roi_source,
                        now_ms,
                        high_res,
                        actions,
                    );
                }
            }
            return;
        }

        if self.state != DetectorState::Stabilizing || self.pending_frame.is_none() {
            self.start_stabilizing(
                roi_gray.clone(),
                full_low_res.clone(),
                roi,
                roi_source,
                CaptureReason::AutoSlideChange,
                false,
                Vec::new(),
                now_ms,
                true,
                high_res,
                actions,
            );
            self.prev_frame = Some(roi_gray);
            self.prev_frame_full_low_res = Some(full_low_res);
            self.prev_frame_phash = cur_phash;
            return;
        }

        // Re-crop `prev_frame` if ROI converged mid-initial-stabilization so ROI shift alone
        // does not look like continuous video motion.
        let roi_shifted = !rois_nearly_equal(roi, self.pending_roi);
        if roi_shifted && let Some(ref prev_full) = self.prev_frame_full_low_res {
            let prev_recropped = prev_full.as_view().crop_roi(roi);
            if prev_recropped.is_valid() {
                self.prev_frame_phash = compute_phash(prev_recropped.as_view());
                self.prev_frame = Some(prev_recropped);
            }
        }

        let prev = self.prev_frame.as_ref().expect("set above");
        let f2f = global_diff_metrics(roi_gray.as_view(), prev.as_view(), scaled.pixel_diff_eps);
        let f2f_phash = phash_hamming(cur_phash, self.prev_frame_phash);
        let f2f_ssim = compute_ssim(roi_gray.as_view(), prev.as_view());
        let f2f_grid =
            grid_block_metrics(roi_gray.as_view(), prev.as_view(), scaled.grid_block_mad);

        for idx in 0..GRID_BLOCKS {
            if f2f_grid.block_mads[idx] > scaled.grid_block_mad {
                self.hot_block_streaks[idx] = self.hot_block_streaks[idx].saturating_add(1);
            } else {
                self.hot_block_streaks[idx] = self.hot_block_streaks[idx].saturating_sub(1);
            }
        }
        let all_f2f_hot = !f2f_grid.changed_block_indices.is_empty()
            && f2f_grid
                .changed_block_indices
                .iter()
                .all(|&idx| self.hot_block_streaks[idx] >= 3);
        if all_f2f_hot && f2f_grid.changed_blocks_count <= 9 && f2f.changed_area_ratio <= 0.08 {
            for &idx in &f2f_grid.changed_block_indices {
                if idx < GRID_BLOCKS {
                    self.transition_motion_blocks[idx] = true;
                }
            }
        }
        let union_motion = self.transition_motion_blocks.iter().filter(|&&b| b).count();
        let confined_pip_initial = all_f2f_hot
            && f2f_grid.changed_blocks_count <= 9
            && union_motion <= 12
            && f2f.changed_area_ratio <= 0.08;

        let changed = (f2f.mad > scaled.global_mad
            || f2f.changed_area_ratio > scaled.changed_area
            || f2f_phash > scaled.phash_hamming
            || f2f_ssim < scaled.ssim)
            && !confined_pip_initial;

        if changed {
            self.last_change_ms = Some(now_ms);
            let trans_start = self.transition_start_ms.unwrap_or(now_ms);
            if now_ms.saturating_sub(trans_start) >= self.thresholds.dynamic_video_duration_ms {
                self.state = DetectorState::DynamicVideo;
                self.pending_frame = None;
                self.pending_full_low_res = None;
                self.stable_since_ms = None;
                self.high_res_requested_for_pending = false;
                self.pending_request_id = None;
                self.transition_motion_blocks = [false; GRID_BLOCKS];
                self.prev_frame = Some(roi_gray);
                self.prev_frame_full_low_res = Some(full_low_res);
                self.prev_frame_phash = cur_phash;
                actions.push(DetectorAction::StateChanged(CaptureStatus::DynamicVideo));
                return;
            }
            self.refresh_stabilizing(
                roi_gray.clone(),
                full_low_res.clone(),
                roi,
                roi_source,
                CaptureReason::AutoSlideChange,
                false,
                Vec::new(),
                now_ms,
                true,
                high_res,
                actions,
            );
            self.prev_frame = Some(roi_gray);
            self.prev_frame_full_low_res = Some(full_low_res);
            self.prev_frame_phash = cur_phash;
        } else {
            self.pending_frame = Some(roi_gray.clone());
            self.pending_full_low_res = Some(full_low_res.clone());
            self.pending_roi = roi;
            self.pending_roi_source = roi_source;
            let mut just_requested_async_hr = false;
            if roi_shifted {
                self.pending_request_id = None;
                self.high_res_requested_for_pending = false;
            }
            if let Some(hr) = high_res {
                let req_id = self
                    .pending_request_id
                    .unwrap_or_else(|| self.alloc_request_id());
                if self.ring_buffer.push(req_id, hr.clone(), now_ms) {
                    self.pending_request_id = Some(req_id);
                } else {
                    self.pending_request_id = None;
                }
            } else if roi_shifted {
                let req_id = self.alloc_request_id();
                self.pending_request_id = Some(req_id);
                self.high_res_requested_for_pending = true;
                just_requested_async_hr = true;
                actions.push(DetectorAction::RequestHighResCompare {
                    request_id: req_id,
                    roi,
                });
            }
            self.prev_frame = Some(roi_gray);
            self.prev_frame_full_low_res = Some(full_low_res);
            self.prev_frame_phash = cur_phash;
            if !just_requested_async_hr
                && let Some(since) = self.stable_since_ms
                && now_ms.saturating_sub(since) >= self.stability_wait_ms
            {
                self.finalize_pending_candidate(high_res, now_ms, actions);
            }
        }
    }

    #[allow(clippy::too_many_arguments)]
    fn start_stabilizing(
        &mut self,
        roi_gray: GrayFrame,
        full_low_res: GrayFrame,
        roi: NormalizedRoi,
        roi_source: RoiSource,
        reason: CaptureReason,
        local_only: bool,
        changed_blocks: Vec<usize>,
        now_ms: u64,
        request_high_res: bool,
        high_res: Option<&RawImageFrame>,
        actions: &mut Vec<DetectorAction>,
    ) {
        self.state = DetectorState::Stabilizing;
        self.transition_start_ms = Some(now_ms);
        self.last_change_ms = Some(now_ms);
        self.stable_since_ms = Some(now_ms);
        self.pending_frame = Some(roi_gray);
        self.pending_full_low_res = Some(full_low_res);
        self.pending_roi = roi;
        self.pending_roi_source = roi_source;
        self.pending_reason = reason;
        self.pending_local_only = local_only;
        self.pending_changed_blocks = changed_blocks;
        self.transition_motion_blocks = [false; GRID_BLOCKS];
        self.high_res_requested_for_pending = false;
        self.pending_request_id = None;

        if let Some(hr) = high_res {
            let req_id = self.alloc_request_id();
            self.high_res_requested_for_pending = true;
            if self.ring_buffer.push(req_id, hr.clone(), now_ms) {
                self.pending_request_id = Some(req_id);
            }
        } else if request_high_res {
            let req_id = self.alloc_request_id();
            self.pending_request_id = Some(req_id);
            self.high_res_requested_for_pending = true;
            actions.push(DetectorAction::RequestHighResCompare {
                request_id: req_id,
                roi,
            });
        }
    }

    #[allow(clippy::too_many_arguments)]
    fn refresh_stabilizing(
        &mut self,
        roi_gray: GrayFrame,
        full_low_res: GrayFrame,
        roi: NormalizedRoi,
        roi_source: RoiSource,
        reason: CaptureReason,
        local_only: bool,
        changed_blocks: Vec<usize>,
        now_ms: u64,
        request_high_res: bool,
        high_res: Option<&RawImageFrame>,
        actions: &mut Vec<DetectorAction>,
    ) {
        self.state = DetectorState::Stabilizing;
        self.stable_since_ms = Some(now_ms);
        self.pending_frame = Some(roi_gray);
        self.pending_full_low_res = Some(full_low_res);
        self.pending_roi = roi;
        self.pending_roi_source = roi_source;
        self.pending_reason = reason;
        self.pending_local_only = local_only;
        self.pending_changed_blocks = changed_blocks;
        // Reset per-window motion union on a genuine slide transition / rapid flip so blocks from
        // the slide change itself do not poison subsequent confined-PiP tolerance.
        self.transition_motion_blocks = [false; GRID_BLOCKS];

        if let Some(hr) = high_res {
            let req_id = self.alloc_request_id();
            self.high_res_requested_for_pending = true;
            if self.ring_buffer.push(req_id, hr.clone(), now_ms) {
                self.pending_request_id = Some(req_id);
            } else {
                self.pending_request_id = None;
            }
        } else if request_high_res {
            let req_id = self.alloc_request_id();
            self.pending_request_id = Some(req_id);
            self.high_res_requested_for_pending = true;
            actions.push(DetectorAction::RequestHighResCompare {
                request_id: req_id,
                roi,
            });
        } else {
            self.pending_request_id = None;
            self.high_res_requested_for_pending = false;
        }
    }

    #[allow(clippy::too_many_arguments)]
    fn exit_dynamic_video(
        &mut self,
        final_gray: GrayFrame,
        final_full_low_res: GrayFrame,
        roi: NormalizedRoi,
        roi_source: RoiSource,
        now_ms: u64,
        high_res: Option<&RawImageFrame>,
        actions: &mut Vec<DetectorAction>,
    ) {
        actions.push(DetectorAction::StateChanged(CaptureStatus::Capturing));
        self.pending_frame = Some(final_gray);
        self.pending_full_low_res = Some(final_full_low_res);
        self.pending_roi = roi;
        self.pending_roi_source = roi_source;
        self.pending_reason = CaptureReason::AutoSlideChange;
        self.pending_local_only = false;
        self.pending_changed_blocks.clear();
        self.finalize_pending_candidate(high_res, now_ms, actions);
    }

    fn clear_pending_state(&mut self) {
        self.pending_frame = None;
        self.pending_full_low_res = None;
        self.pending_changed_blocks.clear();
        self.transition_motion_blocks = [false; GRID_BLOCKS];
        self.stable_since_ms = None;
        self.transition_start_ms = None;
        self.last_change_ms = None;
        self.consecutive_grid_change_frames = 0;
        self.high_res_requested_for_pending = false;
        self.pending_request_id = None;
    }

    fn finalize_pending_candidate(
        &mut self,
        high_res: Option<&RawImageFrame>,
        now_ms: u64,
        actions: &mut Vec<DetectorAction>,
    ) {
        let Some(pending_gray) = self.pending_frame.take() else {
            self.clear_pending_state();
            self.state = DetectorState::Idle;
            return;
        };

        let cand_high_res = high_res.cloned().or_else(|| {
            self.pending_request_id
                .and_then(|id| self.ring_buffer.take(id))
        });

        let scaled = self.scaled_thresholds();
        let pending_phash = compute_phash(pending_gray.as_view());

        // Reference reversion & high-res local verification guard.
        if let Some(ref ref_gray) = self.confirmed_reference {
            let global_diff = global_diff_metrics(
                pending_gray.as_view(),
                ref_gray.as_view(),
                scaled.pixel_diff_eps,
            );
            let phash_dist = phash_hamming(pending_phash, self.confirmed_reference_phash);
            let ssim = compute_ssim(pending_gray.as_view(), ref_gray.as_view());
            let grid_diff = grid_block_metrics(
                pending_gray.as_view(),
                ref_gray.as_view(),
                scaled.grid_block_mad,
            );

            let global_changed = global_diff.mad > scaled.global_mad
                || global_diff.changed_area_ratio > scaled.changed_area
                || phash_dist > scaled.phash_hamming
                || ssim < scaled.ssim;
            let grid_changed = grid_diff.changed_blocks_count >= scaled.grid_blocks_min;

            if !global_changed && !grid_changed {
                self.clear_pending_state();
                self.state = DetectorState::Idle;
                return;
            }

            if !global_changed && grid_changed {
                let verification = match (&cand_high_res, &self.confirmed_reference_high_res) {
                    (Some(cur_hr), Some(ref_hr))
                        if cur_hr.is_valid()
                            && ref_hr.is_valid()
                            && cur_hr.width > 0
                            && cur_hr.height > 0
                            && ref_hr.width > 0
                            && ref_hr.height > 0 =>
                    {
                        verify_high_res_detail(
                            cur_hr,
                            ref_hr,
                            &grid_diff.changed_block_indices,
                            scaled.high_res_detail,
                            scaled.pixel_diff_eps,
                            scaled.cursor_ignore_radius_px,
                        )
                    }
                    _ => verify_gray_detail(
                        pending_gray.as_view(),
                        ref_gray.as_view(),
                        &grid_diff.changed_block_indices,
                        scaled.high_res_detail,
                        scaled.pixel_diff_eps,
                        scaled.cursor_ignore_radius_px,
                    ),
                };

                if !verification.has_substantive_change {
                    self.clear_pending_state();
                    self.state = DetectorState::Idle;
                    return;
                }
            }
        }

        let blake3_hex = match &cand_high_res {
            Some(hr) => blake3_hex_bytes(&hr.data),
            None => blake3_hex_bytes(&pending_gray.luma),
        };
        let block_luma_means = compute_block_luma_means(pending_gray.as_view());
        let candidate_id = self.alloc_candidate_id();

        // Transfer ownership of the old reference. Cloning a previous 4K BGRA
        // frame here would copy another 32 MiB just before replacing it.
        let prev_snapshot = ConfirmedReferenceSnapshot {
            confirmed_reference: self.confirmed_reference.take(),
            confirmed_reference_full_low_res: self.confirmed_reference_full_low_res.take(),
            confirmed_reference_roi: self.confirmed_reference_roi,
            confirmed_reference_phash: self.confirmed_reference_phash,
            confirmed_reference_high_res: self.confirmed_reference_high_res.take(),
        };
        self.last_committed_snapshot = Some((candidate_id, prev_snapshot));

        let candidate = SlideCandidate {
            candidate_id,
            low_res: pending_gray.clone(),
            high_res: cand_high_res.clone(),
            blake3_hex,
            phash: pending_phash,
            block_luma_means,
            roi_used: self.pending_roi,
            roi_source: self.pending_roi_source,
            // Bind audio markers to the frame, not the later stability timer or stop command.
            mono_ms: self.stable_since_ms.unwrap_or(now_ms).min(now_ms),
            reason: self.pending_reason,
        };

        let pending_full = self.pending_full_low_res.take();

        self.confirmed_reference = Some(pending_gray.clone());
        self.confirmed_reference_full_low_res = pending_full.clone();
        self.confirmed_reference_roi = self.pending_roi;
        self.confirmed_reference_phash = pending_phash;
        self.confirmed_reference_high_res = cand_high_res;
        self.prev_frame = Some(pending_gray);
        if pending_full.is_some() {
            self.prev_frame_full_low_res = pending_full;
        }
        self.prev_frame_phash = pending_phash;
        self.clear_pending_state();
        self.state = DetectorState::Idle;

        actions.push(DetectorAction::CandidateReady(candidate));
    }
}

fn rois_nearly_equal(a: NormalizedRoi, b: NormalizedRoi) -> bool {
    (a.x - b.x).abs() <= 1e-4
        && (a.y - b.y).abs() <= 1e-4
        && (a.width - b.width).abs() <= 1e-4
        && (a.height - b.height).abs() <= 1e-4
}
