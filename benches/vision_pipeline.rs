use criterion::{Criterion, criterion_group, criterion_main};
use meeting_capture::export::Exporter;
use meeting_capture::storage::encode_png_atomic;
use meeting_capture::vision::{
    Deduplicator, GrayFrame, LowResFrame, RegionDetector, SlideDetector, SlideFingerprintInput,
    blake3_hex_bytes, compute_block_luma_means, compute_phash, verify_high_res_detail,
};
use meeting_capture::{
    AppConfig, CaptureMode, ExportSlideInput, NormalizedRoi, PdfLayoutMode, PixelFormat, PixelSize,
    RawImageFrame, RegionProposal, RoiSource, VisionThresholds,
};
use std::hint::black_box;
use std::path::PathBuf;
use std::time::{SystemTime, UNIX_EPOCH};

fn make_synthetic_1080p(seed: u8) -> RawImageFrame {
    let w = 1920u32;
    let h = 1080u32;
    let mut data = vec![0u8; (w * h * 4) as usize];
    for y in 0..h {
        for x in 0..w {
            let idx = ((y * w + x) * 4) as usize;
            let in_header = y < 140;
            let in_block = (160..900).contains(&x) && (220..820).contains(&y);
            let (r, g, b) = if in_header {
                (28u8, 62u8, 120u8)
            } else if in_block {
                (
                    seed.wrapping_add((x % 180) as u8),
                    seed.wrapping_add((y % 180) as u8),
                    140u8,
                )
            } else {
                (244u8, 246u8, 250u8)
            };
            data[idx] = b;
            data[idx + 1] = g;
            data[idx + 2] = r;
            data[idx + 3] = 255;
        }
    }
    RawImageFrame {
        width: w,
        height: h,
        format: PixelFormat::Bgra8,
        data,
    }
}

fn bench_region_detector(c: &mut Criterion) {
    let frame = make_synthetic_1080p(10);
    let low_res = GrayFrame::from_raw_downscaled(&frame, 320).unwrap();
    let proposal = RegionProposal {
        roi: NormalizedRoi::new_clamped(0.0, 0.05, 1.0, 0.85),
        confidence: 0.85,
        has_right_sidebar_hint: true,
    };
    let size = PixelSize {
        width: 1920,
        height: 1080,
    };
    let mut rd = RegionDetector::new(3);

    c.bench_function("region_detector_1080p", |b| {
        b.iter(|| {
            let dec = rd.detect_region(
                black_box(&low_res.as_view()),
                size,
                CaptureMode::Smart,
                Some(proposal.clone()),
                None,
            );
            black_box(dec)
        });
    });
}

fn bench_slide_detector_and_high_res(c: &mut Criterion) {
    let hr_a = make_synthetic_1080p(10);
    let mut hr_b = hr_a.clone();
    // Modify a 120x80 region to exercise local grid + high-res detail check
    for y in 400..480u32 {
        for x in 600..720u32 {
            let idx = ((y * 1920 + x) * 4) as usize;
            hr_b.data[idx] = 20;
            hr_b.data[idx + 1] = 20;
            hr_b.data[idx + 2] = 220;
        }
    }

    let cfg = AppConfig::default();
    let mut det = SlideDetector::from_config(&cfg);
    let roi = NormalizedRoi::full();
    let lr_a = LowResFrame::from_raw(&hr_a, 0, 320).unwrap();
    let _ = det.on_frame(&lr_a, roi, RoiSource::FullFrameFallback, Some(&hr_a));
    let _ = det.tick(900, None);

    c.bench_function("slide_detector_1080p_downscale_and_analyze", |b| {
        let mut t = 1000u64;
        b.iter(|| {
            t += 250;
            let lr = LowResFrame::from_raw(black_box(&hr_a), t, 320).unwrap();
            let acts = det.on_frame(&lr, roi, RoiSource::FullFrameFallback, None);
            black_box(acts)
        });
    });

    // 16 x 9 grid of 120 px squares: the edited area lies in cell (5, 3).
    // Include three neighboring cells, as the detector often does at a boundary.
    let blocks = [52, 53, 68, 69];
    let probe = verify_high_res_detail(&hr_a, &hr_b, &blocks, 8.0, 12, 16);
    assert_eq!(probe.verified_changed_blocks, 1);
    c.bench_function("verify_changed_detail_1080p", |b| {
        b.iter(|| {
            let res =
                verify_high_res_detail(black_box(&hr_a), black_box(&hr_b), &blocks, 8.0, 12, 16);
            black_box(res)
        });
    });
}

