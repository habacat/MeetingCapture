use flate2::read::ZlibDecoder;
use lopdf::Document;
use meeting_capture::export::Exporter;
use meeting_capture::session::SessionManager;
use meeting_capture::storage::{
    ThumbnailCache, decode_png_to_rgba, encode_png_atomic, sanitize_filename_component,
};
use meeting_capture::vision::{
    DedupDecision, Deduplicator, GrayFrame, SlideFingerprintInput, blake3_hex_bytes,
    compute_block_luma_means, compute_phash,
};
use meeting_capture::{
    AppConfig, AppKind, BindingMode, CaptureMode, CaptureReason, CustomProcessRule,
    ExportSlideInput, NormalizedRoi, PdfLayoutMode, PixelFormat, RawImageFrame, ReappearanceEvent,
    RoiSource, SessionLifecycleStatus, SlideRecord,
};
use std::io::Read;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};
use std::time::{SystemTime, UNIX_EPOCH};

static TEMP_SEQ: AtomicU64 = AtomicU64::new(1);

struct TempTestDir {
    path: PathBuf,
}

impl TempTestDir {
    fn new(label: &str) -> Self {
        let nanos = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .map(|d| d.as_nanos())
            .unwrap_or(0);
        let seq = TEMP_SEQ.fetch_add(1, Ordering::Relaxed);
        let path = std::env::temp_dir().join(format!(
            "mc_ac4_{}_{}_{}_{}",
            label,
            std::process::id(),
            nanos,
            seq
        ));
        let _ = std::fs::remove_dir_all(&path);
        std::fs::create_dir_all(&path).expect("create isolated temp dir");
        Self { path }
    }
}

impl Drop for TempTestDir {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.path);
    }
}

fn make_bgra_slide(width: u32, height: u32, seed: u8) -> (RawImageFrame, Vec<u8>) {
    let mut bgra = Vec::with_capacity((width * height * 4) as usize);
    let mut expected_rgb = Vec::with_capacity((width * height * 3) as usize);
    for y in 0..height {
        for x in 0..width {
            let r = seed.wrapping_add(((x * 29 + y * 7) % 247) as u8);
            let g = seed.wrapping_add(((x * 13 + y * 31) % 247) as u8);
            let b = seed.wrapping_add(((x * 17 + y * 19) % 247) as u8);
            bgra.extend_from_slice(&[b, g, r, 255]);
            expected_rgb.extend_from_slice(&[r, g, b]);
        }
    }
    (
        RawImageFrame {
            width,
            height,
            format: PixelFormat::Bgra8,
            data: bgra,
        },
        expected_rgb,
    )
}

fn make_slide_record(slide_id: u64, index: u32, frame: &RawImageFrame) -> SlideRecord {
    let lr = GrayFrame::from_raw_downscaled(frame, 320).unwrap();
    SlideRecord {
        slide_id,
        index,
        filename: format!("slide_{index:04}.png"),
        thumbnail_filename: format!("thumb_{index:04}.png"),
        width: frame.width,
        height: frame.height,
        captured_at_utc: "2026-12-10T08:10:00Z".into(),
        captured_mono_ms: slide_id * 1000,
        blake3_hex: blake3_hex_bytes(&frame.data),
        phash: compute_phash(lr.as_view()),
        capture_reason: CaptureReason::AutoSlideChange,
        roi_used: NormalizedRoi::full(),
        roi_source: RoiSource::AppLayoutRule,
        audio_offset_ms: None,
        reappearances: Vec::new(),
    }
}

fn assert_no_tmp_files_recursive(dir: &Path) {
    if !dir.is_dir() {
        return;
    }
    for entry in std::fs::read_dir(dir).unwrap() {
        let entry = entry.unwrap();
        let path = entry.path();
        if path.is_dir() {
            assert_no_tmp_files_recursive(&path);
        } else if let Some(name) = path.file_name().and_then(|n| n.to_str()) {
            assert!(
                !name.ends_with(".tmp"),
                "Found lingering temporary file: {}",
                path.display()
            );
        }
    }
}

// ============================================================================
// 1. AppConfig TOML Persistence, Clamping & Atomic Write
// ============================================================================

