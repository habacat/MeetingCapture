use crate::config::types::{
    CaptureMode, NormalizedRoi, PixelSize, RegionProposal, RoiSource, VisionThresholds,
};
use crate::vision::types::{GrayImageView, RegionDecision};

#[derive(Debug, Clone)]
pub struct RegionDetector {
    roi_stability_frames: usize,
    committed: Option<RegionDecision>,
    pending_roi: Option<NormalizedRoi>,
    pending_source: Option<RoiSource>,
    pending_confidence: f32,
    pending_count: usize,
    last_frame_size: Option<PixelSize>,
}

impl Default for RegionDetector {
    fn default() -> Self {
        Self::new(VisionThresholds::default().roi_stability_frames)
    }
}

impl RegionDetector {
    pub fn new(roi_stability_frames: usize) -> Self {
        Self {
            roi_stability_frames: roi_stability_frames.clamp(1, 30),
            committed: None,
            pending_roi: None,
            pending_source: None,
            pending_confidence: 0.0,
            pending_count: 0,
            last_frame_size: None,
        }
    }

    pub fn with_thresholds(thresholds: &VisionThresholds) -> Self {
        Self::new(thresholds.roi_stability_frames)
    }

    pub fn set_roi_stability_frames(&mut self, frames: usize) {
        self.roi_stability_frames = frames.clamp(1, 30);
    }

    pub fn reset(&mut self) {
        self.committed = None;
        self.pending_roi = None;
        self.pending_source = None;
        self.pending_confidence = 0.0;
        self.pending_count = 0;
        self.last_frame_size = None;
    }

    /// Detects the active slide ROI using the 3-tier strategy:
    /// - `CaptureMode::FullPage` -> `NormalizedRoi::full()` + `FullFrameFallback`
    /// - `manual_roi: Some(roi)` -> `roi` + `Manual`
    /// - Tier 1 (`adapter_hint`) + Tier 2 (letterbox/pillarbox trim, Sobel divider projection,
    ///   aspect-ratio reference weighting, and multi-frame temporal smoothing).
    pub fn detect_region(
        &mut self,
        low_res_luma: &GrayImageView<'_>,
        frame_size: PixelSize,
        mode: CaptureMode,
        adapter_hint: Option<RegionProposal>,
        manual_roi: Option<NormalizedRoi>,
    ) -> RegionDecision {
        if mode == CaptureMode::FullPage {
            return RegionDecision {
                roi: NormalizedRoi::full(),
                source: RoiSource::FullFrameFallback,
                confidence: 1.0,
            };
        }

        if let Some(manual) = manual_roi {
            return RegionDecision {
                roi: NormalizedRoi::new_clamped(manual.x, manual.y, manual.width, manual.height),
                source: RoiSource::Manual,
                confidence: 1.0,
            };
        }

        if self
            .last_frame_size
            .is_some_and(|prev| prev != frame_size && frame_size.width > 0 && frame_size.height > 0)
        {
            // Immediate ROI recalibration when the target window changes dimensions/DPI.
            self.committed = None;
            self.pending_roi = None;
            self.pending_source = None;
            self.pending_confidence = 0.0;
            self.pending_count = 0;
        }
        if frame_size.width > 0 && frame_size.height > 0 {
            self.last_frame_size = Some(frame_size);
        }

        let proposal = self.analyze_tiers(low_res_luma, frame_size, adapter_hint);
        self.apply_temporal_smoothing(proposal)
    }