fn bench_deduplicator(c: &mut Criterion) {
    let thresholds = VisionThresholds::default();
    let hr1 = make_synthetic_1080p(10);
    let hr2 = make_synthetic_1080p(75);
    let mut hr2_noisy = hr2.clone();
    hr2_noisy.data[0] = hr2_noisy.data[0].wrapping_add(1);
    let lr1 = GrayFrame::from_raw_downscaled(&hr1, 320).unwrap();
    let lr2 = GrayFrame::from_raw_downscaled(&hr2, 320).unwrap();
    let lr2_noisy = GrayFrame::from_raw_downscaled(&hr2_noisy, 320).unwrap();

    let fp1 = SlideFingerprintInput {
        blake3_hex: blake3_hex_bytes(&hr1.data),
        phash: compute_phash(lr1.as_view()),
        block_luma_means: compute_block_luma_means(lr1.as_view()),
        low_res: lr1,
        high_res: Some(hr1),
        mono_ms: 1000,
    };
    let fp2 = SlideFingerprintInput {
        blake3_hex: blake3_hex_bytes(&hr2.data),
        phash: compute_phash(lr2.as_view()),
        block_luma_means: compute_block_luma_means(lr2.as_view()),
        low_res: lr2,
        high_res: Some(hr2),
        mono_ms: 2000,
    };
    let fp2_noisy = SlideFingerprintInput {
        blake3_hex: blake3_hex_bytes(&hr2_noisy.data),
        phash: compute_phash(lr2_noisy.as_view()),
        block_luma_means: compute_block_luma_means(lr2_noisy.as_view()),
        low_res: lr2_noisy,
        high_res: Some(hr2_noisy),
        mono_ms: 2500,
    };

    let mut dedup = Deduplicator::new();
    let _ = dedup.check_and_register(&fp1, &thresholds, true, true, false);
    let _ = dedup.check_and_register(&fp2, &thresholds, true, true, false);

    assert!(matches!(
        dedup.check_and_register(&fp2_noisy, &thresholds, true, true, false),
        meeting_capture::vision::DedupDecision::SkipDuplicate {
            level: meeting_capture::vision::DedupLevel::SimilarKeepDetail,
            ..
        }
    ));
    // Benchmarks full Level-2 perceptual + SSIM + 1080p high-res detail verification
    // (avoiding trivial Level-1 BLAKE3 exact-hash short-circuit).
    c.bench_function("deduplicator_3tier_check", |b| {
        b.iter(|| {
            let dec =
                dedup.check_and_register(black_box(&fp2_noisy), &thresholds, true, true, false);
            black_box(dec)
        });
    });

    // Force a complete history walk. All but the oldest slide fail the pHash
    // gate. Alternate two exact matches so neither is the active slide.
    let mut history = Deduplicator::new();
    let first = SlideFingerprintInput {
        high_res: None,
        ..fp1.clone()
    };
    let second = SlideFingerprintInput {
        blake3_hex: "second".into(),
        phash: !first.phash,
        ..first.clone()
    };
    history.register_existing(1, first.clone());
    history.register_existing(2, second.clone());
    for id in 3..=256 {
        history.register_existing(
            id,
            SlideFingerprintInput {
                blake3_hex: id.to_string(),
                phash: first.phash ^ 0xaaaa_aaaa_aaaa_aaaa,
                ..first.clone()
            },
        );
    }
    c.bench_function("deduplicator_256_history_two_returns", |b| {
        b.iter(|| {
            for fp in [&first, &second] {
                let decision =
                    history.check_and_register(black_box(fp), &thresholds, true, true, false);
                black_box(decision);
            }
        });
    });
}

fn bench_history(c: &mut Criterion) {
    use meeting_capture::SlideRecord;
    use meeting_capture::session::{SessionManager, SessionManifest};
    let root = std::env::temp_dir().join(format!(
        "mc-bench-history-{}-{}",
        std::process::id(),
        SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .unwrap()
            .as_nanos()
    ));
    let manager = SessionManager::new(&root);
    let mut manifest = SessionManifest {
        slides: (1..=500)
            .map(|id| SlideRecord {
                index: id,
                slide_id: id.into(),
                filename: format!("slide_{id:04}.png"),
                thumbnail_filename: format!("thumb_{id:04}.png"),
                blake3_hex: "a".repeat(64),
                ..Default::default()
            })
            .collect(),
        ..Default::default()
    };
    for n in 0..40 {
        manifest.session_id = format!("session-{n}");
        let dir = manager.sessions_dir().join(&manifest.session_id);
        std::fs::create_dir_all(&dir).unwrap();
        std::fs::write(
            dir.join("session.json"),
            serde_json::to_vec_pretty(&manifest).unwrap(),
        )
        .unwrap();
    }
    let catalog = manager.list_sessions().unwrap();
    assert_eq!(catalog.len(), 40);
    assert_eq!(catalog.iter().map(|s| s.slide_count).sum::<usize>(), 20_000);
    c.bench_function("gallery_first_scan_40x500", |b| {
        b.iter(|| black_box(SessionManager::new(&root).list_sessions().unwrap()));
    });
    c.bench_function("gallery_refresh_40x500", |b| {
        b.iter(|| black_box(manager.list_sessions().unwrap()));
    });
    std::fs::remove_dir_all(root).unwrap();
}

fn bench_export_pdf(c: &mut Criterion) {
    let nanos = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_nanos())
        .unwrap_or(0);
    let dir: PathBuf =
        std::env::temp_dir().join(format!("mc_bench_pdf_{}_{}", std::process::id(), nanos));
    std::fs::create_dir_all(&dir).unwrap();

    let p1 = dir.join("slide_1.png");
    let p2 = dir.join("slide_2.png");
    let out_pdf = dir.join("bench_out.pdf");

    let f1 = make_synthetic_1080p(15);
    let f2 = make_synthetic_1080p(90);
    encode_png_atomic(&p1, &f1).unwrap();
    encode_png_atomic(&p2, &f2).unwrap();

    let inputs = vec![
        ExportSlideInput {
            image_path: p1,
            title: Some("Slide 1".into()),
        },
        ExportSlideInput {
            image_path: p2,
            title: Some("Slide 2".into()),
        },
    ];

    c.bench_function("exporter_pdf_2_slides_1080p_flatedecode", |b| {
        b.iter(|| {
            let pages = Exporter::export_pdf(
                black_box(&inputs),
                black_box(&out_pdf),
                PdfLayoutMode::OriginalAspect,
            )
            .unwrap();
            black_box(pages)
        });
    });

    let _ = std::fs::remove_dir_all(&dir);
}

criterion_group!(
    vision_benches,
    bench_region_detector,
    bench_slide_detector_and_high_res,
    bench_deduplicator,
    bench_history,
    bench_export_pdf
);
criterion_main!(vision_benches);
