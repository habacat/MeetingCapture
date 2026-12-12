//! All COM interfaces and packet buffers stay on the recorder thread.
use super::mixer::Mixer;
use super::wave::RATE;
use windows::Win32::Media::Audio::*;
use windows::Win32::System::Com::{CLSCTX_ALL, CoCreateInstance};
use windows::Win32::System::Performance::{QueryPerformanceCounter, QueryPerformanceFrequency};
use windows::core::Result;

pub(super) fn counter() -> Result<u64> {
    let (mut ticks, mut freq) = (0, 0);
    // SAFETY: Both Win32 calls write a single signed 64-bit value.
    unsafe {
        QueryPerformanceFrequency(&mut freq)?;
        QueryPerformanceCounter(&mut ticks)?;
    }
    Ok(((ticks as u128 * 10_000_000) / freq as u128) as u64)
}

pub(super) struct Endpoint {
    client: IAudioClient,
    input: IAudioCaptureClient,
}

impl Endpoint {
    pub fn open(microphone: bool) -> Result<Self> {
        let fmt = WAVEFORMATEX {
            wFormatTag: WAVE_FORMAT_PCM as u16,
            nChannels: 1,
            nSamplesPerSec: RATE,
            nAvgBytesPerSec: RATE * 2,
            nBlockAlign: 2,
            wBitsPerSample: 16,
            cbSize: 0,
        };
        let flags = AUDCLNT_STREAMFLAGS_AUTOCONVERTPCM
            | AUDCLNT_STREAMFLAGS_SRC_DEFAULT_QUALITY
            | if microphone {
                0
            } else {
                AUDCLNT_STREAMFLAGS_LOOPBACK
            };
        // SAFETY: The caller has initialized COM and owns all returned interfaces.
        unsafe {
            let enumerator: IMMDeviceEnumerator =
                CoCreateInstance(&MMDeviceEnumerator, None, CLSCTX_ALL)?;
            let device = enumerator
                .GetDefaultAudioEndpoint(if microphone { eCapture } else { eRender }, eConsole)?;
            let client: IAudioClient = device.Activate(CLSCTX_ALL, None)?;
            client.Initialize(AUDCLNT_SHAREMODE_SHARED, flags, 2_000_000, 0, &fmt, None)?;
            let input = client.GetService()?;
            Ok(Self { client, input })
        }
    }

    pub fn start(&self) -> Result<()> {
        // SAFETY: Initialization succeeded and this endpoint has not started.
        unsafe { self.client.Start() }
    }

    pub fn read(&self, origin: u64, mix: &mut Mixer) -> Result<()> {
        // Bound each poll even if a driver keeps producing packets.
        for _ in 0..64 {
            // SAFETY: Initialize negotiated mono i16. Borrow the packet only up to
            // ReleaseBuffer on this thread. Silent packets may carry null data.
            unsafe {
                if self.input.GetNextPacketSize()? == 0 {
                    break;
                }
                let (mut ptr, mut frames, mut flags, mut qpc) = (std::ptr::null_mut(), 0, 0, 0);
                self.input
                    .GetBuffer(&mut ptr, &mut frames, &mut flags, None, Some(&mut qpc))?;
                if frames == 0 {
                    break;
                }
                if flags & AUDCLNT_BUFFERFLAGS_SILENT.0 as u32 == 0 && !ptr.is_null() {
                    if qpc == 0 || flags & AUDCLNT_BUFFERFLAGS_TIMESTAMP_ERROR.0 as u32 != 0 {
                        qpc = counter()
                            .unwrap_or(origin)
                            .saturating_sub(frames as u64 * 10_000_000 / RATE as u64);
                    }
                    let at = ((qpc as i128 - origin as i128) * RATE as i128 / 10_000_000) as i64;
                    let packet = std::slice::from_raw_parts(ptr.cast::<i16>(), frames as usize);
                    mix.insert(at, packet);
                }
                self.input.ReleaseBuffer(frames)?;
            }
        }
        Ok(())
    }
}

impl Drop for Endpoint {
    fn drop(&mut self) {
        // SAFETY: The client is still owned by this thread.
        unsafe {
            let _ = self.client.Stop();
        }
    }
}

#[test]
#[ignore = "Requires configured Windows playback and microphone endpoints. Does not start them."]
fn initialize_devices_without_recording() {
    let _guard = crate::capture::RoInitGuard::new().unwrap();
    for mic in [false, true] {
        let device = Endpoint::open(mic);
        eprintln!(
            "microphone={mic}, initialized={}, error={:?}",
            device.is_ok(),
            device.as_ref().err()
        );
        device.unwrap();
    }
}
