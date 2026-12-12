//! One decoder, one replaceable pending request. Each request owns its response
//! channel, so changing session or reloading can never display an older result.
use crate::config::types::Result;
use crate::storage::decode_png_to_rgba;
use crossbeam_channel::{Receiver, Sender, TryRecvError, TrySendError, bounded};
use eframe::egui::{ColorImage, Context, TextureHandle, TextureOptions};
use std::path::PathBuf;

struct Request {
    path: PathBuf,
    max_side: u32,
    reply: Sender<Option<ColorImage>>,
}

enum State {
    Loading(Receiver<Option<ColorImage>>),
    Ready(TextureHandle),
    Failed,
}

pub(super) struct Preview {
    tx: Sender<Request>,
    pending: Receiver<Request>,
    current: Option<(PathBuf, State)>,
}

impl Preview {
    pub fn new(ctx: Context) -> Result<Self> {
        let (tx, pending) = bounded::<Request>(1);
        let rx = pending.clone();
        std::thread::Builder::new()
            .name("mc-preview".into())
            .spawn(move || {
                for req in rx {
                    let image = match decode_png_to_rgba(&req.path) {
                        Ok(frame) => preview_image(frame, req.max_side),
                        Err(err) => {
                            tracing::warn!(error = %err, "Could not decode slide preview");
                            None
                        }
                    };
                    if req.reply.try_send(image).is_ok() {
                        ctx.request_repaint();
                    }
                }
            })?;
        Ok(Self {
            tx,
            pending,
            current: None,
        })
    }

    pub fn clear(&mut self) {
        self.current = None;
        let _ = self.pending.try_recv();
    }

    pub fn loading(&self) -> bool {
        matches!(self.current, Some((_, State::Loading(_))))
    }

    pub fn texture(&self) -> Option<&TextureHandle> {
        match &self.current {
            Some((_, State::Ready(tex))) => Some(tex),
            _ => None,
        }
    }

    pub fn show(&mut self, ctx: &Context, path: PathBuf) {
        if self.current.as_ref().is_none_or(|(key, _)| *key != path) {
            let (reply, rx) = bounded(1);
            let req = Request {
                path: path.clone(),
                max_side: ctx.input(|i| i.max_texture_side).clamp(1, 8192) as u32,
                reply,
            };
            if let Err(TrySendError::Full(req)) = self.tx.try_send(req) {
                let _ = self.pending.try_recv();
                let _ = self.tx.try_send(req);
            }
            self.current = Some((path, State::Loading(rx)));
        }
        if let Some((_, state)) = &mut self.current
            && let State::Loading(rx) = state
        {
            *state = match rx.try_recv() {
                Ok(Some(img)) => {
                    State::Ready(ctx.load_texture("slide-preview", img, TextureOptions::LINEAR))
                }
                Err(TryRecvError::Empty) => return,
                _ => State::Failed,
            };
        }
    }
}

/// Scale oversized images on the decoder thread, leaving the original file
/// untouched. Uploading a texture larger than the adapter limit can abort egui.
fn preview_image(frame: crate::RawImageFrame, limit: u32) -> Option<ColorImage> {
    let mut image = image::RgbaImage::from_raw(frame.width, frame.height, frame.data)?;
    if image.width().max(image.height()) > limit {
        image = image::DynamicImage::ImageRgba8(image)
            .resize(limit, limit, image::imageops::FilterType::Triangle)
            .into_rgba8();
    }
    Some(ColorImage::from_rgba_unmultiplied(
        [image.width() as usize, image.height() as usize],
        image.as_raw(),
    ))
}

#[test]
fn oversized_preview_fits_adapter_and_keeps_aspect_ratio() {
    let frame = crate::RawImageFrame {
        width: 360,
        height: 180,
        format: crate::PixelFormat::Rgba8,
        data: vec![255; 360 * 180 * 4],
    };
    assert_eq!(preview_image(frame, 120).unwrap().size, [120, 60]);
}
