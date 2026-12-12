use meeting_capture::adapters::{MeetingAppAdapter, TencentMeetingAdapter};
use meeting_capture::session::SessionManager;
use meeting_capture::vision::{
    DedupDecision, DedupLevel, Deduplicator, DetectorAction, GrayFrame, LowResFrame,
    RegionDetector, SlideCandidate, SlideDetector, blake3_hex_bytes, compute_block_luma_means,
    compute_phash,
};
use meeting_capture::{
    AppConfig, AppKind, CaptureMode, CaptureReason, CaptureStatus, NormalizedRoi, PixelFormat,
    PixelSize, RawImageFrame, ReappearanceEvent, RegionProposal, RoiSource, SlideRecord,
    VisionThresholds,
};
use std::path::PathBuf;
use std::time::{Instant, SystemTime, UNIX_EPOCH};

struct TempTestDir {
    path: PathBuf,
}

impl TempTestDir {
    fn new(label: &str) -> Self {
        let nanos = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .map(|d| d.as_nanos())
            .unwrap_or(0);
        let path = std::env::temp_dir().join(format!(
            "mc_synth_suite_{}_{}_{}",
            label,
            std::process::id(),
            nanos
        ));
        let _ = std::fs::remove_dir_all(&path);
        std::fs::create_dir_all(&path).expect("create temp test dir");
        Self { path }
    }
}

impl Drop for TempTestDir {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.path);
    }
}

// ============================================================================
// Synthetic Crisp Slide Renderer (1280x720 & 1920x1080)
// ============================================================================

#[derive(Clone, Copy)]
struct Rgb(u8, u8, u8);

struct Canvas {
    width: u32,
    height: u32,
    format: PixelFormat,
    data: Vec<u8>,
}

impl Canvas {
    fn new_solid(width: u32, height: u32, bg: Rgb, format: PixelFormat) -> Self {
        let mut data = vec![0u8; (width * height * 4) as usize];
        for px in data.as_chunks_mut::<4>().0 {
            match format {
                PixelFormat::Bgra8 => {
                    px[0] = bg.2;
                    px[1] = bg.1;
                    px[2] = bg.0;
                    px[3] = 255;
                }
                PixelFormat::Rgba8 => {
                    px[0] = bg.0;
                    px[1] = bg.1;
                    px[2] = bg.2;
                    px[3] = 255;
                }
            }
        }
        Self {
            width,
            height,
            format,
            data,
        }
    }

    #[inline]
    fn set_pixel(&mut self, x: u32, y: u32, c: Rgb) {
        if x >= self.width || y >= self.height {
            return;
        }
        let idx = ((y * self.width + x) * 4) as usize;
        match self.format {
            PixelFormat::Bgra8 => {
                self.data[idx] = c.2;
                self.data[idx + 1] = c.1;
                self.data[idx + 2] = c.0;
                self.data[idx + 3] = 255;
            }
            PixelFormat::Rgba8 => {
                self.data[idx] = c.0;
                self.data[idx + 1] = c.1;
                self.data[idx + 2] = c.2;
                self.data[idx + 3] = 255;
            }
        }
    }

    fn fill_rect(&mut self, x0: u32, y0: u32, rw: u32, rh: u32, c: Rgb) {
        let x1 = (x0.saturating_add(rw)).min(self.width);
        let y1 = (y0.saturating_add(rh)).min(self.height);
        for y in y0..y1 {
            for x in x0..x1 {
                self.set_pixel(x, y, c);
            }
        }
    }

    fn stroke_rect(&mut self, x0: u32, y0: u32, rw: u32, rh: u32, thickness: u32, c: Rgb) {
        if rw == 0 || rh == 0 || thickness == 0 {
            return;
        }
        let t = thickness.min(rw).min(rh);
        self.fill_rect(x0, y0, rw, t, c);
        self.fill_rect(x0, y0 + rh - t, rw, t, c);
        self.fill_rect(x0, y0, t, rh, c);
        self.fill_rect(x0 + rw - t, y0, t, rh, c);
    }

    fn draw_char(&mut self, x0: u32, y0: u32, ch: char, scale: u32, c: Rgb) {
        let glyph = glyph_5x7(ch);
        for (row, bits) in glyph.iter().enumerate() {
            for col in 0..5u32 {
                if (bits >> (4 - col)) & 1 == 1 {
                    self.fill_rect(x0 + col * scale, y0 + row as u32 * scale, scale, scale, c);
                }
            }
        }
    }

    fn draw_text(&mut self, x0: u32, y0: u32, text: &str, scale: u32, c: Rgb) {
        let step = 6 * scale;
        for (i, ch) in text.chars().enumerate() {
            self.draw_char(x0 + (i as u32) * step, y0, ch, scale, c);
        }
    }

    fn into_raw(self) -> RawImageFrame {
        RawImageFrame {
            width: self.width,
            height: self.height,
            format: self.format,
            data: self.data,
        }
    }
}

fn glyph_5x7(ch: char) -> [u8; 7] {
    match ch.to_ascii_uppercase() {
        '0' => [0x0E, 0x11, 0x13, 0x15, 0x19, 0x11, 0x0E],
        '1' => [0x04, 0x0C, 0x04, 0x04, 0x04, 0x04, 0x0E],
        '2' => [0x0E, 0x11, 0x01, 0x02, 0x04, 0x08, 0x1F],
        '3' => [0x1F, 0x02, 0x04, 0x02, 0x01, 0x11, 0x0E],
        '4' => [0x02, 0x06, 0x0A, 0x12, 0x1F, 0x02, 0x02],
        '5' => [0x1F, 0x10, 0x1E, 0x01, 0x01, 0x11, 0x0E],
        '6' => [0x06, 0x08, 0x10, 0x1E, 0x11, 0x11, 0x0E],
        '7' => [0x1F, 0x01, 0x02, 0x04, 0x08, 0x08, 0x08],
        '8' => [0x0E, 0x11, 0x11, 0x0E, 0x11, 0x11, 0x0E],
        '9' => [0x0E, 0x11, 0x11, 0x0F, 0x01, 0x02, 0x0C],
        'A' => [0x0E, 0x11, 0x11, 0x1F, 0x11, 0x11, 0x11],
        'B' => [0x1E, 0x11, 0x11, 0x1E, 0x11, 0x11, 0x1E],
        'C' => [0x0E, 0x11, 0x10, 0x10, 0x10, 0x11, 0x0E],
        'D' => [0x1C, 0x12, 0x11, 0x11, 0x11, 0x12, 0x1C],
        'E' => [0x1F, 0x10, 0x10, 0x1E, 0x10, 0x10, 0x1F],
        'F' => [0x1F, 0x10, 0x10, 0x1E, 0x10, 0x10, 0x10],
        'G' => [0x0E, 0x11, 0x10, 0x17, 0x11, 0x11, 0x0F],
        'H' => [0x11, 0x11, 0x11, 0x1F, 0x11, 0x11, 0x11],
        'I' => [0x0E, 0x04, 0x04, 0x04, 0x04, 0x04, 0x0E],
        'J' => [0x07, 0x02, 0x02, 0x02, 0x02, 0x12, 0x0C],
        'K' => [0x11, 0x12, 0x14, 0x18, 0x14, 0x12, 0x11],
        'L' => [0x10, 0x10, 0x10, 0x10, 0x10, 0x10, 0x1F],
        'M' => [0x11, 0x1B, 0x15, 0x15, 0x11, 0x11, 0x11],
        'N' => [0x11, 0x19, 0x15, 0x13, 0x11, 0x11, 0x11],
        'O' => [0x0E, 0x11, 0x11, 0x11, 0x11, 0x11, 0x0E],
        'P' => [0x1E, 0x11, 0x11, 0x1E, 0x10, 0x10, 0x10],
        'Q' => [0x0E, 0x11, 0x11, 0x11, 0x15, 0x12, 0x0D],
        'R' => [0x1E, 0x11, 0x11, 0x1E, 0x14, 0x12, 0x11],
        'S' => [0x0F, 0x10, 0x10, 0x0E, 0x01, 0x01, 0x1E],
        'T' => [0x1F, 0x04, 0x04, 0x04, 0x04, 0x04, 0x04],
        'U' => [0x11, 0x11, 0x11, 0x11, 0x11, 0x11, 0x0E],
        'V' => [0x11, 0x11, 0x11, 0x11, 0x11, 0x0A, 0x04],
        'W' => [0x11, 0x11, 0x11, 0x15, 0x15, 0x1B, 0x11],
        'X' => [0x11, 0x11, 0x0A, 0x04, 0x0A, 0x11, 0x11],
        'Y' => [0x11, 0x11, 0x0A, 0x04, 0x04, 0x04, 0x04],
        'Z' => [0x1F, 0x01, 0x02, 0x04, 0x08, 0x10, 0x1F],
        ':' => [0x00, 0x0C, 0x0C, 0x00, 0x0C, 0x0C, 0x00],
        '.' => [0x00, 0x00, 0x00, 0x00, 0x00, 0x0C, 0x0C],
        '-' => [0x00, 0x00, 0x00, 0x1F, 0x00, 0x00, 0x00],
        '$' => [0x04, 0x0F, 0x14, 0x0E, 0x05, 0x1E, 0x04],
        '%' => [0x18, 0x19, 0x02, 0x04, 0x08, 0x13, 0x03],
        '+' => [0x00, 0x04, 0x04, 0x1F, 0x04, 0x04, 0x00],
        _ => [0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00],
    }
}

