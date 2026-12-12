//! Windows streams PCM from disk. No decoded meeting-sized buffer is held.
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU32, Ordering};

#[link(name = "winmm")]
unsafe extern "system" {
    fn mciSendStringW(
        command: *const u16,
        response: *mut u16,
        capacity: u32,
        callback: *mut std::ffi::c_void,
    ) -> u32;
}

fn command(text: &str) -> std::io::Result<String> {
    let wide: Vec<u16> = text.encode_utf16().chain([0]).collect();
    let mut out = [0u16; 128];
    // SAFETY: Input is NUL-terminated. Output capacity is in UTF-16 code units,
    // and no callback is registered for the synchronous command.
    let code = unsafe {
        mciSendStringW(
            wide.as_ptr(),
            out.as_mut_ptr(),
            out.len() as u32,
            std::ptr::null_mut(),
        )
    };
    if code != 0 {
        return Err(std::io::Error::other(format!("Windows audio error {code}")));
    }
    let n = out.iter().position(|x| *x == 0).unwrap_or(out.len());
    Ok(String::from_utf16_lossy(&out[..n]))
}

struct Device(String);
impl Drop for Device {
    fn drop(&mut self) {
        let _ = command(&format!("close {}", self.0));
    }
}

pub struct Player {
    path: PathBuf,
    device: Option<Device>,
    duration: u64,
    position: u64,
    playing: bool,
}

impl Player {
    pub fn new(dir: &Path, duration: u64) -> Self {
        Self {
            path: dir.join(super::AUDIO_FILE),
            device: None,
            duration,
            position: 0,
            playing: false,
        }
    }
    pub fn duration(&self) -> u64 {
        self.duration
    }
    pub fn position(&self) -> u64 {
        self.position
    }
    pub fn playing(&self) -> bool {
        self.playing
    }

    fn device(&mut self) -> std::io::Result<&str> {
        static NEXT: AtomicU32 = AtomicU32::new(0);
        if self.device.is_none() {
            let name = format!("mcwave{}", NEXT.fetch_add(1, Ordering::Relaxed));
            let path = self
                .path
                .to_str()
                .filter(|p| !p.contains(['"', '\0']))
                .ok_or_else(|| std::io::Error::other("Invalid recording path"))?;
            command(&format!("open \"{path}\" type waveaudio alias {name}"))?;
            let device = Device(name);
            command(&format!("set {} time format milliseconds", device.0))?;
            self.device = Some(device);
        }
        Ok(&self.device.as_ref().unwrap().0)
    }

    pub fn play_from(&mut self, ms: u64) -> std::io::Result<()> {
        let ms = ms.min(self.duration.saturating_sub(1));
        let alias = self.device()?;
        command(&format!("play {alias} from {ms}"))?;
        self.playing = true;
        self.position = ms;
        Ok(())
    }

    pub fn seek(&mut self, ms: u64) -> std::io::Result<()> {
        if self.playing {
            self.play_from(ms)
        } else {
            self.position = ms.min(self.duration.saturating_sub(1));
            Ok(())
        }
    }

    pub fn toggle(&mut self) -> std::io::Result<()> {
        if self.playing {
            self.poll()?;
            self.stop();
            Ok(())
        } else {
            self.play_from(if self.position >= self.duration {
                0
            } else {
                self.position
            })
        }
    }

    pub fn stop(&mut self) {
        self.device = None;
        self.playing = false;
    }

    pub fn poll(&mut self) -> std::io::Result<()> {
        if !self.playing {
            return Ok(());
        }
        let alias = self.device()?;
        let mode = command(&format!("status {alias} mode"))?;
        if mode.eq_ignore_ascii_case("stopped") {
            self.stop();
            self.position = self.duration;
        } else {
            self.position = command(&format!("status {alias} position"))?
                .parse::<u64>()
                .map_err(std::io::Error::other)?
                .min(self.duration);
        }
        Ok(())
    }
}
