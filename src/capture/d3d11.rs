use crate::capture::com::win_err;
use crate::capture::types::{
    CapturedAnalysisFrame, build_low_res_from_bgra, compute_downscaled_dims,
    is_bgra_bytes_zero_black, monotonic_ms, unpad_bgra_rows,
};
use crate::config::types::{
    ActiveGpuBackend, MeetingCaptureError, NormalizedRoi, PixelFormat, PixelRect, PixelSize,
    RawImageFrame, Result,
};
use crate::vision::types::{GrayFrame, LowResFrame};
use std::mem::ManuallyDrop;
use windows::Graphics::DirectX::Direct3D11::IDirect3DDevice;
use windows::Win32::Foundation::RECT;
use windows::Win32::Graphics::Direct3D::{
    D3D_DRIVER_TYPE, D3D_DRIVER_TYPE_HARDWARE, D3D_DRIVER_TYPE_WARP, D3D_FEATURE_LEVEL_10_0,
    D3D_FEATURE_LEVEL_10_1, D3D_FEATURE_LEVEL_11_0, D3D_FEATURE_LEVEL_11_1,
};
use windows::Win32::Graphics::Direct3D11::{
    D3D11_BIND_RENDER_TARGET, D3D11_BIND_SHADER_RESOURCE, D3D11_BOX, D3D11_CPU_ACCESS_READ,
    D3D11_CREATE_DEVICE_BGRA_SUPPORT, D3D11_MAP_READ, D3D11_MAPPED_SUBRESOURCE,
    D3D11_RESOURCE_MISC_FLAG, D3D11_SDK_VERSION, D3D11_TEX2D_VPIV, D3D11_TEX2D_VPOV,
    D3D11_TEXTURE2D_DESC, D3D11_USAGE_DEFAULT, D3D11_USAGE_STAGING,
    D3D11_VIDEO_FRAME_FORMAT_PROGRESSIVE, D3D11_VIDEO_PROCESSOR_COLOR_SPACE,
    D3D11_VIDEO_PROCESSOR_CONTENT_DESC, D3D11_VIDEO_PROCESSOR_INPUT_VIEW_DESC,
    D3D11_VIDEO_PROCESSOR_NOMINAL_RANGE_0_255, D3D11_VIDEO_PROCESSOR_OUTPUT_VIEW_DESC,
    D3D11_VIDEO_PROCESSOR_STREAM, D3D11_VIDEO_USAGE_PLAYBACK_NORMAL,
    D3D11_VPIV_DIMENSION_TEXTURE2D, D3D11_VPOV_DIMENSION_TEXTURE2D, D3D11CreateDevice,
    ID3D11Device, ID3D11DeviceContext, ID3D11Multithread, ID3D11Resource, ID3D11Texture2D,
    ID3D11VideoContext, ID3D11VideoDevice, ID3D11VideoProcessor, ID3D11VideoProcessorEnumerator,
    ID3D11VideoProcessorInputView, ID3D11VideoProcessorOutputView,
};
use windows::Win32::Graphics::Dxgi::Common::{
    DXGI_FORMAT_B8G8R8A8_UNORM, DXGI_RATIONAL, DXGI_SAMPLE_DESC,
};
use windows::Win32::Graphics::Dxgi::IDXGIDevice;
use windows::Win32::System::WinRT::Direct3D11::CreateDirect3D11DeviceFromDXGIDevice;
use windows::core::Interface;

struct MappedReadGuard<'a> {
    context: &'a ID3D11DeviceContext,
    resource: &'a ID3D11Resource,
}

impl<'a> Drop for MappedReadGuard<'a> {
    fn drop(&mut self) {
        // SAFETY: Matches a successful `ID3D11DeviceContext::Map` on subresource 0.
        unsafe {
            self.context.Unmap(self.resource, 0);
        }
    }
}

pub struct D3D11Pipeline {
    device: ID3D11Device,
    context: ID3D11DeviceContext,
    direct3d_device: IDirect3DDevice,
    is_warp: bool,
    gpu_scaler_available: bool,
    vp_consecutive_failures: u32,
    video_device: Option<ID3D11VideoDevice>,
    video_context: Option<ID3D11VideoContext>,
    video_enumerator: Option<ID3D11VideoProcessorEnumerator>,
    video_processor: Option<ID3D11VideoProcessor>,
    vp_input_size: Option<PixelSize>,
    vp_output_size: Option<PixelSize>,
    latest_full_tex: Option<ID3D11Texture2D>,
    latest_full_size: Option<PixelSize>,
    has_valid_frame: bool,
    analysis_rt_tex: Option<ID3D11Texture2D>,
    analysis_rt_size: Option<PixelSize>,
    analysis_staging_tex: Option<ID3D11Texture2D>,
    analysis_staging_size: Option<PixelSize>,
    full_res_staging_tex: Option<ID3D11Texture2D>,
    full_res_staging_size: Option<PixelSize>,
    black_probe_staging_tex: Option<ID3D11Texture2D>,
    black_probe_staging_size: Option<PixelSize>,
}