/// Renders a crisp synthetic slide at `w x h` with distinct background palette, header,
/// bullets, table, chart, and corner watermark keyed by `slide_seq`.
fn render_deck_slide(w: u32, h: u32, slide_seq: usize) -> RawImageFrame {
    let palettes = [
        (Rgb(246, 248, 252), Rgb(24, 58, 114), Rgb(32, 128, 210)),
        (Rgb(252, 249, 242), Rgb(120, 48, 28), Rgb(218, 118, 42)),
        (Rgb(240, 249, 244), Rgb(18, 92, 68), Rgb(42, 168, 118)),
        (Rgb(245, 242, 252), Rgb(74, 34, 112), Rgb(142, 72, 202)),
        (Rgb(236, 244, 250), Rgb(20, 74, 96), Rgb(230, 96, 64)),
        (Rgb(250, 244, 248), Rgb(108, 24, 62), Rgb(192, 62, 118)),
        (Rgb(242, 246, 238), Rgb(54, 82, 24), Rgb(122, 168, 42)),
    ];
    let (bg, header_col, accent_col) = palettes[slide_seq % palettes.len()];
    let mut c = Canvas::new_solid(w, h, bg, PixelFormat::Bgra8);

    // Header band (20% height so it represents slide content rather than a thin meeting top bar)
    let header_h = h / 5;
    c.fill_rect(0, 0, w, header_h, header_col);
    c.draw_text(
        w / 20,
        header_h / 3,
        &format!("SLIDE {:03} ARCHITECTURE REVIEW", slide_seq + 1),
        (w / 320).max(2),
        Rgb(250, 250, 250),
    );

    // Layout varies strongly with slide_seq so every consecutive flip has distinct macro structure.
    let layout = slide_seq % 5;
    let body_y = header_h + h / 16;
    let scale = (w / 320).max(2);

    match layout {
        0 => {
            // Left bullets + right bar chart
            for b in 0..4u32 {
                let by = body_y + b * (h / 7);
                c.fill_rect(w / 16, by + 6, 16, 16, accent_col);
                c.fill_rect(w / 12, by, w * 4 / 10, h / 24, Rgb(45, 55, 70));
            }
            let chart_x = w * 9 / 16;
            c.stroke_rect(chart_x, body_y, w * 6 / 16, h * 9 / 16, 3, header_col);
            for i in 0..4u32 {
                let bh = ((slide_seq as u32 * 37 + i * 53) % (h * 6 / 16)) + h / 12;
                let bx = chart_x + w / 32 + i * (w / 12);
                let by = body_y + h * 9 / 16 - bh - 12;
                c.fill_rect(bx, by, w / 16, bh, accent_col);
            }
        }
        1 => {
            // Full-width data table
            let tx = w / 12;
            let tw = w * 10 / 12;
            let row_h = h / 10;
            c.fill_rect(tx, body_y, tw, row_h, accent_col);
            for r in 1..6u32 {
                let ry = body_y + r * row_h;
                let row_col = if r % 2 == 0 {
                    Rgb(220, 228, 238)
                } else {
                    Rgb(200, 212, 226)
                };
                c.fill_rect(tx, ry, tw, row_h - 4, row_col);
                c.draw_text(
                    tx + 20,
                    ry + 12,
                    &format!("ROW {} VAL {}", r, (slide_seq * 13 + r as usize * 7) % 999),
                    scale,
                    Rgb(25, 30, 40),
                );
            }
        }
        2 => {
            // Two big comparison cards
            let card_w = w * 5 / 12;
            let card_h = h * 5 / 8;
            c.fill_rect(w / 16, body_y, card_w, card_h, Rgb(226, 234, 246));
            c.stroke_rect(w / 16, body_y, card_w, card_h, 4, accent_col);
            c.fill_rect(w * 9 / 16, body_y, card_w - w / 20, card_h, header_col);
            c.draw_text(
                w * 10 / 16,
                body_y + h / 6,
                &format!("KPI {}", (slide_seq + 1) * 19),
                scale + 1,
                Rgb(250, 250, 250),
            );
        }
        3 => {
            // Large center hero banner + bottom metrics strip
            c.fill_rect(w / 10, body_y, w * 8 / 10, h * 3 / 8, header_col);
            c.draw_text(
                w / 7,
                body_y + h / 8,
                &format!("SECTION {}", slide_seq + 1),
                scale + 2,
                Rgb(255, 225, 90),
            );
            let strip_y = body_y + h * 7 / 16;
            for k in 0..3u32 {
                c.fill_rect(w / 10 + k * (w * 3 / 10), strip_y, w / 5, h / 6, accent_col);
            }
        }
        _ => {
            // Diagram boxes + horizontal bars at shifted positions
            let shift = ((slide_seq % 4) as u32) * (w / 24);
            c.fill_rect(w / 14 + shift, body_y, w / 4, h / 3, accent_col);
            c.fill_rect(w / 2 - shift / 2, body_y + h / 8, w / 3, h / 3, header_col);
            c.fill_rect(w / 8, body_y + h / 2, w * 3 / 4, h / 8, Rgb(60, 70, 85));
        }
    }

    // Top-right corner watermark & slide-number badge near top edge (must never be clipped)
    c.draw_text(
        w * 82 / 100,
        4,
        "CONFIDENTIAL",
        (w / 640).max(1),
        Rgb(235, 235, 235),
    );
    c.into_raw()
}

