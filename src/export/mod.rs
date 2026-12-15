#![forbid(unsafe_code)]

use crate::config::types::{
    ExportSlideInput, ImageQuality, ImageResolution, MeetingCaptureError, PdfLayoutMode,
    PixelFormat, RawImageFrame, Result,
};
use crate::storage::{
    compute_scaled_dimensions, encode_png_atomic_with_quality, is_reserved_windows_name,
    quantize_rgb_in_place, read_bytes_with_retry, resize_frame_to_resolution,
    sanitize_filename_component, write_bytes_atomic, write_with_atomic,
};
use flate2::Compression;
use flate2::write::ZlibEncoder;
use image::ColorType;
use image::imageops::FilterType;
use lopdf::content::{Content, Operation};
use lopdf::xref::XrefType;
use lopdf::{Dictionary, Document, Object, ObjectId, Stream, StringFormat};
use std::collections::HashSet;
use std::io::Write;
use std::io::{BufWriter, Cursor};
use std::path::{Path, PathBuf};

const POINTS_PER_INCH: f64 = 72.0;
const REFERENCE_DPI: f64 = 96.0;
const A4_SHORT_PT: f64 = 595.28;
const A4_LONG_PT: f64 = 841.89;
const MIN_PDF_PAGE_PT: f64 = 3.0;
const MAX_PDF_PAGE_PT: f64 = 14_400.0;
// `lopdf` 0.48 writes xref offsets as `u32`; reject documents approaching 4 GiB before silent wrap.
const MAX_SAFE_PDF_STREAM_BYTES: u64 = (u32::MAX as u64) - (64 * 1024 * 1024);

pub struct Exporter;

impl Exporter {
    /// Exports an arbitrary ordered slice of slide images into a lossless PDF 1.4 document
    /// using `FlateDecode` (`DeviceRGB`, 8 bpc) and writes the output atomically.
    pub fn export_pdf(
        inputs: &[ExportSlideInput],
        output_path: &Path,
        layout: PdfLayoutMode,
    ) -> Result<usize> {
        Self::export_pdf_with_options(
            inputs,
            output_path,
            layout,
            ImageResolution::Original,
            ImageQuality::Lossless,
        )
    }

