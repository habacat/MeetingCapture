use crate::config::types::{
    CaptureReason, CaptureStatus, NormalizedRoi, PixelFormat, RawImageFrame, RoiSource,
};

pub const DEFAULT_LOW_RES_MAX_SIDE: u32 = 320;
pub const GRID_COLS: usize = 16;
pub const GRID_ROWS: usize = 9;
pub const GRID_BLOCKS: usize = GRID_COLS * GRID_ROWS; // 144

/// Borrowed view over an 8-bit grayscale luma image.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct GrayImageView<'a> {
    pub width: u32,
    pub height: u32,
    pub luma: &'a [u8],
}

impl<'a> GrayImageView<'a> {
    pub fn new(width: u32, height: u32, luma: &'a [u8]) -> Option<Self> {
        let expected = (width as usize).checked_mul(height as usize)?;
        if width == 0 || height == 0 || luma.len() != expected {
            return None;
        }
        Some(Self {
            width,
            height,
            luma,
        })
    }

    #[inline]
    pub fn is_valid(&self) -> bool {
        self.width > 0
            && self.height > 0
            && (self.width as usize)
                .checked_mul(self.height as usize)
                .is_some_and(|n| self.luma.len() == n)
    }

    #[inline]
    pub fn pixel(&self, x: u32, y: u32) -> u8 {
        if !self.is_valid() {
            return 0;
        }
        let cx = x.min(self.width.saturating_sub(1)) as usize;
        let cy = y.min(self.height.saturating_sub(1)) as usize;
        self.luma[cy * (self.width as usize) + cx]
    }

    /// Crops the luma view using a normalized ROI into an owned `GrayFrame`.
    pub fn crop_roi(&self, roi: NormalizedRoi) -> GrayFrame {
        if !self.is_valid() {
            return GrayFrame {
                width: 0,
                height: 0,
                luma: Vec::new(),
            };
        }
        let rect = roi.to_pixel_rect(self.width, self.height);
        if rect.x == 0 && rect.y == 0 && rect.width == self.width && rect.height == self.height {
            return GrayFrame {
                width: self.width,
                height: self.height,
                luma: self.luma.to_vec(),
            };
        }

        let src_w = self.width as usize;
        let dst_w = rect.width as usize;
        let dst_h = rect.height as usize;
        let start_x = rect.x as usize;
        let start_y = rect.y as usize;
        let mut out = Vec::with_capacity(dst_w * dst_h);

        for row in 0..dst_h {
            let src_start = (start_y + row) * src_w + start_x;
            out.extend_from_slice(&self.luma[src_start..src_start + dst_w]);
        }

        GrayFrame {
            width: rect.width,
            height: rect.height,
            luma: out,
        }
    }
}

/// Owned 8-bit grayscale luma image.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct GrayFrame {
    pub width: u32,
    pub height: u32,
    pub luma: Vec<u8>,
}

impl GrayFrame {
    pub fn new(width: u32, height: u32, luma: Vec<u8>) -> Option<Self> {
        let expected = (width as usize).checked_mul(height as usize)?;
        if width == 0 || height == 0 || luma.len() != expected {
            return None;
        }
        Some(Self {
            width,
            height,
            luma,
        })
    }

