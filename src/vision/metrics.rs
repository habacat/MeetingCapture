use crate::config::types::{PixelFormat, RawImageFrame};
use crate::vision::types::{
    GRID_BLOCKS, GRID_COLS, GRID_ROWS, GrayFrame, GrayImageView, box_downscale_luma,
};
use std::sync::OnceLock;

#[derive(Debug, Clone, Copy, PartialEq)]
pub struct LumaStats {
    pub mean: f32,
    pub stddev: f32,
}

#[derive(Debug, Clone, Copy, PartialEq)]
pub struct GlobalDiffMetrics {
    pub mad: f32,
    pub changed_area_ratio: f32,
}

#[derive(Debug, Clone, PartialEq)]
pub struct GridDiffMetrics {
    pub block_mads: [f32; GRID_BLOCKS],
    pub block_mean_deltas: [f32; GRID_BLOCKS],
    pub changed_blocks_count: usize,
    pub max_block_mad: f32,
    pub changed_block_indices: Vec<usize>,
}

#[derive(Debug, Clone, Copy, PartialEq)]
pub struct HighResVerification {
    pub max_block_detail_diff: f32,
    pub verified_changed_blocks: usize,
    pub has_substantive_change: bool,
}

/// Computes mean and standard deviation of grayscale luma pixels.
pub fn luma_stats(view: GrayImageView<'_>) -> LumaStats {
    if !view.is_valid() || view.luma.is_empty() {
        return LumaStats {
            mean: 0.0,
            stddev: 0.0,
        };
    }

    let n = view.luma.len() as f64;
    let mut sum: u64 = 0;
    let mut sum_sq: u64 = 0;
    for &px in view.luma {
        let v = px as u64;
        sum += v;
        sum_sq += v * v;
    }

    let mean = sum as f64 / n;
    let var = (sum_sq as f64 / n - mean * mean).max(0.0);
    LumaStats {
        mean: mean as f32,
        stddev: var.sqrt() as f32,
    }
}

/// Resamples `view` to `(dst_w, dst_h)` using integer box/nearest resampling when dimensions differ.
pub fn resample_luma_if_needed(view: GrayImageView<'_>, dst_w: u32, dst_h: u32) -> GrayFrame {
    if view.width == dst_w && view.height == dst_h {
        return GrayFrame {
            width: view.width,
            height: view.height,
            luma: view.luma.to_vec(),
        };
    }
    if dst_w == 0 || dst_h == 0 || !view.is_valid() {
        return GrayFrame {
            width: 0,
            height: 0,
            luma: Vec::new(),
        };
    }
    if view.width >= dst_w && view.height >= dst_h {
        return box_downscale_luma(view.luma, view.width, view.height, dst_w, dst_h);
    }

    // Apply box-filtering independently along any axis that is being downscaled so mixed-axis
    // resampling never point-samples/aliases the downscaled axis.
    let sw = view.width as usize;
    let sh = view.height as usize;
    let dw = dst_w as usize;
    let dh = dst_h as usize;
    let mut out = Vec::with_capacity(dw * dh);
    for dy in 0..dh {
        let (sy0, sy1) = if sh > dh {
            let a = (dy * sh) / dh;
            let b = (((dy + 1) * sh) / dh).max(a + 1).min(sh);
            (a, b)
        } else {
            let y = ((dy * sh) / dh).min(sh - 1);
            (y, y + 1)
        };
        for dx in 0..dw {
            let (sx0, sx1) = if sw > dw {
                let a = (dx * sw) / dw;
                let b = (((dx + 1) * sw) / dw).max(a + 1).min(sw);
                (a, b)
            } else {
                let x = ((dx * sw) / dw).min(sw - 1);
                (x, x + 1)
            };
            let mut sum: u32 = 0;
            let mut count: u32 = 0;
            for sy in sy0..sy1 {
                let row_off = sy * sw;
                for sx in sx0..sx1 {
                    sum += view.luma[row_off + sx] as u32;
                    count += 1;
                }
            }
            out.push(((sum + count / 2) / count.max(1)) as u8);
        }
    }
    GrayFrame {
        width: dst_w,
        height: dst_h,
        luma: out,
    }
}

