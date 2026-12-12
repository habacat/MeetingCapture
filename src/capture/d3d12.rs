use crate::capture::com::win_err;
use crate::capture::types::{
    CapturedAnalysisFrame, build_low_res_from_bgra, is_bgra_bytes_zero_black, monotonic_ms,
    unpad_bgra_rows,
};
use crate::config::types::{
    ActiveGpuBackend, MeetingCaptureError, NormalizedRoi, PixelFormat, PixelRect, PixelSize,
    RawImageFrame, Result,
};
use std::mem::ManuallyDrop;
use windows::Graphics::DirectX::Direct3D11::IDirect3DDevice;
use windows::Win32::Foundation::GENERIC_ALL;
use windows::Win32::Foundation::{CloseHandle, HANDLE, WAIT_OBJECT_0, WAIT_TIMEOUT};
use windows::Win32::Graphics::Direct3D::{D3D_DRIVER_TYPE_UNKNOWN, D3D_FEATURE_LEVEL_11_0};
use windows::Win32::Graphics::Direct3D11::{
    D3D11_BOX, D3D11_CREATE_DEVICE_BGRA_SUPPORT, D3D11_SDK_VERSION, D3D11_TEXTURE2D_DESC,
    D3D11CreateDevice, ID3D11Device, ID3D11Device5, ID3D11DeviceContext, ID3D11DeviceContext4,
    ID3D11Fence, ID3D11Multithread, ID3D11Texture2D,
};
use windows::Win32::Graphics::Direct3D12::{
    D3D12_BOX, D3D12_COMMAND_LIST_TYPE_DIRECT, D3D12_COMMAND_QUEUE_DESC,
    D3D12_COMMAND_QUEUE_FLAG_NONE, D3D12_CPU_PAGE_PROPERTY_UNKNOWN, D3D12_FENCE_FLAG_NONE,
    D3D12_FENCE_FLAG_SHARED, D3D12_HEAP_FLAG_NONE, D3D12_HEAP_FLAG_SHARED, D3D12_HEAP_PROPERTIES,
    D3D12_HEAP_TYPE_DEFAULT, D3D12_HEAP_TYPE_READBACK, D3D12_MEMORY_POOL_UNKNOWN,
    D3D12_PLACED_SUBRESOURCE_FOOTPRINT, D3D12_RANGE, D3D12_RESOURCE_DESC,
    D3D12_RESOURCE_DIMENSION_BUFFER, D3D12_RESOURCE_DIMENSION_TEXTURE2D,
    D3D12_RESOURCE_FLAG_ALLOW_RENDER_TARGET, D3D12_RESOURCE_FLAG_ALLOW_SIMULTANEOUS_ACCESS,
    D3D12_RESOURCE_FLAG_NONE, D3D12_RESOURCE_STATE_COMMON, D3D12_RESOURCE_STATE_COPY_DEST,
    D3D12_SUBRESOURCE_FOOTPRINT, D3D12_TEXTURE_COPY_LOCATION, D3D12_TEXTURE_COPY_LOCATION_0,
    D3D12_TEXTURE_COPY_TYPE_PLACED_FOOTPRINT, D3D12_TEXTURE_COPY_TYPE_SUBRESOURCE_INDEX,
    D3D12_TEXTURE_DATA_PITCH_ALIGNMENT, D3D12_TEXTURE_DATA_PLACEMENT_ALIGNMENT,
    D3D12_TEXTURE_LAYOUT_ROW_MAJOR, D3D12_TEXTURE_LAYOUT_UNKNOWN, D3D12CreateDevice,
    ID3D12CommandAllocator, ID3D12CommandList, ID3D12CommandQueue, ID3D12Device, ID3D12Fence,
    ID3D12GraphicsCommandList, ID3D12Resource,
};
use windows::Win32::Graphics::Dxgi::Common::{
    DXGI_FORMAT_B8G8R8A8_UNORM, DXGI_FORMAT_UNKNOWN, DXGI_SAMPLE_DESC,
};
use windows::Win32::Graphics::Dxgi::{
    CreateDXGIFactory1, DXGI_ADAPTER_FLAG_SOFTWARE, IDXGIAdapter1, IDXGIDevice, IDXGIFactory4,
};
use windows::Win32::System::Threading::WaitForSingleObject;
use windows::Win32::System::WinRT::Direct3D11::CreateDirect3D11DeviceFromDXGIDevice;
use windows::core::Interface;

struct OwnedGpuHandle(HANDLE);

impl OwnedGpuHandle {
    fn raw(&self) -> HANDLE {
        self.0
    }

    fn is_invalid(&self) -> bool {
        self.0.is_invalid()
    }

    fn close(&mut self) {
        if !self.0.is_invalid() {
            // SAFETY: Valid Win32 event handle exclusively owned by this guard.
            unsafe {
                let _ = CloseHandle(self.0);
            }
            self.0 = HANDLE::default();
        }
    }
}

impl Drop for OwnedGpuHandle {
    fn drop(&mut self) {
        self.close();
    }
}

struct D3D12ReadbackMapGuard<'a> {
    resource: &'a ID3D12Resource,
}

impl<'a> Drop for D3D12ReadbackMapGuard<'a> {
    fn drop(&mut self) {
        let written_empty = D3D12_RANGE { Begin: 0, End: 0 };
        // SAFETY: Matches a successful `ID3D12Resource::Map` for CPU read-only access.
        unsafe {
            self.resource.Unmap(0, Some(&written_empty));
        }
    }
}