    fn analyze_tiers(
        &self,
        view: &GrayImageView<'_>,
        frame_size: PixelSize,
        adapter_hint: Option<RegionProposal>,
    ) -> RegionDecision {
        if !view.is_valid() || view.width < 16 || view.height < 16 {
            if let Some(hint) = adapter_hint {
                return RegionDecision {
                    roi: NormalizedRoi::new_clamped(
                        hint.roi.x,
                        hint.roi.y,
                        hint.roi.width,
                        hint.roi.height,
                    ),
                    source: RoiSource::AppLayoutRule,
                    confidence: hint.confidence.clamp(0.0, 1.0),
                };
            }
            return RegionDecision {
                roi: NormalizedRoi::full(),
                source: RoiSource::FullFrameFallback,
                confidence: 0.5,
            };
        }

        let w = view.width as usize;
        let h = view.height as usize;

        let (mut x0, mut y0, mut x1, mut y1, base_source, mut confidence, right_hint) =
            if let Some(ref hint) = adapter_hint {
                let hr = NormalizedRoi::new_clamped(
                    hint.roi.x,
                    hint.roi.y,
                    hint.roi.width,
                    hint.roi.height,
                );
                let rect = hr.to_pixel_rect(view.width, view.height);
                let hx0 = rect.x as usize;
                let hx1 = (rect.x + rect.width) as usize;
                let hy0 = rect.y as usize;
                let hy1 = (rect.y + rect.height) as usize;
                // Visually verify adapter-suggested top/bottom toolbar trims before cropping so
                // auto-hidden meeting bars or non-conference main windows (IM/chat/docs) are never
                // clipped at the top or bottom.
                let eff_y0 = if hy0 > 0 && confirm_adapter_top_bar(view, hx0, hx1, hy0) {
                    hy0
                } else {
                    0
                };
                let eff_y1 = if hy1 < h && confirm_adapter_bottom_bar(view, hx0, hx1, hy1) {
                    hy1
                } else {
                    h
                };
                (
                    hx0,
                    eff_y0,
                    hx1,
                    eff_y1,
                    RoiSource::AppLayoutRule,
                    hint.confidence.clamp(0.0, 1.0),
                    hint.has_right_sidebar_hint,
                )
            } else {
                (0, 0, w, h, RoiSource::FullFrameFallback, 0.5, false)
            };

        let mut feature_refined = false;

        // 1. Sobel / gradient projection UI bar & divider detection.
        if adapter_hint.is_none() {
            if let Some(top_bar_y) = detect_horizontal_bar_top(view, x0, x1, y0, y1)
                && top_bar_y > y0
                && (y1 - top_bar_y) * 2 >= h
            {
                y0 = top_bar_y;
                feature_refined = true;
            }
            if let Some(bot_bar_y) = detect_horizontal_bar_bottom(view, x0, x1, y0, y1)
                && bot_bar_y < y1
                && (bot_bar_y - y0) * 2 >= h
            {
                y1 = bot_bar_y;
                feature_refined = true;
            }
        }

        // Right-side participant strip detection (strongly weighted when has_right_sidebar_hint is true).
        if let Some(right_div_x) = detect_right_sidebar_divider(view, x0, y0, y1, w, right_hint)
            && right_div_x > x0 + w / 2
            && right_div_x < x1
        {
            x1 = right_div_x;
            feature_refined = true;
        }

        // 2. Dark / uniform letterbox & pillarbox trim (never trimming rows/cols with text or watermarks).
        let (tx0, ty0, tx1, ty1, trimmed) = trim_letterbox_pillarbox(view, x0, y0, x1, y1);
        if trimmed {
            x0 = tx0;
            y0 = ty0;
            x1 = tx1;
            y1 = ty1;
            feature_refined = true;
        }

        // 3. Aspect-ratio reference weighting (16:9, 16:10, 4:3) without blindly forcing fixed crop.
        let frame_w = frame_size.width.max(1) as f32;
        let frame_h = frame_size.height.max(1) as f32;
        let norm_x = x0 as f32 / w as f32;
        let norm_y = y0 as f32 / h as f32;
        let norm_w = ((x1 - x0) as f32 / w as f32).max(0.05);
        let norm_h = ((y1 - y0) as f32 / h as f32).max(0.05);

        let pixel_ar = (norm_w * frame_w) / (norm_h * frame_h).max(1.0);
        let ar_score = aspect_ratio_reference_score(pixel_ar);
        if feature_refined {
            confidence = (0.65 + 0.30 * ar_score).clamp(0.0, 1.0);
        } else {
            confidence = (confidence + 0.15 * ar_score).clamp(0.0, 1.0);
        }

        let roi = NormalizedRoi::new_clamped(norm_x, norm_y, norm_w, norm_h);
        let source = if adapter_hint.is_some() {
            RoiSource::AppLayoutRule
        } else if feature_refined
            && (roi.x > 0.01
                || roi.y > 0.01
                || roi.x + roi.width < 0.99
                || roi.y + roi.height < 0.99)
        {
            RoiSource::ImageFeatureAuto
        } else {
            base_source
        };

        RegionDecision {
            roi,
            source,
            confidence,
        }
    }

