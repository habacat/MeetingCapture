//! Append-only mono PCM. The on-disk header is checkpointed during recording.
//! An unclean shutdown can lose a header update without losing the samples.
use std::fs::{File, OpenOptions};
use std::io::{self, BufWriter, Read, Seek, SeekFrom, Write};
use std::path::Path;

pub const AUDIO_FILE: &str = "recording.wav";
pub(super) const RATE: u32 = 16_000;
pub(super) const PER_MS: u64 = (RATE / 1000) as u64;
const MAX_DATA: u64 = (u32::MAX - 36) as u64;
const HEADER: u64 = 44;

fn header(bytes: u32) -> [u8; 44] {
    let mut b = [0; 44];
    b[0..4].copy_from_slice(b"RIFF");
    b[4..8].copy_from_slice(&(bytes + 36).to_le_bytes());
    b[8..16].copy_from_slice(b"WAVEfmt ");
    b[16..20].copy_from_slice(&16u32.to_le_bytes());
    b[20..22].copy_from_slice(&1u16.to_le_bytes());
    b[22..24].copy_from_slice(&1u16.to_le_bytes());
    b[24..28].copy_from_slice(&RATE.to_le_bytes());
    b[28..32].copy_from_slice(&(RATE * 2).to_le_bytes());
    b[32..34].copy_from_slice(&2u16.to_le_bytes());
    b[34..36].copy_from_slice(&16u16.to_le_bytes());
    b[36..40].copy_from_slice(b"data");
    b[40..44].copy_from_slice(&bytes.to_le_bytes());
    b
}

pub(super) struct Wave {
    out: BufWriter<File>,
    bytes: u64,
    checkpoint: u64,
}

impl Wave {
    pub fn create(dir: &Path) -> io::Result<Self> {
        let mut file = File::create_new(dir.join(AUDIO_FILE))?;
        file.write_all(&header(0))?;
        Ok(Self {
            out: BufWriter::with_capacity(16_384, file),
            bytes: 0,
            checkpoint: 0,
        })
    }

    pub fn duration_ms(&self) -> u64 {
        self.bytes / (2 * PER_MS)
    }

    pub fn append(&mut self, pcm: &[u8]) -> io::Result<()> {
        let next = self.bytes + pcm.len() as u64;
        if next > MAX_DATA || !pcm.len().is_multiple_of(2) {
            return Err(io::Error::other("Invalid or oversized PCM recording"));
        }
        self.out.write_all(pcm)?;
        self.bytes = next;
        if self.bytes - self.checkpoint >= RATE as u64 * 10 {
            self.flush_header()?;
        }
        Ok(())
    }

    pub fn flush_header(&mut self) -> io::Result<()> {
        if self.bytes == self.checkpoint {
            return Ok(());
        }
        self.out.seek(SeekFrom::Start(0))?;
        self.out.write_all(&header(self.bytes as u32))?;
        self.out.seek(SeekFrom::End(0))?;
        self.out.get_ref().sync_data()?;
        self.checkpoint = self.bytes;
        Ok(())
    }
}

impl Drop for Wave {
    fn drop(&mut self) {
        if let Err(err) = self.flush_header() {
            tracing::warn!(error=%err,"Could not close recording");
        }
    }
}

/// Only repair our own fixed PCM layout. Never rewrite an unrelated WAV.
pub fn recover_wave(dir: &Path) -> io::Result<u64> {
    let path = dir.join(AUDIO_FILE);
    if !path.try_exists()? {
        return Ok(0);
    }
    if !std::fs::symlink_metadata(&path)?.is_file() {
        return Err(io::Error::new(
            io::ErrorKind::InvalidData,
            "Recording path is not a regular file",
        ));
    }
    let mut file = OpenOptions::new().read(true).write(true).open(&path)?;
    let mut h = [0; 44];
    file.read_exact(&mut h)?;
    let bytes = file.metadata()?.len().saturating_sub(HEADER) & !1;
    if bytes > MAX_DATA || h[..4] != *b"RIFF" || h[8..40] != header(0)[8..40] {
        return Err(io::Error::new(
            io::ErrorKind::InvalidData,
            "Unexpected recording format",
        ));
    }
    let fixed = header(bytes as u32);
    if file.metadata()?.len() != bytes + HEADER {
        file.set_len(bytes + HEADER)?;
    }
    if h != fixed {
        file.rewind()?;
        file.write_all(&fixed)?;
        file.sync_data()?;
    }
    Ok(bytes / (2 * PER_MS))
}
