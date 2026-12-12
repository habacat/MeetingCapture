use crate::capture::capabilities::CaptureCapabilities;
use crate::capture::com::{is_device_lost_error, win_err};
use crate::capture::pipeline::GpuCapturePipeline;
use crate::capture::print_window::capture_window_roi_print_window;
use crate::capture::types::{
    CaptureControlCmd, CaptureSessionConfig, CaptureThreadEvent, monotonic_ms,
    normalize_bgra_opaque_alpha, repair_win11_rounded_corners,
};
use crate::config::types::{
    ActiveGpuBackend, GpuBackend, MeetingCaptureError, NormalizedRoi, PixelSize, RawImageFrame,
    Result, WgcCapabilities,
};
use crossbeam_channel::{Receiver, Sender, TrySendError};
use std::cell::Cell;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};
use windows::Foundation::TypedEventHandler;
use windows::Graphics::Capture::{
    Direct3D11CaptureFrame, Direct3D11CaptureFramePool, GraphicsCaptureItem, GraphicsCaptureSession,
};
use windows::Graphics::DirectX::DirectXPixelFormat;
use windows::Graphics::SizeInt32;
use windows::Win32::Foundation::{HWND, RECT};
use windows::Win32::Graphics::Direct3D11::{D3D11_TEXTURE2D_DESC, ID3D11Texture2D};
use windows::Win32::System::WinRT::Direct3D11::IDirect3DDxgiInterfaceAccess;
use windows::Win32::System::WinRT::Graphics::Capture::IGraphicsCaptureItemInterop;
use windows::Win32::UI::WindowsAndMessaging::{GetWindowRect, IsIconic, IsWindow};
use windows::core::{IInspectable, Interface, factory};

struct CaptureRuntimeState {
    pipeline: GpuCapturePipeline,
    config: CaptureSessionConfig,
    pool_size: SizeInt32,
}

/// Ensures `Direct3D11CaptureFrame::Close()` is always invoked on scope exit (including early
/// returns and prior to `pool.Recreate`) so the 2-buffer WGC frame pool can never starve.
struct FrameCloseGuard {
    frame: Option<Direct3D11CaptureFrame>,
    received_ms: u64,
}

impl FrameCloseGuard {
    fn new(frame: Direct3D11CaptureFrame) -> Self {
        Self {
            frame: Some(frame),
            received_ms: monotonic_ms(),
        }
    }

    fn get(&self) -> &Direct3D11CaptureFrame {
        self.frame.as_ref().expect("frame valid until close")
    }

    fn close_now(&mut self) {
        if let Some(frame) = self.frame.take() {
            let _ = frame.Close();
        }
    }
}

impl Drop for FrameCloseGuard {
    fn drop(&mut self) {
        self.close_now();
    }
}

/// Manages a `Windows.Graphics.Capture` session backed by `GpuCapturePipeline`
/// (Direct3D 11 or Direct3D 12 via a shared texture).
///
/// Architecture note (zero-deadlock guarantee):
/// - The WinRT `FrameArrived` callback runs on an internal threadpool thread and ONLY flips an
///   `AtomicBool` + sends a non-blocking `CaptureThreadEvent::FrameAvailable` wake signal.
///   It NEVER acquires `state` mutex, NEVER touches D3D11/D3D12, and NEVER calls `pool.Recreate()`.
/// - All `TryGetNextFrame()`, GPU texture copies, readbacks, and `pool.Recreate()` calls execute
///   exclusively on the owning `mc-capture` thread inside `poll_pending_frame()` /
///   `readback_latest_high_res_roi()`, making WinRT callback self-deadlocks impossible.
pub struct WgcCaptureSession {
    hwnd: isize,
    capabilities: WgcCapabilities,
    state: Mutex<CaptureRuntimeState>,
    event_tx: Sender<CaptureThreadEvent>,
    evict_rx: Option<Receiver<CaptureThreadEvent>>,
    evict_lock: Arc<Mutex<()>>,
    callback_active: Arc<AtomicBool>,
    is_closed: Arc<AtomicBool>,
    is_paused: AtomicBool,
    is_minimized: AtomicBool,
    device_lost: Arc<AtomicBool>,
    // Only the capture thread touches pacing and the frame pool. A single
    // pending lease leaves the other pool slot available to the compositor.
    last_emitted_ms: Cell<Option<u64>>,
    pending_frame: Cell<Option<FrameCloseGuard>>,
    frame_available: Arc<AtomicBool>,
    wgc_frame_count: Cell<u64>,
    acquired_frames: Cell<u64>,
    full_frame_copies: Cell<u64>,
    warn_logged: AtomicBool,
    item: Option<GraphicsCaptureItem>,
    frame_pool: Option<Direct3D11CaptureFramePool>,
    session: Option<GraphicsCaptureSession>,
    frame_token: Option<i64>,
    closed_token: Option<i64>,
}