/// Renders a financial template slide used for testing subtle local edits (digits, text, table, chart).
fn render_template_slide(
    w: u32,
    h: u32,
    digit_str: &str,
    summary_word: &str,
    extra_table_row: bool,
    bar3_height_pct: u32,
) -> RawImageFrame {
    let mut c = Canvas::new_solid(w, h, Rgb(248, 250, 252), PixelFormat::Bgra8);
    // Header
    c.fill_rect(0, 0, w, h / 8, Rgb(24, 52, 98));
    c.draw_text(w / 20, h / 28, "Q4 FINANCIAL REPORT", 4, Rgb(255, 255, 255));

    // Left table
    let tx = w / 16;
    let ty = h / 5;
    let tw = w * 7 / 16;
    let row_h = h / 11;
    c.fill_rect(tx, ty, tw, row_h, Rgb(42, 92, 168));
    c.draw_text(tx + 16, ty + 16, "METRIC", 3, Rgb(255, 255, 255));

    let rows = if extra_table_row { 4 } else { 3 };
    for r in 1..=rows {
        let ry = ty + r * row_h;
        c.fill_rect(tx, ry, tw, row_h - 4, Rgb(225, 232, 242));
        c.stroke_rect(tx, ry, tw, row_h - 4, 2, Rgb(170, 185, 205));
        if r == 1 {
            c.draw_text(tx + 16, ry + 14, digit_str, 4, Rgb(20, 24, 30));
        } else if r == 2 {
            c.draw_text(tx + 16, ry + 14, summary_word, 4, Rgb(20, 24, 30));
        } else if r == 3 {
            c.draw_text(tx + 16, ry + 14, "MARGIN 34%", 4, Rgb(20, 24, 30));
        } else {
            c.fill_rect(tx + 6, ry + 6, tw - 12, row_h - 16, Rgb(35, 78, 140));
            c.draw_text(tx + 16, ry + 14, "NEW ROW +18%", 4, Rgb(255, 255, 255));
        }
    }

    // Right bar chart
    let cx = w * 9 / 16;
    let cy = h / 5;
    let cw = w * 6 / 16;
    let ch = h * 5 / 8;
    c.stroke_rect(cx, cy, cw, ch, 3, Rgb(30, 50, 80));
    let heights = [35u32, 55u32, bar3_height_pct, 75u32];
    for (i, &pct) in heights.iter().enumerate() {
        let bh = (ch - 40) * pct / 100;
        let bx = cx + 28 + (i as u32) * (cw / 4 - 8);
        let by = cy + ch - 20 - bh;
        c.fill_rect(bx, by, cw / 6, bh, Rgb(36, 130, 210));
    }

    c.into_raw()
}

fn overlay_rect(
    frame: &RawImageFrame,
    x0: u32,
    y0: u32,
    rw: u32,
    rh: u32,
    c: Rgb,
) -> RawImageFrame {
    let mut out = frame.clone();
    let x1 = (x0 + rw).min(out.width);
    let y1 = (y0 + rh).min(out.height);
    for y in y0..y1 {
        for x in x0..x1 {
            let idx = ((y * out.width + x) * 4) as usize;
            match out.format {
                PixelFormat::Bgra8 => {
                    out.data[idx] = c.2;
                    out.data[idx + 1] = c.1;
                    out.data[idx + 2] = c.0;
                    out.data[idx + 3] = 255;
                }
                PixelFormat::Rgba8 => {
                    out.data[idx] = c.0;
                    out.data[idx + 1] = c.1;
                    out.data[idx + 2] = c.2;
                    out.data[idx + 3] = 255;
                }
            }
        }
    }
    out
}

fn process_candidate_through_dedup(
    cand: &SlideCandidate,
    dedup: &mut Deduplicator,
    thresholds: &VisionThresholds,
    is_manual: bool,
    manual_bypass: bool,
) -> DedupDecision {
    let fp = cand.to_fingerprint_input();
    dedup.check_and_register(&fp, thresholds, true, manual_bypass, is_manual)
}

fn extract_candidates(actions: Vec<DetectorAction>) -> Vec<SlideCandidate> {
    actions
        .into_iter()
        .filter_map(|a| match a {
            DetectorAction::CandidateReady(c) => Some(c),
            _ => None,
        })
        .collect()
}

// ============================================================================
// Scenario (a): >= 100 Normal Slide Flips + Static Frames + Latency Gate
// ============================================================================