#[test]
fn ac4_toml_config_persistence_clamping_and_atomic_write() {
    let tmp = TempTestDir::new("config");

    let mut cfg = AppConfig {
        schema_version: 0,
        analysis_hz: 120.0,
        stability_wait_ms: 50,
        capture_mode: CaptureMode::HighSensitivity,
        binding_mode: BindingMode::CustomProcessRule,
        first_bind_confirmed: true,
        confirmed_apps: vec!["WeMeetApp.exe".into(), "wemeetapp.exe".into()],
        hotkey: "   ".into(),
        max_candidate_frames: 99,
        max_candidate_cache_bytes: 512,
        thumbnail_cache_bytes: 1024,
        ..Default::default()
    };
    cfg.vision_thresholds.global_mad_threshold = -1.0;
    cfg.vision_thresholds.changed_area_threshold = 2.0;
    cfg.vision_thresholds.ssim_threshold = 1.2;
    cfg.vision_thresholds.grid_changed_blocks_threshold = 0;
    cfg.vision_thresholds.roi_stability_frames = 100;
    cfg.custom_process_rules.push(CustomProcessRule {
        name: "  Custom Meet  ".into(),
        exe_name: "  MeetApp.EXE ".into(),
        class_name_contains: Some("Main".into()),
        title_contains: None,
        enabled: true,
    });
    cfg.region_memories.insert(
        "WeMeetApp.exe".into(),
        NormalizedRoi::new_clamped(0.05, 0.08, 0.85, 0.80),
    );

    cfg.save_to_dir(&tmp.path).unwrap();
    assert!(tmp.path.join("config.toml").is_file());
    assert_no_tmp_files_recursive(&tmp.path);

    let loaded = AppConfig::with_root_dir(&tmp.path).unwrap();
    assert_eq!(loaded.schema_version, 1);
    assert_eq!(loaded.analysis_hz, 10.0);
    assert_eq!(loaded.stability_wait_ms, 300);
    assert_eq!(loaded.capture_mode, CaptureMode::HighSensitivity);
    assert_eq!(loaded.binding_mode, BindingMode::CustomProcessRule);
    assert!(loaded.first_bind_confirmed);
    assert_eq!(loaded.confirmed_apps, vec!["wemeetapp.exe".to_string()]);
    assert_eq!(loaded.hotkey, "Ctrl+Shift+S");
    assert_eq!(loaded.max_candidate_frames, 8);
    assert_eq!(loaded.max_candidate_cache_bytes, 4 * 1024 * 1024);
    assert_eq!(loaded.thumbnail_cache_bytes, 4 * 1024 * 1024);
    assert_eq!(loaded.vision_thresholds.global_mad_threshold, 0.5);
    assert_eq!(loaded.vision_thresholds.changed_area_threshold, 0.9);
    assert!((loaded.vision_thresholds.ssim_threshold - 0.9999).abs() < 1e-6);
    assert_eq!(loaded.vision_thresholds.grid_changed_blocks_threshold, 1);
    assert_eq!(loaded.vision_thresholds.roi_stability_frames, 30);
    assert_eq!(loaded.custom_process_rules[0].exe_name, "meetapp.exe");
    assert_eq!(loaded.custom_process_rules[0].name, "Custom Meet");
    assert!(loaded.region_memories.contains_key("wemeetapp.exe"));

    // Overwrite atomically with another valid config
    let mut cfg2 = loaded.clone();
    cfg2.analysis_hz = 6.0;
    cfg2.stability_wait_ms = 900;
    cfg2.save_to_dir(&tmp.path).unwrap();
    assert_no_tmp_files_recursive(&tmp.path);
    let loaded2 = AppConfig::load_from_dir(&tmp.path).unwrap();
    assert_eq!(loaded2.analysis_hz, 6.0);
    assert_eq!(loaded2.stability_wait_ms, 900);
}

// ============================================================================
// 2. Session Directory Layout, Filename Sanitization & Atomic PNG Writes
// ============================================================================