impl WgcCaptureSession {
    pub fn start(
        hwnd: isize,
        gpu_backend: GpuBackend,
        config: CaptureSessionConfig,
        event_tx: Sender<CaptureThreadEvent>,
    ) -> Result<Self> {
        Self::start_with_backpressure(hwnd, gpu_backend, config, event_tx, None)
    }

    pub fn start_with_backpressure(
        hwnd: isize,
        gpu_backend: GpuBackend,
        config: CaptureSessionConfig,
        event_tx: Sender<CaptureThreadEvent>,
        evict_rx: Option<Receiver<CaptureThreadEvent>>,
    ) -> Result<Self> {
        if hwnd == 0 {
            return Err(MeetingCaptureError::InvalidArgument(
                "Target HWND cannot be 0".to_string(),
            ));
        }
        let raw_hwnd = HWND(hwnd as *mut core::ffi::c_void);
        // SAFETY: `IsWindow` validates `raw_hwnd` before WinRT interop.
        if !unsafe { IsWindow(Some(raw_hwnd)).as_bool() } {
            return Err(MeetingCaptureError::Capture(format!(
                "Target HWND 0x{hwnd:X} is not a valid window"
            )));
        }

        let mut capabilities = CaptureCapabilities::probe_wgc_session_props();
        if !capabilities.wgc_supported {
            return Err(MeetingCaptureError::Capture(
                "Windows Graphics Capture is not supported on this OS".to_string(),
            ));
        }

        let pipeline = GpuCapturePipeline::new(gpu_backend)?;
        capabilities.active_gpu_backend = pipeline.active_backend();
        match capabilities.active_gpu_backend {
            ActiveGpuBackend::Direct3D11Hardware | ActiveGpuBackend::Direct3D11Warp => {
                capabilities.d3d11_supported = true;
            }
            ActiveGpuBackend::Direct3D12Hardware | ActiveGpuBackend::Direct3D12Warp => {
                capabilities.d3d12_supported = true;
            }
            ActiveGpuBackend::None => {}
        }

        let item = create_capture_item_for_window(raw_hwnd)?;
        let initial_size = item
            .Size()
            .map_err(|e| win_err("GraphicsCaptureItem::Size failed", e))?;
        let pool_size = SizeInt32 {
            Width: initial_size.Width.max(1),
            Height: initial_size.Height.max(1),
        };

        let state = Mutex::new(CaptureRuntimeState {
            pipeline,
            config,
            pool_size,
        });

        let is_closed = Arc::new(AtomicBool::new(false));
        let is_paused = AtomicBool::new(false);
        let is_minimized = AtomicBool::new(unsafe { IsIconic(raw_hwnd).as_bool() });
        let device_lost = Arc::new(AtomicBool::new(false));
        let frame_available = Arc::new(AtomicBool::new(false));
        let warn_logged = AtomicBool::new(false);
        let evict_lock = Arc::new(Mutex::new(()));
        let callback_active = Arc::new(AtomicBool::new(false));

        let mut capture = Self {
            hwnd,
            capabilities,
            state,
            event_tx,
            evict_rx,
            evict_lock,
            callback_active,
            is_closed,
            is_paused,
            is_minimized,
            device_lost,
            last_emitted_ms: Cell::new(None),
            pending_frame: Cell::new(None),
            frame_available,
            wgc_frame_count: Cell::new(0),
            acquired_frames: Cell::new(0),
            full_frame_copies: Cell::new(0),
            warn_logged,
            item: Some(item),
            frame_pool: None,
            session: None,
            frame_token: None,
            closed_token: None,
        };

        capture.create_pool_and_session(pool_size)?;
        tracing::info!(
            hwnd = format_args!("0x{hwnd:X}"),
            backend = ?capture.capabilities.active_gpu_backend,
            pool_w = pool_size.Width,
            pool_h = pool_size.Height,
            cursor_toggle = capture.capabilities.cursor_toggle_supported,
            border_toggle = capture.capabilities.border_toggle_supported,
            dirty_region = capture.capabilities.dirty_region_supported,
            "Started WgcCaptureSession"
        );
        Ok(capture)
    }

    pub fn capabilities(&self) -> WgcCapabilities {
        self.capabilities
    }

    pub fn active_backend(&self) -> ActiveGpuBackend {
        self.state
            .lock()
            .map(|s| s.pipeline.active_backend())
            .unwrap_or(ActiveGpuBackend::None)
    }

    pub fn is_closed(&self) -> bool {
        self.is_closed.load(Ordering::Acquire)
    }

    pub fn is_paused(&self) -> bool {
        self.is_paused.load(Ordering::Acquire)
    }

    pub fn is_minimized(&self) -> bool {
        self.is_minimized.load(Ordering::Acquire)
    }

    pub fn needs_device_reset(&self) -> bool {
        self.device_lost.load(Ordering::Acquire)
    }

    pub fn hwnd(&self) -> isize {
        self.hwnd
    }

