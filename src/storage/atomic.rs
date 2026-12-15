use crate::config::types::{
    ImageQuality, ImageResolution, MeetingCaptureError, PixelFormat, RawImageFrame, Result,
};
use image::codecs::png::{CompressionType, FilterType as PngFilterType, PngEncoder};
use image::imageops::FilterType;
use image::{ExtendedColorType, ImageBuffer, ImageEncoder, ImageFormat, Rgba};
use serde::Serialize;
use std::fs::{File, OpenOptions};
use std::io::{BufWriter, Cursor, Write};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};
use std::time::Duration;

pub const DEFAULT_THUMBNAIL_MAX_SIDE: u32 = 320;
const MAX_FILENAME_COMPONENT_CHARS: usize = 64;
const ERROR_ACCESS_DENIED: i32 = 5;
const ERROR_SHARING_VIOLATION: i32 = 32;
const RENAME_RETRY_DELAYS_MS: &[u64] = &[10, 20, 40, 80, 140];
const READ_RETRY_DELAYS_MS: &[u64] = &[10, 25, 50, 100];

static TMP_FILE_SEQ: AtomicU64 = AtomicU64::new(1);

const RESERVED_WINDOWS_NAMES: &[&str] = &[
    "CON",
    "PRN",
    "AUX",
    "NUL",
    "CONIN$",
    "CONOUT$",
    "COM1",
    "COM2",
    "COM3",
    "COM4",
    "COM5",
    "COM6",
    "COM7",
    "COM8",
    "COM9",
    "COM\u{00B9}",
    "COM\u{00B2}",
    "COM\u{00B3}",
    "LPT1",
    "LPT2",
    "LPT3",
    "LPT4",
    "LPT5",
    "LPT6",
    "LPT7",
    "LPT8",
    "LPT9",
    "LPT\u{00B9}",
    "LPT\u{00B2}",
    "LPT\u{00B3}",
];

/// Returns `true` if `name`'s first dot-delimited stem matches a Windows reserved DOS device name
/// (e.g., `CON`, `NUL`, `PRN`, `AUX`, `COM1..9`, `LPT1..9`, `CONIN$`, `CONOUT$`).
pub fn is_reserved_windows_name(name: &str) -> bool {
    let stem_upper = name
        .split('.')
        .next()
        .unwrap_or(name)
        .trim()
        .to_ascii_uppercase();
    RESERVED_WINDOWS_NAMES.contains(&stem_upper.as_str())
}

/// Returns `true` for transient Windows file-lock errors (`ERROR_SHARING_VIOLATION` / `ERROR_ACCESS_DENIED`).
pub fn is_transient_windows_lock_error(err: &std::io::Error) -> bool {
    matches!(
        err.raw_os_error(),
        Some(ERROR_SHARING_VIOLATION | ERROR_ACCESS_DENIED)
    )
}

/// Reads bytes from `path` with bounded retry on transient Windows sharing/access locks.
pub fn read_bytes_with_retry(path: &Path) -> std::io::Result<Vec<u8>> {
    let mut delays = READ_RETRY_DELAYS_MS.iter().copied();
    loop {
        match std::fs::read(path) {
            Ok(bytes) => return Ok(bytes),
            Err(err) if is_transient_windows_lock_error(&err) => {
                if let Some(delay_ms) = delays.next() {
                    std::thread::sleep(Duration::from_millis(delay_ms));
                } else {
                    return Err(err);
                }
            }
            Err(err) => return Err(err),
        }
    }
}

/// Reads a UTF-8 string from `path` with bounded retry on transient Windows sharing/access locks.
pub fn read_to_string_with_retry(path: &Path) -> std::io::Result<String> {
    let mut delays = READ_RETRY_DELAYS_MS.iter().copied();
    loop {
        match std::fs::read_to_string(path) {
            Ok(text) => return Ok(text),
            Err(err) if is_transient_windows_lock_error(&err) => {
                if let Some(delay_ms) = delays.next() {
                    std::thread::sleep(Duration::from_millis(delay_ms));
                } else {
                    return Err(err);
                }
            }
            Err(err) => return Err(err),
        }
    }
}

