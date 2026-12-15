use crate::config::types::{
    CaptureMode, CaptureReason, CaptureStatus, NormalizedRoi, PixelFormat, PixelSize,
    RawImageFrame, RegionProposal, RoiSource, VisionThresholds,
};
use crate::vision::{
    DedupDecision, DedupLevel, Deduplicator, DetectorAction, GrayFrame, LowResFrame,
    RegionDetector, SlideCandidate, SlideDetector, blake3_hex_bytes, compute_block_luma_means,
    compute_phash, compute_ssim, phash_hamming, verify_high_res_detail,
};

#[test]
fn striped_downscale_matches_full_luma_for_odd_sizes_and_crops() {
    for (w, h) in [(1, 257), (511, 1), (191, 107), (111, 333), (641, 359)] {
        let mut raw = make_solid_raw(w, h, 0, 0, 0, PixelFormat::Bgra8);
        let mut seed = 91u32;
        for byte in &mut raw.data {
            seed = seed.wrapping_mul(1664525).wrapping_add(1013904223);
            *byte = (seed >> 24) as u8;
        }
        for format in [PixelFormat::Bgra8, PixelFormat::Rgba8] {
            raw.format = format;
            for roi in [
                NormalizedRoi::full(),
                NormalizedRoi::new_clamped(0.103, 0.17, 0.81, 0.76),
            ] {
                let full = GrayFrame::from_raw_roi(&raw, roi).unwrap();
                for side in [0, 1, 7, 32, 100, 320, 640] {
                    assert_eq!(
                        GrayFrame::from_raw_roi_downscaled(&raw, roi, side).unwrap(),
                        full.downscale_max_side(side),
                        "{w}x{h}, {format:?}, {side}"
                    );
                }
            }
        }
    }
}

#[test]
fn detail_comparison_respects_channel_order_and_clears_reused_blocks() {
    let a = make_solid_raw(801, 451, 240, 50, 0, PixelFormat::Bgra8);
    let mut b = a.clone();
    b.format = PixelFormat::Rgba8;
    let diff = verify_high_res_detail(&a, &b, &[], 8., 12, 0);
    assert_eq!(diff.verified_changed_blocks, 144);
    for px in b.data.as_chunks_mut::<4>().0 {
        px.swap(0, 2);
    }
    assert_eq!(
        verify_high_res_detail(&a, &b, &[], 8., 12, 0).max_block_detail_diff,
        0.
    );
    b = a.clone();
    fill_raw_rect(&mut b, 0, 0, 50, 50, [255; 3]);
    fill_raw_rect(&mut b, 60, 5, 2, 2, [255; 3]);
    let diff = verify_high_res_detail(&a, &b, &[0, 1, 143, 144], 8., 12, 0);
    assert_eq!(diff.verified_changed_blocks, 1);
}

fn make_solid_raw(w: u32, h: u32, r: u8, g: u8, b: u8, format: PixelFormat) -> RawImageFrame {
    let mut data = vec![0_u8; (w * h * 4) as usize];
    for px in data.as_chunks_mut::<4>().0 {
        match format {
            PixelFormat::Bgra8 => {
                px[0] = b;
                px[1] = g;
                px[2] = r;
                px[3] = 255;
            }
            PixelFormat::Rgba8 => {
                px[0] = r;
                px[1] = g;
                px[2] = b;
                px[3] = 255;
            }
        }
    }
    RawImageFrame {
        width: w,
        height: h,
        format,
        data,
    }
}

fn fill_raw_rect(raw: &mut RawImageFrame, x0: u32, y0: u32, rw: u32, rh: u32, rgb: [u8; 3]) {
    let [r, g, b] = rgb;
    let x1 = (x0 + rw).min(raw.width);
    let y1 = (y0 + rh).min(raw.height);
    for y in y0..y1 {
        for x in x0..x1 {
            let idx = ((y * raw.width + x) * 4) as usize;
            match raw.format {
                PixelFormat::Bgra8 => {
                    raw.data[idx] = b;
                    raw.data[idx + 1] = g;
                    raw.data[idx + 2] = r;
                    raw.data[idx + 3] = 255;
                }
                PixelFormat::Rgba8 => {
                    raw.data[idx] = r;
                    raw.data[idx + 1] = g;
                    raw.data[idx + 2] = b;
                    raw.data[idx + 3] = 255;
                }
            }
        }
    }
}

fn make_slide_raw(w: u32, h: u32, variant: u8) -> RawImageFrame {
    let mut raw = make_solid_raw(w, h, 240, 240, 240, PixelFormat::Bgra8);
    // Title header bar
    fill_raw_rect(&mut raw, w / 16, h / 12, w * 7 / 8, h / 10, [30, 60, 120]);
    // Content blocks that depend strongly on variant
    match variant {
        1 => {
            fill_raw_rect(&mut raw, w / 10, h / 4, w * 3 / 8, h / 2, [20, 40, 60]);
            fill_raw_rect(&mut raw, w * 5 / 9, h / 3, w / 3, h / 3, [180, 70, 40]);
        }
        2 => {
            fill_raw_rect(&mut raw, w / 12, h / 3, w * 4 / 5, h / 8, [40, 110, 70]);
            fill_raw_rect(&mut raw, w / 6, h * 3 / 5, w * 2 / 3, h / 5, [60, 40, 130]);
        }
        3 => {
            fill_raw_rect(&mut raw, w / 4, h / 4, w / 2, h / 2, [160, 30, 90]);
            fill_raw_rect(&mut raw, w / 12, h / 5, w / 8, h * 3 / 5, [25, 25, 25]);
        }
        _ => {
            fill_raw_rect(&mut raw, w / 8, h / 4, w / 3, h / 3, [90, 90, 20]);
        }
    }
    raw
}

fn make_gray_slide(w: u32, h: u32, variant: u8) -> GrayFrame {
    let raw = make_slide_raw(w, h, variant);
    GrayFrame::from_raw(&raw).unwrap()
}

fn make_low_res(gray: &GrayFrame, mono_ms: u64, full_window_is_zero_black: bool) -> LowResFrame {
    LowResFrame {
        width: gray.width,
        height: gray.height,
        luma: gray.luma.clone(),
        full_window_is_zero_black,
        mono_ms,
    }
}

fn fill_gray_rect(gray: &mut GrayFrame, x0: u32, y0: u32, rw: u32, rh: u32, luma: u8) {
    let x1 = (x0 + rw).min(gray.width);
    let y1 = (y0 + rh).min(gray.height);
    for y in y0..y1 {
        let row = (y * gray.width) as usize;
        for x in x0..x1 {
            gray.luma[row + x as usize] = luma;
        }
    }
}