pub struct D3D12Pipeline {
    // Field drop order is still reinforced by explicit `Drop` teardown.
    shared_texture: Option<ID3D11Texture2D>,
    d3d11_device: Option<ID3D11Device>,
    copy_fence: ID3D12Fence,
    producer_fence: ID3D11Fence,
    producer_context: ID3D11DeviceContext4,
    copy_id: u64,
    direct3d_device: Option<IDirect3DDevice>,
    readback_buf: Option<ID3D12Resource>,
    readback_capacity: u64,
    black_probe_buf: Option<ID3D12Resource>,
    black_probe_capacity: u64,
    latest_full_tex: Option<ID3D12Resource>,
    latest_full_size: Option<PixelSize>,
    has_valid_frame: bool,
    command_list: Option<ID3D12GraphicsCommandList>,
    command_allocator: Option<ID3D12CommandAllocator>,
    fence: Option<ID3D12Fence>,
    fence_value: u64,
    fence_event: OwnedGpuHandle,
    cmd_list_open: bool,
    gpu_in_flight: bool,
    command_queue: Option<ID3D12CommandQueue>,
    device: Option<ID3D12Device>,
    is_warp: bool,
}

// SAFETY: `D3D12Pipeline` owns thread-safe D3D12/D3D11 COM interfaces, an agile `IDirect3DDevice`,
// and a Win32 event `HANDLE`; all mutable operations are serialized via `&mut self` / `Mutex`.
unsafe impl Send for D3D12Pipeline {}

impl D3D12Pipeline {
    /// A native D3D11 producer owns the WGC pool. D3D12 reads a shared copy
    /// on the same adapter, so WGC surfaces never cross an API boundary.
    pub fn new() -> Result<Self> {
        match Self::create_internal(false) {
            Ok(pipeline) => Ok(pipeline),
            Err(hw_err) => {
                tracing::warn!(
                    "D3D12 hardware initialization failed ({hw_err}); falling back to WARP adapter"
                );
                Self::create_internal(true)
            }
        }
    }

    pub fn new_hardware() -> Result<Self> {
        Self::create_internal(false)
    }

    pub fn new_warp() -> Result<Self> {
        Self::create_internal(true)
    }

