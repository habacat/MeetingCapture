use crate::config::types::{MeetingCaptureError, RawImageFrame, Result};
use crate::storage::atomic::{
    DEFAULT_THUMBNAIL_MAX_SIDE, decode_png_to_rgba, generate_thumbnail_png_atomic, make_thumbnail,
};
use std::collections::{BTreeMap, HashMap};
use std::path::Path;
use std::sync::Arc;
use std::time::SystemTime;

pub const DEFAULT_THUMBNAIL_CACHE_BYTES: usize = 64 * 1024 * 1024;

#[derive(Debug, Clone, PartialEq, Eq, Hash)]
struct CacheKey {
    scope: String,
    slide_id: u64,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
struct FileFingerprint {
    mtime: SystemTime,
    len: u64,
}

#[derive(Debug, Clone)]
struct CacheEntry {
    frame: Arc<RawImageFrame>,
    byte_size: usize,
    seq: u64,
    slide_fp: Option<FileFingerprint>,
    thumb_fp: Option<FileFingerprint>,
}

/// Strict byte-budgeted LRU cache for slide thumbnails (`RawImageFrame` in memory),
/// scoped per session/path so per-session `slide_id` sequences (`1, 2, 3, ...`) never collide.
#[derive(Debug)]
pub struct ThumbnailCache {
    max_bytes: usize,
    total_bytes: usize,
    max_side: u32,
    next_seq: u64,
    entries: HashMap<CacheKey, CacheEntry>,
    lru_order: BTreeMap<u64, CacheKey>,
}

impl Default for ThumbnailCache {
    fn default() -> Self {
        Self::new(DEFAULT_THUMBNAIL_CACHE_BYTES)
    }
}

impl ThumbnailCache {
    pub fn new(max_bytes: usize) -> Self {
        Self {
            max_bytes,
            total_bytes: 0,
            max_side: DEFAULT_THUMBNAIL_MAX_SIDE,
            next_seq: 1,
            entries: HashMap::new(),
            lru_order: BTreeMap::new(),
        }
    }

    pub fn with_max_side(mut self, max_side: u32) -> Self {
        self.max_side = max_side.max(1);
        self
    }

    pub fn max_bytes(&self) -> usize {
        self.max_bytes
    }

    pub fn total_bytes(&self) -> usize {
        self.total_bytes
    }

    pub fn len(&self) -> usize {
        self.entries.len()
    }

    pub fn is_empty(&self) -> bool {
        self.entries.is_empty()
    }

    pub fn contains(&self, slide_id: u64) -> bool {
        self.entries.keys().any(|k| k.slide_id == slide_id)
    }

    pub fn contains_scoped(&self, scope: &str, slide_id: u64) -> bool {
        let norm = normalize_scope(scope);
        if norm.is_empty() {
            return self.entries.contains_key(&CacheKey {
                scope: String::new(),
                slide_id,
            });
        }
        self.entries
            .keys()
            .any(|k| k.slide_id == slide_id && scope_matches(&k.scope, &norm))
    }

    /// Updates `max_bytes` and immediately evicts oldest entries until `total_bytes <= max_bytes`.
    pub fn set_max_bytes(&mut self, max_bytes: usize) {
        self.max_bytes = max_bytes;
        self.evict_to_budget(0);
    }

    /// Returns a cached thumbnail for `slide_id` if present (preferring the unscoped key, or
    /// the most recently used scoped entry matching `slide_id`), updating its LRU recency.
    pub fn get(&mut self, slide_id: u64) -> Option<Arc<RawImageFrame>> {
        let direct = CacheKey {
            scope: String::new(),
            slide_id,
        };
        let target_key = if self.entries.contains_key(&direct) {
            Some(direct)
        } else {
            self.entries
                .iter()
                .filter(|(k, _)| k.slide_id == slide_id)
                .max_by_key(|(_, e)| e.seq)
                .map(|(k, _)| k.clone())
        }?;
        self.get_by_key(&target_key, None)
    }