#[test]
fn luma_conversion_and_box_downscale() {
    let raw_bgra = make_solid_raw(1920, 1080, 100, 150, 200, PixelFormat::Bgra8);
    let raw_rgba = make_solid_raw(1920, 1080, 100, 150, 200, PixelFormat::Rgba8);

    let expected_luma = ((77 * 100 + 150 * 150 + 29 * 200) >> 8) as u8;
    let lr_bgra = LowResFrame::from_raw(&raw_bgra, 10, 320).unwrap();
    let lr_rgba = LowResFrame::from_raw(&raw_rgba, 10, 320).unwrap();

    assert_eq!(lr_bgra.width, 320);
    assert_eq!(lr_bgra.height, 180);
    assert!(!lr_bgra.full_window_is_zero_black);
    assert!(lr_bgra.luma.iter().all(|&v| v == expected_luma));
    assert_eq!(lr_bgra.luma, lr_rgba.luma);

    // Portrait downscale
    let portrait = make_solid_raw(1080, 1920, 10, 20, 30, PixelFormat::Bgra8);
    let lr_p = LowResFrame::from_raw(&portrait, 20, 320).unwrap();
    assert_eq!(lr_p.width, 180);
    assert_eq!(lr_p.height, 320);

    // Zero-black check
    let zero = make_solid_raw(64, 64, 0, 0, 0, PixelFormat::Bgra8);
    let lr_z = LowResFrame::from_raw(&zero, 30, 320).unwrap();
    assert!(lr_z.full_window_is_zero_black);
}

#[test]
fn region_detector_tiers_letterbox_sidebar_and_smoothing() {
    let mut rd = RegionDetector::new(3);
    let frame_size = PixelSize {
        width: 1920,
        height: 1080,
    };

    // Tier 0: FullPage overrides everything
    let slide = make_gray_slide(320, 180, 1);
    let full_dec = rd.detect_region(
        &slide.as_view(),
        frame_size,
        CaptureMode::FullPage,
        Some(RegionProposal {
            roi: NormalizedRoi::new_clamped(0.1, 0.1, 0.8, 0.8),
            confidence: 0.9,
            has_right_sidebar_hint: false,
        }),
        Some(NormalizedRoi::new_clamped(0.2, 0.2, 0.5, 0.5)),
    );
    assert_eq!(full_dec.roi, NormalizedRoi::full());
    assert_eq!(full_dec.source, RoiSource::FullFrameFallback);

    // Manual ROI overrides auto/adapter tiers
    let manual_roi = NormalizedRoi::new_clamped(0.15, 0.1, 0.7, 0.75);
    let manual_dec = rd.detect_region(
        &slide.as_view(),
        frame_size,
        CaptureMode::Smart,
        None,
        Some(manual_roi),
    );
    assert_eq!(manual_dec.roi, manual_roi);
    assert_eq!(manual_dec.source, RoiSource::Manual);

    // Tier 2 generic letterbox + pillarbox trim (no adapter hint)
    let mut rd_lb = RegionDetector::new(3);
    let mut letterboxed = GrayFrame::new(320, 180, vec![5; 320 * 180]).unwrap();
    // Active slide in [40..280, 20..160] with bright background and internal text blocks
    fill_gray_rect(&mut letterboxed, 40, 20, 240, 140, 235);
    fill_gray_rect(&mut letterboxed, 60, 40, 180, 24, 30);
    fill_gray_rect(&mut letterboxed, 60, 80, 120, 50, 70);
    let lb_dec = rd_lb.detect_region(
        &letterboxed.as_view(),
        frame_size,
        CaptureMode::Smart,
        None,
        None,
    );
    assert_eq!(lb_dec.source, RoiSource::ImageFeatureAuto);
    assert!(lb_dec.roi.x >= 0.11 && lb_dec.roi.x <= 0.14);
    assert!(lb_dec.roi.y >= 0.10 && lb_dec.roi.y <= 0.13);
    assert!(lb_dec.roi.width <= 0.78);
    assert!(lb_dec.roi.height <= 0.80);

    // Tier 1 adapter_hint + Tier 2 right sidebar divider detection
    let mut rd_sidebar = RegionDetector::new(3);
    let mut meeting_frame = GrayFrame::new(320, 180, vec![235; 320 * 180]).unwrap();
    // Top bar (0..9), bottom bar (162..180)
    fill_gray_rect(&mut meeting_frame, 0, 0, 320, 9, 40);
    fill_gray_rect(&mut meeting_frame, 0, 162, 320, 18, 40);
    // Slide content on left [10..240]
    fill_gray_rect(&mut meeting_frame, 20, 30, 180, 30, 25);
    // Right participant strip [256..320] with dark background & divider at x=256
    fill_gray_rect(&mut meeting_frame, 256, 9, 64, 153, 35);
    fill_gray_rect(&mut meeting_frame, 264, 20, 48, 36, 120);
    fill_gray_rect(&mut meeting_frame, 264, 70, 48, 36, 140);

    let hint = RegionProposal {
        roi: NormalizedRoi::new_clamped(0.0, 0.05, 1.0, 0.85),
        confidence: 0.85,
        has_right_sidebar_hint: true,
    };
    let sb_dec = rd_sidebar.detect_region(
        &meeting_frame.as_view(),
        frame_size,
        CaptureMode::Smart,
        Some(hint.clone()),
        None,
    );
    assert_eq!(sb_dec.source, RoiSource::AppLayoutRule);
    // Right edge cropped cleanly near x = 256 / 320 = 0.80
    assert!(sb_dec.roi.x + sb_dec.roi.width <= 0.83);

    // Temporal smoothing: transient popup on 2 frames must NOT shift committed ROI,
    // while 3 consistent frames DO commit the new ROI.
    let mut rd_smooth = RegionDetector::new(3);
    let clean = make_gray_slide(320, 180, 1);
    let initial =
        rd_smooth.detect_region(&clean.as_view(), frame_size, CaptureMode::Smart, None, None);
    assert_eq!(initial.roi, NormalizedRoi::full());

    // Simulate a sudden frame with dark bottom/right popup (would look like bars if persistent)
    let mut shifted = GrayFrame::new(320, 180, vec![5; 320 * 180]).unwrap();
    fill_gray_rect(&mut shifted, 40, 20, 240, 140, 235);
    fill_gray_rect(&mut shifted, 60, 40, 180, 24, 30);

    // Frame 1 & 2 of shifted -> still keeps initial ROI!
    let f1 = rd_smooth.detect_region(
        &shifted.as_view(),
        frame_size,
        CaptureMode::Smart,
        None,
        None,
    );
    assert_eq!(f1.roi, initial.roi);
    let f2 = rd_smooth.detect_region(
        &shifted.as_view(),
        frame_size,
        CaptureMode::Smart,
        None,
        None,
    );
    assert_eq!(f2.roi, initial.roi);
    // Frame 3 of shifted -> commits new trimmed ROI!
    let f3 = rd_smooth.detect_region(
        &shifted.as_view(),
        frame_size,
        CaptureMode::Smart,
        None,
        None,
    );
    assert!(f3.roi.width < 0.85);
}