    /// Exports slide images into a PDF 1.4 document honoring `resolution` and `quality` presets.
    pub fn export_pdf_with_options(
        inputs: &[ExportSlideInput],
        output_path: &Path,
        layout: PdfLayoutMode,
        resolution: ImageResolution,
        quality: ImageQuality,
    ) -> Result<usize> {
        if inputs.is_empty() {
            return Err(MeetingCaptureError::Export(
                "No slides provided for PDF export".into(),
            ));
        }

        // Validate output path and source slide existence up front before expensive decoding.
        let out_name = output_path
            .file_name()
            .and_then(|n| n.to_str())
            .map(str::trim)
            .filter(|n| !n.is_empty())
            .ok_or_else(|| {
                MeetingCaptureError::InvalidArgument(format!(
                    "Invalid PDF output path: {}",
                    output_path.display()
                ))
            })?;
        if is_reserved_windows_name(out_name) {
            return Err(MeetingCaptureError::InvalidArgument(format!(
                "Reserved Windows filename cannot be used for PDF export: {out_name}"
            )));
        }
        let existing = if output_path.try_exists()? {
            Some(std::fs::canonicalize(output_path)?)
        } else {
            None
        };
        for input in inputs {
            if !input.image_path.is_file() {
                return Err(MeetingCaptureError::Export(format!(
                    "Source slide file does not exist: {}",
                    input.image_path.display()
                )));
            }
            if let Some(dest) = &existing
                && *dest == std::fs::canonicalize(&input.image_path)?
            {
                return Err(MeetingCaptureError::Export(
                    "Choose a PDF destination different from the original image".into(),
                ));
            }
        }

        let mut doc = Document::with_version("1.4");
        doc.reference_table.cross_reference_type = XrefType::CrossReferenceTable;

        let pages_id = doc.new_object_id();
        let mut page_ids: Vec<ObjectId> = Vec::with_capacity(inputs.len());
        let mut estimated_pdf_bytes: u64 = 4096;

        for input in inputs {
            let (w_px, h_px, compressed_rgb) =
                encode_pdf_image(&input.image_path, resolution, quality)?;

            estimated_pdf_bytes = estimated_pdf_bytes
                .saturating_add(compressed_rgb.len() as u64)
                .saturating_add(1024);
            if estimated_pdf_bytes > MAX_SAFE_PDF_STREAM_BYTES {
                return Err(MeetingCaptureError::Export(
                    "Exported PDF would exceed the 4 GiB PDF 1.4 xref offset limit; split into smaller batches".into(),
                ));
            }

            let mut img_dict = Dictionary::new();
            img_dict.set("Type", Object::Name(b"XObject".to_vec()));
            img_dict.set("Subtype", Object::Name(b"Image".to_vec()));
            img_dict.set("Width", Object::Integer(w_px as i64));
            img_dict.set("Height", Object::Integer(h_px as i64));
            img_dict.set("ColorSpace", Object::Name(b"DeviceRGB".to_vec()));
            img_dict.set("BitsPerComponent", Object::Integer(8));
            img_dict.set("Filter", Object::Name(b"FlateDecode".to_vec()));

            let img_stream = Stream::new(img_dict, compressed_rgb).with_compression(false);
            let img_id = doc.add_object(img_stream);

            let (page_w, page_h, draw_x, draw_y, draw_w, draw_h) =
                compute_page_geometry(w_px, h_px, layout);

            let content = Content {
                operations: vec![
                    Operation::new("q", vec![]),
                    Operation::new(
                        "cm",
                        vec![
                            Object::Real(draw_w),
                            Object::Real(0.0),
                            Object::Real(0.0),
                            Object::Real(draw_h),
                            Object::Real(draw_x),
                            Object::Real(draw_y),
                        ],
                    ),
                    Operation::new("Do", vec![Object::Name(b"Im0".to_vec())]),
                    Operation::new("Q", vec![]),
                ],
            };
            let content_bytes = content
                .encode()
                .map_err(|e| MeetingCaptureError::Pdf(e.to_string()))?;
            let content_id = doc.add_object(Stream::new(Dictionary::new(), content_bytes));

            let mut xobject_dict = Dictionary::new();
            xobject_dict.set("Im0", Object::Reference(img_id));

            let mut resources_dict = Dictionary::new();
            resources_dict.set("XObject", Object::Dictionary(xobject_dict));

            let mut page_dict = Dictionary::new();
            page_dict.set("Type", Object::Name(b"Page".to_vec()));
            page_dict.set("Parent", Object::Reference(pages_id));
            page_dict.set(
                "MediaBox",
                Object::Array(vec![
                    Object::Real(0.0),
                    Object::Real(0.0),
                    Object::Real(page_w),
                    Object::Real(page_h),
                ]),
            );
            page_dict.set("Resources", Object::Dictionary(resources_dict));
            page_dict.set("Contents", Object::Reference(content_id));

            let page_id = doc.add_object(Object::Dictionary(page_dict));
            page_ids.push(page_id);
        }

        let kids: Vec<Object> = page_ids.iter().copied().map(Object::Reference).collect();
        let mut pages_dict = Dictionary::new();
        pages_dict.set("Type", Object::Name(b"Pages".to_vec()));
        pages_dict.set("Kids", Object::Array(kids));
        pages_dict.set("Count", Object::Integer(page_ids.len() as i64));
        doc.set_object(pages_id, Object::Dictionary(pages_dict));

        let mut catalog_dict = Dictionary::new();
        catalog_dict.set("Type", Object::Name(b"Catalog".to_vec()));
        catalog_dict.set("Pages", Object::Reference(pages_id));
        if let Some(outlines_id) = build_pdf_outlines(&mut doc, inputs, &page_ids) {
            catalog_dict.set("Outlines", Object::Reference(outlines_id));
        }
        let catalog_id = doc.add_object(Object::Dictionary(catalog_dict));

        let mut info_dict = Dictionary::new();
        info_dict.set(
            "Producer",
            Object::String(b"MeetingCapture".to_vec(), StringFormat::Literal),
        );
        info_dict.set(
            "Creator",
            Object::String(b"MeetingCapture".to_vec(), StringFormat::Literal),
        );
        if let Some(first_title) = inputs
            .iter()
            .filter_map(|i| i.title.as_deref())
            .map(str::trim)
            .find(|t| !t.is_empty())
        {
            info_dict.set(
                "Title",
                Object::String(encode_pdf_utf16be(first_title), StringFormat::Hexadecimal),
            );
        }
        let info_id = doc.add_object(Object::Dictionary(info_dict));

        doc.trailer.set("Root", Object::Reference(catalog_id));
        doc.trailer.set("Info", Object::Reference(info_id));

        write_with_atomic(output_path, |writer| {
            doc.save_to(writer)?;
            Ok(())
        })?;
        Ok(inputs.len())
    }

    /// Batch copies/exports selected PNG files to `output_dir` with clean sequential/preserved
    /// filenames and atomic file writes.
    pub fn export_images(inputs: &[ExportSlideInput], output_dir: &Path) -> Result<usize> {
        Self::export_images_with_options(
            inputs,
            output_dir,
            ImageResolution::Original,
            ImageQuality::Lossless,
        )
    }

