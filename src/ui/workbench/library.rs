use super::audio_controls::Markers;
use super::loader::Latest;
use super::*;
use crate::session::SessionDirectories;
use crossbeam_channel::TryRecvError;

struct ReadSession {
    root: PathBuf,
    id: String,
    dir: String,
    ascending: bool,
}

struct Loaded {
    dir: PathBuf,
    duration: u64,
    slides: Vec<SlideRecord>,
    positions: HashMap<u64, usize>,
    markers: Markers,
    ascending: bool,
}

struct Pending {
    id: String,
    preserve: bool,
    open: Option<u64>,
    reply: Receiver<Result<Loaded>>,
}

pub(super) struct Library {
    worker: Latest<ReadSession, Result<Loaded>>,
    pending: Option<Pending>,
    pub(super) markers: Markers,
    pub(super) conflicts: HashSet<String>,
    positions: HashMap<u64, usize>,
}

fn sort_pages(slides: &mut [SlideRecord], ascending: bool) {
    if ascending {
        slides.sort_by_key(|s| (s.index, s.slide_id));
    } else {
        slides.sort_by_key(|s| std::cmp::Reverse((s.index, s.slide_id)));
    }
}

fn index_pages(slides: &[SlideRecord]) -> HashMap<u64, usize> {
    slides
        .iter()
        .enumerate()
        .map(|(i, s)| (s.slide_id, i))
        .collect()
}

impl Library {
    pub(super) fn new(ctx: egui::Context) -> Result<Self> {
        let worker = Latest::new(ctx, "mc-library", |request: ReadSession| {
            let (dir, manifest) =
                SessionManager::new(request.root).load_listed_session(&request.id, &request.dir)?;
            let duration = manifest.audio.map_or(0, |a| a.duration_ms);
            let mut slides = manifest.slides;
            // A shortened or edited recording must not turn an invalid cue
            // into a seek to the last millisecond. Keep the manifest untouched.
            for slide in &mut slides {
                slide.audio_offset_ms = slide.audio_offset_ms.filter(|ms| *ms < duration);
            }
            sort_pages(&mut slides, request.ascending);
            Ok(Loaded {
                dir,
                duration,
                positions: index_pages(&slides),
                markers: Markers::new(&slides),
                slides,
                ascending: request.ascending,
            })
        })?;
        Ok(Self {
            worker,
            pending: None,
            positions: HashMap::new(),
            markers: Markers::default(),
            conflicts: HashSet::new(),
        })
    }

    #[cfg(test)]
    pub(super) fn pending(&self) -> bool {
        self.pending.is_some()
    }

    pub(super) fn loading_selection(&self) -> Option<&str> {
        self.pending
            .as_ref()
            .filter(|p| !p.preserve)
            .map(|p| p.id.as_str())
    }
}

impl SharedState {
    fn clear_selection(&mut self) {
        self.player = None;
        self.cued_slide = None;
        self.scroll_to_cue = false;
        self.selected_session_id = None;
        self.selected_session_dir = None;
        self.displayed_slides.clear();
        self.library.positions.clear();
        self.library.markers = Markers::default();
        self.selected_slide_ids.clear();
        self.preview_slide_id = None;
        self.preview.clear();
        self.lightbox.close();
    }