    pub fn get_scoped(&mut self, scope: &str, slide_id: u64) -> Option<Arc<RawImageFrame>> {
        let norm = normalize_scope(scope);
        let direct = CacheKey {
            scope: norm.clone(),
            slide_id,
        };
        let target_key = if self.entries.contains_key(&direct) {
            Some(direct)
        } else if norm.is_empty() {
            None
        } else {
            self.entries
                .iter()
                .filter(|(k, _)| k.slide_id == slide_id && scope_matches(&k.scope, &norm))
                .max_by_key(|(_, e)| e.seq)
                .map(|(k, _)| k.clone())
        }?;
        self.get_by_key(&target_key, None)
    }

    fn get_by_key(
        &mut self,
        key: &CacheKey,
        expected_fps: Option<(Option<FileFingerprint>, Option<FileFingerprint>)>,
    ) -> Option<Arc<RawImageFrame>> {
        if let Some((exp_slide, exp_thumb)) = expected_fps
            && let Some(existing) = self.entries.get(key)
            && (existing.slide_fp != exp_slide || existing.thumb_fp != exp_thumb)
        {
            self.invalidate_key(key);
            return None;
        }
        if !self.entries.contains_key(key) {
            return None;
        }
        let seq = self.bump_seq();
        if let Some(entry) = self.entries.get_mut(key) {
            self.lru_order.remove(&entry.seq);
            entry.seq = seq;
            self.lru_order.insert(seq, key.clone());
            Some(Arc::clone(&entry.frame))
        } else {
            None
        }
    }

    /// Loads the thumbnail from cache (automatically scoped by `thumb_path` so cross-session
    /// `slide_id`s never collide), from `thumb_path` on disk, or lazily regenerates it from
    /// `slide_path` if `thumb_path` is missing, stale, or undecodable.
    pub fn get_or_load(
        &mut self,
        slide_id: u64,
        thumb_path: &Path,
        slide_path: &Path,
    ) -> Result<Arc<RawImageFrame>> {
        let scope = scope_from_paths(thumb_path, slide_path);
        self.get_or_load_with_scope(&scope, slide_id, thumb_path, slide_path, true)
    }

    /// Explicitly session-scoped variant of `get_or_load`.
    pub fn get_or_load_for_session(
        &mut self,
        session_id: &str,
        slide_id: u64,
        thumb_path: &Path,
        slide_path: &Path,
    ) -> Result<Arc<RawImageFrame>> {
        let scope = if session_id.trim().is_empty() {
            scope_from_paths(thumb_path, slide_path)
        } else {
            normalize_scope(session_id)
        };
        self.get_or_load_with_scope(&scope, slide_id, thumb_path, slide_path, true)
    }

    /// A gallery reader may race a deletion. Never recreate directories or PNGs
    /// from an obsolete request. Writer/recovery paths still repair disk files.
    pub(crate) fn load_for_display(
        &mut self,
        slide_id: u64,
        thumb_path: &Path,
        slide_path: &Path,
    ) -> Result<Arc<RawImageFrame>> {
        let scope = scope_from_paths(thumb_path, slide_path);
        self.get_or_load_with_scope(&scope, slide_id, thumb_path, slide_path, false)
    }