/// Global grayscale MAD and changed pixel area ratio (`|a - b| > pixel_diff_eps`).
pub fn global_diff_metrics(
    a: GrayImageView<'_>,
    b: GrayImageView<'_>,
    pixel_diff_eps: u8,
) -> GlobalDiffMetrics {
    if !a.is_valid() || !b.is_valid() {
        return GlobalDiffMetrics {
            mad: 255.0,
            changed_area_ratio: 1.0,
        };
    }

    if a.width == b.width && a.height == b.height {
        return global_diff_slices(a.luma, b.luma, pixel_diff_eps);
    }

    let resized_b = resample_luma_if_needed(b, a.width, a.height);
    global_diff_slices(a.luma, &resized_b.luma, pixel_diff_eps)
}

fn global_diff_slices(a: &[u8], b: &[u8], pixel_diff_eps: u8) -> GlobalDiffMetrics {
    let n = a.len().min(b.len());
    if n == 0 {
        return GlobalDiffMetrics {
            mad: 0.0,
            changed_area_ratio: 0.0,
        };
    }

    let eps = pixel_diff_eps as u16;
    let mut sum_abs: u64 = 0;
    let mut changed_count: u64 = 0;
    for (&pa, &pb) in a[..n].iter().zip(&b[..n]) {
        let diff = (pa as i16 - pb as i16).unsigned_abs();
        sum_abs += diff as u64;
        if diff > eps {
            changed_count += 1;
        }
    }

    GlobalDiffMetrics {
        mad: (sum_abs as f64 / n as f64) as f32,
        changed_area_ratio: (changed_count as f64 / n as f64) as f32,
    }
}

fn dct32_cos_table() -> &'static [[f32; 32]; 8] {
    static TABLE: OnceLock<[[f32; 32]; 8]> = OnceLock::new();
    TABLE.get_or_init(|| {
        let mut t = [[0.0_f32; 32]; 8];
        let pi_over_64 = std::f64::consts::PI / 64.0;
        for (k, row) in t.iter_mut().enumerate() {
            for (n, cell) in row.iter_mut().enumerate() {
                *cell = ((2 * n + 1) as f64 * k as f64 * pi_over_64).cos() as f32;
            }
        }
        t
    })
}

/// Computes a 64-bit DCT perceptual hash (32x32 DCT, top-left 8x8 coefficients).
pub fn compute_phash(view: GrayImageView<'_>) -> u64 {
    if !view.is_valid() {
        return 0;
    }

    let small = resample_luma_if_needed(view, 32, 32);
    let cos = dct32_cos_table();

    // Row-wise 1D DCT for first 8 frequency bins (32 rows x 8 freqs).
    let mut row_dct = [[0.0_f32; 8]; 32];
    for y in 0..32 {
        let row = &small.luma[y * 32..(y + 1) * 32];
        for k in 0..8 {
            let mut acc = 0.0_f32;
            let basis = &cos[k];
            for x in 0..32 {
                acc += row[x] as f32 * basis[x];
            }
            row_dct[y][k] = acc;
        }
    }

    // Column-wise 1D DCT on top-left 8x8.
    let mut dct = [0.0_f32; 64];
    for ky in 0..8 {
        let basis = &cos[ky];
        for kx in 0..8 {
            let mut acc = 0.0_f32;
            for y in 0..32 {
                acc += row_dct[y][kx] * basis[y];
            }
            dct[ky * 8 + kx] = acc;
        }
    }

    // Median of the 63 AC coefficients (excluding DC at index 0).
    let mut ac = [0.0_f32; 63];
    ac.copy_from_slice(&dct[1..64]);
    ac.sort_by(|a, b| a.total_cmp(b));
    let median = ac[31];

    let mut hash: u64 = 0;
    for (idx, &coeff) in dct.iter().enumerate() {
        if coeff > median {
            hash |= 1_u64 << idx;
        }
    }
    hash
}

