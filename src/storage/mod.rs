#![forbid(unsafe_code)]

pub mod atomic;
pub mod thumbnail_cache;

pub use atomic::{
    DEFAULT_THUMBNAIL_MAX_SIDE, compute_scaled_dimensions, decode_png_bytes_to_rgba,
    decode_png_to_rgba, encode_png_atomic, encode_png_atomic_with_quality,
    encode_png_bytes_with_quality, frame_to_rgb8_bytes, frame_to_rgba8_bytes,
    generate_thumbnail_png_atomic, is_reserved_windows_name, is_transient_windows_lock_error,
    quantize_rgb_in_place, read_bytes_with_retry, read_to_string_with_retry,
    resize_frame_to_resolution, sanitize_filename_component, validate_png_file, write_bytes_atomic,
    write_json_atomic, write_with_atomic,
};
pub use thumbnail_cache::{DEFAULT_THUMBNAIL_CACHE_BYTES, ThumbnailCache};

#[cfg(test)]
mod tests {
    use super::*;
    use crate::config::types::{PixelFormat, RawImageFrame};
    use std::path::PathBuf;

    fn unique_temp_dir(label: &str) -> PathBuf {
        let nanos = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .map(|d| d.as_nanos())
            .unwrap_or(0);
        let dir = std::env::temp_dir().join(format!(
            "mc_storage_test_{}_{}_{}",
            label,
            std::process::id(),
            nanos
        ));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        dir
    }

    fn make_test_frame_bgra(width: u32, height: u32) -> RawImageFrame {
        let mut data = Vec::with_capacity((width * height * 4) as usize);
        for y in 0..height {
            for x in 0..width {
                let b = ((x * 17 + y * 5) % 256) as u8;
                let g = ((x * 7 + y * 29) % 256) as u8;
                let r = ((x * 31 + y * 11) % 256) as u8;
                let a = 255u8;
                data.extend_from_slice(&[b, g, r, a]);
            }
        }
        RawImageFrame {
            width,
            height,
            format: PixelFormat::Bgra8,
            data,
        }
    }

    #[test]
    fn sanitize_filename_handles_reserved_invalid_chars_and_length() {
        assert_eq!(sanitize_filename_component("CON"), "_CON");
        assert_eq!(sanitize_filename_component("con"), "_con");
        assert_eq!(sanitize_filename_component("nul.txt"), "_nul.txt");
        assert_eq!(sanitize_filename_component("LPT9"), "_LPT9");
        assert_eq!(sanitize_filename_component("com3"), "_com3");

        assert_eq!(
            sanitize_filename_component("a\\b/c:d*e?f\"g<h>i|j\n\r\t"),
            "a_b_c_d_e_f_g_h_i_j___"
        );
        assert_eq!(sanitize_filename_component("   ...   "), "meeting");
        assert_eq!(sanitize_filename_component(""), "meeting");
        assert_eq!(sanitize_filename_component("hello. . "), "hello");

        let long_name = "x".repeat(120);
        let sanitized_long = sanitize_filename_component(&long_name);
        assert_eq!(sanitized_long.chars().count(), 64);

        let long_with_trailing_dots = format!("{}{}", "a".repeat(60), "....");
        let sanitized_dots = sanitize_filename_component(&long_with_trailing_dots);
        assert_eq!(sanitized_dots.len(), 60);
        assert!(!sanitized_dots.ends_with('.'));
    }

