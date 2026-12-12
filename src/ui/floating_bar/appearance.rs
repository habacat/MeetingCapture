//! Geometry and colours shared by Win32 painting, hit testing and the settings preview.
use super::FloatingBarAction;
use crate::config::types::{CaptureStatus, FloatingBarSettings, Language};
use crate::i18n::tr;

pub(crate) type Rgb = [u8; 3];

#[derive(Clone, Copy)]
pub(crate) struct BarLayout {
    pub size: (i32, i32),
    pub status_width: i32,
    pub actions: &'static [FloatingBarAction],
}

impl BarLayout {
    pub fn new(compact: bool) -> Self {
        use FloatingBarAction::*;
        if compact {
            Self {
                size: (230, 34),
                status_width: 101,
                actions: &[ToggleCapture, ManualSnapshot],
            }
        } else {
            Self {
                size: (452, 36),
                status_width: 134,
                actions: &[
                    ToggleCapture,
                    ManualSnapshot,
                    SelectRoi,
                    OpenGallery,
                    BindWindow,
                ],
            }
        }
    }

    pub fn slots(
        self,
        width: i32,
        height: i32,
        dpi: u32,
    ) -> impl Iterator<Item = (FloatingBarAction, [i32; 4])> {
        let px = |n| crate::ui::dpi::scale_for_dpi(n, dpi);
        let gap = px(5);
        let pad = px(7);
        let top = px(5);
        let bottom = (height - top).max(top + 1);
        let count = self.actions.len() as i32;
        let left = (px(self.status_width) + pad).min((width - pad - count * px(35)).max(0));
        let available = (width - left - pad - (count - 1) * gap).max(0);
        self.actions.iter().enumerate().map(move |(i, action)| {
            let i = i as i32;
            let x = left + i * gap;
            (
                *action,
                [
                    x + available * i / count,
                    top,
                    x + available * (i + 1) / count,
                    bottom,
                ],
            )
        })
    }
}

pub(crate) fn button_label(
    lang: Language,
    status: &CaptureStatus,
    action: FloatingBarAction,
) -> &'static str {
    let s = tr(lang);
    match action {
        FloatingBarAction::ToggleCapture => match status {
            CaptureStatus::Capturing
            | CaptureStatus::DynamicVideo
            | CaptureStatus::ProtectedBlack
            | CaptureStatus::Reconnecting => s.bar_btn_pause,
            CaptureStatus::PausedByUser | CaptureStatus::PausedMinimized => s.bar_btn_resume,
            _ => s.bar_btn_start,
        },
        FloatingBarAction::ManualSnapshot => s.bar_btn_snap,
        FloatingBarAction::SelectRoi => s.bar_btn_roi,
        FloatingBarAction::OpenGallery => s.bar_btn_home,
        FloatingBarAction::BindWindow => s.bar_btn_bind,
    }
}

pub(crate) fn mix(a: Rgb, b: Rgb, weight: u8) -> Rgb {
    let w = u32::from(weight);
    std::array::from_fn(|i| ((u32::from(a[i]) * (255 - w) + u32::from(b[i]) * w + 127) / 255) as u8)
}

fn luminance(rgb: Rgb) -> f32 {
    let [r, g, b] = rgb.map(|value| {
        let c = f32::from(value) / 255.;
        if c <= 0.04045 {
            c / 12.92
        } else {
            ((c + 0.055) / 1.055).powf(2.4)
        }
    });
    0.2126 * r + 0.7152 * g + 0.0722 * b
}

fn ink(bg: Rgb) -> Rgb {
    if luminance(bg) > 0.183 {
        [9, 17, 31]
    } else {
        [252, 253, 255]
    }
}

pub(crate) struct BarColors {
    pub background: Rgb,
    pub text: Rgb,
    pub border: Rgb,
    pub grip: Rgb,
    pub button: Rgb,
    pub button_text: Rgb,
    pub hover: Rgb,
    pub hover_text: Rgb,
    pub live: Rgb,
    pub recording: Rgb,
}

impl BarColors {
    pub fn new(style: FloatingBarSettings) -> Self {
        let background = style.background;
        let text = ink(background);
        let light = text[0] < 128;
        let button = mix(background, text, if light { 19 } else { 28 });
        let hover = mix(background, text, if light { 36 } else { 53 });
        Self {
            background,
            text,
            button,
            hover,
            button_text: ink(button),
            hover_text: ink(hover),
            border: mix(background, text, 48),
            grip: mix(background, text, 133),
            live: if light { [0, 107, 79] } else { [94, 225, 174] },
            recording: if light {
                [182, 25, 50]
            } else {
                [255, 115, 131]
            },
        }
    }
}

#[test]
fn compact_and_full_layouts_share_order_and_keep_hit_targets_separate() {
    for compact in [false, true] {
        let layout = BarLayout::new(compact);
        for dpi in [96, 120, 144, 192, 240] {
            let scaled = |v| crate::ui::dpi::scale_for_dpi(v, dpi);
            let w = scaled(layout.size.0);
            let h = scaled(layout.size.1);
            let mut previous = scaled(layout.status_width);
            let mut count = 0;
            for (_, [l, t, r, b]) in layout.slots(w, h, dpi) {
                assert!(l > previous && r - l >= scaled(48) && r < w);
                assert!(t > 0 && t < b && b < h);
                previous = r;
                count += 1;
            }
            assert_eq!(count, if compact { 2 } else { 5 });
        }
    }
}
