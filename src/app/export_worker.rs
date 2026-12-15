//! Serialize exports. Wait for earlier saves/deletes before reading the manifest,
//! without making the writer or the UI wait for image encoding.
use crate::app::types::{AnalysisControlCmd, WorkerContext};
use crate::config::types::{
    AppConfig, ExportSlideInput, ImageQuality, ImageResolution, Language, MeetingCaptureError,
    PdfLayoutMode, Result, UiEvent,
};
use crate::export::Exporter;
use crate::session::{SessionDirectories, SessionManager};
use crossbeam_channel::{Receiver, SendTimeoutError, Sender, bounded};
use std::collections::HashSet;
use std::path::PathBuf;
use std::thread::JoinHandle;
use std::time::Duration;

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
                    deliver_result(&ctx, event);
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
        // This queue has one producer. Reject overflow before adding useless
        // checkpoint traffic to the analysis and writer command queues.
        if self.tx.is_full() {
            return Err(busy);
        }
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

/// Only the export worker may wait for a result slot. The writer and analysis
/// never depend on it. A closing workbench no longer needs a completion dialog.
fn deliver_result(ctx: &WorkerContext, mut event: UiEvent) {
    loop {
        match ctx
            .ui_event_tx
            .send_timeout(event, Duration::from_millis(50))
        {
            Ok(()) => {
                ctx.shared.notify_ui();
                return;
            }
            Err(SendTimeoutError::Timeout(retry)) if !ctx.shared.is_shutdown_requested() => {
                ctx.shared.notify_ui();
                event = retry;
            }
            Err(_) => return,
        }
    }
}

#[test]
fn export_result_survives_a_full_queue_and_shutdown_cancels_delivery() {
    use crate::app::{SharedRuntimeState, UiWake};
    use crate::diagnostics::MetricsTracker;
    use std::sync::Arc;
    let (tx, events) = bounded(1);
    let ctx = WorkerContext {
        shared: Arc::new(SharedRuntimeState::new()),
        metrics: Arc::new(MetricsTracker::new()),
        ui_event_tx: tx,
    };
    ctx.ui_event_tx.send(UiEvent::SessionStarted).unwrap();
    let result = UiEvent::ExportFailed("full disk".into());
    let timeout = Duration::from_secs(3);
    #[derive(Debug)]
    struct Wake(Sender<()>);
    impl UiWake for Wake {
        fn notify(&self) {
            let _ = self.0.try_send(());
        }
    }
    let (wake, woken) = bounded(1);
    ctx.shared.set_notifier(Wake(wake));
    std::thread::scope(|scope| {
        let pending = scope.spawn(|| deliver_result(&ctx, result.clone()));
        woken.recv_timeout(timeout).unwrap();
        assert_eq!(
            events.recv_timeout(timeout).unwrap(),
            UiEvent::SessionStarted
        );
        assert_eq!(events.recv_timeout(timeout).unwrap(), result);
        pending.join().unwrap();
        ctx.ui_event_tx.send(UiEvent::SessionStarted).unwrap();
        ctx.shared.request_shutdown();
        deliver_result(&ctx, result.clone());
        assert_eq!(events.try_recv().unwrap(), UiEvent::SessionStarted);
        assert!(events.is_empty());
    });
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
        // Resolve all folder names in a single pass, even if every directory
        // has been renamed. Each selected manifest is rechecked on open.
        let list = mgr.list_sessions()?;
        let latest = active
            .filter(|id| {
                list.iter()
                    .any(|s| s.session_id == *id && s.slide_count > 0)
            })
            .or_else(|| {
                list.iter()
                    .find(|s| s.slide_count > 0)
                    .map(|s| s.session_id.clone())
            });
        let directories = SessionDirectories::from_list(&list);
        let selected = self
            .selection
            .as_ref()
            .map(|ids| ids.iter().copied().collect::<HashSet<_>>());
        let mut inputs = Vec::new();
        let mut included = HashSet::new();
        let mut append = |id: &str| -> Result<()> {
            let id = if id == "active" {
                latest.as_deref().ok_or_else(|| {
                    MeetingCaptureError::Export("No captured slides available".into())
                })?
            } else {
                id
            };
            if !included.insert(id.to_string()) {
                return Ok(());
            }
            let (dir, manifest) = mgr.load_listed_session(id, directories.unique(id)?)?;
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

#[test]
fn merged_exports_resolve_renamed_directories_once_and_refuse_ambiguous_copies() {
    use crate::{AppKind, NormalizedRoi, PixelFormat, RawImageFrame, SlideRecord};
    let root = std::env::temp_dir().join(format!(
        "mc-merged-{}-{}",
        std::process::id(),
        chrono::Utc::now().timestamp_micros()
    ));
    let mut mgr = SessionManager::new(&root);
    let mut ids = Vec::new();
    for i in 0..4 {
        let session = mgr
            .create_session(
                format!("meeting{i}"),
                AppKind::Unknown,
                NormalizedRoi::full(),
            )
            .unwrap();
        if i < 3 {
            mgr.append_slide(
                SlideRecord {
                    slide_id: 1,
                    ..Default::default()
                },
                &RawImageFrame {
                    width: 2,
                    height: 2,
                    format: PixelFormat::Rgba8,
                    data: vec![255; 16],
                },
            )
            .unwrap();
        }
        mgr.complete_active_session().unwrap();
        std::fs::rename(
            &session.session_dir,
            mgr.sessions_dir().join(format!("moved{i}")),
        )
        .unwrap();
        ids.push(session.manifest.session_id);
    }
    let mut job = ExportJob {
        sessions: vec![
            ids[1].clone(),
            ids[0].clone(),
            ids[1].clone(),
            ids[2].clone(),
        ],
        selection: None,
        dest: root.join("unused.pdf"),
        output: Output::Pdf(PdfLayoutMode::OriginalAspect),
    };
    let inputs = job.inputs(&mgr, None).unwrap();
    assert_eq!(inputs.len(), 3);
    for (slide, i) in inputs.iter().zip([1, 0, 2]) {
        assert!(
            slide
                .image_path
                .ends_with(format!("moved{i}/slides/slide_0001.png"))
        );
    }
    job.sessions.clear();
    assert_eq!(job.inputs(&mgr, Some(ids[3].clone())).unwrap().len(), 1);
    let backup = mgr.sessions_dir().join(&ids[0]);
    std::fs::create_dir(&backup).unwrap();
    std::fs::copy(
        mgr.sessions_dir().join("moved0/session.json"),
        backup.join("session.json"),
    )
    .unwrap();
    job.sessions = vec![ids[0].clone()];
    assert!(job.inputs(&mgr, None).is_err());
    assert!(mgr.delete_session(&ids[0]).is_err());
    assert!(mgr.delete_slides(&ids[0], &[1]).is_err());
    assert!(backup.join("session.json").exists());
    assert!(
        mgr.sessions_dir()
            .join("moved0/slides/slide_0001.png")
            .exists()
    );
    std::fs::remove_dir_all(root).unwrap();
}