    /// Batch exports selected PNG files to `output_dir` honoring `resolution` and `quality` presets.
    pub fn export_images_with_options(
        inputs: &[ExportSlideInput],
        output_dir: &Path,
        resolution: ImageResolution,
        quality: ImageQuality,
    ) -> Result<usize> {
        if inputs.is_empty() {
            return Err(MeetingCaptureError::Export(
                "No slides provided for image export".into(),
            ));
        }

        // Preflight-check every source image before creating/writing destination files
        // so a missing source slide never leaves a half-exported folder.
        for input in inputs {
            if !input.image_path.is_file() {
                return Err(MeetingCaptureError::Export(format!(
                    "Source slide file does not exist: {}",
                    input.image_path.display()
                )));
            }
        }

        std::fs::create_dir_all(output_dir)?;
        let mut used_names_lower = HashSet::with_capacity(inputs.len());
        let mut written_paths: Vec<PathBuf> = Vec::with_capacity(inputs.len());

        let export_res = (|| -> Result<usize> {
            for (idx, input) in inputs.iter().enumerate() {
                let base_name = build_export_image_stem(idx, input);
                let idx_prefix = format!("{:04}_", idx + 1);
                let mut candidate = format!("{base_name}.png");
                let is_taken = |name: &str, used: &HashSet<String>| -> bool {
                    used.contains(&name.to_ascii_lowercase()) || output_dir.join(name).exists()
                };
                if is_taken(&candidate, &used_names_lower) {
                    let already_prefixed = base_name.starts_with(&idx_prefix);
                    let prefixed = format!("{idx_prefix}{base_name}.png");
                    if !already_prefixed && !is_taken(&prefixed, &used_names_lower) {
                        candidate = prefixed;
                    } else {
                        let mut suffix = 2u32;
                        loop {
                            let next_cand = if already_prefixed {
                                format!("{base_name}_{suffix}.png")
                            } else {
                                format!("{idx_prefix}{base_name}_{suffix}.png")
                            };
                            if !is_taken(&next_cand, &used_names_lower) {
                                candidate = next_cand;
                                break;
                            }
                            suffix = suffix.checked_add(1).ok_or_else(|| {
                                MeetingCaptureError::Export(format!(
                                    "Exhausted export filename disambiguation suffixes for '{base_name}'"
                                ))
                            })?;
                        }
                    }
                }
                used_names_lower.insert(candidate.to_ascii_lowercase());

                let dest_path = output_dir.join(&candidate);
                export_image(&input.image_path, &dest_path, resolution, quality)?;
                written_paths.push(dest_path);
            }

            Ok(inputs.len())
        })();

        if export_res.is_err() {
            for path in &written_paths {
                let _ = std::fs::remove_file(path);
            }
        }
        export_res
    }
}

fn build_export_image_stem(idx: usize, input: &ExportSlideInput) -> String {
    if let Some(title) = input.title.as_deref()
        && !title.trim().is_empty()
    {
        return format!(
            "{:04}_{}",
            idx + 1,
            sanitize_title_preserving_trailing_index(title.trim())
        );
    }

    let orig_stem = input
        .image_path
        .file_stem()
        .and_then(|s| s.to_str())
        .map(str::trim)
        .filter(|s| !s.is_empty());

    match orig_stem {
        Some(stem) => sanitize_filename_component(stem),
        None => format!("slide_{:04}", idx + 1),
    }
}

fn sanitize_title_preserving_trailing_index(title: &str) -> String {
    const MAX_COMPONENT_CHARS: usize = 64;
    if let Some((prefix, digits)) = title.rsplit_once('_')
        && !digits.is_empty()
        && digits.len() <= 8
        && digits.bytes().all(|b| b.is_ascii_digit())
    {
        let suffix = format!("_{digits}");
        let budget = MAX_COMPONENT_CHARS.saturating_sub(suffix.len()).max(1);
        let clean_prefix = sanitize_filename_component(prefix);
        let kept_prefix: String = clean_prefix
            .chars()
            .take(budget)
            .collect::<String>()
            .trim_end_matches([' ', '.'])
            .to_string();
        let combined = if kept_prefix.is_empty() {
            format!("slide{suffix}")
        } else {
            format!("{kept_prefix}{suffix}")
        };
        if !is_reserved_windows_name(&combined) && combined.chars().count() <= MAX_COMPONENT_CHARS {
            return combined;
        }
        return sanitize_filename_component(&combined);
    }
    sanitize_filename_component(title)
}

fn encode_pdf_utf16be(text: &str) -> Vec<u8> {
    let mut out = Vec::with_capacity(2 + text.len() * 2);
    out.extend_from_slice(&[0xFE, 0xFF]);
    for code_unit in text.encode_utf16() {
        out.extend_from_slice(&code_unit.to_be_bytes());
    }
    out
}

