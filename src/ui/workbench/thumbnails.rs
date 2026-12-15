//! The render thread only requests visible pages and uploads completed images.
//! Each job has a private reply channel. Invalidating a page disconnects that
//! channel, including when a replacement uses exactly the same slide ID.
use super::*;
use crossbeam_channel::{TryRecvError, bounded};
use std::collections::hash_map::Entry as Slot;
use std::sync::Mutex;

const UPLOADS_PER_FRAME: usize = 4;
const MAX_WAITING: usize = 16;
type Key = (String, u64);

struct Job {
    key: Key,
    thumb: PathBuf,
    original: PathBuf,
    reply: Sender<Option<ColorImage>>,
}

#[derive(Default)]
struct Work {
    jobs: VecDeque<Job>,
    budget: usize,
    reset: bool,
}

enum State {
    Loading(Receiver<Option<ColorImage>>),
    Ready(TextureHandle),
    Failed,
}

struct Entry {
    seen: u64,
    state: State,
}

pub(super) struct BoundedThumbTextures {
    entries: HashMap<Key, Entry>,
    work: Arc<Mutex<Work>>,
    wake: Sender<()>,
    frame: u64,
    uploads: usize,
}

impl BoundedThumbTextures {
    pub(super) fn new(ctx: egui::Context, budget: usize) -> Result<Self> {
        let (wake, events) = bounded(1);
        let work = Arc::new(Mutex::new(Work {
            budget,
            ..Default::default()
        }));
        let inbox = work.clone();
        std::thread::Builder::new()
            .name("mc-thumbnails".into())
            .spawn(move || {
                let mut cache = ThumbnailCache::new(budget);
                for () in events {
                    loop {
                        // Never hold the queue lock during file, image or cache operations.
                        let (job, budget, reset) = {
                            let mut q = inbox.lock().unwrap_or_else(|e| e.into_inner());
                            (q.jobs.pop_front(), q.budget, std::mem::take(&mut q.reset))
                        };
                        if reset {
                            cache.clear();
                        }
                        cache.set_max_bytes(budget);
                        let Some(job) = job else { break };
                        let image = cache
                            .load_for_display(job.key.1, &job.thumb, &job.original)
                            .map(|frame| {
                                ColorImage::from_rgba_unmultiplied(
                                    [frame.width as usize, frame.height as usize],
                                    &frame.data,
                                )
                            })
                            .map_err(|err| tracing::warn!(error = %err, "Cannot load thumbnail"))
                            .ok();
                        if job.reply.try_send(image).is_ok() {
                            ctx.request_repaint();
                        }
                    }
                }
            })?;
        Ok(Self {
            entries: HashMap::new(),
            work,
            wake,
            frame: 0,
            uploads: 0,
        })
    }

    pub(super) fn set_max_bytes(&self, bytes: usize) {
        self.work.lock().unwrap_or_else(|e| e.into_inner()).budget = bytes;
        let _ = self.wake.try_send(());
    }

    pub(super) fn clear(&mut self) {
        self.entries.clear();
        let mut q = self.work.lock().unwrap_or_else(|e| e.into_inner());
        q.jobs.clear();
        q.reset = true;
        let _ = self.wake.try_send(());
    }

    pub(super) fn invalidate_session(&mut self, session: &str) {
        self.invalidate(session, None);
    }

    pub(super) fn invalidate(&mut self, session: &str, ids: Option<&HashSet<u64>>) {
        let keep = |(sid, id): &Key| sid != session || ids.is_some_and(|ids| !ids.contains(id));
        self.entries.retain(|key, _| keep(key));
        let mut q = self.work.lock().unwrap_or_else(|e| e.into_inner());
        q.jobs.retain(|job| keep(&job.key));
        q.reset = true;
        let _ = self.wake.try_send(());
    }