    pub(super) fn reload_sessions(&mut self, sessions: Vec<SessionSummary>) {
        let dirs = SessionDirectories::from_list(&sessions);
        self.library.conflicts = dirs.conflicts().map(str::to_owned).collect();
        if let Some(id) = self.orchestrator.active_session_id()
            && dirs.is_unique(&id)
            && let Some(active) = sessions.iter().find(|s| s.session_id == id)
            && !matches!(self.status, CaptureStatus::Idle | CaptureStatus::Error(_))
        {
            self.active_session_slide_count = active.slide_count;
            if let Some(bridge) = &self.bridge {
                bridge.set_slide_count(active.slide_count);
            }
        }
        let force_reload = self.force_reload_gallery;
        self.force_reload_gallery = false;

        let unavailable: Vec<String> = self
            .sessions
            .iter()
            .filter(|old| !dirs.is_unique(&old.session_id))
            .map(|old| old.session_id.clone())
            .collect();
        for removed in &unavailable {
            self.cancel_session_load(removed);
            self.thumb_textures.invalidate_session(removed);
        }
        if self.pending_delete.as_ref().is_some_and(|request| {
            !dirs.is_unique(match request {
                gallery::DeleteRequest::Slides { session, .. } => session,
                gallery::DeleteRequest::Session(summary) => &summary.session_id,
            })
        }) {
            self.pending_delete = None;
        }
        if self
            .selected_session_id
            .as_ref()
            .is_some_and(|id| !dirs.is_unique(id))
        {
            self.clear_selection();
        }

        if let Some(rid) = self.recent_session_id.clone() {
            if let Ok(dir) = dirs.unique(&rid) {
                self.recent_session_dir = Some(self.data_dir.join("sessions").join(dir));
            } else {
                self.thumb_textures.invalidate_session(&rid);
                self.recent_session_id = None;
                self.recent_session_dir = None;
                self.recent_slides.clear();
            }
        }

        self.sessions = sessions;
        // A catalog update must never override a newer explicit selection.
        if let Some(pending) = self.library.pending.as_ref() {
            let (id, preserve, open) = (pending.id.clone(), pending.preserve, pending.open);
            if !self.library.conflicts.contains(&id)
                && self.sessions.iter().any(|s| s.session_id == id)
            {
                self.request_session(&id, preserve, open);
                return;
            }
            self.cancel_session_load(&id);
        }
        let current = self
            .selected_session_id
            .as_deref()
            .and_then(|id| self.sessions.iter().find(|s| s.session_id == id));
        if let Some(summary) = current {
            let dir = self.data_dir.join("sessions").join(&summary.dir_name);
            if force_reload
                || self.selected_session_dir.as_ref() != Some(&dir)
                || summary.slide_count != self.displayed_slides.len()
                || self.player.as_ref().map_or(0, |p| p.duration()) != summary.audio_duration_ms
            {
                let id = summary.session_id.clone();
                self.request_session(&id, true, None);
            }
        } else if let Some(first) = self
            .sessions
            .iter()
            .find(|s| !self.library.conflicts.contains(&s.session_id))
        {
            let id = first.session_id.clone();
            self.load_session_slides(&id);
        } else {
            self.clear_selection();
        }
    }

    pub(super) fn load_session_slides(&mut self, session_id: &str) {
        self.request_session(session_id, false, None);
    }

    pub(super) fn cancel_session_load(&mut self, session: &str) {
        if self
            .library
            .pending
            .as_ref()
            .is_some_and(|p| p.id == session)
        {
            self.library.pending = None;
            self.library.worker.cancel();
        }
    }

    /// Mutations observed while a read was running supersede its disk snapshot.
    pub(super) fn refresh_pending(&mut self, session: &str) {
        if let Some(p) = self.library.pending.as_ref().filter(|p| p.id == session) {
            self.request_session(session, p.preserve, p.open);
        }
    }

    pub(super) fn request_session(&mut self, id: &str, preserve: bool, open: Option<u64>) {
        if self.library.conflicts.contains(id) {
            self.push_toast(gallery::conflict_hint(self.lang()), true);
            return;
        }
        let dir = self
            .sessions
            .iter()
            .find(|s| s.session_id == id)
            .map_or_else(|| id.to_owned(), |s| s.dir_name.clone());
        if !preserve && self.selected_session_id.as_deref() != Some(id) {
            self.stop_playback();
        }
        let reply = self.library.worker.submit(ReadSession {
            root: self.data_dir.clone(),
            id: id.into(),
            dir,
            ascending: self.sort_ascending,
        });
        self.library.pending = Some(Pending {
            id: id.into(),
            preserve,
            open,
            reply,
        });
        self.egui_ctx.request_repaint();
    }

