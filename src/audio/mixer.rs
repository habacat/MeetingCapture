use super::wave::{PER_MS, RATE};
use std::collections::VecDeque;

/// Align independent endpoints to the same performance counter. Keep a short
/// look-behind for delayed packets, filling uncovered time with silence.
#[derive(Default)]
pub(super) struct Mixer {
    pending: VecDeque<i32>,
    written: u64,
    pcm: Vec<u8>,
}

impl Mixer {
    pub fn insert(&mut self, sample: i64, data: &[i16]) {
        let delta = sample - self.written as i64;
        let skip = (-delta).max(0) as usize;
        if skip >= data.len() {
            return;
        }
        let start = delta.max(0) as usize;
        let end = start + data.len() - skip;
        if end > RATE as usize * 4 {
            return;
        }
        self.pending.resize(self.pending.len().max(end), 0);
        for (dst, src) in self.pending.range_mut(start..end).zip(&data[skip..]) {
            *dst = dst.saturating_add(*src as i32);
        }
    }

    pub fn drain_until(&mut self, elapsed_ms: u64) -> &[u8] {
        let end = elapsed_ms.saturating_mul(PER_MS);
        let count = end.saturating_sub(self.written).min(RATE as u64 * 4);
        self.pcm.clear();
        for _ in 0..count {
            let value = self
                .pending
                .pop_front()
                .unwrap_or_default()
                .clamp(i16::MIN as i32, i16::MAX as i32);
            self.pcm.extend_from_slice(&(value as i16).to_le_bytes());
        }
        self.written += count;
        &self.pcm
    }
}