#[test]
fn ac4_session_directory_layout_windows_sanitization_and_atomic_png() {
    let tmp = TempTestDir::new("session_layout");

    // Windows reserved device names & invalid characters
    assert_eq!(sanitize_filename_component("CON"), "_CON");
    assert_eq!(sanitize_filename_component("PRN.log"), "_PRN.log");
    assert_eq!(sanitize_filename_component("aux"), "_aux");
    assert_eq!(sanitize_filename_component("NUL"), "_NUL");
    assert_eq!(sanitize_filename_component("COM1"), "_COM1");
    assert_eq!(sanitize_filename_component("LPT9"), "_LPT9");
    assert_eq!(
        sanitize_filename_component("Q4: Sync\\Team/Review*?\"<>|\t"),
        "Q4_ Sync_Team_Review_______"
    );
    assert_eq!(sanitize_filename_component("   ...  "), "meeting");
    assert_eq!(
        sanitize_filename_component(&"A".repeat(100))
            .chars()
            .count(),
        64
    );

    let mut mgr = SessionManager::new(&tmp.path);
    let active = mgr
        .create_session(
            "CON",
            AppKind::TencentMeeting,
            NormalizedRoi::new_clamped(0.0, 0.05, 0.85, 0.85),
        )
        .unwrap();

    // Verify directory layout: sessions/<YYYYMMDD_HHMMSS>_<sanitized>/
    let dir_name = active.manifest.dir_name.clone();
    assert!(dir_name.ends_with("__CON"));
    assert_eq!(dir_name.len(), 15 + 1 + 4); // YYYYMMDD_HHMMSS + _ + _CON
    assert!(active.session_dir.is_dir());
    assert!(active.manifest_path.is_file());
    assert!(active.slides_dir.is_dir());
    assert!(active.thumbnails_dir.is_dir());
    assert_eq!(
        active.session_dir,
        tmp.path.join("sessions").join(&dir_name)
    );

    let (frame1, expected_rgb1) = make_bgra_slide(320, 180, 17);
    mgr.append_slide(make_slide_record(1, 1, &frame1), &frame1)
        .unwrap();

    let slide_png = active.slides_dir.join("slide_0001.png");
    let thumb_png = active.thumbnails_dir.join("thumb_0001.png");
    assert!(slide_png.is_file());
    assert!(thumb_png.is_file());
    assert_no_tmp_files_recursive(&tmp.path);

    // Lossless PNG verification
    let decoded = decode_png_to_rgba(&slide_png).unwrap();
    assert_eq!(decoded.width, 320);
    assert_eq!(decoded.height, 180);
    assert_eq!(decoded.format, PixelFormat::Rgba8);
    let decoded_rgb: Vec<u8> = decoded
        .data
        .as_chunks::<4>()
        .0
        .iter()
        .flat_map(|px| [px[0], px[1], px[2]])
        .collect();
    assert_eq!(decoded_rgb, expected_rgb1);

    mgr.complete_active_session().unwrap();
    let summary = mgr.list_sessions().unwrap();
    assert_eq!(summary.len(), 1);
    assert_eq!(summary[0].status, SessionLifecycleStatus::Completed);
    assert!(summary[0].end_time_utc.is_some());
}

// ============================================================================
// 3. Crash Recovery (Unclean Active Session)
// ============================================================================

#[test]
fn ac4_crash_recovery_reconciles_orphans_prunes_corrupt_cleans_tmp_and_regenerates_thumbs() {
    let tmp = TempTestDir::new("crash_recovery");
    let mut mgr = SessionManager::new(&tmp.path);

    let active = mgr
        .create_session(
            "Unclean Crash Session",
            AppKind::Feishu,
            NormalizedRoi::full(),
        )
        .unwrap();
    let session_id = active.session_id().to_string();

    let (f1, _) = make_bgra_slide(640, 360, 11);
    let (f2, _) = make_bgra_slide(640, 360, 22);
    let (f3, _) = make_bgra_slide(640, 360, 33);
    mgr.append_slide(make_slide_record(1, 1, &f1), &f1).unwrap();
    mgr.append_slide(make_slide_record(2, 2, &f2), &f2).unwrap();
    mgr.append_slide(make_slide_record(3, 3, &f3), &f3).unwrap();

    // Simulate crash anomalies:
    // 1. Leftover .tmp files across session, slides, and thumbnails
    std::fs::write(
        active.session_dir.join(".session.json.tmp"),
        b"partial json",
    )
    .unwrap();
    std::fs::write(
        active.slides_dir.join(".slide_0005.png.tmp"),
        b"partial png",
    )
    .unwrap();
    std::fs::write(
        active.thumbnails_dir.join(".thumb_0005.png.tmp"),
        b"partial thumb",
    )
    .unwrap();

    // 2. Missing PNG entry (slide_0002.png deleted on disk)
    std::fs::remove_file(active.slides_dir.join("slide_0002.png")).unwrap();

    // 3. Corrupt PNG entry (slide_0003.png truncated/corrupted)
    std::fs::write(
        active.slides_dir.join("slide_0003.png"),
        b"corrupt png payload",
    )
    .unwrap();

    // 4. Valid orphaned slide_0004.png written before session.json flushed
    let (f4_orphan, _) = make_bgra_slide(800, 450, 44);
    encode_png_atomic(&active.slides_dir.join("slide_0004.png"), &f4_orphan).unwrap();

    // 5. Corrupt orphan PNG (should be ignored)
    std::fs::write(active.slides_dir.join("slide_0006.png"), b"broken").unwrap();

    // 6. Missing thumbnail for slide 1
    std::fs::remove_file(active.thumbnails_dir.join("thumb_0001.png")).unwrap();

    // Drop crashed manager without calling complete_active_session
    drop(mgr);

    let fresh_mgr = SessionManager::new(&tmp.path);
    let recovered = fresh_mgr.recover_unclean_sessions().unwrap();
    assert_eq!(recovered.len(), 1);
    assert_eq!(recovered[0].session_id, session_id);
    assert_eq!(
        recovered[0].status,
        SessionLifecycleStatus::RecoveredUnclean
    );
    assert_eq!(recovered[0].slide_count, 2);

    // No .tmp files remain anywhere
    assert_no_tmp_files_recursive(&tmp.path);

    let manifest = fresh_mgr.load_session(&session_id).unwrap();
    assert_eq!(manifest.status, SessionLifecycleStatus::RecoveredUnclean);
    assert_eq!(manifest.slides.len(), 2);
    assert_eq!(manifest.slides[0].filename, "slide_0001.png");
    assert_eq!(manifest.slides[1].filename, "slide_0004.png");
    assert_eq!(manifest.slides[1].width, 800);
    assert_eq!(manifest.slides[1].height, 450);

    // Both thumbnails must exist and decode cleanly
    let thumb1 = decode_png_to_rgba(
        &active
            .thumbnails_dir
            .join(&manifest.slides[0].thumbnail_filename),
    )
    .unwrap();
    let thumb4 = decode_png_to_rgba(
        &active
            .thumbnails_dir
            .join(&manifest.slides[1].thumbnail_filename),
    )
    .unwrap();
    assert!(thumb1.width <= 320 && thumb1.height <= 320);
    assert!(thumb4.width <= 320 && thumb4.height <= 320);
}