#[test]
fn ac3_a_normal_slide_flips_accuracy_false_positives_and_p95_latency() {
    let tmp = TempTestDir::new("ac3_a");
    let config = AppConfig::default();
    let mut region_det = RegionDetector::with_thresholds(&config.vision_thresholds);
    let mut slide_det = SlideDetector::from_config(&config);
    let mut dedup = Deduplicator::new();
    let mut session_mgr = SessionManager::new(&tmp.path);
    session_mgr
        .create_session(
            "AC3 Accuracy Benchmark",
            AppKind::TencentMeeting,
            NormalizedRoi::full(),
        )
        .unwrap();

    let total_transitions = 105usize;
    let static_frames_per_slide = 8usize;
    let frame_step_ms = 250u64;
    let mut now_ms = 0u64;

    let mut true_captures = 0usize;
    let mut false_positives = 0usize;
    let mut total_static_frames = 0usize;
    let mut save_latencies_ms: Vec<f64> = Vec::with_capacity(total_transitions);

    for slide_idx in 0..total_transitions {
        let hr = render_deck_slide(1280, 720, slide_idx);
        let lr = LowResFrame::from_raw(&hr, now_ms, 320).unwrap();
        let region = region_det.detect_region(
            &lr.as_gray_view(),
            PixelSize {
                width: hr.width,
                height: hr.height,
            },
            CaptureMode::Smart,
            None,
            None,
        );

        let flip_started = Instant::now();
        let mut captured_this_slide = false;

        let acts = slide_det.on_frame(&lr, region.roi, region.source, Some(&hr));
        for cand in extract_candidates(acts) {
            if let DedupDecision::AcceptNew { slide_id } = process_candidate_through_dedup(
                &cand,
                &mut dedup,
                &config.vision_thresholds,
                false,
                true,
            ) {
                let save_frame = cand.high_res.as_ref().unwrap();
                let record = SlideRecord {
                    slide_id,
                    index: 0,
                    filename: String::new(),
                    thumbnail_filename: String::new(),
                    width: save_frame.width,
                    height: save_frame.height,
                    captured_at_utc: "2026-12-10T08:00:00Z".into(),
                    captured_mono_ms: cand.mono_ms,
                    blake3_hex: cand.blake3_hex.clone(),
                    phash: cand.phash,
                    capture_reason: cand.reason,
                    roi_used: cand.roi_used,
                    roi_source: cand.roi_source,
                    audio_offset_ms: None,
                    reappearances: Vec::new(),
                };
                session_mgr.append_slide(record, save_frame).unwrap();
                save_latencies_ms.push(flip_started.elapsed().as_secs_f64() * 1000.0);
                true_captures += 1;
                captured_this_slide = true;
            }
        }

        // Simulate static frames across >= stability_wait_ms (4 * 250ms = 1000ms)
        for _ in 0..static_frames_per_slide {
            now_ms += frame_step_ms;
            let mut static_lr = lr.clone();
            static_lr.mono_ms = now_ms;
            let static_region = region_det.detect_region(
                &static_lr.as_gray_view(),
                PixelSize {
                    width: hr.width,
                    height: hr.height,
                },
                CaptureMode::Smart,
                None,
                None,
            );
            let t_start = Instant::now();
            let static_acts = slide_det.on_frame(
                &static_lr,
                static_region.roi,
                static_region.source,
                Some(&hr),
            );
            let cands = extract_candidates(static_acts);
            if !captured_this_slide {
                if let Some(cand) = cands.first()
                    && let DedupDecision::AcceptNew { slide_id } = process_candidate_through_dedup(
                        cand,
                        &mut dedup,
                        &config.vision_thresholds,
                        false,
                        true,
                    )
                {
                    let save_frame = cand.high_res.as_ref().unwrap();
                    let record = SlideRecord {
                        slide_id,
                        index: 0,
                        filename: String::new(),
                        thumbnail_filename: String::new(),
                        width: save_frame.width,
                        height: save_frame.height,
                        captured_at_utc: "2026-12-10T08:00:00Z".into(),
                        captured_mono_ms: cand.mono_ms,
                        blake3_hex: cand.blake3_hex.clone(),
                        phash: cand.phash,
                        capture_reason: cand.reason,
                        roi_used: cand.roi_used,
                        roi_source: cand.roi_source,
                        audio_offset_ms: None,
                        reappearances: Vec::new(),
                    };
                    session_mgr.append_slide(record, save_frame).unwrap();
                    save_latencies_ms.push(t_start.elapsed().as_secs_f64() * 1000.0);
                    true_captures += 1;
                    captured_this_slide = true;
                }
            } else {
                total_static_frames += 1;
                for cand in cands {
                    if let DedupDecision::AcceptNew { .. } = process_candidate_through_dedup(
                        &cand,
                        &mut dedup,
                        &config.vision_thresholds,
                        false,
                        true,
                    ) {
                        false_positives += 1;
                    }
                }
            }
        }
        now_ms += frame_step_ms;
    }

    let recognition_rate = true_captures as f64 / total_transitions as f64;
    let fp_rate = false_positives as f64 / total_static_frames.max(1) as f64;

    save_latencies_ms.sort_by(|a, b| a.total_cmp(b));
    let p50_ms = save_latencies_ms[save_latencies_ms.len() / 2];
    let p95_idx = ((save_latencies_ms.len() as f64 * 0.95).ceil() as usize)
        .saturating_sub(1)
        .min(save_latencies_ms.len() - 1);
    let p95_ms = save_latencies_ms[p95_idx];
    let max_ms = *save_latencies_ms.last().unwrap_or(&0.0);

    println!(
        "[BASELINE] ac3_a: recognized={true_captures}/{total_transitions} ({:.2}%), static_fp={false_positives}/{total_static_frames} ({:.3}%), save_latency_ms(p50={p50_ms:.2}, p95={p95_ms:.2}, max={max_ms:.2})",
        recognition_rate * 100.0,
        fp_rate * 100.0
    );

    assert!(
        recognition_rate >= 0.99,
        "Slide flip recognition rate {recognition_rate:.4} < 0.99 ({true_captures}/{total_transitions})"
    );
    assert!(
        fp_rate <= 0.01,
        "Static page false positive rate {fp_rate:.4} > 0.01 ({false_positives}/{total_static_frames})"
    );
    assert!(
        p95_ms <= 2000.0,
        "P95 save latency {p95_ms:.2} ms exceeded 2000 ms"
    );
    assert_eq!(
        session_mgr.active_session().unwrap().manifest.slides.len(),
        true_captures
    );
}

// ============================================================================
// Scenario (b): Single Digit / Single Text / Table Row / Chart Edits
// ============================================================================

#[test]
fn ac3_b_subtle_digit_text_table_and_chart_edits_preserved() {
    let thresholds = VisionThresholds::default();

    // 1) HighSensitivity catches single-digit edit (1 block) & Deduplicator preserves it.
    let mut det_hs = SlideDetector::new(
        CaptureMode::HighSensitivity,
        800,
        thresholds.clone(),
        3,
        32 * 1024 * 1024,
    );
    let mut dedup_hs = Deduplicator::new();
    let roi = NormalizedRoi::full();

    let base = render_template_slide(1280, 720, "REV $121", "GROWTH", false, 50);
    let _ = det_hs.on_frame(
        &LowResFrame::from_raw(&base, 0, 320).unwrap(),
        roi,
        RoiSource::FullFrameFallback,
        Some(&base),
    );
    let c0 = extract_candidates(det_hs.tick(800, None));
    assert_eq!(c0.len(), 1);
    assert!(matches!(
        process_candidate_through_dedup(&c0[0], &mut dedup_hs, &thresholds, false, true),
        DedupDecision::AcceptNew { slide_id: 1 }
    ));

    // Change a single digit ("121" -> "128")
    let digit_edit = render_template_slide(1280, 720, "REV $128", "GROWTH", false, 50);
    let lr_digit = LowResFrame::from_raw(&digit_edit, 1000, 320).unwrap();
    let _ = det_hs.on_frame(
        &lr_digit,
        roi,
        RoiSource::FullFrameFallback,
        Some(&digit_edit),
    );
    let c_digit = extract_candidates(det_hs.tick(1800, None));
    assert_eq!(
        c_digit.len(),
        1,
        "Single digit edit must be detected by SlideDetector"
    );
    assert!(
        matches!(
            process_candidate_through_dedup(&c_digit[0], &mut dedup_hs, &thresholds, false, true),
            DedupDecision::AcceptNew { slide_id: 2 }
        ),
        "Single digit edit must NOT be collapsed by Deduplicator Level 2"
    );

    // 2) Smart mode catches single text word edit, table row addition, and chart bar update.
    let mut det_smart = SlideDetector::new(
        CaptureMode::Smart,
        800,
        thresholds.clone(),
        3,
        32 * 1024 * 1024,
    );
    let mut dedup_smart = Deduplicator::new();

    let _ = det_smart.on_frame(
        &LowResFrame::from_raw(&base, 0, 320).unwrap(),
        roi,
        RoiSource::FullFrameFallback,
        Some(&base),
    );
    let base_c = extract_candidates(det_smart.tick(800, None));
    assert_eq!(base_c.len(), 1);
    assert!(matches!(
        process_candidate_through_dedup(&base_c[0], &mut dedup_smart, &thresholds, false, true),
        DedupDecision::AcceptNew { slide_id: 1 }
    ));

    // Single text change ("GROWTH" -> "STABLE")
    let text_edit = render_template_slide(1280, 720, "REV $121", "STABLE", false, 50);
    let _ = det_smart.on_frame(
        &LowResFrame::from_raw(&text_edit, 1000, 320).unwrap(),
        roi,
        RoiSource::FullFrameFallback,
        Some(&text_edit),
    );
    let _ = det_smart.on_frame(
        &LowResFrame::from_raw(&text_edit, 1250, 320).unwrap(),
        roi,
        RoiSource::FullFrameFallback,
        Some(&text_edit),
    );
    let c_text = extract_candidates(det_smart.tick(1850, None));
    assert_eq!(c_text.len(), 1, "Single text edit must be captured");
    assert!(matches!(
        process_candidate_through_dedup(&c_text[0], &mut dedup_smart, &thresholds, false, true),
        DedupDecision::AcceptNew { slide_id: 2 }
    ));

    // Table row added
    let table_edit = render_template_slide(1280, 720, "REV $121", "STABLE", true, 50);
    let _ = det_smart.on_frame(
        &LowResFrame::from_raw(&table_edit, 2200, 320).unwrap(),
        roi,
        RoiSource::FullFrameFallback,
        Some(&table_edit),
    );
    let _ = det_smart.on_frame(
        &LowResFrame::from_raw(&table_edit, 2450, 320).unwrap(),
        roi,
        RoiSource::FullFrameFallback,
        Some(&table_edit),
    );
    let c_table = extract_candidates(det_smart.tick(3050, None));
    assert_eq!(c_table.len(), 1, "Table row addition must be captured");
    assert!(matches!(
        process_candidate_through_dedup(&c_table[0], &mut dedup_smart, &thresholds, false, true),
        DedupDecision::AcceptNew { slide_id: 3 }
    ));

    // Chart bar updated (bar3_height_pct 50 -> 92)
    let chart_edit = render_template_slide(1280, 720, "REV $121", "STABLE", true, 92);
    let _ = det_smart.on_frame(
        &LowResFrame::from_raw(&chart_edit, 3400, 320).unwrap(),
        roi,
        RoiSource::FullFrameFallback,
        Some(&chart_edit),
    );
    let _ = det_smart.on_frame(
        &LowResFrame::from_raw(&chart_edit, 3650, 320).unwrap(),
        roi,
        RoiSource::FullFrameFallback,
        Some(&chart_edit),
    );
    let c_chart = extract_candidates(det_smart.tick(4250, None));
    assert_eq!(c_chart.len(), 1, "Chart bar update must be captured");
    assert!(matches!(
        process_candidate_through_dedup(&c_chart[0], &mut dedup_smart, &thresholds, false, true),
        DedupDecision::AcceptNew { slide_id: 4 }
    ));
}

