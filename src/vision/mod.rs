#![forbid(unsafe_code)]

pub mod dedup;
pub mod detector;
pub mod metrics;
pub mod region;
pub mod types;

#[cfg(test)]
mod tests;

pub use dedup::Deduplicator;
pub use detector::{CandidateRingBuffer, SlideDetector};
pub use metrics::{
    GlobalDiffMetrics, GridDiffMetrics, HighResVerification, LumaStats, compute_block_luma_means,
    compute_phash, compute_ssim, global_diff_metrics, grid_block_metrics, luma_stats,
    phash_hamming, verify_gray_detail, verify_high_res_detail,
};
pub use region::RegionDetector;
pub use types::{
    DEFAULT_LOW_RES_MAX_SIDE, DedupDecision, DedupLevel, DetectorAction, GRID_BLOCKS, GRID_COLS,
    GRID_ROWS, GrayFrame, GrayImageView, HighResComparePayload, LowResFrame, RegionDecision,
    SlideCandidate, SlideFingerprintInput, blake3_hex_bytes, box_downscale_luma,
    convert_raw_rect_to_luma, convert_raw_to_luma, is_raw_frame_zero_black,
};