// ============================================================================
// 4. ThumbnailCache Strict Byte-Budget LRU Enforcement
// ============================================================================

#[test]
fn ac4_thumbnail_cache_strict_byte_budget_and_lru_eviction() {
    let tmp = TempTestDir::new("thumb_cache");
    // 16x9 thumbnail = 576 bytes in Rgba8. Budget = 1200 bytes -> max 2 cached entries (1152 bytes).
    let max_bytes = 1200usize;
    let mut cache = ThumbnailCache::new(max_bytes).with_max_side(16);

    let mut pairs = Vec::new();
    for id in 1..=5u64 {
        let slide_path = tmp.path.join(format!("slide_{id}.png"));
        let thumb_path = tmp.path.join(format!("thumb_{id}.png"));
        let (frame, _) = make_bgra_slide(32, 18, id as u8 * 20);
        encode_png_atomic(&slide_path, &frame).unwrap();
        pairs.push((id, thumb_path, slide_path));
    }

    // Load 1 and 2 (lazy regen from slides since thumbs don't exist yet)
    let f1 = cache.get_or_load(1, &pairs[0].1, &pairs[0].2).unwrap();
    assert_eq!((f1.width, f1.height), (16, 9));
    assert_eq!(cache.total_bytes(), 576);
    assert!(cache.total_bytes() <= max_bytes);

    let _ = cache.get_or_load(2, &pairs[1].1, &pairs[1].2).unwrap();
    assert_eq!(cache.total_bytes(), 1152);
    assert!(cache.total_bytes() <= max_bytes);

    // Access 1 so 2 becomes least recently used
    assert!(cache.get(1).is_some());

    // Load 3 -> evicts 2, keeps 1 and 3
    let _ = cache.get_or_load(3, &pairs[2].1, &pairs[2].2).unwrap();
    assert!(cache.total_bytes() <= max_bytes);
    assert_eq!(cache.total_bytes(), 1152);
    assert!(cache.contains(1));
    assert!(!cache.contains(2));
    assert!(cache.contains(3));

    // Load 4 and 5 -> budget strictly respected on every step
    for (id, thumb_path, slide_path) in pairs.iter().take(5).skip(3) {
        let _ = cache.get_or_load(*id, thumb_path, slide_path).unwrap();
        assert!(cache.total_bytes() <= max_bytes);
    }

    // Shrink budget dynamically -> immediate eviction
    cache.set_max_bytes(600);
    assert!(cache.total_bytes() <= 600);
    assert_eq!(cache.len(), 1);
}

// ============================================================================
// 5. Lossless FlateDecode PDF Export (Single-Session & Cross-Session Merge) + lopdf Audit
// ============================================================================

