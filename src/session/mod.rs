#![forbid(unsafe_code)]

mod catalog;
mod removal;
pub(crate) use catalog::SessionDirectories;

use crate::config::types::{
    AppKind, CaptureReason, ImageQuality, ImageResolution, MeetingCaptureError, NormalizedRoi,
    RawImageFrame, ReappearanceEvent, Result, RoiSource, SessionLifecycleStatus, SessionSummary,
    SlideRecord,
};
use crate::storage::{
    DEFAULT_THUMBNAIL_MAX_SIDE, decode_png_to_rgba, encode_png_atomic_with_quality,
    generate_thumbnail_png_atomic, is_reserved_windows_name, read_bytes_with_retry,
    resize_frame_to_resolution, sanitize_filename_component, write_json_atomic,
};
use chrono::Utc;
use serde::{Deserialize, Serialize};
use std::collections::{HashMap, HashSet};
use std::path::{Path, PathBuf};

pub const SESSION_SCHEMA_VERSION: u32 = 1;
const SESSION_MANIFEST_FILE: &str = "session.json";
const SESSIONS_SUBDIR: &str = "sessions";
const SLIDES_SUBDIR: &str = "slides";
const THUMBNAILS_SUBDIR: &str = "thumbnails";

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct SessionManifest {
    pub schema_version: u32,
    pub session_id: String,
    pub dir_name: String,
    pub meeting_name: String,
    pub app_kind: AppKind,
    pub start_time_utc: String,
    pub end_time_utc: Option<String>,
    pub status: SessionLifecycleStatus,
    pub roi: NormalizedRoi,
    pub next_slide_index: u32,
    pub slides: Vec<SlideRecord>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub audio: Option<AudioTrack>,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct AudioTrack {
    pub source: crate::AudioMode,
    pub duration_ms: u64,
}

impl Default for SessionManifest {
    fn default() -> Self {
        Self {
            schema_version: SESSION_SCHEMA_VERSION,
            session_id: String::new(),
            dir_name: String::new(),
            meeting_name: String::new(),
            app_kind: AppKind::Unknown,
            start_time_utc: String::new(),
            end_time_utc: None,
            status: SessionLifecycleStatus::Completed,
            roi: NormalizedRoi::full(),
            next_slide_index: 1,
            slides: Vec::new(),
            audio: None,
        }
    }
}

impl SessionManifest {
    pub fn to_summary(&self) -> SessionSummary {
        SessionSummary {
            session_id: self.session_id.clone(),
            dir_name: self.dir_name.clone(),
            meeting_name: self.meeting_name.clone(),
            app_kind: self.app_kind.clone(),
            start_time_utc: self.start_time_utc.clone(),
            end_time_utc: self.end_time_utc.clone(),
            status: self.status,
            slide_count: self.slides.len(),
            audio_duration_ms: self.audio.as_ref().map_or(0, |a| a.duration_ms),
        }
    }
}

#[derive(Debug, Clone)]
pub struct ActiveSession {
    pub manifest: SessionManifest,
    pub session_dir: PathBuf,
    pub slides_dir: PathBuf,
    pub thumbnails_dir: PathBuf,
    pub manifest_path: PathBuf,
}

impl ActiveSession {
    pub fn session_id(&self) -> &str {
        &self.manifest.session_id
    }

    pub fn slide_path(&self, slide: &SlideRecord) -> PathBuf {
        self.slides_dir.join(&slide.filename)
    }

    pub fn thumbnail_path(&self, slide: &SlideRecord) -> PathBuf {
        self.thumbnails_dir.join(&slide.thumbnail_filename)
    }
}

/// Mirrors only durable slides. Rebuilt on bulk deletion and reset at session boundaries.
#[derive(Debug, Default)]
struct ActiveIndex {
    positions: HashMap<u64, usize>,
    originals: HashSet<String>,
    thumbnails: HashSet<String>,
}

impl ActiveIndex {
    fn record(&mut self, pos: usize, slide: &SlideRecord) {
        self.positions.insert(slide.slide_id, pos);
        self.originals.insert(slide.filename.to_ascii_lowercase());
        self.thumbnails
            .insert(slide.thumbnail_filename.to_ascii_lowercase());
    }

    fn from_slides(slides: &[SlideRecord]) -> Self {
        let mut index = Self::default();
        for (pos, slide) in slides.iter().enumerate() {
            index.record(pos, slide);
        }
        index
    }
}

#[derive(Debug)]
pub struct SessionManager {
    data_dir: PathBuf,
    active_session: Option<ActiveSession>,
    active_index: ActiveIndex,
    catalog: catalog::SummaryCache,
    thumbnail_max_side: u32,
}

impl SessionManager {
    pub fn new(data_dir: impl Into<PathBuf>) -> Self {
        Self {
            data_dir: data_dir.into(),
            active_session: None,
            active_index: ActiveIndex::default(),
            catalog: catalog::SummaryCache::default(),
            thumbnail_max_side: DEFAULT_THUMBNAIL_MAX_SIDE,
        }
    }

    pub fn with_thumbnail_max_side(mut self, max_side: u32) -> Self {
        self.thumbnail_max_side = max_side.max(1);
        self
    }

    pub fn data_dir(&self) -> &Path {
        &self.data_dir
    }

    pub fn sessions_dir(&self) -> PathBuf {
        self.data_dir.join(SESSIONS_SUBDIR)
    }

    pub fn active_session(&self) -> Option<&ActiveSession> {
        self.active_session.as_ref()
    }

    pub fn active_session_id(&self) -> Option<&str> {
        self.active_session
            .as_ref()
            .map(|s| s.manifest.session_id.as_str())
    }

    pub fn create_session(
        &mut self,
        meeting_name: impl AsRef<str>,
        app_kind: AppKind,
        roi: NormalizedRoi,
    ) -> Result<ActiveSession> {
        self.create_session_with_audio(meeting_name, app_kind, roi, crate::AudioMode::Off)
    }

    pub(crate) fn create_session_with_audio(
        &mut self,
        meeting_name: impl AsRef<str>,
        app_kind: AppKind,
        roi: NormalizedRoi,
        audio: crate::AudioMode,
    ) -> Result<ActiveSession> {
        if let Some(existing) = &self.active_session {
            return Err(MeetingCaptureError::Session(format!(
                "Cannot create a new session while '{}' is still active",
                existing.manifest.session_id
            )));
        }
        let sessions_root = self.sessions_dir();
        std::fs::create_dir_all(&sessions_root)?;

        let now = Utc::now();
        let timestamp_prefix = now.format("%Y%m%d_%H%M%S").to_string();
        let sanitized_name = sanitize_filename_component(meeting_name.as_ref());
        let base_dir_name = format!("{timestamp_prefix}_{sanitized_name}");

        let (dir_name, session_dir) =
            allocate_and_create_unique_session_dir(&sessions_root, &base_dir_name)?;
        let slides_dir = session_dir.join(SLIDES_SUBDIR);
        let thumbnails_dir = session_dir.join(THUMBNAILS_SUBDIR);
        let manifest_path = session_dir.join(SESSION_MANIFEST_FILE);

        let init_res = (|| -> Result<SessionManifest> {
            std::fs::create_dir_all(&slides_dir)?;
            std::fs::create_dir_all(&thumbnails_dir)?;

            let manifest = SessionManifest {
                schema_version: SESSION_SCHEMA_VERSION,
                session_id: dir_name.clone(),
                dir_name,
                meeting_name: meeting_name.as_ref().to_string(),
                app_kind,
                start_time_utc: now.to_rfc3339(),
                end_time_utc: None,
                status: SessionLifecycleStatus::Active,
                roi: NormalizedRoi::new_clamped(roi.x, roi.y, roi.width, roi.height),
                next_slide_index: 1,
                slides: Vec::new(),
                // Register ownership before the recorder can create a WAV.
                audio: (audio != crate::AudioMode::Off).then_some(AudioTrack {
                    source: audio,
                    duration_ms: 0,
                }),
            };

            write_json_atomic(&manifest_path, &manifest)?;
            Ok(manifest)
        })();

        let manifest = match init_res {
            Ok(m) => m,
            Err(err) => {
                let _ = std::fs::remove_dir_all(&session_dir);
                return Err(err);
            }
        };

        let active = ActiveSession {
            manifest,
            session_dir,
            slides_dir,
            thumbnails_dir,
            manifest_path,
        };
        self.active_session = Some(active.clone());
        Ok(active)
    }

    pub fn append_slide(&mut self, slide_record: SlideRecord, frame: &RawImageFrame) -> Result<()> {
        self.append_slide_with_options(
            slide_record,
            frame,
            ImageResolution::Original,
            ImageQuality::Lossless,
        )
    }

    pub fn append_slide_with_options(
        &mut self,
        mut slide_record: SlideRecord,
        frame: &RawImageFrame,
        resolution: ImageResolution,
        quality: ImageQuality,
    ) -> Result<()> {
        let max_side = self.thumbnail_max_side;
        if !frame.is_valid() || frame.width == 0 || frame.height == 0 {
            return Err(MeetingCaptureError::InvalidArgument(
                "Invalid image frame passed to append_slide".into(),
            ));
        }

        let prepared_owned =
            if crate::storage::compute_scaled_dimensions(frame.width, frame.height, resolution)
                != (frame.width, frame.height)
            {
                Some(resize_frame_to_resolution(frame, resolution, quality)?)
            } else {
                None
            };
        let effective_frame = prepared_owned.as_ref().unwrap_or(frame);

        let active = self.active_session.as_mut().ok_or_else(|| {
            MeetingCaptureError::Session("Cannot append slide without an active session".into())
        })?;

        if self
            .active_index
            .positions
            .contains_key(&slide_record.slide_id)
        {
            return Err(MeetingCaptureError::Session(format!(
                "Duplicate slide_id {} in active session {}",
                slide_record.slide_id, active.manifest.session_id
            )));
        }

        let prev_next_slide_index = active.manifest.next_slide_index;
        if slide_record.index == 0 {
            slide_record.index = prev_next_slide_index.max(1);
        }

        let base_slide_name = normalize_child_png_name(
            &slide_record.filename,
            &format!("slide_{:04}.png", slide_record.index),
        );
        let base_thumb_name = normalize_child_png_name(
            &slide_record.thumbnail_filename,
            &format!("thumb_{:04}.png", slide_record.index),
        );
        slide_record.filename = disambiguate_unique_png_name(
            &base_slide_name,
            &self.active_index.originals,
            &active.slides_dir,
        )?;
        slide_record.thumbnail_filename = disambiguate_unique_png_name(
            &base_thumb_name,
            &self.active_index.thumbnails,
            &active.thumbnails_dir,
        )?;
        slide_record.width = effective_frame.width;
        slide_record.height = effective_frame.height;
        slide_record.roi_used = NormalizedRoi::new_clamped(
            slide_record.roi_used.x,
            slide_record.roi_used.y,
            slide_record.roi_used.width,
            slide_record.roi_used.height,
        );

        let slide_path = active.slides_dir.join(&slide_record.filename);
        let thumb_path = active.thumbnails_dir.join(&slide_record.thumbnail_filename);

        encode_png_atomic_with_quality(&slide_path, effective_frame, quality)?;
        if let Err(err) = generate_thumbnail_png_atomic(effective_frame, &thumb_path, max_side) {
            let _ = std::fs::remove_file(&slide_path);
            return Err(err);
        }

        active.manifest.next_slide_index =
            prev_next_slide_index.max(slide_record.index.saturating_add(1));
        active.manifest.slides.push(slide_record);
        if let Err(err) = write_json_atomic(&active.manifest_path, &active.manifest) {
            active.manifest.slides.pop();
            active.manifest.next_slide_index = prev_next_slide_index;
            let _ = std::fs::remove_file(&slide_path);
            let _ = std::fs::remove_file(&thumb_path);
            return Err(err);
        }

        let pos = active.manifest.slides.len() - 1;
        self.active_index.record(pos, &active.manifest.slides[pos]);
        Ok(())
    }

    pub fn record_reappearance(&mut self, slide_id: u64, event: ReappearanceEvent) -> Result<()> {
        let active = self.active_session.as_mut().ok_or_else(|| {
            MeetingCaptureError::Session(
                "Cannot record reappearance without an active session".into(),
            )
        })?;

        let slide_pos = self
            .active_index
            .positions
            .get(&slide_id)
            .copied()
            .ok_or_else(|| {
                MeetingCaptureError::Session(format!(
                    "Slide id {slide_id} not found in active session {}",
                    active.manifest.session_id
                ))
            })?;

        active.manifest.slides[slide_pos].reappearances.push(event);
        if let Err(err) = write_json_atomic(&active.manifest_path, &active.manifest) {
            active.manifest.slides[slide_pos].reappearances.pop();
            return Err(err);
        }

        Ok(())
    }

    pub fn delete_slides(&mut self, session_id: &str, slide_ids: &[u64]) -> Result<Vec<u64>> {
        if slide_ids.is_empty() {
            return Ok(Vec::new());
        }
        let session_dir = self.unique_session_dir(session_id)?;
        let manifest_path = session_dir.join(SESSION_MANIFEST_FILE);
        let mut manifest = read_manifest(&manifest_path, &session_dir)?;
        if manifest.session_id != session_id {
            return Err(MeetingCaptureError::Session(
                "Meeting changed before deletion".into(),
            ));
        }
        let slides_dir = session_dir.join(SLIDES_SUBDIR);
        let thumbs_dir = session_dir.join(THUMBNAILS_SUBDIR);
        let delete_set: HashSet<u64> = slide_ids.iter().copied().collect();

        let mut deleted_ids = Vec::new();
        let mut candidate_slide_files = Vec::new();
        let mut candidate_thumb_files = Vec::new();
        let mut retained = Vec::with_capacity(manifest.slides.len());
        let max_seen_idx = manifest.slides.iter().map(|s| s.index).max().unwrap_or(0);

        for slide in manifest.slides.drain(..) {
            if delete_set.contains(&slide.slide_id) {
                candidate_slide_files.push(slide.filename);
                candidate_thumb_files.push(slide.thumbnail_filename);
                deleted_ids.push(slide.slide_id);
            } else {
                retained.push(slide);
            }
        }
        let retained_slides_lower: HashSet<String> = retained
            .iter()
            .map(|s| s.filename.to_ascii_lowercase())
            .collect();
        let retained_thumbs_lower: HashSet<String> = retained
            .iter()
            .map(|s| s.thumbnail_filename.to_ascii_lowercase())
            .collect();
        let mut files_to_unlink = Vec::new();
        for fname in candidate_slide_files {
            if !retained_slides_lower.contains(&fname.to_ascii_lowercase()) {
                files_to_unlink.push(slides_dir.join(fname));
            }
        }
        for fname in candidate_thumb_files {
            if !retained_thumbs_lower.contains(&fname.to_ascii_lowercase()) {
                files_to_unlink.push(thumbs_dir.join(fname));
            }
        }
        manifest.slides = retained;
        manifest.next_slide_index = manifest
            .next_slide_index
            .max(max_seen_idx.saturating_add(1))
            .max(1);

        if !deleted_ids.is_empty() {
            self.check_session_location(&session_dir)?;
            removal::check_asset_dirs(&session_dir)?;
            removal::check_files(&files_to_unlink)?;
            // Commit updated manifest atomically BEFORE unlinking PNG files so a write error
            // or crash never leaves session.json referencing already-deleted images.
            write_json_atomic(&manifest_path, &manifest)?;
            let target_canon = std::fs::canonicalize(&session_dir).ok();
            if let Some(active) = self.active_session.as_mut() {
                let active_canon = std::fs::canonicalize(&active.session_dir).ok();
                let same_dir = match (&active_canon, &target_canon) {
                    (Some(a), Some(b)) => a == b,
                    _ => active.session_dir == session_dir,
                };
                if same_dir {
                    self.active_index = ActiveIndex::from_slides(&manifest.slides);
                    active.manifest = manifest;
                }
            }
            for file_path in &files_to_unlink {
                remove_file_best_effort_with_retry(file_path);
            }
        }

        Ok(deleted_ids)
    }

    pub fn complete_active_session(&mut self) -> Result<()> {
        self.complete_with_audio(None, |_| None)
    }

    /// Publish final markers and completion together. On error the old active
    /// manifest and recording timeline remain available for a retry.
    pub(crate) fn complete_with_audio(
        &mut self,
        track: Option<AudioTrack>,
        mut marker: impl FnMut(u64) -> Option<u64>,
    ) -> Result<()> {
        let Some(active) = self.active_session.as_ref() else {
            return Ok(());
        };
        let mut next = active.manifest.clone();
        next.audio = track.filter(|a| a.duration_ms > 0);
        for slide in &mut next.slides {
            slide.audio_offset_ms = next
                .audio
                .as_ref()
                .and_then(|a| marker(slide.captured_mono_ms).filter(|&ms| ms < a.duration_ms));
        }
        next.end_time_utc = Some(Utc::now().to_rfc3339());
        next.status = SessionLifecycleStatus::Completed;
        write_json_atomic(&active.manifest_path, &next)?;
        self.active_session = None;
        self.active_index = ActiveIndex::default();
        Ok(())
    }

    pub fn load_session(&self, session_id: &str) -> Result<SessionManifest> {
        self.load_session_with_dir(session_id)
            .map(|(_, manifest)| manifest)
    }

    pub(crate) fn load_session_with_dir(
        &self,
        session_id: &str,
    ) -> Result<(PathBuf, SessionManifest)> {
        if !is_safe_session_lookup_id(session_id) {
            return Err(MeetingCaptureError::Session(format!(
                "Invalid session identifier '{session_id}'"
            )));
        }
        let list = self.list_sessions()?;
        let dir = SessionDirectories::from_list(&list).unique(session_id)?;
        self.load_listed_session(session_id, dir)
    }

    /// A gallery selection already has the actual directory name, including
    /// after an external rename. Do not scan and parse unrelated meetings.
    pub(crate) fn load_listed_session(
        &self,
        id: &str,
        dir_name: &str,
    ) -> Result<(PathBuf, SessionManifest)> {
        if !is_safe_child_filename(dir_name) || !is_safe_session_lookup_id(id) {
            return Err(MeetingCaptureError::Session(
                "Invalid gallery selection".into(),
            ));
        }
        let dir = self.sessions_dir().join(dir_name);
        let manifest = read_manifest(&dir.join(SESSION_MANIFEST_FILE), &dir)?;
        if manifest.session_id != id {
            return Err(MeetingCaptureError::Session(
                "Meeting changed during selection".into(),
            ));
        }
        Ok((dir, manifest))
    }

    pub fn resolve_session_dir(&self, session_id: &str) -> Result<PathBuf> {
        self.load_session_with_dir(session_id).map(|(dir, _)| dir)
    }

    /// Permanently deletes an inactive historical session directory from `sessions/`.
    /// Refuses deleting the currently active recording session to prevent race conditions.
    pub fn delete_session(&mut self, session_id: &str) -> Result<()> {
        if self.active_session.as_ref().is_some_and(|a| {
            a.manifest.session_id.eq_ignore_ascii_case(session_id)
                || a.manifest.dir_name.eq_ignore_ascii_case(session_id)
        }) {
            return Err(MeetingCaptureError::Session(
                "Cannot delete an actively recording session; stop capture first".to_string(),
            ));
        }

        let session_dir = self.unique_session_dir(session_id)?;
        self.delete_resolved_session_dir(&session_dir, session_id, false)
    }

    fn check_session_location(&self, session_dir: &Path) -> Result<PathBuf> {
        let root_canon = std::fs::canonicalize(self.sessions_dir())?;
        let dir_canon = std::fs::canonicalize(session_dir)?;
        if dir_canon.parent() != Some(root_canon.as_path())
            || !std::fs::symlink_metadata(session_dir)?.is_dir()
        {
            return Err(MeetingCaptureError::Session(format!(
                "Refusing to delete path outside sessions root: {}",
                session_dir.display()
            )));
        }

        Ok(dir_canon)
    }

    fn delete_resolved_session_dir(
        &self,
        session_dir: &Path,
        expected_id: &str,
        require_empty: bool,
    ) -> Result<()> {
        let dir_canon = self.check_session_location(session_dir)?;
        if let Some(active) = &self.active_session
            && let Ok(active_canon) = std::fs::canonicalize(&active.session_dir)
            && active_canon == dir_canon
        {
            return Err(MeetingCaptureError::Session(
                "Cannot delete an actively recording session; stop capture first".to_string(),
            ));
        }

        // Re-read at commit time. A missing manifest is never proof of an empty session.
        let manifest = read_manifest(&dir_canon.join(SESSION_MANIFEST_FILE), &dir_canon)?;
        if manifest.session_id != expected_id {
            return Err(MeetingCaptureError::Session(
                "Meeting changed before deletion".into(),
            ));
        }
        if manifest.status == SessionLifecycleStatus::Active {
            return Err(MeetingCaptureError::Session(
                "Cannot delete an active session; stop capture or recover it first".into(),
            ));
        }
        if require_empty && (!manifest.slides.is_empty() || manifest.audio.is_some()) {
            return Err(MeetingCaptureError::Session(
                "Session is no longer empty".into(),
            ));
        }
        removal::remove_owned_session(&dir_canon, &manifest)
    }

    /// Only delete empty, inactive sessions after checking both metadata and directory contents.
    /// Returns the number of empty session directories removed.
    pub fn clean_empty_sessions(&mut self) -> Result<usize> {
        let active_dir_canon = self
            .active_session
            .as_ref()
            .and_then(|a| std::fs::canonicalize(&a.session_dir).ok());
        let root = self.sessions_dir();
        let summaries = self.list_sessions()?;
        let dirs = SessionDirectories::from_list(&summaries);
        let mut removed = 0usize;
        for summary in &summaries {
            if summary.slide_count != 0
                || summary.audio_duration_ms > 0
                || summary.status == SessionLifecycleStatus::Active
                || !dirs.is_unique(&summary.session_id)
            {
                continue;
            }
            if !is_safe_child_filename(&summary.dir_name) {
                continue;
            }
            let exact_dir = root.join(&summary.dir_name);
            if !exact_dir.is_dir() {
                continue;
            }
            if let (Some(active_canon), Ok(cand_canon)) =
                (&active_dir_canon, std::fs::canonicalize(&exact_dir))
                && *active_canon == cand_canon
            {
                continue;
            }
            if self
                .delete_resolved_session_dir(&exact_dir, &summary.session_id, true)
                .is_ok()
            {
                removed += 1;
            }
        }
        Ok(removed)
    }

    fn recover_single_unclean_session(
        &self,
        session_dir: &Path,
        manifest_path: &Path,
        mut manifest: SessionManifest,
    ) -> Result<SessionSummary> {
        self.check_session_location(session_dir)?;
        removal::check_asset_dirs(session_dir)?;
        let slides_dir = session_dir.join(SLIDES_SUBDIR);
        let thumbs_dir = session_dir.join(THUMBNAILS_SUBDIR);
        std::fs::create_dir_all(&slides_dir)?;
        std::fs::create_dir_all(&thumbs_dir)?;

        // 1. Only clean scratch files generated by this app.
        cleanup_tmp_files(session_dir)?;
        cleanup_tmp_files(&slides_dir)?;
        cleanup_tmp_files(&thumbs_dir)?;

        let orig_next_slide_index = manifest.next_slide_index.max(1);

        // 2. Validate existing slides/*.png decodability; drop missing/corrupt entries
        // (while aborting recovery on non-NotFound I/O locks so valid slides are never lost!)
        // and regenerate missing/corrupt thumbnails in-place without decoding twice.
        let mut valid_slides = Vec::with_capacity(manifest.slides.len());
        let mut known_slide_files_lower = HashSet::new();
        let mut used_thumb_files_lower = HashSet::new();
        let mut used_indices = HashSet::new();
        let mut max_slide_id: u64 = 0;
        let mut max_index: u32 = 0;

        for mut slide in manifest.slides.drain(..) {
            let slide_path = slides_dir.join(&slide.filename);
            match decode_png_to_rgba(&slide_path) {
                Ok(frame) => {
                    slide.width = frame.width;
                    slide.height = frame.height;
                    let thumb_path = thumbs_dir.join(&slide.thumbnail_filename);
                    if !thumb_path.is_file() || decode_png_to_rgba(&thumb_path).is_err() {
                        generate_thumbnail_png_atomic(
                            &frame,
                            &thumb_path,
                            self.thumbnail_max_side,
                        )?;
                    }
                    known_slide_files_lower.insert(slide.filename.to_ascii_lowercase());
                    used_thumb_files_lower.insert(slide.thumbnail_filename.to_ascii_lowercase());
                    used_indices.insert(slide.index);
                    max_slide_id = max_slide_id.max(slide.slide_id);
                    max_index = max_index.max(slide.index);
                    valid_slides.push(slide);
                }
                Err(MeetingCaptureError::Io(io_err))
                    if io_err.kind() != std::io::ErrorKind::NotFound =>
                {
                    // Transient lock/permission error: do not silently drop a valid slide or mark
                    // the session RecoveredUnclean; abort recovery so the next pass can retry.
                    return Err(MeetingCaptureError::Io(io_err));
                }
                Err(_) => {
                    // Missing or genuinely corrupt PNG: drop from manifest and remember its
                    // filename & thumbnail so Step 3 never re-imports or reuses a stale thumb.
                    known_slide_files_lower.insert(slide.filename.to_ascii_lowercase());
                    used_thumb_files_lower.insert(slide.thumbnail_filename.to_ascii_lowercase());
                    used_indices.insert(slide.index);
                    max_slide_id = max_slide_id.max(slide.slide_id);
                    max_index = max_index.max(slide.index);
                    tracing::warn!(
                        session_id = %manifest.session_id,
                        filename = %slide.filename,
                        "Dropping missing or corrupt slide during unclean session recovery"
                    );
                }
            }
        }

        // 3. Reconcile valid orphaned slide_*.png files written prior to crash.
        let mut orphan_names = Vec::new();
        for s_entry in std::fs::read_dir(&slides_dir)? {
            let s_entry = s_entry?;
            let s_path = s_entry.path();
            if !s_path.is_file() {
                continue;
            }
            let Some(fname) = s_path.file_name().and_then(|n| n.to_str()) else {
                continue;
            };
            if !is_safe_child_filename(fname) {
                continue;
            }
            let fname_lower = fname.to_ascii_lowercase();
            if fname_lower.starts_with("slide_")
                && fname_lower.ends_with(".png")
                && !known_slide_files_lower.contains(&fname_lower)
            {
                // A previously deleted image may remain after a lock/crash.
                // Leave untracked names and older slots alone on disk.
                if parse_slide_index(fname).is_none_or(|idx| idx < orig_next_slide_index) {
                    continue;
                }
                orphan_names.push(fname.to_string());
            }
        }
        orphan_names.sort_by(|a, b| {
            parse_slide_index(a)
                .unwrap_or(u32::MAX)
                .cmp(&parse_slide_index(b).unwrap_or(u32::MAX))
                .then_with(|| a.cmp(b))
        });

        for fname in orphan_names {
            let slide_path = slides_dir.join(&fname);
            let frame = match decode_png_to_rgba(&slide_path) {
                Ok(frame) => frame,
                Err(MeetingCaptureError::Io(io_err))
                    if io_err.kind() != std::io::ErrorKind::NotFound =>
                {
                    return Err(MeetingCaptureError::Io(io_err));
                }
                Err(_) => {
                    tracing::warn!(
                        session_id = %manifest.session_id,
                        filename = %fname,
                        "Ignoring corrupt orphan PNG during unclean recovery"
                    );
                    continue;
                }
            };

            let parsed_index = parse_slide_index(&fname);
            let index = match parsed_index {
                Some(idx) if idx > 0 && !used_indices.contains(&idx) => idx,
                _ => allocate_unused_slide_index(max_index, &used_indices)?,
            };
            used_indices.insert(index);
            max_index = max_index.max(index);

            max_slide_id = max_slide_id.checked_add(1).ok_or_else(|| {
                MeetingCaptureError::Session(
                    "Slide ID overflow during unclean session recovery".into(),
                )
            })?;
            let slide_id = max_slide_id;

            let mut thumb_filename = format!("thumb_{:04}.png", index);
            if used_thumb_files_lower.contains(&thumb_filename.to_ascii_lowercase()) {
                let mut disambig = slide_id.max(1);
                loop {
                    let cand = format!("thumb_{:04}_r{disambig}.png", index);
                    if !used_thumb_files_lower.contains(&cand.to_ascii_lowercase())
                        && !thumbs_dir.join(&cand).exists()
                    {
                        thumb_filename = cand;
                        break;
                    }
                    disambig = disambig.checked_add(1).ok_or_else(|| {
                        MeetingCaptureError::Session(
                            "Thumbnail disambiguation counter overflow during recovery".into(),
                        )
                    })?;
                }
            }
            used_thumb_files_lower.insert(thumb_filename.to_ascii_lowercase());

            // Always regenerate thumbnail for reconciled orphans from the decoded `frame` in memory
            // so a leftover stale thumbnail from a rolled-back/dropped slide is never paired.
            let thumb_path = thumbs_dir.join(&thumb_filename);
            generate_thumbnail_png_atomic(&frame, &thumb_path, self.thumbnail_max_side)?;

            let blake3_hex = blake3_hex_as_bgra(&frame);
            let phash = crate::vision::GrayFrame::from_raw_downscaled(&frame, 320)
                .map(|g| crate::vision::compute_phash(g.as_view()))
                .unwrap_or(0);
            valid_slides.push(SlideRecord {
                slide_id,
                index,
                filename: fname,
                thumbnail_filename: thumb_filename,
                width: frame.width,
                height: frame.height,
                captured_at_utc: Utc::now().to_rfc3339(),
                captured_mono_ms: 0,
                blake3_hex,
                phash,
                capture_reason: CaptureReason::AutoSlideChange,
                roi_used: manifest.roi,
                roi_source: RoiSource::FullFrameFallback,
                audio_offset_ms: None,
                reappearances: Vec::new(),
            });
        }

        valid_slides.sort_by_key(|s| (s.index, s.slide_id));
        manifest.slides = valid_slides;
        manifest.next_slide_index = manifest
            .next_slide_index
            .max(max_index.saturating_add(1))
            .max(1);
        if let Some(track) = &mut manifest.audio {
            match crate::audio::recover_wave(session_dir) {
                Ok(duration) if duration > 0 => {
                    track.duration_ms = duration;
                    for slide in &mut manifest.slides {
                        slide.audio_offset_ms = slide.audio_offset_ms.filter(|&ms| ms < duration);
                    }
                }
                Err(err)
                    if !matches!(
                        err.kind(),
                        std::io::ErrorKind::InvalidData
                            | std::io::ErrorKind::UnexpectedEof
                            | std::io::ErrorKind::NotFound
                    ) =>
                {
                    // A locked or temporarily inaccessible WAV may still be valid.
                    // Leave the active manifest intact for a later recovery pass.
                    return Err(err.into());
                }
                res => {
                    tracing::warn!(result=?res,"No usable recording after recovery");
                    manifest.audio = None;
                    for slide in &mut manifest.slides {
                        slide.audio_offset_ms = None;
                    }
                }
            }
        }
        manifest.status = SessionLifecycleStatus::RecoveredUnclean;
        write_json_atomic(manifest_path, &manifest)?;
        Ok(manifest.to_summary())
    }
}

fn allocate_unused_slide_index(max_index: u32, used_indices: &HashSet<u32>) -> Result<u32> {
    if let Some(mut next) = max_index.checked_add(1) {
        next = next.max(1);
        while used_indices.contains(&next) {
            match next.checked_add(1) {
                Some(n) => next = n,
                None => break,
            }
        }
        if !used_indices.contains(&next) {
            return Ok(next);
        }
    }
    for candidate in 1..=u32::MAX {
        if !used_indices.contains(&candidate) {
            return Ok(candidate);
        }
    }
    Err(MeetingCaptureError::Session(
        "Exhausted slide indices during unclean session recovery".into(),
    ))
}

fn disambiguate_unique_png_name(
    base_name: &str,
    used_lower: &HashSet<String>,
    dir: &Path,
) -> Result<String> {
    let base_lower = base_name.to_ascii_lowercase();
    if !used_lower.contains(&base_lower) && !dir.join(base_name).exists() {
        return Ok(base_name.to_string());
    }
    let stem = base_name
        .strip_suffix(".png")
        .or_else(|| base_name.strip_suffix(".PNG"))
        .unwrap_or(base_name);
    let mut suffix = 2u32;
    loop {
        let cand = format!("{stem}_{suffix}.png");
        if !used_lower.contains(&cand.to_ascii_lowercase()) && !dir.join(&cand).exists() {
            return Ok(cand);
        }
        suffix = suffix.checked_add(1).ok_or_else(|| {
            MeetingCaptureError::Session(format!(
                "Exhausted filename disambiguation suffixes for '{base_name}'"
            ))
        })?;
    }
}

fn allocate_and_create_unique_session_dir(
    sessions_root: &Path,
    base_name: &str,
) -> Result<(String, PathBuf)> {
    let first = sessions_root.join(base_name);
    match std::fs::create_dir(&first) {
        Ok(()) => return Ok((base_name.to_string(), first)),
        Err(err) if err.kind() == std::io::ErrorKind::AlreadyExists => {}
        Err(err) => return Err(err.into()),
    }

    let mut suffix = 2u32;
    loop {
        let name = format!("{base_name}_{suffix}");
        let path = sessions_root.join(&name);
        match std::fs::create_dir(&path) {
            Ok(()) => return Ok((name, path)),
            Err(err) if err.kind() == std::io::ErrorKind::AlreadyExists => {
                suffix = suffix.checked_add(1).ok_or_else(|| {
                    MeetingCaptureError::Session(format!(
                        "Exhausted unique session directory suffixes for '{base_name}'"
                    ))
                })?;
            }
            Err(err) => return Err(err.into()),
        }
    }
}

fn is_safe_session_lookup_id(id: &str) -> bool {
    if id.is_empty() || id != id.trim() || id.ends_with('.') {
        return false;
    }
    if id == "." || id == ".." {
        return false;
    }
    if id.chars().any(|c| {
        matches!(
            c,
            '/' | '\\' | ':' | '*' | '?' | '"' | '<' | '>' | '|' | '\0'
        ) || c.is_control()
    }) {
        return false;
    }
    !is_reserved_windows_name(id)
}

fn is_safe_child_filename(name: &str) -> bool {
    if !is_safe_session_lookup_id(name) {
        return false;
    }
    let mut comps = Path::new(name).components();
    matches!(comps.next(), Some(std::path::Component::Normal(_))) && comps.next().is_none()
}

fn normalize_child_png_name(raw: &str, fallback: &str) -> String {
    let candidate = if is_safe_child_filename(raw.trim()) {
        raw.trim()
    } else {
        fallback
    };
    let stem = candidate
        .strip_suffix(".png")
        .or_else(|| candidate.strip_suffix(".PNG"))
        .unwrap_or(candidate);
    let clean_stem = sanitize_filename_component(stem);
    format!("{clean_stem}.png")
}

fn read_manifest(manifest_path: &Path, session_dir: &Path) -> Result<SessionManifest> {
    let bytes = read_bytes_with_retry(manifest_path)?;
    let canonical = std::fs::canonicalize(session_dir).ok();
    parse_manifest(
        &bytes,
        manifest_path,
        canonical.as_deref().unwrap_or(session_dir),
    )
}

fn parse_manifest(
    bytes: &[u8],
    manifest_path: &Path,
    session_dir: &Path,
) -> Result<SessionManifest> {
    // Tolerate UTF-8 BOM written by Windows editors/PowerShell.
    let json_bytes = bytes.strip_prefix(&[0xEF, 0xBB, 0xBF]).unwrap_or(bytes);
    let mut manifest: SessionManifest = serde_json::from_slice(json_bytes)?;
    if let Some(name) = session_dir
        .file_name()
        .and_then(|n| n.to_str())
        .filter(|s| !s.is_empty())
    {
        manifest.dir_name = name.to_string();
    }
    if manifest.session_id.is_empty() {
        manifest.session_id = manifest.dir_name.clone();
    }
    if !is_safe_session_lookup_id(&manifest.session_id) {
        return Err(MeetingCaptureError::Session(format!(
            "Unsafe session_id in manifest: {}",
            manifest_path.display()
        )));
    }
    manifest.roi = NormalizedRoi::new_clamped(
        manifest.roi.x,
        manifest.roi.y,
        manifest.roi.width,
        manifest.roi.height,
    );
    let mut max_idx = 0u32;
    for slide in &mut manifest.slides {
        max_idx = max_idx.max(slide.index);
        slide.roi_used = NormalizedRoi::new_clamped(
            slide.roi_used.x,
            slide.roi_used.y,
            slide.roi_used.width,
            slide.roi_used.height,
        );
        if slide.filename.is_empty() {
            slide.filename = format!("slide_{:04}.png", slide.index.max(1));
        } else if !is_safe_child_filename(&slide.filename) {
            return Err(MeetingCaptureError::Session(format!(
                "Unsafe slide filename '{}' in {}",
                slide.filename,
                manifest_path.display()
            )));
        }
        if slide.thumbnail_filename.is_empty() {
            slide.thumbnail_filename = format!("thumb_{:04}.png", slide.index.max(1));
        } else if !is_safe_child_filename(&slide.thumbnail_filename) {
            return Err(MeetingCaptureError::Session(format!(
                "Unsafe thumbnail filename '{}' in {}",
                slide.thumbnail_filename,
                manifest_path.display()
            )));
        }
    }
    manifest.next_slide_index = manifest
        .next_slide_index
        .max(max_idx.saturating_add(1))
        .max(1);
    Ok(manifest)
}

fn remove_file_best_effort_with_retry(path: &Path) {
    const BACKOFF_MS: [u64; 4] = [10, 20, 40, 80];
    let mut attempt = 0usize;
    loop {
        match std::fs::remove_file(path) {
            Ok(()) => return,
            Err(err) if err.kind() == std::io::ErrorKind::NotFound => return,
            Err(err) => {
                let raw = err.raw_os_error();
                if matches!(raw, Some(5 | 32)) && attempt < BACKOFF_MS.len() {
                    std::thread::sleep(std::time::Duration::from_millis(BACKOFF_MS[attempt]));
                    attempt += 1;
                    continue;
                }
                tracing::warn!(
                    path = %path.display(),
                    error = %err,
                    "Could not unlink deleted slide asset after manifest update"
                );
                return;
            }
        }
    }
}

fn blake3_hex_as_bgra(frame: &RawImageFrame) -> String {
    match frame.format {
        crate::config::types::PixelFormat::Bgra8 => blake3::hash(&frame.data).to_hex().to_string(),
        crate::config::types::PixelFormat::Rgba8 => {
            let mut hasher = blake3::Hasher::new();
            let mut scratch = [0u8; 4096];
            for chunk in frame.data.chunks(4096) {
                let len = (chunk.len() / 4) * 4;
                for (dst, src) in scratch[..len]
                    .as_chunks_mut::<4>()
                    .0
                    .iter_mut()
                    .zip(chunk[..len].as_chunks::<4>().0.iter())
                {
                    *dst = [src[2], src[1], src[0], src[3]];
                }
                hasher.update(&scratch[..len]);
            }
            hasher.finalize().to_hex().to_string()
        }
    }
}

fn is_session_temp_file(name: &str) -> bool {
    if name == ".session.json.tmp" {
        return true;
    }
    let Some(base) = name.strip_suffix(".tmp") else {
        return false;
    };
    if let Some(suffix) = base.strip_prefix(".mc.") {
        return suffix
            .split_once('.')
            .is_some_and(|(pid, seq)| pid.parse::<u32>().is_ok() && seq.parse::<u64>().is_ok());
    }
    // Older builds named the scratch file after the destination.
    base.strip_prefix(".slide_")
        .or_else(|| base.strip_prefix(".thumb_"))
        .and_then(|rest| rest.strip_suffix(".png"))
        .is_some_and(|n| n.parse::<u32>().is_ok())
}

fn cleanup_tmp_files(dir: &Path) -> Result<()> {
    if !dir.is_dir() {
        return Ok(());
    }
    for entry in std::fs::read_dir(dir)? {
        let entry = entry?;
        let path = entry.path();
        if entry.file_type()?.is_file()
            && let Some(name) = path.file_name().and_then(|n| n.to_str())
            && is_session_temp_file(name)
        {
            let _ = std::fs::remove_file(&path);
        }
    }
    Ok(())
}

fn parse_slide_index(filename: &str) -> Option<u32> {
    let lower = filename.to_ascii_lowercase();
    let stem = lower.strip_prefix("slide_")?.strip_suffix(".png")?;
    // disambiguate_unique_png_name appends _2, _3, ... on a collision.
    let number = match stem.split_once('_') {
        None => stem,
        Some((index, suffix)) if index.len() >= 4 && suffix.parse::<u32>().ok()? >= 2 => index,
        _ => return None,
    };
    number.parse::<u32>().ok()
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::config::types::{CaptureReason, PixelFormat, RawImageFrame, RoiSource};
    use crate::storage::encode_png_atomic;

    fn unique_temp_dir(label: &str) -> PathBuf {
        let nanos = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .map(|d| d.as_nanos())
            .unwrap_or(0);
        let dir = std::env::temp_dir().join(format!(
            "mc_session_test_{}_{}_{}",
            label,
            std::process::id(),
            nanos
        ));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        dir
    }

    fn make_frame(width: u32, height: u32, seed: u8) -> RawImageFrame {
        let mut data = Vec::with_capacity((width * height * 4) as usize);
        for y in 0..height {
            for x in 0..width {
                data.push(seed.wrapping_add((x % 200) as u8));
                data.push(seed.wrapping_add((y % 200) as u8));
                data.push(seed.wrapping_add(((x + y) % 200) as u8));
                data.push(255);
            }
        }
        RawImageFrame {
            width,
            height,
            format: PixelFormat::Bgra8,
            data,
        }
    }

    fn make_record(slide_id: u64, index: u32) -> SlideRecord {
        SlideRecord {
            slide_id,
            index,
            filename: format!("slide_{index:04}.png"),
            thumbnail_filename: format!("thumb_{index:04}.png"),
            width: 0,
            height: 0,
            captured_at_utc: Utc::now().to_rfc3339(),
            captured_mono_ms: slide_id * 1000,
            blake3_hex: format!("hash_{slide_id}"),
            phash: slide_id,
            capture_reason: CaptureReason::AutoSlideChange,
            roi_used: NormalizedRoi::full(),
            roi_source: RoiSource::AppLayoutRule,
            audio_offset_ms: None,
            reappearances: Vec::new(),
        }
    }

    #[test]
    fn swapped_directories_use_manifest_identity_for_read_export_and_deletion() {
        let root = unique_temp_dir("swapped");
        let mut mgr = SessionManager::new(&root);
        let mut save = |name| {
            let session = mgr
                .create_session(name, AppKind::Unknown, NormalizedRoi::full())
                .unwrap();
            mgr.append_slide(make_record(1, 1), &make_frame(12, 9, 7))
                .unwrap();
            mgr.complete_active_session().unwrap();
            session
        };
        let a = save("Alpha");
        let b = save("Beta");
        let scratch = mgr.sessions_dir().join("swap");
        std::fs::rename(&a.session_dir, &scratch).unwrap();
        std::fs::rename(&b.session_dir, &a.session_dir).unwrap();
        std::fs::rename(&scratch, &b.session_dir).unwrap();
        let (dir, selected) = mgr.load_session_with_dir(a.session_id()).unwrap();
        assert_eq!(selected.meeting_name, "Alpha");
        assert_eq!(dir, b.session_dir);
        mgr.delete_slides(a.session_id(), &[1]).unwrap();
        assert!(a.slides_dir.join("slide_0001.png").exists());
        assert!(!b.slides_dir.join("slide_0001.png").exists());
        mgr.delete_session(a.session_id()).unwrap();
        assert!(mgr.delete_session(a.session_id()).is_err());
        assert_eq!(mgr.load_session(b.session_id()).unwrap().slides.len(), 1);
        std::fs::remove_dir_all(root).unwrap();
    }

    #[test]
    fn whole_session_delete_leaves_unlisted_material_and_all_originals_intact() {
        let root = unique_temp_dir("extra");
        let mut mgr = SessionManager::new(&root);
        let session = mgr
            .create_session("backup", AppKind::Unknown, NormalizedRoi::full())
            .unwrap();
        mgr.append_slide(make_record(1, 1), &make_frame(12, 9, 7))
            .unwrap();
        mgr.complete_active_session().unwrap();
        for name in [
            "notes.txt",
            "slides/personal.png",
            "thumbnails/unknown.png",
            "recording.wav",
        ] {
            let extra = session.session_dir.join(name);
            std::fs::write(&extra, b"not a capture").unwrap();
            assert!(mgr.delete_session(session.session_id()).is_err(), "{name}");
            assert_eq!(std::fs::read(&extra).unwrap(), b"not a capture");
            assert!(session.slides_dir.join("slide_0001.png").exists());
            assert!(session.manifest_path.exists());
            std::fs::remove_file(extra).unwrap();
        }
        mgr.delete_session(session.session_id()).unwrap();
        std::fs::remove_dir_all(root).unwrap();
    }

    #[cfg(windows)]
    #[test]
    fn locked_asset_does_not_commit_a_delete_or_partially_remove_a_session() {
        use std::os::windows::fs::OpenOptionsExt;
        let root = unique_temp_dir("lock-delete");
        let mut mgr = SessionManager::new(&root);
        let session = mgr
            .create_session("locked", AppKind::Unknown, NormalizedRoi::full())
            .unwrap();
        for i in 1..=2 {
            mgr.append_slide(make_record(i, i as u32), &make_frame(12, 9, i as u8))
                .unwrap();
        }
        mgr.complete_active_session().unwrap();
        let held = std::fs::OpenOptions::new()
            .read(true)
            .share_mode(1)
            .open(session.thumbnails_dir.join("thumb_0002.png"))
            .unwrap();
        assert!(mgr.delete_session(session.session_id()).is_err());
        assert!(session.slides_dir.join("slide_0001.png").exists());
        assert!(mgr.delete_slides(session.session_id(), &[1, 2]).is_err());
        assert_eq!(
            mgr.load_session(session.session_id()).unwrap().slides.len(),
            2
        );
        drop(held);
        assert_eq!(
            mgr.delete_slides(session.session_id(), &[1, 2]).unwrap(),
            [1, 2]
        );
        mgr.delete_session(session.session_id()).unwrap();
        std::fs::remove_dir_all(root).unwrap();
    }

    #[test]
    fn recovery_distinguishes_deleted_collision_suffix_from_a_new_orphan() {
        let root = unique_temp_dir("collision-recovery");
        let mut mgr = SessionManager::new(&root);
        let session = mgr
            .create_session("collision", AppKind::Unknown, NormalizedRoi::full())
            .unwrap();
        let frame = make_frame(12, 9, 7);
        mgr.append_slide(make_record(1, 1), &frame).unwrap();
        mgr.delete_slides(session.session_id(), &[1]).unwrap();
        drop(mgr);
        for name in ["slide_0001_2.png", "slide_0002_2.png"] {
            encode_png_atomic(&session.slides_dir.join(name), &frame).unwrap();
        }
        let mgr = SessionManager::new(&root);
        mgr.recover_unclean_sessions().unwrap();
        let recovered = mgr.load_session(session.session_id()).unwrap();
        assert_eq!(recovered.slides.len(), 1);
        assert_eq!(recovered.slides[0].filename, "slide_0002_2.png");
        assert_eq!(recovered.slides[0].index, 2);
        std::fs::remove_dir_all(root).unwrap();
    }

    #[test]
    fn cached_list_rechecks_bytes_and_recovery_skips_owned_session() {
        let dir = unique_temp_dir("catalog");
        let mut manager = SessionManager::new(&dir);
        let active = manager
            .create_session("AAA", AppKind::Unknown, NormalizedRoi::full())
            .unwrap();
        assert_eq!(manager.list_sessions().unwrap()[0].meeting_name, "AAA");
        assert!(manager.recover_unclean_sessions().unwrap().is_empty());
        let mut manifest = active.manifest.clone();
        manifest.meeting_name = "BBB".into();
        write_json_atomic(&active.manifest_path, &manifest).unwrap();
        assert_eq!(manager.list_sessions().unwrap()[0].meeting_name, "BBB");
        let reopened = SessionManager::new(&dir);
        assert_eq!(
            reopened.list_sessions().unwrap()[0].status,
            SessionLifecycleStatus::Active
        );
        let summary = reopened.recover_and_list_sessions().unwrap().pop().unwrap();
        assert_eq!(summary.status, SessionLifecycleStatus::RecoveredUnclean);
        assert_eq!(reopened.list_sessions().unwrap(), vec![summary]);
        assert!(reopened.recover_unclean_sessions().unwrap().is_empty());
        std::fs::write(&active.manifest_path, b"broken").unwrap();
        assert!(reopened.list_sessions().unwrap().is_empty());
        std::fs::remove_dir_all(&dir).unwrap();
    }

    #[test]
    fn append_index_tracks_only_committed_slides_across_retry_delete_and_restart() {
        let dir = unique_temp_dir("index");
        let mut mgr = SessionManager::new(&dir);
        let active = mgr
            .create_session("index", AppKind::Unknown, NormalizedRoi::full())
            .unwrap();
        let frame = make_frame(16, 9, 22);
        // Force the manifest rename to fail after both PNGs have been saved.
        std::fs::remove_file(&active.manifest_path).unwrap();
        std::fs::create_dir(&active.manifest_path).unwrap();
        assert!(mgr.append_slide(make_record(3, 42), &frame).is_err());
        assert_eq!(mgr.active_session().unwrap().manifest.next_slide_index, 1);
        std::fs::remove_dir(&active.manifest_path).unwrap();
        mgr.append_slide(make_record(3, 42), &frame).unwrap();
        mgr.append_slide(make_record(4, 0), &frame).unwrap();
        assert!(mgr.append_slide(make_record(4, 44), &frame).is_err());
        mgr.delete_slides(active.session_id(), &[3]).unwrap();
        mgr.record_reappearance(
            4,
            ReappearanceEvent {
                timestamp_utc: "later".into(),
                mono_ms: 9876,
            },
        )
        .unwrap();
        let loaded = mgr.load_session(active.session_id()).unwrap();
        assert_eq!(loaded.slides[0].index, 43);
        assert_eq!(loaded.slides[0].reappearances.len(), 1);
        mgr.complete_active_session().unwrap();
        mgr.create_session("other", AppKind::Unknown, NormalizedRoi::full())
            .unwrap();
        mgr.append_slide(make_record(4, 0), &frame).unwrap();
        assert_eq!(mgr.active_session().unwrap().manifest.slides[0].index, 1);
        std::fs::remove_dir_all(&dir).unwrap();
    }

    #[test]
    fn session_lifecycle_append_reappear_complete_and_delete() {
        let dir = unique_temp_dir("lifecycle");
        let mut mgr = SessionManager::new(&dir);

        let active = mgr
            .create_session(
                "Q4: Product/Review?",
                AppKind::TencentMeeting,
                NormalizedRoi::new_clamped(0.05, 0.05, 0.9, 0.85),
            )
            .unwrap();
        assert!(active.session_dir.exists());
        assert!(active.dir_name_valid_sanitized());

        let f1 = make_frame(640, 360, 10);
        let f2 = make_frame(640, 360, 90);
        mgr.append_slide(make_record(1, 1), &f1).unwrap();
        mgr.append_slide(make_record(2, 2), &f2).unwrap();

        mgr.record_reappearance(
            1,
            ReappearanceEvent {
                timestamp_utc: Utc::now().to_rfc3339(),
                mono_ms: 5000,
            },
        )
        .unwrap();

        let loaded_active = mgr.load_session(&active.manifest.session_id).unwrap();
        assert_eq!(loaded_active.status, SessionLifecycleStatus::Active);
        assert_eq!(loaded_active.slides.len(), 2);
        assert_eq!(loaded_active.slides[0].reappearances.len(), 1);
        assert!(active.slides_dir.join("slide_0001.png").exists());
        assert!(active.thumbnails_dir.join("thumb_0001.png").exists());

        // Delete slide 1 while session is active
        let deleted = mgr
            .delete_slides(&active.manifest.session_id, &[1, 999])
            .unwrap();
        assert_eq!(deleted, vec![1]);
        assert!(!active.slides_dir.join("slide_0001.png").exists());
        assert!(!active.thumbnails_dir.join("thumb_0001.png").exists());
        assert_eq!(mgr.active_session().unwrap().manifest.slides.len(), 1);

        // Complete session
        mgr.complete_active_session().unwrap();
        assert!(mgr.active_session().is_none());

        let summaries = mgr.list_sessions().unwrap();
        assert_eq!(summaries.len(), 1);
        assert_eq!(summaries[0].status, SessionLifecycleStatus::Completed);
        assert!(summaries[0].end_time_utc.is_some());
        assert_eq!(summaries[0].slide_count, 1);

        // Delete remaining slide from completed (historical) session
        let deleted_hist = mgr
            .delete_slides(&active.manifest.session_id, &[2])
            .unwrap();
        assert_eq!(deleted_hist, vec![2]);
        let reloaded = mgr.load_session(&active.manifest.session_id).unwrap();
        assert!(reloaded.slides.is_empty());

        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn recover_unclean_sessions_reconciles_orphans_drops_corrupt_and_regenerates_thumbs() {
        let dir = unique_temp_dir("recover_unclean");
        let mut mgr = SessionManager::new(&dir);

        let active = mgr
            .create_session("Crash Test", AppKind::Feishu, NormalizedRoi::full())
            .unwrap();
        let session_id = active.manifest.session_id.clone();

        // Append valid slide 1 and slide 2
        mgr.append_slide(make_record(1, 1), &make_frame(400, 300, 20))
            .unwrap();
        mgr.append_slide(make_record(2, 2), &make_frame(400, 300, 40))
            .unwrap();

        // Simulate crash artifacts:
        // 1. Corrupt slide_0002.png
        std::fs::write(active.slides_dir.join("slide_0002.png"), b"not a valid png").unwrap();
        // 2. Delete thumb_0001.png so it must be regenerated
        std::fs::remove_file(active.thumbnails_dir.join("thumb_0001.png")).unwrap();
        // 3. Add valid orphaned slide_0003.png written before session.json was updated
        encode_png_atomic(
            &active.slides_dir.join("slide_0003.png"),
            &make_frame(800, 450, 77),
        )
        .unwrap();
        // 4. Add corrupt orphaned slide_0004.png (should be ignored)
        std::fs::write(active.slides_dir.join("slide_0004.png"), b"truncated").unwrap();
        // 5. Leave app scratch files alongside unrelated user files.
        std::fs::write(active.session_dir.join("notes.tmp"), b"keep").unwrap();
        std::fs::write(active.session_dir.join(".mc.123.41.tmp"), b"stale").unwrap();
        std::fs::write(active.session_dir.join(".session.json.tmp"), b"stale").unwrap();
        std::fs::write(active.slides_dir.join(".slide_0005.png.tmp"), b"stale").unwrap();
        std::fs::write(active.thumbnails_dir.join(".thumb_0005.png.tmp"), b"stale").unwrap();

        // Simulate restart with a fresh SessionManager
        drop(mgr);
        let mgr2 = SessionManager::new(&dir);
        let recovered = mgr2.recover_unclean_sessions().unwrap();
        assert_eq!(recovered.len(), 1);
        assert_eq!(recovered[0].session_id, session_id);
        assert_eq!(
            recovered[0].status,
            SessionLifecycleStatus::RecoveredUnclean
        );
        assert_eq!(recovered[0].slide_count, 2);

        let manifest = mgr2.load_session(&session_id).unwrap();
        assert_eq!(manifest.status, SessionLifecycleStatus::RecoveredUnclean);
        assert_eq!(manifest.slides.len(), 2);
        assert_eq!(manifest.slides[0].filename, "slide_0001.png");
        assert_eq!(manifest.slides[1].filename, "slide_0003.png");
        assert_eq!(manifest.slides[1].index, 3);
        assert_eq!(manifest.slides[1].width, 800);
        assert_eq!(manifest.slides[1].height, 450);

        // Both thumbnails exist and are valid PNGs
        assert!(
            active
                .thumbnails_dir
                .join(&manifest.slides[0].thumbnail_filename)
                .exists()
        );
        assert!(
            active
                .thumbnails_dir
                .join(&manifest.slides[1].thumbnail_filename)
                .exists()
        );
        assert_eq!(
            std::fs::read(active.session_dir.join("notes.tmp")).unwrap(),
            b"keep"
        );
        assert!(!active.session_dir.join(".mc.123.41.tmp").exists());
        assert!(!active.session_dir.join(".session.json.tmp").exists());
        assert!(!active.slides_dir.join(".slide_0005.png.tmp").exists());
        assert!(!active.thumbnails_dir.join(".thumb_0005.png.tmp").exists());

        // Second recovery pass should be a no-op
        let second = mgr2.recover_unclean_sessions().unwrap();
        assert!(second.is_empty());

        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn delete_session_removes_inactive_and_rejects_active_or_invalid() {
        let dir = unique_temp_dir("delete_session");
        let mut mgr = SessionManager::new(&dir);

        // Create and complete first session
        let s1 = mgr
            .create_session(
                "Completed Session",
                AppKind::TencentMeeting,
                NormalizedRoi::full(),
            )
            .unwrap();
        let s1_id = s1.manifest.session_id.clone();
        let s1_dir = s1.session_dir.clone();
        mgr.append_slide(make_record(1, 1), &make_frame(320, 180, 10))
            .unwrap();
        mgr.complete_active_session().unwrap();

        // Create second session and leave it active
        let s2 = mgr
            .create_session("Active Session", AppKind::DingTalk, NormalizedRoi::full())
            .unwrap();
        let s2_id = s2.manifest.session_id.clone();
        let s2_dir = s2.session_dir.clone();

        // Active session deletion must fail
        assert!(mgr.delete_session(&s2_id).is_err());
        assert!(s2_dir.exists());

        // Path traversal or unknown session must fail
        assert!(mgr.delete_session("..").is_err());
        assert!(mgr.delete_session("nonexistent_session_id").is_err());

        // Completed session deletion succeeds and removes directory on disk
        mgr.delete_session(&s1_id).unwrap();
        assert!(!s1_dir.exists());

        let remaining = mgr.list_sessions().unwrap();
        assert_eq!(remaining.len(), 1);
        assert_eq!(remaining[0].session_id, s2_id);

        mgr.complete_active_session().unwrap();
        mgr.delete_session(&s2_id).unwrap();
        assert!(!s2_dir.exists());
        assert!(mgr.list_sessions().unwrap().is_empty());

        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn clean_empty_sessions_only_removes_inactive_zero_slide_sessions() {
        let dir = unique_temp_dir("clean_empty");
        let mut mgr = SessionManager::new(&dir);

        // 1. Inactive empty completed session (should be removed)
        let empty1 = mgr
            .create_session("Empty 1", AppKind::Unknown, NormalizedRoi::full())
            .unwrap();
        let empty1_dir = empty1.session_dir.clone();
        mgr.complete_active_session().unwrap();

        // 2. Inactive non-empty session (must be preserved)
        let filled = mgr
            .create_session("Has Slides", AppKind::TencentMeeting, NormalizedRoi::full())
            .unwrap();
        let filled_id = filled.manifest.session_id.clone();
        mgr.append_slide(make_record(1, 1), &make_frame(320, 180, 55))
            .unwrap();
        mgr.complete_active_session().unwrap();

        // 3. Another inactive empty session (should be removed)
        let empty2 = mgr
            .create_session("Empty 2", AppKind::Unknown, NormalizedRoi::full())
            .unwrap();
        let empty2_dir = empty2.session_dir.clone();
        mgr.complete_active_session().unwrap();

        // 4. Currently active empty session (must NOT be removed)
        let active_empty = mgr
            .create_session("Active Empty", AppKind::Zoom, NormalizedRoi::full())
            .unwrap();
        let active_id = active_empty.manifest.session_id.clone();

        let removed = mgr.clean_empty_sessions().unwrap();
        assert_eq!(removed, 2);
        assert!(!empty1_dir.exists());
        assert!(!empty2_dir.exists());

        let summaries = mgr.list_sessions().unwrap();
        assert_eq!(summaries.len(), 2);
        let ids: HashSet<String> = summaries.into_iter().map(|s| s.session_id).collect();
        assert!(ids.contains(&filled_id));
        assert!(ids.contains(&active_id));

        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn regression_bom_active_delete_bypass_and_no_deleted_slide_resurrection() {
        let dir = unique_temp_dir("bom_active_resurrect");
        let mut mgr = SessionManager::new(&dir);

        let active = mgr
            .create_session("Safety Check", AppKind::Zoom, NormalizedRoi::full())
            .unwrap();
        let sid = active.manifest.session_id.clone();
        let sdir = active.session_dir.clone();

        mgr.append_slide(make_record(1, 1), &make_frame(320, 180, 15))
            .unwrap();
        mgr.append_slide(make_record(2, 2), &make_frame(320, 180, 35))
            .unwrap();

        // Active session cannot be deleted via uppercase, trailing-dot, or reserved-name bypasses.
        assert!(mgr.delete_session(&sid.to_uppercase()).is_err());
        assert!(mgr.delete_session(&format!("{sid}.")).is_err());
        assert!(mgr.delete_session("CON").is_err());
        assert!(mgr.delete_session("NUL").is_err());
        assert!(sdir.exists());

        // Delete slide 1 while active, then simulate a stale slide_0001.png remaining on disk
        // (e.g., partial delete / crash before unlinking) along with a UTF-8 BOM in session.json.
        assert_eq!(mgr.delete_slides(&sid, &[1]).unwrap(), vec![1]);
        encode_png_atomic(
            &active.slides_dir.join("slide_0001.png"),
            &make_frame(320, 180, 99),
        )
        .unwrap();
        let manifest_path = sdir.join("session.json");
        let raw_json = std::fs::read_to_string(&manifest_path).unwrap();
        std::fs::write(&manifest_path, format!("\u{FEFF}{raw_json}")).unwrap();

        // Crash & restart -> BOM loads cleanly, and deleted slide_0001.png (< next_slide_index)
        // must NOT be resurrected into the recovered manifest!
        drop(mgr);
        let mgr2 = SessionManager::new(&dir);
        let recovered = mgr2.recover_unclean_sessions().unwrap();
        assert_eq!(recovered.len(), 1);
        assert_eq!(recovered[0].slide_count, 1);

        let loaded = mgr2.load_session(&sid).unwrap();
        assert_eq!(loaded.slides.len(), 1);
        assert_eq!(loaded.slides[0].slide_id, 2);
        assert_eq!(loaded.slides[0].filename, "slide_0002.png");

        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn empty_cleanup_preserves_unindexed_slides_and_user_files() {
        let dir = unique_temp_dir("unindexed");
        let mut mgr = SessionManager::new(&dir);
        for name in ["slides/orphan.png", "notes.txt", "thumbnails/unindexed.png"] {
            let session = mgr
                .create_session(name, AppKind::Unknown, NormalizedRoi::full())
                .unwrap();
            mgr.complete_active_session().unwrap();
            let path = session.session_dir.join(name);
            std::fs::write(&path, b"keep").unwrap();
            assert_eq!(mgr.clean_empty_sessions().unwrap(), 0);
            assert!(mgr.delete_session(session.session_id()).is_err());
            assert_eq!(std::fs::read(path).unwrap(), b"keep");
        }
        std::fs::remove_dir_all(dir).unwrap();
    }

    trait ActiveSessionTestExt {
        fn dir_name_valid_sanitized(&self) -> bool;
    }

    impl ActiveSessionTestExt for ActiveSession {
        fn dir_name_valid_sanitized(&self) -> bool {
            !self.manifest.dir_name.contains([':', '/', '?'])
        }
    }
}
