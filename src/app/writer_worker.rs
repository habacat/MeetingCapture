use crate::app::types::{AnalysisControlCmd, RECENT_SLIDE_LIMIT, SaveSlideTask, WorkerContext};
use crate::audio::{Recorder, RecordingEvent};
use crate::capture::monotonic_ms;
use crate::config::types::{
    ImageQuality, ImageResolution, MeetingCaptureError, Result, SessionSummary, SlideRecord,
    UiEvent,
};
use crate::session::{AudioTrack, SessionDirectories, SessionManager};
use crate::{AudioMode, Language};
use crossbeam_channel::{Receiver, Sender};
use std::path::PathBuf;

pub fn spawn_writer_thread(
    ctx: WorkerContext,
    data_dir: PathBuf,
    writer_rx: Receiver<SaveSlideTask>,
    analysis_ctrl_tx: Sender<AnalysisControlCmd>,
    initial_resolution: ImageResolution,
    initial_quality: ImageQuality,
) -> Result<std::thread::JoinHandle<()>> {
    std::thread::Builder::new()
        .name("mc-writer".into())
        .spawn(move || {
            let mut writer = SessionWriter {
                ctx,
                sessions: SessionManager::new(data_dir),
                analysis: analysis_ctrl_tx,
                generation: None,
                recent_session: None,
                recording: None,
                resolution: initial_resolution,
                quality: initial_quality,
            };
            for task in writer_rx {
                if matches!(task, SaveSlideTask::Shutdown) {
                    break;
                }
                if let Err(err) = writer.handle(task) {
                    writer.report(err);
                }
            }
            if let Err(err) = writer.complete() {
                writer.report(err);
            }
        })
        .map_err(|e| MeetingCaptureError::Session(format!("Failed to spawn mc-writer thread: {e}")))
}

/// The writer alone owns the mutable session and its on-disk index. A generation
/// becomes writable only after its initial manifest is durable.
struct SessionWriter {
    ctx: WorkerContext,
    sessions: SessionManager,
    analysis: Sender<AnalysisControlCmd>,
    generation: Option<u64>,
    // The workbench keeps this session's recent strip after capture stops.
    recent_session: Option<String>,
    recording: Option<Recorder>,
    resolution: ImageResolution,
    quality: ImageQuality,
}

impl SessionWriter {
    fn emit(&self, event: UiEvent) {
        self.ctx.shared.emit_ui_event(&self.ctx.ui_event_tx, event);
    }

    fn report(&self, err: MeetingCaptureError) {
        tracing::error!(error = %err, "Session operation failed");
        self.emit(UiEvent::Notification {
            title: String::new(),
            message: err.to_string(),
            is_error: true,
        });
    }

    fn refresh(&mut self) -> Result<()> {
        let summaries = self.sessions.list_sessions()?;
        self.emit(UiEvent::SessionsUpdated(summaries));
        Ok(())
    }

    fn recent_snapshot(&self, sessions: &[SessionSummary]) -> Option<(String, Vec<SlideRecord>)> {
        let id = self.recent_session.as_ref()?;
        let dir = SessionDirectories::from_list(sessions).unique(id).ok()?;
        let saved;
        let manifest = if let Some(active) = self.sessions.active_session() {
            &active.manifest
        } else {
            // A delete or stop may already be ahead of the rescan in the FIFO.
            saved = self.sessions.load_listed_session(id, dir).ok()?.1;
            &saved
        };
        let slides = manifest
            .slides
            .iter()
            .rev()
            .take(RECENT_SLIDE_LIMIT)
            .cloned()
            .collect();
        Some((id.clone(), slides))
    }

    fn complete(&mut self) -> Result<()> {
        self.generation = None;
        if let Some(recording) = self.recording.as_mut() {
            let (source, duration_ms) = recording.finish();
            self.sessions.complete_with_audio(
                Some(AudioTrack {
                    source,
                    duration_ms,
                }),
                |timestamp| recording.marker(timestamp),
            )?;
            self.recording = None;
        } else {
            self.sessions.complete_active_session()?;
        }
        self.ctx.shared.set_active_session_id(None);
        Ok(())
    }

    fn start_recording(
        &mut self,
        generation: u64,
        dir: PathBuf,
        mode: AudioMode,
        language: Language,
    ) -> Result<()> {
        if mode == AudioMode::Off {
            return Ok(());
        }
        let shared = self.ctx.shared.clone();
        let ctx = self.ctx.clone();
        self.recording = Some(Recorder::start(
            dir,
            mode,
            move || shared.poll_audio_gate(generation),
            move |event| {
                let ev = match event {
                    RecordingEvent::Mode(mode) => UiEvent::RecordingChanged(mode),
                    RecordingEvent::MicrophoneUnavailable | RecordingEvent::Failed => {
                        let message = match (language, event) {
                            (Language::ZhCn, RecordingEvent::MicrophoneUnavailable) => {
                                "麦克风不可用，正在录制系统声音。"
                            }
                            (Language::EnUs, RecordingEvent::MicrophoneUnavailable) => {
                                "Microphone unavailable. Recording system audio only."
                            }
                            (Language::ZhCn, _) => {
                                "录音失败，截图仍会保存。请检查声音设备和剩余磁盘空间。"
                            }
                            (Language::EnUs, _) => {
                                "Audio failed. Slides are still being saved. Check audio devices and disk space."
                            }
                        };
                        UiEvent::Notification {
                            title: String::new(),
                            message: message.into(),
                            is_error: true,
                        }
                    }
                };
                ctx.shared
                    .emit_event_for_generation(generation, &ctx.ui_event_tx, ev);
            },
        )?);
        Ok(())
    }