fn verify_pdf_lossless_and_aspect(
    pdf_path: &Path,
    expected_pages: &[(u32, u32, Vec<u8>)],
    layout: PdfLayoutMode,
) {
    let doc = Document::load(pdf_path).expect("lopdf load generated PDF");
    assert_eq!(doc.version, "1.4");
    let pages = doc.get_pages();
    assert_eq!(pages.len(), expected_pages.len());

    for (page_num, (exp_w, exp_h, exp_rgb)) in expected_pages.iter().enumerate() {
        let page_id = pages[&(page_num as u32 + 1)];
        let page_dict = doc.get_dictionary(page_id).unwrap();
        let media_box = page_dict.get(b"MediaBox").unwrap().as_array().unwrap();
        let mb_w = media_box[2].as_float().unwrap() as f64;
        let mb_h = media_box[3].as_float().unwrap() as f64;

        match layout {
            PdfLayoutMode::OriginalAspect => {
                let actual_ar = mb_w / mb_h;
                let expected_ar = *exp_w as f64 / *exp_h as f64;
                assert!(
                    (actual_ar - expected_ar).abs() < 1e-4,
                    "Page {} MediaBox aspect mismatch: {} vs {}",
                    page_num + 1,
                    actual_ar,
                    expected_ar
                );
            }
            PdfLayoutMode::A4Fit => {
                if *exp_w >= *exp_h {
                    assert!(mb_w > mb_h, "Landscape slide should use landscape A4");
                } else {
                    assert!(mb_h > mb_w, "Portrait slide should use portrait A4");
                }
            }
        }

        let resources = page_dict
            .get_deref(b"Resources", &doc)
            .unwrap()
            .as_dict()
            .unwrap();
        let xobjects = resources
            .get_deref(b"XObject", &doc)
            .unwrap()
            .as_dict()
            .unwrap();
        assert!(!xobjects.is_empty());

        for (_, xobj_ref) in xobjects.iter() {
            let obj_id = xobj_ref.as_reference().unwrap();
            let stream = doc.get_object(obj_id).unwrap().as_stream().unwrap();

            // Must use /Filter /FlateDecode and NEVER /DCTDecode
            let filter = stream.dict.get(b"Filter").unwrap().as_name().unwrap();
            assert_eq!(filter, b"FlateDecode");
            assert_ne!(filter, b"DCTDecode");

            assert_eq!(
                stream.dict.get(b"ColorSpace").unwrap().as_name().unwrap(),
                b"DeviceRGB"
            );
            assert_eq!(
                stream
                    .dict
                    .get(b"BitsPerComponent")
                    .unwrap()
                    .as_i64()
                    .unwrap(),
                8
            );
            assert_eq!(
                stream.dict.get(b"Width").unwrap().as_i64().unwrap(),
                *exp_w as i64
            );
            assert_eq!(
                stream.dict.get(b"Height").unwrap().as_i64().unwrap(),
                *exp_h as i64
            );

            // Independently inflate raw compressed stream bytes via flate2::read::ZlibDecoder
            let mut decoder = ZlibDecoder::new(stream.content.as_slice());
            let mut inflated = Vec::new();
            decoder.read_to_end(&mut inflated).unwrap();
            assert_eq!(
                inflated, *exp_rgb,
                "Inflated FlateDecode RGB8 stream must match original pixels losslessly"
            );

            // Also verify lopdf's get_plain_content agrees
            assert_eq!(stream.get_plain_content().unwrap(), *exp_rgb);
        }
    }
}

#[test]
fn ac4_pdf_export_single_and_cross_session_merge_lossless_and_a4_fit() {
    let tmp = TempTestDir::new("pdf_export");
    let mut mgr = SessionManager::new(&tmp.path);

    // Session 1 (16:9 and 4:3 slides)
    let s1 = mgr
        .create_session(
            "Session One",
            AppKind::TencentMeeting,
            NormalizedRoi::full(),
        )
        .unwrap();
    let (f1, rgb1) = make_bgra_slide(320, 180, 10);
    let (f2, rgb2) = make_bgra_slide(240, 180, 80);
    mgr.append_slide(make_slide_record(1, 1, &f1), &f1).unwrap();
    mgr.append_slide(make_slide_record(2, 2, &f2), &f2).unwrap();
    mgr.complete_active_session().unwrap();

    // Session 2 (portrait 9:16 slide)
    let s2 = mgr
        .create_session("Session Two", AppKind::Zoom, NormalizedRoi::full())
        .unwrap();
    let (f3, rgb3) = make_bgra_slide(180, 320, 150);
    mgr.append_slide(make_slide_record(3, 1, &f3), &f3).unwrap();
    mgr.complete_active_session().unwrap();

    // Single-session PDF export (OriginalAspect)
    let single_pdf = tmp.path.join("single_session.pdf");
    let single_inputs = vec![
        ExportSlideInput {
            image_path: s1.slides_dir.join("slide_0001.png"),
            title: Some("Slide 1".into()),
        },
        ExportSlideInput {
            image_path: s1.slides_dir.join("slide_0002.png"),
            title: Some("Slide 2".into()),
        },
    ];
    let single_pages =
        Exporter::export_pdf(&single_inputs, &single_pdf, PdfLayoutMode::OriginalAspect).unwrap();
    assert_eq!(single_pages, 2);
    assert_no_tmp_files_recursive(&tmp.path);
    verify_pdf_lossless_and_aspect(
        &single_pdf,
        &[(320, 180, rgb1.clone()), (240, 180, rgb2.clone())],
        PdfLayoutMode::OriginalAspect,
    );

    // Cross-session merge PDF (OriginalAspect)
    let merged_pdf = tmp.path.join("merged_sessions.pdf");
    let merged_inputs = vec![
        ExportSlideInput {
            image_path: s1.slides_dir.join("slide_0001.png"),
            title: Some("S1-1".into()),
        },
        ExportSlideInput {
            image_path: s1.slides_dir.join("slide_0002.png"),
            title: Some("S1-2".into()),
        },
        ExportSlideInput {
            image_path: s2.slides_dir.join("slide_0001.png"),
            title: Some("S2-1".into()),
        },
    ];
    let merged_pages =
        Exporter::export_pdf(&merged_inputs, &merged_pdf, PdfLayoutMode::OriginalAspect).unwrap();
    assert_eq!(merged_pages, 3);
    verify_pdf_lossless_and_aspect(
        &merged_pdf,
        &[
            (320, 180, rgb1.clone()),
            (240, 180, rgb2.clone()),
            (180, 320, rgb3.clone()),
        ],
        PdfLayoutMode::OriginalAspect,
    );

    // A4Fit export
    let a4_pdf = tmp.path.join("merged_a4.pdf");
    let a4_pages = Exporter::export_pdf(&merged_inputs, &a4_pdf, PdfLayoutMode::A4Fit).unwrap();
    assert_eq!(a4_pages, 3);
    verify_pdf_lossless_and_aspect(
        &a4_pdf,
        &[(320, 180, rgb1), (240, 180, rgb2), (180, 320, rgb3)],
        PdfLayoutMode::A4Fit,
    );
}