#[inline]
pub fn phash_hamming(a: u64, b: u64) -> u32 {
    (a ^ b).count_ones()
}

/// Computes mean block-wise SSIM (8x8 windows) across the two grayscale images.
pub fn compute_ssim(a: GrayImageView<'_>, b: GrayImageView<'_>) -> f32 {
    if !a.is_valid() || !b.is_valid() {
        return 0.0;
    }

    if a.width == b.width && a.height == b.height && a.luma == b.luma {
        return 1.0;
    }

    let b_owned;
    let b_view = if a.width == b.width && a.height == b.height {
        b
    } else {
        b_owned = resample_luma_if_needed(b, a.width, a.height);
        b_owned.as_view()
    };

    let w = a.width as usize;
    let h = a.height as usize;

    const C1: f64 = 6.5025; // (0.01 * 255)^2
    const C2: f64 = 58.5225; // (0.03 * 255)^2

    if w < 8 || h < 8 {
        return region_ssim(a.luma, b_view.luma, w, 0, 0, w, h, C1, C2).clamp(-1.0, 1.0) as f32;
    }

    let blocks_x = w / 8;
    let blocks_y = h / 8;
    let has_rem_x = !w.is_multiple_of(8);
    let has_rem_y = !h.is_multiple_of(8);
    let mut total_ssim = 0.0_f64;
    let mut count = 0_usize;

    for by in 0..blocks_y {
        let y0 = by * 8;
        for bx in 0..blocks_x {
            let x0 = bx * 8;
            total_ssim += region_ssim(a.luma, b_view.luma, w, x0, y0, 8, 8, C1, C2);
            count += 1;
        }
        if has_rem_x {
            total_ssim += region_ssim(a.luma, b_view.luma, w, w - 8, y0, 8, 8, C1, C2);
            count += 1;
        }
    }
    if has_rem_y {
        let y0 = h - 8;
        for bx in 0..blocks_x {
            let x0 = bx * 8;
            total_ssim += region_ssim(a.luma, b_view.luma, w, x0, y0, 8, 8, C1, C2);
            count += 1;
        }
        if has_rem_x {
            total_ssim += region_ssim(a.luma, b_view.luma, w, w - 8, y0, 8, 8, C1, C2);
            count += 1;
        }
    }

    (total_ssim / count.max(1) as f64).clamp(-1.0, 1.0) as f32
}

#[allow(clippy::too_many_arguments)]
fn region_ssim(
    a: &[u8],
    b: &[u8],
    stride: usize,
    x0: usize,
    y0: usize,
    bw: usize,
    bh: usize,
    c1: f64,
    c2: f64,
) -> f64 {
    let mut sa: u64 = 0;
    let mut sb: u64 = 0;
    let mut saa: u64 = 0;
    let mut sbb: u64 = 0;
    let mut sab: u64 = 0;

    for dy in 0..bh {
        let row = (y0 + dy) * stride + x0;
        let ra = &a[row..row + bw];
        let rb = &b[row..row + bw];
        for (&va, &vb) in ra.iter().zip(rb) {
            let xa = va as u64;
            let xb = vb as u64;
            sa += xa;
            sb += xb;
            saa += xa * xa;
            sbb += xb * xb;
            sab += xa * xb;
        }
    }

    let n = (bw * bh) as f64;
    let mu_a = sa as f64 / n;
    let mu_b = sb as f64 / n;
    let var_a = (saa as f64 / n - mu_a * mu_a).max(0.0);
    let var_b = (sbb as f64 / n - mu_b * mu_b).max(0.0);
    let cov_ab = sab as f64 / n - mu_a * mu_b;

    let num = (2.0 * mu_a * mu_b + c1) * (2.0 * cov_ab + c2);
    let den = (mu_a * mu_a + mu_b * mu_b + c1) * (var_a + var_b + c2);
    if den <= 1e-12 { 1.0 } else { num / den }
}

