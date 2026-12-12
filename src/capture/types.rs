use crate::config::types::{
    ActiveGpuBackend, NormalizedRoi, PixelFormat, PixelSize, RawImageFrame,
};
use crate::vision::types::{GrayFrame, LowResFrame, is_raw_frame_zero_black};
use crossbeam_channel::Sender;
use std::sync::OnceLock;
use std::time::Instant;

static MONO_EPOCH: OnceLock<Instant> = OnceLock::new();

#[inline]
pub fn monotonic_ms() -> u64 {
    let epoch = MONO_EPOCH.get_or_init(Instant::now);
    epoch.elapsed().as_millis() as u64
}

/// Output of GPU/CPU capture preprocessing for the image analysis thread.
#[derive(Debug, Clone, PartialEq)]
pub struct CapturedAnalysisFrame {
    pub low_res: LowResFrame,
    pub content_size: PixelSize,
    pub roi_used: NormalizedRoi,
    pub active_backend: ActiveGpuBackend,
    pub used_gpu_scaler: bool,
}

pub type LowResSample = CapturedAnalysisFrame;

/// Configuration applied to `WgcCaptureSession`.
#[derive(Debug, Clone, PartialEq)]
pub struct CaptureSessionConfig {
    pub hide_cursor: bool,
    pub hide_border_when_supported: bool,
    pub analysis_hz: f32,
    pub analysis_max_side: u32,
    pub roi: NormalizedRoi,
}

impl Default for CaptureSessionConfig {
    fn default() -> Self {
        Self {
            hide_cursor: true,
            hide_border_when_supported: true,
            analysis_hz: 4.0,
            analysis_max_side: crate::vision::types::DEFAULT_LOW_RES_MAX_SIDE,
            roi: NormalizedRoi::full(),
        }
    }
}

/// Commands sent to the capture session / capture thread (`cap = 8`).
#[derive(Debug, Clone)]
pub enum CaptureControlCmd {
    UpdateRoi(NormalizedRoi),
    UpdateConfig(CaptureSessionConfig),
    RequestHighResRoi {
        generation: u64,
        request_id: u64,
        roi: NormalizedRoi,
        reply: Sender<crate::config::types::Result<RawImageFrame>>,
    },
    Pause,
    Resume,
    Stop,
}

/// Events emitted by `WgcCaptureSession` toward the orchestrator / analysis thread.
#[derive(Debug, Clone, PartialEq)]
pub enum CaptureThreadEvent {
    /// Lightweight wake notification from WGC's `FrameArrived` threadpool callback.
    /// Consumers must call `WgcCaptureSession::poll_pending_frame()` on the capture thread
    /// to extract and process frames without blocking inside WinRT's callback.
    FrameAvailable,
    Frame(CapturedAnalysisFrame),
    PausedMinimized(bool),
    TargetClosed,
    DeviceResetNeeded(String),
    Error(String),
}

/// Copies `height` rows of `width * 4` bytes from a D3D mapped pointer with `row_pitch`
/// alignment padding into a tightly packed BGRA8 `Vec<u8>`.
///
/// # Safety
/// `mapped_ptr` must be valid for reads of at least `(height - 1) * row_pitch + width * 4` bytes
/// when `width > 0 && height > 0`.
pub(crate) unsafe fn unpad_bgra_rows(
    mapped_ptr: *const u8,
    row_pitch: usize,
    width: u32,
    height: u32,
) -> Vec<u8> {
    if width == 0 || height == 0 || mapped_ptr.is_null() {
        return Vec::new();
    }
    let Some(row_bytes) = (width as usize).checked_mul(4) else {
        return Vec::new();
    };
    if row_pitch < row_bytes {
        return Vec::new();
    }
    let Some(total_bytes) = row_bytes.checked_mul(height as usize) else {
        return Vec::new();
    };
    let mut out = vec![0u8; total_bytes];

    if row_pitch == row_bytes {
        // SAFETY: Contiguous tightly-packed buffer of `total_bytes`.
        unsafe {
            std::ptr::copy_nonoverlapping(mapped_ptr, out.as_mut_ptr(), total_bytes);
        }
        return out;
    }

    for y in 0..height as usize {
        // SAFETY: Caller guarantees `row_pitch >= row_bytes` and valid mapped slice per row.
        unsafe {
            let src = mapped_ptr.add(y * row_pitch);
            let dst = out.as_mut_ptr().add(y * row_bytes);
            std::ptr::copy_nonoverlapping(src, dst, row_bytes);
        }
    }
    out
}