// ============================================================================
// 6. Export Images & SessionManager::delete_slides
// ============================================================================

#[test]
fn ac4_export_images_and_delete_slides_contract() {
    let tmp = TempTestDir::new("export_delete");
    let mut mgr = SessionManager::new(&tmp.path);
    let mut cache = ThumbnailCache::new(4 * 1024 * 1024);
    let mut dedup = Deduplicator::new();
    let thresholds = meeting_capture::VisionThresholds::default();

    let active = mgr
        .create_session("Delete & Export", AppKind::Teams, NormalizedRoi::full())
        .unwrap();
    let session_id = active.session_id().to_string();

    let (f1, _) = make_bgra_slide(160, 90, 15);
    let (f2, _) = make_bgra_slide(160, 90, 95);
    let r1 = make_slide_record(1, 1, &f1);
    let r2 = make_slide_record(2, 2, &f2);
    mgr.append_slide(r1.clone(), &f1).unwrap();
    mgr.append_slide(r2.clone(), &f2).unwrap();

    let make_fp = |f: &RawImageFrame, mono_ms: u64| {
        let lr = GrayFrame::from_raw_downscaled(f, 320).unwrap();
        SlideFingerprintInput {
            blake3_hex: blake3_hex_bytes(&f.data),
            phash: compute_phash(lr.as_view()),
            low_res: lr.clone(),
            high_res: Some(f.clone()),
            block_luma_means: compute_block_luma_means(lr.as_view()),
            mono_ms,
        }
    };
    dedup.register_existing(1, make_fp(&f1, 1000));
    dedup.register_existing(2, make_fp(&f2, 2000));

    mgr.record_reappearance(
        1,
        ReappearanceEvent {
            timestamp_utc: "2026-12-10T08:11:00Z".into(),
            mono_ms: 3000,
        },
    )
    .unwrap();

    // Load thumbnails into cache
    let _ = cache
        .get_or_load(1, &active.thumbnail_path(&r1), &active.slide_path(&r1))
        .unwrap();
    let _ = cache
        .get_or_load(2, &active.thumbnail_path(&r2), &active.slide_path(&r2))
        .unwrap();
    assert!(cache.contains(1) && cache.contains(2));

    // Export images with sanitized titles
    let export_dir = tmp.path.join("exported_pngs");
    let exported = Exporter::export_images(
        &[
            ExportSlideInput {
                image_path: active.slide_path(&r1),
                title: Some("Slide: Overview?".into()),
            },
            ExportSlideInput {
                image_path: active.slide_path(&r2),
                title: Some("Slide: Overview?".into()),
            },
        ],
        &export_dir,
    )
    .unwrap();
    assert_eq!(exported, 2);
    assert!(export_dir.join("0001_Slide_ Overview_.png").is_file());
    assert!(export_dir.join("0002_Slide_ Overview_.png").is_file());

    // Delete active slide (slide 2) and sync cache + dedup
    let deleted = mgr.delete_slides(&session_id, &[2]).unwrap();
    assert_eq!(deleted, vec![2]);
    cache.invalidate(2);
    dedup.remove_slides(&[2]);

    assert!(!active.slide_path(&r2).exists());
    assert!(!active.thumbnail_path(&r2).exists());
    assert!(!cache.contains(2));
    assert_eq!(dedup.active_slide_id(), Some(1));

    let manifest = mgr.load_session(&session_id).unwrap();
    assert_eq!(manifest.slides.len(), 1);
    assert_eq!(manifest.slides[0].slide_id, 1);

    // Since active_slide_id fell back to 1, re-checking f1 hits Level 1 ExactHash
    assert!(matches!(
        dedup.check_and_register(&make_fp(&f1, 4000), &thresholds, true, true, false),
        DedupDecision::SkipDuplicate {
            matched_slide_id: 1,
            ..
        }
    ));

    mgr.complete_active_session().unwrap();
    assert_no_tmp_files_recursive(&tmp.path);
}