#[test]
fn region_detector_preserves_dark_slide_watermarks() {
    let mut rd = RegionDetector::new(3);
    // Dark PPT slide (background luma=12) with white corner watermark at top-left (x=6, y=4)
    let mut dark_slide = GrayFrame::new(320, 180, vec![12; 320 * 180]).unwrap();
    fill_gray_rect(&mut dark_slide, 6, 4, 24, 8, 220); // corner watermark
    fill_gray_rect(&mut dark_slide, 40, 50, 200, 60, 200); // main text

    let dec = rd.detect_region(
        &dark_slide.as_view(),
        PixelSize {
            width: 1920,
            height: 1080,
        },
        CaptureMode::Smart,
        None,
        None,
    );
    // Top watermark at y=4 (y/180 = 0.022) must NOT be clipped!
    assert!(dec.roi.y <= 0.025, "watermark was clipped: {:?}", dec.roi);
    assert!(
        dec.roi.x <= 0.02,
        "left watermark was clipped: {:?}",
        dec.roi
    );
}

#[test]
fn region_detector_preserves_navy_slide_header_banner_but_trims_bilateral_medium_bars() {
    let frame_size = PixelSize {
        width: 1920,
        height: 1080,
    };

    // 1. Single-sided navy/slate top slide header banner (luma=45, y=0..24) with white bottom body
    //    must NOT be trimmed as letterbox!
    let mut rd_banner = RegionDetector::new(3);
    let mut banner_slide = GrayFrame::new(320, 180, vec![240; 320 * 180]).unwrap();
    fill_gray_rect(&mut banner_slide, 0, 0, 320, 24, 45);
    // Title text inside banner slightly below top edge (y=18..22) and body content
    fill_gray_rect(&mut banner_slide, 24, 18, 140, 4, 230);
    fill_gray_rect(&mut banner_slide, 30, 50, 220, 80, 60);
    let banner_dec = rd_banner.detect_region(
        &banner_slide.as_view(),
        frame_size,
        CaptureMode::Smart,
        None,
        None,
    );
    assert!(
        banner_dec.roi.y <= 0.01,
        "navy slide header banner must not be trimmed: {:?}",
        banner_dec.roi
    );

    // 2. Bilateral matching medium-dark letterbox (luma=45 on BOTH top and bottom) IS trimmed.
    let mut rd_bilateral = RegionDetector::new(3);
    let mut bilateral = GrayFrame::new(320, 180, vec![45; 320 * 180]).unwrap();
    fill_gray_rect(&mut bilateral, 0, 22, 320, 136, 235);
    fill_gray_rect(&mut bilateral, 40, 50, 200, 60, 30);
    let bi_dec = rd_bilateral.detect_region(
        &bilateral.as_view(),
        frame_size,
        CaptureMode::Smart,
        None,
        None,
    );
    assert!(
        bi_dec.roi.y >= 0.11 && bi_dec.roi.y + bi_dec.roi.height <= 0.89,
        "bilateral medium-dark letterbox should be trimmed: {:?}",
        bi_dec.roi
    );

    // 3. Single-sided near-black border (luma=8 on top only) IS trimmed.
    let mut rd_black_top = RegionDetector::new(3);
    let mut black_top = GrayFrame::new(320, 180, vec![235; 320 * 180]).unwrap();
    fill_gray_rect(&mut black_top, 0, 0, 320, 20, 8);
    fill_gray_rect(&mut black_top, 40, 50, 200, 60, 30);
    let bt_dec = rd_black_top.detect_region(
        &black_top.as_view(),
        frame_size,
        CaptureMode::Smart,
        None,
        None,
    );
    assert!(
        bt_dec.roi.y >= 0.10,
        "single-sided near-black top border should be trimmed: {:?}",
        bt_dec.roi
    );
}

#[test]
fn phash_ssim_and_high_res_cursor_vs_digit_verification() {
    let s1 = make_gray_slide(320, 180, 1);
    let s2 = make_gray_slide(320, 180, 2);
    let mut s1_bright = s1.clone();
    for px in &mut s1_bright.luma {
        *px = px.saturating_add(12);
    }

    let h1 = compute_phash(s1.as_view());
    let h1b = compute_phash(s1_bright.as_view());
    let h2 = compute_phash(s2.as_view());
    assert!(phash_hamming(h1, h1b) <= 2);
    assert!(phash_hamming(h1, h2) > 5);

    assert!((compute_ssim(s1.as_view(), s1.as_view()) - 1.0).abs() < 1e-5);
    assert!(compute_ssim(s1.as_view(), s2.as_view()) < 0.90);

    // High-res cursor spike vs single-digit change
    let base_hr = make_slide_raw(1280, 720, 1);

    // Small 10x10 laser dot inside block (within cursor_ignore_radius_px = 16)
    let mut cursor_hr = base_hr.clone();
    fill_raw_rect(&mut cursor_hr, 600, 300, 10, 10, [255, 20, 20]);
    let cursor_ver = verify_high_res_detail(&base_hr, &cursor_hr, &[], 8.0, 12, 16);
    assert!(
        !cursor_ver.has_substantive_change,
        "10x10 cursor spike should be ignored: {:?}",
        cursor_ver
    );

    // Single-digit / table cell edit (24x32 glyph cluster)
    let mut digit_hr = base_hr.clone();
    fill_raw_rect(&mut digit_hr, 600, 300, 24, 32, [10, 10, 10]);
    let digit_ver = verify_high_res_detail(&base_hr, &digit_hr, &[], 8.0, 12, 16);
    assert!(
        digit_ver.has_substantive_change,
        "24x32 digit edit must be detected: {:?}",
        digit_ver
    );
}