/// Sanitizes a string for safe use as a Windows filename or directory name component.
///
/// - Replaces `\ / : * ? " < > |` and control characters with `_`
/// - Trims leading/trailing spaces and dots
/// - Truncates to at most 64 characters (and re-trims trailing spaces/dots)
/// - Avoids Windows reserved device names (`CON`, `PRN`, `AUX`, `NUL`, `COM1..9`, `LPT1..9`)
/// - Falls back to `"meeting"` if the resulting string is empty
pub fn sanitize_filename_component(raw: &str) -> String {
    let replaced: String = raw
        .chars()
        .map(|c| {
            if matches!(c, '\\' | '/' | ':' | '*' | '?' | '"' | '<' | '>' | '|') || c.is_control() {
                '_'
            } else {
                c
            }
        })
        .collect();

    let mut cleaned = replaced
        .trim_matches([' ', '.'])
        .chars()
        .take(MAX_FILENAME_COMPONENT_CHARS)
        .collect::<String>()
        .trim_end_matches([' ', '.'])
        .to_string();

    if cleaned.is_empty() {
        return "meeting".to_string();
    }

    if is_reserved_windows_name(&cleaned) {
        cleaned = format!("_{cleaned}")
            .chars()
            .take(MAX_FILENAME_COMPONENT_CHARS)
            .collect::<String>()
            .trim_end_matches([' ', '.'])
            .to_string();
    }

    if cleaned.is_empty() {
        "meeting".to_string()
    } else {
        cleaned
    }
}

/// Atomically streams output produced by `writer_fn` to `path` via a unique sibling `.tmp`
/// file (`BufWriter<File>`), flushing & syncing to disk, and renaming with bounded retry on
/// transient Windows file locks (`ERROR_SHARING_VIOLATION` = 32 and `ERROR_ACCESS_DENIED` = 5).
pub fn write_with_atomic<F>(path: &Path, writer_fn: F) -> Result<()>
where
    F: FnOnce(&mut BufWriter<File>) -> Result<()>,
{
    let _file_name = path.file_name().and_then(|n| n.to_str()).ok_or_else(|| {
        MeetingCaptureError::InvalidArgument(format!(
            "Target path has no valid file name: {}",
            path.display()
        ))
    })?;

    if let Some(parent) = path.parent()
        && !parent.as_os_str().is_empty()
    {
        std::fs::create_dir_all(parent)?;
    }

    let pid = std::process::id();
    let (tmp_path, file) = create_unique_sibling_tmp(path, pid)?;

    let write_res = (|| -> Result<()> {
        let mut writer = BufWriter::with_capacity(64 * 1024, file);
        writer_fn(&mut writer)?;
        writer.flush()?;
        let file = writer
            .into_inner()
            .map_err(|e| MeetingCaptureError::Io(e.into_error()))?;
        file.sync_all()?;
        Ok(())
    })();

    if let Err(err) = write_res {
        let _ = std::fs::remove_file(&tmp_path);
        return Err(err);
    }

    rename_with_retry(&tmp_path, path)?;
    Ok(())
}

fn create_unique_sibling_tmp(target_path: &Path, pid: u32) -> Result<(PathBuf, File)> {
    // Use a short bounded sibling temp name (`.mc.<pid>.<seq>.tmp`) so long valid target filenames
    // near NTFS's 255-char component limit or legacy MAX_PATH never overflow path limits, and use
    // `create_new(true)` so pre-existing files/links are never clobbered.
    for _ in 0..64 {
        let seq = TMP_FILE_SEQ.fetch_add(1, Ordering::Relaxed);
        let tmp_name = format!(".mc.{pid}.{seq}.tmp");
        let tmp_path = match target_path.parent() {
            Some(parent) if !parent.as_os_str().is_empty() => parent.join(tmp_name),
            _ => Path::new(&tmp_name).to_path_buf(),
        };
        match OpenOptions::new()
            .write(true)
            .create_new(true)
            .open(&tmp_path)
        {
            Ok(file) => return Ok((tmp_path, file)),
            Err(err) if err.kind() == std::io::ErrorKind::AlreadyExists => continue,
            Err(err) => return Err(err.into()),
        }
    }
    Err(MeetingCaptureError::Io(std::io::Error::new(
        std::io::ErrorKind::AlreadyExists,
        format!(
            "Failed to allocate unique temporary file alongside {}",
            target_path.display()
        ),
    )))
}