    fn apply_temporal_smoothing(&mut self, raw: RegionDecision) -> RegionDecision {
        let Some(ref committed) = self.committed else {
            self.committed = Some(raw.clone());
            return raw;
        };

        if rois_close(committed.roi, raw.roi, 0.02) {
            self.pending_roi = None;
            self.pending_source = None;
            self.pending_confidence = 0.0;
            self.pending_count = 0;
            return committed.clone();
        }

        if let Some(pending) = self.pending_roi
            && rois_close(pending, raw.roi, 0.025)
        {
            self.pending_count += 1;
            let n = self.pending_count as f32;
            let smoothed = NormalizedRoi::new_clamped(
                (pending.x * (n - 1.0) + raw.roi.x) / n,
                (pending.y * (n - 1.0) + raw.roi.y) / n,
                (pending.width * (n - 1.0) + raw.roi.width) / n,
                (pending.height * (n - 1.0) + raw.roi.height) / n,
            );
            self.pending_roi = Some(smoothed);
            self.pending_source = Some(raw.source);
            self.pending_confidence = raw.confidence;
        } else {
            self.pending_roi = Some(raw.roi);
            self.pending_source = Some(raw.source);
            self.pending_confidence = raw.confidence;
            self.pending_count = 1;
        }

        if self.pending_count >= self.roi_stability_frames {
            let next = RegionDecision {
                roi: self.pending_roi.unwrap_or(raw.roi),
                source: self.pending_source.unwrap_or(raw.source),
                confidence: self.pending_confidence,
            };
            self.committed = Some(next.clone());
            self.pending_roi = None;
            self.pending_source = None;
            self.pending_confidence = 0.0;
            self.pending_count = 0;
            next
        } else {
            committed.clone()
        }
    }
}

fn rois_close(a: NormalizedRoi, b: NormalizedRoi, tol: f32) -> bool {
    (a.x - b.x).abs() <= tol
        && (a.y - b.y).abs() <= tol
        && (a.width - b.width).abs() <= tol
        && (a.height - b.height).abs() <= tol
}

fn aspect_ratio_reference_score(ar: f32) -> f32 {
    const TARGETS: [f32; 3] = [16.0 / 9.0, 16.0 / 10.0, 4.0 / 3.0];
    let mut best_rel_err = f32::MAX;
    for t in TARGETS {
        let err = (ar - t).abs() / t;
        if err < best_rel_err {
            best_rel_err = err;
        }
    }
    (1.0 - (best_rel_err / 0.15)).clamp(0.0, 1.0)
}

#[derive(Clone, Copy)]
struct LineStats {
    mean: f32,
    stddev: f32,
    range: u8,
}

fn row_stats(view: &GrayImageView<'_>, y: usize, x0: usize, x1: usize) -> LineStats {
    let w = view.width as usize;
    let slice = &view.luma[y * w + x0..y * w + x1];
    line_stats(slice)
}

fn col_stats(view: &GrayImageView<'_>, x: usize, y0: usize, y1: usize) -> LineStats {
    let w = view.width as usize;
    let count = (y1 - y0).max(1);
    let mut sum: u64 = 0;
    let mut sum_sq: u64 = 0;
    let mut min_v = 255_u8;
    let mut max_v = 0_u8;
    for y in y0..y1 {
        let v = view.luma[y * w + x];
        sum += v as u64;
        sum_sq += (v as u64) * (v as u64);
        min_v = min_v.min(v);
        max_v = max_v.max(v);
    }
    let mean = sum as f64 / count as f64;
    let var = (sum_sq as f64 / count as f64 - mean * mean).max(0.0);
    LineStats {
        mean: mean as f32,
        stddev: var.sqrt() as f32,
        range: max_v.saturating_sub(min_v),
    }
}

fn line_stats(slice: &[u8]) -> LineStats {
    if slice.is_empty() {
        return LineStats {
            mean: 0.0,
            stddev: 0.0,
            range: 0,
        };
    }
    let mut sum: u64 = 0;
    let mut sum_sq: u64 = 0;
    let mut min_v = 255_u8;
    let mut max_v = 0_u8;
    for &v in slice {
        sum += v as u64;
        sum_sq += (v as u64) * (v as u64);
        min_v = min_v.min(v);
        max_v = max_v.max(v);
    }
    let n = slice.len() as f64;
    let mean = sum as f64 / n;
    let var = (sum_sq as f64 / n - mean * mean).max(0.0);
    LineStats {
        mean: mean as f32,
        stddev: var.sqrt() as f32,
        range: max_v.saturating_sub(min_v),
    }
}

fn is_near_black_border(stats: LineStats, outer_mean: f32) -> bool {
    stats.range <= 18
        && stats.stddev <= 4.0
        && stats.mean <= 24.0
        && outer_mean <= 24.0
        && (stats.mean - outer_mean).abs() <= 6.0
}