/// Computes 16x9 (144) block mean luma values for a grayscale view.
pub fn compute_block_luma_means(view: GrayImageView<'_>) -> [f32; GRID_BLOCKS] {
    let mut means = [0.0_f32; GRID_BLOCKS];
    if !view.is_valid() {
        return means;
    }
    let w = view.width as usize;
    let h = view.height as usize;

    for gy in 0..GRID_ROWS {
        let y0 = (gy * h) / GRID_ROWS;
        let y1 = (((gy + 1) * h) / GRID_ROWS).max(y0 + 1).min(h);
        for gx in 0..GRID_COLS {
            let x0 = (gx * w) / GRID_COLS;
            let x1 = (((gx + 1) * w) / GRID_COLS).max(x0 + 1).min(w);
            let mut sum: u64 = 0;
            let count = (y1 - y0) * (x1 - x0);
            for y in y0..y1 {
                let row = &view.luma[y * w + x0..y * w + x1];
                for &v in row {
                    sum += v as u64;
                }
            }
            means[gy * GRID_COLS + gx] = sum as f32 / count.max(1) as f32;
        }
    }
    means
}

/// Computes 16x9 per-block MAD and block mean delta between two grayscale views.
pub fn grid_block_metrics(
    a: GrayImageView<'_>,
    b: GrayImageView<'_>,
    block_mad_threshold: f32,
) -> GridDiffMetrics {
    let mut block_mads = [0.0_f32; GRID_BLOCKS];
    let mut block_mean_deltas = [0.0_f32; GRID_BLOCKS];
    let mut changed_block_indices = Vec::new();
    let mut max_block_mad = 0.0_f32;

    if !a.is_valid() || !b.is_valid() {
        return GridDiffMetrics {
            block_mads,
            block_mean_deltas,
            changed_blocks_count: 0,
            max_block_mad,
            changed_block_indices,
        };
    }

    let b_owned;
    let b_view = if a.width == b.width && a.height == b.height {
        b
    } else {
        b_owned = resample_luma_if_needed(b, a.width, a.height);
        b_owned.as_view()
    };

    let w = a.width as usize;
    let h = a.height as usize;

    for gy in 0..GRID_ROWS {
        let y0 = (gy * h) / GRID_ROWS;
        let y1 = (((gy + 1) * h) / GRID_ROWS).max(y0 + 1).min(h);
        for gx in 0..GRID_COLS {
            let x0 = (gx * w) / GRID_COLS;
            let x1 = (((gx + 1) * w) / GRID_COLS).max(x0 + 1).min(w);
            let count = ((y1 - y0) * (x1 - x0)).max(1) as f64;

            let mut sum_abs: u64 = 0;
            let mut sum_a: u64 = 0;
            let mut sum_b: u64 = 0;
            for y in y0..y1 {
                let row_off = y * w;
                let ra = &a.luma[row_off + x0..row_off + x1];
                let rb = &b_view.luma[row_off + x0..row_off + x1];
                for (&va, &vb) in ra.iter().zip(rb) {
                    sum_a += va as u64;
                    sum_b += vb as u64;
                    sum_abs += (va as i16 - vb as i16).unsigned_abs() as u64;
                }
            }

            let idx = gy * GRID_COLS + gx;
            let mad = (sum_abs as f64 / count) as f32;
            let mean_delta = ((sum_a as f64 - sum_b as f64).abs() / count) as f32;
            block_mads[idx] = mad;
            block_mean_deltas[idx] = mean_delta;
            if mad > max_block_mad {
                max_block_mad = mad;
            }
            if mad > block_mad_threshold {
                changed_block_indices.push(idx);
            }
        }
    }

    GridDiffMetrics {
        block_mads,
        block_mean_deltas,
        changed_blocks_count: changed_block_indices.len(),
        max_block_mad,
        changed_block_indices,
    }
}