// SAFETY: `D3D11Pipeline` owns a free-threaded/agile `IDirect3DDevice` and D3D11 COM pointers
// (`ID3D11Device`, `ID3D11DeviceContext`, etc.) whose mutable operations are serialized via `&mut self`
// (and `Mutex` inside `WgcCaptureSession`).
unsafe impl Send for D3D11Pipeline {}

impl D3D11Pipeline {
    /// Creates a D3D11 pipeline trying hardware acceleration first, falling back to WARP.
    pub fn new() -> Result<Self> {
        match Self::create_with_driver(D3D_DRIVER_TYPE_HARDWARE) {
            Ok(pipeline) => Ok(pipeline),
            Err(hw_err) => {
                tracing::warn!(
                    "D3D11 hardware initialization failed ({hw_err}); falling back to WARP"
                );
                Self::create_with_driver(D3D_DRIVER_TYPE_WARP)
            }
        }
    }

    pub fn new_hardware() -> Result<Self> {
        Self::create_with_driver(D3D_DRIVER_TYPE_HARDWARE)
    }

    pub fn new_warp() -> Result<Self> {
        Self::create_with_driver(D3D_DRIVER_TYPE_WARP)
    }

    fn create_with_driver(driver_type: D3D_DRIVER_TYPE) -> Result<Self> {
        let is_warp = driver_type == D3D_DRIVER_TYPE_WARP;
        let feature_levels = [
            D3D_FEATURE_LEVEL_11_1,
            D3D_FEATURE_LEVEL_11_0,
            D3D_FEATURE_LEVEL_10_1,
            D3D_FEATURE_LEVEL_10_0,
        ];
        let mut device: Option<ID3D11Device> = None;
        let mut context: Option<ID3D11DeviceContext> = None;

        // SAFETY: Standard D3D11 device creation with BGRA support.
        unsafe {
            D3D11CreateDevice(
                None,
                driver_type,
                Default::default(),
                D3D11_CREATE_DEVICE_BGRA_SUPPORT,
                Some(&feature_levels),
                D3D11_SDK_VERSION,
                Some(&mut device),
                None,
                Some(&mut context),
            )
            .map_err(|e| win_err("D3D11CreateDevice failed", e))?;
        }

        let device = device.ok_or_else(|| {
            MeetingCaptureError::Capture("D3D11CreateDevice returned null device".to_string())
        })?;
        let context = context.ok_or_else(|| {
            MeetingCaptureError::Capture("D3D11CreateDevice returned null context".to_string())
        })?;

        // WGC `Direct3D11CaptureFramePool::CreateFreeThreaded` invokes callbacks on WinRT
        // worker threads while `mc-capture` reads back textures, so D3D11 multithread
        // protection MUST be enabled on the immediate context.
        if let Ok(mt) = context.cast::<ID3D11Multithread>() {
            // SAFETY: Enables thread-safe serialization inside the D3D11 immediate context.
            unsafe {
                let _ = mt.SetMultithreadProtected(true);
            }
        } else if let Ok(mt) = device.cast::<ID3D11Multithread>() {
            // SAFETY: Fallback query on the D3D11 device interface.
            unsafe {
                let _ = mt.SetMultithreadProtected(true);
            }
        }

        let dxgi_device: IDXGIDevice = device
            .cast()
            .map_err(|e| win_err("QueryInterface(IDXGIDevice) failed", e))?;
        // SAFETY: `dxgi_device` is a valid D3D11 DXGI device.
        let direct3d_inspectable = unsafe { CreateDirect3D11DeviceFromDXGIDevice(&dxgi_device) }
            .map_err(|e| win_err("CreateDirect3D11DeviceFromDXGIDevice failed", e))?;
        let direct3d_device: IDirect3DDevice = direct3d_inspectable
            .cast()
            .map_err(|e| win_err("Cast to IDirect3DDevice failed", e))?;

        let (video_device, video_context, gpu_scaler_available) = if is_warp {
            (None, None, false)
        } else {
            match (
                device.cast::<ID3D11VideoDevice>(),
                context.cast::<ID3D11VideoContext>(),
            ) {
                (Ok(vd), Ok(vc)) => (Some(vd), Some(vc), true),
                _ => {
                    tracing::info!(
                        "ID3D11VideoDevice/ID3D11VideoContext unavailable; using CPU box-filter fallback"
                    );
                    (None, None, false)
                }
            }
        };

        Ok(Self {
            device,
            context,
            direct3d_device,
            is_warp,
            gpu_scaler_available,
            vp_consecutive_failures: 0,
            video_device,
            video_context,
            video_enumerator: None,
            video_processor: None,
            vp_input_size: None,
            vp_output_size: None,
            latest_full_tex: None,
            latest_full_size: None,
            has_valid_frame: false,
            analysis_rt_tex: None,
            analysis_rt_size: None,
            analysis_staging_tex: None,
            analysis_staging_size: None,
            full_res_staging_tex: None,
            full_res_staging_size: None,
            black_probe_staging_tex: None,
            black_probe_staging_size: None,
        })
    }