fn is_medium_dark_border(stats: LineStats, outer_mean: f32) -> bool {
    stats.range <= 18
        && stats.stddev <= 4.0
        && stats.mean <= 65.0
        && outer_mean <= 65.0
        && (stats.mean - outer_mean).abs() <= 6.0
}

fn trim_letterbox_pillarbox(
    view: &GrayImageView<'_>,
    mut x0: usize,
    mut y0: usize,
    mut x1: usize,
    mut y1: usize,
) -> (usize, usize, usize, usize, bool) {
    let orig_w = x1.saturating_sub(x0);
    let orig_h = y1.saturating_sub(y0);
    if orig_w < 16 || orig_h < 16 {
        return (x0, y0, x1, y1, false);
    }

    // Check if there is non-uniform content inside the region; if completely uniform, don't trim.
    let mut has_content = false;
    for y in (y0..y1).step_by((orig_h / 16).max(1)) {
        let rs = row_stats(view, y, x0, x1);
        if rs.range > 18 || rs.stddev > 4.0 {
            has_content = true;
            break;
        }
    }
    if !has_content {
        return (x0, y0, x1, y1, false);
    }

    let max_trim_y = orig_h / 4;
    let max_trim_x = orig_w / 4;
    let mut changed = false;

    let top_outer = row_stats(view, y0, x0, x1);
    let bot_outer = row_stats(view, y1 - 1, x0, x1);
    let bilateral_medium_y = is_medium_dark_border(top_outer, top_outer.mean)
        && is_medium_dark_border(bot_outer, bot_outer.mean)
        && (top_outer.mean - bot_outer.mean).abs() <= 10.0;

    let mut new_y0 = y0;
    if is_near_black_border(top_outer, top_outer.mean) || bilateral_medium_y {
        let use_medium = bilateral_medium_y && top_outer.mean > 24.0;
        for y in y0..(y0 + max_trim_y).min(y1.saturating_sub(4)) {
            let st = row_stats(view, y, x0, x1);
            let ok = if use_medium {
                is_medium_dark_border(st, top_outer.mean)
            } else {
                is_near_black_border(st, top_outer.mean)
            };
            if ok {
                new_y0 = y + 1;
            } else {
                break;
            }
        }
    }

    let mut new_y1 = y1;
    if is_near_black_border(bot_outer, bot_outer.mean) || bilateral_medium_y {
        let use_medium = bilateral_medium_y && bot_outer.mean > 24.0;
        for y in (y1.saturating_sub(max_trim_y)..y1).rev() {
            if y <= new_y0 + orig_h / 2 {
                break;
            }
            let st = row_stats(view, y, x0, x1);
            let ok = if use_medium {
                is_medium_dark_border(st, bot_outer.mean)
            } else {
                is_near_black_border(st, bot_outer.mean)
            };
            if ok {
                new_y1 = y;
            } else {
                break;
            }
        }
    }

    // Verify that any border trim (both near-black <= 24 AND bilateral medium-dark <= 65) stops
    // at a genuine slide stage boundary (>= 35% of pixels shift away from `outer_mean`) rather
    // than chopping a full-bleed dark-themed PPT slide's margins right up to sparse text glyphs.
    if new_y0 > y0 && row_stage_shift_fraction(view, new_y0, 1, x0, x1, top_outer.mean) < 0.35 {
        new_y0 = y0;
    }
    if new_y1 < y1 && row_stage_shift_fraction(view, new_y1 - 1, -1, x0, x1, bot_outer.mean) < 0.35
    {
        new_y1 = y1;
    }

    // For medium-dark borders, only commit vertical trim if both opposite sides trimmed.
    if (top_outer.mean > 24.0 || bot_outer.mean > 24.0) && (new_y0 == y0 || new_y1 == y1) {
        if top_outer.mean > 24.0 {
            new_y0 = y0;
        }
        if bot_outer.mean > 24.0 {
            new_y1 = y1;
        }
    }

    let left_outer = col_stats(view, x0, new_y0, new_y1);
    let right_outer = col_stats(view, x1 - 1, new_y0, new_y1);
    let bilateral_medium_x = is_medium_dark_border(left_outer, left_outer.mean)
        && is_medium_dark_border(right_outer, right_outer.mean)
        && (left_outer.mean - right_outer.mean).abs() <= 10.0;

    let mut new_x0 = x0;
    if is_near_black_border(left_outer, left_outer.mean) || bilateral_medium_x {
        let use_medium = bilateral_medium_x && left_outer.mean > 24.0;
        for x in x0..(x0 + max_trim_x).min(x1.saturating_sub(4)) {
            let st = col_stats(view, x, new_y0, new_y1);
            let ok = if use_medium {
                is_medium_dark_border(st, left_outer.mean)
            } else {
                is_near_black_border(st, left_outer.mean)
            };
            if ok {
                new_x0 = x + 1;
            } else {
                break;
            }
        }
    }

    let mut new_x1 = x1;
    if is_near_black_border(right_outer, right_outer.mean) || bilateral_medium_x {
        let use_medium = bilateral_medium_x && right_outer.mean > 24.0;
        for x in (x1.saturating_sub(max_trim_x)..x1).rev() {
            if x <= new_x0 + orig_w / 2 {
                break;
            }
            let st = col_stats(view, x, new_y0, new_y1);
            let ok = if use_medium {
                is_medium_dark_border(st, right_outer.mean)
            } else {
                is_near_black_border(st, right_outer.mean)
            };
            if ok {
                new_x1 = x;
            } else {
                break;
            }
        }
    }

    if new_x0 > x0
        && col_stage_shift_fraction(view, new_x0, 1, new_y0, new_y1, left_outer.mean) < 0.35
    {
        new_x0 = x0;
    }
    if new_x1 < x1
        && col_stage_shift_fraction(view, new_x1 - 1, -1, new_y0, new_y1, right_outer.mean) < 0.35
    {
        new_x1 = x1;
    }

    // For medium-dark borders, only commit horizontal trim if both opposite sides trimmed.
    if (left_outer.mean > 24.0 || right_outer.mean > 24.0) && (new_x0 == x0 || new_x1 == x1) {
        if left_outer.mean > 24.0 {
            new_x0 = x0;
        }
        if right_outer.mean > 24.0 {
            new_x1 = x1;
        }
    }

    // For medium-dark borders (> 24 luma), confirm the final candidate stage rectangle has
    // continuous stage boundaries (>= 95% of each trimmed edge shifted from `outer_mean`).
    // A genuine slide centered in a medium-dark meeting stage has continuous canvas edges,
    // whereas a full-bleed dark-theme PPT slide with dark margins and internal cards/gutters
    // exposes its dark background between elements along the candidate edges.
    if top_outer.mean > 24.0 && (new_y0 > y0 || new_y1 < y1) {
        let top_cont = row_stage_shift_fraction(view, new_y0, 1, new_x0, new_x1, top_outer.mean);
        let bot_cont =
            row_stage_shift_fraction(view, new_y1 - 1, -1, new_x0, new_x1, bot_outer.mean);
        if top_cont < 0.95 || bot_cont < 0.95 {
            new_y0 = y0;
            new_y1 = y1;
        }
    }
    if left_outer.mean > 24.0 && (new_x0 > x0 || new_x1 < x1) {
        let left_cont = col_stage_shift_fraction(view, new_x0, 1, new_y0, new_y1, left_outer.mean);
        let right_cont =
            col_stage_shift_fraction(view, new_x1 - 1, -1, new_y0, new_y1, right_outer.mean);
        if left_cont < 0.95 || right_cont < 0.95 {
            new_x0 = x0;
            new_x1 = x1;
        }
    }
    if top_outer.mean > 24.0 && (new_y0 > y0 || new_y1 < y1) && new_x0 == x0 && new_x1 == x1 {
        let top_cont = row_stage_shift_fraction(view, new_y0, 1, new_x0, new_x1, top_outer.mean);
        let bot_cont =
            row_stage_shift_fraction(view, new_y1 - 1, -1, new_x0, new_x1, bot_outer.mean);
        if top_cont < 0.95 || bot_cont < 0.95 {
            new_y0 = y0;
            new_y1 = y1;
        }
    }

    // Require minimum remaining stage size >= 45% in both dimensions.
    if (new_x1 - new_x0) * 100 >= orig_w * 45
        && (new_y1 - new_y0) * 100 >= orig_h * 45
        && (new_x0 != x0 || new_y0 != y0 || new_x1 != x1 || new_y1 != y1)
    {
        x0 = new_x0;
        y0 = new_y0;
        x1 = new_x1;
        y1 = new_y1;
        changed = true;
    }

    (x0, y0, x1, y1, changed)
}