    fn create_internal(use_warp: bool) -> Result<Self> {
        let device: ID3D12Device = if use_warp {
            // SAFETY: Creates DXGI factory and enumerates the WARP adapter for D3D12.
            let factory = unsafe { CreateDXGIFactory1::<IDXGIFactory4>() }
                .map_err(|e| win_err("CreateDXGIFactory1<IDXGIFactory4> failed", e))?;
            let warp_adapter = unsafe { factory.EnumWarpAdapter::<IDXGIAdapter1>() }
                .map_err(|e| win_err("IDXGIFactory4::EnumWarpAdapter failed", e))?;
            let mut dev: Option<ID3D12Device> = None;
            unsafe {
                D3D12CreateDevice(&warp_adapter, D3D_FEATURE_LEVEL_11_0, &mut dev)
                    .map_err(|e| win_err("D3D12CreateDevice(WARP) failed", e))?;
            }
            dev.ok_or_else(|| {
                MeetingCaptureError::Capture(
                    "D3D12CreateDevice(WARP) returned null device".to_string(),
                )
            })?
        } else {
            // Enumerate DXGI adapters explicitly and skip `DXGI_ADAPTER_FLAG_SOFTWARE` (WARP)
            // so headless/VM systems never misclassify WARP as hardware D3D12, and multi-GPU
            // systems can select a secondary D3D12 hardware adapter if adapter 0 lacks support.
            let factory = unsafe { CreateDXGIFactory1::<IDXGIFactory4>() }
                .map_err(|e| win_err("CreateDXGIFactory1<IDXGIFactory4> failed", e))?;
            let mut hw_device: Option<ID3D12Device> = None;
            let mut last_err: Option<windows::core::Error> = None;
            let mut idx = 0u32;
            while let Ok(adapter) = unsafe { factory.EnumAdapters1(idx) } {
                idx = idx.saturating_add(1);
                let Ok(desc) = (unsafe { adapter.GetDesc1() }) else {
                    continue;
                };
                if (desc.Flags & (DXGI_ADAPTER_FLAG_SOFTWARE.0 as u32)) != 0 {
                    continue;
                }
                let mut dev: Option<ID3D12Device> = None;
                match unsafe { D3D12CreateDevice(&adapter, D3D_FEATURE_LEVEL_11_0, &mut dev) } {
                    Ok(()) if dev.is_some() => {
                        hw_device = dev;
                        break;
                    }
                    Ok(()) => {}
                    Err(e) => {
                        last_err = Some(e);
                    }
                }
            }
            hw_device.ok_or_else(|| {
                if let Some(err) = last_err {
                    win_err("D3D12CreateDevice(Hardware) failed", err)
                } else {
                    MeetingCaptureError::Capture(
                        "No hardware DXGI adapter supporting D3D12 FL11_0 found".to_string(),
                    )
                }
            })?
        };

        let queue_desc = D3D12_COMMAND_QUEUE_DESC {
            Type: D3D12_COMMAND_LIST_TYPE_DIRECT,
            Priority: 0,
            Flags: D3D12_COMMAND_QUEUE_FLAG_NONE,
            NodeMask: 0,
        };
        // SAFETY: Valid direct command queue descriptor on `device`.
        let command_queue: ID3D12CommandQueue =
            unsafe { device.CreateCommandQueue(&queue_desc) }
                .map_err(|e| win_err("CreateCommandQueue failed", e))?;

        let command_allocator: ID3D12CommandAllocator =
            unsafe { device.CreateCommandAllocator(D3D12_COMMAND_LIST_TYPE_DIRECT) }
                .map_err(|e| win_err("CreateCommandAllocator failed", e))?;

        let command_list: ID3D12GraphicsCommandList = unsafe {
            device.CreateCommandList(0, D3D12_COMMAND_LIST_TYPE_DIRECT, &command_allocator, None)
        }
        .map_err(|e| win_err("CreateCommandList failed", e))?;

        // Close immediately so the command list starts in a clean closed state prior to Reset().
        unsafe {
            command_list
                .Close()
                .map_err(|e| win_err("Initial ID3D12GraphicsCommandList::Close failed", e))?;
        }

        let fence: ID3D12Fence = unsafe { device.CreateFence(0, D3D12_FENCE_FLAG_NONE) }
            .map_err(|e| win_err("CreateFence failed", e))?;

        let fence_event = create_unnamed_auto_reset_event()?;

        let mut producer = None;
        let mut context = None;
        // SAFETY: Resolve by adapter LUID, including WARP. Shared textures and
        // fences must be opened on the same physical adapter as the D3D12 queue.
        unsafe {
            let factory: IDXGIFactory4 =
                CreateDXGIFactory1().map_err(|e| win_err("DXGI factory", e))?;
            let adapter: IDXGIAdapter1 = factory
                .EnumAdapterByLuid(device.GetAdapterLuid())
                .map_err(|e| win_err("Find capture adapter", e))?;
            D3D11CreateDevice(
                &adapter,
                D3D_DRIVER_TYPE_UNKNOWN,
                Default::default(),
                D3D11_CREATE_DEVICE_BGRA_SUPPORT,
                Some(&[D3D_FEATURE_LEVEL_11_0]),
                D3D11_SDK_VERSION,
                Some(&mut producer),
                None,
                Some(&mut context),
            )
            .map_err(|e| win_err("Create native WGC device", e))?;
        }
        let d3d11_device =
            producer.ok_or_else(|| MeetingCaptureError::Capture("Missing WGC device".into()))?;
        let d3d11_context: ID3D11DeviceContext =
            context.ok_or_else(|| MeetingCaptureError::Capture("Missing WGC context".into()))?;
        let mt: ID3D11Multithread = d3d11_context
            .cast()
            .map_err(|e| win_err("WGC context protection", e))?;
        let producer_context: ID3D11DeviceContext4 = d3d11_context
            .cast()
            .map_err(|e| win_err("WGC producer context", e))?;
        let dxgi: IDXGIDevice = d3d11_device
            .cast()
            .map_err(|e| win_err("WGC DXGI device", e))?;
        let producer_device: ID3D11Device5 = d3d11_device
            .cast()
            .map_err(|e| win_err("WGC shared fences", e))?;
        // SAFETY: All handles are process-local. Closing a handle after opening
        // the COM object does not release the object referenced by the device.
        let (direct3d_device, copy_fence, producer_fence) = unsafe {
            let _ = mt.SetMultithreadProtected(true);
            let direct3d_device = CreateDirect3D11DeviceFromDXGIDevice(&dxgi)
                .and_then(|d| d.cast::<IDirect3DDevice>())
                .map_err(|e| win_err("Create WinRT WGC device", e))?;
            let fence: ID3D12Fence = device
                .CreateFence(0, D3D12_FENCE_FLAG_SHARED)
                .map_err(|e| win_err("Create shared fence", e))?;
            let handle = OwnedGpuHandle(
                device
                    .CreateSharedHandle(&fence, None, GENERIC_ALL.0, None)
                    .map_err(|e| win_err("Share capture fence", e))?,
            );
            let mut producer_fence = None;
            producer_device
                .OpenSharedFence::<ID3D11Fence>(handle.raw(), &mut producer_fence)
                .map_err(|e| win_err("Open capture fence", e))?;
            let producer_fence = producer_fence
                .ok_or_else(|| MeetingCaptureError::Capture("Missing producer fence".into()))?;
            (direct3d_device, fence, producer_fence)
        };

        let mut pipeline = Self {
            shared_texture: None,
            d3d11_device: Some(d3d11_device),
            producer_fence,
            copy_fence,
            producer_context,
            copy_id: 0,
            direct3d_device: Some(direct3d_device),
            readback_buf: None,
            readback_capacity: 0,
            black_probe_buf: None,
            black_probe_capacity: 0,
            latest_full_tex: None,
            latest_full_size: None,
            has_valid_frame: false,
            command_list: Some(command_list),
            command_allocator: Some(command_allocator),
            fence: Some(fence),
            fence_value: 0,
            fence_event,
            cmd_list_open: false,
            gpu_in_flight: false,
            command_queue: Some(command_queue),
            device: Some(device),
            is_warp: use_warp,
        };
        pipeline.ensure_latest_full_tex(PixelSize {
            width: 16,
            height: 16,
        })?;
        Ok(pipeline)
    }

    pub fn active_backend(&self) -> ActiveGpuBackend {
        if self.is_warp {
            ActiveGpuBackend::Direct3D12Warp
        } else {
            ActiveGpuBackend::Direct3D12Hardware
        }
    }

    pub fn is_warp(&self) -> bool {
        self.is_warp
    }

    pub fn d3d12_device(&self) -> &ID3D12Device {
        self.device
            .as_ref()
            .expect("D3D12 device valid while pipeline is alive")
    }

    pub fn d3d11_device(&self) -> &ID3D11Device {
        self.d3d11_device
            .as_ref()
            .expect("Native D3D11 device valid while pipeline is alive")
    }

    pub fn direct3d_device(&self) -> &IDirect3DDevice {
        self.direct3d_device
            .as_ref()
            .expect("IDirect3DDevice valid while pipeline is alive")
    }