// ============================================================================
// Scenario (c): Step-by-Step Build Animations
// ============================================================================

#[test]
fn ac3_c_step_by_step_build_animations_capture_each_stabilized_step() {
    let thresholds = VisionThresholds::default();
    let mut det = SlideDetector::new(
        CaptureMode::Smart,
        800,
        thresholds.clone(),
        3,
        32 * 1024 * 1024,
    );
    let mut dedup = Deduplicator::new();
    let roi = NormalizedRoi::full();

    let step_frame = |bullets: u32| -> RawImageFrame {
        let mut c = Canvas::new_solid(1280, 720, Rgb(245, 247, 250), PixelFormat::Bgra8);
        c.fill_rect(0, 0, 1280, 96, Rgb(28, 60, 110));
        c.draw_text(60, 30, "ROADMAP BUILD", 4, Rgb(255, 255, 255));
        for b in 0..bullets {
            let y = 160 + b * 120;
            c.fill_rect(100, y, 820, 64, Rgb(44, 118, 196));
            c.draw_text(
                130,
                y + 18,
                &format!("STEP {}", b + 1),
                3,
                Rgb(255, 255, 255),
            );
        }
        c.into_raw()
    };

    let mut now_ms = 0u64;
    let mut captured_steps = 0usize;

    for bullets in 1..=4u32 {
        let hr = step_frame(bullets);
        // Simulate brief 2-frame transition animation before settling (if bullets > 1)
        if bullets > 1 {
            let mut mid = step_frame(bullets - 1);
            mid = overlay_rect(
                &mid,
                100,
                160 + (bullets - 1) * 120,
                300,
                64,
                Rgb(160, 190, 220),
            );
            let mid_lr = LowResFrame::from_raw(&mid, now_ms, 320).unwrap();
            let a_mid = det.on_frame(&mid_lr, roi, RoiSource::FullFrameFallback, Some(&mid));
            assert!(
                extract_candidates(a_mid).is_empty(),
                "Intermediate animation frame must not capture"
            );
            now_ms += 150;
        }

        let lr = LowResFrame::from_raw(&hr, now_ms, 320).unwrap();
        let _ = det.on_frame(&lr, roi, RoiSource::FullFrameFallback, Some(&hr));
        now_ms += 800;
        for cand in extract_candidates(det.tick(now_ms, None)) {
            if let DedupDecision::AcceptNew { .. } =
                process_candidate_through_dedup(&cand, &mut dedup, &thresholds, false, true)
            {
                captured_steps += 1;
            }
        }
        now_ms += 200;
    }

    assert_eq!(
        captured_steps, 4,
        "Each of the 4 stabilized build steps must be captured"
    );
}

// ============================================================================
// Scenario (d): Rapid Consecutive Page Flips (Bounded CandidateRingBuffer)
// ============================================================================

#[test]
fn ac3_d_rapid_consecutive_flips_respect_ring_buffer_bounds_and_capture_final() {
    let max_frames = 3usize;
    let max_bytes = 12 * 1024 * 1024; // 1280x720 BGRA is ~3.68MB -> fits at most 3 frames
    let mut det = SlideDetector::new(
        CaptureMode::Smart,
        800,
        VisionThresholds::default(),
        max_frames,
        max_bytes,
    );
    let roi = NormalizedRoi::full();

    let mut now_ms = 0u64;
    let mut intermediate_captures = 0usize;
    let total_rapid = 12usize;

    for i in 0..total_rapid {
        let hr = render_deck_slide(1280, 720, i);
        let lr = LowResFrame::from_raw(&hr, now_ms, 320).unwrap();
        let acts = det.on_frame(&lr, roi, RoiSource::FullFrameFallback, Some(&hr));
        intermediate_captures += extract_candidates(acts).len();

        assert!(
            det.candidate_buffer().len() <= max_frames,
            "CandidateRingBuffer frames {} exceeded max {}",
            det.candidate_buffer().len(),
            max_frames
        );
        assert!(
            det.candidate_buffer().total_bytes() <= max_bytes,
            "CandidateRingBuffer bytes {} exceeded max {}",
            det.candidate_buffer().total_bytes(),
            max_bytes
        );
        now_ms += 100; // faster than 800ms stability_wait_ms
    }

    assert_eq!(
        intermediate_captures, 0,
        "Rapid unstabilized flips (< stability_wait_ms) must not capture intermediate slides"
    );

    // Final slide stabilizes after 800ms
    let final_acts = det.tick(now_ms + 800, None);
    let cands = extract_candidates(final_acts);
    assert_eq!(cands.len(), 1, "Final stabilized slide must be captured");
    let expected_final = render_deck_slide(1280, 720, total_rapid - 1);
    assert_eq!(
        cands[0].blake3_hex,
        blake3_hex_bytes(&expected_final.data),
        "Final captured high-res payload must match the last slide"
    );
}

// ============================================================================
// Scenario (e): Mouse Cursor / Laser / Tooltip / Toolbar / Glitch / Black Screen
// ============================================================================