fn row_stage_shift_fraction(
    view: &GrayImageView<'_>,
    y: usize,
    inward_delta: isize,
    x0: usize,
    x1: usize,
    outer_mean: f32,
) -> f32 {
    let w = view.width as usize;
    let h = view.height as usize;
    let span = x1.saturating_sub(x0);
    if span == 0 || y >= h {
        return 0.0;
    }
    let y_probe = y.saturating_add_signed(inward_delta).min(h - 1);
    let mut shifted_y = 0usize;
    let mut shifted_next = 0usize;
    for x in x0..x1 {
        if (view.luma[y * w + x] as f32 - outer_mean).abs() > 6.0 {
            shifted_y += 1;
        }
        if (view.luma[y_probe * w + x] as f32 - outer_mean).abs() > 6.0 {
            shifted_next += 1;
        }
    }
    shifted_y.max(shifted_next) as f32 / span as f32
}

fn col_stage_shift_fraction(
    view: &GrayImageView<'_>,
    x: usize,
    inward_delta: isize,
    y0: usize,
    y1: usize,
    outer_mean: f32,
) -> f32 {
    let w = view.width as usize;
    let span = y1.saturating_sub(y0);
    if span == 0 || x >= w {
        return 0.0;
    }
    let x_probe = x.saturating_add_signed(inward_delta).min(w - 1);
    let mut shifted_x = 0usize;
    let mut shifted_next = 0usize;
    for y in y0..y1 {
        if (view.luma[y * w + x] as f32 - outer_mean).abs() > 6.0 {
            shifted_x += 1;
        }
        if (view.luma[y * w + x_probe] as f32 - outer_mean).abs() > 6.0 {
            shifted_next += 1;
        }
    }
    shifted_x.max(shifted_next) as f32 / span as f32
}

