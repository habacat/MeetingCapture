use super::mixer::Mixer;
use super::wasapi::{Endpoint, counter};
use super::wave::Wave;
use crate::AudioMode;
use crate::capture::{RoInitGuard, monotonic_ms};
use std::path::PathBuf;
use std::sync::{Arc, Mutex};
use std::thread::JoinHandle;
use std::time::Duration;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Gate {
    Run,
    Pause,
    Stop,
}

pub enum RecordingEvent {
    Mode(AudioMode),
    MicrophoneUnavailable,
    Failed,
}

#[derive(Default)]
struct Timeline {
    spans: Vec<Span>,
    duration_ms: u64,
    source: AudioMode,
}

struct Span {
    start: u64,
    offset: u64,
    end: Option<u64>,
}

impl Timeline {
    fn begin(&mut self, now: u64, source: AudioMode) {
        self.spans.push(Span {
            start: now,
            offset: self.duration_ms,
            end: None,
        });
        if self.source != AudioMode::SystemAndMic {
            self.source = source;
        }
    }

    fn end(&mut self, duration_ms: u64) {
        self.duration_ms = duration_ms;
        if let Some(span) = self.spans.last_mut() {
            span.end = Some(
                span.start
                    .saturating_add(duration_ms.saturating_sub(span.offset)),
            );
        }
    }

    fn marker(&self, timestamp: u64) -> Option<u64> {
        let idx = self.spans.partition_point(|s| s.start <= timestamp);
        if idx == 0 {
            // The first WGC frame can precede endpoint initialization by a few ms.
            return self
                .spans
                .first()
                .filter(|s| s.start.saturating_sub(timestamp) < 2000)
                .map(|_| 0);
        }
        let span = &self.spans[idx - 1];
        if span.end.is_some_and(|end| timestamp >= end) {
            return None;
        }
        Some(span.offset + timestamp - span.start)
    }
}

pub struct Recorder {
    timeline: Arc<Mutex<Timeline>>,
    stop: crossbeam_channel::Sender<()>,
    worker: Option<JoinHandle<()>>,
}

type RecordingResult<T> = std::result::Result<T, Box<dyn std::error::Error>>;

trait Input {
    fn source(&self) -> AudioMode;
    fn read(&mut self, origin: u64, mix: &mut Mixer) -> RecordingResult<()>;
}

struct Devices {
    output: Endpoint,
    microphone: Option<Endpoint>,
}

impl Devices {
    fn open(mode: AudioMode) -> RecordingResult<Self> {
        let output = Endpoint::open(false)?;
        let microphone = if mode == AudioMode::SystemAndMic {
            Endpoint::open(true)
                .and_then(|input| {
                    input.start()?;
                    Ok(input)
                })
                .map_err(|err| tracing::warn!(error=%err, "Microphone unavailable"))
                .ok()
        } else {
            None
        };
        output.start()?;
        Ok(Self { output, microphone })
    }
}

impl Input for Devices {
    fn source(&self) -> AudioMode {
        if self.microphone.is_some() {
            AudioMode::SystemAndMic
        } else {
            AudioMode::System
        }
    }

    fn read(&mut self, origin: u64, mix: &mut Mixer) -> RecordingResult<()> {
        self.output.read(origin, mix)?;
        if let Some(input) = &self.microphone
            && let Err(err) = input.read(origin, mix)
        {
            tracing::warn!(error=%err, "Microphone disconnected");
            self.microphone = None;
        }
        Ok(())
    }
}

struct RecordingThread<G, N> {
    timeline: Arc<Mutex<Timeline>>,
    stop: crossbeam_channel::Receiver<()>,
    requested: AudioMode,
    gate: G,
    notify: N,
}

impl<G: Fn() -> Gate, N: Fn(RecordingEvent)> RecordingThread<G, N> {
    fn wait(&self, ms: u64) -> Gate {
        match self.stop.recv_timeout(Duration::from_millis(ms)) {
            Err(crossbeam_channel::RecvTimeoutError::Timeout) => (self.gate)(),
            _ => Gate::Stop,
        }
    }