    pub fn active_backend(&self) -> ActiveGpuBackend {
        if self.is_warp {
            ActiveGpuBackend::Direct3D11Warp
        } else {
            ActiveGpuBackend::Direct3D11Hardware
        }
    }

    pub fn is_warp(&self) -> bool {
        self.is_warp
    }

    pub fn gpu_scaler_available(&self) -> bool {
        self.gpu_scaler_available
    }

    pub fn device(&self) -> &ID3D11Device {
        &self.device
    }

    pub fn context(&self) -> &ID3D11DeviceContext {
        &self.context
    }

    pub fn direct3d_device(&self) -> &IDirect3DDevice {
        &self.direct3d_device
    }

    pub fn latest_full_size(&self) -> Option<PixelSize> {
        if self.has_valid_frame {
            self.latest_full_size
        } else {
            None
        }
    }

    pub fn check_device_status(&self) -> Result<()> {
        // SAFETY: Read-only device health query.
        unsafe { self.device.GetDeviceRemovedReason() }
            .map_err(|e| win_err("D3D11 device removed/reset", e))
    }

    pub fn invalidate_latest_frame(&mut self) {
        self.has_valid_frame = false;
    }

    pub fn on_resize(&mut self, new_size: PixelSize) -> Result<()> {
        if new_size.width == 0 || new_size.height == 0 {
            return Ok(());
        }
        self.has_valid_frame = false;
        self.ensure_latest_full_tex(new_size)?;
        Ok(())
    }

    pub fn update_latest_full_only(
        &mut self,
        src_tex: &ID3D11Texture2D,
        content_size: PixelSize,
    ) -> Result<()> {
        if content_size.width == 0 || content_size.height == 0 {
            return Ok(());
        }
        let copy_size = self.copy_src_to_latest(src_tex, content_size)?;
        self.latest_full_size = Some(copy_size);
        self.has_valid_frame = true;
        Ok(())
    }

    pub fn reset(&mut self) -> Result<()> {
        let driver = if self.is_warp {
            D3D_DRIVER_TYPE_WARP
        } else {
            D3D_DRIVER_TYPE_HARDWARE
        };
        let rebuilt = match Self::create_with_driver(driver) {
            Ok(p) => p,
            Err(_) if !self.is_warp => Self::create_with_driver(D3D_DRIVER_TYPE_WARP)?,
            Err(e) => return Err(e),
        };
        *self = rebuilt;
        Ok(())
    }