#[inline]
fn raw_pixel_luma(data: &[u8], offset: usize, format: PixelFormat) -> u8 {
    match format {
        PixelFormat::Bgra8 => {
            let b = data[offset] as u32;
            let g = data[offset + 1] as u32;
            let r = data[offset + 2] as u32;
            ((77 * r + 150 * g + 29 * b) >> 8) as u8
        }
        PixelFormat::Rgba8 => {
            let r = data[offset] as u32;
            let g = data[offset + 1] as u32;
            let b = data[offset + 2] as u32;
            ((77 * r + 150 * g + 29 * b) >> 8) as u8
        }
    }
}

/// Evaluates local detail difference in full-resolution `RawImageFrame` across `changed_blocks`
/// (or all 144 blocks when `changed_blocks` is empty), ignoring small isolated cursor/laser spikes
/// within `cursor_ignore_radius_px`.
pub fn verify_high_res_detail(
    a: &RawImageFrame,
    b: &RawImageFrame,
    changed_blocks: &[usize],
    detail_threshold: f32,
    pixel_diff_eps: u8,
    cursor_ignore_radius_px: u32,
) -> HighResVerification {
    if !a.is_valid() || !b.is_valid() || a.width == 0 || a.height == 0 {
        return HighResVerification {
            max_block_detail_diff: 0.0,
            verified_changed_blocks: 0,
            has_substantive_change: false,
        };
    }

    if a.width != b.width || a.height != b.height {
        // Different ROI/window dimensions: box-downscale BOTH views to the smaller common size
        // (capped at 640px longest side) instead of nearest-neighbor upscaling the smaller frame.
        let target_w = a.width.min(b.width).max(1);
        let target_h = a.height.min(b.height).max(1);
        let max_side = target_w.max(target_h).min(640);
        let ga = GrayFrame::from_raw_downscaled(a, max_side).unwrap_or(GrayFrame {
            width: 0,
            height: 0,
            luma: Vec::new(),
        });
        let gb = GrayFrame::from_raw_downscaled(b, max_side).unwrap_or(GrayFrame {
            width: 0,
            height: 0,
            luma: Vec::new(),
        });
        return verify_gray_detail(
            ga.as_view(),
            gb.as_view(),
            changed_blocks,
            detail_threshold,
            pixel_diff_eps,
            cursor_ignore_radius_px,
        );
    }

    let w = a.width as usize;
    let h = a.height as usize;
    let eps = pixel_diff_eps as u16;
    let mut max_detail = 0.0_f32;
    let mut verified_blocks = 0usize;

    // Scale cursor radius modestly on >2.5K/4K HiDPI captures so 200% DPI cursors remain ignored
    // while keeping 720p/1080p glyph sensitivity untouched.
    let hi_dpi_scale = ((w.max(h) as f32) / 2560.0).clamp(1.0, 2.0);
    let effective_cursor_r = if cursor_ignore_radius_px > 0 {
        ((cursor_ignore_radius_px as f32) * hi_dpi_scale).round() as u32
    } else {
        0
    };
    let target_patch = ((32.0 * hi_dpi_scale).round() as usize).max(32);

    let all_blocks;
    let indices: &[usize] = if changed_blocks.is_empty() {
        all_blocks = (0..GRID_BLOCKS).collect::<Vec<_>>();
        &all_blocks
    } else {
        changed_blocks
    };

    for &idx in indices {
        if idx >= GRID_BLOCKS {
            continue;
        }
        let gx = idx % GRID_COLS;
        let gy = idx / GRID_COLS;
        let x0 = (gx * w) / GRID_COLS;
        let x1 = (((gx + 1) * w) / GRID_COLS).max(x0 + 1).min(w);
        let y0 = (gy * h) / GRID_ROWS;
        let y1 = (((gy + 1) * h) / GRID_ROWS).max(y0 + 1).min(h);
        let bw = x1 - x0;
        let bh = y1 - y0;

        // Extract block luma diffs and track bounding box of pixels exceeding pixel_diff_eps.
        let mut block_diffs = vec![0_u16; bw * bh];
        let mut changed_count = 0_u32;
        let mut min_x = bw;
        let mut max_x = 0usize;
        let mut min_y = bh;
        let mut max_y = 0usize;
        let mut sum_block_diff: u64 = 0;

        for dy in 0..bh {
            let row_base = (y0 + dy) * w;
            for dx in 0..bw {
                let px_off = (row_base + x0 + dx) * 4;
                let la = raw_pixel_luma(&a.data, px_off, a.format);
                let lb = raw_pixel_luma(&b.data, px_off, b.format);
                let diff = (la as i16 - lb as i16).unsigned_abs();
                sum_block_diff += diff as u64;
                if diff > eps {
                    block_diffs[dy * bw + dx] = diff;
                    changed_count += 1;
                    min_x = min_x.min(dx);
                    max_x = max_x.max(dx);
                    min_y = min_y.min(dy);
                    max_y = max_y.max(dy);
                }
            }
        }

        let detail = score_block_detail(
            &block_diffs,
            bw,
            bh,
            sum_block_diff,
            changed_count,
            min_x,
            max_x,
            min_y,
            max_y,
            effective_cursor_r,
            target_patch,
        );

        if detail > max_detail {
            max_detail = detail;
        }
        if detail > detail_threshold {
            verified_blocks += 1;
        }
    }

    HighResVerification {
        max_block_detail_diff: max_detail,
        verified_changed_blocks: verified_blocks,
        has_substantive_change: verified_blocks > 0,
    }
}