/// Atomically writes `bytes` to `path` by writing a unique sibling `.tmp` file in the same
/// parent directory, flushing & syncing to disk, and renaming with bounded retry.
pub fn write_bytes_atomic(path: &Path, bytes: &[u8]) -> Result<()> {
    write_with_atomic(path, |writer| {
        writer.write_all(bytes)?;
        Ok(())
    })
}

pub fn write_json_atomic<T: Serialize>(path: &Path, value: &T) -> Result<()> {
    write_with_atomic(path, |writer| {
        serde_json::to_writer_pretty(writer, value)?;
        Ok(())
    })
}

fn rename_with_retry(src: &Path, dst: &Path) -> std::io::Result<()> {
    let mut delays = RENAME_RETRY_DELAYS_MS.iter().copied();
    loop {
        match std::fs::rename(src, dst) {
            Ok(()) => return Ok(()),
            Err(err)
                if matches!(
                    err.raw_os_error(),
                    Some(ERROR_SHARING_VIOLATION | ERROR_ACCESS_DENIED)
                ) =>
            {
                if let Some(delay_ms) = delays.next() {
                    std::thread::sleep(Duration::from_millis(delay_ms));
                } else {
                    let _ = std::fs::remove_file(src);
                    return Err(err);
                }
            }
            Err(err) => {
                let _ = std::fs::remove_file(src);
                return Err(err);
            }
        }
    }
}

/// Converts a valid `RawImageFrame` (`Bgra8` or `Rgba8`) into tight `Rgba8` bytes.
pub fn frame_to_rgba8_bytes(frame: &RawImageFrame) -> Result<Vec<u8>> {
    if frame.width == 0 || frame.height == 0 || !frame.is_valid() {
        return Err(MeetingCaptureError::InvalidArgument(format!(
            "Invalid RawImageFrame dimensions or byte length ({}x{}, len={})",
            frame.width,
            frame.height,
            frame.data.len()
        )));
    }

    match frame.format {
        PixelFormat::Rgba8 => Ok(frame.data.clone()),
        PixelFormat::Bgra8 => {
            let mut rgba = Vec::with_capacity(frame.data.len());
            for chunk in frame.data.as_chunks::<4>().0 {
                rgba.push(chunk[2]);
                rgba.push(chunk[1]);
                rgba.push(chunk[0]);
                rgba.push(chunk[3]);
            }
            Ok(rgba)
        }
    }
}

/// Converts a valid `RawImageFrame` (`Bgra8` or `Rgba8`) into opaque `Rgb8` bytes
/// (compositing semi-transparent pixels cleanly over a white background).
pub fn frame_to_rgb8_bytes(frame: &RawImageFrame) -> Result<Vec<u8>> {
    if frame.width == 0 || frame.height == 0 || !frame.is_valid() {
        return Err(MeetingCaptureError::InvalidArgument(format!(
            "Invalid RawImageFrame dimensions or byte length ({}x{}, len={})",
            frame.width,
            frame.height,
            frame.data.len()
        )));
    }

    let pixel_count = (frame.width as usize).saturating_mul(frame.height as usize);
    let mut rgb = Vec::with_capacity(pixel_count.saturating_mul(3));
    append_rgb_over_white(&mut rgb, &frame.data, frame.format);
    Ok(rgb)
}

pub(crate) fn append_rgb_over_white(rgb: &mut Vec<u8>, data: &[u8], format: PixelFormat) {
    for chunk in data.as_chunks::<4>().0 {
        let (r, g, b, a) = match format {
            PixelFormat::Rgba8 => (chunk[0], chunk[1], chunk[2], chunk[3]),
            PixelFormat::Bgra8 => (chunk[2], chunk[1], chunk[0], chunk[3]),
        };
        if a == 255 {
            rgb.push(r);
            rgb.push(g);
            rgb.push(b);
        } else {
            let alpha = a as u16;
            let inv = 255 - alpha;
            rgb.push(((r as u16 * alpha + 255 * inv + 127) / 255) as u8);
            rgb.push(((g as u16 * alpha + 255 * inv + 127) / 255) as u8);
            rgb.push(((b as u16 * alpha + 255 * inv + 127) / 255) as u8);
        }
    }
}