    pub(super) fn get_or_request(
        &mut self,
        ctx: &egui::Context,
        session: &str,
        dir: &Path,
        slide: &SlideRecord,
    ) -> Option<&TextureHandle> {
        let key = (session.to_owned(), slide.slide_id);
        let entry = match self.entries.entry(key) {
            Slot::Occupied(entry) => entry.into_mut(),
            Slot::Vacant(slot) => {
                let mut q = self.work.lock().unwrap_or_else(|e| e.into_inner());
                if q.jobs.len() >= MAX_WAITING {
                    // A jump may have filled the queue with the old viewport.
                    // finish_frame prunes it, then retry even if nothing finishes.
                    drop(q);
                    ctx.request_repaint_after(Duration::from_millis(16));
                    return None;
                }
                let (reply, rx) = bounded(1);
                q.jobs.push_back(Job {
                    key: slot.key().clone(),
                    thumb: dir.join("thumbnails").join(&slide.thumbnail_filename),
                    original: dir.join("slides").join(&slide.filename),
                    reply,
                });
                slot.insert(Entry {
                    seen: self.frame,
                    state: State::Loading(rx),
                })
            }
        };
        entry.seen = self.frame;
        if let State::Loading(rx) = &entry.state {
            if self.uploads >= UPLOADS_PER_FRAME {
                if !rx.is_empty() {
                    ctx.request_repaint();
                }
                return None;
            }
            let limit = ctx.input(|i| i.max_texture_side);
            entry.state = match rx.try_recv() {
                Ok(Some(img)) if img.size.iter().all(|&s| s <= limit) => {
                    self.uploads += 1;
                    State::Ready(ctx.load_texture(
                        format!("mc_thumb_{session}_{}", slide.slide_id),
                        img,
                        TextureOptions::LINEAR,
                    ))
                }
                Err(TryRecvError::Empty) => return None,
                _ => State::Failed,
            };
        }
        match &entry.state {
            State::Ready(texture) => Some(texture),
            _ => None,
        }
    }

    pub(super) fn finish_frame(&mut self) {
        self.entries.retain(|_, entry| {
            entry.seen == self.frame || !matches!(entry.state, State::Loading(_))
        });
        // On very large desktops the visible set alone can exceed the normal
        // budget. Never evict a visible texture and load it again every frame.
        if self.entries.len() > MAX_THUMB_TEXTURES {
            let mut old: Vec<_> = self
                .entries
                .iter()
                .filter(|(_, e)| e.seen != self.frame)
                .map(|(key, e)| (e.seen, key.clone()))
                .collect();
            old.sort_unstable_by_key(|(seen, _)| *seen);
            for (_, key) in old
                .into_iter()
                .take(self.entries.len() - MAX_THUMB_TEXTURES)
            {
                self.entries.remove(&key);
            }
        }
        let mut q = self.work.lock().unwrap_or_else(|e| e.into_inner());
        q.jobs.retain(|job| {
            self.entries
                .get(&job.key)
                .is_some_and(|entry| entry.seen == self.frame)
        });
        if !q.jobs.is_empty() {
            let _ = self.wake.try_send(());
        }
        self.frame = self.frame.wrapping_add(1);
        self.uploads = 0;
    }
}

impl Drop for BoundedThumbTextures {
    fn drop(&mut self) {
        self.work
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .jobs
            .clear();
    }
}

#[test]
fn viewport_jump_cancels_obsolete_requests_and_limits_uploads() {
    let (wake, _rx) = bounded(1);
    let mut thumbs = BoundedThumbTextures {
        entries: HashMap::new(),
        work: Arc::default(),
        wake,
        frame: 0,
        uploads: 0,
    };
    let ctx = egui::Context::default();
    let request = |thumbs: &mut BoundedThumbTextures, id| {
        thumbs
            .get_or_request(
                &ctx,
                "meeting",
                Path::new("."),
                &SlideRecord {
                    slide_id: id,
                    ..Default::default()
                },
            )
            .is_some()
    };
    for id in 0..100 {
        assert!(!request(&mut thumbs, id));
    }
    thumbs.finish_frame();
    let stale = {
        let mut q = thumbs.work.lock().unwrap();
        assert_eq!(q.jobs.len(), MAX_WAITING);
        q.jobs.pop_front().unwrap()
    };
    assert!(!request(&mut thumbs, 200));
    thumbs.finish_frame();
    assert!(stale.reply.send(None).is_err());
    assert_eq!(thumbs.entries.len(), 1);
    assert_eq!(thumbs.work.lock().unwrap().jobs.len(), 1);
    for id in 200..208 {
        assert!(!request(&mut thumbs, id));
    }
    for job in thumbs.work.lock().unwrap().jobs.drain(..) {
        job.reply
            .send(Some(ColorImage::filled([1, 1], Color32::WHITE)))
            .unwrap();
    }
    assert_eq!(
        (200..208).filter(|&id| request(&mut thumbs, id)).count(),
        UPLOADS_PER_FRAME
    );
    thumbs.finish_frame();
    assert!((200..208).all(|id| request(&mut thumbs, id)));
    thumbs.invalidate_session("meeting");
    assert!(thumbs.entries.is_empty());
}