fn build_pdf_outlines(
    doc: &mut Document,
    inputs: &[ExportSlideInput],
    page_ids: &[ObjectId],
) -> Option<ObjectId> {
    let titled_items: Vec<(ObjectId, &str)> = inputs
        .iter()
        .zip(page_ids.iter().copied())
        .filter_map(|(inp, pid)| {
            inp.title
                .as_deref()
                .map(str::trim)
                .filter(|t| !t.is_empty())
                .map(|t| (pid, t))
        })
        .collect();
    if titled_items.is_empty() {
        return None;
    }

    let outlines_id = doc.new_object_id();
    let item_ids: Vec<ObjectId> = (0..titled_items.len())
        .map(|_| doc.new_object_id())
        .collect();

    for (i, ((page_id, title), item_id)) in titled_items
        .iter()
        .zip(item_ids.iter().copied())
        .enumerate()
    {
        let mut item = Dictionary::new();
        item.set(
            "Title",
            Object::String(encode_pdf_utf16be(title), StringFormat::Hexadecimal),
        );
        item.set("Parent", Object::Reference(outlines_id));
        if i > 0 {
            item.set("Prev", Object::Reference(item_ids[i - 1]));
        }
        if i + 1 < item_ids.len() {
            item.set("Next", Object::Reference(item_ids[i + 1]));
        }
        item.set(
            "Dest",
            Object::Array(vec![
                Object::Reference(*page_id),
                Object::Name(b"Fit".to_vec()),
            ]),
        );
        doc.set_object(item_id, Object::Dictionary(item));
    }

    let mut outlines = Dictionary::new();
    outlines.set("Type", Object::Name(b"Outlines".to_vec()));
    outlines.set("First", Object::Reference(item_ids[0]));
    outlines.set("Last", Object::Reference(*item_ids.last().unwrap()));
    outlines.set("Count", Object::Integer(item_ids.len() as i64));
    doc.set_object(outlines_id, Object::Dictionary(outlines));
    Some(outlines_id)
}

const PNG_SIGNATURE: &[u8] = b"\x89PNG\r\n\x1a\n";

fn png_error(err: png::DecodingError) -> MeetingCaptureError {
    MeetingCaptureError::Export(format!("Invalid PNG: {err}"))
}

fn png_reader(bytes: &[u8]) -> Result<png::Reader<Cursor<&[u8]>>> {
    let mut decoder = png::Decoder::new(Cursor::new(bytes));
    decoder.set_ignore_text_chunk(true);
    decoder.set_ignore_iccp_chunk(true);
    decoder.ignore_checksums(false);
    decoder.read_info().map_err(png_error)
}

fn export_image(
    path: &Path,
    dest: &Path,
    resolution: ImageResolution,
    quality: ImageQuality,
) -> Result<()> {
    let bytes = read_bytes_with_retry(path)?;
    if resolution == ImageResolution::Original
        && quality == ImageQuality::Lossless
        && bytes.starts_with(PNG_SIGNATURE)
    {
        // A signature alone also matches truncated captures. Verify the rows
        // and the final chunks, then copy exactly the bytes we validated.
        let mut reader = png_reader(&bytes)?;
        while reader.next_row().map_err(png_error)?.is_some() {}
        reader.finish().map_err(png_error)?;
        return write_bytes_atomic(dest, &bytes);
    }
    let rgba = image::load_from_memory(&bytes)?.into_rgba8();
    drop(bytes);
    let (width, height) = rgba.dimensions();
    let mut frame = RawImageFrame {
        width,
        height,
        format: PixelFormat::Rgba8,
        data: rgba.into_raw(),
    };
    if compute_scaled_dimensions(width, height, resolution) != (width, height) {
        frame = resize_frame_to_resolution(&frame, resolution, quality)?;
    }
    encode_png_atomic_with_quality(dest, &frame, quality)
}

/// Common capture format: decode, composite and compress one scanline at a
/// time. Nontrivial PNG layouts and resizing use the general image pipeline.
fn encode_pdf_image(
    path: &Path,
    resolution: ImageResolution,
    quality: ImageQuality,
) -> Result<(u32, u32, Vec<u8>)> {
    let bytes = read_bytes_with_retry(path)?;
    let level = match quality {
        ImageQuality::Lossless => Compression::default(),
        _ => Compression::best(),
    };
    let mut encoder = ZlibEncoder::new(Vec::new(), level);
    if bytes.starts_with(PNG_SIGNATURE) {
        let mut reader = png_reader(&bytes)?;
        let info = reader.info();
        let (width, height, color) = (info.width, info.height, info.color_type);
        if !info.interlaced
            && info.animation_control.is_none()
            && info.trns.is_none()
            && info.bit_depth == png::BitDepth::Eight
            && matches!(color, png::ColorType::Rgb | png::ColorType::Rgba)
            && (width, height) == compute_scaled_dimensions(width, height, resolution)
        {
            let mut sink = BufWriter::with_capacity(64 * 1024, &mut encoder);
            let mut row_rgb = Vec::new();
            while let Some(row) = reader.next_row().map_err(png_error)? {
                row_rgb.clear();
                if color == png::ColorType::Rgba {
                    crate::storage::atomic::append_rgb_over_white(
                        &mut row_rgb,
                        row.data(),
                        PixelFormat::Rgba8,
                    );
                } else {
                    row_rgb.extend_from_slice(row.data());
                }
                quantize_rgb_in_place(&mut row_rgb, quality);
                sink.write_all(&row_rgb)?;
            }
            reader.finish().map_err(png_error)?;
            sink.flush()?;
            drop(sink);
            return Ok((width, height, encoder.finish()?));
        }
    }
    let mut img = image::load_from_memory(&bytes)?;
    drop(bytes);
    let width = img.width();
    let height = img.height();
    if width == 0 || height == 0 {
        return Err(MeetingCaptureError::Export(format!(
            "Image has zero dimensions: {}",
            path.display()
        )));
    }

    let (target_w, target_h) = compute_scaled_dimensions(width, height, resolution);
    if target_w != width || target_h != height {
        let filter = match quality {
            ImageQuality::Lossless | ImageQuality::High => FilterType::Lanczos3,
            ImageQuality::Balanced => FilterType::CatmullRom,
            ImageQuality::Compact => FilterType::Triangle,
        };
        img = img.resize_exact(target_w, target_h, filter);
    }

    let final_w = img.width();
    let final_h = img.height();
    let mut rgb8 = match img.color() {
        ColorType::Rgb8 => img.into_rgb8().into_raw(),
        ColorType::Rgba8
        | ColorType::La8
        | ColorType::Rgba16
        | ColorType::La16
        | ColorType::Rgba32F => {
            let mut rgb = Vec::with_capacity(final_w as usize * final_h as usize * 3);
            crate::storage::atomic::append_rgb_over_white(
                &mut rgb,
                img.into_rgba8().as_raw(),
                PixelFormat::Rgba8,
            );
            rgb
        }
        _ => img.into_rgb8().into_raw(),
    };

    quantize_rgb_in_place(&mut rgb8, quality);
    encoder.write_all(&rgb8)?;
    Ok((final_w, final_h, encoder.finish()?))
}