    pub fn process_frame_for_analysis(
        &mut self,
        src_tex: &ID3D11Texture2D,
        content_size: PixelSize,
        roi: NormalizedRoi,
        analysis_max_side: u32,
    ) -> Result<CapturedAnalysisFrame> {
        if content_size.width == 0 || content_size.height == 0 {
            return Err(MeetingCaptureError::InvalidArgument(
                "content_size must be non-zero".to_string(),
            ));
        }

        let max_side = analysis_max_side.max(16);

        // Retain the latest full-resolution frame on GPU so static frames can be read back later.
        // Uses `CopySubresourceRegion` clamped to actual `src_tex` bounds so size mismatches
        // during DPI changes or window resizes never silently drop the copy.
        let effective_size = self.copy_src_to_latest(src_tex, content_size)?;
        self.has_valid_frame = true;

        let roi_rect = roi.to_pixel_rect(effective_size.width, effective_size.height);
        let (dst_w, dst_h) = compute_downscaled_dims(roi_rect.width, roi_rect.height, max_side);
        let mono_ms = monotonic_ms();

        let can_use_vp = self.gpu_scaler_available
            && effective_size.width >= 16
            && effective_size.height >= 16
            && roi_rect.width >= 16
            && roi_rect.height >= 16
            && dst_w >= 16
            && dst_h >= 16;

        if can_use_vp {
            match self.process_via_video_processor(effective_size, roi_rect, dst_w, dst_h) {
                Ok(bgra_small) => {
                    let roi_is_zero_black = is_bgra_bytes_zero_black(&bgra_small);
                    let full_window_is_zero_black = if roi_is_zero_black {
                        self.probe_full_frame_zero_black(effective_size)?
                    } else {
                        false
                    };
                    let covers_full = roi_rect.x == 0
                        && roi_rect.y == 0
                        && roi_rect.width == effective_size.width
                        && roi_rect.height == effective_size.height;
                    if roi_is_zero_black && covers_full && !full_window_is_zero_black {
                        tracing::warn!(
                            width = effective_size.width,
                            height = effective_size.height,
                            "VideoProcessorBlt produced an all-black image for a non-black frame; disabling GPU scaler and falling back to CPU downscale"
                        );
                        self.gpu_scaler_available = false;
                    } else {
                        self.vp_consecutive_failures = 0;
                        let raw_small = RawImageFrame {
                            width: dst_w,
                            height: dst_h,
                            format: PixelFormat::Bgra8,
                            data: bgra_small,
                        };
                        let gray = GrayFrame::from_raw(&raw_small).ok_or_else(|| {
                            MeetingCaptureError::Capture(
                                "Failed to convert GPU-downscaled BGRA frame to luma".to_string(),
                            )
                        })?;
                        return Ok(CapturedAnalysisFrame {
                            low_res: LowResFrame {
                                width: gray.width,
                                height: gray.height,
                                luma: gray.luma,
                                full_window_is_zero_black,
                                mono_ms,
                            },
                            content_size: effective_size,
                            roi_used: roi,
                            active_backend: self.active_backend(),
                            used_gpu_scaler: true,
                        });
                    }
                }
                Err(err) => {
                    self.vp_consecutive_failures = self.vp_consecutive_failures.saturating_add(1);
                    if self.vp_consecutive_failures >= 3 {
                        tracing::warn!(
                            failures = self.vp_consecutive_failures,
                            "VideoProcessorBlt failed repeatedly ({err}); disabling GPU scaler for this pipeline"
                        );
                        self.gpu_scaler_available = false;
                    } else {
                        tracing::debug!(
                            failures = self.vp_consecutive_failures,
                            "VideoProcessorBlt failed transiently ({err}); falling back to CPU downscale for this frame"
                        );
                    }
                }
            }
        }

        // WARP / CPU box-filter fallback path.
        let bgra_roi = self.copy_and_map_roi(roi_rect)?;
        let roi_is_zero_black = is_bgra_bytes_zero_black(&bgra_roi);
        let full_window_is_zero_black = if roi_is_zero_black {
            let covers_full = roi_rect.x == 0
                && roi_rect.y == 0
                && roi_rect.width == effective_size.width
                && roi_rect.height == effective_size.height;
            if covers_full {
                true
            } else {
                self.probe_full_frame_zero_black(effective_size)?
            }
        } else {
            false
        };

        let low_res = build_low_res_from_bgra(
            bgra_roi,
            roi_rect.width,
            roi_rect.height,
            max_side,
            full_window_is_zero_black,
            mono_ms,
        )
        .ok_or_else(|| {
            MeetingCaptureError::Capture("Failed to build downscaled LowResFrame".to_string())
        })?;

        Ok(CapturedAnalysisFrame {
            low_res,
            content_size: effective_size,
            roi_used: roi,
            active_backend: self.active_backend(),
            used_gpu_scaler: false,
        })
    }

    pub fn readback_latest_high_res_roi(&mut self, roi: NormalizedRoi) -> Result<RawImageFrame> {
        let content_size = self.latest_full_size().ok_or_else(|| {
            MeetingCaptureError::Capture(
                "No captured frame available in latest_full_tex for high-res ROI readback"
                    .to_string(),
            )
        })?;
        let roi_rect = roi.to_pixel_rect(content_size.width, content_size.height);
        let data = self.copy_and_map_roi(roi_rect)?;
        Ok(RawImageFrame {
            width: roi_rect.width,
            height: roi_rect.height,
            format: PixelFormat::Bgra8,
            data,
        })
    }

    fn copy_src_to_latest(
        &mut self,
        src_tex: &ID3D11Texture2D,
        content_size: PixelSize,
    ) -> Result<PixelSize> {
        let mut src_desc = D3D11_TEXTURE2D_DESC::default();
        // SAFETY: Queries immutable texture dimensions from a valid `ID3D11Texture2D`.
        unsafe {
            src_tex.GetDesc(&mut src_desc);
        }
        let effective_w = content_size.width.min(src_desc.Width).max(1);
        let effective_h = content_size.height.min(src_desc.Height).max(1);
        let effective_size = PixelSize {
            width: effective_w,
            height: effective_h,
        };
        self.ensure_latest_full_tex(effective_size)?;
        let latest_tex = self.latest_full_tex.as_ref().ok_or_else(|| {
            MeetingCaptureError::Capture("latest_full_tex missing after allocation".to_string())
        })?;
        let src_box = D3D11_BOX {
            left: 0,
            top: 0,
            front: 0,
            right: effective_w,
            bottom: effective_h,
            back: 1,
        };
        // SAFETY: `src_box` is strictly clamped within both `src_tex` and `latest_tex`.
        unsafe {
            self.context
                .CopySubresourceRegion(latest_tex, 0, 0, 0, 0, src_tex, 0, Some(&src_box));
        }
        Ok(effective_size)
    }