    pub(super) fn finish_session_load(&mut self) {
        let Some(pending) = self.library.pending.as_ref() else {
            return;
        };
        let result = match pending.reply.try_recv() {
            Ok(result) => result,
            Err(TryRecvError::Empty) => return,
            Err(TryRecvError::Disconnected) => Err(MeetingCaptureError::Session(
                "Library reader stopped".into(),
            )),
        };
        let Pending {
            id, preserve, open, ..
        } = self.library.pending.take().unwrap();
        let loaded = match result {
            Ok(loaded) => loaded,
            Err(err) => {
                tracing::warn!(error=%err, "Could not read selected session");
                self.push_toast(
                    match self.lang() {
                        Language::ZhCn => "读取会议记录失败，请刷新后重试。",
                        Language::EnUs => "Could not read this session. Refresh and try again.",
                    },
                    true,
                );
                return;
            }
        };
        let session_id = id.as_str();
        let Loaded {
            dir: session_dir,
            duration,
            slides,
            positions,
            markers,
            ascending,
        } = loaded;
        let preserve_view_state =
            preserve && self.selected_session_id.as_deref() == Some(session_id);
        let same_recording = preserve_view_state
            && self.selected_session_dir.as_ref() == Some(&session_dir)
            && self.player.as_ref().map_or(0, |p| p.duration()) == duration;
        if self.selected_session_id.as_deref() == Some(session_id)
            && self.selected_session_dir.as_ref() != Some(&session_dir)
        {
            self.thumb_textures.invalidate_session(session_id);
            self.preview.clear();
        }
        if !same_recording {
            self.player =
                (duration > 0).then(|| crate::audio::player::Player::new(&session_dir, duration));
            self.cued_slide = None;
            self.scroll_to_cue = false;
        }
        self.selected_session_id = Some(session_id.to_string());
        self.selected_session_dir = Some(session_dir);
        self.displayed_slides = slides;
        self.library.positions = positions;
        self.library.markers = markers;
        if ascending != self.sort_ascending {
            self.apply_sort();
        }

        if preserve_view_state {
            self.selected_slide_ids
                .retain(|id| self.library.positions.contains_key(id));
            if self.preview_index().is_some() {
                return;
            }
        } else {
            self.selected_slide_ids.clear();
            self.lightbox.close();
        }
        self.preview_slide_id = self.displayed_slides.first().map(|s| s.slide_id);
        self.preview.clear();
        if self.displayed_slides.is_empty() {
            self.lightbox.close();
        }
        if let Some(id) = open
            && self.library.positions.contains_key(&id)
            && self.active_tab == WorkbenchTab::Workspace
        {
            self.open_lightbox_for_slide(id);
        }
    }

    pub(super) fn preview_index(&self) -> Option<usize> {
        self.preview_slide_id
            .and_then(|id| self.library.positions.get(&id).copied())
    }

    pub(super) fn preview_slide(&self) -> Option<&SlideRecord> {
        self.displayed_slides.get(self.preview_index()?)
    }

    pub(super) fn on_slide_reappeared(
        &mut self,
        session: &str,
        id: u64,
        event: crate::ReappearanceEvent,
    ) {
        self.refresh_pending(session);
        if self.selected_session_id.as_deref() != Some(session) {
            return;
        }
        if let Some(&pos) = self.library.positions.get(&id) {
            let history = &mut self.displayed_slides[pos].reappearances;
            // A concurrent library read can already include this writer event.
            if history.last().is_none_or(|e| e.mono_ms < event.mono_ms) || !history.contains(&event)
            {
                history.push(event);
            }
        }
    }

    pub(super) fn open_lightbox_for_slide(&mut self, slide_id: u64) {
        self.preview_slide_id = Some(slide_id);

        self.lightbox.open_for_slide(slide_id);
    }

    pub(super) fn apply_sort(&mut self) {
        sort_pages(&mut self.displayed_slides, self.sort_ascending);
        self.library.positions = index_pages(&self.displayed_slides);
        self.library.markers = Markers::new(&self.displayed_slides);
    }