#[test]
fn ac3_e_disturbances_reverting_to_reference_cause_zero_false_captures() {
    let thresholds = VisionThresholds::default();
    let mut det = SlideDetector::new(CaptureMode::Smart, 800, thresholds, 3, 32 * 1024 * 1024);
    let roi = NormalizedRoi::full();

    let base_hr = render_deck_slide(1280, 720, 0);
    let _ = det.on_frame(
        &LowResFrame::from_raw(&base_hr, 0, 320).unwrap(),
        roi,
        RoiSource::FullFrameFallback,
        Some(&base_hr),
    );
    assert_eq!(extract_candidates(det.tick(800, None)).len(), 1);

    let mut false_captures = 0usize;
    let mut now_ms = 1000u64;

    // 1. Moving mouse cursor (12x12 within cursor_ignore_radius_px = 16) + red laser pointer dot (10x10)
    for step in 0..8u32 {
        let mut f = overlay_rect(
            &base_hr,
            200 + step * 90,
            220 + step * 35,
            12,
            12,
            Rgb(255, 255, 255),
        );
        f = overlay_rect(&f, 800 - step * 60, 400, 10, 10, Rgb(240, 20, 20));
        let lr = LowResFrame::from_raw(&f, now_ms, 320).unwrap();
        false_captures +=
            extract_candidates(det.on_frame(&lr, roi, RoiSource::FullFrameFallback, Some(&f)))
                .len();
        now_ms += 200;
    }
    // Cursor settles in one place for > 800ms -> verify_high_res_detail ignores cursor spike
    let static_cursor = overlay_rect(&base_hr, 400, 300, 10, 10, Rgb(240, 20, 20));
    false_captures += extract_candidates(det.on_frame(
        &LowResFrame::from_raw(&static_cursor, now_ms, 320).unwrap(),
        roi,
        RoiSource::FullFrameFallback,
        Some(&static_cursor),
    ))
    .len();
    now_ms += 900;
    false_captures += extract_candidates(det.tick(now_ms, None)).len();

    // 2. Transient tooltip popup then reverts to base_hr
    let tooltip = overlay_rect(&base_hr, 480, 260, 260, 90, Rgb(30, 30, 35));
    false_captures += extract_candidates(det.on_frame(
        &LowResFrame::from_raw(&tooltip, now_ms, 320).unwrap(),
        roi,
        RoiSource::FullFrameFallback,
        Some(&tooltip),
    ))
    .len();
    now_ms += 300;
    false_captures += extract_candidates(det.on_frame(
        &LowResFrame::from_raw(&base_hr, now_ms, 320).unwrap(),
        roi,
        RoiSource::FullFrameFallback,
        Some(&base_hr),
    ))
    .len();
    now_ms += 900;
    false_captures += extract_candidates(det.tick(now_ms, None)).len();

    // 3. Transient floating toolbar then reverts to base_hr
    let toolbar = overlay_rect(&base_hr, 320, 620, 640, 60, Rgb(24, 24, 28));
    false_captures += extract_candidates(det.on_frame(
        &LowResFrame::from_raw(&toolbar, now_ms, 320).unwrap(),
        roi,
        RoiSource::FullFrameFallback,
        Some(&toolbar),
    ))
    .len();
    now_ms += 350;
    false_captures += extract_candidates(det.on_frame(
        &LowResFrame::from_raw(&base_hr, now_ms, 320).unwrap(),
        roi,
        RoiSource::FullFrameFallback,
        Some(&base_hr),
    ))
    .len();
    now_ms += 900;
    false_captures += extract_candidates(det.tick(now_ms, None)).len();

    // 4. Transient network glitch (corrupted macroblocks) then reverts to base_hr
    let mut glitch = overlay_rect(&base_hr, 100, 180, 320, 140, Rgb(40, 220, 40));
    glitch = overlay_rect(&glitch, 720, 360, 300, 160, Rgb(220, 40, 220));
    false_captures += extract_candidates(det.on_frame(
        &LowResFrame::from_raw(&glitch, now_ms, 320).unwrap(),
        roi,
        RoiSource::FullFrameFallback,
        Some(&glitch),
    ))
    .len();
    now_ms += 250;
    false_captures += extract_candidates(det.on_frame(
        &LowResFrame::from_raw(&base_hr, now_ms, 320).unwrap(),
        roi,
        RoiSource::FullFrameFallback,
        Some(&base_hr),
    ))
    .len();
    now_ms += 900;
    false_captures += extract_candidates(det.tick(now_ms, None)).len();

    // 5. Black loading screen inside ROI (not full_window_is_zero_black) then reverts to base_hr
    let loading_black = Canvas::new_solid(1280, 720, Rgb(2, 2, 2), PixelFormat::Bgra8).into_raw();
    for _ in 0..3 {
        false_captures += extract_candidates(det.on_frame(
            &LowResFrame::from_raw(&loading_black, now_ms, 320).unwrap(),
            roi,
            RoiSource::FullFrameFallback,
            Some(&loading_black),
        ))
        .len();
        now_ms += 300;
    }
    assert!(!det.is_protected_black());
    false_captures += extract_candidates(det.on_frame(
        &LowResFrame::from_raw(&base_hr, now_ms, 320).unwrap(),
        roi,
        RoiSource::FullFrameFallback,
        Some(&base_hr),
    ))
    .len();
    now_ms += 900;
    false_captures += extract_candidates(det.tick(now_ms, None)).len();

    assert_eq!(
        false_captures, 0,
        "Transient disturbances reverting to reference must yield 0 false captures"
    );
}

// ============================================================================
// Scenario (f): Continuous Video Playback
// ============================================================================

#[test]
fn ac3_f_continuous_video_enters_dynamic_video_suspends_and_resumes_cleanly() {
    let thresholds = VisionThresholds::default(); // dynamic_video_duration_ms = 2500
    let mut det = SlideDetector::new(CaptureMode::Smart, 800, thresholds, 3, 32 * 1024 * 1024);
    let roi = NormalizedRoi::full();

    let s1 = render_deck_slide(1280, 720, 0);
    let _ = det.on_frame(
        &LowResFrame::from_raw(&s1, 0, 320).unwrap(),
        roi,
        RoiSource::FullFrameFallback,
        Some(&s1),
    );
    assert_eq!(extract_candidates(det.tick(800, None)).len(), 1);

    let mut entered_dynamic_video = false;
    let mut video_captures = 0usize;
    let mut now_ms = 1000u64;

    // 14 frames x 250ms = 3500ms > 2500ms of continuous moving video block
    for step in 0..14u32 {
        let mut frame = render_deck_slide(1280, 720, 1);
        frame = overlay_rect(
            &frame,
            160 + (step * 60) % 700,
            200,
            340,
            260,
            Rgb((30 + step * 15) as u8, (200 - step * 10) as u8, 90),
        );
        let lr = LowResFrame::from_raw(&frame, now_ms, 320).unwrap();
        let acts = det.on_frame(&lr, roi, RoiSource::FullFrameFallback, Some(&frame));
        for a in acts {
            match a {
                DetectorAction::StateChanged(CaptureStatus::DynamicVideo) => {
                    entered_dynamic_video = true;
                }
                DetectorAction::CandidateReady(_) => {
                    video_captures += 1;
                }
                _ => {}
            }
        }
        now_ms += 250;
    }

    assert!(
        entered_dynamic_video && det.is_dynamic_video(),
        "Must enter DynamicVideo state"
    );
    assert_eq!(
        video_captures, 0,
        "Must suspend captures during continuous video"
    );

    // Static slide returns after video ends
    let s2 = render_deck_slide(1280, 720, 2);
    let lr_s2 = LowResFrame::from_raw(&s2, now_ms, 320).unwrap();
    let _ = det.on_frame(&lr_s2, roi, RoiSource::FullFrameFallback, Some(&s2));
    // Stabilizes after 800ms
    let exit_acts = det.tick(now_ms + 850, Some(&s2));
    assert!(!det.is_dynamic_video());
    assert!(
        exit_acts
            .iter()
            .any(|a| matches!(a, DetectorAction::StateChanged(CaptureStatus::Capturing))),
        "Must transition back to Capturing after static slide returns"
    );
    let resumed_cands = extract_candidates(exit_acts);
    assert_eq!(
        resumed_cands.len(),
        1,
        "Must capture settled static slide upon resuming"
    );
}

// ============================================================================
// Scenario (g): ProtectedBlack vs Dark PPT Slide
// ============================================================================