    fn run<I: Input>(
        &self,
        dir: PathBuf,
        open: impl Fn(AudioMode) -> RecordingResult<I>,
    ) -> RecordingResult<()> {
        let _com = RoInitGuard::new()?;
        let mut wave = None;
        loop {
            match self.wait(15) {
                Gate::Stop => break,
                Gate::Pause => continue,
                Gate::Run => {}
            }
            let mut devices = open(self.requested)?;
            match self.wait(0) {
                Gate::Stop => break,
                Gate::Pause => continue,
                Gate::Run => {}
            }
            let origin = counter()?;
            let start = monotonic_ms();
            let file = match wave.as_mut() {
                Some(file) => file,
                None => wave.insert(Wave::create(&dir)?),
            };
            let source = devices.source();
            self.timeline.lock().unwrap().begin(start, source);
            (self.notify)(RecordingEvent::Mode(source));
            if self.requested != source {
                (self.notify)(RecordingEvent::MicrophoneUnavailable);
            }

            let outcome = self.segment(&mut devices, file, origin, start);
            // Stop both endpoints before flushing the file or waiting for resume.
            drop(devices);
            self.timeline.lock().unwrap().end(file.duration_ms());
            (self.notify)(RecordingEvent::Mode(AudioMode::Off));
            file.flush_header()?;
            if outcome? == Gate::Stop {
                break;
            }
        }
        Ok(())
    }

    fn segment(
        &self,
        input: &mut impl Input,
        file: &mut Wave,
        origin: u64,
        start: u64,
    ) -> RecordingResult<Gate> {
        const PACKET_LAG_MS: u64 = 160;
        let mut mix = Mixer::default();
        let mut previous = 0;
        loop {
            let gate = self.wait(12);
            let elapsed = monotonic_ms().saturating_sub(start);
            if gate != Gate::Run || elapsed.saturating_sub(previous) > 3000 {
                // End at the last confirmed running poll. Don't persist sound
                // from after a pause/stop or fill a sleep interval with silence.
                file.append(mix.drain_until(previous))?;
                return Ok(gate);
            }
            previous = elapsed;
            let before = input.source();
            input.read(origin, &mut mix)?;
            if before != input.source() {
                (self.notify)(RecordingEvent::Mode(input.source()));
                (self.notify)(RecordingEvent::MicrophoneUnavailable);
            }
            file.append(mix.drain_until(elapsed.saturating_sub(PACKET_LAG_MS)))?;
        }
    }
}

impl Recorder {
    pub fn start(
        dir: PathBuf,
        mode: AudioMode,
        gate: impl Fn() -> Gate + Send + 'static,
        notify: impl Fn(RecordingEvent) + Send + 'static,
    ) -> std::io::Result<Self> {
        Self::start_with(dir, mode, gate, notify, Devices::open)
    }

    fn start_with<I: Input>(
        dir: PathBuf,
        mode: AudioMode,
        gate: impl Fn() -> Gate + Send + 'static,
        notify: impl Fn(RecordingEvent) + Send + 'static,
        open: impl Fn(AudioMode) -> RecordingResult<I> + Send + 'static,
    ) -> std::io::Result<Self> {
        if mode == AudioMode::Off {
            return Err(std::io::Error::other("Recording disabled"));
        }
        let (stop, rx) = crossbeam_channel::bounded(1);
        let timeline = Arc::new(Mutex::new(Timeline::default()));
        let task = RecordingThread {
            timeline: timeline.clone(),
            stop: rx,
            requested: mode,
            gate,
            notify,
        };
        let worker = std::thread::Builder::new()
            .name("mc-audio".into())
            .spawn(move || {
                if let Err(err) = task.run(dir, open) {
                    tracing::error!(error=%err,"Audio recording failed");
                    (task.notify)(RecordingEvent::Failed);
                }
            })?;
        Ok(Self {
            timeline,
            stop,
            worker: Some(worker),
        })
    }

    pub fn marker(&self, timestamp: u64) -> Option<u64> {
        self.timeline.lock().ok()?.marker(timestamp)
    }

    pub fn finish(&mut self) -> (AudioMode, u64) {
        let _ = self.stop.try_send(());
        if let Some(worker) = self.worker.take()
            && worker.join().is_err()
        {
            tracing::error!("Audio worker panicked");
        }
        let clock = self.timeline.lock().unwrap_or_else(|e| e.into_inner());
        (clock.source, clock.duration_ms)
    }
}

impl Drop for Recorder {
    fn drop(&mut self) {
        self.finish();
    }
}

#[test]
fn markers_use_frame_time_and_skip_paused_intervals() {
    let mut timeline = Timeline::default();
    assert_eq!(timeline.marker(20), None);
    timeline.begin(1000, AudioMode::System);
    assert_eq!(timeline.marker(910), Some(0));
    assert_eq!(timeline.marker(1750), Some(750));
    timeline.end(1300);
    timeline.begin(15000, AudioMode::SystemAndMic);
    timeline.end(2500);
    assert_eq!(timeline.marker(1750), Some(750));
    assert_eq!(timeline.marker(6500), None);
    assert_eq!(timeline.marker(15225), Some(1525));
    assert_eq!(timeline.marker(16200), None);
}