fn detect_horizontal_bar_top(
    view: &GrayImageView<'_>,
    x0: usize,
    x1: usize,
    y0: usize,
    y1: usize,
) -> Option<usize> {
    let h = y1.saturating_sub(y0);
    let w = view.width as usize;
    let span_w = x1.saturating_sub(x0);
    if h < 24 || span_w < 16 {
        return None;
    }

    let y_start = y0 + (h * 2) / 100;
    let y_end = (y0 + (h * 16) / 100).min(y1.saturating_sub(2));
    let mut best_y = None;
    let mut best_score = 0.0_f32;

    for y in y_start.max(y0 + 1)..y_end {
        let mut strong_cols = 0usize;
        let mut grad_sum: u32 = 0;
        for x in x0..x1 {
            let up = view.luma[(y - 1) * w + x] as i16;
            let down = view.luma[(y + 1) * w + x] as i16;
            let g = (down - up).unsigned_abs();
            grad_sum += g as u32;
            if g >= 16 {
                strong_cols += 1;
            }
        }
        let coverage = strong_cols as f32 / span_w as f32;
        let mean_grad = grad_sum as f32 / span_w as f32;
        if coverage >= 0.94 && mean_grad >= 20.0 && mean_grad > best_score {
            // Confirm the band above y looks like a UI toolbar (has toolbar elements or is
            // near-black) rather than a uniform medium-dark slide header banner.
            let mut above_uniform = true;
            let mut above_has_ui_elements = false;
            let mut above_mean_sum = 0.0_f32;
            let mut above_rows = 0_usize;
            for ay in y0..y.saturating_sub(1) {
                let st = row_stats(view, ay, x0, x1);
                if st.stddev > 35.0 {
                    above_uniform = false;
                    break;
                }
                if st.range > 18 {
                    above_has_ui_elements = true;
                }
                above_mean_sum += st.mean;
                above_rows += 1;
            }
            let above_mean = if above_rows > 0 {
                above_mean_sum / above_rows as f32
            } else {
                255.0
            };
            if above_uniform && above_mean <= 95.0 && (above_has_ui_elements || above_mean <= 24.0)
            {
                best_score = mean_grad;
                best_y = Some(y + 1);
            }
        }
    }

    best_y
}

