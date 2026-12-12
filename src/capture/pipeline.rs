use crate::capture::d3d11::D3D11Pipeline;
use crate::capture::d3d12::D3D12Pipeline;
use crate::capture::types::CapturedAnalysisFrame;
use crate::config::types::{
    ActiveGpuBackend, GpuBackend, NormalizedRoi, PixelSize, RawImageFrame, Result,
};
use windows::Graphics::DirectX::Direct3D11::IDirect3DDevice;
use windows::Win32::Graphics::Direct3D11::{ID3D11Device, ID3D11Texture2D};

enum BackendImpl {
    D3D11(D3D11Pipeline),
    D3D12(D3D12Pipeline),
}

/// Unified GPU capture pipeline supporting both Direct3D 11 and Direct3D 12 backends.
pub struct GpuCapturePipeline {
    requested_backend: GpuBackend,
    inner: BackendImpl,
}

impl GpuCapturePipeline {
    pub fn new(backend: GpuBackend) -> Result<Self> {
        let inner = Self::init_backend(backend)?;
        Ok(Self {
            requested_backend: backend,
            inner,
        })
    }

    fn init_backend(backend: GpuBackend) -> Result<BackendImpl> {
        match backend {
            GpuBackend::Auto => {
                // Prefer D3D11 hardware (36x low-bandwidth VideoProcessorBlt),
                // then D3D12 hardware, then D3D11 WARP, then D3D12 WARP.
                if let Ok(p11) = D3D11Pipeline::new_hardware() {
                    return Ok(BackendImpl::D3D11(p11));
                }
                tracing::warn!("D3D11 hardware pipeline unavailable; trying D3D12 hardware");
                if let Ok(p12) = D3D12Pipeline::new_hardware() {
                    return Ok(BackendImpl::D3D12(p12));
                }
                tracing::warn!("D3D12 hardware pipeline unavailable; falling back to WARP");
                match D3D11Pipeline::new_warp() {
                    Ok(p11_warp) => Ok(BackendImpl::D3D11(p11_warp)),
                    Err(e11) => {
                        tracing::warn!("D3D11 WARP failed ({e11}); trying D3D12 WARP");
                        Ok(BackendImpl::D3D12(D3D12Pipeline::new_warp()?))
                    }
                }
            }
            GpuBackend::Direct3D11 => Ok(BackendImpl::D3D11(D3D11Pipeline::new()?)),
            GpuBackend::Direct3D12 => match D3D12Pipeline::new() {
                Ok(p12) => Ok(BackendImpl::D3D12(p12)),
                Err(err12) => {
                    tracing::warn!(
                        "Direct3D 12 pipeline unavailable ({err12}); falling back to Direct3D 11"
                    );
                    Ok(BackendImpl::D3D11(D3D11Pipeline::new()?))
                }
            },
        }
    }

    pub fn requested_backend(&self) -> GpuBackend {
        self.requested_backend
    }

    pub fn active_backend(&self) -> ActiveGpuBackend {
        match &self.inner {
            BackendImpl::D3D11(p) => p.active_backend(),
            BackendImpl::D3D12(p) => p.active_backend(),
        }
    }

    pub fn direct3d_device(&self) -> &IDirect3DDevice {
        match &self.inner {
            BackendImpl::D3D11(p) => p.direct3d_device(),
            BackendImpl::D3D12(p) => p.direct3d_device(),
        }
    }

    pub fn d3d11_device(&self) -> &ID3D11Device {
        match &self.inner {
            BackendImpl::D3D11(p) => p.device(),
            BackendImpl::D3D12(p) => p.d3d11_device(),
        }
    }

    pub fn gpu_scaler_available(&self) -> bool {
        match &self.inner {
            BackendImpl::D3D11(p) => p.gpu_scaler_available(),
            BackendImpl::D3D12(_) => false,
        }
    }

    pub fn latest_full_size(&self) -> Option<PixelSize> {
        match &self.inner {
            BackendImpl::D3D11(p) => p.latest_full_size(),
            BackendImpl::D3D12(p) => p.latest_full_size(),
        }
    }

    pub fn check_device_status(&self) -> Result<()> {
        match &self.inner {
            BackendImpl::D3D11(p) => p.check_device_status(),
            BackendImpl::D3D12(p) => p.check_device_status(),
        }
    }

    pub fn process_frame_for_analysis(
        &mut self,
        src_tex: &ID3D11Texture2D,
        content_size: PixelSize,
        roi: NormalizedRoi,
        analysis_max_side: u32,
    ) -> Result<CapturedAnalysisFrame> {
        match &mut self.inner {
            BackendImpl::D3D11(p) => {
                p.process_frame_for_analysis(src_tex, content_size, roi, analysis_max_side)
            }
            BackendImpl::D3D12(p) => {
                p.process_frame_for_analysis(src_tex, content_size, roi, analysis_max_side)
            }
        }
    }

    pub fn readback_latest_high_res_roi(&mut self, roi: NormalizedRoi) -> Result<RawImageFrame> {
        match &mut self.inner {
            BackendImpl::D3D11(p) => p.readback_latest_high_res_roi(roi),
            BackendImpl::D3D12(p) => p.readback_latest_high_res_roi(roi),
        }
    }

    pub fn invalidate_latest_frame(&mut self) {
        match &mut self.inner {
            BackendImpl::D3D11(p) => p.invalidate_latest_frame(),
            BackendImpl::D3D12(p) => p.invalidate_latest_frame(),
        }
    }

    pub fn probe_full_frame_zero_black(&mut self, content_size: PixelSize) -> Result<bool> {
        match &mut self.inner {
            BackendImpl::D3D11(p) => p.probe_full_frame_zero_black(content_size),
            BackendImpl::D3D12(p) => p.probe_full_frame_zero_black(content_size),
        }
    }

    pub fn on_resize(&mut self, new_size: PixelSize) -> Result<()> {
        match &mut self.inner {
            BackendImpl::D3D11(p) => p.on_resize(new_size),
            BackendImpl::D3D12(p) => p.on_resize(new_size),
        }
    }

    pub fn update_latest_full_only(
        &mut self,
        src_tex: &ID3D11Texture2D,
        content_size: PixelSize,
    ) -> Result<()> {
        match &mut self.inner {
            BackendImpl::D3D11(p) => p.update_latest_full_only(src_tex, content_size),
            BackendImpl::D3D12(p) => p.update_latest_full_only(src_tex, content_size),
        }
    }

    pub fn reset(&mut self) -> Result<()> {
        let mut temp = Self::init_backend(self.requested_backend)?;
        std::mem::swap(&mut self.inner, &mut temp);
        // `temp` drops here cleanly before returning.
        Ok(())
    }
}