/// Applies optional endpoint-preserving channel quantization to tightly pack flat slide regions
/// and eliminate video-codec grain without introducing JPEG ringing around text.
pub fn quantize_rgb_in_place(rgb: &mut [u8], quality: ImageQuality) {
    let levels: u32 = match quality {
        ImageQuality::Lossless | ImageQuality::High => return,
        ImageQuality::Balanced => 63, // 6-bit (64 steps, max error <= 2/255, preserves 0 & 255)
        ImageQuality::Compact => 31,  // 5-bit (32 steps, max error <= 4/255, preserves 0 & 255)
    };
    for ch in rgb.iter_mut() {
        let q = ((*ch as u32) * levels + 127) / 255;
        *ch = ((q * 255 + levels / 2) / levels).min(255) as u8;
    }
}

/// Computes target `(width, height)` fitting `(src_w, src_h)` within `resolution`'s bounding box
/// while strictly preserving aspect ratio and never upscaling.
pub fn compute_scaled_dimensions(
    src_w: u32,
    src_h: u32,
    resolution: ImageResolution,
) -> (u32, u32) {
    let Some((max_w, max_h)) = resolution.max_dimensions() else {
        return (src_w, src_h);
    };
    if src_w == 0 || src_h == 0 || (src_w <= max_w && src_h <= max_h) {
        return (src_w, src_h);
    }
    let scale_w = max_w as f64 / src_w as f64;
    let scale_h = max_h as f64 / src_h as f64;
    let scale = scale_w.min(scale_h);
    let new_w = ((src_w as f64 * scale).round() as u32).clamp(1, max_w);
    let new_h = ((src_h as f64 * scale).round() as u32).clamp(1, max_h);
    (new_w, new_h)
}

/// Downscales `frame` to fit within `resolution` (preserving aspect ratio, never upscaling).
/// Returns an `Rgba8` frame when resized, or a clone of `frame` when already within bounds.
pub fn resize_frame_to_resolution(
    frame: &RawImageFrame,
    resolution: ImageResolution,
    quality: ImageQuality,
) -> Result<RawImageFrame> {
    if frame.width == 0 || frame.height == 0 || !frame.is_valid() {
        return Err(MeetingCaptureError::InvalidArgument(format!(
            "Invalid RawImageFrame dimensions or byte length ({}x{}, len={})",
            frame.width,
            frame.height,
            frame.data.len()
        )));
    }
    let (new_w, new_h) = compute_scaled_dimensions(frame.width, frame.height, resolution);
    if new_w == frame.width && new_h == frame.height {
        return Ok(frame.clone());
    }
    let filter = match quality {
        ImageQuality::Lossless | ImageQuality::High => FilterType::Lanczos3,
        ImageQuality::Balanced => FilterType::CatmullRom,
        ImageQuality::Compact => FilterType::Triangle,
    };
    resize_to_rgba(frame, new_w, new_h, filter)
}

/// The filter operates on each channel independently. Borrow the source and
/// reorder BGRA channels only on the smaller output, preserving alpha.
fn resize_to_rgba(
    frame: &RawImageFrame,
    width: u32,
    height: u32,
    filter: FilterType,
) -> Result<RawImageFrame> {
    let img: ImageBuffer<Rgba<u8>, &[u8]> =
        ImageBuffer::from_raw(frame.width, frame.height, frame.data.as_slice())
            .ok_or_else(|| MeetingCaptureError::InvalidArgument("Invalid image buffer".into()))?;
    let mut data = image::imageops::resize(&img, width, height, filter).into_raw();
    if frame.format == PixelFormat::Bgra8 {
        for px in data.as_chunks_mut::<4>().0 {
            px.swap(0, 2);
        }
    }
    Ok(RawImageFrame {
        width,
        height,
        format: PixelFormat::Rgba8,
        data,
    })
}

/// Encodes `frame` as PNG bytes honoring `quality`.
pub fn encode_png_bytes_with_quality(
    frame: &RawImageFrame,
    quality: ImageQuality,
) -> Result<Vec<u8>> {
    let mut png_buf = Vec::new();
    encode_png_to(&mut png_buf, frame, quality)?;
    Ok(png_buf)
}

