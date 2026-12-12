use std::collections::VecDeque;
use std::sync::Mutex;
use std::sync::atomic::{AtomicU64, Ordering};

const LATENCY_RING_CAP: usize = 256;

#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub struct MetricsSnapshot {
    pub frames_received: u64,
    pub frames_analyzed: u64,
    pub frames_dropped_backpressure: u64,
    pub slides_captured: u64,
    pub slides_deduped: u64,
    pub last_capture_to_save_ms: u64,
    pub p95_save_latency_ms: u64,
}

#[derive(Debug)]
pub struct MetricsTracker {
    frames_received: AtomicU64,
    frames_analyzed: AtomicU64,
    frames_dropped_backpressure: AtomicU64,
    slides_captured: AtomicU64,
    slides_deduped: AtomicU64,
    last_capture_to_save_ms: AtomicU64,
    latency_ring: Mutex<VecDeque<u64>>,
}

impl Default for MetricsTracker {
    fn default() -> Self {
        Self::new()
    }
}

impl MetricsTracker {
    pub fn new() -> Self {
        Self {
            frames_received: AtomicU64::new(0),
            frames_analyzed: AtomicU64::new(0),
            frames_dropped_backpressure: AtomicU64::new(0),
            slides_captured: AtomicU64::new(0),
            slides_deduped: AtomicU64::new(0),
            last_capture_to_save_ms: AtomicU64::new(0),
            latency_ring: Mutex::new(VecDeque::with_capacity(LATENCY_RING_CAP)),
        }
    }

    pub fn record_frame_received(&self) {
        self.frames_received.fetch_add(1, Ordering::Relaxed);
    }

    pub fn record_frame_analyzed(&self) {
        self.frames_analyzed.fetch_add(1, Ordering::Relaxed);
    }

    pub fn record_frame_dropped_backpressure(&self) {
        self.frames_dropped_backpressure
            .fetch_add(1, Ordering::Relaxed);
    }

    pub fn record_slide_captured(&self, save_latency_ms: u64) {
        self.slides_captured.fetch_add(1, Ordering::Relaxed);
        self.last_capture_to_save_ms
            .store(save_latency_ms, Ordering::Relaxed);
        if let Ok(mut ring) = self.latency_ring.lock() {
            if ring.len() >= LATENCY_RING_CAP {
                ring.pop_front();
            }
            ring.push_back(save_latency_ms);
        }
    }

    pub fn record_slide_deduped(&self) {
        self.slides_deduped.fetch_add(1, Ordering::Relaxed);
    }

    pub fn p95_save_latency_ms(&self) -> u64 {
        let Ok(ring) = self.latency_ring.lock() else {
            return 0;
        };
        if ring.is_empty() {
            return 0;
        }
        let mut sorted: Vec<u64> = ring.iter().copied().collect();
        sorted.sort_unstable();
        let idx = ((sorted.len() as f64 * 0.95).ceil() as usize)
            .saturating_sub(1)
            .min(sorted.len() - 1);
        sorted[idx]
    }

    pub fn snapshot(&self) -> MetricsSnapshot {
        MetricsSnapshot {
            frames_received: self.frames_received.load(Ordering::Relaxed),
            frames_analyzed: self.frames_analyzed.load(Ordering::Relaxed),
            frames_dropped_backpressure: self.frames_dropped_backpressure.load(Ordering::Relaxed),
            slides_captured: self.slides_captured.load(Ordering::Relaxed),
            slides_deduped: self.slides_deduped.load(Ordering::Relaxed),
            last_capture_to_save_ms: self.last_capture_to_save_ms.load(Ordering::Relaxed),
            p95_save_latency_ms: self.p95_save_latency_ms(),
        }
    }

    pub fn reset(&self) {
        self.frames_received.store(0, Ordering::Relaxed);
        self.frames_analyzed.store(0, Ordering::Relaxed);
        self.frames_dropped_backpressure.store(0, Ordering::Relaxed);
        self.slides_captured.store(0, Ordering::Relaxed);
        self.slides_deduped.store(0, Ordering::Relaxed);
        self.last_capture_to_save_ms.store(0, Ordering::Relaxed);
        if let Ok(mut ring) = self.latency_ring.lock() {
            ring.clear();
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn metrics_tracker_counts_and_computes_p95() {
        let m = MetricsTracker::new();
        m.record_frame_received();
        m.record_frame_received();
        m.record_frame_analyzed();
        m.record_frame_dropped_backpressure();
        m.record_slide_deduped();

        for v in 1..=20 {
            m.record_slide_captured(v * 10);
        }

        let snap = m.snapshot();
        assert_eq!(snap.frames_received, 2);
        assert_eq!(snap.frames_analyzed, 1);
        assert_eq!(snap.frames_dropped_backpressure, 1);
        assert_eq!(snap.slides_deduped, 1);
        assert_eq!(snap.slides_captured, 20);
        assert_eq!(snap.last_capture_to_save_ms, 200);
        assert_eq!(snap.p95_save_latency_ms, 190);

        m.reset();
        assert_eq!(m.snapshot(), MetricsSnapshot::default());
    }
}