/// Normalizes the alpha channel of a tightly-packed BGRA8/RGBA8 window capture buffer to opaque `0xFF`.
/// Legacy GDI / hybrid-composited child surfaces in WGC can leave `alpha = 0x00` even though DWM renders
/// the window opaque; setting `px[3] = 0xFF` prevents transparent holes in saved PNGs and PDF exports
/// while leaving `R/G/B` intact for zero-black DRM protection detection.
#[inline]
pub(crate) fn normalize_bgra_opaque_alpha(data: &mut [u8]) {
    for px in data.as_chunks_mut::<4>().0 {
        px[3] = 0xFF;
    }
}

#[inline]
fn pixel_luma(px: &[u8], format: PixelFormat) -> f32 {
    let (r, g, b) = match format {
        PixelFormat::Bgra8 => (px[2] as f32, px[1] as f32, px[0] as f32),
        PixelFormat::Rgba8 => (px[0] as f32, px[1] as f32, px[2] as f32),
    };
    0.299 * r + 0.587 * g + 0.114 * b
}

/// Repairs Windows 11 DWM rounded-corner black triangle cutouts at the four outer corners of a
/// captured window frame (`Bgra8` or `Rgba8`) before alpha normalization.
///
/// Handles both:
/// 1. Transparent / premultiplied-alpha cutouts (`alpha < 255` at the corner while surrounding
///    window chrome has `alpha == 255`) by compositing premultiplied pixels cleanly over the
///    sampled border color; and
/// 2. Opaque black / black-anti-aliased cutouts (where DWM or a compositor already flattened the
///    rounded-corner mask onto `(0, 0, 0)`) by verifying strict circular-arc geometry and uniform
///    non-black surrounding chrome before filling the cutout and anti-aliased fringe.
///
/// Strictly preserves legitimately all-black DRM frames, dark-background borders, and square
/// UI icons/QR codes placed near corners.
pub(crate) fn repair_win11_rounded_corners(frame: &mut RawImageFrame) {
    if !frame.is_valid() || frame.width < 48 || frame.height < 48 {
        return;
    }
    let w = frame.width as usize;
    let h = frame.height as usize;
    let max_r = 24usize.min(w / 8).min(h / 8);
    if max_r < 4 {
        return;
    }
    let fmt = frame.format;

    let corners: [(usize, usize, isize, isize); 4] = [
        (0, 0, 1, 1),           // top-left
        (w - 1, 0, -1, 1),      // top-right
        (0, h - 1, 1, -1),      // bottom-left
        (w - 1, h - 1, -1, -1), // bottom-right
    ];

    for (ox, oy, sx, sy) in corners {
        repair_single_rounded_corner(&mut frame.data, w, h, fmt, max_r, ox, oy, sx, sy);
    }
}

