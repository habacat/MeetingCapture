use std::env;
use std::fs::{self, File};
use std::io::BufWriter;
use std::path::{Path, PathBuf};

const APP_ICON_SVG: &str = "assets/app.svg";
const APP_MANIFEST: &str = "assets/app.manifest";

/// Standard Windows icon sizes covering 100%–200% DPI taskbar/titlebar/tray and Explorer views.
const ICON_SIZES: &[u32] = &[16, 24, 32, 48, 64, 128, 256];

fn main() {
    println!("cargo:rerun-if-changed={APP_ICON_SVG}");
    println!("cargo:rerun-if-changed={APP_MANIFEST}");
    println!("cargo:rerun-if-changed=build.rs");

    let out_dir = PathBuf::from(env::var_os("OUT_DIR").expect("OUT_DIR must be set by Cargo"));
    let ico_path = out_dir.join("app.ico");
    let rgba64_path = out_dir.join("app_icon_64.rgba");

    render_svg_to_ico_and_rgba64(Path::new(APP_ICON_SVG), &ico_path, &rgba64_path)
        .expect("Failed to render assets/app.svg into multi-resolution app.ico");

    if env::var_os("CARGO_CFG_WINDOWS").is_some() {
        let mut res = winres::WindowsResource::new();
        res.set_icon(
            ico_path
                .to_str()
                .expect("OUT_DIR app.ico path must be valid UTF-8"),
        );
        res.set_manifest_file(APP_MANIFEST);
        res.set("ProductName", "MeetingCapture");
        res.set(
            "FileDescription",
            "MeetingCapture - Automatic Meeting Slide Capture",
        );

        if let Err(err) = res.compile() {
            panic!("Failed to compile Windows resources: {err}");
        }
    }
}

fn render_svg_to_ico_and_rgba64(
    svg_path: &Path,
    ico_path: &Path,
    rgba64_path: &Path,
) -> Result<(), String> {
    let svg_bytes =
        fs::read(svg_path).map_err(|e| format!("unable to read {}: {e}", svg_path.display()))?;

    let options = resvg::usvg::Options::default();
    let tree = resvg::usvg::Tree::from_data(&svg_bytes, &options)
        .map_err(|e| format!("invalid SVG {}: {e}", svg_path.display()))?;

    let svg_size = tree.size();
    let mut icon_dir = ico::IconDir::new(ico::ResourceType::Icon);

    for &dim in ICON_SIZES {
        let mut pixmap = resvg::tiny_skia::Pixmap::new(dim, dim)
            .ok_or_else(|| format!("failed to allocate {dim}x{dim} pixmap"))?;

        let scale_x = dim as f32 / svg_size.width();
        let scale_y = dim as f32 / svg_size.height();
        let transform = resvg::tiny_skia::Transform::from_scale(scale_x, scale_y);

        resvg::render(&tree, transform, &mut pixmap.as_mut());

        let straight_rgba = unpremultiply_rgba(pixmap.data());
        if dim == 64 {
            fs::write(rgba64_path, &straight_rgba)
                .map_err(|e| format!("unable to write {}: {e}", rgba64_path.display()))?;
        }
        let image = ico::IconImage::from_rgba_data(dim, dim, straight_rgba);
        // Per Microsoft Windows Icon guidelines, encode < 256px frames as 32-bpp BMP/DIB
        // for universal Win32 / GDI+ / Explorer compatibility, and 256px as PNG.
        let entry = if dim >= 256 {
            ico::IconDirEntry::encode_as_png(&image)
        } else {
            ico::IconDirEntry::encode_as_bmp(&image)
        }
        .map_err(|e| format!("failed to encode {dim}x{dim} ICO entry: {e}"))?;
        icon_dir.add_entry(entry);
    }

    let file = File::create(ico_path)
        .map_err(|e| format!("unable to create {}: {e}", ico_path.display()))?;
    let mut writer = BufWriter::new(file);
    icon_dir
        .write(&mut writer)
        .map_err(|e| format!("failed to write {}: {e}", ico_path.display()))?;

    Ok(())
}

/// Converts `tiny_skia` premultiplied RGBA8 pixels to straight (unpremultiplied) RGBA8
/// expected by `ico::IconImage`, preventing dark halos on anti-aliased edges.
fn unpremultiply_rgba(premul: &[u8]) -> Vec<u8> {
    let mut out = Vec::with_capacity(premul.len());
    for &px in premul.as_chunks::<4>().0 {
        let a = px[3];
        if a == 0 {
            out.extend_from_slice(&[0, 0, 0, 0]);
        } else if a == 255 {
            out.extend_from_slice(&px);
        } else {
            let a32 = u32::from(a);
            let unpremul =
                |c: u8| -> u8 { (((u32::from(c) * 255) + (a32 / 2)) / a32).min(255) as u8 };
            out.push(unpremul(px[0]));
            out.push(unpremul(px[1]));
            out.push(unpremul(px[2]));
            out.push(a);
        }
    }
    out
}