    pub fn wgc_frame_count(&self) -> u64 {
        self.wgc_frame_count.get()
    }

    /// WGC frames dequeued and successful full-size copies submitted by this session.
    pub fn frame_traffic(&self) -> (u64, u64) {
        (self.acquired_frames.get(), self.full_frame_copies.get())
    }

    pub fn set_paused(&self, paused: bool) {
        self.is_paused.store(paused, Ordering::Release);
        self.last_emitted_ms.set(None);
        if paused {
            self.pending_frame.take();
            if let Ok(mut guard) = self.state.lock() {
                guard.pipeline.invalidate_latest_frame();
            }
        }
    }

    pub fn update_roi(&self, roi: NormalizedRoi) {
        if let Ok(mut guard) = self.state.lock() {
            guard.config.roi = roi;
        }
    }

    pub fn update_config(&self, config: CaptureSessionConfig) {
        let cursor_supported = self.capabilities.cursor_toggle_supported;
        let border_supported = self.capabilities.border_toggle_supported;

        if let Some(session) = &self.session {
            if cursor_supported {
                let _ = session.SetIsCursorCaptureEnabled(!config.hide_cursor);
            }
            if border_supported {
                let _ = session.SetIsBorderRequired(!config.hide_border_when_supported);
            }
        }
        if let Ok(mut guard) = self.state.lock() {
            guard.config = config;
        }
    }

    /// Reads back the latest high-resolution ROI frame from the WGC GPU texture, falling back
    /// automatically to respectful `PrintWindow(PW_RENDERFULLCONTENT)` when no current WGC frame
    /// is buffered (e.g. immediately after bind, static window, during pause/resize, or virtual adapter).
    pub fn readback_latest_high_res_roi(&self, roi: NormalizedRoi) -> Result<RawImageFrame> {
        // Pull any freshly arrived WGC frame on this thread before readback.
        self.drain_frame_pool_on_capture_thread(true)?;

        let (gpu_res, has_buffered_frame, device_dead) = {
            let mut guard = self.state.lock().map_err(|_| {
                MeetingCaptureError::Capture("Capture pipeline mutex poisoned".to_string())
            })?;
            let has_buf = guard.pipeline.latest_full_size().is_some();
            let res = guard.pipeline.readback_latest_high_res_roi(roi);
            let dead = res.is_err() && guard.pipeline.check_device_status().is_err();
            (res, has_buf, dead)
        };
        match gpu_res {
            Ok(mut frame) => {
                repair_win11_rounded_corners(&mut frame);
                normalize_bgra_opaque_alpha(&mut frame.data);
                Ok(frame)
            }
            Err(gpu_err) => {
                if device_dead {
                    self.device_lost.store(true, Ordering::Release);
                    emit_lifecycle_event(
                        &self.event_tx,
                        self.evict_rx.as_ref(),
                        &self.evict_lock,
                        CaptureThreadEvent::DeviceResetNeeded(gpu_err.to_string()),
                    );
                    return Err(gpu_err);
                }
                let raw_hwnd = HWND(self.hwnd as *mut core::ffi::c_void);
                let live_iconic = unsafe { IsIconic(raw_hwnd).as_bool() };
                if !has_buffered_frame && !self.is_closed() && !live_iconic {
                    tracing::info!(
                        hwnd = format_args!("0x{:X}", self.hwnd),
                        gpu_err = %gpu_err,
                        "No valid WGC frame buffered; capturing high-res ROI via PrintWindow fallback"
                    );
                    capture_window_roi_print_window(self.hwnd, roi)
                } else {
                    Err(gpu_err)
                }
            }
        }
    }

    /// A periodic poll also submits the final frame of a burst if WGC goes quiet.
    pub fn poll_pending_frame(&self) -> Result<()> {
        self.drain_frame_pool_on_capture_thread(false)
    }