#[test]
fn ac3_g_protected_black_vs_dark_ppt_slide() {
    let mut det = SlideDetector::new(
        CaptureMode::Smart,
        800,
        VisionThresholds::default(),
        3,
        32 * 1024 * 1024,
    );
    let roi = NormalizedRoi::full();

    // Initial bright slide
    let bright = render_deck_slide(1280, 720, 0);
    let _ = det.on_frame(
        &LowResFrame::from_raw(&bright, 0, 320).unwrap(),
        roi,
        RoiSource::FullFrameFallback,
        Some(&bright),
    );
    assert_eq!(extract_candidates(det.tick(800, None)).len(), 1);

    // Dark-background PPT slide inside normal meeting window (non-black UI chrome + slide text)
    let mut dark_ppt = Canvas::new_solid(1280, 720, Rgb(14, 16, 20), PixelFormat::Bgra8);
    // Non-black top window bar
    dark_ppt.fill_rect(0, 0, 1280, 32, Rgb(42, 46, 54));
    dark_ppt.draw_text(120, 180, "DARK THEME ARCHITECTURE", 4, Rgb(230, 235, 245));
    dark_ppt.fill_rect(120, 280, 640, 220, Rgb(32, 82, 148));
    let dark_hr = dark_ppt.into_raw();
    let dark_lr = LowResFrame::from_raw(&dark_hr, 1000, 320).unwrap();
    assert!(!dark_lr.full_window_is_zero_black);

    let _ = det.on_frame(&dark_lr, roi, RoiSource::FullFrameFallback, Some(&dark_hr));
    assert!(
        !det.is_protected_black(),
        "Dark PPT slide must NEVER trigger ProtectedBlack"
    );
    assert_eq!(
        extract_candidates(det.tick(1800, None)).len(),
        1,
        "Dark PPT slide must be captured"
    );

    // Full-window zero-RGB frames (>= 3 consecutive) -> ProtectedBlack
    let zero_hr = Canvas::new_solid(1280, 720, Rgb(0, 0, 0), PixelFormat::Bgra8).into_raw();
    for step in 0..2u64 {
        let zero_lr = LowResFrame::from_raw(&zero_hr, 2000 + step * 250, 320).unwrap();
        assert!(zero_lr.full_window_is_zero_black);
        let _ = det.on_frame(&zero_lr, roi, RoiSource::FullFrameFallback, None);
        assert!(
            !det.is_protected_black(),
            "ProtectedBlack requires >= 3 consecutive zero-black frames"
        );
    }

    let third_zero = LowResFrame::from_raw(&zero_hr, 2500, 320).unwrap();
    let pb_acts = det.on_frame(&third_zero, roi, RoiSource::FullFrameFallback, None);
    assert!(det.is_protected_black());
    assert!(pb_acts.iter().any(|a| matches!(
        a,
        DetectorAction::StateChanged(CaptureStatus::ProtectedBlack)
    )));
}

// ============================================================================
// Scenario (h): 3-Tier Dedup + History Reappearance + Manual Bypass
// ============================================================================

#[test]
fn ac3_h_three_tier_dedup_history_reappearance_and_manual_bypass() {
    let tmp = TempTestDir::new("ac3_h");
    let thresholds = VisionThresholds::default();
    let mut det = SlideDetector::new(
        CaptureMode::Smart,
        800,
        thresholds.clone(),
        3,
        32 * 1024 * 1024,
    );
    let mut dedup = Deduplicator::new();
    let mut mgr = SessionManager::new(&tmp.path);
    let active = mgr
        .create_session(
            "Dedup Reappearance Test",
            AppKind::TencentMeeting,
            NormalizedRoi::full(),
        )
        .unwrap();

    let roi = NormalizedRoi::full();
    let slide_a = render_deck_slide(1280, 720, 0);
    let slide_b = render_deck_slide(1280, 720, 1);

    let save_new = |mgr: &mut SessionManager, cand: &SlideCandidate, slide_id: u64| {
        let frame = cand.high_res.as_ref().unwrap();
        mgr.append_slide(
            SlideRecord {
                slide_id,
                index: 0,
                filename: String::new(),
                thumbnail_filename: String::new(),
                width: frame.width,
                height: frame.height,
                captured_at_utc: "2026-12-10T08:05:00Z".into(),
                captured_mono_ms: cand.mono_ms,
                blake3_hex: cand.blake3_hex.clone(),
                phash: cand.phash,
                capture_reason: cand.reason,
                roi_used: cand.roi_used,
                roi_source: cand.roi_source,
                audio_offset_ms: None,
                reappearances: Vec::new(),
            },
            frame,
        )
        .unwrap();
    };

    // 1. Slide A -> AcceptNew (slide_id = 1)
    let _ = det.on_frame(
        &LowResFrame::from_raw(&slide_a, 0, 320).unwrap(),
        roi,
        RoiSource::FullFrameFallback,
        Some(&slide_a),
    );
    let cand_a1 = extract_candidates(det.tick(800, None)).pop().unwrap();
    let dec_a1 = process_candidate_through_dedup(&cand_a1, &mut dedup, &thresholds, false, true);
    assert_eq!(dec_a1, DedupDecision::AcceptNew { slide_id: 1 });
    save_new(&mut mgr, &cand_a1, 1);

    // 2. Slide B -> AcceptNew (slide_id = 2)
    let _ = det.on_frame(
        &LowResFrame::from_raw(&slide_b, 1200, 320).unwrap(),
        roi,
        RoiSource::FullFrameFallback,
        Some(&slide_b),
    );
    let cand_b = extract_candidates(det.tick(2000, None)).pop().unwrap();
    let dec_b = process_candidate_through_dedup(&cand_b, &mut dedup, &thresholds, false, true);
    assert_eq!(dec_b, DedupDecision::AcceptNew { slide_id: 2 });
    save_new(&mut mgr, &cand_b, 2);

    // 3. Return to Slide A -> Level 3 RecordReappearance { matched_slide_id: 1 }, no new PNG
    let _ = det.on_frame(
        &LowResFrame::from_raw(&slide_a, 2400, 320).unwrap(),
        roi,
        RoiSource::FullFrameFallback,
        Some(&slide_a),
    );
    let cand_a2 = extract_candidates(det.tick(3200, None)).pop().unwrap();
    let dec_a2 = process_candidate_through_dedup(&cand_a2, &mut dedup, &thresholds, false, true);
    assert_eq!(
        dec_a2,
        DedupDecision::RecordReappearance {
            matched_slide_id: 1
        }
    );
    mgr.record_reappearance(
        1,
        ReappearanceEvent {
            timestamp_utc: "2026-12-10T08:05:05Z".into(),
            mono_ms: 3200,
        },
    )
    .unwrap();

    // Verify no duplicate PNG was written for reappearance
    let manifest = mgr.load_session(active.session_id()).unwrap();
    assert_eq!(manifest.slides.len(), 2);
    assert_eq!(manifest.slides[0].reappearances.len(), 1);
    assert_eq!(manifest.slides[0].reappearances[0].mono_ms, 3200);

    // 4. Consecutive exact duplicate of active Slide A -> Level 1 ExactHash
    assert_eq!(
        process_candidate_through_dedup(&cand_a2, &mut dedup, &thresholds, false, true),
        DedupDecision::SkipDuplicate {
            matched_slide_id: 1,
            level: DedupLevel::ExactHash,
        }
    );

    // 5. Consecutive minor pixel perturbation of Slide A -> Level 2 SimilarKeepDetail
    let mut slide_a_minor = slide_a.clone();
    slide_a_minor.data[0] = slide_a_minor.data[0].saturating_sub(2);
    let minor_lr = GrayFrame::from_raw_downscaled(&slide_a_minor, 320).unwrap();
    let minor_fp = meeting_capture::vision::SlideFingerprintInput {
        blake3_hex: blake3_hex_bytes(&slide_a_minor.data),
        phash: compute_phash(minor_lr.as_view()),
        low_res: minor_lr.clone(),
        high_res: Some(slide_a_minor),
        block_luma_means: compute_block_luma_means(minor_lr.as_view()),
        mono_ms: 3600,
    };
    assert_eq!(
        dedup.check_and_register(&minor_fp, &thresholds, true, true, false),
        DedupDecision::SkipDuplicate {
            matched_slide_id: 1,
            level: DedupLevel::SimilarKeepDetail,
        }
    );

    // 6. Manual snapshot bypasses dedup when manual_bypass_dedup = true
    let manual_cand = det.make_manual_candidate(
        cand_a2.low_res.clone(),
        cand_a2.high_res.clone(),
        roi,
        RoiSource::Manual,
        4000,
        CaptureReason::ManualHotkey,
    );
    let dec_manual =
        process_candidate_through_dedup(&manual_cand, &mut dedup, &thresholds, true, true);
    assert_eq!(dec_manual, DedupDecision::AcceptNew { slide_id: 3 });
    save_new(&mut mgr, &manual_cand, 3);
    assert_eq!(
        mgr.load_session(active.session_id()).unwrap().slides.len(),
        3
    );
}