/// Fallback detail verification operating on `GrayImageView` when high-res payloads are unavailable.
pub fn verify_gray_detail(
    a: GrayImageView<'_>,
    b: GrayImageView<'_>,
    changed_blocks: &[usize],
    detail_threshold: f32,
    pixel_diff_eps: u8,
    cursor_ignore_radius_px: u32,
) -> HighResVerification {
    if !a.is_valid() || !b.is_valid() {
        return HighResVerification {
            max_block_detail_diff: 0.0,
            verified_changed_blocks: 0,
            has_substantive_change: false,
        };
    }

    let a_owned;
    let b_owned;
    let (a_view, b_view) = if a.width == b.width && a.height == b.height {
        (a, b)
    } else {
        // Always box-downscale to the smaller common dimensions instead of nearest-neighbor
        // upscaling the smaller view (which produces false edge residuals on sharp text).
        let common_w = a.width.min(b.width);
        let common_h = a.height.min(b.height);
        a_owned = resample_luma_if_needed(a, common_w, common_h);
        b_owned = resample_luma_if_needed(b, common_w, common_h);
        (a_owned.as_view(), b_owned.as_view())
    };
    if !a_view.is_valid() || !b_view.is_valid() {
        return HighResVerification {
            max_block_detail_diff: 0.0,
            verified_changed_blocks: 0,
            has_substantive_change: false,
        };
    }

    let w = a_view.width as usize;
    let h = a_view.height as usize;
    let eps = pixel_diff_eps as u16;
    let mut max_detail = 0.0_f32;
    let mut verified_blocks = 0usize;

    // Scale cursor radius and patch window proportionally to grayscale resolution.
    let max_dim = w.max(h);
    let (scaled_cursor_r, target_patch) = if max_dim <= 400 {
        (if cursor_ignore_radius_px > 0 { 2 } else { 0 }, 6usize)
    } else if max_dim <= 800 {
        (
            if cursor_ignore_radius_px > 0 {
                (cursor_ignore_radius_px / 2).max(2)
            } else {
                0
            },
            16usize,
        )
    } else if max_dim > 2560 {
        let hi_dpi_scale = ((max_dim as f32) / 2560.0).clamp(1.0, 2.0);
        let r = if cursor_ignore_radius_px > 0 {
            ((cursor_ignore_radius_px as f32) * hi_dpi_scale).round() as u32
        } else {
            0
        };
        (r, ((32.0 * hi_dpi_scale).round() as usize).max(32))
    } else {
        (cursor_ignore_radius_px, 32usize)
    };

    let all_blocks;
    let indices: &[usize] = if changed_blocks.is_empty() {
        all_blocks = (0..GRID_BLOCKS).collect::<Vec<_>>();
        &all_blocks
    } else {
        changed_blocks
    };

    for &idx in indices {
        if idx >= GRID_BLOCKS {
            continue;
        }
        let gx = idx % GRID_COLS;
        let gy = idx / GRID_COLS;
        let x0 = (gx * w) / GRID_COLS;
        let x1 = (((gx + 1) * w) / GRID_COLS).max(x0 + 1).min(w);
        let y0 = (gy * h) / GRID_ROWS;
        let y1 = (((gy + 1) * h) / GRID_ROWS).max(y0 + 1).min(h);
        let bw = x1 - x0;
        let bh = y1 - y0;

        let mut block_diffs = vec![0_u16; bw * bh];
        let mut changed_count = 0_u32;
        let mut min_x = bw;
        let mut max_x = 0usize;
        let mut min_y = bh;
        let mut max_y = 0usize;
        let mut sum_block_diff: u64 = 0;

        for dy in 0..bh {
            let row_base = (y0 + dy) * w + x0;
            for dx in 0..bw {
                let la = a_view.luma[row_base + dx];
                let lb = b_view.luma[row_base + dx];
                let diff = (la as i16 - lb as i16).unsigned_abs();
                sum_block_diff += diff as u64;
                if diff > eps {
                    block_diffs[dy * bw + dx] = diff;
                    changed_count += 1;
                    min_x = min_x.min(dx);
                    max_x = max_x.max(dx);
                    min_y = min_y.min(dy);
                    max_y = max_y.max(dy);
                }
            }
        }

        let detail = score_block_detail(
            &block_diffs,
            bw,
            bh,
            sum_block_diff,
            changed_count,
            min_x,
            max_x,
            min_y,
            max_y,
            scaled_cursor_r,
            target_patch,
        );

        if detail > max_detail {
            max_detail = detail;
        }
        if detail > detail_threshold {
            verified_blocks += 1;
        }
    }

    HighResVerification {
        max_block_detail_diff: max_detail,
        verified_changed_blocks: verified_blocks,
        has_substantive_change: verified_blocks > 0,
    }
}