    fn drain_frame_pool_on_capture_thread(&self, for_readback: bool) -> Result<()> {
        if self.is_closed() || self.needs_device_reset() {
            self.pending_frame.take();
            return Ok(());
        }
        let Some(pool) = self.frame_pool.as_ref() else {
            return Ok(());
        };

        let raw_hwnd = HWND(self.hwnd as *mut core::ffi::c_void);
        let is_iconic = unsafe { IsIconic(raw_hwnd).as_bool() };
        if is_iconic {
            self.frame_available.store(false, Ordering::Release);
            self.pending_frame.take();
            self.last_emitted_ms.set(None);
            if let Ok(mut guard) = self.state.lock() {
                guard.pipeline.invalidate_latest_frame();
            }
            if !self.is_minimized.swap(true, Ordering::AcqRel) {
                emit_lifecycle_event(
                    &self.event_tx,
                    self.evict_rx.as_ref(),
                    &self.evict_lock,
                    CaptureThreadEvent::PausedMinimized(true),
                );
            }
            // Drain & immediately close queued frames so the 2-buffer pool never backs up.
            while let Ok(f) = pool.TryGetNextFrame() {
                let _ = f.Close();
            }
            return Ok(());
        }

        // If the window restored from minimized state, clear `is_minimized` immediately instead of
        // waiting for WGC to deliver a brand-new frame (static/virtual-display windows may not
        // emit `FrameArrived` on restore, which previously starved PrintWindow fallback forever).
        if self.is_minimized.load(Ordering::Acquire) {
            let mut wr = RECT::default();
            let restored_non_empty = unsafe {
                IsWindow(Some(raw_hwnd)).as_bool()
                    && GetWindowRect(raw_hwnd, &mut wr).is_ok()
                    && wr.right > wr.left
                    && wr.bottom > wr.top
                    && wr.left > -30_000
                    && wr.top > -30_000
            };
            if restored_non_empty && self.is_minimized.swap(false, Ordering::AcqRel) {
                self.last_emitted_ms.set(None);
                emit_lifecycle_event(
                    &self.event_tx,
                    self.evict_rx.as_ref(),
                    &self.evict_lock,
                    CaptureThreadEvent::PausedMinimized(false),
                );
            }
        }

        if self.is_paused() {
            self.frame_available.store(false, Ordering::Release);
            self.pending_frame.take();
            let mut drained_any = false;
            while let Ok(f) = pool.TryGetNextFrame() {
                drained_any = true;
                let _ = f.Close();
            }
            if drained_any {
                self.last_emitted_ms.set(None);
                if let Ok(mut guard) = self.state.lock() {
                    guard.pipeline.invalidate_latest_frame();
                }
            }
            return Ok(());
        }

        // Clear the wake flag and always perform a non-blocking `TryGetNextFrame()` drain so a
        // queued frame can never be stranded in the 2-buffer pool if `FrameArrived` coalesced
        // across `pool.Recreate()` or channel backpressure.
        self.frame_available.store(false, Ordering::Release);

        // One pass through the two-slot pool bounds work even under a flood.
        // Replacing the lease closes the superseded frame without touching its texture.
        let mut latest_frame = self.pending_frame.take();
        for _ in 0..2 {
            let Ok(frame) = pool.TryGetNextFrame() else {
                break;
            };
            self.acquired_frames.set(self.acquired_frames.get() + 1);
            latest_frame = Some(FrameCloseGuard::new(frame));
        }
        let Some(mut frame_guard) = latest_frame else {
            return Ok(());
        };

        let content_size = match frame_guard.get().ContentSize() {
            Ok(sz) => sz,
            Err(err) => {
                if !self.warn_logged.swap(true, Ordering::AcqRel) {
                    tracing::warn!(error = %err, "WGC frame.ContentSize failed");
                }
                return Ok(());
            }
        };
        if content_size.Width <= 0 || content_size.Height <= 0 {
            self.last_emitted_ms.set(None);
            if !self.is_minimized.swap(true, Ordering::AcqRel) {
                emit_lifecycle_event(
                    &self.event_tx,
                    self.evict_rx.as_ref(),
                    &self.evict_lock,
                    CaptureThreadEvent::PausedMinimized(true),
                );
            }
            return Ok(());
        }

        if self.is_minimized.swap(false, Ordering::AcqRel) {
            self.last_emitted_ms.set(None);
            emit_lifecycle_event(
                &self.event_tx,
                self.evict_rx.as_ref(),
                &self.evict_lock,
                CaptureThreadEvent::PausedMinimized(false),
            );
        }

        let mut recreate_target: Option<(
            windows::Graphics::DirectX::Direct3D11::IDirect3DDevice,
            SizeInt32,
        )> = None;

        {
            let Ok(mut guard) = self.state.lock() else {
                return Ok(());
            };

            let pool_size = guard.pool_size;
            // Only recreate the WGC pool when the window genuinely grows beyond the current pool
            // or shrinks by >25%. Minor sub-pool insets (e.g. Win10 invisible drop shadows like
            // 3840x2100 inside a 3866x2126 pool) are cropped cleanly via CopySubresourceRegion
            // with zero pool recreation overhead.
            let pool_too_small =
                content_size.Width > pool_size.Width || content_size.Height > pool_size.Height;
            let new_pool_size = SizeInt32 {
                Width: resized_pool_extent(pool_size.Width, content_size.Width),
                Height: resized_pool_extent(pool_size.Height, content_size.Height),
            };
            let should_recreate_pool = new_pool_size != pool_size;

            // Pace before Surface/GetInterface or any GPU copy. Do not depend on
            // DirtyRegions or compositor throttling, which can omit a final slide.
            let now_ms = monotonic_ms();
            let interval = hz_to_min_interval_ms(guard.config.analysis_hz);
            let throttled = !pool_too_small
                && self
                    .last_emitted_ms
                    .get()
                    .is_some_and(|last| now_ms.saturating_sub(last) < interval);
            if throttled && !for_readback {
                self.pending_frame.set(Some(frame_guard));
                return Ok(());
            }

            let surface = match frame_guard.get().Surface() {
                Ok(s) => s,
                Err(err) => {
                    if !self.warn_logged.swap(true, Ordering::AcqRel) {
                        tracing::warn!(error = %err, "WGC frame.Surface failed");
                    }
                    return Ok(());
                }
            };
            let access = match surface.cast::<IDirect3DDxgiInterfaceAccess>() {
                Ok(a) => a,
                Err(err) => {
                    if !self.warn_logged.swap(true, Ordering::AcqRel) {
                        tracing::warn!(error = %err, "WGC IDirect3DDxgiInterfaceAccess cast failed");
                    }
                    return Ok(());
                }
            };
            // SAFETY: `IDirect3DSurface` wraps a `ID3D11Texture2D` from the capture pool.
            let src_tex: ID3D11Texture2D = match unsafe { access.GetInterface() } {
                Ok(t) => t,
                Err(err) => {
                    if is_device_lost_error(&err) {
                        self.device_lost.store(true, Ordering::Release);
                        emit_lifecycle_event(
                            &self.event_tx,
                            self.evict_rx.as_ref(),
                            &self.evict_lock,
                            CaptureThreadEvent::DeviceResetNeeded(err.to_string()),
                        );
                    } else if !self.warn_logged.swap(true, Ordering::AcqRel) {
                        tracing::warn!(error = %err, "WGC GetInterface<ID3D11Texture2D> failed");
                    }
                    return Ok(());
                }
            };

            let px_size = PixelSize {
                width: content_size.Width as u32,
                height: content_size.Height as u32,
            };
            let mut src_desc = D3D11_TEXTURE2D_DESC::default();
            // SAFETY: Read-only D3D11 texture descriptor query.
            unsafe {
                src_tex.GetDesc(&mut src_desc);
            }
            // When a window grows larger than the current WGC frame pool, the first arrived frame
            // still carries an older, smaller surface containing only the clipped top-left corner.
            // Skip analyzing/storing this clipped frame and immediately recreate the pool to full
            // `content_size` so the next unclipped frame (or PrintWindow fallback) is used.
            let surface_clipped =
                px_size.width > src_desc.Width || px_size.height > src_desc.Height;
            let roi = guard.config.roi;
            let max_side = guard.config.analysis_max_side;

            if surface_clipped {
                self.last_emitted_ms.set(None);
                guard.pipeline.invalidate_latest_frame();
            } else if throttled {
                // A snapshot cannot wait for the next sampling tick. Keep the
                // original lease for analysis even if no later frame arrives.
                if let Err(error) = guard.pipeline.update_latest_full_only(&src_tex, px_size) {
                    if guard.pipeline.check_device_status().is_err() {
                        self.device_lost.store(true, Ordering::Release);
                        emit_lifecycle_event(
                            &self.event_tx,
                            self.evict_rx.as_ref(),
                            &self.evict_lock,
                            CaptureThreadEvent::DeviceResetNeeded(error.to_string()),
                        );
                    }
                    return Err(error);
                }
                self.full_frame_copies.set(self.full_frame_copies.get() + 1);
                self.pending_frame.set(Some(frame_guard));
                return Ok(());
            } else {
                match guard
                    .pipeline
                    .process_frame_for_analysis(&src_tex, px_size, roi, max_side)
                {
                    Ok(mut captured) => {
                        self.full_frame_copies.set(self.full_frame_copies.get() + 1);
                        captured.low_res.mono_ms = frame_guard.received_ms;
                        let count = self.wgc_frame_count.get() + 1;
                        self.wgc_frame_count.set(count);
                        if count == 1 {
                            tracing::info!(
                                width = captured.content_size.width,
                                height = captured.content_size.height,
                                backend = ?captured.active_backend,
                                gpu_scaler = captured.used_gpu_scaler,
                                "First WGC frame received and analyzed"
                            );
                        }
                        self.last_emitted_ms.set(Some(now_ms));
                        emit_frame_with_backpressure(
                            &self.event_tx,
                            self.evict_rx.as_ref(),
                            &self.evict_lock,
                            CaptureThreadEvent::Frame(captured),
                        );
                    }
                    Err(err) => {
                        if guard.pipeline.check_device_status().is_err() {
                            self.device_lost.store(true, Ordering::Release);
                            emit_lifecycle_event(
                                &self.event_tx,
                                self.evict_rx.as_ref(),
                                &self.evict_lock,
                                CaptureThreadEvent::DeviceResetNeeded(err.to_string()),
                            );
                        } else {
                            let _ = self
                                .event_tx
                                .try_send(CaptureThreadEvent::Error(err.to_string()));
                        }
                    }
                }
            }

            if (should_recreate_pool || surface_clipped) && !self.needs_device_reset() {
                recreate_target = Some((guard.pipeline.direct3d_device().clone(), new_pool_size));
            }

            // Explicitly release texture references before exiting mutex guard.
            drop(src_tex);
            drop(access);
            drop(surface);
        }

        // Explicitly close & drop the WGC frame BEFORE any `pool.Recreate(...)` call,
        // and execute `pool.Recreate(...)` completely OUTSIDE `state.lock()` AND outside
        // WinRT's `FrameArrived` callback!
        frame_guard.close_now();

        if let Some((d3d_dev, new_size)) = recreate_target {
            match pool.Recreate(
                &d3d_dev,
                DirectXPixelFormat::B8G8R8A8UIntNormalized,
                2,
                new_size,
            ) {
                Ok(()) => {
                    if let Ok(mut guard) = self.state.lock() {
                        guard.pool_size = new_size;
                    }
                    tracing::info!(
                        pool_w = new_size.Width,
                        pool_h = new_size.Height,
                        "Recreated WGC frame pool for resized window"
                    );
                }
                Err(err) => {
                    if is_device_lost_error(&err) {
                        self.device_lost.store(true, Ordering::Release);
                        emit_lifecycle_event(
                            &self.event_tx,
                            self.evict_rx.as_ref(),
                            &self.evict_lock,
                            CaptureThreadEvent::DeviceResetNeeded(err.to_string()),
                        );
                    } else {
                        let _ = self.event_tx.try_send(CaptureThreadEvent::Error(format!(
                            "frame_pool.Recreate failed: {err}"
                        )));
                    }
                }
            }
        }

        Ok(())
    }