#[test]
fn detector_1_frame_wgc_static_tick_and_reversion_guard() {
    let mut det = SlideDetector::new(
        CaptureMode::Smart,
        800,
        VisionThresholds::default(),
        3,
        32 * 1024 * 1024,
    );
    let roi = NormalizedRoi::full();

    // 1. Initial Slide 1 arrives (1 frame only, then WGC goes quiet)
    let g1 = make_gray_slide(320, 180, 1);
    let f1 = make_low_res(&g1, 1000, false);
    let a1 = det.on_frame(&f1, roi, RoiSource::FullFrameFallback, None);
    assert!(
        a1.iter()
            .any(|a| matches!(a, DetectorAction::RequestHighResCompare { .. }))
    );
    assert!(
        !a1.iter()
            .any(|a| matches!(a, DetectorAction::CandidateReady(_)))
    );

    // Before 800ms -> nothing ready
    assert!(det.tick(1500, None).is_empty());

    // At 1800ms (1000 + 800) -> tick completes stabilization!
    let t1 = det.tick(1800, None);
    assert!(
        t1.iter()
            .any(|a| matches!(a, DetectorAction::CandidateReady(_)))
    );

    // 2. Tooltip / glitch appears for 1 frame at 2000ms, then reverts back to Slide 1 at 2200ms
    let mut tooltip = g1.clone();
    fill_gray_rect(&mut tooltip, 100, 80, 90, 40, 20);
    let f_tip = make_low_res(&tooltip, 2000, false);
    let _ = det.on_frame(&f_tip, roi, RoiSource::FullFrameFallback, None);

    let f_revert = make_low_res(&g1, 2200, false);
    let _ = det.on_frame(&f_revert, roi, RoiSource::FullFrameFallback, None);
    let t_after_revert = det.tick(3200, None);
    assert!(
        !t_after_revert
            .iter()
            .any(|a| matches!(a, DetectorAction::CandidateReady(_))),
        "reverted tooltip must not emit CandidateReady"
    );

    // 3. Real Slide 2 arrives in 1 frame + async provide_high_res
    let hr2 = make_slide_raw(1280, 720, 2);
    let lr2 = LowResFrame::from_raw(&hr2, 4000, 320).unwrap();
    let a2 = det.on_frame(&lr2, roi, RoiSource::FullFrameFallback, None);
    let req_id = a2
        .iter()
        .find_map(|a| match a {
            DetectorAction::RequestHighResCompare { request_id, .. } => Some(*request_id),
            _ => None,
        })
        .expect("should request high res");
    let _ = det.provide_high_res(req_id, hr2.clone(), 4050);
    let t2 = det.tick(4800, None);
    let cand2 = t2
        .into_iter()
        .find_map(|a| match a {
            DetectorAction::CandidateReady(c) => Some(c),
            _ => None,
        })
        .expect("Slide 2 should be emitted on tick");
    assert!(cand2.high_res.is_some());
}

#[test]
fn detector_high_sensitivity_single_digit_and_rapid_flips_bounded() {
    let thresholds = VisionThresholds::default();
    let mut smart = SlideDetector::new(CaptureMode::Smart, 800, thresholds.clone(), 3, 1024 * 1024);
    let mut high_sens = SlideDetector::new(
        CaptureMode::HighSensitivity,
        800,
        thresholds,
        3,
        1024 * 1024,
    );
    let roi = NormalizedRoi::full();

    // Base slide with high-res
    let hr_base = make_slide_raw(1280, 720, 1);
    let lr_base = LowResFrame::from_raw(&hr_base, 0, 320).unwrap();

    let _ = smart.on_frame(&lr_base, roi, RoiSource::FullFrameFallback, Some(&hr_base));
    assert_eq!(smart.tick(800, None).len(), 1);
    let _ = high_sens.on_frame(&lr_base, roi, RoiSource::FullFrameFallback, Some(&hr_base));
    assert_eq!(high_sens.tick(800, None).len(), 1);

    // Subtle 1-block change: in 1280x720, 1 block is 80x80; change a 24x32 region (block MAD ~ 15% * ~190? Wait: 24*32=768 / 6400 = 12% of block; wait diff 38 -> block MAD ~ 4.56)
    // In Smart (threshold 6.0), 4.56 < 6.0 -> NOT triggered; in HighSensitivity (threshold 3.6, 1 block), 4.56 > 3.6 -> TRIGGERED!
    let mut hr_subtle = hr_base.clone();
    fill_raw_rect(&mut hr_subtle, 640, 360, 24, 32, [180, 180, 180]); // background is 240 -> diff ~ 60; 768/6400 * 60 = 7.2; try diff ~38 (luma 202) -> 4.56
    fill_raw_rect(&mut hr_subtle, 640, 360, 24, 32, [202, 202, 202]);
    let lr_subtle = LowResFrame::from_raw(&hr_subtle, 1000, 320).unwrap();

    let smart_actions = smart.on_frame(
        &lr_subtle,
        roi,
        RoiSource::FullFrameFallback,
        Some(&hr_subtle),
    );
    let smart_tick = smart.tick(1800, None);
    assert!(
        !smart_actions
            .iter()
            .chain(&smart_tick)
            .any(|a| matches!(a, DetectorAction::CandidateReady(_)))
    );

    let _ = high_sens.on_frame(
        &lr_subtle,
        roi,
        RoiSource::FullFrameFallback,
        Some(&hr_subtle),
    );
    let hs_tick = high_sens.tick(1800, None);
    assert!(
        hs_tick
            .iter()
            .any(|a| matches!(a, DetectorAction::CandidateReady(_))),
        "HighSensitivity should capture subtle single-block digit change"
    );

    // Rapid flips bounded by CandidateRingBuffer (max_frames = 3)
    let mut rapid = SlideDetector::new(
        CaptureMode::Smart,
        800,
        VisionThresholds::default(),
        3,
        64 * 1024 * 1024,
    );
    for (i, v) in [1_u8, 2, 3, 4, 2, 3].iter().enumerate() {
        let hr = make_slide_raw(640, 360, *v);
        let lr = LowResFrame::from_raw(&hr, (i as u64) * 150, 320).unwrap();
        let _ = rapid.on_frame(&lr, roi, RoiSource::FullFrameFallback, Some(&hr));
        assert!(rapid.candidate_buffer().len() <= 3);
    }
    let settled = rapid.tick(2000, None);
    assert!(
        settled
            .iter()
            .any(|a| matches!(a, DetectorAction::CandidateReady(_)))
    );
}