    fn process_via_video_processor(
        &mut self,
        content_size: PixelSize,
        roi_rect: PixelRect,
        dst_w: u32,
        dst_h: u32,
    ) -> Result<Vec<u8>> {
        let output_size = PixelSize {
            width: dst_w,
            height: dst_h,
        };
        self.ensure_video_processor(content_size, output_size)?;
        self.ensure_analysis_rt_tex(output_size)?;
        self.ensure_analysis_staging_tex(output_size)?;

        let video_device = self.video_device.as_ref().ok_or_else(|| {
            MeetingCaptureError::Capture("ID3D11VideoDevice unavailable".to_string())
        })?;
        let video_context = self.video_context.as_ref().ok_or_else(|| {
            MeetingCaptureError::Capture("ID3D11VideoContext unavailable".to_string())
        })?;
        let enumerator = self.video_enumerator.as_ref().ok_or_else(|| {
            MeetingCaptureError::Capture("ID3D11VideoProcessorEnumerator unavailable".to_string())
        })?;
        let processor = self.video_processor.as_ref().ok_or_else(|| {
            MeetingCaptureError::Capture("ID3D11VideoProcessor unavailable".to_string())
        })?;
        let latest_tex = self.latest_full_tex.as_ref().ok_or_else(|| {
            MeetingCaptureError::Capture("latest_full_tex unavailable".to_string())
        })?;
        let analysis_rt = self.analysis_rt_tex.as_ref().ok_or_else(|| {
            MeetingCaptureError::Capture("analysis_rt_tex unavailable".to_string())
        })?;
        let analysis_staging = self.analysis_staging_tex.as_ref().ok_or_else(|| {
            MeetingCaptureError::Capture("analysis_staging_tex unavailable".to_string())
        })?;

        // Explicitly configure full-range RGB (0..255) on both stream and output to prevent
        // driver limited-range (16..235) clamping.
        // Bitfield layout: Usage(1)=0, RGB_Range(1)=0 (full), YCbCr_Matrix(1)=0,
        // YCbCr_xvYCC(1)=0, Nominal_Range(2)=D3D11_VIDEO_PROCESSOR_NOMINAL_RANGE_0_255 (2).
        let full_range_cs = D3D11_VIDEO_PROCESSOR_COLOR_SPACE {
            _bitfield: (D3D11_VIDEO_PROCESSOR_NOMINAL_RANGE_0_255.0 as u32) << 4,
        };

        let src_rect = RECT {
            left: roi_rect.x as i32,
            top: roi_rect.y as i32,
            right: (roi_rect.x + roi_rect.width) as i32,
            bottom: (roi_rect.y + roi_rect.height) as i32,
        };
        let dst_rect = RECT {
            left: 0,
            top: 0,
            right: dst_w as i32,
            bottom: dst_h as i32,
        };

        let input_desc = D3D11_VIDEO_PROCESSOR_INPUT_VIEW_DESC {
            FourCC: 0,
            ViewDimension: D3D11_VPIV_DIMENSION_TEXTURE2D,
            Anonymous:
                windows::Win32::Graphics::Direct3D11::D3D11_VIDEO_PROCESSOR_INPUT_VIEW_DESC_0 {
                    Texture2D: D3D11_TEX2D_VPIV {
                        MipSlice: 0,
                        ArraySlice: 0,
                    },
                },
        };
        let mut input_view: Option<ID3D11VideoProcessorInputView> = None;
        // SAFETY: `latest_tex` and `enumerator` belong to `video_device`.
        unsafe {
            video_device
                .CreateVideoProcessorInputView(
                    latest_tex,
                    enumerator,
                    &input_desc,
                    Some(&mut input_view),
                )
                .map_err(|e| win_err("CreateVideoProcessorInputView failed", e))?;
        }
        let input_view = input_view.ok_or_else(|| {
            MeetingCaptureError::Capture("CreateVideoProcessorInputView returned null".to_string())
        })?;

        let output_desc = D3D11_VIDEO_PROCESSOR_OUTPUT_VIEW_DESC {
            ViewDimension: D3D11_VPOV_DIMENSION_TEXTURE2D,
            Anonymous:
                windows::Win32::Graphics::Direct3D11::D3D11_VIDEO_PROCESSOR_OUTPUT_VIEW_DESC_0 {
                    Texture2D: D3D11_TEX2D_VPOV { MipSlice: 0 },
                },
        };
        let mut output_view: Option<ID3D11VideoProcessorOutputView> = None;
        // SAFETY: `analysis_rt` has `D3D11_BIND_RENDER_TARGET`.
        unsafe {
            video_device
                .CreateVideoProcessorOutputView(
                    analysis_rt,
                    enumerator,
                    &output_desc,
                    Some(&mut output_view),
                )
                .map_err(|e| win_err("CreateVideoProcessorOutputView failed", e))?;
        }
        let output_view = output_view.ok_or_else(|| {
            MeetingCaptureError::Capture("CreateVideoProcessorOutputView returned null".to_string())
        })?;

        let mut streams = [D3D11_VIDEO_PROCESSOR_STREAM {
            Enable: true.into(),
            OutputIndex: 0,
            InputFrameOrField: 0,
            PastFrames: 0,
            FutureFrames: 0,
            ppPastSurfaces: std::ptr::null_mut(),
            pInputSurface: ManuallyDrop::new(Some(input_view)),
            ppFutureSurfaces: std::ptr::null_mut(),
            ppPastSurfacesRight: std::ptr::null_mut(),
            pInputSurfaceRight: ManuallyDrop::new(None),
            ppFutureSurfacesRight: std::ptr::null_mut(),
        }];

        // SAFETY: All video processor views, rects, and color spaces are valid on this context.
        let blt_res = unsafe {
            video_context.VideoProcessorSetStreamAutoProcessingMode(processor, 0, false);
            video_context.VideoProcessorSetStreamColorSpace(processor, 0, &full_range_cs);
            video_context.VideoProcessorSetOutputColorSpace(processor, &full_range_cs);
            video_context.VideoProcessorSetStreamSourceRect(processor, 0, true, Some(&src_rect));
            video_context.VideoProcessorSetStreamDestRect(processor, 0, true, Some(&dst_rect));
            video_context.VideoProcessorSetOutputTargetRect(processor, true, Some(&dst_rect));
            video_context.VideoProcessorBlt(processor, &output_view, 0, &streams)
        };
        // SAFETY: Release the owned COM interface inside `ManuallyDrop` immediately.
        unsafe {
            ManuallyDrop::drop(&mut streams[0].pInputSurface);
        }
        blt_res.map_err(|e| win_err("VideoProcessorBlt failed", e))?;

        // SAFETY: `analysis_rt` and `analysis_staging` share exact `output_size` and format.
        unsafe {
            self.context.CopyResource(analysis_staging, analysis_rt);
        }

        self.map_staging_texture(analysis_staging, dst_w, dst_h)
    }

