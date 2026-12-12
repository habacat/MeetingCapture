use super::*;

pub(super) struct BoundedThumbTextures {
    textures: HashMap<(String, u64), TextureHandle>,
    lru: VecDeque<(String, u64)>,
    failed: HashSet<(String, u64)>,
}

impl BoundedThumbTextures {
    pub(super) fn new() -> Self {
        Self {
            textures: HashMap::with_capacity(MAX_THUMB_TEXTURES),
            lru: VecDeque::with_capacity(MAX_THUMB_TEXTURES),
            failed: HashSet::new(),
        }
    }

    pub(super) fn invalidate_for_session(&mut self, session_id: &str, slide_id: u64) {
        let key = (session_id.to_string(), slide_id);
        self.textures.remove(&key);
        self.lru.retain(|k| k != &key);
        self.failed.remove(&key);
    }

    pub(super) fn invalidate_session(&mut self, session_id: &str) {
        self.textures.retain(|(sid, _), _| sid != session_id);
        self.lru.retain(|(sid, _)| sid != session_id);
        self.failed.retain(|(sid, _)| sid != session_id);
    }

    pub(super) fn get_or_load_for_session(
        &mut self,
        ctx: &egui::Context,
        session_id: &str,
        slide_id: u64,
        thumb_path: &Path,
        slide_path: &Path,
        byte_cache: &mut ThumbnailCache,
    ) -> Option<&TextureHandle> {
        let key = (session_id.to_string(), slide_id);
        if self.textures.contains_key(&key) {
            self.lru.retain(|k| k != &key);
            self.lru.push_back(key.clone());
            return self.textures.get(&key);
        }
        if self.failed.contains(&key) {
            return None;
        }

        let Ok(frame) =
            byte_cache.get_or_load_for_session(session_id, slide_id, thumb_path, slide_path)
        else {
            self.failed.insert(key);
            return None;
        };

        let limit = ctx.input(|input| input.max_texture_side);
        if frame.width.max(frame.height) as usize > limit {
            // A replaced thumbnail can be bigger than the original. Never pass
            // an unsupported texture size to egui.
            self.failed.insert(key);
            return None;
        }
        let rgba = match frame.format {
            PixelFormat::Rgba8 => std::borrow::Cow::Borrowed(frame.data.as_slice()),
            PixelFormat::Bgra8 => {
                let mut out = vec![0u8; frame.data.len()];
                for (src, dst) in frame
                    .data
                    .as_chunks::<4>()
                    .0
                    .iter()
                    .zip(out.as_chunks_mut::<4>().0.iter_mut())
                {
                    dst[0] = src[2];
                    dst[1] = src[1];
                    dst[2] = src[0];
                    dst[3] = src[3];
                }
                std::borrow::Cow::Owned(out)
            }
        };

        let color_img = ColorImage::from_rgba_unmultiplied(
            [frame.width as usize, frame.height as usize],
            &rgba,
        );
        let handle = ctx.load_texture(
            format!("mc_thumb_{session_id}_{slide_id}"),
            color_img,
            TextureOptions::LINEAR,
        );

        while self.lru.len() >= MAX_THUMB_TEXTURES {
            if let Some(oldest) = self.lru.pop_front() {
                self.textures.remove(&oldest);
            }
        }
        self.lru.push_back(key.clone());
        self.textures.insert(key.clone(), handle);
        self.textures.get(&key)
    }
}