#[test]
fn detector_dynamic_video_and_protected_black_vs_dark_ppt() {
    let mut det = SlideDetector::new(
        CaptureMode::Smart,
        800,
        VisionThresholds::default(),
        3,
        32 * 1024 * 1024,
    );
    let roi = NormalizedRoi::full();

    // Establish initial slide 1
    let g1 = make_gray_slide(320, 180, 1);
    let _ = det.on_frame(
        &make_low_res(&g1, 0, false),
        roi,
        RoiSource::FullFrameFallback,
        None,
    );
    assert_eq!(det.tick(800, None).len(), 1);

    // Dark PPT slide (normal window, NOT full_window_is_zero_black, dark background + white text)
    let mut dark_ppt = GrayFrame::new(320, 180, vec![10; 320 * 180]).unwrap();
    fill_gray_rect(&mut dark_ppt, 40, 40, 220, 40, 230);
    let _ = det.on_frame(
        &make_low_res(&dark_ppt, 1000, false),
        roi,
        RoiSource::FullFrameFallback,
        None,
    );
    assert!(!det.is_protected_black());
    let dark_cap = det.tick(1800, None);
    assert!(
        dark_cap
            .iter()
            .any(|a| matches!(a, DetectorAction::CandidateReady(_)))
    );

    // Pure black loading screen inside ROI (not zero-black full window) -> ignored, reference preserved
    let black_roi = GrayFrame::new(320, 180, vec![2; 320 * 180]).unwrap();
    let _ = det.on_frame(
        &make_low_res(&black_roi, 2000, false),
        roi,
        RoiSource::FullFrameFallback,
        None,
    );
    assert!(!det.is_protected_black());
    assert!(det.tick(2900, None).is_empty());

    // ProtectedBlack: requires >= 3 consecutive full_window_is_zero_black frames
    let zero_frame = make_low_res(&black_roi, 3000, true);
    assert!(
        det.on_frame(&zero_frame, roi, RoiSource::FullFrameFallback, None)
            .is_empty()
    );
    assert!(!det.is_protected_black());
    assert!(
        det.on_frame(
            &make_low_res(&black_roi, 3100, true),
            roi,
            RoiSource::FullFrameFallback,
            None
        )
        .is_empty()
    );
    assert!(!det.is_protected_black());
    let pb_actions = det.on_frame(
        &make_low_res(&black_roi, 3200, true),
        roi,
        RoiSource::FullFrameFallback,
        None,
    );
    assert!(det.is_protected_black());
    assert!(pb_actions.iter().any(|a| matches!(
        a,
        DetectorAction::StateChanged(CaptureStatus::ProtectedBlack)
    )));

    // Recover from ProtectedBlack with normal frame
    let rec = det.on_frame(
        &make_low_res(&dark_ppt, 3500, false),
        roi,
        RoiSource::FullFrameFallback,
        None,
    );
    assert!(!det.is_protected_black());
    assert!(
        rec.iter()
            .any(|a| matches!(a, DetectorAction::StateChanged(CaptureStatus::Capturing)))
    );

    // DynamicVideo: continuous changes > 2500ms
    let mut t = 4000_u64;
    for step in 0..10 {
        let mut vid = make_gray_slide(320, 180, 2);
        fill_gray_rect(
            &mut vid,
            (step * 25) % 240,
            60,
            70,
            70,
            (30 + step * 20) as u8,
        );
        let acts = det.on_frame(
            &make_low_res(&vid, t, false),
            roi,
            RoiSource::FullFrameFallback,
            None,
        );
        assert!(
            !acts
                .iter()
                .any(|a| matches!(a, DetectorAction::CandidateReady(_))),
            "must not capture during continuous video"
        );
        t += 350;
    }
    assert!(det.is_dynamic_video());

    // Video pauses static for stability_wait_ms -> resumes Capturing and captures settled slide
    let exit_acts = det.tick(t + 800, None);
    assert!(!det.is_dynamic_video());
    assert!(
        exit_acts
            .iter()
            .any(|a| matches!(a, DetectorAction::StateChanged(CaptureStatus::Capturing)))
    );
    assert!(
        exit_acts
            .iter()
            .any(|a| matches!(a, DetectorAction::CandidateReady(_)))
    );

    // Manual candidate helper
    let manual: SlideCandidate = det.make_manual_candidate(
        g1.clone(),
        None,
        roi,
        RoiSource::Manual,
        9000,
        CaptureReason::ManualHotkey,
    );
    assert_eq!(manual.reason, CaptureReason::ManualHotkey);
    assert!(!manual.blake3_hex.is_empty());
}

#[test]
fn deduplicator_three_tiers_reappearance_and_digit_preservation() {
    let thresholds = VisionThresholds::default();
    let mut dedup = Deduplicator::new();

    let hr1 = make_slide_raw(1280, 720, 1);
    let lr1 = GrayFrame::from_raw_downscaled(&hr1, 320).unwrap();
    let fp1 = crate::vision::SlideFingerprintInput {
        blake3_hex: blake3_hex_bytes(&hr1.data),
        phash: compute_phash(lr1.as_view()),
        block_luma_means: compute_block_luma_means(lr1.as_view()),
        low_res: lr1.clone(),
        high_res: Some(hr1.clone()),
        mono_ms: 1000,
    };

    // Page1 accepted
    assert_eq!(
        dedup.check_and_register(&fp1, &thresholds, true, true, false),
        DedupDecision::AcceptNew { slide_id: 1 }
    );

    // Consecutive exact duplicate -> Level 1 ExactHash
    assert_eq!(
        dedup.check_and_register(&fp1, &thresholds, true, true, false),
        DedupDecision::SkipDuplicate {
            matched_slide_id: 1,
            level: DedupLevel::ExactHash,
        }
    );

    // Consecutive minor-noise duplicate -> Level 2 SimilarKeepDetail
    let mut hr1_noise = hr1.clone();
    hr1_noise.data[0] = hr1_noise.data[0].saturating_sub(2);
    let lr1_noise = GrayFrame::from_raw_downscaled(&hr1_noise, 320).unwrap();
    let fp1_noise = crate::vision::SlideFingerprintInput {
        blake3_hex: blake3_hex_bytes(&hr1_noise.data),
        phash: compute_phash(lr1_noise.as_view()),
        block_luma_means: compute_block_luma_means(lr1_noise.as_view()),
        low_res: lr1_noise,
        high_res: Some(hr1_noise),
        mono_ms: 1500,
    };
    assert_eq!(
        dedup.check_and_register(&fp1_noise, &thresholds, true, true, false),
        DedupDecision::SkipDuplicate {
            matched_slide_id: 1,
            level: DedupLevel::SimilarKeepDetail,
        }
    );

    // Manual bypass accepts duplicate
    assert_eq!(
        dedup.check_and_register(&fp1, &thresholds, true, true, true),
        DedupDecision::AcceptNew { slide_id: 2 }
    );
    // Remove slide 2 so active goes back to 1
    dedup.remove_slides(&[2]);
    assert_eq!(dedup.active_slide_id(), Some(1));

    // Page1 -> Page1_digit_edit MUST NOT be deduped!
    let mut hr1_digit = hr1.clone();
    fill_raw_rect(&mut hr1_digit, 640, 360, 24, 32, [10, 10, 10]);
    let lr1_digit = GrayFrame::from_raw_downscaled(&hr1_digit, 320).unwrap();
    let fp1_digit = crate::vision::SlideFingerprintInput {
        blake3_hex: blake3_hex_bytes(&hr1_digit.data),
        phash: compute_phash(lr1_digit.as_view()),
        block_luma_means: compute_block_luma_means(lr1_digit.as_view()),
        low_res: lr1_digit,
        high_res: Some(hr1_digit),
        mono_ms: 2000,
    };
    assert_eq!(
        dedup.check_and_register(&fp1_digit, &thresholds, true, true, false),
        DedupDecision::AcceptNew { slide_id: 3 }
    );

    // Page2 accepted
    let hr2 = make_slide_raw(1280, 720, 2);
    let lr2 = GrayFrame::from_raw_downscaled(&hr2, 320).unwrap();
    let fp2 = crate::vision::SlideFingerprintInput {
        blake3_hex: blake3_hex_bytes(&hr2.data),
        phash: compute_phash(lr2.as_view()),
        block_luma_means: compute_block_luma_means(lr2.as_view()),
        low_res: lr2,
        high_res: Some(hr2),
        mono_ms: 3000,
    };
    assert_eq!(
        dedup.check_and_register(&fp2, &thresholds, true, true, false),
        DedupDecision::AcceptNew { slide_id: 4 }
    );

    // Page1 reappears after Page2 -> Level 3 RecordReappearance { matched_slide_id: 1 }
    assert_eq!(
        dedup.check_and_register(&fp1, &thresholds, true, true, false),
        DedupDecision::RecordReappearance {
            matched_slide_id: 1
        }
    );
    assert_eq!(dedup.active_slide_id(), Some(1));

    // Immediate next frame of Page1 hits Level 1 ExactHash against updated active_slide_id == 1
    assert_eq!(
        dedup.check_and_register(&fp1, &thresholds, true, true, false),
        DedupDecision::SkipDuplicate {
            matched_slide_id: 1,
            level: DedupLevel::ExactHash,
        }
    );
}

