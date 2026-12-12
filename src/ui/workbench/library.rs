use super::*;

impl SharedState {
    fn clear_selection(&mut self) {
        self.player = None;
        self.cued_slide = None;
        self.scroll_to_cue = false;
        self.selected_session_id = None;
        self.selected_session_dir = None;
        self.displayed_slides.clear();
        self.selected_slide_ids.clear();
        self.preview_slide_id = None;
        self.preview.clear();
        self.lightbox.close();
    }

    pub(super) fn reload_sessions(&mut self, sessions: Vec<SessionSummary>) {
        let force_reload = self.force_reload_gallery;
        self.force_reload_gallery = false;

        let new_ids: HashSet<&str> = sessions.iter().map(|s| s.session_id.as_str()).collect();
        let removed_ids: Vec<String> = self
            .sessions
            .iter()
            .filter(|old| !new_ids.contains(old.session_id.as_str()))
            .map(|old| old.session_id.clone())
            .collect();
        for removed in &removed_ids {
            self.thumb_byte_cache.invalidate_session(removed);
            self.thumb_textures.invalidate_session(removed);
        }

        self.sessions = sessions;
        if self
            .selected_session_id
            .as_ref()
            .is_some_and(|id| removed_ids.contains(id))
        {
            self.clear_selection();
        }

        if let Some(rid) = self.recent_session_id.clone() {
            if let Some(rsum) = self.sessions.iter().find(|s| s.session_id == rid) {
                self.recent_session_dir = Some(self.data_dir.join("sessions").join(&rsum.dir_name));
            } else {
                self.thumb_byte_cache.invalidate_session(&rid);
                self.thumb_textures.invalidate_session(&rid);
                self.recent_session_id = None;
                self.recent_session_dir = None;
                self.recent_slides.clear();
            }
        }

        let prev_selected = self.selected_session_id.clone();
        let target_id = prev_selected
            .clone()
            .filter(|id| self.sessions.iter().any(|s| &s.session_id == id))
            .or_else(|| self.sessions.first().map(|s| s.session_id.clone()));

        if let Some(sid) = target_id {
            if prev_selected.as_deref() == Some(sid.as_str()) {
                // Keep user's active Gallery multi-select & preview undisturbed during background updates!
                if let Some(sum) = self.sessions.iter().find(|s| s.session_id == sid) {
                    let resolved_dir = self.data_dir.join("sessions").join(&sum.dir_name);
                    self.selected_session_dir = Some(resolved_dir);
                    let loaded_duration = self.player.as_ref().map_or(0, |p| p.duration());
                    if force_reload
                        || sum.slide_count != self.displayed_slides.len()
                        || loaded_duration != sum.audio_duration_ms
                    {
                        self.load_session_slides_with_mode(&sid, true);
                    }
                }
            } else {
                self.load_session_slides_with_mode(&sid, false);
            }
        } else {
            self.clear_selection();
        }
    }

    pub(super) fn load_session_slides(&mut self, session_id: &str) -> bool {
        self.load_session_slides_with_mode(session_id, false)
    }