    fn copy_and_map_roi(&mut self, roi_rect: PixelRect) -> Result<Vec<u8>> {
        let target_size = PixelSize {
            width: roi_rect.width,
            height: roi_rect.height,
        };
        self.ensure_full_res_staging_tex(target_size)?;

        let latest_tex = self.latest_full_tex.as_ref().ok_or_else(|| {
            MeetingCaptureError::Capture("latest_full_tex unavailable".to_string())
        })?;
        let staging_tex = self.full_res_staging_tex.as_ref().ok_or_else(|| {
            MeetingCaptureError::Capture("full_res_staging_tex unavailable".to_string())
        })?;

        let src_box = D3D11_BOX {
            left: roi_rect.x,
            top: roi_rect.y,
            front: 0,
            right: roi_rect.x + roi_rect.width,
            bottom: roi_rect.y + roi_rect.height,
            back: 1,
        };

        // SAFETY: `src_box` is strictly within `latest_tex`, and `staging_tex` is `(roi_rect.width, roi_rect.height)`.
        unsafe {
            self.context.CopySubresourceRegion(
                staging_tex,
                0,
                0,
                0,
                0,
                latest_tex,
                0,
                Some(&src_box),
            );
        }

        self.map_staging_texture(staging_tex, roi_rect.width, roi_rect.height)
    }