    pub fn apply_control_cmd(&mut self, cmd: CaptureControlCmd) -> Result<bool> {
        match cmd {
            CaptureControlCmd::UpdateRoi(roi) => {
                self.update_roi(roi);
                Ok(true)
            }
            CaptureControlCmd::UpdateConfig(cfg) => {
                self.update_config(cfg);
                Ok(true)
            }
            CaptureControlCmd::RequestHighResRoi { roi, reply, .. } => {
                let res = self.readback_latest_high_res_roi(roi);
                let _ = reply.send(res);
                Ok(true)
            }
            CaptureControlCmd::Pause => {
                self.set_paused(true);
                Ok(true)
            }
            CaptureControlCmd::Resume => {
                self.set_paused(false);
                Ok(true)
            }
            CaptureControlCmd::Stop => {
                self.close_session();
                Ok(false)
            }
        }
    }

    /// Rebuilds the underlying D3D11/D3D12 pipeline, WGC frame pool, and capture session
    /// (used after `DXGI_ERROR_DEVICE_REMOVED` / `DXGI_ERROR_DEVICE_RESET` or display change).
    pub fn rebuild_session(&mut self) -> Result<()> {
        let raw_hwnd = HWND(self.hwnd as *mut core::ffi::c_void);
        if !unsafe { IsWindow(Some(raw_hwnd)).as_bool() } {
            return Err(MeetingCaptureError::Capture(format!(
                "Cannot rebuild WGC session: HWND 0x{:X} no longer exists",
                self.hwnd
            )));
        }

        self.close_wgc_objects_only();

        {
            let mut guard = self.state.lock().map_err(|_| {
                MeetingCaptureError::Capture("Capture pipeline mutex poisoned".to_string())
            })?;
            guard.pipeline.reset()?;
            self.capabilities.active_gpu_backend = guard.pipeline.active_backend();
        }

        let item = create_capture_item_for_window(raw_hwnd)?;
        let size = item
            .Size()
            .map_err(|e| win_err("GraphicsCaptureItem::Size failed on rebuild", e))?;
        let pool_size = SizeInt32 {
            Width: size.Width.max(1),
            Height: size.Height.max(1),
        };
        if let Ok(mut guard) = self.state.lock() {
            guard.pool_size = pool_size;
        }

        self.item = Some(item);
        self.is_closed.store(false, Ordering::Release);
        self.device_lost.store(false, Ordering::Release);
        self.is_minimized
            .store(unsafe { IsIconic(raw_hwnd).as_bool() }, Ordering::Release);
        self.frame_available.store(false, Ordering::Release);
        self.pending_frame.take();
        self.last_emitted_ms.set(None);
        self.acquired_frames.set(0);
        self.full_frame_copies.set(0);
        self.wgc_frame_count.set(0);
        self.warn_logged.store(false, Ordering::Release);
        self.create_pool_and_session(pool_size)?;
        Ok(())
    }

