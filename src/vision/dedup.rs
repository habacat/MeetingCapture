use crate::config::types::VisionThresholds;
use crate::vision::metrics::{
    compute_ssim, grid_block_metrics, phash_hamming, verify_gray_detail, verify_high_res_detail,
};
use crate::vision::types::{DedupDecision, DedupLevel, GrayFrame, SlideFingerprintInput};
use std::collections::HashMap;

const HISTORY_DETAIL_MAX_SIDE: u32 = 640;

#[derive(Debug, Clone)]
struct StoredSlide {
    fp: SlideFingerprintInput,
    /// Immutable ~640x360 grayscale detail digest extracted before `fp.high_res` is evicted,
    /// preserving single-digit/character sensitivity across non-consecutive Level-3 history scans
    /// without retaining multi-megabyte full-resolution BGRA frames.
    detail_gray: GrayFrame,
}

impl StoredSlide {
    fn from_fingerprint(fp: SlideFingerprintInput) -> Self {
        let detail_gray = fp
            .high_res
            .as_ref()
            .and_then(|hr| GrayFrame::from_raw_downscaled(hr, HISTORY_DETAIL_MAX_SIDE))
            .unwrap_or_else(|| fp.low_res.clone());
        Self { fp, detail_gray }
    }
}

/// 3-tier slide deduplicator strictly distinguishing consecutive slides (`active_slide_id`)
/// from session-wide non-consecutive reappearance history.
#[derive(Debug, Clone)]
pub struct Deduplicator {
    next_slide_id: u64,
    active_slide_id: Option<u64>,
    order: Vec<u64>,
    slides: HashMap<u64, StoredSlide>,
}

impl Default for Deduplicator {
    fn default() -> Self {
        Self::new()
    }
}

impl Deduplicator {
    pub fn new() -> Self {
        Self {
            next_slide_id: 1,
            active_slide_id: None,
            order: Vec::new(),
            slides: HashMap::new(),
        }
    }

    pub fn active_slide_id(&self) -> Option<u64> {
        self.active_slide_id
    }

    pub fn len(&self) -> usize {
        self.slides.len()
    }

    pub fn is_empty(&self) -> bool {
        self.slides.is_empty()
    }

    /// Returns the number of slides currently retaining a `high_res` buffer (invariant: `<= 1`).
    pub fn retained_high_res_count(&self) -> usize {
        self.slides
            .values()
            .filter(|entry| entry.fp.high_res.is_some())
            .count()
    }

    /// Returns total bytes retained by `high_res` pixel buffers across all slides.
    pub fn retained_high_res_bytes(&self) -> usize {
        self.slides
            .values()
            .filter_map(|entry| entry.fp.high_res.as_ref())
            .map(|hr| hr.data.len())
            .sum()
    }

    pub fn clear(&mut self) {
        self.next_slide_id = 1;
        self.active_slide_id = None;
        self.order.clear();
        self.slides.clear();
    }

    /// Clears `high_res` on any previously active slide so at most `active_slide_id` retains
    /// a full-resolution frame buffer.
    fn clear_non_active_high_res(&mut self, next_active_id: u64) {
        if let Some(prev_id) = self.active_slide_id
            && prev_id != next_active_id
            && let Some(prev_entry) = self.slides.get_mut(&prev_id)
        {
            prev_entry.fp.high_res = None;
        }
    }

    /// Registers an already-persisted slide (e.g., on session recovery) and sets it as active.
    pub fn register_existing(&mut self, slide_id: u64, fingerprint: SlideFingerprintInput) {
        self.clear_non_active_high_res(slide_id);
        if !self.slides.contains_key(&slide_id) {
            self.order.push(slide_id);
        }
        self.slides
            .insert(slide_id, StoredSlide::from_fingerprint(fingerprint));
        self.active_slide_id = Some(slide_id);
        if slide_id >= self.next_slide_id {
            self.next_slide_id = slide_id + 1;
        }
    }

    /// Removes deleted slides from history; if the active slide was deleted, falls back to the
    /// latest remaining slide (or `None` if empty).
    pub fn remove_slides(&mut self, slide_ids: &[u64]) {
        if slide_ids.is_empty() {
            return;
        }
        for id in slide_ids {
            self.slides.remove(id);
        }
        self.order.retain(|id| !slide_ids.contains(id));

        if let Some(active_id) = self.active_slide_id
            && slide_ids.contains(&active_id)
        {
            self.active_slide_id = self.order.last().copied();
        }
    }