    #[inline]
    pub fn as_view(&self) -> GrayImageView<'_> {
        GrayImageView {
            width: self.width,
            height: self.height,
            luma: &self.luma,
        }
    }

    #[inline]
    pub fn is_valid(&self) -> bool {
        self.as_view().is_valid()
    }

    #[inline]
    pub fn crop_roi(&self, roi: NormalizedRoi) -> GrayFrame {
        self.as_view().crop_roi(roi)
    }

    /// Converts a `RawImageFrame` (BGRA8 or RGBA8) into grayscale luma using
    /// `(77*R + 150*G + 29*B) >> 8`.
    pub fn from_raw(raw: &RawImageFrame) -> Option<Self> {
        if raw.width == 0 || raw.height == 0 || !raw.is_valid() {
            return None;
        }
        let luma = convert_raw_to_luma(&raw.data, raw.format);
        Some(Self {
            width: raw.width,
            height: raw.height,
            luma,
        })
    }

    /// Converts a normalized ROI of `RawImageFrame` into grayscale luma.
    pub fn from_raw_roi(raw: &RawImageFrame, roi: NormalizedRoi) -> Option<Self> {
        if raw.width == 0 || raw.height == 0 || !raw.is_valid() {
            return None;
        }
        let rect = roi.to_pixel_rect(raw.width, raw.height);
        let luma = convert_raw_rect_to_luma(raw, rect.x, rect.y, rect.width, rect.height);
        Some(Self {
            width: rect.width,
            height: rect.height,
            luma,
        })
    }

    /// Integer box-filter downscale so the longest side is `<= max_side` (default 320px).
    pub fn downscale_max_side(&self, max_side: u32) -> Self {
        if !self.is_valid() || max_side == 0 {
            return self.clone();
        }
        let (dst_w, dst_h) = compute_downscaled_dims(self.width, self.height, max_side);
        if (dst_w, dst_h) == (self.width, self.height) {
            return self.clone();
        }
        box_downscale_luma(&self.luma, self.width, self.height, dst_w, dst_h)
    }

    /// Converts a `RawImageFrame` directly to a box-downscaled `GrayFrame` (`<= max_side`).
    pub fn from_raw_downscaled(raw: &RawImageFrame, max_side: u32) -> Option<Self> {
        Self::from_raw_roi_downscaled(raw, NormalizedRoi::full(), max_side)
    }

    /// Converts an ROI of `RawImageFrame` directly to a box-downscaled `GrayFrame` (`<= max_side`).
    pub fn from_raw_roi_downscaled(
        raw: &RawImageFrame,
        roi: NormalizedRoi,
        max_side: u32,
    ) -> Option<Self> {
        if raw.width == 0 || raw.height == 0 || !raw.is_valid() {
            return None;
        }
        let rect = roi.to_pixel_rect(raw.width, raw.height);
        let (width, height) = compute_downscaled_dims(rect.width, rect.height, max_side);
        if (width, height) == (rect.width, rect.height) {
            return Self::from_raw_roi(raw, roi);
        }
        // Each column accumulator covers one output row. Keep the wide-sum
        // reference path for extreme aspect ratios exceeding u32 capacity.
        if rect.height.div_ceil(height) > u32::MAX / 255 {
            return Some(Self::from_raw_roi(raw, roi)?.downscale_max_side(max_side));
        }
        let luma = match raw.format {
            PixelFormat::Bgra8 => downscale_pixels::<2, 0>(raw, rect, width, height),
            PixelFormat::Rgba8 => downscale_pixels::<0, 2>(raw, rect, width, height),
        };
        Some(Self {
            width,
            height,
            luma,
        })
    }
}

/// Computes target `(dst_w, dst_h)` keeping aspect ratio so `max(dst_w, dst_h) <= max_side`.
pub(crate) fn compute_downscaled_dims(src_w: u32, src_h: u32, max_side: u32) -> (u32, u32) {
    let w = src_w.max(1);
    let h = src_h.max(1);
    if max_side == 0 || w.max(h) <= max_side {
        return (w, h);
    }
    if w >= h {
        let dst_w = max_side;
        let dst_h = ((h as u64 * max_side as u64 + (w as u64 / 2)) / w as u64)
            .clamp(1, max_side as u64) as u32;
        (dst_w, dst_h)
    } else {
        let dst_h = max_side;
        let dst_w = ((w as u64 * max_side as u64 + (h as u64 / 2)) / h as u64)
            .clamp(1, max_side as u64) as u32;
        (dst_w, dst_h)
    }
}

/// Accumulate one strip of pixels at a time. Truncate luma per pixel before
/// averaging, exactly as in convert_raw_to_luma + box_downscale_luma.
fn downscale_pixels<const R: usize, const B: usize>(
    raw: &RawImageFrame,
    rect: crate::PixelRect,
    width: u32,
    height: u32,
) -> Vec<u8> {
    let (sw, sh) = (rect.width as usize, rect.height as usize);
    let (dw, dh) = (width as usize, height as usize);
    let mut columns = vec![0u32; sw];
    let mut out = Vec::with_capacity(dw * dh);
    let ends: Vec<_> = (1..=dw).map(|x| x * sw / dw).collect();
    let pixels = raw.data.as_chunks::<4>().0;
    for dy in 0..dh {
        let y0 = dy * sh / dh;
        let y1 = (dy + 1) * sh / dh;
        columns.fill(0);
        for y in y0..y1 {
            let start = (rect.y as usize + y) * raw.width as usize + rect.x as usize;
            for (sum, px) in columns.iter_mut().zip(&pixels[start..start + sw]) {
                *sum += (77 * px[R] as u32 + 150 * px[1] as u32 + 29 * px[B] as u32) >> 8;
            }
        }
        let mut x0 = 0;
        for &x1 in &ends {
            let count = ((y1 - y0) * (x1 - x0)) as u64;
            let sum: u64 = columns[x0..x1].iter().copied().map(u64::from).sum();
            out.push(((sum + count / 2) / count) as u8);
            x0 = x1;
        }
    }
    out
}