    fn handle(&mut self, task: SaveSlideTask) -> Result<()> {
        match task {
            SaveSlideTask::CreateSession {
                generation,
                meeting_name,
                app_kind,
                roi,
                audio,
                language,
            } => {
                let created = self.complete().and_then(|()| {
                    self.sessions
                        .create_session_with_audio(meeting_name, app_kind, roi, audio)
                });
                match created {
                    Ok(active) => {
                        self.generation = Some(generation);
                        self.recent_session = Some(active.manifest.session_id.clone());
                        self.ctx.shared.emit_event_for_generation(
                            generation,
                            &self.ctx.ui_event_tx,
                            UiEvent::SessionStarted,
                        );
                        self.ctx
                            .shared
                            .set_active_session_id(Some(active.manifest.session_id));
                        if let Err(err) =
                            self.start_recording(generation, active.session_dir, audio, language)
                        {
                            self.report(err);
                        }
                        self.refresh()?;
                    }
                    Err(err) => {
                        if self.ctx.shared.fail_generation(
                            generation,
                            &self.ctx.ui_event_tx,
                            err.to_string(),
                        ) {
                            let _ = self
                                .analysis
                                .try_send(AnalysisControlCmd::StopSessionForGeneration(generation));
                        }
                        return Err(err);
                    }
                }
            }
            SaveSlideTask::SaveNewSlide {
                generation,
                mut record,
                frame,
            } => {
                if self.generation != Some(generation) || generation == 0 {
                    return Ok(());
                }
                let slide_id = record.slide_id;
                let started = record.captured_mono_ms;
                record.audio_offset_ms = self.recording.as_ref().and_then(|r| r.marker(started));
                if let Err(err) = self.sessions.append_slide_with_options(
                    record,
                    &frame,
                    self.resolution,
                    self.quality,
                ) {
                    self.ctx
                        .shared
                        .invalidate_slides(generation, vec![slide_id], true);
                    return Err(err);
                }
                self.ctx
                    .metrics
                    .record_slide_captured(monotonic_ms().saturating_sub(started));
                if let Some(active) = self.sessions.active_session()
                    && let Some(slide) = active.manifest.slides.last()
                {
                    self.emit(UiEvent::SlideCaptured {
                        session_id: active.manifest.session_id.clone(),
                        slide: slide.clone(),
                    });
                }
            }
            SaveSlideTask::RecordReappearance {
                generation,
                slide_id,
                event,
            } => {
                if generation != 0 && self.generation == Some(generation) {
                    self.sessions.record_reappearance(slide_id, event.clone())?;
                    if let Some(id) = self.sessions.active_session_id() {
                        self.emit(UiEvent::SlideReappeared {
                            session_id: id.to_owned(),
                            slide_id,
                            event,
                        });
                    }
                }
            }
            SaveSlideTask::DeleteSlides {
                session_id,
                slide_ids,
            } => {
                let deleted = self.sessions.delete_slides(&session_id, &slide_ids)?;
                if !deleted.is_empty() {
                    if self.sessions.active_session_id() == Some(&session_id)
                        && let Some(generation) = self.generation
                    {
                        self.ctx
                            .shared
                            .invalidate_slides(generation, deleted.clone(), false);
                    }
                    self.emit(UiEvent::SlidesDeleted {
                        session_id,
                        slide_ids: deleted,
                    });
                    self.refresh()?;
                }
            }
            SaveSlideTask::DeleteSession { session_id } => {
                self.sessions.delete_session(&session_id)?;
                self.emit(UiEvent::SessionDeleted { session_id });
                self.refresh()?;
            }
            SaveSlideTask::CleanEmptySessions => {
                let count = self.sessions.clean_empty_sessions()?;
                self.emit(UiEvent::EmptySessionsCleaned { count });
                self.refresh()?;
            }
            SaveSlideTask::RecoverAndListSessions => {
                let summaries = self.sessions.recover_and_list_sessions()?;
                self.emit(UiEvent::SessionsUpdated(summaries));
            }
            SaveSlideTask::ReconcileGallery => {
                let sessions = self.sessions.list_sessions()?;
                let recent = self.recent_snapshot(&sessions);
                self.emit(UiEvent::GalleryReconciled { sessions, recent });
            }
            SaveSlideTask::LatestExportable(reply) => {
                let result = self.sessions.list_sessions().and_then(|list| {
                    let Some(latest) = list.iter().find(|s| s.slide_count > 0) else {
                        return Ok(None);
                    };
                    SessionDirectories::from_list(&list).unique(&latest.session_id)?;
                    Ok(Some(latest.session_id.clone()))
                });
                let _ = reply.try_send(result);
                self.ctx.shared.notify_ui();
            }
            SaveSlideTask::ResolveFolder { session_id, reply } => {
                let _ = reply.try_send(self.sessions.folder_to_open(session_id.as_deref()));
                self.ctx.shared.notify_ui();
            }
            SaveSlideTask::RefreshSessions => self.refresh()?,
            SaveSlideTask::ExportCheckpoint(ack) => {
                let _ = ack.try_send(self.sessions.active_session_id().map(str::to_owned));
            }
            SaveSlideTask::UpdateImageOptions {
                resolution,
                quality,
            } => {
                self.resolution = resolution;
                self.quality = quality;
            }
            SaveSlideTask::CompleteActiveSession => {
                self.complete()?;
                self.refresh()?;
            }
            SaveSlideTask::Shutdown => {}
        }
        Ok(())
    }
}