#[test]
fn deduplicator_bounds_high_res_memory_to_active_slide_across_60_1080p_slides() {
    let thresholds = VisionThresholds::default();
    let mut dedup = Deduplicator::new();
    let one_1080p_bytes = 1920 * 1080 * 4;

    let mut first_fp = None;
    for i in 0_u32..60 {
        let mut hr = make_solid_raw(1920, 1080, 240, 240, 240, PixelFormat::Bgra8);
        // Distinct large visual layout per slide so none match as duplicates
        let x = (i % 10) * 160 + 40;
        let y = (i / 10) * 140 + 40;
        fill_raw_rect(&mut hr, x, y, 220, 120, [20, 40, ((i * 37) % 255) as u8]);
        fill_raw_rect(
            &mut hr,
            (x + 300) % 1600,
            (y + 200) % 800,
            280,
            150,
            [((i * 53) % 255) as u8, 80, 30],
        );

        let lr = GrayFrame::from_raw_downscaled(&hr, 320).unwrap();
        let fp = crate::vision::SlideFingerprintInput {
            blake3_hex: blake3_hex_bytes(&hr.data),
            phash: compute_phash(lr.as_view()),
            block_luma_means: compute_block_luma_means(lr.as_view()),
            low_res: lr,
            high_res: Some(hr),
            mono_ms: (i as u64 + 1) * 1000,
        };
        if i == 0 {
            first_fp = Some(fp.clone());
        }

        let decision = dedup.check_and_register(&fp, &thresholds, true, true, false);
        assert_eq!(
            decision,
            DedupDecision::AcceptNew {
                slide_id: i as u64 + 1
            }
        );
        assert_eq!(dedup.retained_high_res_count(), 1);
        assert_eq!(dedup.retained_high_res_bytes(), one_1080p_bytes);
    }

    assert_eq!(dedup.len(), 60);

    // Reappearance of slide 1 must also keep at most 1 high_res frame (clearing slide 60's buffer)
    let fp1 = first_fp.unwrap();
    assert_eq!(
        dedup.check_and_register(&fp1, &thresholds, true, true, false),
        DedupDecision::RecordReappearance {
            matched_slide_id: 1
        }
    );
    assert_eq!(dedup.active_slide_id(), Some(1));
    assert_eq!(dedup.retained_high_res_count(), 1);
    assert_eq!(dedup.retained_high_res_bytes(), one_1080p_bytes);

    // register_existing must also clear previous active slide's high_res buffer
    dedup.register_existing(99, fp1);
    assert_eq!(dedup.active_slide_id(), Some(99));
    assert_eq!(dedup.retained_high_res_count(), 1);
    assert_eq!(dedup.retained_high_res_bytes(), one_1080p_bytes);
}