    pub(super) fn load_session_slides_with_mode(
        &mut self,
        session_id: &str,
        preserve_view_state: bool,
    ) -> bool {
        let (session_dir, manifest) =
            match SessionManager::new(&self.data_dir).load_session_with_dir(session_id) {
                Ok(loaded) => loaded,
                Err(err) => {
                    tracing::warn!(error = %err, "Could not read selected session");
                    let message = match self.lang() {
                        Language::ZhCn => "读取会议记录失败，请刷新后重试。",
                        Language::EnUs => "Could not read this session. Refresh and try again.",
                    };
                    self.push_toast(message, true);
                    return false;
                }
            };
        let duration = manifest.audio.map_or(0, |a| a.duration_ms);
        let same_recording = preserve_view_state
            && self.selected_session_id.as_deref() == Some(session_id)
            && self.selected_session_dir.as_ref() == Some(&session_dir)
            && self.player.as_ref().map_or(0, |p| p.duration()) == duration;
        if !same_recording {
            self.player =
                (duration > 0).then(|| crate::audio::player::Player::new(&session_dir, duration));
            self.cued_slide = None;
            self.scroll_to_cue = false;
        }
        let slides = manifest.slides;

        self.selected_session_id = Some(session_id.to_string());
        self.selected_session_dir = Some(session_dir);
        self.displayed_slides = slides;
        self.apply_sort();

        if preserve_view_state {
            let valid_ids: HashSet<u64> =
                self.displayed_slides.iter().map(|s| s.slide_id).collect();
            self.selected_slide_ids.retain(|id| valid_ids.contains(id));
            if let Some(pid) = self.preview_slide_id
                && valid_ids.contains(&pid)
            {
                // Preserve existing preview_slide_id and preview_texture.
                return true;
            }
        } else {
            self.selected_slide_ids.clear();
        }

        self.preview_slide_id = self.displayed_slides.first().map(|s| s.slide_id);

        self.preview.clear();
        if self.displayed_slides.is_empty() {
            self.lightbox.close();
        }
        true
    }

    pub(super) fn open_lightbox_for_slide(&mut self, slide_id: u64) {
        self.preview_slide_id = Some(slide_id);

        self.lightbox.open_for_slide(slide_id);
    }

    pub(super) fn apply_sort(&mut self) {
        if self.sort_ascending {
            self.displayed_slides.sort_by_key(|s| (s.index, s.slide_id));
        } else {
            self.displayed_slides
                .sort_by_key(|s| std::cmp::Reverse((s.index, s.slide_id)));
        }
    }

    pub(super) fn on_slide_captured(&mut self, session_id: &str, slide: SlideRecord) {
        if self.recent_session_id.as_deref() != Some(session_id) {
            self.recent_session_id = Some(session_id.to_string());
            self.recent_slides.clear();
            let resolved = SessionManager::new(&self.data_dir)
                .resolve_session_dir(session_id)
                .unwrap_or_else(|_| {
                    let dir_name = self
                        .sessions
                        .iter()
                        .find(|s| s.session_id == session_id)
                        .map(|s| s.dir_name.clone())
                        .unwrap_or_else(|| session_id.to_string());
                    self.data_dir.join("sessions").join(dir_name)
                });
            self.recent_session_dir = Some(resolved);
        }
        self.recent_slides.insert(0, slide.clone());
        if self.recent_slides.len() > 12 {
            self.recent_slides.truncate(12);
        }

        if self.selected_session_id.as_deref() == Some(session_id) {
            if !self
                .displayed_slides
                .iter()
                .any(|s| s.slide_id == slide.slide_id)
            {
                self.displayed_slides.push(slide.clone());
                self.apply_sort();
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
            sum.slide_count += 1;
        } else {
            self.send_cmd(UiCommand::RequestGalleryRefresh(None));
        }
    }

    pub(super) fn on_slides_deleted(&mut self, session_id: &str, slide_ids: &[u64]) {
        let del: HashSet<u64> = slide_ids.iter().copied().collect();
        for &id in slide_ids {
            self.thumb_byte_cache.invalidate_for_session(session_id, id);
            self.thumb_textures.invalidate_for_session(session_id, id);
        }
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
            self.displayed_slides.retain(|s| !del.contains(&s.slide_id));
            self.selected_slide_ids.retain(|id| !del.contains(id));
            if self.preview_slide_id.is_some_and(|pid| del.contains(&pid)) {
                self.preview_slide_id = self.displayed_slides.first().map(|s| s.slide_id);

                self.preview.clear();
            }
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
        let path = self.preview_slide_id.and_then(|id| {
            let slide = self.displayed_slides.iter().find(|s| s.slide_id == id)?;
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