#[allow(clippy::too_many_arguments)]
fn score_block_detail(
    block_diffs: &[u16],
    bw: usize,
    bh: usize,
    sum_block_diff: u64,
    changed_count: u32,
    min_x: usize,
    max_x: usize,
    min_y: usize,
    max_y: usize,
    cursor_ignore_radius_px: u32,
    target_patch: usize,
) -> f32 {
    if changed_count == 0 {
        return 0.0;
    }

    // Suppress tiny localized cursor / laser-pointer spikes (either a single spot <= r x r,
    // or two well-separated <= r x r spots when a cursor jumps from position A to position B
    // within the same grid block).
    if cursor_ignore_radius_px > 0 {
        let bbox_w = (max_x - min_x + 1) as u32;
        let bbox_h = (max_y - min_y + 1) as u32;
        let single_spot_cap = if cursor_ignore_radius_px <= 2 {
            4
        } else {
            cursor_ignore_radius_px.saturating_mul(cursor_ignore_radius_px)
        };
        if bbox_w <= cursor_ignore_radius_px
            && bbox_h <= cursor_ignore_radius_px
            && changed_count <= single_spot_cap
        {
            return 0.0;
        }
        if cursor_ignore_radius_px >= 4
            && changed_count <= single_spot_cap.saturating_mul(2)
            && is_two_separated_cursor_clusters(block_diffs, bw, bh, cursor_ignore_radius_px)
        {
            return 0.0;
        }
    }

    let full_block_mad = sum_block_diff as f32 / (bw * bh).max(1) as f32;
    let pw = bw.min(target_patch).max(1);
    let ph = bh.min(target_patch).max(1);
    let step_x = (pw / 2).max(1);
    let step_y = (ph / 2).max(1);

    let mut max_patch_mad = full_block_mad;
    let mut y = 0;
    loop {
        let py0 = y.min(bh - ph);
        let mut x = 0;
        loop {
            let px0 = x.min(bw - pw);
            let mut sum: u64 = 0;
            for row in py0..py0 + ph {
                let slice = &block_diffs[row * bw + px0..row * bw + px0 + pw];
                for &d in slice {
                    sum += d as u64;
                }
            }
            let patch_mad = sum as f32 / (pw * ph) as f32;
            if patch_mad > max_patch_mad {
                max_patch_mad = patch_mad;
            }
            if px0 + pw >= bw {
                break;
            }
            x += step_x;
        }
        if py0 + ph >= bh {
            break;
        }
        y += step_y;
    }

    max_patch_mad
}

