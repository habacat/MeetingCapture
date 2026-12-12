//! Session audio. All file offsets are in milliseconds on the recorded timeline.
mod mixer;
pub mod player;
mod recorder;
mod wasapi;
mod wave;

pub use recorder::{Gate, Recorder, RecordingEvent};
pub use wave::{AUDIO_FILE, recover_wave};

#[cfg(test)]
mod tests {
    use super::*;
    use std::path::PathBuf;

    fn temp_dir() -> PathBuf {
        let path = std::env::temp_dir().join(format!(
            "mc-audio-{}-{:?} 会议",
            std::process::id(),
            std::thread::current().id()
        ));
        std::fs::create_dir_all(&path).unwrap();
        path
    }

    #[test]
    fn aligns_delayed_packets_mixes_and_clips_without_shifting_silence() {
        let mut mixer = mixer::Mixer::default();
        mixer.insert(3, &[1000, 2000, 31000, -32000]);
        mixer.insert(4, &[400, 4000, -10000]);
        let pcm: Vec<_> = mixer
            .drain_until(1)
            .as_chunks::<2>()
            .0
            .iter()
            .map(|v| i16::from_le_bytes([v[0], v[1]]))
            .collect();
        assert_eq!(&pcm[..8], &[0, 0, 0, 1000, 2400, 32767, -32768, 0]);
        assert_eq!(pcm.len(), 16);
        mixer.insert(15, &[444, 555, 666]);
        assert_eq!(&mixer.drain_until(2)[..2], &555i16.to_le_bytes());
        assert_eq!(mixer.drain_until(3), &[0; 32]);
        assert!(mixer.drain_until(3).is_empty());
    }

    #[test]
    fn interrupted_session_keeps_only_markers_inside_recovered_audio() {
        use crate::session::SessionManager;
        use crate::{AppKind, AudioMode, NormalizedRoi, PixelFormat, RawImageFrame, SlideRecord};

        let dir = temp_dir();
        let mut manager = SessionManager::new(&dir);
        let active = manager
            .create_session_with_audio(
                "恢复录音",
                AppKind::Unknown,
                NormalizedRoi::full(),
                AudioMode::System,
            )
            .unwrap();
        let frame = RawImageFrame {
            width: 8,
            height: 8,
            format: PixelFormat::Rgba8,
            data: vec![255; 256],
        };
        for (slide_id, offset) in [(1, Some(0)), (2, Some(999)), (3, Some(1000)), (4, None)] {
            manager
                .append_slide(
                    SlideRecord {
                        slide_id,
                        audio_offset_ms: offset,
                        ..Default::default()
                    },
                    &frame,
                )
                .unwrap();
        }
        drop(manager);
        // Simulate a crash after PCM reached disk, before the next header checkpoint.
        drop(wave::Wave::create(&active.session_dir).unwrap());
        let path = active.session_dir.join(AUDIO_FILE);
        std::fs::OpenOptions::new()
            .write(true)
            .open(&path)
            .unwrap()
            .set_len(32044)
            .unwrap();
        let manager = SessionManager::new(&dir);
        // A second program has the WAV open exclusively on the first attempt.
        {
            use std::os::windows::fs::OpenOptionsExt;
            let _exclusive = std::fs::OpenOptions::new()
                .read(true)
                .share_mode(0)
                .open(&path)
                .unwrap();
            assert!(manager.recover_unclean_sessions().unwrap().is_empty());
            let still_active = manager.load_session(active.session_id()).unwrap();
            assert_eq!(still_active.status, crate::SessionLifecycleStatus::Active);
            assert_eq!(still_active.slides[1].audio_offset_ms, Some(999));
            assert!(still_active.audio.is_some());
        }
        let recovered = manager.recover_unclean_sessions().unwrap();
        assert_eq!(recovered.len(), 1);
        assert_eq!(recovered[0].audio_duration_ms, 1000);
        let session = manager.load_session(active.session_id()).unwrap();
        let markers = session
            .slides
            .iter()
            .map(|s| s.audio_offset_ms)
            .collect::<Vec<_>>();
        assert_eq!(markers, [Some(0), Some(999), None, None]);
        assert!(manager.recover_unclean_sessions().unwrap().is_empty());
        std::fs::remove_dir_all(dir).unwrap();
    }

    #[test]
    fn older_settings_and_sessions_do_not_enable_audio() {
        let config: crate::AppConfig = toml::from_str("schema_version = 1").unwrap();
        assert_eq!(config.audio_mode, crate::AudioMode::Off);
        let session: crate::session::SessionManifest =
            serde_json::from_str(r#"{"schema_version":1,"slides":[{"slide_id":1}]}"#).unwrap();
        assert!(session.audio.is_none());
        assert!(session.slides[0].audio_offset_ms.is_none());
        assert_eq!(session.to_summary().audio_duration_ms, 0);
    }

    #[test]
    fn wav_recovery_uses_written_frames_and_preserves_unknown_files() {
        let dir = temp_dir();
        let path = dir.join(AUDIO_FILE);
        {
            let mut wav = wave::Wave::create(&dir).unwrap();
            wav.append(&vec![0; 32000]).unwrap();
            assert_eq!(wav.duration_ms(), 1000);
        }
        let mut bytes = std::fs::read(&path).unwrap();
        bytes[4..8].fill(0);
        bytes[40..44].fill(0);
        bytes.push(0x42);
        std::fs::write(&path, &bytes).unwrap();
        assert_eq!(recover_wave(&dir).unwrap(), 1000);
        let fixed = std::fs::read(&path).unwrap();
        assert_eq!(fixed.len(), 32044);
        assert_eq!(&fixed[40..44], &32000u32.to_le_bytes());
        std::fs::write(&path, [7; 70]).unwrap();
        assert!(recover_wave(&dir).is_err());
        assert_eq!(std::fs::read(&path).unwrap(), [7; 70]);
        std::fs::remove_dir_all(dir).unwrap();
    }

    #[test]
    #[ignore = "Needs Windows audio output. Only plays generated silence."]
    fn play_generated_silence_from_slide_marker() {
        let dir = temp_dir();
        let mut wav = wave::Wave::create(&dir).unwrap();
        wav.append(&vec![0; 96000]).unwrap();
        drop(wav);
        let mut p = player::Player::new(&dir, 3000);
        p.play_from(1200).unwrap();
        std::thread::sleep(std::time::Duration::from_millis(180));
        p.poll().unwrap();
        assert!(
            (1200..2300).contains(&p.position()),
            "position {}",
            p.position()
        );
        p.seek(2400).unwrap();
        p.toggle().unwrap();
        assert!(!p.playing());
        assert!(p.position() >= 2300);
        p.toggle().unwrap();
        p.stop();
        std::fs::remove_dir_all(dir).unwrap();
    }
}