    pub fn latest_full_size(&self) -> Option<PixelSize> {
        if self.has_valid_frame {
            self.latest_full_size
        } else {
            None
        }
    }

    pub fn check_device_status(&self) -> Result<()> {
        let device = self.d3d12_device();
        // SAFETY: Read-only health queries. Losing either device invalidates the shared texture.
        unsafe { self.d3d11_device().GetDeviceRemovedReason() }
            .map_err(|e| win_err("WGC producer device lost", e))?;
        unsafe { device.GetDeviceRemovedReason() }
            .map_err(|e| win_err("D3D12 GetDeviceRemovedReason reported device loss", e))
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
        let _ = self.copy_to_shared_texture(src_tex, content_size)?;
        self.has_valid_frame = true;
        Ok(())
    }

    pub fn reset(&mut self) -> Result<()> {
        let rebuilt = match Self::create_internal(self.is_warp) {
            Ok(p) => p,
            Err(_) if !self.is_warp => Self::create_internal(true)?,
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
        let effective_size = self.copy_to_shared_texture(src_tex, content_size)?;
        self.has_valid_frame = true;

        let roi_rect = roi.to_pixel_rect(effective_size.width, effective_size.height);
        let mono_ms = monotonic_ms();
        let bgra_roi = self.copy_roi_to_readback_and_map(roi_rect)?;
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
            MeetingCaptureError::Capture("Failed to build D3D12 downscaled LowResFrame".to_string())
        })?;