fn is_two_separated_cursor_clusters(
    block_diffs: &[u16],
    bw: usize,
    bh: usize,
    radius_px: u32,
) -> bool {
    // Label 8-connected components of nonzero diffs (plus 1px bridge tolerance inside a single
    // cursor shape) so short cursor hops within `<= r` px are never merged into Cluster 1.
    let r = radius_px as usize;
    let total = bw * bh;
    let mut visited = vec![false; total];
    let mut queue = Vec::new();
    let mut boxes: Vec<(usize, usize, usize, usize)> = Vec::new();

    for sy in 0..bh {
        for sx in 0..bw {
            let start = sy * bw + sx;
            if block_diffs[start] == 0 || visited[start] {
                continue;
            }
            if boxes.len() >= 2 {
                // More than 2 distinct clusters -> not a simple cursor jump.
                return false;
            }
            visited[start] = true;
            queue.clear();
            queue.push((sx, sy));
            let (mut min_x, mut max_x, mut min_y, mut max_y) = (sx, sx, sy, sy);
            let mut head = 0usize;
            while head < queue.len() {
                let (cx, cy) = queue[head];
                head += 1;
                min_x = min_x.min(cx);
                max_x = max_x.max(cx);
                min_y = min_y.min(cy);
                max_y = max_y.max(cy);
                if (max_x - min_x + 1) > r || (max_y - min_y + 1) > r {
                    return false;
                }
                let y_lo = cy.saturating_sub(1);
                let y_hi = (cy + 1).min(bh - 1);
                let x_lo = cx.saturating_sub(1);
                let x_hi = (cx + 1).min(bw - 1);
                for ny in y_lo..=y_hi {
                    let nrow = ny * bw;
                    for nx in x_lo..=x_hi {
                        let nidx = nrow + nx;
                        if block_diffs[nidx] > 0 && !visited[nidx] {
                            visited[nidx] = true;
                            queue.push((nx, ny));
                        }
                    }
                }
            }
            boxes.push((min_x, max_x, min_y, max_y));
        }
    }

    match boxes.as_slice() {
        [] | [_] => true,
        [
            (c1_min_x, c1_max_x, c1_min_y, c1_max_y),
            (c2_min_x, c2_max_x, c2_min_y, c2_max_y),
        ] => {
            // Require a clear spatial gap (>= 4 px) between the two clusters so a single tall or
            // wide glyph with a tiny anti-aliasing break is never misclassified as two cursors.
            let gap_x = if *c2_min_x > *c1_max_x {
                *c2_min_x - *c1_max_x - 1
            } else {
                c1_min_x.saturating_sub(*c2_max_x + 1)
            };
            let gap_y = if *c2_min_y > *c1_max_y {
                *c2_min_y - *c1_max_y - 1
            } else {
                c1_min_y.saturating_sub(*c2_max_y + 1)
            };
            gap_x >= 4 || gap_y >= 4
        }
        _ => false,
    }
}