    pub(crate) fn probe_full_frame_zero_black(&mut self, content_size: PixelSize) -> Result<bool> {
        let grid_w = content_size.width.clamp(1, 16);
        let grid_h = content_size.height.clamp(1, 9);
        let probe_size = PixelSize {
            width: grid_w,
            height: grid_h,
        };
        self.ensure_black_probe_staging_tex(probe_size)?;

        let latest_tex = self.latest_full_tex.as_ref().ok_or_else(|| {
            MeetingCaptureError::Capture("latest_full_tex unavailable".to_string())
        })?;
        let probe_tex = self.black_probe_staging_tex.as_ref().ok_or_else(|| {
            MeetingCaptureError::Capture("black_probe_staging_tex unavailable".to_string())
        })?;

        for gy in 0..grid_h {
            let sy = ((gy as u64 * content_size.height as u64) / grid_h as u64)
                .min(content_size.height.saturating_sub(1) as u64) as u32;
            for gx in 0..grid_w {
                let sx = ((gx as u64 * content_size.width as u64) / grid_w as u64)
                    .min(content_size.width.saturating_sub(1) as u64)
                    as u32;
                let src_box = D3D11_BOX {
                    left: sx,
                    top: sy,
                    front: 0,
                    right: sx + 1,
                    bottom: sy + 1,
                    back: 1,
                };
                // SAFETY: Copies a single pixel within `latest_tex` into `probe_tex` at `(gx, gy)`.
                unsafe {
                    self.context.CopySubresourceRegion(
                        probe_tex,
                        0,
                        gx,
                        gy,
                        0,
                        latest_tex,
                        0,
                        Some(&src_box),
                    );
                }
            }
        }

        let probed = self.map_staging_texture(probe_tex, grid_w, grid_h)?;
        Ok(is_bgra_bytes_zero_black(&probed))
    }

    fn map_staging_texture(
        &self,
        staging: &ID3D11Texture2D,
        width: u32,
        height: u32,
    ) -> Result<Vec<u8>> {
        let resource: ID3D11Resource = staging
            .cast()
            .map_err(|e| win_err("Cast staging texture to ID3D11Resource failed", e))?;
        let mut mapped = D3D11_MAPPED_SUBRESOURCE::default();

        // SAFETY: `staging` was created with `D3D11_USAGE_STAGING` and `D3D11_CPU_ACCESS_READ`.
        unsafe {
            self.context
                .Map(&resource, 0, D3D11_MAP_READ, 0, Some(&mut mapped))
                .map_err(|e| win_err("ID3D11DeviceContext::Map failed", e))?;
        }
        let _unmap_guard = MappedReadGuard {
            context: &self.context,
            resource: &resource,
        };

        if mapped.pData.is_null() {
            return Err(MeetingCaptureError::Capture(
                "ID3D11DeviceContext::Map returned null pData pointer".to_string(),
            ));
        }

        let min_row_bytes = (width as usize) * 4;
        if (mapped.RowPitch as usize) < min_row_bytes {
            return Err(MeetingCaptureError::Capture(format!(
                "Mapped RowPitch ({}) smaller than row bytes ({min_row_bytes})",
                mapped.RowPitch
            )));
        }

        // SAFETY: `mapped.pData` is valid for `height` rows of `mapped.RowPitch` bytes until `_unmap_guard` drops.
        let bytes = unsafe {
            unpad_bgra_rows(
                mapped.pData as *const u8,
                mapped.RowPitch as usize,
                width,
                height,
            )
        };
        Ok(bytes)
    }

    fn ensure_video_processor(
        &mut self,
        input_size: PixelSize,
        output_size: PixelSize,
    ) -> Result<()> {
        if self.vp_input_size == Some(input_size)
            && self.vp_output_size == Some(output_size)
            && self.video_enumerator.is_some()
            && self.video_processor.is_some()
        {
            return Ok(());
        }

        let video_device = self.video_device.as_ref().ok_or_else(|| {
            MeetingCaptureError::Capture("ID3D11VideoDevice unavailable".to_string())
        })?;

        let content_desc = D3D11_VIDEO_PROCESSOR_CONTENT_DESC {
            InputFrameFormat: D3D11_VIDEO_FRAME_FORMAT_PROGRESSIVE,
            InputFrameRate: DXGI_RATIONAL {
                Numerator: 60,
                Denominator: 1,
            },
            InputWidth: input_size.width,
            InputHeight: input_size.height,
            OutputFrameRate: DXGI_RATIONAL {
                Numerator: 60,
                Denominator: 1,
            },
            OutputWidth: output_size.width,
            OutputHeight: output_size.height,
            Usage: D3D11_VIDEO_USAGE_PLAYBACK_NORMAL,
        };

        // SAFETY: Valid `D3D11_VIDEO_PROCESSOR_CONTENT_DESC` with non-zero dims.
        let enumerator = unsafe { video_device.CreateVideoProcessorEnumerator(&content_desc) }
            .map_err(|e| win_err("CreateVideoProcessorEnumerator failed", e))?;
        let processor = unsafe { video_device.CreateVideoProcessor(&enumerator, 0) }
            .map_err(|e| win_err("CreateVideoProcessor failed", e))?;

        self.video_enumerator = Some(enumerator);
        self.video_processor = Some(processor);
        self.vp_input_size = Some(input_size);
        self.vp_output_size = Some(output_size);
        Ok(())
    }