/// Converts BGRA8/RGBA8 pixels to 8-bit luma `(77*R + 150*G + 29*B) >> 8`.
/// Structured as fixed 4-byte chunk iteration for auto-vectorization.
pub fn convert_raw_to_luma(data: &[u8], format: PixelFormat) -> Vec<u8> {
    let pixel_count = data.len() / 4;
    let mut luma = Vec::with_capacity(pixel_count);
    match format {
        PixelFormat::Bgra8 => {
            for px in data.as_chunks::<4>().0 {
                let b = px[0] as u32;
                let g = px[1] as u32;
                let r = px[2] as u32;
                luma.push(((77 * r + 150 * g + 29 * b) >> 8) as u8);
            }
        }
        PixelFormat::Rgba8 => {
            for px in data.as_chunks::<4>().0 {
                let r = px[0] as u32;
                let g = px[1] as u32;
                let b = px[2] as u32;
                luma.push(((77 * r + 150 * g + 29 * b) >> 8) as u8);
            }
        }
    }
    luma
}

/// Converts a sub-rectangle of a `RawImageFrame` to tightly packed 8-bit luma.
pub fn convert_raw_rect_to_luma(
    raw: &RawImageFrame,
    rect_x: u32,
    rect_y: u32,
    rect_w: u32,
    rect_h: u32,
) -> Vec<u8> {
    if raw.width == 0
        || raw.height == 0
        || rect_w == 0
        || rect_h == 0
        || rect_x >= raw.width
        || rect_y >= raw.height
        || !raw.is_valid()
    {
        return Vec::new();
    }
    let clamped_x = rect_x;
    let clamped_y = rect_y;
    let clamped_w = rect_w.min(raw.width.saturating_sub(clamped_x));
    let clamped_h = rect_h.min(raw.height.saturating_sub(clamped_y));
    let stride = (raw.width as usize) * 4;
    let row_bytes = (clamped_w as usize) * 4;
    let start_x_bytes = (clamped_x as usize) * 4;
    let mut luma = Vec::with_capacity((clamped_w as usize) * (clamped_h as usize));

    match raw.format {
        PixelFormat::Bgra8 => {
            for row in 0..clamped_h as usize {
                let off = (clamped_y as usize + row) * stride + start_x_bytes;
                if off + row_bytes > raw.data.len() {
                    break;
                }
                let slice = &raw.data[off..off + row_bytes];
                for px in slice.as_chunks::<4>().0 {
                    let b = px[0] as u32;
                    let g = px[1] as u32;
                    let r = px[2] as u32;
                    luma.push(((77 * r + 150 * g + 29 * b) >> 8) as u8);
                }
            }
        }
        PixelFormat::Rgba8 => {
            for row in 0..clamped_h as usize {
                let off = (clamped_y as usize + row) * stride + start_x_bytes;
                if off + row_bytes > raw.data.len() {
                    break;
                }
                let slice = &raw.data[off..off + row_bytes];
                for px in slice.as_chunks::<4>().0 {
                    let r = px[0] as u32;
                    let g = px[1] as u32;
                    let b = px[2] as u32;
                    luma.push(((77 * r + 150 * g + 29 * b) >> 8) as u8);
                }
            }
        }
    }
    luma
}

/// Integer box-filter downscale for 8-bit grayscale luma.
pub fn box_downscale_luma(src: &[u8], src_w: u32, src_h: u32, dst_w: u32, dst_h: u32) -> GrayFrame {
    let sw = src_w as usize;
    let sh = src_h as usize;
    if sw == 0 || sh == 0 || dst_w == 0 || dst_h == 0 || src.len() < sw.saturating_mul(sh) {
        return GrayFrame {
            width: 0,
            height: 0,
            luma: Vec::new(),
        };
    }
    let dw = dst_w as usize;
    let dh = dst_h as usize;
    let mut dst = Vec::with_capacity(dw.saturating_mul(dh));

    // Precompute source X spans per destination column.
    let mut x_ranges = Vec::with_capacity(dw);
    for dx in 0..dw {
        let x0 = ((dx * sw) / dw).min(sw - 1);
        let x1 = (((dx + 1) * sw) / dw).max(x0 + 1).min(sw);
        x_ranges.push((x0, x1));
    }

    for dy in 0..dh {
        let y0 = ((dy * sh) / dh).min(sh - 1);
        let y1 = (((dy + 1) * sh) / dh).max(y0 + 1).min(sh);
        let rows = y1 - y0;

        for &(x0, x1) in &x_ranges {
            let cols = x1 - x0;
            let count = ((rows * cols) as u64).max(1);
            let mut sum: u64 = 0;
            for sy in y0..y1 {
                let row_slice = &src[sy * sw + x0..sy * sw + x1];
                for &v in row_slice {
                    sum += v as u64;
                }
            }
            dst.push(((sum + count / 2) / count) as u8);
        }
    }

    GrayFrame {
        width: dw as u32,
        height: dh as u32,
        luma: dst,
    }
}