#[test]
fn regression_two_cluster_cursor_motion_pip_tolerance_roi_recrop_flush_and_level3_digit_edit() {
    let thresholds = VisionThresholds::default();

    // 1. Two-cluster separated cursor motion (old cursor at (200,200) -> new cursor at (520,380),
    //    each 10x10 <= 16x16 cursor_ignore_radius_px) must be suppressed as cursor movement!
    let base_hr = make_slide_raw(1280, 720, 1);
    let mut old_cursor_hr = base_hr.clone();
    fill_raw_rect(&mut old_cursor_hr, 200, 200, 10, 10, [255, 20, 20]);
    let mut new_cursor_hr = base_hr.clone();
    fill_raw_rect(&mut new_cursor_hr, 520, 380, 10, 10, [255, 20, 20]);
    let cursor_move_ver = verify_high_res_detail(&old_cursor_hr, &new_cursor_hr, &[], 8.0, 12, 16);
    assert!(
        !cursor_move_ver.has_substantive_change,
        "Separated old+new cursor patches must be suppressed: {cursor_move_ver:?}"
    );

    // 2. Non-consecutive Level-3 template single-digit edit (Slide 1 -> Slide 2 -> Slide 1_edited):
    //    Even after Slide 1's full 4K/1080p high_res buffer is evicted on Slide 2, the retained
    //    640p detail digest must preserve Slide 1_edited as AcceptNew while keeping high_res <= 1!
    let mut dedup = Deduplicator::new();
    let make_fp = |hr: &RawImageFrame, ms: u64| {
        let lr = GrayFrame::from_raw_downscaled(hr, 320).unwrap();
        crate::vision::SlideFingerprintInput {
            blake3_hex: blake3_hex_bytes(&hr.data),
            phash: compute_phash(lr.as_view()),
            block_luma_means: compute_block_luma_means(lr.as_view()),
            low_res: lr,
            high_res: Some(hr.clone()),
            mono_ms: ms,
        }
    };
    let s1_hr = make_slide_raw(1280, 720, 1);
    let s2_hr = make_slide_raw(1280, 720, 2);
    let mut s1_edited_hr = s1_hr.clone();
    fill_raw_rect(&mut s1_edited_hr, 640, 360, 22, 30, [15, 15, 15]);

    assert_eq!(
        dedup.check_and_register(&make_fp(&s1_hr, 1000), &thresholds, true, true, false),
        DedupDecision::AcceptNew { slide_id: 1 }
    );
    assert_eq!(
        dedup.check_and_register(&make_fp(&s2_hr, 2000), &thresholds, true, true, false),
        DedupDecision::AcceptNew { slide_id: 2 }
    );
    assert_eq!(dedup.retained_high_res_count(), 1);
    assert_eq!(
        dedup.check_and_register(
            &make_fp(&s1_edited_hr, 3000),
            &thresholds,
            true,
            true,
            false
        ),
        DedupDecision::AcceptNew { slide_id: 3 },
        "Non-consecutive single-digit edit on Slide 1 template must not be falsely merged into Slide 1"
    );
    assert_eq!(dedup.retained_high_res_count(), 1);

    // 3. Confined corner speaker-webcam PiP motion must allow slide capture without locking into DynamicVideo
    let mut det = SlideDetector::new(
        CaptureMode::Smart,
        600,
        thresholds.clone(),
        4,
        32 * 1024 * 1024,
    );
    let full_roi = NormalizedRoi::full();
    let g1 = make_gray_slide(320, 180, 1);
    let _ = det.on_frame(
        &make_low_res(&g1, 0, false),
        full_roi,
        RoiSource::FullFrameFallback,
        None,
    );
    assert_eq!(det.tick(600, None).len(), 1);

    // Flip to Slide 2 while a small bottom-right corner PiP (36x24 in 320x180 -> <= 4 blocks, <3% area) animates every 200ms
    let base_g2 = make_gray_slide(320, 180, 2);
    let mut captured_slide_2 = false;
    for step in 0..16_u64 {
        let mut g2_pip = base_g2.clone();
        let pip_luma = ((step * 37) % 220 + 20) as u8;
        fill_gray_rect(&mut g2_pip, 280, 152, 36, 24, pip_luma);
        let acts = det.on_frame(
            &make_low_res(&g2_pip, 1000 + step * 200, false),
            full_roi,
            RoiSource::FullFrameFallback,
            None,
        );
        if acts
            .iter()
            .any(|a| matches!(a, DetectorAction::CandidateReady(_)))
        {
            captured_slide_2 = true;
        }
    }
    assert!(
        !det.is_dynamic_video(),
        "Confined corner PiP webcam must not lock detector into DynamicVideo"
    );
    assert!(
        captured_slide_2,
        "Slide 2 flip must still stabilize and capture despite localized corner PiP motion"
    );

    // 4. Mid-session ROI shift on an unchanged slide must re-crop reference without false duplicate capture
    let mut det_roi = SlideDetector::new(
        CaptureMode::Smart,
        600,
        thresholds.clone(),
        4,
        32 * 1024 * 1024,
    );
    let _ = det_roi.on_frame(
        &make_low_res(&g1, 0, false),
        full_roi,
        RoiSource::FullFrameFallback,
        None,
    );
    assert_eq!(det_roi.tick(600, None).len(), 1);

    let narrower_roi = NormalizedRoi::new_clamped(0.05, 0.05, 0.85, 0.85);
    let roi_acts = det_roi.on_frame(
        &make_low_res(&g1, 1200, false),
        narrower_roi,
        RoiSource::Manual,
        None,
    );
    let roi_tick = det_roi.tick(2000, None);
    assert!(
        !roi_acts
            .iter()
            .chain(&roi_tick)
            .any(|a| matches!(a, DetectorAction::CandidateReady(_))),
        "ROI shift on the same unchanged slide must re-crop reference instead of emitting a duplicate candidate"
    );

    // 5. flush_pending emits an unstabilized pending slide cleanly when the user stops capture immediately after flipping
    let g3 = make_gray_slide(320, 180, 3);
    let _ = det_roi.on_frame(
        &make_low_res(&g3, 2500, false),
        narrower_roi,
        RoiSource::Manual,
        None,
    );
    let flushed = det_roi.flush_pending(2600, None);
    assert!(
        flushed
            .iter()
            .any(|a| matches!(a, DetectorAction::CandidateReady(_))),
        "flush_pending on session stop must rescue an in-flight pending slide flip"
    );
}

