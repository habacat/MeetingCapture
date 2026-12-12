pub mod capabilities;
pub mod com;
pub mod d3d11;
pub mod d3d12;
pub mod pipeline;
pub mod print_window;
pub mod types;
pub mod wgc;

pub use capabilities::CaptureCapabilities;
pub use com::RoInitGuard;
pub use d3d11::D3D11Pipeline;
pub use d3d12::D3D12Pipeline;
pub use pipeline::GpuCapturePipeline;
pub use print_window::{
    build_analysis_frame_from_full, capture_window_full_print_window,
    capture_window_roi_print_window, capture_window_roi_unoccluded_desktop_bitblt,
    capture_window_unoccluded_desktop_bitblt, crop_raw_frame_to_roi,
    is_window_rect_unoccluded_on_desktop,
};
pub use types::{
    CaptureControlCmd, CaptureSessionConfig, CaptureThreadEvent, CapturedAnalysisFrame,
    LowResSample, monotonic_ms,
};
pub use wgc::WgcCaptureSession;

#[cfg(test)]
mod tests;

#[cfg(test)]
pub(crate) use tests::DummyWin32Window;