// ============================================================================
// Scenario (i): 3-Tier Region Detection + Watermarks + Manual & Resize Recalibration
// ============================================================================

#[test]
fn ac3_i_three_tier_region_detection_watermarks_manual_override_and_dpi_recalibration() {
    let adapter = TencentMeetingAdapter;
    let win_size = PixelSize {
        width: 1920,
        height: 1080,
    };
    let proposal: RegionProposal = adapter
        .suggest_content_roi(win_size, None)
        .expect("Tencent adapter proposal");

    // Render Tencent Meeting window: top 5% bar (0..54), bottom 10% toolbar (972..1080),
    // right participant sidebar (1536..1920), and slide content in [0..1536, 54..972] with watermark.
    let mut win = Canvas::new_solid(1920, 1080, Rgb(244, 247, 252), PixelFormat::Bgra8);
    // Top title bar
    win.fill_rect(0, 0, 1920, 54, Rgb(32, 36, 44));
    // Bottom meeting controls
    win.fill_rect(0, 972, 1920, 108, Rgb(28, 30, 36));
    // Right participant sidebar
    win.fill_rect(1536, 54, 384, 918, Rgb(36, 40, 48));
    for slot in 0..4u32 {
        win.fill_rect(1556, 74 + slot * 220, 344, 180, Rgb(78, 92, 112));
    }
    // Slide content + corner watermark near top-left of shared stage (x=24, y=68)
    win.fill_rect(80, 120, 1280, 90, Rgb(24, 58, 118));
    win.draw_text(100, 145, "SHARED STAGE SLIDE", 5, Rgb(255, 255, 255));
    win.draw_text(24, 68, "WM", 3, Rgb(120, 125, 135));
    win.fill_rect(80, 260, 1100, 520, Rgb(218, 228, 240));
    let win_raw = win.into_raw();
    let lr = GrayFrame::from_raw_downscaled(&win_raw, 320).unwrap();

    let mut rd = RegionDetector::new(3);
    let dec = rd.detect_region(
        &lr.as_view(),
        win_size,
        CaptureMode::Smart,
        Some(proposal),
        None,
    );
    assert_eq!(dec.source, RoiSource::AppLayoutRule);
    let px = dec.roi.to_pixel_rect(1920, 1080);
    // Top & bottom bars excluded, right sidebar excluded, watermark at (24, 68) preserved!
    assert!(
        px.y >= 48 && px.y <= 68,
        "top bar/watermark boundary unexpected: {:?}",
        px
    );
    assert!(px.x <= 24, "left watermark clipped: {:?}", px);
    assert!(
        px.x + px.width <= 1560,
        "right sidebar not trimmed: {:?}",
        px
    );
    assert!(
        px.y + px.height <= 980,
        "bottom toolbar not trimmed: {:?}",
        px
    );

    // Tier 2 generic letterbox + pillarbox without adapter hint, preserving corner watermark
    let mut lb = Canvas::new_solid(1280, 720, Rgb(6, 6, 6), PixelFormat::Bgra8);
    lb.fill_rect(160, 80, 960, 560, Rgb(240, 242, 246));
    lb.draw_text(172, 92, "WM", 2, Rgb(90, 95, 105));
    lb.fill_rect(220, 160, 700, 120, Rgb(28, 64, 120));
    lb.fill_rect(220, 320, 620, 220, Rgb(64, 142, 98));
    let lb_raw = lb.into_raw();
    let lb_lr = GrayFrame::from_raw_downscaled(&lb_raw, 320).unwrap();

    let mut rd_generic = RegionDetector::new(3);
    let lb_dec = rd_generic.detect_region(
        &lb_lr.as_view(),
        PixelSize {
            width: 1280,
            height: 720,
        },
        CaptureMode::Smart,
        None,
        None,
    );
    assert_eq!(lb_dec.source, RoiSource::ImageFeatureAuto);
    let lb_px = lb_dec.roi.to_pixel_rect(1280, 720);
    assert!(
        lb_px.x >= 140 && lb_px.x <= 172,
        "watermark clipped or letterbox missed: {:?}",
        lb_px
    );
    assert!(
        lb_px.y >= 65 && lb_px.y <= 92,
        "top watermark clipped or letterbox missed: {:?}",
        lb_px
    );
    assert!(lb_px.x + lb_px.width >= 1110 && lb_px.x + lb_px.width <= 1140);

    // Manual ROI override & DPI/size recalibration
    let manual = NormalizedRoi::new_clamped(0.1, 0.1, 0.75, 0.8);
    let manual_dec = rd_generic.detect_region(
        &lb_lr.as_view(),
        PixelSize {
            width: 1280,
            height: 720,
        },
        CaptureMode::Smart,
        None,
        Some(manual),
    );
    assert_eq!(manual_dec.source, RoiSource::Manual);
    assert_eq!(manual_dec.roi, manual);

    // Recalibration across DPI/resolution changes (720p -> 1080p -> 1440p)
    let r_720 = manual_dec.roi.to_pixel_rect(1280, 720);
    let r_1080 = manual_dec.roi.to_pixel_rect(1920, 1080);
    let r_1440 = manual_dec.roi.to_pixel_rect(2560, 1440);
    assert_eq!(
        (r_720.x, r_720.y, r_720.width, r_720.height),
        (128, 72, 960, 576)
    );
    assert_eq!(
        (r_1080.x, r_1080.y, r_1080.width, r_1080.height),
        (192, 108, 1440, 864)
    );
    assert_eq!(
        (r_1440.x, r_1440.y, r_1440.width, r_1440.height),
        (256, 144, 1920, 1152)
    );

    // FullPage mode overrides everything
    let full_dec = rd_generic.detect_region(
        &lb_lr.as_view(),
        win_size,
        CaptureMode::FullPage,
        None,
        Some(manual),
    );
    assert_eq!(full_dec.source, RoiSource::FullFrameFallback);
    assert_eq!(full_dec.roi, NormalizedRoi::full());
}
