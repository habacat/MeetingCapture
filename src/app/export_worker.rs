//! Serialize exports. Wait for earlier saves/deletes before reading the manifest,
//! without making the writer or the UI wait for image encoding.
use crate::app::types::{AnalysisControlCmd, WorkerContext};
use crate::config::types::{
    AppConfig, ExportSlideInput, ImageQuality, ImageResolution, Language, MeetingCaptureError,
    PdfLayoutMode, Result, UiEvent,
};
use crate::export::Exporter;
use crate::session::SessionManager;
use crossbeam_channel::{Receiver, Sender, bounded};
use std::collections::HashSet;
use std::path::PathBuf;
use std::thread::JoinHandle;

pub(super) enum Output {
    Pdf(PdfLayoutMode),
    Images,
}

pub(super) struct ExportJob {
    pub sessions: Vec<String>,
    pub selection: Option<Vec<u64>>,
    pub dest: PathBuf,
    pub output: Output,
}

struct PendingJob {
    job: ExportJob,
    checkpoint: Receiver<Option<String>>,
    resolution: ImageResolution,
    quality: ImageQuality,
}

pub(super) struct ExportQueue {
    tx: Sender<PendingJob>,
    thread: JoinHandle<()>,
}

impl ExportQueue {
    pub fn start(ctx: WorkerContext, dir: PathBuf) -> Result<Self> {
        let (tx, rx) = bounded::<PendingJob>(2);
        let thread = std::thread::Builder::new()
            .name("mc-export".into())
            .spawn(move || {
                let sessions = SessionManager::new(dir);
                for pending in rx {
                    let event = match pending.run(&sessions) {
                        Ok(page_count) => UiEvent::ExportCompleted {
                            output_path: pending.job.dest,
                            page_count,
                        },
                        Err(err) => UiEvent::ExportFailed(err.to_string()),
                    };
                    ctx.shared.emit_ui_event(&ctx.ui_event_tx, event);
                }
            })?;
        Ok(Self { tx, thread })
    }

    pub fn submit(
        &self,
        analysis: &Sender<AnalysisControlCmd>,
        job: ExportJob,
        config: &AppConfig,
    ) -> std::result::Result<(), &'static str> {
        let busy = match config.language {
            Language::ZhCn => "正在保存或导出课件，请稍后重试。",
            Language::EnUs => "Slides are being saved or exported. Try again shortly.",
        };
        let (ack, checkpoint) = bounded(1);
        analysis
            .try_send(AnalysisControlCmd::ExportCheckpoint(ack))
            .map_err(|_| busy)?;
        self.tx
            .try_send(PendingJob {
                job,
                checkpoint,
                resolution: config.image_resolution,
                quality: config.image_quality,
            })
            .map_err(|_| busy)
    }

    pub fn close(self) -> JoinHandle<()> {
        drop(self.tx);
        self.thread
    }
}

impl PendingJob {
    fn run(&self, mgr: &SessionManager) -> Result<usize> {
        let active = self.checkpoint.recv().map_err(|_| {
            MeetingCaptureError::Export("The slide writer stopped before export".into())
        })?;
        let inputs = self.job.inputs(mgr, active)?;
        match self.job.output {
            Output::Pdf(layout) => Exporter::export_pdf_with_options(
                &inputs,
                &self.job.dest,
                layout,
                self.resolution,
                self.quality,
            ),
            Output::Images => Exporter::export_images_with_options(
                &inputs,
                &self.job.dest,
                self.resolution,
                self.quality,
            ),
        }
    }
}

impl ExportJob {
    fn inputs(
        &self,
        mgr: &SessionManager,
        active: Option<String>,
    ) -> Result<Vec<ExportSlideInput>> {
        let latest = if self.sessions.is_empty() || self.sessions.iter().any(|id| id == "active") {
            match active {
                Some(id) => Some(id),
                None => mgr
                    .list_sessions()?
                    .into_iter()
                    .find(|s| s.slide_count > 0)
                    .map(|s| s.session_id),
            }
        } else {
            None
        };
        let selected = self
            .selection
            .as_ref()
            .map(|ids| ids.iter().copied().collect::<HashSet<_>>());
        let mut inputs = Vec::new();
        let mut append = |id: &str| -> Result<()> {
            let id = if id == "active" {
                latest.as_deref().ok_or_else(|| {
                    MeetingCaptureError::Export("No captured slides available".into())
                })?
            } else {
                id
            };
            let (dir, manifest) = mgr.load_session_with_dir(id)?;
            let slides = dir.join("slides");
            // Keep capture order, including when a selection came from a HashSet.
            for slide in manifest.slides {
                if selected
                    .as_ref()
                    .is_none_or(|ids| ids.contains(&slide.slide_id))
                {
                    inputs.push(ExportSlideInput {
                        image_path: slides.join(slide.filename),
                        title: Some(format!("{}_{:04}", manifest.meeting_name, slide.index)),
                    });
                }
            }
            Ok(())
        };
        if self.sessions.is_empty() {
            append("active")?;
        } else {
            for id in &self.sessions {
                append(id)?;
            }
        }
        Ok(inputs)
    }
}