    /// Evaluates a candidate against the 3-tier deduplication pipeline and updates internal state.
    pub fn check_and_register(
        &mut self,
        candidate: &SlideFingerprintInput,
        thresholds: &VisionThresholds,
        dedup_enabled: bool,
        manual_bypass: bool,
        is_manual: bool,
    ) -> DedupDecision {
        if !dedup_enabled || (is_manual && manual_bypass) {
            let slide_id = self.insert_new(candidate.clone());
            return DedupDecision::AcceptNew { slide_id };
        }

        let mut cand_detail_cache: Option<GrayFrame> = None;
        let get_cand_detail = |cache: &mut Option<GrayFrame>| -> GrayFrame {
            if let Some(d) = cache {
                return d.clone();
            }
            let built = candidate
                .high_res
                .as_ref()
                .and_then(|hr| GrayFrame::from_raw_downscaled(hr, HISTORY_DETAIL_MAX_SIDE))
                .unwrap_or_else(|| candidate.low_res.clone());
            *cache = Some(built.clone());
            built
        };

        // Level 1 & Level 2: compare ONLY against the current active/previous slide.
        if let Some(active_id) = self.active_slide_id
            && let Some(active_entry) = self.slides.get(&active_id)
        {
            if !candidate.blake3_hex.is_empty()
                && active_entry.fp.blake3_hex == candidate.blake3_hex
            {
                return DedupDecision::SkipDuplicate {
                    matched_slide_id: active_id,
                    level: DedupLevel::ExactHash,
                };
            }

            let cand_detail = if active_entry.fp.high_res.is_none() || candidate.high_res.is_none()
            {
                Some(get_cand_detail(&mut cand_detail_cache))
            } else {
                None
            };
            if is_visually_equivalent(active_entry, candidate, cand_detail.as_ref(), thresholds) {
                return DedupDecision::SkipDuplicate {
                    matched_slide_id: active_id,
                    level: DedupLevel::SimilarKeepDetail,
                };
            }
        }

        // Level 3: scan earlier non-consecutive history slides (most recent first).
        let mut matched_hist: Option<(u64, bool)> = None;
        for &hist_id in self.order.iter().rev() {
            if Some(hist_id) == self.active_slide_id {
                continue;
            }
            let Some(hist_entry) = self.slides.get(&hist_id) else {
                continue;
            };
            let exact_match = !candidate.blake3_hex.is_empty()
                && hist_entry.fp.blake3_hex == candidate.blake3_hex;
            if exact_match {
                matched_hist = Some((hist_id, true));
                break;
            }
            let cand_detail = get_cand_detail(&mut cand_detail_cache);
            if is_visually_equivalent(hist_entry, candidate, Some(&cand_detail), thresholds) {
                matched_hist = Some((hist_id, false));
                break;
            }
        }

        if let Some((hist_id, exact_match)) = matched_hist {
            self.clear_non_active_high_res(hist_id);
            if exact_match && let Some(hist_entry) = self.slides.get_mut(&hist_id) {
                // Only attach `candidate.high_res` on an exact hash match so non-exact
                // reappearances never introduce cumulative Level-2 high-res drift relative to
                // the immutable original `detail_gray`.
                hist_entry.fp.high_res = candidate.high_res.clone();
            }
            self.active_slide_id = Some(hist_id);
            return DedupDecision::RecordReappearance {
                matched_slide_id: hist_id,
            };
        }

        let slide_id = self.insert_new(candidate.clone());
        DedupDecision::AcceptNew { slide_id }
    }

    fn insert_new(&mut self, fingerprint: SlideFingerprintInput) -> u64 {
        let slide_id = self.next_slide_id;
        self.next_slide_id += 1;
        self.clear_non_active_high_res(slide_id);
        self.order.push(slide_id);
        self.slides
            .insert(slide_id, StoredSlide::from_fingerprint(fingerprint));
        self.active_slide_id = Some(slide_id);
        slide_id
    }
}

fn is_visually_equivalent(
    a_entry: &StoredSlide,
    b: &SlideFingerprintInput,
    b_detail: Option<&GrayFrame>,
    thresholds: &VisionThresholds,
) -> bool {
    let a = &a_entry.fp;
    if phash_hamming(a.phash, b.phash) > thresholds.phash_hamming_threshold {
        return false;
    }

    let ssim = compute_ssim(a.low_res.as_view(), b.low_res.as_view());
    if ssim < thresholds.ssim_threshold {
        return false;
    }

    let max_mean_delta = a
        .block_luma_means
        .iter()
        .zip(&b.block_luma_means)
        .map(|(ma, mb)| (ma - mb).abs())
        .fold(0.0_f32, f32::max);
    if max_mean_delta > thresholds.grid_block_mad_threshold {
        return false;
    }

    let grid = grid_block_metrics(
        a.low_res.as_view(),
        b.low_res.as_view(),
        thresholds.grid_block_mad_threshold,
    );
    if grid.max_block_mad > thresholds.grid_block_mad_threshold {
        return false;
    }

    // Check high-res (or immutable 640p detail digest) local detail across all 144 blocks so
    // single-digit, table cell, or text changes are never collapsed into duplicates or reappearances.
    let detail_verification = match (&a.high_res, &b.high_res) {
        (Some(hr_a), Some(hr_b))
            if hr_a.is_valid()
                && hr_b.is_valid()
                && hr_a.width > 0
                && hr_a.height > 0
                && hr_b.width > 0
                && hr_b.height > 0 =>
        {
            verify_high_res_detail(
                hr_a,
                hr_b,
                &[],
                thresholds.high_res_detail_threshold,
                thresholds.pixel_diff_eps,
                thresholds.cursor_ignore_radius_px,
            )
        }
        _ => {
            let b_view = b_detail
                .map(GrayFrame::as_view)
                .unwrap_or_else(|| b.low_res.as_view());
            verify_gray_detail(
                a_entry.detail_gray.as_view(),
                b_view,
                &[],
                thresholds.high_res_detail_threshold,
                thresholds.pixel_diff_eps,
                thresholds.cursor_ignore_radius_px,
            )
        }
    };

    !detail_verification.has_substantive_change
}