    fn create_pool_and_session(&mut self, pool_size: SizeInt32) -> Result<()> {
        let setup_res = self.create_pool_and_session_inner(pool_size);
        if let Err(err) = setup_res {
            self.close_wgc_objects_only();
            return Err(err);
        }
        Ok(())
    }

    fn create_pool_and_session_inner(&mut self, pool_size: SizeInt32) -> Result<()> {
        let item = self
            .item
            .as_ref()
            .ok_or_else(|| MeetingCaptureError::Capture("GraphicsCaptureItem missing".to_string()))?
            .clone();

        let d3d_device = {
            let guard = self.state.lock().map_err(|_| {
                MeetingCaptureError::Capture("Capture pipeline mutex poisoned".to_string())
            })?;
            guard.pipeline.direct3d_device().clone()
        };

        let frame_pool = Direct3D11CaptureFramePool::CreateFreeThreaded(
            &d3d_device,
            DirectXPixelFormat::B8G8R8A8UIntNormalized,
            2,
            pool_size,
        )
        .map_err(|e| win_err("Direct3D11CaptureFramePool::CreateFreeThreaded failed", e))?;
        self.frame_pool = Some(frame_pool.clone());

        let session = frame_pool
            .CreateCaptureSession(&item)
            .map_err(|e| win_err("CreateCaptureSession failed", e))?;
        self.session = Some(session.clone());

        // Apply optional OS-version-gated session toggles safely.
        // Intentionally avoid `SetDirtyRegionMode(ReportOnly)` and `SetMinUpdateInterval(...)` on
        // Windows 11 24H2+: DirectComposition/Electron/Chromium windows (DingTalk, Teams, Chrome)
        // can report empty DirtyRegions or coalesce final slide frames under compositor throttling;
        // our uniform software `analysis_hz` coalescer handles frame pacing safely on all OS builds.
        {
            let guard = self.state.lock().map_err(|_| {
                MeetingCaptureError::Capture("Capture pipeline mutex poisoned".to_string())
            })?;
            if self.capabilities.cursor_toggle_supported {
                let _ = session.SetIsCursorCaptureEnabled(!guard.config.hide_cursor);
            }
            if self.capabilities.border_toggle_supported {
                let _ = session.SetIsBorderRequired(!guard.config.hide_border_when_supported);
            }
            if self.capabilities.secondary_window_toggle_supported {
                let _ = session.SetIncludeSecondaryWindows(false);
            }
        }

        // Allocate a fresh per-session callback activation token so late in-flight WinRT callbacks
        // from a previously closed/rebuilt session can never mutate or kill this session.
        let callback_active = Arc::new(AtomicBool::new(true));
        self.callback_active = Arc::clone(&callback_active);

        // Attach Closed event handler.
        let closed_active = Arc::clone(&callback_active);
        let closed_flag = Arc::clone(&self.is_closed);
        let closed_tx = self.event_tx.clone();
        let closed_evict = self.evict_rx.clone();
        let closed_lock = Arc::clone(&self.evict_lock);
        let closed_handler =
            TypedEventHandler::<GraphicsCaptureItem, IInspectable>::new(move |_sender, _args| {
                if !closed_active.swap(false, Ordering::AcqRel) {
                    return Ok(());
                }
                closed_flag.store(true, Ordering::Release);
                emit_lifecycle_event(
                    &closed_tx,
                    closed_evict.as_ref(),
                    &closed_lock,
                    CaptureThreadEvent::TargetClosed,
                );
                Ok(())
            });
        let closed_token = item
            .Closed(&closed_handler)
            .map_err(|e| win_err("GraphicsCaptureItem::Closed attach failed", e))?;
        self.closed_token = Some(closed_token);

        // Attach ultra-lightweight, lock-free FrameArrived wake handler (returns in ~200ns).
        // Never touches D3D11/D3D12, never locks `state`, and never invokes `pool.Recreate()`.
        let event_tx = self.event_tx.clone();
        let frame_active = Arc::clone(&callback_active);
        let is_closed = Arc::clone(&self.is_closed);
        let device_lost = Arc::clone(&self.device_lost);
        let frame_available = Arc::clone(&self.frame_available);

        let frame_handler = TypedEventHandler::<Direct3D11CaptureFramePool, IInspectable>::new(
            move |_sender, _args| {
                if !frame_active.load(Ordering::Acquire)
                    || is_closed.load(Ordering::Acquire)
                    || device_lost.load(Ordering::Acquire)
                {
                    return Ok(());
                }
                if !frame_available.swap(true, Ordering::AcqRel) {
                    let _ = event_tx.try_send(CaptureThreadEvent::FrameAvailable);
                }
                Ok(())
            },
        );

        let frame_token = frame_pool
            .FrameArrived(&frame_handler)
            .map_err(|e| win_err("Direct3D11CaptureFramePool::FrameArrived attach failed", e))?;
        self.frame_token = Some(frame_token);

        session
            .StartCapture()
            .map_err(|e| win_err("GraphicsCaptureSession::StartCapture failed", e))?;

        Ok(())
    }