#[allow(clippy::too_many_arguments)]
fn repair_single_rounded_corner(
    data: &mut [u8],
    w: usize,
    h: usize,
    fmt: PixelFormat,
    max_r: usize,
    ox: usize,
    oy: usize,
    sx: isize,
    sy: isize,
) {
    let px_off = |dx: usize, dy: usize| -> usize {
        let x = (ox as isize + sx * dx as isize) as usize;
        let y = (oy as isize + sy * dy as isize) as usize;
        (y * w + x) * 4
    };

    let apex_off = px_off(0, 0);
    let apex = [
        data[apex_off],
        data[apex_off + 1],
        data[apex_off + 2],
        data[apex_off + 3],
    ];

    // Path 1: Transparent / premultiplied-alpha Win11 rounded corner (`alpha < 255` at apex while
    // adjacent edge chrome is opaque `alpha == 255`).
    if apex[3] < 255 {
        let rx_a = (0..=max_r).find(|&dx| data[px_off(dx, 0) + 3] == 255);
        let ry_a = (0..=max_r).find(|&dy| data[px_off(0, dy) + 3] == 255);
        if let (Some(rx), Some(ry)) = (rx_a, ry_a)
            && rx >= 1
            && ry >= 1
            && rx.abs_diff(ry) <= 4
        {
            let mut sum = [0u32; 3];
            let mut count = 0u32;
            for k in 0..6 {
                if rx + k < w {
                    let o = px_off(rx + k, 0);
                    if data[o + 3] == 255 {
                        sum[0] += data[o] as u32;
                        sum[1] += data[o + 1] as u32;
                        sum[2] += data[o + 2] as u32;
                        count += 1;
                    }
                }
                if ry + k < h {
                    let o = px_off(0, ry + k);
                    if data[o + 3] == 255 {
                        sum[0] += data[o] as u32;
                        sum[1] += data[o + 1] as u32;
                        sum[2] += data[o + 2] as u32;
                        count += 1;
                    }
                }
            }
            if count >= 6 {
                let bg = [
                    (sum[0] / count) as u8,
                    (sum[1] / count) as u8,
                    (sum[2] / count) as u8,
                ];
                let r = rx.max(ry);
                let bound = (r + 1).min(max_r + 1).min(w - 1).min(h - 1);
                for dy in 0..=bound {
                    for dx in 0..=bound {
                        let o = px_off(dx, dy);
                        let a = data[o + 3];
                        if a < 255 {
                            if a == 0 {
                                data[o] = bg[0];
                                data[o + 1] = bg[1];
                                data[o + 2] = bg[2];
                            } else {
                                let inv = 255u16 - a as u16;
                                for c in 0..3 {
                                    let blended =
                                        data[o + c] as u16 + (bg[c] as u16 * inv + 127) / 255;
                                    data[o + c] = blended.min(255) as u8;
                                }
                            }
                            data[o + 3] = 255;
                        }
                    }
                }
                return;
            }
        }
    }

    // Path 2: Opaque near-black Win11 rounded corner cutout (already flattened over black by DWM).
    if apex[0] > 12 || apex[1] > 12 || apex[2] > 12 {
        return;
    }

    let find_edge_radius = |horizontal: bool| -> Option<usize> {
        let limit = if horizontal {
            max_r.min(w.saturating_sub(8))
        } else {
            max_r.min(h.saturating_sub(8))
        };
        let luma_at = |k: usize| -> f32 {
            let o = if horizontal {
                px_off(k, 0)
            } else {
                px_off(0, k)
            };
            pixel_luma(&data[o..o + 4], fmt)
        };
        // Locate end of pure-black core along the edge.
        let mut dark_end = 0usize;
        while dark_end <= limit && luma_at(dark_end) <= 14.0 {
            dark_end += 1;
        }
        if dark_end == 0 || dark_end > limit {
            return None;
        }
        // Advance past the 1..4px anti-aliasing transition ramp until luma stabilizes on chrome.
        let ramp_end = (dark_end + 5).min(limit);
        for k in dark_end..=ramp_end {
            let lk = luma_at(k);
            let l_next = luma_at(k + 3);
            if lk >= 24.0 && (lk - l_next).abs() <= 8.0 {
                return Some(k);
            }
        }
        None
    };

    let (Some(rx), Some(ry)) = (find_edge_radius(true), find_edge_radius(false)) else {
        return;
    };
    if rx < 2 || ry < 2 || rx.abs_diff(ry) > 4 {
        return;
    }
    let r = rx.max(ry);

    // Sample surrounding chrome color along both edges just past the corner arc.
    let mut samples: Vec<[u8; 3]> = Vec::with_capacity(12);
    for k in 0..6 {
        if rx + k < w {
            let o = px_off(rx + k, 0);
            samples.push([data[o], data[o + 1], data[o + 2]]);
        }
        if ry + k < h {
            let o = px_off(0, ry + k);
            samples.push([data[o], data[o + 1], data[o + 2]]);
        }
    }
    if samples.len() < 8 {
        return;
    }
    let mut sum = [0u32; 3];
    for s in &samples {
        sum[0] += s[0] as u32;
        sum[1] += s[1] as u32;
        sum[2] += s[2] as u32;
    }
    let n = samples.len() as u32;
    let bg = [(sum[0] / n) as u8, (sum[1] / n) as u8, (sum[2] / n) as u8];
    let bg_px = [bg[0], bg[1], bg[2], 255];
    let bg_luma = pixel_luma(&bg_px, fmt);
    if bg_luma < 24.0 {
        return;
    }
    // Surrounding chrome along both edges must be reasonably consistent (rules out busy artwork).
    let max_dev = samples
        .iter()
        .flat_map(|s| (0..3).map(move |c| s[c].abs_diff(bg[c])))
        .max()
        .unwrap_or(255);
    if max_dev > 45 {
        return;
    }

    // Interior diagonal point `(r - 1, r - 1)` or `(r, r)` must belong to the bright window body,
    // immediately rejecting solid black squares/QR codes placed at a corner.
    let diag_luma_inner = {
        let o = px_off(r - 1, r - 1);
        pixel_luma(&data[o..o + 4], fmt)
    };
    let diag_luma_outer = {
        let o = px_off(r, r);
        pixel_luma(&data[o..o + 4], fmt)
    };
    if diag_luma_inner.max(diag_luma_outer) < bg_luma * 0.55 {
        return;
    }

    // Confirm monotonically shrinking curved corner profile rather than a vertical-sided rectangle.
    let dark_thresh = bg_luma * 0.65;
    let row_dark_run = |dy: usize| -> usize {
        let mut run = 0usize;
        while run <= r && pixel_luma(&data[px_off(run, dy)..px_off(run, dy) + 4], fmt) < dark_thresh
        {
            run += 1;
        }
        run
    };
    let run0 = row_dark_run(0);
    let mid_dy = (r / 2).max(1);
    let run_mid = row_dark_run(mid_dy);
    if run0 < 2 || run_mid >= run0 || run_mid > (r * 3) / 4 {
        return;
    }

    // Seamlessly fill the circular corner cutout and its darkened anti-aliased fringe with `bg`.
    let r_f = r as f32;
    let max_coord = (r + 1).min(w - 1).min(h - 1);
    for dy in 0..=max_coord {
        for dx in 0..=max_coord {
            if dx > r || dy > r {
                continue;
            }
            let dist = (r_f - dx as f32).hypot(r_f - dy as f32);
            let o = px_off(dx, dy);
            if dist >= r_f - 0.5 {
                data[o] = bg[0];
                data[o + 1] = bg[1];
                data[o + 2] = bg[2];
                data[o + 3] = 255;
            } else if dist >= r_f - 2.0 {
                let luma = pixel_luma(&data[o..o + 4], fmt);
                if luma < bg_luma - 6.0 {
                    // Only clean pixels darkened along the black-to-bg ramp (preserving any
                    // saturated UI accent sitting near the border).
                    let scale = (luma / bg_luma.max(1.0)).clamp(0.0, 1.0);
                    let chroma_err = (0..3)
                        .map(|c| (data[o + c] as f32 - bg[c] as f32 * scale).abs())
                        .fold(0.0_f32, f32::max);
                    if chroma_err <= 28.0 {
                        data[o] = bg[0];
                        data[o + 1] = bg[1];
                        data[o + 2] = bg[2];
                        data[o + 3] = 255;
                    }
                }
            }
        }
    }
}