#[test]
fn regression_dynamic_video_pip_exit_single_bullet_revert_and_dark_theme_roi() {
    let thresholds = VisionThresholds::default();
    let full_roi = NormalizedRoi::full();

    // 1. Entering DynamicVideo and then pausing onto a static new slide with an active corner PiP
    //    must exit DynamicVideo cleanly and capture the settled slide instead of staying trapped.
    let mut det = SlideDetector::new(
        CaptureMode::Smart,
        600,
        thresholds.clone(),
        4,
        32 * 1024 * 1024,
    );
    let g1 = make_gray_slide(320, 180, 1);
    let _ = det.on_frame(
        &make_low_res(&g1, 0, false),
        full_roi,
        RoiSource::FullFrameFallback,
        None,
    );
    assert_eq!(det.tick(600, None).len(), 1);

    let mut t = 1000_u64;
    for step in 0..10_u32 {
        let mut vid = make_gray_slide(320, 180, 2);
        fill_gray_rect(
            &mut vid,
            (step * 28) % 220,
            50,
            80,
            80,
            (30 + step * 20) as u8,
        );
        let _ = det.on_frame(
            &make_low_res(&vid, t, false),
            full_roi,
            RoiSource::FullFrameFallback,
            None,
        );
        t += 350;
    }
    assert!(det.is_dynamic_video());

    // Now the video stops on Slide 3 while a small corner PiP (36x24) continues moving every 200ms.
    let g3_base = make_gray_slide(320, 180, 3);
    let mut exited_and_captured = false;
    for step in 0..14_u64 {
        let mut g3_pip = g3_base.clone();
        fill_gray_rect(
            &mut g3_pip,
            280,
            152,
            36,
            24,
            ((step * 43) % 210 + 25) as u8,
        );
        let acts = det.on_frame(
            &make_low_res(&g3_pip, t + step * 200, false),
            full_roi,
            RoiSource::FullFrameFallback,
            None,
        );
        if acts
            .iter()
            .any(|a| matches!(a, DetectorAction::CandidateReady(_)))
        {
            exited_and_captured = true;
        }
    }
    assert!(
        !det.is_dynamic_video(),
        "Corner PiP webcam must not permanently trap SlideDetector in DynamicVideo"
    );
    assert!(
        exited_and_captured,
        "Settled slide after DynamicVideo must be captured despite corner PiP"
    );

    // 2. One-off progressive bullet reveal (single frame, hot_block_streaks < 3) in HighSensitivity
    //    must NOT be swallowed as a PiP webcam overlay.
    let mut det_bullet = SlideDetector::new(
        CaptureMode::HighSensitivity,
        500,
        thresholds.clone(),
        4,
        32 * 1024 * 1024,
    );
    let base_slide = make_gray_slide(320, 180, 1);
    let _ = det_bullet.on_frame(
        &make_low_res(&base_slide, 0, false),
        full_roi,
        RoiSource::FullFrameFallback,
        None,
    );
    assert_eq!(det_bullet.tick(500, None).len(), 1);

    // Add a localized bullet box in the bottom-right corner on a single frame and hold steady.
    let mut bullet_slide = base_slide.clone();
    fill_gray_rect(&mut bullet_slide, 278, 150, 36, 22, 20);
    let _ = det_bullet.on_frame(
        &make_low_res(&bullet_slide, 1000, false),
        full_roi,
        RoiSource::FullFrameFallback,
        None,
    );
    assert!(det_bullet.needs_tick());
    let bullet_acts = det_bullet.tick(1600, None);
    assert!(
        bullet_acts
            .iter()
            .any(|a| matches!(a, DetectorAction::CandidateReady(_))),
        "One-off localized bullet reveal must not be suppressed as persistent PiP"
    );

    // 3. revert_failed_candidate restores confirmed_reference so a failed high-res readback
    //    allows the slide to re-trigger on the next frame instead of silently losing the slide.
    let mut det_revert = SlideDetector::new(
        CaptureMode::Smart,
        500,
        thresholds.clone(),
        4,
        32 * 1024 * 1024,
    );
    let _ = det_revert.on_frame(
        &make_low_res(&g1, 0, false),
        full_roi,
        RoiSource::FullFrameFallback,
        None,
    );
    assert_eq!(det_revert.tick(500, None).len(), 1);

    let g2 = make_gray_slide(320, 180, 2);
    let _ = det_revert.on_frame(
        &make_low_res(&g2, 1000, false),
        full_roi,
        RoiSource::FullFrameFallback,
        None,
    );
    let emitted = det_revert.tick(1600, None);
    let candidate_id = emitted
        .iter()
        .find_map(|a| match a {
            DetectorAction::CandidateReady(c) => Some(c.candidate_id),
            _ => None,
        })
        .expect("Expected CandidateReady for g2");
    assert!(
        emitted
            .iter()
            .any(|action| matches!(action, DetectorAction::CandidateReady(c) if c.mono_ms == 1000)),
        "The audio cue must point to the first stable frame, not the later confirmation"
    );
    // Simulate high-res readback failure -> revert committed reference back to g1.
    det_revert.revert_failed_candidate(candidate_id);

    // Next frame still showing g2 must now trigger a fresh candidate!
    let _ = det_revert.on_frame(
        &make_low_res(&g2, 2000, false),
        full_roi,
        RoiSource::FullFrameFallback,
        None,
    );
    let retry_acts = det_revert.tick(2600, None);
    assert!(
        retry_acts
            .iter()
            .any(|a| matches!(a, DetectorAction::CandidateReady(_))),
        "After revert_failed_candidate, the uncaptured slide must re-trigger cleanly"
    );

    // 4. Dark-theme medium-luma (~45) full-bleed slide with interior content must NOT be
    //    over-cropped by bilateral medium-dark trim.
    let mut rd_dark = RegionDetector::new(2);
    let mut dark_slide = GrayFrame::new(320, 180, vec![45; 320 * 180]).unwrap();
    fill_gray_rect(&mut dark_slide, 28, 22, 264, 24, 210);
    fill_gray_rect(&mut dark_slide, 28, 64, 120, 90, 140);
    fill_gray_rect(&mut dark_slide, 168, 64, 124, 90, 160);
    let dark_dec = rd_dark.detect_region(
        &dark_slide.as_view(),
        PixelSize {
            width: 1920,
            height: 1080,
        },
        CaptureMode::Smart,
        None,
        None,
    );
    assert!(
        dark_dec.roi.width >= 0.90 && dark_dec.roi.height >= 0.90,
        "Full-bleed dark-theme slide must not be aggressively cropped: {:?}",
        dark_dec.roi
    );

    // 5. Adapter-suggested top/bottom toolbar trims must be visually verified before cropping:
    //    a light-themed main window or fullscreen slide without dark top/bottom meeting chrome
    //    must keep full top-to-bottom height (y=0, height=1).
    let mut rd_no_chrome = RegionDetector::new(2);
    let mut main_win = GrayFrame::new(320, 180, vec![245; 320 * 180]).unwrap();
    fill_gray_rect(&mut main_win, 12, 8, 296, 18, 225); // light header inside window
    fill_gray_rect(&mut main_win, 24, 40, 200, 60, 180);
    fill_gray_rect(&mut main_win, 24, 140, 260, 28, 232); // light bottom input area
    let hint = RegionProposal {
        roi: NormalizedRoi::new_clamped(0.0, 0.06, 1.0, 0.84),
        confidence: 0.80,
        has_right_sidebar_hint: true,
    };
    let uncropped = rd_no_chrome.detect_region(
        &main_win.as_view(),
        PixelSize {
            width: 1305,
            height: 906,
        },
        CaptureMode::Smart,
        Some(hint),
        None,
    );
    assert!(
        uncropped.roi.y <= 0.005 && uncropped.roi.y + uncropped.roi.height >= 0.995,
        "Window without dark meeting toolbars must not be cropped top/bottom: {:?}",
        uncropped.roi
    );
}

#[test]
fn detector_provide_high_res_finalizes_oversized_frame_without_dropping() {
    // Tiny 1 MiB ring buffer budget vs 1280x720 BGRA frame (~3.68 MiB > 1 MiB).
    let mut det = SlideDetector::new(
        CaptureMode::Smart,
        800,
        VisionThresholds::default(),
        3,
        1024 * 1024,
    );
    let roi = NormalizedRoi::full();
    let hr1 = make_slide_raw(1280, 720, 1);
    let lr1 = LowResFrame::from_raw(&hr1, 0, 320).unwrap();

    let actions = det.on_frame(&lr1, roi, RoiSource::FullFrameFallback, None);
    let req_id = actions
        .iter()
        .find_map(|a| match a {
            DetectorAction::RequestHighResCompare { request_id, .. } => Some(*request_id),
            _ => None,
        })
        .expect("initial frame should request high-res");

    // Supply oversized high-res once stability window has elapsed -> must finalize directly with high_res!
    let follow = det.provide_high_res(req_id, hr1.clone(), 900);
    let cand = follow
        .into_iter()
        .find_map(|a| match a {
            DetectorAction::CandidateReady(c) => Some(c),
            _ => None,
        })
        .expect("oversized frame should finalize directly when stability elapsed");
    assert!(
        cand.high_res.is_some(),
        "CandidateReady must carry the oversized high-res payload directly"
    );
}