// ============================================================================
// 7. Regression Suite: Cross-Session Cache Isolation, Path Traversal, Monotonic Index,
//    Chinese PDF Bookmarks & Extreme MediaBox Clamping, Long Title Disambiguation
// ============================================================================

#[test]
fn regression_storage_session_and_export_hardening() {
    let tmp = TempTestDir::new("regression_hardening");

    // 1. Cross-session ThumbnailCache isolation (Session A slide #1 vs Session B slide #1)
    let mut cache = ThumbnailCache::new(4 * 1024 * 1024).with_max_side(32);
    let slide_a = tmp.path.join("sess_a_slide_1.png");
    let thumb_a = tmp.path.join("sess_a_thumb_1.png");
    let slide_b = tmp.path.join("sess_b_slide_1.png");
    let thumb_b = tmp.path.join("sess_b_thumb_1.png");
    let frame_red = RawImageFrame {
        width: 32,
        height: 18,
        format: PixelFormat::Bgra8,
        data: [10u8, 20, 240, 255].repeat(32 * 18),
    };
    let frame_blue = RawImageFrame {
        width: 32,
        height: 18,
        format: PixelFormat::Bgra8,
        data: [240u8, 20, 10, 255].repeat(32 * 18),
    };
    encode_png_atomic(&slide_a, &frame_red).unwrap();
    encode_png_atomic(&slide_b, &frame_blue).unwrap();

    let loaded_a = cache
        .get_or_load_for_session("session_a", 1, &thumb_a, &slide_a)
        .unwrap();
    let loaded_b = cache
        .get_or_load_for_session("session_b", 1, &thumb_b, &slide_b)
        .unwrap();
    assert_ne!(
        loaded_a.data[..4],
        loaded_b.data[..4],
        "Session B slide #1 must never collide with Session A slide #1 in ThumbnailCache"
    );

    // 2. SessionManager path-traversal rejection, monotonic next_slide_index, Explorer folder rename,
    //    and Bgra8-consistent blake3_hex crash recovery
    let mut mgr = SessionManager::new(&tmp.path);
    assert!(mgr.resolve_session_dir("../outside").is_err());
    assert!(mgr.resolve_session_dir("a/b").is_err());
    assert!(mgr.resolve_session_dir("a\\b").is_err());
    assert!(mgr.delete_session("..").is_err());

    let active = mgr
        .create_session("Monotonic & Rename", AppKind::Zoom, NormalizedRoi::full())
        .unwrap();
    let sid = active.session_id().to_string();
    let orig_dir = active.session_dir.clone();

    let (f1, _) = make_bgra_slide(160, 90, 21);
    let (f2, _) = make_bgra_slide(160, 90, 42);
    let mut rec1 = make_slide_record(1, 0, &f1);
    rec1.filename.clear();
    rec1.thumbnail_filename.clear();
    mgr.append_slide(rec1, &f1).unwrap();
    let mut rec2 = make_slide_record(2, 0, &f2);
    rec2.filename.clear();
    rec2.thumbnail_filename.clear();
    mgr.append_slide(rec2, &f2).unwrap();

    // Delete slide #2, then verify auto-assigned index advances monotonically to 3 (no filename reuse)
    mgr.delete_slides(&sid, &[2]).unwrap();
    assert_eq!(mgr.active_session().unwrap().manifest.next_slide_index, 3);
    let (f2b, _) = make_bgra_slide(160, 90, 55);
    let mut rec3 = make_slide_record(3, 0, &f2b);
    rec3.filename.clear();
    rec3.thumbnail_filename.clear();
    mgr.append_slide(rec3, &f2b).unwrap();
    assert_eq!(
        mgr.active_session()
            .unwrap()
            .manifest
            .slides
            .last()
            .unwrap()
            .index,
        3
    );

    // Write orphan slide_0004.png and drop uncleanly to verify Bgra8-consistent blake3_hex recovery
    let (f4, _) = make_bgra_slide(160, 90, 63);
    let expected_bgra_blake3 = blake3_hex_bytes(&f4.data);
    encode_png_atomic(&orig_dir.join("slides").join("slide_0004.png"), &f4).unwrap();
    drop(mgr);

    // Simulate user renaming the session directory in Windows Explorer
    let renamed_dir = tmp
        .path
        .join("sessions")
        .join("20261210_Renamed_In_Explorer");
    std::fs::rename(&orig_dir, &renamed_dir).unwrap();

    let fresh_mgr = SessionManager::new(&tmp.path);
    let recovered = fresh_mgr.recover_unclean_sessions().unwrap();
    assert_eq!(recovered.len(), 1);
    assert_eq!(recovered[0].dir_name, "20261210_Renamed_In_Explorer");
    assert_eq!(fresh_mgr.resolve_session_dir(&sid).unwrap(), renamed_dir);

    let rec_manifest = fresh_mgr.load_session(&sid).unwrap();
    let orphan_rec = rec_manifest
        .slides
        .iter()
        .find(|s| s.filename == "slide_0004.png")
        .expect("recovered orphan slide_0004.png");
    assert_eq!(
        orphan_rec.blake3_hex, expected_bgra_blake3,
        "Recovered orphan slide blake3_hex must use Bgra8 byte order matching live capture"
    );

    // 3. Export Images: >64-char Chinese title trailing index preservation & non-destructive disambiguation
    let long_cn_title =
        "二零二六年度第四季度产品架构评审与跨部门技术协同路线图专题研讨会议纪要超长标题测试验证";
    let img_out_dir = tmp.path.join("long_cn_exports");
    let inputs_batch = vec![
        ExportSlideInput {
            image_path: renamed_dir.join("slides").join("slide_0001.png"),
            title: Some(format!("{long_cn_title}_0001")),
        },
        ExportSlideInput {
            image_path: renamed_dir.join("slides").join("slide_0003.png"),
            title: Some(format!("{long_cn_title}_0002")),
        },
    ];
    assert_eq!(
        Exporter::export_images(&inputs_batch, &img_out_dir).unwrap(),
        2
    );
    // Exporting a second time into the SAME folder must disambiguate instead of overwriting existing files
    assert_eq!(
        Exporter::export_images(&inputs_batch, &img_out_dir).unwrap(),
        2
    );
    let exported_files: Vec<String> = std::fs::read_dir(&img_out_dir)
        .unwrap()
        .map(|e| e.unwrap().file_name().to_string_lossy().to_string())
        .collect();
    assert_eq!(
        exported_files.len(),
        4,
        "Second export into same folder must disambiguate without overwriting: {exported_files:?}"
    );
    assert!(
        exported_files.iter().any(|n| n.contains("_0001")),
        "Trailing _0001 index must survive >64-char title truncation: {exported_files:?}"
    );
    assert!(
        exported_files.iter().any(|n| n.contains("_0002")),
        "Trailing _0002 index must survive >64-char title truncation: {exported_files:?}"
    );

    // 4. Export PDF: UTF-16BE Chinese bookmark (/Outlines) + extreme >14400pt MediaBox proportional clamping
    let wide_banner_path = tmp.path.join("wide_banner_20000.png");
    let (wide_frame, _) = make_bgra_slide(20_000, 40, 77);
    encode_png_atomic(&wide_banner_path, &wide_frame).unwrap();
    let extreme_pdf = tmp.path.join("extreme_cn_bookmarks.pdf");
    let pages = Exporter::export_pdf(
        &[ExportSlideInput {
            image_path: wide_banner_path,
            title: Some("架构全景图 — 第 1 页".into()),
        }],
        &extreme_pdf,
        PdfLayoutMode::OriginalAspect,
    )
    .unwrap();
    assert_eq!(pages, 1);

    let doc = Document::load(&extreme_pdf).unwrap();
    let page_id = doc.get_pages()[&1];
    let page_dict = doc.get_dictionary(page_id).unwrap();
    let mb = page_dict.get(b"MediaBox").unwrap().as_array().unwrap();
    let mb_w = mb[2].as_float().unwrap();
    let mb_h = mb[3].as_float().unwrap();
    assert!(
        mb_w <= 14_400.0 + 1e-3 && mb_h >= 3.0 - 1e-3,
        "MediaBox must respect PDF 1.4 [3, 14400] pt limits: {mb_w}x{mb_h}"
    );

    let catalog = doc
        .get_object(doc.trailer.get(b"Root").unwrap().as_reference().unwrap())
        .unwrap()
        .as_dict()
        .unwrap();
    let outlines = doc
        .get_object(catalog.get(b"Outlines").unwrap().as_reference().unwrap())
        .unwrap()
        .as_dict()
        .unwrap();
    let first_bm = doc
        .get_object(outlines.get(b"First").unwrap().as_reference().unwrap())
        .unwrap()
        .as_dict()
        .unwrap();
    let title_bytes = first_bm.get(b"Title").unwrap().as_str().unwrap();
    assert!(
        title_bytes.starts_with(&[0xFE, 0xFF]),
        "Non-ASCII PDF Outline Title must be encoded with UTF-16BE BOM (FE FF)"
    );
}