    fn ensure_latest_full_tex(&mut self, size: PixelSize) -> Result<()> {
        if self.latest_full_size == Some(size) && self.latest_full_tex.is_some() {
            return Ok(());
        }
        self.has_valid_frame = false;
        self.latest_full_size = None;
        self.latest_full_tex = None;
        let tex = create_texture_2d(
            &self.device,
            size.width,
            size.height,
            D3D11_USAGE_DEFAULT,
            (D3D11_BIND_RENDER_TARGET.0 | D3D11_BIND_SHADER_RESOURCE.0) as u32,
            0,
        )?;
        self.latest_full_tex = Some(tex);
        self.latest_full_size = Some(size);
        Ok(())
    }

    fn ensure_analysis_rt_tex(&mut self, size: PixelSize) -> Result<()> {
        if self.analysis_rt_size == Some(size) && self.analysis_rt_tex.is_some() {
            return Ok(());
        }
        self.analysis_rt_size = None;
        self.analysis_rt_tex = None;
        let tex = create_texture_2d(
            &self.device,
            size.width,
            size.height,
            D3D11_USAGE_DEFAULT,
            D3D11_BIND_RENDER_TARGET.0 as u32,
            0,
        )?;
        self.analysis_rt_tex = Some(tex);
        self.analysis_rt_size = Some(size);
        Ok(())
    }

    fn ensure_analysis_staging_tex(&mut self, size: PixelSize) -> Result<()> {
        if self.analysis_staging_size == Some(size) && self.analysis_staging_tex.is_some() {
            return Ok(());
        }
        self.analysis_staging_size = None;
        self.analysis_staging_tex = None;
        let tex = create_texture_2d(
            &self.device,
            size.width,
            size.height,
            D3D11_USAGE_STAGING,
            0,
            D3D11_CPU_ACCESS_READ.0 as u32,
        )?;
        self.analysis_staging_tex = Some(tex);
        self.analysis_staging_size = Some(size);
        Ok(())
    }

    fn ensure_full_res_staging_tex(&mut self, size: PixelSize) -> Result<()> {
        if self.full_res_staging_size == Some(size) && self.full_res_staging_tex.is_some() {
            return Ok(());
        }
        self.full_res_staging_size = None;
        self.full_res_staging_tex = None;
        let tex = create_texture_2d(
            &self.device,
            size.width,
            size.height,
            D3D11_USAGE_STAGING,
            0,
            D3D11_CPU_ACCESS_READ.0 as u32,
        )?;
        self.full_res_staging_tex = Some(tex);
        self.full_res_staging_size = Some(size);
        Ok(())
    }

    fn ensure_black_probe_staging_tex(&mut self, size: PixelSize) -> Result<()> {
        if self.black_probe_staging_size == Some(size) && self.black_probe_staging_tex.is_some() {
            return Ok(());
        }
        self.black_probe_staging_size = None;
        self.black_probe_staging_tex = None;
        let tex = create_texture_2d(
            &self.device,
            size.width,
            size.height,
            D3D11_USAGE_STAGING,
            0,
            D3D11_CPU_ACCESS_READ.0 as u32,
        )?;
        self.black_probe_staging_tex = Some(tex);
        self.black_probe_staging_size = Some(size);
        Ok(())
    }
}

fn create_texture_2d(
    device: &ID3D11Device,
    width: u32,
    height: u32,
    usage: windows::Win32::Graphics::Direct3D11::D3D11_USAGE,
    bind_flags: u32,
    cpu_access_flags: u32,
) -> Result<ID3D11Texture2D> {
    let desc = D3D11_TEXTURE2D_DESC {
        Width: width.max(1),
        Height: height.max(1),
        MipLevels: 1,
        ArraySize: 1,
        Format: DXGI_FORMAT_B8G8R8A8_UNORM,
        SampleDesc: DXGI_SAMPLE_DESC {
            Count: 1,
            Quality: 0,
        },
        Usage: usage,
        BindFlags: bind_flags,
        CPUAccessFlags: cpu_access_flags,
        MiscFlags: D3D11_RESOURCE_MISC_FLAG(0).0 as u32,
    };

    let mut tex: Option<ID3D11Texture2D> = None;
    // SAFETY: `desc` has valid dimensions and format.
    unsafe {
        device
            .CreateTexture2D(&desc, None, Some(&mut tex))
            .map_err(|e| win_err("CreateTexture2D failed", e))?;
    }
    tex.ok_or_else(|| MeetingCaptureError::Capture("CreateTexture2D returned null".to_string()))
}
