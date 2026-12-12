use crate::capture::D3D12Pipeline;
use crate::capture::com::RoInitGuard;
use crate::config::types::{ActiveGpuBackend, GpuBackend, WgcCapabilities};
use std::sync::OnceLock;
use windows::Foundation::Metadata::ApiInformation;
use windows::Graphics::Capture::GraphicsCaptureSession;
use windows::Win32::Graphics::Direct3D::{
    D3D_DRIVER_TYPE, D3D_DRIVER_TYPE_HARDWARE, D3D_DRIVER_TYPE_WARP, D3D_FEATURE_LEVEL_10_0,
    D3D_FEATURE_LEVEL_10_1, D3D_FEATURE_LEVEL_11_0, D3D_FEATURE_LEVEL_11_1,
};
use windows::Win32::Graphics::Direct3D11::{
    D3D11_CREATE_DEVICE_BGRA_SUPPORT, D3D11_SDK_VERSION, D3D11CreateDevice, ID3D11Device,
};
use windows::core::HSTRING;

const GRAPHICS_CAPTURE_SESSION_CLASS: &str = "Windows.Graphics.Capture.GraphicsCaptureSession";
static GPU_ADAPTER_CAPS: OnceLock<(bool, bool, bool, bool)> = OnceLock::new();

fn cached_gpu_support() -> (bool, bool, bool, bool) {
    *GPU_ADAPTER_CAPS.get_or_init(|| {
        let d3d11_hw = probe_d3d11(D3D_DRIVER_TYPE_HARDWARE);
        let d3d11_warp = !d3d11_hw && probe_d3d11(D3D_DRIVER_TYPE_WARP);
        let d3d12_hw = probe_d3d12_hardware();
        let d3d12_warp = if d3d12_hw { false } else { probe_d3d12_warp() };
        (d3d11_hw, d3d11_warp, d3d12_hw, d3d12_warp)
    })
}

/// Runtime capability probing for Windows Graphics Capture (WGC), Direct3D 11, and Direct3D 12.
///
/// Uses `GraphicsCaptureSession::IsSupported()` and `ApiInformation::IsPropertyPresent`
/// so Windows 10 22H2 (Build 19045) never invokes Windows 11-only properties.
pub struct CaptureCapabilities;

impl CaptureCapabilities {
    pub fn probe() -> WgcCapabilities {
        Self::probe_with_backend(GpuBackend::Auto)
    }

    pub fn probe_with_backend(requested_backend: GpuBackend) -> WgcCapabilities {
        let _ro_guard = RoInitGuard::new().ok();

        let wgc_supported = GraphicsCaptureSession::IsSupported().unwrap_or(false);
        let (d3d11_hw, d3d11_warp, d3d12_hw, d3d12_warp) = cached_gpu_support();
        let d3d11_supported = d3d11_hw || d3d11_warp;
        let d3d12_supported = d3d12_hw || d3d12_warp;

        let active_gpu_backend = match requested_backend {
            GpuBackend::Auto => {
                if d3d11_hw {
                    ActiveGpuBackend::Direct3D11Hardware
                } else if d3d12_hw {
                    ActiveGpuBackend::Direct3D12Hardware
                } else if d3d11_warp {
                    ActiveGpuBackend::Direct3D11Warp
                } else if d3d12_warp {
                    ActiveGpuBackend::Direct3D12Warp
                } else {
                    ActiveGpuBackend::None
                }
            }
            GpuBackend::Direct3D11 => {
                if d3d11_hw {
                    ActiveGpuBackend::Direct3D11Hardware
                } else if d3d11_warp {
                    ActiveGpuBackend::Direct3D11Warp
                } else {
                    ActiveGpuBackend::None
                }
            }
            GpuBackend::Direct3D12 => {
                if d3d12_hw {
                    ActiveGpuBackend::Direct3D12Hardware
                } else if d3d12_warp {
                    ActiveGpuBackend::Direct3D12Warp
                } else if d3d11_hw {
                    ActiveGpuBackend::Direct3D11Hardware
                } else if d3d11_warp {
                    ActiveGpuBackend::Direct3D11Warp
                } else {
                    ActiveGpuBackend::None
                }
            }
        };

        WgcCapabilities {
            active_gpu_backend,
            ..Self::session_props(wgc_supported, d3d11_supported, d3d12_supported)
        }
    }

    /// Lightweight WGC WinRT API probe using cached D3D11/D3D12 support flags.
    /// Used when starting a capture session where `GpuCapturePipeline` creates the real device.
    pub fn probe_wgc_session_props() -> WgcCapabilities {
        let _ro_guard = RoInitGuard::new().ok();
        let wgc_supported = GraphicsCaptureSession::IsSupported().unwrap_or(false);
        let (d3d11_hw, d3d11_warp, d3d12_hw, d3d12_warp) = cached_gpu_support();
        let d3d11_supported = d3d11_hw || d3d11_warp;
        let d3d12_supported = d3d12_hw || d3d12_warp;
        Self::session_props(wgc_supported, d3d11_supported, d3d12_supported)
    }

    fn session_props(
        wgc_supported: bool,
        d3d11_supported: bool,
        d3d12_supported: bool,
    ) -> WgcCapabilities {
        if !wgc_supported {
            return WgcCapabilities {
                wgc_supported: false,
                d3d11_supported,
                d3d12_supported,
                ..WgcCapabilities::default()
            };
        }
        WgcCapabilities {
            wgc_supported: true,
            d3d11_supported,
            d3d12_supported,
            active_gpu_backend: ActiveGpuBackend::None,
            cursor_toggle_supported: is_session_property_present("IsCursorCaptureEnabled"),
            border_toggle_supported: is_session_property_present("IsBorderRequired"),
            dirty_region_supported: is_session_property_present("DirtyRegionMode"),
            secondary_window_toggle_supported: is_session_property_present(
                "IncludeSecondaryWindows",
            ),
            min_update_interval_supported: is_session_property_present("MinUpdateInterval"),
        }
    }
}

fn is_session_property_present(property_name: &str) -> bool {
    let class_name = HSTRING::from(GRAPHICS_CAPTURE_SESSION_CLASS);
    let prop_name = HSTRING::from(property_name);
    ApiInformation::IsPropertyPresent(&class_name, &prop_name).unwrap_or(false)
}

fn probe_d3d11(driver: D3D_DRIVER_TYPE) -> bool {
    let mut device: Option<ID3D11Device> = None;
    let levels = [
        D3D_FEATURE_LEVEL_11_1,
        D3D_FEATURE_LEVEL_11_0,
        D3D_FEATURE_LEVEL_10_1,
        D3D_FEATURE_LEVEL_10_0,
    ];
    // SAFETY: Probes D3D11 device creation without swapchain or side effects.
    unsafe {
        D3D11CreateDevice(
            None,
            driver,
            Default::default(),
            D3D11_CREATE_DEVICE_BGRA_SUPPORT,
            Some(&levels),
            D3D11_SDK_VERSION,
            Some(&mut device),
            None,
            None,
        )
        .is_ok()
            && device.is_some()
    }
}

// Probe the same path as the real session, including opening a shared
// texture on the native D3D11 producer. Device creation alone is insufficient.
fn probe_d3d12_hardware() -> bool {
    D3D12Pipeline::new_hardware().is_ok()
}

fn probe_d3d12_warp() -> bool {
    D3D12Pipeline::new_warp().is_ok()
}