    pub fn close_session(&mut self) {
        self.close_wgc_objects_only();
    }

    fn close_wgc_objects_only(&mut self) {
        // Deactivate the per-instance callback token AND set closed flag BEFORE detaching
        // handlers & closing so any in-flight WinRT callback exits immediately without touching
        // a subsequently rebuilt session.
        self.callback_active.store(false, Ordering::Release);
        self.is_closed.store(true, Ordering::Release);
        self.frame_available.store(false, Ordering::Release);

        self.pending_frame.take();
        if let (Some(pool), Some(token)) = (self.frame_pool.as_ref(), self.frame_token.take()) {
            let _ = pool.RemoveFrameArrived(token);
        }
        if let (Some(item), Some(token)) = (self.item.as_ref(), self.closed_token.take()) {
            let _ = item.RemoveClosed(token);
        }
        if let Some(session) = self.session.take() {
            let _ = session.Close();
        }
        if let Some(pool) = self.frame_pool.take() {
            let _ = pool.Close();
        }
        self.item = None;
    }
}

impl Drop for WgcCaptureSession {
    fn drop(&mut self) {
        // Deterministic teardown order: WGC tokens/session/pool FIRST, before `state` / GPU pipeline.
        self.close_wgc_objects_only();
    }
}

fn create_capture_item_for_window(hwnd: HWND) -> Result<GraphicsCaptureItem> {
    let interop: IGraphicsCaptureItemInterop =
        factory::<GraphicsCaptureItem, IGraphicsCaptureItemInterop>()
            .map_err(|e| win_err("Failed to acquire IGraphicsCaptureItemInterop factory", e))?;
    // SAFETY: `hwnd` has been validated with `IsWindow` and `T = GraphicsCaptureItem`.
    unsafe { interop.CreateForWindow::<GraphicsCaptureItem>(hwnd) }
        .map_err(|e| win_err("IGraphicsCaptureItemInterop::CreateForWindow failed", e))
}