        Ok(CapturedAnalysisFrame {
            low_res,
            content_size: effective_size,
            roi_used: roi,
            active_backend: self.active_backend(),
            used_gpu_scaler: false,
        })
    }

    fn copy_to_shared_texture(
        &mut self,
        src_tex: &ID3D11Texture2D,
        content_size: PixelSize,
    ) -> Result<PixelSize> {
        let mut src_desc = D3D11_TEXTURE2D_DESC::default();
        // SAFETY: Queries immutable dimensions from a valid `ID3D11Texture2D`.
        unsafe {
            src_tex.GetDesc(&mut src_desc);
        }
        let effective_w = content_size.width.min(src_desc.Width).max(1);
        let effective_h = content_size.height.min(src_desc.Height).max(1);
        let effective_size = PixelSize {
            width: effective_w,
            height: effective_h,
        };

        // A previous readback can have timed out. Never overwrite an in-flight source.
        if self.gpu_in_flight {
            self.wait_for_gpu_idle()?;
        }
        self.ensure_latest_full_tex(effective_size)?;

        let shared = self
            .shared_texture
            .as_ref()
            .ok_or_else(|| MeetingCaptureError::Capture("Shared texture unavailable".into()))?;
        let queue = self
            .command_queue
            .as_ref()
            .ok_or_else(|| MeetingCaptureError::Capture("D3D12 queue unavailable".into()))?;
        let src_box = D3D11_BOX {
            left: 0,
            top: 0,
            front: 0,
            right: effective_w,
            bottom: effective_h,
            back: 1,
        };
        // All D3D12 reads finish before returning to this thread. The reverse
        // direction is asynchronous: order the read after the native GPU copy.
        self.copy_id += 1;
        unsafe {
            self.producer_context.CopySubresourceRegion(
                shared,
                0,
                0,
                0,
                0,
                src_tex,
                0,
                Some(&src_box),
            );
            self.producer_context
                .Signal(&self.producer_fence, self.copy_id)
                .map_err(|e| win_err("Signal capture copy", e))?;
            self.producer_context.Flush();
            queue
                .Wait(&self.copy_fence, self.copy_id)
                .map_err(|e| win_err("Wait for capture copy", e))?;
        }
        Ok(effective_size)
    }

    pub fn readback_latest_high_res_roi(&mut self, roi: NormalizedRoi) -> Result<RawImageFrame> {
        let content_size = self.latest_full_size().ok_or_else(|| {
            MeetingCaptureError::Capture(
                "No captured frame available in D3D12 latest_full_tex for high-res ROI readback"
                    .to_string(),
            )
        })?;
        let roi_rect = roi.to_pixel_rect(content_size.width, content_size.height);
        let data = self.copy_roi_to_readback_and_map(roi_rect)?;
        Ok(RawImageFrame {
            width: roi_rect.width,
            height: roi_rect.height,
            format: PixelFormat::Bgra8,
            data,
        })
    }

    fn copy_roi_to_readback_and_map(&mut self, roi_rect: PixelRect) -> Result<Vec<u8>> {
        let roi_desc = D3D12_RESOURCE_DESC {
            Dimension: D3D12_RESOURCE_DIMENSION_TEXTURE2D,
            Alignment: 0,
            Width: roi_rect.width.max(1) as u64,
            Height: roi_rect.height.max(1),
            DepthOrArraySize: 1,
            MipLevels: 1,
            Format: DXGI_FORMAT_B8G8R8A8_UNORM,
            SampleDesc: DXGI_SAMPLE_DESC {
                Count: 1,
                Quality: 0,
            },
            Layout: D3D12_TEXTURE_LAYOUT_UNKNOWN,
            Flags: D3D12_RESOURCE_FLAG_NONE,
        };

        let mut layout = D3D12_PLACED_SUBRESOURCE_FOOTPRINT::default();
        let mut total_bytes: u64 = 0;
        {
            let device = self.d3d12_device();
            // SAFETY: Computes 256-byte row-pitch aligned copyable footprint for `roi_desc`.
            unsafe {
                device.GetCopyableFootprints(
                    &roi_desc,
                    0,
                    1,
                    0,
                    Some(&mut layout),
                    None,
                    None,
                    Some(&mut total_bytes),
                );
            }
        }
        if total_bytes == 0 || layout.Footprint.RowPitch < roi_rect.width * 4 {
            return Err(MeetingCaptureError::Capture(
                "GetCopyableFootprints returned invalid footprint".to_string(),
            ));
        }

        self.ensure_readback_buf(total_bytes)?;

        self.ensure_command_list_ready_for_reset()?;

        let allocator = self
            .command_allocator
            .as_ref()
            .ok_or_else(|| MeetingCaptureError::Capture("CommandAllocator missing".to_string()))?;
        let command_list = self
            .command_list
            .as_ref()
            .ok_or_else(|| MeetingCaptureError::Capture("CommandList missing".to_string()))?;
        let command_queue = self
            .command_queue
            .as_ref()
            .ok_or_else(|| MeetingCaptureError::Capture("CommandQueue missing".to_string()))?;
        let latest_tex = self
            .latest_full_tex
            .as_ref()
            .ok_or_else(|| MeetingCaptureError::Capture("latest_full_tex missing".to_string()))?;
        let readback_buf = self
            .readback_buf
            .as_ref()
            .ok_or_else(|| MeetingCaptureError::Capture("readback_buf missing".to_string()))?;

        let cmd_list_base: ID3D12CommandList = command_list
            .cast()
            .map_err(|e| win_err("Cast to ID3D12CommandList failed", e))?;

        // SAFETY: Prior fence wait guaranteed allocator/command_list are idle.
        unsafe {
            allocator
                .Reset()
                .map_err(|e| win_err("ID3D12CommandAllocator::Reset failed", e))?;
            command_list
                .Reset(allocator, None)
                .map_err(|e| win_err("ID3D12GraphicsCommandList::Reset failed", e))?;
        }
        self.cmd_list_open = true;

        let mut src_loc = D3D12_TEXTURE_COPY_LOCATION {
            pResource: ManuallyDrop::new(Some(latest_tex.clone())),
            Type: D3D12_TEXTURE_COPY_TYPE_SUBRESOURCE_INDEX,
            Anonymous: D3D12_TEXTURE_COPY_LOCATION_0 {
                SubresourceIndex: 0,
            },
        };
        let mut dst_loc = D3D12_TEXTURE_COPY_LOCATION {
            pResource: ManuallyDrop::new(Some(readback_buf.clone())),
            Type: D3D12_TEXTURE_COPY_TYPE_PLACED_FOOTPRINT,
            Anonymous: D3D12_TEXTURE_COPY_LOCATION_0 {
                PlacedFootprint: layout,
            },
        };
        let src_box = D3D12_BOX {
            left: roi_rect.x,
            top: roi_rect.y,
            front: 0,
            right: roi_rect.x + roi_rect.width,
            bottom: roi_rect.y + roi_rect.height,
            back: 1,
        };

        // SAFETY: `latest_tex` is in `COPY_SOURCE`, `readback_buf` is in `COPY_DEST`, and `src_box` is within bounds.
        unsafe {
            command_list.CopyTextureRegion(&dst_loc, 0, 0, 0, &src_loc, Some(&src_box));
            ManuallyDrop::drop(&mut src_loc.pResource);
            ManuallyDrop::drop(&mut dst_loc.pResource);
            command_list
                .Close()
                .map_err(|e| win_err("ID3D12GraphicsCommandList::Close failed", e))?;
        }
        self.cmd_list_open = false;
        self.gpu_in_flight = true;
        unsafe {
            command_queue.ExecuteCommandLists(&[Some(cmd_list_base)]);
        }

        self.wait_for_gpu_idle()?;

        let readback_buf = self
            .readback_buf
            .as_ref()
            .ok_or_else(|| MeetingCaptureError::Capture("readback_buf missing".to_string()))?;
        let read_range = D3D12_RANGE {
            Begin: 0,
            End: total_bytes as usize,
        };
        let mut mapped_ptr: *mut core::ffi::c_void = std::ptr::null_mut();
        // SAFETY: GPU fence completed; mapping `readback_buf` for CPU read.
        unsafe {
            readback_buf
                .Map(0, Some(&read_range), Some(&mut mapped_ptr))
                .map_err(|e| win_err("D3D12 readback ID3D12Resource::Map failed", e))?;
        }
        let _unmap_guard = D3D12ReadbackMapGuard {
            resource: readback_buf,
        };

        if mapped_ptr.is_null() {
            return Err(MeetingCaptureError::Capture(
                "D3D12 readback Map returned null pointer".to_string(),
            ));
        }

        // SAFETY: `mapped_ptr` is valid for `total_bytes` with `layout.Footprint.RowPitch` stride.
        let bytes = unsafe {
            let start = (mapped_ptr as *const u8).add(layout.Offset as usize);
            unpad_bgra_rows(
                start,
                layout.Footprint.RowPitch as usize,
                roi_rect.width,
                roi_rect.height,
            )
        };
        Ok(bytes)
    }

    pub(crate) fn probe_full_frame_zero_black(&mut self, content_size: PixelSize) -> Result<bool> {
        let grid_w = content_size.width.clamp(1, 16);
        let grid_h = content_size.height.clamp(1, 9);
        let sample_count = (grid_w * grid_h) as u64;
        let slot_stride = D3D12_TEXTURE_DATA_PLACEMENT_ALIGNMENT as u64; // 512 bytes >= 256 pitch
        let total_bytes = sample_count * slot_stride;
        self.ensure_black_probe_buf(total_bytes)?;

        self.ensure_command_list_ready_for_reset()?;

        let allocator = self
            .command_allocator
            .as_ref()
            .ok_or_else(|| MeetingCaptureError::Capture("CommandAllocator missing".to_string()))?;
        let command_list = self
            .command_list
            .as_ref()
            .ok_or_else(|| MeetingCaptureError::Capture("CommandList missing".to_string()))?;
        let command_queue = self
            .command_queue
            .as_ref()
            .ok_or_else(|| MeetingCaptureError::Capture("CommandQueue missing".to_string()))?;
        let latest_tex = self
            .latest_full_tex
            .as_ref()
            .ok_or_else(|| MeetingCaptureError::Capture("latest_full_tex missing".to_string()))?;
        let probe_buf = self
            .black_probe_buf
            .as_ref()
            .ok_or_else(|| MeetingCaptureError::Capture("black_probe_buf missing".to_string()))?;

        let cmd_list_base: ID3D12CommandList = command_list
            .cast()
            .map_err(|e| win_err("Cast to ID3D12CommandList failed", e))?;

        unsafe {
            allocator
                .Reset()
                .map_err(|e| win_err("CommandAllocator::Reset (black probe) failed", e))?;
            command_list
                .Reset(allocator, None)
                .map_err(|e| win_err("CommandList::Reset (black probe) failed", e))?;
        }
        self.cmd_list_open = true;

        let mut idx: u64 = 0;
        for gy in 0..grid_h {
            let sy = ((gy as u64 * content_size.height as u64) / grid_h as u64)
                .min(content_size.height.saturating_sub(1) as u64) as u32;
            for gx in 0..grid_w {
                let sx = ((gx as u64 * content_size.width as u64) / grid_w as u64)
                    .min(content_size.width.saturating_sub(1) as u64)
                    as u32;
                let offset = idx * slot_stride;
                idx += 1;

                let mut src_loc = D3D12_TEXTURE_COPY_LOCATION {
                    pResource: ManuallyDrop::new(Some(latest_tex.clone())),
                    Type: D3D12_TEXTURE_COPY_TYPE_SUBRESOURCE_INDEX,
                    Anonymous: D3D12_TEXTURE_COPY_LOCATION_0 {
                        SubresourceIndex: 0,
                    },
                };
                let mut dst_loc = D3D12_TEXTURE_COPY_LOCATION {
                    pResource: ManuallyDrop::new(Some(probe_buf.clone())),
                    Type: D3D12_TEXTURE_COPY_TYPE_PLACED_FOOTPRINT,
                    Anonymous: D3D12_TEXTURE_COPY_LOCATION_0 {
                        PlacedFootprint: D3D12_PLACED_SUBRESOURCE_FOOTPRINT {
                            Offset: offset,
                            Footprint: D3D12_SUBRESOURCE_FOOTPRINT {
                                Format: DXGI_FORMAT_B8G8R8A8_UNORM,
                                Width: 1,
                                Height: 1,
                                Depth: 1,
                                RowPitch: D3D12_TEXTURE_DATA_PITCH_ALIGNMENT,
                            },
                        },
                    },
                };
                let src_box = D3D12_BOX {
                    left: sx,
                    top: sy,
                    front: 0,
                    right: sx + 1,
                    bottom: sy + 1,
                    back: 1,
                };
                // SAFETY: Valid 1x1 copy to 512-byte-aligned readback slot.
                unsafe {
                    command_list.CopyTextureRegion(&dst_loc, 0, 0, 0, &src_loc, Some(&src_box));
                    ManuallyDrop::drop(&mut src_loc.pResource);
                    ManuallyDrop::drop(&mut dst_loc.pResource);
                }
            }
        }

        unsafe {
            command_list
                .Close()
                .map_err(|e| win_err("CommandList::Close (black probe) failed", e))?;
        }
        self.cmd_list_open = false;
        self.gpu_in_flight = true;
        unsafe {
            command_queue.ExecuteCommandLists(&[Some(cmd_list_base)]);
        }

        self.wait_for_gpu_idle()?;

        let probe_buf = self
            .black_probe_buf
            .as_ref()
            .ok_or_else(|| MeetingCaptureError::Capture("black_probe_buf missing".to_string()))?;
        let read_range = D3D12_RANGE {
            Begin: 0,
            End: total_bytes as usize,
        };
        let mut mapped_ptr: *mut core::ffi::c_void = std::ptr::null_mut();
        unsafe {
            probe_buf
                .Map(0, Some(&read_range), Some(&mut mapped_ptr))
                .map_err(|e| win_err("D3D12 black_probe Map failed", e))?;
        }
        let _unmap_guard = D3D12ReadbackMapGuard {
            resource: probe_buf,
        };
        if mapped_ptr.is_null() {
            return Ok(false);
        }

        for i in 0..sample_count {
            // SAFETY: Each slot starts at `i * 512` and contains at least 4 BGRA bytes.
            let px = unsafe {
                std::slice::from_raw_parts(
                    (mapped_ptr as *const u8).add((i * slot_stride) as usize),
                    4,
                )
            };
            if (px[0] | px[1] | px[2]) != 0 {
                return Ok(false);
            }
        }
        Ok(true)
    }

    fn ensure_latest_full_tex(&mut self, size: PixelSize) -> Result<()> {
        if self.latest_full_size == Some(size)
            && self.latest_full_tex.is_some()
            && self.shared_texture.is_some()
        {
            return Ok(());
        }

        self.has_valid_frame = false;
        self.latest_full_size = None;

        self.shared_texture = None;
        if self.latest_full_tex.is_some() {
            self.wait_for_gpu_idle()?;
            self.latest_full_tex = None;
        }

        let heap_props = D3D12_HEAP_PROPERTIES {
            Type: D3D12_HEAP_TYPE_DEFAULT,
            CPUPageProperty: D3D12_CPU_PAGE_PROPERTY_UNKNOWN,
            MemoryPoolPreference: D3D12_MEMORY_POOL_UNKNOWN,
            CreationNodeMask: 1,
            VisibleNodeMask: 1,
        };
        let tex_desc = D3D12_RESOURCE_DESC {
            Dimension: D3D12_RESOURCE_DIMENSION_TEXTURE2D,
            Alignment: 0,
            Width: size.width.max(1) as u64,
            Height: size.height.max(1),
            DepthOrArraySize: 1,
            MipLevels: 1,
            Format: DXGI_FORMAT_B8G8R8A8_UNORM,
            SampleDesc: DXGI_SAMPLE_DESC {
                Count: 1,
                Quality: 0,
            },
            Layout: D3D12_TEXTURE_LAYOUT_UNKNOWN,
            // Some drivers reject OpenSharedResource1 on a copy-only BGRA
            // texture. Keep render-target compatibility even for a plain copy.
            Flags: D3D12_RESOURCE_FLAG_ALLOW_SIMULTANEOUS_ACCESS
                | D3D12_RESOURCE_FLAG_ALLOW_RENDER_TARGET,
        };

        let device = self.d3d12_device();
        let mut tex: Option<ID3D12Resource> = None;
        // SAFETY: Shared textures start in COMMON and decay to COMMON after D3D12 copies.
        unsafe {
            device
                .CreateCommittedResource(
                    &heap_props,
                    D3D12_HEAP_FLAG_SHARED,
                    &tex_desc,
                    D3D12_RESOURCE_STATE_COMMON,
                    None,
                    &mut tex,
                )
                .map_err(|e| win_err("D3D12 CreateCommittedResource(latest_full_tex) failed", e))?;
        }
        let tex = tex.ok_or_else(|| {
            MeetingCaptureError::Capture("CreateCommittedResource returned null".to_string())
        })?;

        // SAFETY: Both devices belong to the same adapter. The NT handle is
        // used only for this open, never stored or exposed outside this process.
        let device11: ID3D11Device5 = self
            .d3d11_device()
            .cast()
            .map_err(|e| win_err("Get capture device", e))?;
        let shared = unsafe {
            let handle = OwnedGpuHandle(
                device
                    .CreateSharedHandle(&tex, None, GENERIC_ALL.0, None)
                    .map_err(|e| win_err("Share D3D12 texture", e))?,
            );
            device11
                .OpenSharedResource1::<ID3D11Texture2D>(handle.raw())
                .map_err(|e| win_err("Open shared capture texture", e))?
        };
        self.latest_full_tex = Some(tex);
        self.shared_texture = Some(shared);
        self.latest_full_size = Some(size);
        Ok(())
    }

    fn ensure_readback_buf(&mut self, required_bytes: u64) -> Result<()> {
        if self.readback_buf.is_some() && self.readback_capacity >= required_bytes {
            return Ok(());
        }
        if self.readback_buf.is_some() {
            self.wait_for_gpu_idle()?;
            self.readback_buf = None;
            self.readback_capacity = 0;
        }
        let buf = create_readback_buffer(self.d3d12_device(), required_bytes)?;
        self.readback_buf = Some(buf);
        self.readback_capacity = required_bytes;
        Ok(())
    }

    fn ensure_black_probe_buf(&mut self, required_bytes: u64) -> Result<()> {
        if self.black_probe_buf.is_some() && self.black_probe_capacity >= required_bytes {
            return Ok(());
        }
        if self.black_probe_buf.is_some() {
            self.wait_for_gpu_idle()?;
            self.black_probe_buf = None;
            self.black_probe_capacity = 0;
        }
        let buf = create_readback_buffer(self.d3d12_device(), required_bytes)?;
        self.black_probe_buf = Some(buf);
        self.black_probe_capacity = required_bytes;
        Ok(())
    }

    fn ensure_command_list_ready_for_reset(&mut self) -> Result<()> {
        if self.gpu_in_flight {
            self.wait_for_gpu_idle()?;
        }
        if self.cmd_list_open {
            if let Some(list) = self.command_list.as_ref() {
                unsafe {
                    list.Close().map_err(|e| {
                        win_err(
                            "Failed to close previously open ID3D12GraphicsCommandList",
                            e,
                        )
                    })?;
                }
                self.cmd_list_open = false;
            } else {
                return Err(MeetingCaptureError::Capture(
                    "CommandList left open and unavailable; pipeline reset required".to_string(),
                ));
            }
        }
        Ok(())
    }

    fn wait_for_gpu_idle(&mut self) -> Result<()> {
        let Some(queue) = self.command_queue.as_ref() else {
            self.gpu_in_flight = false;
            return Ok(());
        };
        let Some(fence) = self.fence.as_ref() else {
            self.gpu_in_flight = false;
            return Ok(());
        };
        if self.fence_event.is_invalid() {
            self.gpu_in_flight = false;
            return Ok(());
        }

        self.fence_value = self.fence_value.wrapping_add(1);
        if self.fence_value == u64::MAX {
            self.fence_value = 1;
        }
        let target = self.fence_value;

        // SAFETY: Signals `fence` on `queue` and waits on `fence_event` in bounded slices while
        // detecting D3D12 device removal (`GetCompletedValue() == u64::MAX`).
        unsafe {
            let initial_completed = fence.GetCompletedValue();
            if initial_completed == u64::MAX {
                self.check_device_status()?;
                return Err(MeetingCaptureError::Capture(
                    "D3D12 device removed (fence completed value == UINT64_MAX)".to_string(),
                ));
            }

            queue
                .Signal(fence, target)
                .map_err(|e| win_err("ID3D12CommandQueue::Signal failed", e))?;

            let completed = fence.GetCompletedValue();
            if completed == u64::MAX {
                self.check_device_status()?;
                return Err(MeetingCaptureError::Capture(
                    "D3D12 device removed after Signal (fence == UINT64_MAX)".to_string(),
                ));
            }
            if completed < target {
                fence
                    .SetEventOnCompletion(target, self.fence_event.raw())
                    .map_err(|e| win_err("ID3D12Fence::SetEventOnCompletion failed", e))?;
                const SLICE_MS: u32 = 1000;
                const MAX_SLICES: usize = 10;
                let mut signaled = false;
                for _ in 0..MAX_SLICES {
                    let wait = WaitForSingleObject(self.fence_event.raw(), SLICE_MS);
                    if wait == WAIT_OBJECT_0 || wait == WAIT_TIMEOUT {
                        // A late signal from a timed-out wait can wake this event.
                        // Only the counter can prove this submission completed.
                        let value = fence.GetCompletedValue();
                        if value == u64::MAX {
                            self.check_device_status()?;
                            return Err(MeetingCaptureError::Capture(
                                "D3D12 device removed while waiting on fence".to_string(),
                            ));
                        }
                        if value >= target {
                            signaled = true;
                            break;
                        }
                        self.check_device_status()?;
                        continue;
                    }
                    return Err(MeetingCaptureError::Capture(format!(
                        "WaitForSingleObject on D3D12 fence returned 0x{:08X}",
                        wait.0
                    )));
                }
                if !signaled {
                    return Err(MeetingCaptureError::Capture(
                        "Timed out waiting for D3D12 GPU fence completion".to_string(),
                    ));
                }
            }

            let post_completed = fence.GetCompletedValue();
            if post_completed == u64::MAX {
                self.check_device_status()?;
                return Err(MeetingCaptureError::Capture(
                    "D3D12 device removed during fence wait (fence == UINT64_MAX)".to_string(),
                ));
            }
        }
        self.gpu_in_flight = false;
        Ok(())
    }
}