    #[test]
    fn atomic_write_leaves_no_tmp_and_overwrites_cleanly() {
        let dir = unique_temp_dir("atomic_write");
        let target = dir.join("nested").join("data.bin");

        write_bytes_atomic(&target, b"first payload").unwrap();
        assert_eq!(std::fs::read(&target).unwrap(), b"first payload");
        assert!(!target.parent().unwrap().join(".data.bin.tmp").exists());

        write_bytes_atomic(&target, b"second payload").unwrap();
        assert_eq!(std::fs::read(&target).unwrap(), b"second payload");
        assert!(!target.parent().unwrap().join(".data.bin.tmp").exists());

        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn png_lossless_bgra_to_rgba_roundtrip() {
        let dir = unique_temp_dir("png_roundtrip");
        let png_path = dir.join("slide_0001.png");
        let frame = make_test_frame_bgra(16, 10);
        let expected_rgba = frame_to_rgba8_bytes(&frame).unwrap();

        encode_png_atomic(&png_path, &frame).unwrap();
        assert!(png_path.exists());
        assert!(!dir.join(".slide_0001.png.tmp").exists());

        let decoded = decode_png_to_rgba(&png_path).unwrap();
        assert_eq!(decoded.width, 16);
        assert_eq!(decoded.height, 10);
        assert_eq!(decoded.format, PixelFormat::Rgba8);
        assert_eq!(decoded.data, expected_rgba);

        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn thumbnail_preserves_aspect_and_bounds_longest_side() {
        let dir = unique_temp_dir("thumb");
        let thumb_path = dir.join("thumb_0001.png");
        let frame = make_test_frame_bgra(1920, 1080);

        let thumb = generate_thumbnail_png_atomic(&frame, &thumb_path, 320).unwrap();
        assert_eq!(thumb.width, 320);
        assert_eq!(thumb.height, 180);
        assert!(thumb_path.exists());
        let (disk_w, disk_h) = validate_png_file(&thumb_path).unwrap();
        assert_eq!((disk_w, disk_h), (320, 180));

        // Portrait frame
        let portrait = make_test_frame_bgra(600, 1200);
        let portrait_thumb_path = dir.join("thumb_0002.png");
        let p_thumb = generate_thumbnail_png_atomic(&portrait, &portrait_thumb_path, 320).unwrap();
        assert_eq!(p_thumb.width, 160);
        assert_eq!(p_thumb.height, 320);

        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn thumbnail_cache_enforces_strict_byte_budget_and_lru_eviction() {
        let dir = unique_temp_dir("thumb_cache");
        // Each 10x10 Rgba8 frame is 400 bytes. Budget = 1000 bytes -> at most 2 entries (800 bytes).
        let mut cache = ThumbnailCache::new(1000).with_max_side(10);

        let make_slide = |idx: u64| -> (PathBuf, PathBuf) {
            let slide_path = dir.join(format!("slide_{idx}.png"));
            let thumb_path = dir.join(format!("thumb_{idx}.png"));
            let frame = make_test_frame_bgra(20, 20);
            encode_png_atomic(&slide_path, &frame).unwrap();
            (slide_path, thumb_path)
        };

        let (s1, t1) = make_slide(1);
        let (s2, t2) = make_slide(2);
        let (s3, t3) = make_slide(3);

        // Slide 1: missing thumb -> lazily regenerated from slide_1.png
        let f1 = cache.get_or_load(1, &t1, &s1).unwrap();
        assert_eq!((f1.width, f1.height), (10, 10));
        assert!(t1.exists());
        assert_eq!(cache.total_bytes(), 400);

        // Slide 2
        let _ = cache.get_or_load(2, &t2, &s2).unwrap();
        assert_eq!(cache.total_bytes(), 800);
        assert!(cache.contains(1));
        assert!(cache.contains(2));

        // Touch slide 1 so slide 2 becomes LRU
        assert!(cache.get(1).is_some());

        // Load slide 3 -> must evict slide 2 (not slide 1!)
        let _ = cache.get_or_load(3, &t3, &s3).unwrap();
        assert!(cache.total_bytes() <= 1000);
        assert_eq!(cache.total_bytes(), 800);
        assert!(cache.contains(1));
        assert!(!cache.contains(2));
        assert!(cache.contains(3));

        // Invalidate and clear
        cache.invalidate(1);
        assert_eq!(cache.total_bytes(), 400);
        assert!(!cache.contains(1));

        cache.clear();
        assert_eq!(cache.total_bytes(), 0);
        assert!(cache.is_empty());

        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn thumbnail_cache_invalidates_deleted_or_mutated_files_and_isolates_sibling_sessions() {
        let dir = unique_temp_dir("thumb_cache_invalidation");
        let sess1 = dir.join("sess_1");
        let sess10 = dir.join("sess_10");
        std::fs::create_dir_all(&sess1).unwrap();
        std::fs::create_dir_all(&sess10).unwrap();

        let s1 = sess1.join("slide_0001.png");
        let t1 = sess1.join("thumb_0001.png");
        let s10 = sess10.join("slide_0001.png");
        let t10 = sess10.join("thumb_0001.png");

        encode_png_atomic(&s1, &make_test_frame_bgra(20, 20)).unwrap();
        encode_png_atomic(&s10, &make_test_frame_bgra(20, 20)).unwrap();

        let mut cache = ThumbnailCache::new(64 * 1024).with_max_side(10);
        let _ = cache
            .get_or_load_for_session("sess_1", 1, &t1, &s1)
            .unwrap();
        let _ = cache
            .get_or_load_for_session("sess_10", 1, &t10, &s10)
            .unwrap();
        assert_eq!(cache.len(), 2);

        // Segment-boundary isolation: invalidating "sess_1" must NOT evict "sess_10".
        cache.invalidate_session("sess_1");
        assert!(!cache.contains_scoped("sess_1", 1));
        assert!(cache.contains_scoped("sess_10", 1));

        // Re-populate sess_1, then remove both files on disk -> cache must not return stale data.
        let _ = cache
            .get_or_load_for_session("sess_1", 1, &t1, &s1)
            .unwrap();
        std::fs::remove_file(&s1).unwrap();
        std::fs::remove_file(&t1).unwrap();
        assert!(
            cache
                .get_or_load_for_session("sess_1", 1, &t1, &s1)
                .is_err()
        );

        // Zero-byte budget never caches entries and does not panic.
        let mut zero_cache = ThumbnailCache::new(0).with_max_side(10);
        let f = zero_cache
            .get_or_load_for_session("sess_10", 1, &t10, &s10)
            .unwrap();
        assert_eq!((f.width, f.height), (10, 10));
        assert_eq!(zero_cache.total_bytes(), 0);
        assert!(zero_cache.is_empty());

        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn image_resolution_and_quality_scale_and_encode_cleanly() {
        use crate::config::types::{ImageQuality, ImageResolution};

        // Never upscales a smaller frame; preserves aspect ratio when downscaling 4K -> 720p.
        assert_eq!(
            compute_scaled_dimensions(800, 600, ImageResolution::Fhd1080p),
            (800, 600)
        );
        assert_eq!(
            compute_scaled_dimensions(3840, 2160, ImageResolution::Hd720p),
            (1280, 720)
        );
        assert_eq!(
            compute_scaled_dimensions(1920, 1200, ImageResolution::Hd720p),
            (1152, 720)
        );

        // Quantization preserves exact 0 and 255 endpoints and shrinks noisy PNG payload.
        let mut endpoints = [0u8, 255, 128];
        quantize_rgb_in_place(&mut endpoints, ImageQuality::Balanced);
        assert_eq!(endpoints[0], 0);
        assert_eq!(endpoints[1], 255);

        let frame = make_test_frame_bgra(160, 90);
        let lossless = encode_png_bytes_with_quality(&frame, ImageQuality::Lossless).unwrap();
        let high = encode_png_bytes_with_quality(&frame, ImageQuality::High).unwrap();
        let balanced = encode_png_bytes_with_quality(&frame, ImageQuality::Balanced).unwrap();
        let compact = encode_png_bytes_with_quality(&frame, ImageQuality::Compact).unwrap();

        for bytes in [&lossless, &high, &balanced, &compact] {
            let dec = decode_png_bytes_to_rgba(bytes).unwrap();
            assert_eq!((dec.width, dec.height), (160, 90));
        }
        assert!(compact.len() < lossless.len());
    }
}