/// Checks if a full raw frame is completely zero-black across RGB channels (`max_rgb == 0`).
pub fn is_raw_frame_zero_black(raw: &RawImageFrame) -> bool {
    if raw.data.is_empty() || !raw.is_valid() {
        return false;
    }
    // Sample densely or check all pixels in chunks; fast early-exit on first non-zero RGB byte.
    for px in raw.data.as_chunks::<4>().0 {
        if (px[0] | px[1] | px[2]) != 0 {
            return false;
        }
    }
    true
}

/// Computes BLAKE3 hex digest for a raw frame (or falls back to luma slice).
pub fn blake3_hex_bytes(bytes: &[u8]) -> String {
    blake3::hash(bytes).to_hex().to_string()
}

/// Low-resolution grayscale frame delivered to the vision detector.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct LowResFrame {
    pub width: u32,
    pub height: u32,
    pub luma: Vec<u8>,
    pub full_window_is_zero_black: bool,
    pub mono_ms: u64,
}

impl LowResFrame {
    pub fn from_raw(raw: &RawImageFrame, mono_ms: u64, max_side: u32) -> Option<Self> {
        let full_window_is_zero_black = is_raw_frame_zero_black(raw);
        let gray = GrayFrame::from_raw_downscaled(raw, max_side)?;
        Some(Self {
            width: gray.width,
            height: gray.height,
            luma: gray.luma,
            full_window_is_zero_black,
            mono_ms,
        })
    }

    #[inline]
    pub fn as_gray_view(&self) -> GrayImageView<'_> {
        GrayImageView {
            width: self.width,
            height: self.height,
            luma: &self.luma,
        }
    }

    #[inline]
    pub fn to_gray_frame(&self) -> GrayFrame {
        GrayFrame {
            width: self.width,
            height: self.height,
            luma: self.luma.clone(),
        }
    }

    #[inline]
    pub fn is_valid(&self) -> bool {
        self.as_gray_view().is_valid()
    }
}

/// High-resolution cropped ROI frame supplied for local detail verification or saving.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct HighResComparePayload {
    pub roi_frame: RawImageFrame,
    pub mono_ms: u64,
}

/// Output of `RegionDetector::detect_region`.
#[derive(Debug, Clone, PartialEq)]
pub struct RegionDecision {
    pub roi: NormalizedRoi,
    pub source: RoiSource,
    pub confidence: f32,
}

/// Actions emitted by `SlideDetector`.
#[derive(Debug, Clone, PartialEq)]
#[allow(clippy::large_enum_variant)]
pub enum DetectorAction {
    None,
    StateChanged(CaptureStatus),
    RequestHighResCompare { request_id: u64, roi: NormalizedRoi },
    CandidateReady(SlideCandidate),
}

/// Confirmed candidate slide ready for deduplication and lossless encoding.
#[derive(Debug, Clone, PartialEq)]
pub struct SlideCandidate {
    pub candidate_id: u64,
    pub low_res: GrayFrame,
    pub high_res: Option<RawImageFrame>,
    pub blake3_hex: String,
    pub phash: u64,
    pub block_luma_means: [f32; 144],
    pub roi_used: NormalizedRoi,
    pub roi_source: RoiSource,
    pub mono_ms: u64,
    pub reason: CaptureReason,
}

impl SlideCandidate {
    pub fn to_fingerprint_input(&self) -> SlideFingerprintInput {
        SlideFingerprintInput {
            blake3_hex: self.blake3_hex.clone(),
            phash: self.phash,
            low_res: self.low_res.clone(),
            high_res: self.high_res.clone(),
            block_luma_means: self.block_luma_means,
            mono_ms: self.mono_ms,
        }
    }
}

/// Input consumed by `Deduplicator`.
#[derive(Debug, Clone, PartialEq)]
pub struct SlideFingerprintInput {
    pub blake3_hex: String,
    pub phash: u64,
    pub low_res: GrayFrame,
    pub high_res: Option<RawImageFrame>,
    pub block_luma_means: [f32; 144],
    pub mono_ms: u64,
}

/// Which deduplication level matched a duplicate or reappearance.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum DedupLevel {
    ExactHash,
    SimilarKeepDetail,
    SessionReappearance,
}

/// Decision returned by `Deduplicator::check_and_register`.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum DedupDecision {
    AcceptNew {
        slide_id: u64,
    },
    SkipDuplicate {
        matched_slide_id: u64,
        level: DedupLevel,
    },
    RecordReappearance {
        matched_slide_id: u64,
    },
}