    pub(super) fn on_slide_captured(&mut self, session_id: &str, slide: SlideRecord) {
        if self.library.conflicts.contains(session_id) {
            return;
        }
        if self.recent_session_id.as_deref() != Some(session_id) {
            self.recent_session_id = Some(session_id.to_string());
            self.recent_slides.clear();
            let dir_name = self
                .sessions
                .iter()
                .find(|s| s.session_id == session_id)
                .map_or(session_id, |s| s.dir_name.as_str());
            let resolved = self.data_dir.join("sessions").join(dir_name);
            self.recent_session_dir = Some(resolved);
        }
        self.refresh_pending(session_id);
        self.recent_slides.retain(|s| s.slide_id != slide.slide_id);
        self.recent_slides.insert(0, slide.clone());
        self.recent_slides
            .truncate(crate::app::types::RECENT_SLIDE_LIMIT);

        if self.selected_session_id.as_deref() == Some(session_id) {
            if !self.library.positions.contains_key(&slide.slide_id) {
                let key = (slide.index, slide.slide_id);
                let pos = self.displayed_slides.partition_point(|s| {
                    if self.sort_ascending {
                        (s.index, s.slide_id) < key
                    } else {
                        (s.index, s.slide_id) > key
                    }
                });
                self.displayed_slides.insert(pos, slide.clone());
                if slide.audio_offset_ms.is_some() && self.player.is_some() {
                    self.library.markers = Markers::new(&self.displayed_slides);
                }
                for (offset, s) in self.displayed_slides[pos..].iter().enumerate() {
                    self.library.positions.insert(s.slide_id, pos + offset);
                }
            }
            if self.preview_slide_id.is_none() {
                self.preview_slide_id = Some(slide.slide_id);
            }
        }
        if let Some(sum) = self
            .sessions
            .iter_mut()
            .find(|s| s.session_id == session_id)
        {
            if self.selected_session_id.as_deref() == Some(session_id) {
                sum.slide_count = self.displayed_slides.len();
            } else {
                sum.slide_count += 1;
            }
        } else {
            self.send_cmd(UiCommand::RequestGalleryRefresh(None));
        }
    }

    pub(super) fn on_slides_deleted(&mut self, session_id: &str, slide_ids: &[u64]) {
        let del: HashSet<u64> = slide_ids.iter().copied().collect();
        self.refresh_pending(session_id);
        self.thumb_textures.invalidate(session_id, Some(&del));
        if self.recent_session_id.as_deref() == Some(session_id) {
            self.recent_slides.retain(|s| !del.contains(&s.slide_id));
            if !matches!(self.status, CaptureStatus::Idle) {
                self.active_session_slide_count = self
                    .active_session_slide_count
                    .saturating_sub(slide_ids.len());
                if let Some(bridge) = &self.bridge {
                    bridge.set_slide_count(self.active_session_slide_count);
                }
            }
        }

        if self.selected_session_id.as_deref() == Some(session_id) {
            if let Some(pos) = self.preview_index()
                && del.contains(&self.displayed_slides[pos].slide_id)
            {
                self.preview_slide_id = self.displayed_slides[pos + 1..]
                    .iter()
                    .chain(self.displayed_slides[..pos].iter().rev())
                    .find(|s| !del.contains(&s.slide_id))
                    .map(|s| s.slide_id);
                self.preview.clear();
                self.cued_slide = None;
                self.scroll_to_cue = true;
                if self.preview_slide_id.is_none() {
                    self.lightbox.close();
                }
            }
            self.displayed_slides.retain(|s| !del.contains(&s.slide_id));
            self.library.positions = index_pages(&self.displayed_slides);
            self.library.markers = Markers::new(&self.displayed_slides);
            self.selected_slide_ids.retain(|id| !del.contains(id));
        }
        if let Some(sum) = self
            .sessions
            .iter_mut()
            .find(|s| s.session_id == session_id)
        {
            sum.slide_count = sum.slide_count.saturating_sub(slide_ids.len());
        }
    }

    pub(super) fn ensure_preview_texture(&mut self) {
        let path = self.preview_slide().and_then(|slide| {
            Some(
                self.selected_session_dir
                    .as_ref()?
                    .join("slides")
                    .join(&slide.filename),
            )
        });
        if let Some(path) = path {
            self.preview.show(&self.egui_ctx, path);
        } else {
            self.preview.clear();
        }
    }
}
