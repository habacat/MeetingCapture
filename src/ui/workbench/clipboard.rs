//! Decode and prepare the original in the background. Only publication requires
//! the owning window. A later Copy command supersedes the earlier request.
use super::loader::Latest;
use super::*;
use crate::ui::win32_util::{ClipboardDib, ClipboardResult, clipboard_sequence};
use crossbeam_channel::TryRecvError;

struct Pending {
    sequence: u32,
    reply: Receiver<Result<ClipboardDib>>,
    prepared: Option<ClipboardDib>,
    attempts: u8,
}

pub(super) struct ClipboardCopy {
    worker: Latest<PathBuf, Result<ClipboardDib>>,
    pending: Option<Pending>,
}

impl ClipboardCopy {
    pub fn new(ctx: egui::Context) -> Result<Self> {
        let worker = Latest::new(ctx, "mc-copy", |path: PathBuf| {
            ClipboardDib::prepare(&decode_png_to_rgba(&path)?)
        })?;
        Ok(Self {
            worker,
            pending: None,
        })
    }

    pub fn start(&mut self, path: PathBuf) {
        self.pending = Some(Pending {
            sequence: clipboard_sequence(),
            reply: self.worker.submit(path),
            prepared: None,
            attempts: 0,
        });
    }

    pub fn poll(
        &mut self,
        send: impl FnOnce(&mut ClipboardDib, u32) -> Result<ClipboardResult>,
    ) -> Result<Option<ClipboardResult>> {
        let Some(mut job) = self.pending.take() else {
            return Ok(None);
        };
        let mut dib = match job.prepared.take() {
            Some(dib) => dib,
            None => match job.reply.try_recv() {
                Ok(result) => result?,
                Err(TryRecvError::Empty) => {
                    self.pending = Some(job);
                    return Ok(None);
                }
                Err(TryRecvError::Disconnected) => {
                    return Err(MeetingCaptureError::Win32(
                        "Clipboard worker stopped".into(),
                    ));
                }
            },
        };
        match send(&mut dib, job.sequence)? {
            ClipboardResult::Busy if job.attempts < 2 => {
                job.attempts += 1;
                job.prepared = Some(dib);
                self.pending = Some(job);
                Ok(Some(ClipboardResult::Busy))
            }
            ClipboardResult::Busy => Err(MeetingCaptureError::Win32("Clipboard is busy".into())),
            result => Ok(Some(result)),
        }
    }
}

#[test]
fn copy_replaces_old_decode_retries_busy_and_preserves_newer_clipboard() {
    let root = std::env::temp_dir().join(format!(
        "mc-copy-{}-{}",
        std::process::id(),
        chrono::Utc::now().timestamp_micros()
    ));
    let path = root.join("slide.png");
    crate::storage::encode_png_atomic(
        &path,
        &crate::RawImageFrame {
            width: 3,
            height: 2,
            format: crate::PixelFormat::Rgba8,
            data: vec![255; 24],
        },
    )
    .unwrap();
    let mut copy = ClipboardCopy::new(egui::Context::default()).unwrap();
    copy.start(root.join("missing.png"));
    copy.start(path);
    let deadline = Instant::now() + Duration::from_secs(3);
    let mut expected = None;
    while copy
        .poll(|_, seq| {
            expected = Some(seq);
            Ok(ClipboardResult::Busy)
        })
        .unwrap()
        .is_none()
    {
        assert!(Instant::now() < deadline);
        std::thread::sleep(Duration::from_millis(1));
    }
    assert!(matches!(
        copy.poll(|_, seq| {
            assert_eq!(Some(seq), expected);
            Ok(ClipboardResult::Changed)
        })
        .unwrap(),
        Some(ClipboardResult::Changed)
    ));
    assert!(copy.poll(|_, _| unreachable!()).unwrap().is_none());
    std::fs::remove_dir_all(root).unwrap();
}