    fn get_or_load_with_scope(
        &mut self,
        scope: &str,
        slide_id: u64,
        thumb_path: &Path,
        slide_path: &Path,
        repair_disk: bool,
    ) -> Result<Arc<RawImageFrame>> {
        let key = CacheKey {
            scope: scope.to_string(),
            slide_id,
        };
        let slide_fp = file_fingerprint(slide_path);
        let thumb_fp = file_fingerprint(thumb_path);

        if let Some(cached) = self.get_by_key(&key, Some((slide_fp, thumb_fp))) {
            return Ok(cached);
        }

        let thumb_is_stale = match (slide_fp, thumb_fp) {
            (Some(s_fp), Some(t_fp)) => s_fp.mtime > t_fp.mtime,
            _ => false,
        };

        let load_original = || {
            let original = decode_png_to_rgba(slide_path)?;
            if repair_disk {
                generate_thumbnail_png_atomic(&original, thumb_path, self.max_side)
            } else {
                make_thumbnail(&original, self.max_side)
            }
        };
        let loaded = if thumb_fp.is_some() && !thumb_is_stale {
            match decode_png_to_rgba(thumb_path) {
                Ok(frame) if !repair_disk && frame.width.max(frame.height) > self.max_side => {
                    make_thumbnail(&frame, self.max_side)?
                }
                Ok(frame) => frame,
                Err(_) if slide_fp.is_some() => load_original()?,
                Err(err) => return Err(err),
            }
        } else if slide_fp.is_some() {
            load_original()?
        } else {
            return Err(MeetingCaptureError::Io(std::io::Error::new(
                std::io::ErrorKind::NotFound,
                format!(
                    "Neither thumbnail ({}) nor slide ({}) exists",
                    thumb_path.display(),
                    slide_path.display()
                ),
            )));
        };

        // Keep the source fingerprint from before decoding. A replacement during
        // decode must miss on the next lookup, even if the old pixels were valid.
        let final_thumb_fp = if repair_disk {
            file_fingerprint(thumb_path)
        } else {
            thumb_fp
        };
        Ok(self.insert_arc(key, Arc::new(loaded), slide_fp, final_thumb_fp))
    }

    /// Inserts an unscoped thumbnail into the LRU cache, evicting oldest entries to stay within `max_bytes`.
    pub fn insert(&mut self, slide_id: u64, frame: RawImageFrame) -> Arc<RawImageFrame> {
        let key = CacheKey {
            scope: String::new(),
            slide_id,
        };
        self.insert_arc(key, Arc::new(frame), None, None)
    }

    fn insert_arc(
        &mut self,
        key: CacheKey,
        frame: Arc<RawImageFrame>,
        slide_fp: Option<FileFingerprint>,
        thumb_fp: Option<FileFingerprint>,
    ) -> Arc<RawImageFrame> {
        self.invalidate_key(&key);

        let entry_bytes = frame.data.len();
        if self.max_bytes == 0
            || entry_bytes == 0
            || !frame.is_valid()
            || entry_bytes > self.max_bytes
        {
            return frame;
        }

        self.evict_to_budget(entry_bytes);

        let seq = self.bump_seq();
        self.total_bytes += entry_bytes;
        self.lru_order.insert(seq, key.clone());
        self.entries.insert(
            key,
            CacheEntry {
                frame: Arc::clone(&frame),
                byte_size: entry_bytes,
                seq,
                slide_fp,
                thumb_fp,
            },
        );
        frame
    }

    pub fn invalidate(&mut self, slide_id: u64) {
        let matching: Vec<CacheKey> = self
            .entries
            .keys()
            .filter(|k| k.slide_id == slide_id)
            .cloned()
            .collect();
        for key in matching {
            self.invalidate_key(&key);
        }
    }

    pub fn invalidate_for_session(&mut self, session_id: &str, slide_id: u64) {
        let norm = normalize_scope(session_id);
        if norm.is_empty() {
            return;
        }
        let matching: Vec<CacheKey> = self
            .entries
            .keys()
            .filter(|k| k.slide_id == slide_id && scope_matches(&k.scope, &norm))
            .cloned()
            .collect();
        for key in matching {
            self.invalidate_key(&key);
        }
    }

    pub fn invalidate_session(&mut self, session_id: &str) {
        let norm = normalize_scope(session_id);
        if norm.is_empty() {
            return;
        }
        let matching: Vec<CacheKey> = self
            .entries
            .keys()
            .filter(|k| scope_matches(&k.scope, &norm))
            .cloned()
            .collect();
        for key in matching {
            self.invalidate_key(&key);
        }
    }

    fn invalidate_key(&mut self, key: &CacheKey) {
        if let Some(removed) = self.entries.remove(key) {
            self.lru_order.remove(&removed.seq);
            self.total_bytes = self.total_bytes.saturating_sub(removed.byte_size);
        }
    }

    pub fn clear(&mut self) {
        self.entries.clear();
        self.lru_order.clear();
        self.total_bytes = 0;
    }