fn encode_png_to(writer: impl Write, frame: &RawImageFrame, quality: ImageQuality) -> Result<()> {
    if frame.width == 0 || frame.height == 0 || !frame.is_valid() {
        return Err(MeetingCaptureError::InvalidArgument(
            "Invalid PNG input frame".into(),
        ));
    }
    match quality {
        ImageQuality::Lossless => {
            let converted;
            let pixels = match frame.format {
                PixelFormat::Rgba8 => &frame.data,
                PixelFormat::Bgra8 => {
                    converted = frame_to_rgba8_bytes(frame)?;
                    &converted
                }
            };
            PngEncoder::new(writer).write_image(
                pixels,
                frame.width,
                frame.height,
                ExtendedColorType::Rgba8,
            )?;
        }
        ImageQuality::High | ImageQuality::Balanced | ImageQuality::Compact => {
            let mut rgb_bytes = frame_to_rgb8_bytes(frame)?;
            quantize_rgb_in_place(&mut rgb_bytes, quality);
            PngEncoder::new_with_quality(writer, CompressionType::Best, PngFilterType::Adaptive)
                .write_image(
                    &rgb_bytes,
                    frame.width,
                    frame.height,
                    ExtendedColorType::Rgb8,
                )?;
        }
    }
    Ok(())
}

/// File exports encode directly to the atomic sibling, without a second PNG buffer.
pub fn encode_png_atomic_with_quality(
    path: &Path,
    frame: &RawImageFrame,
    quality: ImageQuality,
) -> Result<()> {
    write_with_atomic(path, |writer| encode_png_to(writer, frame, quality))
}

/// Encodes `frame` losslessly as PNG (`Rgba8`) and writes it atomically to `path`.
pub fn encode_png_atomic(path: &Path, frame: &RawImageFrame) -> Result<()> {
    encode_png_atomic_with_quality(path, frame, ImageQuality::Lossless)
}

/// Decodes a PNG file from disk into a `RawImageFrame` in `PixelFormat::Rgba8`.
pub fn decode_png_to_rgba(path: &Path) -> Result<RawImageFrame> {
    let bytes = read_bytes_with_retry(path)?;
    decode_png_bytes_to_rgba(&bytes)
}

/// Decodes in-memory PNG bytes into a `RawImageFrame` in `PixelFormat::Rgba8`.
pub fn decode_png_bytes_to_rgba(bytes: &[u8]) -> Result<RawImageFrame> {
    let reader = image::ImageReader::with_format(Cursor::new(bytes), ImageFormat::Png);
    let dyn_img = reader.decode()?;
    let rgba = dyn_img.into_rgba8();
    let (width, height) = rgba.dimensions();
    if width == 0 || height == 0 {
        return Err(MeetingCaptureError::InvalidArgument(
            "Decoded PNG has zero width or height".to_string(),
        ));
    }
    Ok(RawImageFrame {
        width,
        height,
        format: PixelFormat::Rgba8,
        data: rgba.into_raw(),
    })
}

/// Validates that `path` exists and can be decoded as a non-empty PNG image,
/// returning its `(width, height)`.
pub fn validate_png_file(path: &Path) -> Result<(u32, u32)> {
    let frame = decode_png_to_rgba(path)?;
    Ok((frame.width, frame.height))
}

/// Generates an aspect-preserving thumbnail (longest side <= `max_side`),
/// saves it atomically as PNG at `thumb_path`, and returns the thumbnail `RawImageFrame`.
pub fn generate_thumbnail_png_atomic(
    slide_frame: &RawImageFrame,
    thumb_path: &Path,
    max_side: u32,
) -> Result<RawImageFrame> {
    let thumb = make_thumbnail(slide_frame, max_side)?;
    encode_png_atomic(thumb_path, &thumb)?;
    Ok(thumb)
}

pub(super) fn make_thumbnail(frame: &RawImageFrame, max_side: u32) -> Result<RawImageFrame> {
    if max_side == 0 || frame.width == 0 || frame.height == 0 || !frame.is_valid() {
        return Err(MeetingCaptureError::InvalidArgument(
            "Invalid thumbnail dimensions or pixels".into(),
        ));
    }
    let (width, height) =
        crate::vision::types::compute_downscaled_dims(frame.width, frame.height, max_side);
    if (width, height) == (frame.width, frame.height) {
        return Ok(RawImageFrame {
            width,
            height,
            format: PixelFormat::Rgba8,
            data: frame_to_rgba8_bytes(frame)?,
        });
    }
    resize_to_rgba(frame, width, height, FilterType::Triangle)
}