fn detect_horizontal_bar_bottom(
    view: &GrayImageView<'_>,
    x0: usize,
    x1: usize,
    y0: usize,
    y1: usize,
) -> Option<usize> {
    let h = y1.saturating_sub(y0);
    let w = view.width as usize;
    let span_w = x1.saturating_sub(x0);
    if h < 24 || span_w < 16 {
        return None;
    }

    let y_start = (y1.saturating_sub((h * 18) / 100)).max(y0 + 2);
    let y_end = y1.saturating_sub((h * 2) / 100).min(y1.saturating_sub(1));
    let mut best_y = None;
    let mut best_score = 0.0_f32;

    for y in y_start..y_end {
        let mut strong_cols = 0usize;
        let mut grad_sum: u32 = 0;
        for x in x0..x1 {
            let up = view.luma[(y - 1) * w + x] as i16;
            let down = view.luma[(y + 1) * w + x] as i16;
            let g = (down - up).unsigned_abs();
            grad_sum += g as u32;
            if g >= 16 {
                strong_cols += 1;
            }
        }
        let coverage = strong_cols as f32 / span_w as f32;
        let mean_grad = grad_sum as f32 / span_w as f32;
        if coverage >= 0.94 && mean_grad >= 20.0 && mean_grad > best_score {
            let mut below_uniform = true;
            let mut below_has_ui_elements = false;
            let mut below_mean_sum = 0.0_f32;
            let mut below_rows = 0_usize;
            for by in (y + 2)..y1 {
                let st = row_stats(view, by, x0, x1);
                if st.stddev > 35.0 {
                    below_uniform = false;
                    break;
                }
                if st.range > 18 {
                    below_has_ui_elements = true;
                }
                below_mean_sum += st.mean;
                below_rows += 1;
            }
            let below_mean = if below_rows > 0 {
                below_mean_sum / below_rows as f32
            } else {
                255.0
            };
            if below_uniform && below_mean <= 95.0 && (below_has_ui_elements || below_mean <= 24.0)
            {
                best_score = mean_grad;
                best_y = Some(y);
            }
        }
    }

    best_y
}

fn detect_right_sidebar_divider(
    view: &GrayImageView<'_>,
    x0: usize,
    y0: usize,
    y1: usize,
    total_w: usize,
    has_right_sidebar_hint: bool,
) -> Option<usize> {
    let span_h = y1.saturating_sub(y0);
    let w = view.width as usize;
    if span_h < 16 || total_w < 32 {
        return None;
    }

    let search_x0 = (total_w * 65 / 100).max(x0 + 8);
    let search_x1 = (total_w * 94 / 100).min(total_w.saturating_sub(2));
    if search_x0 >= search_x1 {
        return None;
    }

    let min_coverage = if has_right_sidebar_hint { 0.65 } else { 0.82 };
    let min_grad = if has_right_sidebar_hint { 14.0 } else { 22.0 };

    let mut best_x = None;
    let mut best_score = 0.0_f32;

    for x in search_x0..search_x1 {
        let mut strong_rows = 0usize;
        let mut grad_sum: u32 = 0;
        for y in y0..y1 {
            let left = view.luma[y * w + (x - 1)] as i16;
            let right = view.luma[y * w + (x + 1)] as i16;
            let g = (right - left).unsigned_abs();
            grad_sum += g as u32;
            if g >= 12 {
                strong_rows += 1;
            }
        }
        let coverage = strong_rows as f32 / span_h as f32;
        let mean_grad = grad_sum as f32 / span_h as f32;

        if coverage >= min_coverage && mean_grad >= min_grad {
            // Confirm right side looks like a genuinely distinct panel/strip rather than a thin
            // 1-2 px vertical table border or chart axis inside a slide with identical background
            // luma on both sides. Sample slightly away from the 1 px seam (`d = 2..=sample_end`).
            let mut left_sum: u64 = 0;
            let mut right_sum: u64 = 0;
            let max_left = x.saturating_sub(x0);
            let max_right = total_w.saturating_sub(x + 1);
            let sample_start = if max_left >= 3 && max_right >= 3 {
                2
            } else {
                1
            };
            let sample_end = 6.min(max_left).min(max_right).max(sample_start);
            let sample_count = sample_end - sample_start + 1;
            for y in y0..y1 {
                for d in sample_start..=sample_end {
                    left_sum += view.luma[y * w + (x - d)] as u64;
                    right_sum += view.luma[y * w + (x + d)] as u64;
                }
            }
            let denom = (span_h * sample_count) as f32;
            let left_mean = left_sum as f32 / denom;
            let right_mean = right_sum as f32 / denom;
            let step = (left_mean - right_mean).abs();
            let min_step = if has_right_sidebar_hint { 8.0 } else { 12.0 };

            if step >= min_step {
                let score = mean_grad + step * 0.5;
                if score > best_score {
                    best_score = score;
                    best_x = Some(x);
                }
            }
        }
    }

    best_x
}

fn band_mean_luma(view: &GrayImageView<'_>, x0: usize, x1: usize, y0: usize, y1: usize) -> f32 {
    let w = view.width as usize;
    let span_w = x1.saturating_sub(x0);
    let span_h = y1.saturating_sub(y0);
    if span_w == 0 || span_h == 0 {
        return 0.0;
    }
    let mut sum: u64 = 0;
    for y in y0..y1 {
        let row = y * w;
        for x in x0..x1 {
            sum += view.luma[row + x] as u64;
        }
    }
    sum as f32 / (span_w * span_h) as f32
}