/// Returns `true` if every pixel in a tightly-packed BGRA8/RGBA8 buffer has `max(R, G, B) == 0`.
#[inline]
pub(crate) fn is_bgra_bytes_zero_black(data: &[u8]) -> bool {
    if data.len() < 4 {
        return false;
    }
    for px in data.as_chunks::<4>().0 {
        if (px[0] | px[1] | px[2]) != 0 {
            return false;
        }
    }
    true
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

/// Converts tightly-packed BGRA8 pixels (already cropped to ROI) into a `LowResFrame`
/// using integer box-filter downscaling (`<= max_side`).
pub(crate) fn build_low_res_from_bgra(
    bgra: Vec<u8>,
    width: u32,
    height: u32,
    max_side: u32,
    full_window_is_zero_black: bool,
    mono_ms: u64,
) -> Option<LowResFrame> {
    let raw = RawImageFrame {
        width,
        height,
        format: PixelFormat::Bgra8,
        data: bgra,
    };
    let gray = GrayFrame::from_raw_downscaled(&raw, max_side)?;
    Some(LowResFrame {
        width: gray.width,
        height: gray.height,
        luma: gray.luma,
        full_window_is_zero_black,
        mono_ms,
    })
}

/// Checks full-frame `RawImageFrame` zero-black state consistently with `vision::types`.
#[allow(dead_code)]
pub(crate) fn is_full_raw_zero_black(raw: &RawImageFrame) -> bool {
    is_raw_frame_zero_black(raw)
}