#[test]
fn synthetic_record_pause_resume_reopen_delete_pages_and_keep_audio() {
    use crate::audio::AUDIO_FILE;
    use crate::session::{AudioTrack, SessionManager};
    use crate::{AppKind, NormalizedRoi, PixelFormat, RawImageFrame, SlideRecord};
    use std::sync::atomic::{AtomicBool, Ordering};
    struct Synthetic;
    impl Input for Synthetic {
        fn source(&self) -> AudioMode {
            AudioMode::SystemAndMic
        }
        fn read(&mut self, origin: u64, mix: &mut Mixer) -> RecordingResult<()> {
            let start = ((counter()?.saturating_sub(origin) as u128) * 16_000 / 10_000_000) as i64;
            mix.insert(start, &[700; 128]);
            mix.insert(start, &[300; 128]);
            Ok(())
        }
    }
    let root = std::env::temp_dir().join(format!(
        "mc-mix-{}-{}",
        std::process::id(),
        chrono::Utc::now().timestamp_micros()
    ));
    let mut mgr = SessionManager::new(&root);
    let active = mgr
        .create_session("Audio", AppKind::Unknown, NormalizedRoi::full())
        .unwrap();
    let paused = Arc::new(AtomicBool::new(false));
    let flag = paused.clone();
    let (tx, rx) = crossbeam_channel::unbounded();
    let mut rec = Recorder::start_with(
        active.session_dir.clone(),
        AudioMode::SystemAndMic,
        move || {
            if flag.load(Ordering::SeqCst) {
                Gate::Pause
            } else {
                Gate::Run
            }
        },
        move |ev| {
            if let RecordingEvent::Mode(m) = ev {
                tx.send(m).unwrap();
            }
        },
        |_| Ok(Synthetic),
    )
    .unwrap();
    let mode = || rx.recv_timeout(Duration::from_secs(3)).unwrap();
    assert_eq!(mode(), AudioMode::SystemAndMic);
    std::thread::sleep(Duration::from_millis(55));
    let first = monotonic_ms();
    std::thread::sleep(Duration::from_millis(35));
    paused.store(true, Ordering::SeqCst);
    assert_eq!(mode(), AudioMode::Off);
    std::thread::sleep(Duration::from_millis(80));
    let middle = monotonic_ms();
    std::thread::sleep(Duration::from_millis(80));
    paused.store(false, Ordering::SeqCst);
    assert_eq!(mode(), AudioMode::SystemAndMic);
    std::thread::sleep(Duration::from_millis(60));
    let second = monotonic_ms();
    std::thread::sleep(Duration::from_millis(35));
    let (source, duration_ms) = rec.finish();
    assert_eq!(rec.marker(middle), None);
    let m1 = rec.marker(first).unwrap();
    let m2 = rec.marker(second).unwrap();
    assert!(m1 < m2 && m2 < duration_ms);
    assert!(m2 - m1 + 140 < second - first);
    let bytes = std::fs::read(active.session_dir.join(AUDIO_FILE)).unwrap();
    assert_eq!(bytes.len() as u64, 44 + 32 * duration_ms);
    assert!(
        bytes[44..]
            .as_chunks::<2>()
            .0
            .iter()
            .any(|s| i16::from_le_bytes(*s) == 1000)
    );
    for (slide_id, at) in [(1, first), (2, second)] {
        mgr.append_slide(
            SlideRecord {
                slide_id,
                captured_mono_ms: at,
                ..Default::default()
            },
            &RawImageFrame {
                width: 8,
                height: 8,
                format: PixelFormat::Rgba8,
                data: vec![255; 256],
            },
        )
        .unwrap();
    }
    mgr.complete_with_audio(
        Some(AudioTrack {
            source,
            duration_ms,
        }),
        |ts| rec.marker(ts),
    )
    .unwrap();
    let mut reopened = SessionManager::new(&root);
    let saved = reopened.load_session(active.session_id()).unwrap();
    assert_eq!(saved.slides[1].audio_offset_ms, Some(m2));
    assert_eq!(saved.slides[0].audio_offset_ms, Some(m1));
    assert_eq!(saved.audio.unwrap().duration_ms, duration_ms);
    reopened
        .delete_slides(active.session_id(), &[1, 2])
        .unwrap();
    assert_eq!(reopened.clean_empty_sessions().unwrap(), 0);
    assert!(active.session_dir.join(AUDIO_FILE).is_file());
    reopened.delete_session(active.session_id()).unwrap();
    assert!(!active.session_dir.exists());
    std::fs::remove_dir_all(root).unwrap();
}