/// Leave room for the next resize step. Only the two pool surfaces get
/// padding, never a saved image. Small windows must stay below the 25%
/// shrink threshold so growth does not immediately cause a second rebuild.
fn resized_pool_extent(current: i32, content: i32) -> i32 {
    if content <= current {
        if i64::from(content) * 4 < i64::from(current) * 3 {
            content
        } else {
            current
        }
    } else {
        content
            .saturating_add((content / 8).min(96))
            .min(16_384)
            .max(content)
    }
}

fn hz_to_min_interval_ms(analysis_hz: f32) -> u64 {
    if !analysis_hz.is_finite() {
        return 250;
    }
    let clamped = analysis_hz.clamp(1.0, 10.0);
    (1000.0 / clamped).round() as u64
}

fn emit_lifecycle_event(
    tx: &Sender<CaptureThreadEvent>,
    evict_rx: Option<&Receiver<CaptureThreadEvent>>,
    evict_lock: &Mutex<()>,
    event: CaptureThreadEvent,
) {
    match tx.try_send(event) {
        Ok(()) => {}
        Err(TrySendError::Full(evt)) => {
            if let Some(rx) = evict_rx {
                let _guard = evict_lock
                    .lock()
                    .unwrap_or_else(|poisoned| poisoned.into_inner());
                // Drain ALL replaceable frame/wake items while preserving every lifecycle event
                // so a concurrent `FrameArrived` wake can never steal the only free slot.
                let mut preserved = Vec::new();
                while let Ok(popped) = rx.try_recv() {
                    if !matches!(
                        popped,
                        CaptureThreadEvent::Frame(_) | CaptureThreadEvent::FrameAvailable
                    ) {
                        preserved.push(popped);
                    }
                }
                for item in preserved {
                    let _ = tx.try_send(item);
                }
                let _ = tx.try_send(evt);
            }
        }
        Err(TrySendError::Disconnected(_)) => {}
    }
}

fn emit_frame_with_backpressure(
    tx: &Sender<CaptureThreadEvent>,
    evict_rx: Option<&Receiver<CaptureThreadEvent>>,
    evict_lock: &Mutex<()>,
    event: CaptureThreadEvent,
) {
    match tx.try_send(event) {
        Ok(()) => {}
        Err(TrySendError::Full(evt)) => {
            if let Some(rx) = evict_rx {
                let _guard = evict_lock
                    .lock()
                    .unwrap_or_else(|poisoned| poisoned.into_inner());
                // Evict older frame/wake items while NEVER dropping lifecycle events.
                let mut preserved = Vec::new();
                let mut evicted_frame = false;
                while let Ok(popped) = rx.try_recv() {
                    if !evicted_frame
                        && matches!(
                            popped,
                            CaptureThreadEvent::Frame(_) | CaptureThreadEvent::FrameAvailable
                        )
                    {
                        evicted_frame = true;
                        break;
                    }
                    preserved.push(popped);
                }
                for item in preserved {
                    let _ = tx.try_send(item);
                }
                if evicted_frame {
                    let _ = tx.try_send(evt);
                }
            }
        }
        Err(TrySendError::Disconnected(_)) => {}
    }
}