    fn bump_seq(&mut self) -> u64 {
        let seq = self.next_seq;
        self.next_seq = self.next_seq.saturating_add(1);
        seq
    }

    fn evict_to_budget(&mut self, incoming_bytes: usize) {
        while self.total_bytes.saturating_add(incoming_bytes) > self.max_bytes {
            let Some((&oldest_seq, oldest_key)) = self.lru_order.iter().next() else {
                break;
            };
            let oldest_key = oldest_key.clone();
            self.lru_order.remove(&oldest_seq);
            if let Some(removed) = self.entries.remove(&oldest_key) {
                self.total_bytes = self.total_bytes.saturating_sub(removed.byte_size);
            }
        }
    }
}

fn file_fingerprint(path: &Path) -> Option<FileFingerprint> {
    let meta = std::fs::metadata(path).ok()?;
    let mtime = meta.modified().ok()?;
    Some(FileFingerprint {
        mtime,
        len: meta.len(),
    })
}

fn normalize_scope(raw: &str) -> String {
    raw.trim()
        .replace('\\', "/")
        .trim_end_matches('/')
        .to_ascii_lowercase()
}

fn scope_matches(entry_scope: &str, target_norm: &str) -> bool {
    if entry_scope == target_norm {
        return true;
    }
    entry_scope
        .strip_suffix(target_norm)
        .is_some_and(|prefix| prefix.ends_with('/'))
}

fn non_empty_parent(p: &Path) -> Option<&Path> {
    p.parent().filter(|parent| !parent.as_os_str().is_empty())
}

fn scope_from_paths(thumb_path: &Path, slide_path: &Path) -> String {
    let resolved_dir = if let Some(parent) = non_empty_parent(thumb_path) {
        // Strip the `thumbnails/` subfolder when present so session-scoped invalidation matches
        // the session directory, without stripping an extra parent for flat per-session layouts.
        let is_thumbs_subdir = parent
            .file_name()
            .and_then(|n| n.to_str())
            .is_some_and(|n| n.eq_ignore_ascii_case("thumbnails"));
        if is_thumbs_subdir {
            non_empty_parent(parent).unwrap_or(parent)
        } else {
            parent
        }
    } else if let Some(slide_parent) = non_empty_parent(slide_path) {
        let is_slides_subdir = slide_parent
            .file_name()
            .and_then(|n| n.to_str())
            .is_some_and(|n| n.eq_ignore_ascii_case("slides"));
        if is_slides_subdir {
            non_empty_parent(slide_parent).unwrap_or(slide_parent)
        } else {
            slide_parent
        }
    } else {
        thumb_path
    };

    normalize_scope(&resolved_dir.to_string_lossy())
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn readonly_fallback_neither_recreates_folders_nor_keeps_oversized_thumbnails() {
        let dir = std::env::temp_dir().join(format!(
            "mc-display-{}-{}",
            std::process::id(),
            chrono::Utc::now().timestamp_micros()
        ));
        let original = dir.join("slides/page.png");
        let thumb = dir.join("thumbnails/thumb.png");
        let frame = RawImageFrame {
            width: 640,
            height: 320,
            format: crate::PixelFormat::Bgra8,
            data: [4, 18, 237, 255].repeat(640 * 320),
        };
        crate::storage::encode_png_atomic(&original, &frame).unwrap();
        let mut cache = ThumbnailCache::default();
        let loaded = cache.load_for_display(1, &thumb, &original).unwrap();
        assert_eq!((loaded.width, loaded.height), (320, 160));
        assert_eq!(&loaded.data[..4], &[237, 18, 4, 255]);
        assert!(!thumb.parent().unwrap().exists());
        crate::storage::encode_png_atomic(&thumb, &frame).unwrap();
        let small = cache.load_for_display(1, &thumb, &original).unwrap();
        assert_eq!((small.width, small.height), (320, 160));
        assert_eq!(
            crate::storage::validate_png_file(&thumb).unwrap(),
            (640, 320)
        );
        std::fs::remove_dir_all(dir).unwrap();
    }
}