impl Drop for D3D12Pipeline {
    fn drop(&mut self) {
        // 1. Release shared resources & flush D3D11 context.
        self.shared_texture = None;
        // SAFETY: The producer context remains alive through teardown.
        unsafe { self.producer_context.Flush() };
        self.direct3d_device = None;

        // 2. Drain D3D12 command queue via fence before releasing D3D12 resources/lists/allocators.
        let _ = self.wait_for_gpu_idle();
        self.d3d11_device = None;

        // 3. Drop resources, command list, command allocator, fence, close event, queue, device.
        self.readback_buf = None;
        self.black_probe_buf = None;
        self.latest_full_tex = None;
        self.command_list = None;
        self.command_allocator = None;
        self.fence = None;
        self.fence_event.close();
        self.command_queue = None;
        self.device = None;
    }
}

fn create_readback_buffer(device: &ID3D12Device, byte_size: u64) -> Result<ID3D12Resource> {
    let heap_props = D3D12_HEAP_PROPERTIES {
        Type: D3D12_HEAP_TYPE_READBACK,
        CPUPageProperty: D3D12_CPU_PAGE_PROPERTY_UNKNOWN,
        MemoryPoolPreference: D3D12_MEMORY_POOL_UNKNOWN,
        CreationNodeMask: 1,
        VisibleNodeMask: 1,
    };
    let buf_desc = D3D12_RESOURCE_DESC {
        Dimension: D3D12_RESOURCE_DIMENSION_BUFFER,
        Alignment: 0,
        Width: byte_size.max(256),
        Height: 1,
        DepthOrArraySize: 1,
        MipLevels: 1,
        Format: DXGI_FORMAT_UNKNOWN,
        SampleDesc: DXGI_SAMPLE_DESC {
            Count: 1,
            Quality: 0,
        },
        Layout: D3D12_TEXTURE_LAYOUT_ROW_MAJOR,
        Flags: D3D12_RESOURCE_FLAG_NONE,
    };

    let mut buf: Option<ID3D12Resource> = None;
    // SAFETY: Valid D3D12 readback buffer in `COPY_DEST` state.
    unsafe {
        device
            .CreateCommittedResource(
                &heap_props,
                D3D12_HEAP_FLAG_NONE,
                &buf_desc,
                D3D12_RESOURCE_STATE_COPY_DEST,
                None,
                &mut buf,
            )
            .map_err(|e| win_err("D3D12 CreateCommittedResource(readback_buf) failed", e))?;
    }
    buf.ok_or_else(|| {
        MeetingCaptureError::Capture(
            "CreateCommittedResource(readback_buf) returned null".to_string(),
        )
    })
}

fn create_unnamed_auto_reset_event() -> Result<OwnedGpuHandle> {
    #[link(name = "kernel32", kind = "raw-dylib")]
    unsafe extern "system" {
        fn CreateEventW(
            lp_event_attributes: *const core::ffi::c_void,
            b_manual_reset: i32,
            b_initial_state: i32,
            lp_name: *const u16,
        ) -> *mut core::ffi::c_void;
    }
    // SAFETY: Creates an unnamed auto-reset Win32 event with default security descriptor.
    let raw = unsafe { CreateEventW(std::ptr::null(), 0, 0, std::ptr::null()) };
    let handle = HANDLE(raw);
    if handle.is_invalid() {
        Err(win_err(
            "CreateEventW for D3D12 fence failed",
            windows::core::Error::from_thread(),
        ))
    } else {
        Ok(OwnedGpuHandle(handle))
    }
}