/// Visually verifies that an adapter-proposed top toolbar edge (`hint_y0`) corresponds to a real
/// dark/distinct horizontal chrome bar in `view`.
fn confirm_adapter_top_bar(view: &GrayImageView<'_>, x0: usize, x1: usize, hint_y0: usize) -> bool {
    let h = view.height as usize;
    let w = view.width as usize;
    let span_w = x1.saturating_sub(x0);
    if hint_y0 < 2 || hint_y0 + 3 >= h || span_w < 16 {
        return false;
    }
    let search_lo = hint_y0.saturating_sub(4).max(1);
    let search_hi = (hint_y0 + 4).min(h - 2);
    let mut best_cov = 0.0_f32;
    let mut best_grad = 0.0_f32;
    let mut best_y = hint_y0;
    for y in search_lo..=search_hi {
        let mut strong = 0usize;
        let mut grad_sum: u32 = 0;
        for x in x0..x1 {
            let up = view.luma[(y - 1) * w + x] as i16;
            let down = view.luma[(y + 1) * w + x] as i16;
            let g = (down - up).unsigned_abs();
            grad_sum += g as u32;
            if g >= 12 {
                strong += 1;
            }
        }
        let cov = strong as f32 / span_w as f32;
        let mean_g = grad_sum as f32 / span_w as f32;
        if cov > best_cov || ((cov - best_cov).abs() < 1e-4 && mean_g > best_grad) {
            best_cov = cov;
            best_grad = mean_g;
            best_y = y;
        }
    }
    if best_cov < 0.65 || best_grad < 12.0 {
        return false;
    }
    let above_y1 = best_y.saturating_sub(1).max(1);
    let below_y0 = (best_y + 2).min(h - 1);
    let below_y1 = (below_y0 + 8).min(h);
    if below_y0 >= below_y1 {
        return false;
    }
    let above_mean = band_mean_luma(view, x0, x1, 0, above_y1);
    let below_mean = band_mean_luma(view, x0, x1, below_y0, below_y1);
    above_mean <= 95.0 && (above_mean - below_mean).abs() >= 15.0
}

/// Visually verifies that an adapter-proposed bottom toolbar edge (`hint_y1`) corresponds to a
/// real dark/distinct horizontal chrome bar in `view`.
fn confirm_adapter_bottom_bar(
    view: &GrayImageView<'_>,
    x0: usize,
    x1: usize,
    hint_y1: usize,
) -> bool {
    let h = view.height as usize;
    let w = view.width as usize;
    let span_w = x1.saturating_sub(x0);
    if hint_y1 < 4 || hint_y1 + 2 >= h || span_w < 16 {
        return false;
    }
    let search_lo = hint_y1.saturating_sub(4).max(1);
    let search_hi = (hint_y1 + 4).min(h - 2);
    let mut best_cov = 0.0_f32;
    let mut best_grad = 0.0_f32;
    let mut best_y = hint_y1;
    for y in search_lo..=search_hi {
        let mut strong = 0usize;
        let mut grad_sum: u32 = 0;
        for x in x0..x1 {
            let up = view.luma[(y - 1) * w + x] as i16;
            let down = view.luma[(y + 1) * w + x] as i16;
            let g = (down - up).unsigned_abs();
            grad_sum += g as u32;
            if g >= 12 {
                strong += 1;
            }
        }
        let cov = strong as f32 / span_w as f32;
        let mean_g = grad_sum as f32 / span_w as f32;
        if cov > best_cov || ((cov - best_cov).abs() < 1e-4 && mean_g > best_grad) {
            best_cov = cov;
            best_grad = mean_g;
            best_y = y;
        }
    }
    if best_cov < 0.65 || best_grad < 12.0 {
        return false;
    }
    let above_y1 = best_y.saturating_sub(1);
    let above_y0 = above_y1.saturating_sub(8);
    let below_y0 = (best_y + 2).min(h - 1);
    if above_y0 >= above_y1 || below_y0 >= h {
        return false;
    }
    let above_mean = band_mean_luma(view, x0, x1, above_y0, above_y1);
    let below_mean = band_mean_luma(view, x0, x1, below_y0, h);
    below_mean <= 95.0 && (below_mean - above_mean).abs() >= 15.0
}