fn compute_page_geometry(
    w_px: u32,
    h_px: u32,
    layout: PdfLayoutMode,
) -> (f64, f64, f64, f64, f64, f64) {
    let slide_pt_w = w_px as f64 * POINTS_PER_INCH / REFERENCE_DPI;
    let slide_pt_h = h_px as f64 * POINTS_PER_INCH / REFERENCE_DPI;

    match layout {
        PdfLayoutMode::OriginalAspect => {
            let mut page_w = slide_pt_w;
            let mut page_h = slide_pt_h;
            let max_dim = page_w.max(page_h);
            if max_dim > MAX_PDF_PAGE_PT {
                let s = MAX_PDF_PAGE_PT / max_dim;
                page_w *= s;
                page_h *= s;
            }
            let min_dim = page_w.min(page_h);
            if min_dim < MIN_PDF_PAGE_PT && min_dim > 0.0 {
                let s = MIN_PDF_PAGE_PT / min_dim;
                if (page_w * s).max(page_h * s) <= MAX_PDF_PAGE_PT {
                    page_w *= s;
                    page_h *= s;
                } else {
                    page_w = page_w.clamp(MIN_PDF_PAGE_PT, MAX_PDF_PAGE_PT);
                    page_h = page_h.clamp(MIN_PDF_PAGE_PT, MAX_PDF_PAGE_PT);
                }
            }
            (page_w, page_h, 0.0, 0.0, page_w, page_h)
        }
        PdfLayoutMode::A4Fit => {
            let (page_w, page_h) = if w_px >= h_px {
                (A4_LONG_PT, A4_SHORT_PT)
            } else {
                (A4_SHORT_PT, A4_LONG_PT)
            };
            let scale = (page_w / slide_pt_w).min(page_h / slide_pt_h);
            let draw_w = slide_pt_w * scale;
            let draw_h = slide_pt_h * scale;
            let draw_x = (page_w - draw_w) * 0.5;
            let draw_y = (page_h - draw_h) * 0.5;
            (page_w, page_h, draw_x, draw_y, draw_w, draw_h)
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::config::types::{PixelFormat, RawImageFrame};
    use crate::storage::encode_png_atomic;
    use std::path::PathBuf;

    fn unique_temp_dir(label: &str) -> PathBuf {
        let nanos = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .map(|d| d.as_nanos())
            .unwrap_or(0);
        let dir = std::env::temp_dir().join(format!(
            "mc_export_test_{}_{}_{}",
            label,
            std::process::id(),
            nanos
        ));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        dir
    }

    fn make_rgb_pattern_frame(width: u32, height: u32, seed: u8) -> (RawImageFrame, Vec<u8>) {
        let mut rgba = Vec::with_capacity((width * height * 4) as usize);
        let mut expected_rgb = Vec::with_capacity((width * height * 3) as usize);
        for y in 0..height {
            for x in 0..width {
                let r = seed.wrapping_add(((x * 23 + y * 3) % 251) as u8);
                let g = seed.wrapping_add(((x * 13 + y * 19) % 251) as u8);
                let b = seed.wrapping_add(((x * 7 + y * 29) % 251) as u8);
                rgba.extend_from_slice(&[r, g, b, 255]);
                expected_rgb.extend_from_slice(&[r, g, b]);
            }
        }
        (
            RawImageFrame {
                width,
                height,
                format: PixelFormat::Rgba8,
                data: rgba,
            },
            expected_rgb,
        )
    }

    #[test]
    fn pdf_export_original_aspect_is_lossless_flatedecode_and_exact_aspect() {
        let dir = unique_temp_dir("pdf_lossless");
        let p1 = dir.join("slide_0001.png");
        let p2 = dir.join("slide_0002.png");
        let out_pdf = dir.join("deck.pdf");

        let (f1, rgb1) = make_rgb_pattern_frame(160, 90, 5);
        let (f2, rgb2) = make_rgb_pattern_frame(120, 160, 70);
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

        let count = Exporter::export_pdf(&inputs, &out_pdf, PdfLayoutMode::OriginalAspect).unwrap();
        assert_eq!(count, 2);
        assert!(out_pdf.exists());
        assert!(!dir.join(".deck.pdf.tmp").exists());

        // Inspect generated PDF via lopdf
        let doc = Document::load(&out_pdf).unwrap();
        assert_eq!(doc.version, "1.4");
        let pages = doc.get_pages();
        assert_eq!(pages.len(), 2);

        let expected = [(160u32, 90u32, rgb1), (120u32, 160u32, rgb2)];

        for ((_, page_id), (exp_w, exp_h, exp_rgb)) in pages.iter().zip(expected.iter()) {
            let page_dict = doc.get_dictionary(*page_id).unwrap();
            let media_box = page_dict.get(b"MediaBox").unwrap().as_array().unwrap();
            let mb_w = media_box[2].as_float().unwrap() as f64;
            let mb_h = media_box[3].as_float().unwrap() as f64;
            let actual_ratio = mb_w / mb_h;
            let expected_ratio = *exp_w as f64 / *exp_h as f64;
            assert!(
                (actual_ratio - expected_ratio).abs() < 1e-4,
                "aspect mismatch: {actual_ratio} vs {expected_ratio}"
            );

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
            let im0_ref = xobjects.get(b"Im0").unwrap().as_reference().unwrap();
            let im0 = doc.get_object(im0_ref).unwrap().as_stream().unwrap();

            let filter = im0.dict.get(b"Filter").unwrap().as_name().unwrap();
            assert_eq!(filter, b"FlateDecode");
            assert_ne!(filter, b"DCTDecode");

            let cs = im0.dict.get(b"ColorSpace").unwrap().as_name().unwrap();
            assert_eq!(cs, b"DeviceRGB");
            assert_eq!(
                im0.dict.get(b"BitsPerComponent").unwrap().as_i64().unwrap(),
                8
            );
            assert_eq!(
                im0.dict.get(b"Width").unwrap().as_i64().unwrap(),
                *exp_w as i64
            );
            assert_eq!(
                im0.dict.get(b"Height").unwrap().as_i64().unwrap(),
                *exp_h as i64
            );

            // Pixel-exact lossless decode check
            let decoded_rgb = im0.get_plain_content().unwrap();
            assert_eq!(decoded_rgb, *exp_rgb);
        }

        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn pdf_export_a4_fit_orients_and_preserves_aspect_ratio() {
        let dir = unique_temp_dir("pdf_a4");
        let p_land = dir.join("land.png");
        let p_port = dir.join("port.png");
        let out_pdf = dir.join("a4.pdf");

        let (f_land, _) = make_rgb_pattern_frame(192, 108, 1);
        let (f_port, _) = make_rgb_pattern_frame(90, 160, 2);
        encode_png_atomic(&p_land, &f_land).unwrap();
        encode_png_atomic(&p_port, &f_port).unwrap();

        let inputs = vec![
            ExportSlideInput {
                image_path: p_land,
                title: None,
            },
            ExportSlideInput {
                image_path: p_port,
                title: None,
            },
        ];

        let count = Exporter::export_pdf(&inputs, &out_pdf, PdfLayoutMode::A4Fit).unwrap();
        assert_eq!(count, 2);

        let doc = Document::load(&out_pdf).unwrap();
        let pages = doc.get_pages();
        assert_eq!(pages.len(), 2);

        // Page 1: Landscape A4
        let mb1 = doc
            .get_dictionary(pages[&1])
            .unwrap()
            .get(b"MediaBox")
            .unwrap()
            .as_array()
            .unwrap();
        assert!((mb1[2].as_float().unwrap() as f64 - A4_LONG_PT).abs() < 1e-3);
        assert!((mb1[3].as_float().unwrap() as f64 - A4_SHORT_PT).abs() < 1e-3);

        // Page 2: Portrait A4
        let mb2 = doc
            .get_dictionary(pages[&2])
            .unwrap()
            .get(b"MediaBox")
            .unwrap()
            .as_array()
            .unwrap();
        assert!((mb2[2].as_float().unwrap() as f64 - A4_SHORT_PT).abs() < 1e-3);
        assert!((mb2[3].as_float().unwrap() as f64 - A4_LONG_PT).abs() < 1e-3);

        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn export_images_handles_cross_session_name_collisions_and_titles() {
        let dir = unique_temp_dir("export_images");
        let s1 = dir.join("session1");
        let s2 = dir.join("session2");
        let out_dir = dir.join("exported");
        std::fs::create_dir_all(&s1).unwrap();
        std::fs::create_dir_all(&s2).unwrap();

        let p1 = s1.join("slide_0001.png");
        let p2 = s2.join("slide_0001.png");
        let p3 = s2.join("slide_0002.png");

        let (f1, _) = make_rgb_pattern_frame(16, 16, 11);
        let (f2, _) = make_rgb_pattern_frame(16, 16, 22);
        let (f3, _) = make_rgb_pattern_frame(16, 16, 33);
        encode_png_atomic(&p1, &f1).unwrap();
        encode_png_atomic(&p2, &f2).unwrap();
        encode_png_atomic(&p3, &f3).unwrap();

        let inputs = vec![
            ExportSlideInput {
                image_path: p1.clone(),
                title: None,
            },
            ExportSlideInput {
                image_path: p2.clone(),
                title: None,
            },
            ExportSlideInput {
                image_path: p3.clone(),
                title: Some("Budget: Summary?".into()),
            },
        ];

        let count = Exporter::export_images(&inputs, &out_dir).unwrap();
        assert_eq!(count, 3);
        assert_eq!(
            std::fs::read(out_dir.join("slide_0001.png")).unwrap(),
            std::fs::read(&p1).unwrap()
        );
        assert_eq!(
            std::fs::read(out_dir.join("0002_slide_0001.png")).unwrap(),
            std::fs::read(&p2).unwrap()
        );
        assert_eq!(
            std::fs::read(out_dir.join("0003_Budget_ Summary_.png")).unwrap(),
            std::fs::read(&p3).unwrap()
        );

        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn pdf_export_composites_alpha_over_white_without_dct() {
        let dir = unique_temp_dir("pdf_alpha");
        let p = dir.join("alpha.png");
        let out_pdf = dir.join("alpha.pdf");

        let frame = RawImageFrame {
            width: 2,
            height: 1,
            format: PixelFormat::Rgba8,
            data: vec![
                255, 0, 0, 0, // transparent -> white (255, 255, 255)
                0, 0, 200, 255, // opaque -> (0, 0, 200)
            ],
        };
        encode_png_atomic(&p, &frame).unwrap();

        let count = Exporter::export_pdf(
            &[ExportSlideInput {
                image_path: p,
                title: None,
            }],
            &out_pdf,
            PdfLayoutMode::OriginalAspect,
        )
        .unwrap();
        assert_eq!(count, 1);

        let doc = Document::load(&out_pdf).unwrap();
        let page_id = *doc.get_pages().values().next().unwrap();
        let page_dict = doc.get_dictionary(page_id).unwrap();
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
        let im0 = doc
            .get_object(xobjects.get(b"Im0").unwrap().as_reference().unwrap())
            .unwrap()
            .as_stream()
            .unwrap();
        assert_eq!(
            im0.dict.get(b"Filter").unwrap().as_name().unwrap(),
            b"FlateDecode"
        );
        assert_eq!(
            im0.get_plain_content().unwrap(),
            vec![255, 255, 255, 0, 0, 200]
        );

        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn pdf_cannot_replace_its_source_image_even_through_a_path_alias() {
        let dir = unique_temp_dir("pdf-alias");
        let path = dir.join("page.png");
        let (frame, _) = make_rgb_pattern_frame(20, 18, 1);
        encode_png_atomic(&path, &frame).unwrap();
        let bytes = std::fs::read(&path).unwrap();
        let input = ExportSlideInput {
            image_path: path.clone(),
            title: None,
        };
        let alias = dir.join(".").join("page.png");
        assert!(Exporter::export_pdf(&[input], &alias, PdfLayoutMode::OriginalAspect).is_err());
        assert_eq!(std::fs::read(&path).unwrap(), bytes);
        std::fs::remove_dir_all(dir).unwrap();
    }

    #[test]
    fn truncated_png_with_valid_signature_rolls_back_both_export_formats() {
        let dir = unique_temp_dir("truncated");
        let (frame, _) = make_rgb_pattern_frame(81, 57, 2);
        let good = dir.join("ok.png");
        encode_png_atomic(&good, &frame).unwrap();
        let bytes = std::fs::read(&good).unwrap();
        let broken = dir.join("broken.png");
        let pdf = dir.join("deck.pdf");
        let out = dir.join("images");
        std::fs::create_dir(&out).unwrap();
        std::fs::write(&pdf, b"previous pdf").unwrap();
        std::fs::write(out.join("ok.png"), b"previous png").unwrap();
        let inputs = [good, broken.clone()].map(|image_path| ExportSlideInput {
            image_path,
            title: None,
        });
        for len in [8, bytes.len() / 2, bytes.len() - 12] {
            std::fs::write(&broken, &bytes[..len]).unwrap();
            assert!(
                Exporter::export_images(&inputs, &out).is_err(),
                "accepted {len} bytes"
            );
            assert_eq!(std::fs::read_dir(&out).unwrap().count(), 1);
            assert_eq!(std::fs::read(out.join("ok.png")).unwrap(), b"previous png");
            assert!(Exporter::export_pdf(&inputs, &pdf, PdfLayoutMode::OriginalAspect).is_err());
            assert_eq!(std::fs::read(&pdf).unwrap(), b"previous pdf");
        }
        std::fs::remove_dir_all(dir).unwrap();
    }

    #[test]
    fn pdf_scanlines_match_rgb_alpha_and_quantization_for_all_presets() {
        use std::io::Read;
        let dir = unique_temp_dir("scanlines");
        let path = dir.join("input.png");
        let (mut frame, _) = make_rgb_pattern_frame(321, 199, 45);
        for (i, px) in frame.data.as_chunks_mut::<4>().0.iter_mut().enumerate() {
            px[3] = i as u8;
        }
        for source in [ImageQuality::Lossless, ImageQuality::High] {
            encode_png_atomic_with_quality(&path, &frame, source).unwrap();
            for quality in [
                ImageQuality::Lossless,
                ImageQuality::High,
                ImageQuality::Balanced,
                ImageQuality::Compact,
            ] {
                let (w, h, compressed) =
                    encode_pdf_image(&path, ImageResolution::Original, quality).unwrap();
                assert_eq!((w, h), (321, 199));
                let mut actual = Vec::new();
                flate2::read::ZlibDecoder::new(compressed.as_slice())
                    .read_to_end(&mut actual)
                    .unwrap();
                let mut expected = crate::storage::frame_to_rgb8_bytes(&frame).unwrap();
                quantize_rgb_in_place(&mut expected, quality);
                assert_eq!(actual, expected);
            }
        }
        std::fs::remove_dir_all(dir).unwrap();
    }

    #[test]
    fn export_images_avoids_double_prefix_and_rolls_back_partial_writes_on_error() {
        let dir = unique_temp_dir("export_prefix_rollback");
        let out_dir = dir.join("out");
        std::fs::create_dir_all(&out_dir).unwrap();

        let p1 = dir.join("s1.png");
        let (f1, _) = make_rgb_pattern_frame(16, 16, 17);
        encode_png_atomic(&p1, &f1).unwrap();

        // Pre-populate 0001_Deck.png so exporting titled "Deck" at idx 0 collides with an already-prefixed name.
        std::fs::write(out_dir.join("0001_Deck.png"), b"existing").unwrap();
        let count = Exporter::export_images(
            &[ExportSlideInput {
                image_path: p1.clone(),
                title: Some("Deck".into()),
            }],
            &out_dir,
        )
        .unwrap();
        assert_eq!(count, 1);
        assert!(out_dir.join("0001_Deck_2.png").exists());
        assert!(!out_dir.join("0001_0001_Deck.png").exists());

        // Mid-batch failure (second file is corrupt PNG) must clean up newly written files from this batch.
        let p_bad = dir.join("corrupt.png");
        std::fs::write(&p_bad, b"not a png").unwrap();
        let out_dir_fail = dir.join("out_fail");
        let err = Exporter::export_images(
            &[
                ExportSlideInput {
                    image_path: p1,
                    title: Some("GoodSlide".into()),
                },
                ExportSlideInput {
                    image_path: p_bad,
                    title: Some("BadSlide".into()),
                },
            ],
            &out_dir_fail,
        );
        assert!(err.is_err());
        assert!(
            !out_dir_fail.join("0001_GoodSlide.png").exists(),
            "Partial export output must be rolled back when a later slide fails"
        );

        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn export_pdf_and_images_honor_resolution_and_quality_options() {
        let dir = unique_temp_dir("export_res_quality");
        let src_png = dir.join("slide_4k_like.png");
        let (big_frame, _) = make_rgb_pattern_frame(1600, 900, 19);
        encode_png_atomic(&src_png, &big_frame).unwrap();

        let input = [ExportSlideInput {
            image_path: src_png,
            title: Some("ResTest".into()),
        }];

        // PDF downscaled to 720p + Balanced quality
        let out_pdf = dir.join("deck_720p.pdf");
        let pages = Exporter::export_pdf_with_options(
            &input,
            &out_pdf,
            PdfLayoutMode::OriginalAspect,
            ImageResolution::Hd720p,
            ImageQuality::Balanced,
        )
        .unwrap();
        assert_eq!(pages, 1);
        let doc = Document::load(&out_pdf).unwrap();
        let page_id = *doc.get_pages().values().next().unwrap();
        let page_dict = doc.get_dictionary(page_id).unwrap();
        let xobj = page_dict
            .get_deref(b"Resources", &doc)
            .unwrap()
            .as_dict()
            .unwrap()
            .get_deref(b"XObject", &doc)
            .unwrap()
            .as_dict()
            .unwrap();
        let im0 = doc
            .get_object(xobj.get(b"Im0").unwrap().as_reference().unwrap())
            .unwrap()
            .as_stream()
            .unwrap();
        assert_eq!(im0.dict.get(b"Width").unwrap().as_i64().unwrap(), 1280);
        assert_eq!(im0.dict.get(b"Height").unwrap().as_i64().unwrap(), 720);

        // Batch PNG downscaled to 720p + Compact quality
        let out_imgs = dir.join("imgs_720p");
        let count = Exporter::export_images_with_options(
            &input,
            &out_imgs,
            ImageResolution::Hd720p,
            ImageQuality::Compact,
        )
        .unwrap();
        assert_eq!(count, 1);
        let (w, h) = crate::storage::validate_png_file(&out_imgs.join("0001_ResTest.png")).unwrap();
        assert_eq!((w, h), (1280, 720));

        let _ = std::fs::remove_dir_all(&dir);
    }
}
