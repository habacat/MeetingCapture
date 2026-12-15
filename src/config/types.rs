use serde::{Deserialize, Serialize};
use std::collections::HashMap;
use std::path::PathBuf;
use thiserror::Error;

/// Shared error type across all MeetingCapture modules.
#[derive(Debug, Error)]
pub enum MeetingCaptureError {
    #[error("I/O error: {0}")]
    Io(#[from] std::io::Error),

    #[error("Configuration error: {0}")]
    Config(String),

    #[error("TOML serialization error: {0}")]
    TomlSerialize(#[from] toml::ser::Error),

    #[error("TOML deserialization error: {0}")]
    TomlDeserialize(#[from] toml::de::Error),

    #[error("JSON error: {0}")]
    Json(#[from] serde_json::Error),

    #[error("Image error: {0}")]
    Image(#[from] image::ImageError),

    #[error("PDF export error: {0}")]
    Pdf(String),

    #[error("Window tracking error: {0}")]
    Window(String),

    #[error("Capture engine error: {0}")]
    Capture(String),

    #[error("Session error: {0}")]
    Session(String),

    #[error("Export error: {0}")]
    Export(String),

    #[error("Invalid argument: {0}")]
    InvalidArgument(String),

    #[error("Win32 API error: {0}")]
    Win32(String),
}

pub type Result<T> = std::result::Result<T, MeetingCaptureError>;

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub enum PixelFormat {
    Bgra8,
    Rgba8,
}

#[derive(Debug, Clone, Copy, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct NormalizedRoi {
    pub x: f32,
    pub y: f32,
    pub width: f32,
    pub height: f32,
}

impl Default for NormalizedRoi {
    fn default() -> Self {
        Self::full()
    }
}

impl NormalizedRoi {
    const MIN_EXTENT: f32 = 1e-4;
    const MAX_ORIGIN: f32 = 1.0 - Self::MIN_EXTENT;

    pub const fn full() -> Self {
        Self {
            x: 0.0,
            y: 0.0,
            width: 1.0,
            height: 1.0,
        }
    }

    pub fn new_clamped(x: f32, y: f32, width: f32, height: f32) -> Self {
        let sx = if x.is_finite() {
            x.clamp(0.0, Self::MAX_ORIGIN)
        } else {
            0.0
        };
        let sy = if y.is_finite() {
            y.clamp(0.0, Self::MAX_ORIGIN)
        } else {
            0.0
        };
        let max_w = (1.0 - sx).max(Self::MIN_EXTENT);
        let max_h = (1.0 - sy).max(Self::MIN_EXTENT);
        let sw = if width.is_finite() {
            width.clamp(Self::MIN_EXTENT, max_w)
        } else {
            max_w
        };
        let sh = if height.is_finite() {
            height.clamp(Self::MIN_EXTENT, max_h)
        } else {
            max_h
        };
        Self {
            x: sx,
            y: sy,
            width: sw,
            height: sh,
        }
    }

    pub fn is_valid(&self) -> bool {
        self.x.is_finite()
            && self.y.is_finite()
            && self.width.is_finite()
            && self.height.is_finite()
            && self.x >= 0.0
            && self.x < 1.0
            && self.y >= 0.0
            && self.y < 1.0
            && self.width > 0.0
            && self.height > 0.0
            && (self.x + self.width) <= 1.0 + 1e-6
            && (self.y + self.height) <= 1.0 + 1e-6
    }

    /// Converts normalized coordinates to pixel coordinates clamped to >= 2x2 (when frame >= 2x2).
    pub fn to_pixel_rect(&self, frame_width: u32, frame_height: u32) -> PixelRect {
        if frame_width == 0 || frame_height == 0 {
            return PixelRect {
                x: 0,
                y: 0,
                width: 0,
                height: 0,
            };
        }

        let roi = Self::new_clamped(self.x, self.y, self.width, self.height);
        let min_w = frame_width.min(2);
        let min_h = frame_height.min(2);

        let mut x = ((roi.x * frame_width as f32).round() as u32).min(frame_width - min_w);
        let mut y = ((roi.y * frame_height as f32).round() as u32).min(frame_height - min_h);

        let raw_w = (roi.width * frame_width as f32).round() as u32;
        let raw_h = (roi.height * frame_height as f32).round() as u32;

        let mut width = raw_w.max(min_w);
        let mut height = raw_h.max(min_h);

        if x.saturating_add(width) > frame_width {
            if width <= frame_width {
                x = frame_width - width;
            } else {
                x = 0;
                width = frame_width;
            }
        }
        if y.saturating_add(height) > frame_height {
            if height <= frame_height {
                y = frame_height - height;
            } else {
                y = 0;
                height = frame_height;
            }
        }

        PixelRect {
            x,
            y,
            width,
            height,
        }
    }

    pub fn from_pixel_rect(rect: PixelRect, frame_width: u32, frame_height: u32) -> Option<Self> {
        if frame_width == 0 || frame_height == 0 || rect.width == 0 || rect.height == 0 {
            return None;
        }
        let clamped_x = rect.x.min(frame_width.saturating_sub(1));
        let clamped_y = rect.y.min(frame_height.saturating_sub(1));
        let max_w = frame_width - clamped_x;
        let max_h = frame_height - clamped_y;
        let clamped_w = rect.width.min(max_w);
        let clamped_h = rect.height.min(max_h);
        if clamped_w == 0 || clamped_h == 0 {
            return None;
        }

        Some(Self::new_clamped(
            clamped_x as f32 / frame_width as f32,
            clamped_y as f32 / frame_height as f32,
            clamped_w as f32 / frame_width as f32,
            clamped_h as f32 / frame_height as f32,
        ))
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub struct PixelRect {
    pub x: u32,
    pub y: u32,
    pub width: u32,
    pub height: u32,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub struct PixelSize {
    pub width: u32,
    pub height: u32,
}

#[derive(Debug, Clone, PartialEq, Eq, Hash, Serialize, Deserialize)]
pub enum AppKind {
    TencentMeeting,
    DingTalk,
    Feishu,
    Teams,
    Zoom,
    Custom(String),
    Unknown,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Serialize, Deserialize)]
pub enum CaptureMode {
    #[default]
    Smart,
    FullPage,
    HighSensitivity,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Serialize, Deserialize)]
pub enum BindingMode {
    #[default]
    Auto,
    ManualWindow,
    CustomProcessRule,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub enum RoiSource {
    Manual,
    AppLayoutRule,
    ImageFeatureAuto,
    FullFrameFallback,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct RegionProposal {
    pub roi: NormalizedRoi,
    pub confidence: f32,
    pub has_right_sidebar_hint: bool,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct WindowIdentity {
    pub hwnd: isize,
    pub pid: u32,
    pub process_start_time_100ns: u64,
    pub exe_path: String,
    pub exe_name: String,
    pub class_name: String,
    pub title: String,
    pub rect: [i32; 4],
    pub dpi: u32,
    pub ex_style: u32,
    pub is_tool_window: bool,
    pub is_cloaked: bool,
    pub is_visible: bool,
    pub is_minimized: bool,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub enum CaptureStatus {
    Idle,
    SelectingTarget,
    AwaitingFirstConfirm(WindowIdentity),
    Capturing,
    PausedByUser,
    PausedMinimized,
    DynamicVideo,
    ProtectedBlack,
    Reconnecting,
    Error(String),
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Serialize, Deserialize)]
pub enum Language {
    #[default]
    #[serde(rename = "zh-CN")]
    ZhCn,
    #[serde(rename = "en-US")]
    EnUs,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Serialize, Deserialize)]
pub enum UiTheme {
    #[default]
    System,
    Light,
    Dark,
}

fn default_true() -> bool {
    true
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Serialize, Deserialize)]
pub enum GpuBackend {
    #[default]
    Auto,
    Direct3D11,
    Direct3D12,
}

/// Output resolution cap for saved slides and exports (aspect-ratio preserving, never upscales).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Serialize, Deserialize)]
pub enum ImageResolution {
    #[default]
    Original,
    Uhd4K,
    Qhd2K,
    Fhd1080p,
    Hd720p,
}

impl ImageResolution {
    /// Maximum `(width, height)` bounding box for downscaling, or `None` for native resolution.
    pub const fn max_dimensions(self) -> Option<(u32, u32)> {
        match self {
            Self::Original => None,
            Self::Uhd4K => Some((3840, 2160)),
            Self::Qhd2K => Some((2560, 1440)),
            Self::Fhd1080p => Some((1920, 1080)),
            Self::Hd720p => Some((1280, 720)),
        }
    }
}

/// Output encoding quality / compression preset for saved slides and exported PDFs/PNGs.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Serialize, Deserialize)]
pub enum ImageQuality {
    /// Pixel-exact lossless RGBA PNG / standard FlateDecode PDF.
    #[default]
    Lossless,
    /// Lossless 24-bit RGB with maximum PNG/FlateDecode compression (smaller files, zero visual loss).
    High,
    /// 6-bit/channel noise-free RGB with maximum compression (crisp slide text, ~50-75% smaller).
    Balanced,
    /// 5-bit/channel compact RGB with maximum compression (smallest files for long meetings/sharing).
    Compact,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Serialize, Deserialize)]
pub enum ActiveGpuBackend {
    #[default]
    None,
    Direct3D11Hardware,
    Direct3D11Warp,
    Direct3D12Hardware,
    Direct3D12Warp,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Serialize, Deserialize)]
pub struct WgcCapabilities {
    pub wgc_supported: bool,
    pub cursor_toggle_supported: bool,
    pub border_toggle_supported: bool,
    pub dirty_region_supported: bool,
    pub secondary_window_toggle_supported: bool,
    pub min_update_interval_supported: bool,
    pub d3d11_supported: bool,
    pub d3d12_supported: bool,
    pub active_gpu_backend: ActiveGpuBackend,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct RawImageFrame {
    pub width: u32,
    pub height: u32,
    pub format: PixelFormat,
    pub data: Vec<u8>,
}

impl RawImageFrame {
    pub fn expected_byte_len(width: u32, height: u32) -> Option<usize> {
        (width as usize)
            .checked_mul(height as usize)
            .and_then(|px| px.checked_mul(4))
    }

    pub fn is_valid(&self) -> bool {
        Self::expected_byte_len(self.width, self.height)
            .map(|expected| self.data.len() == expected)
            .unwrap_or(false)
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub enum CaptureReason {
    AutoSlideChange,
    AutoLocalDetailChange,
    ManualHotkey,
    ManualUiButton,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ReappearanceEvent {
    pub timestamp_utc: String,
    pub mono_ms: u64,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct SlideRecord {
    pub slide_id: u64,
    pub index: u32,
    pub filename: String,
    pub thumbnail_filename: String,
    pub width: u32,
    pub height: u32,
    pub captured_at_utc: String,
    pub captured_mono_ms: u64,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub audio_offset_ms: Option<u64>,
    pub blake3_hex: String,
    pub phash: u64,
    pub capture_reason: CaptureReason,
    pub roi_used: NormalizedRoi,
    pub roi_source: RoiSource,
    pub reappearances: Vec<ReappearanceEvent>,
}

impl Default for SlideRecord {
    fn default() -> Self {
        Self {
            slide_id: 0,
            index: 0,
            filename: String::new(),
            thumbnail_filename: String::new(),
            width: 0,
            height: 0,
            captured_at_utc: String::new(),
            captured_mono_ms: 0,
            blake3_hex: String::new(),
            phash: 0,
            capture_reason: CaptureReason::AutoSlideChange,
            roi_used: NormalizedRoi::full(),
            roi_source: RoiSource::FullFrameFallback,
            audio_offset_ms: None,
            reappearances: Vec::new(),
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub enum SessionLifecycleStatus {
    Active,
    Completed,
    RecoveredUnclean,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct SessionSummary {
    pub session_id: String,
    pub dir_name: String,
    pub meeting_name: String,
    pub app_kind: AppKind,
    pub start_time_utc: String,
    pub end_time_utc: Option<String>,
    pub status: SessionLifecycleStatus,
    pub slide_count: usize,
    #[serde(default)]
    pub audio_duration_ms: u64,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Serialize, Deserialize)]
pub enum PdfLayoutMode {
    #[default]
    OriginalAspect,
    A4Fit,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ExportSlideInput {
    pub image_path: PathBuf,
    pub title: Option<String>,
}

#[derive(Debug, Clone, PartialEq)]
pub enum UiCommand {
    AutoBindTarget,
    BindWindow(WindowIdentity),
    ConfirmTarget {
        hwnd: isize,
        remember_app: bool,
    },
    CancelTargetConfirm,
    StartCapture,
    PauseCapture,
    ResumeCapture,
    StopCapture,
    ManualSnapshot,
    ManualHotkeySnapshot,
    SetCaptureMode(CaptureMode),
    SetManualRoi(NormalizedRoi),
    ResetRoiToAuto,
    DeleteSlides {
        session_id: String,
        slide_ids: Vec<u64>,
    },
    DeleteSession {
        session_id: String,
    },
    CleanEmptySessions,
    ExportPdf {
        session_ids: Vec<String>,
        slide_ids: Option<Vec<u64>>,
        output_path: PathBuf,
        layout: PdfLayoutMode,
    },
    ExportImages {
        session_id: String,
        slide_ids: Vec<u64>,
        output_dir: PathBuf,
    },
    OpenSessionFolder(Option<String>),
    UpdateConfig(AppConfig),
    RequestWindowList,
    RequestGalleryRefresh(Option<String>),
    Shutdown,
}

#[derive(Debug, Clone, PartialEq)]
pub enum UiEvent {
    RecordingChanged(AudioMode),
    SessionStarted,
    StatusChanged(CaptureStatus),
    TargetBound(WindowIdentity),
    TargetUnbound,
    ConfirmTargetRequired(WindowIdentity),
    AmbiguousTargets(Vec<WindowIdentity>),
    WindowListUpdated(Vec<WindowIdentity>),
    TargetMoved {
        rect: [i32; 4],
        dpi: u32,
        is_foreground: bool,
        is_minimized: bool,
    },
    RoiUpdated {
        roi: NormalizedRoi,
        source: RoiSource,
    },
    SlideCaptured {
        session_id: String,
        slide: SlideRecord,
    },
    SlideReappeared {
        session_id: String,
        slide_id: u64,
        event: ReappearanceEvent,
    },
    SlidesDeleted {
        session_id: String,
        slide_ids: Vec<u64>,
    },
    SessionDeleted {
        session_id: String,
    },
    EmptySessionsCleaned {
        count: usize,
    },
    SessionsUpdated(Vec<SessionSummary>),
    /// One ordered snapshot replaces any gallery deltas lost to UI backpressure.
    GalleryReconciled {
        sessions: Vec<SessionSummary>,
        recent: Option<(String, Vec<SlideRecord>)>,
    },
    ExportCompleted {
        output_path: PathBuf,
        page_count: usize,
    },
    ExportFailed(String),
    CapabilitiesDetected(WgcCapabilities),
    Notification {
        title: String,
        message: String,
        is_error: bool,
    },
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct CustomProcessRule {
    pub name: String,
    pub exe_name: String,
    pub class_name_contains: Option<String>,
    pub title_contains: Option<String>,
    pub enabled: bool,
}

impl Default for CustomProcessRule {
    fn default() -> Self {
        Self {
            name: String::new(),
            exe_name: String::new(),
            class_name_contains: None,
            title_contains: None,
            enabled: true,
        }
    }
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct VisionThresholds {
    pub global_mad_threshold: f32,
    pub changed_area_threshold: f32,
    pub pixel_diff_eps: u8,
    pub phash_hamming_threshold: u32,
    pub ssim_threshold: f32,
    pub grid_block_mad_threshold: f32,
    pub grid_changed_blocks_threshold: usize,
    pub high_res_detail_threshold: f32,
    pub roi_stability_frames: usize,
    pub dynamic_video_duration_ms: u64,
    pub black_luma_threshold: f32,
    pub black_stddev_threshold: f32,
    pub cursor_ignore_radius_px: u32,
}

impl Default for VisionThresholds {
    fn default() -> Self {
        Self {
            global_mad_threshold: 4.5,
            changed_area_threshold: 0.015,
            pixel_diff_eps: 12,
            phash_hamming_threshold: 5,
            ssim_threshold: 0.985,
            grid_block_mad_threshold: 6.0,
            grid_changed_blocks_threshold: 2,
            high_res_detail_threshold: 8.0,
            roi_stability_frames: 3,
            dynamic_video_duration_ms: 2500,
            black_luma_threshold: 8.0,
            black_stddev_threshold: 2.0,
            cursor_ignore_radius_px: 16,
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Serialize, Deserialize)]
pub enum AudioMode {
    #[default]
    Off,
    System,
    SystemAndMic,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct FloatingBarSettings {
    pub enabled: bool,
    pub compact: bool,
    /// Let desktop capture clients, including remote viewers, see this popup.
    pub visible_in_screen_share: bool,
    /// Percentage of the underlying window that shows through the entire bar.
    pub transparency: u8,
    /// sRGB, independent of the main window theme.
    pub background: [u8; 3],
}

impl Default for FloatingBarSettings {
    fn default() -> Self {
        Self {
            enabled: true,
            compact: false,
            visible_in_screen_share: true,
            transparency: 8,
            background: [29, 38, 53],
        }
    }
}

impl FloatingBarSettings {
    pub const MAX_TRANSPARENCY: u8 = 75;

    pub fn alpha(self) -> u8 {
        let opacity = 100 - u16::from(self.transparency.min(Self::MAX_TRANSPARENCY));
        ((opacity * 255 + 50) / 100) as u8
    }
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct AppConfig {
    pub audio_mode: AudioMode,
    pub schema_version: u32,
    pub analysis_hz: f32,
    pub stability_wait_ms: u64,
    pub capture_mode: CaptureMode,
    pub binding_mode: BindingMode,
    pub first_bind_confirmed: bool,
    pub confirmed_apps: Vec<String>,
    pub hotkey: String,
    pub hide_cursor: bool,
    pub hide_border_when_supported: bool,
    pub floating_bar: FloatingBarSettings,
    pub auto_hide_bar_in_background: bool,
    pub max_candidate_frames: usize,
    pub max_candidate_cache_bytes: usize,
    pub thumbnail_cache_bytes: usize,
    pub dedup_enabled: bool,
    pub manual_bypass_dedup: bool,
    pub vision_thresholds: VisionThresholds,
    pub custom_process_rules: Vec<CustomProcessRule>,
    pub region_memories: HashMap<String, NormalizedRoi>,
    #[serde(default)]
    pub gpu_backend: GpuBackend,
    #[serde(default)]
    pub image_resolution: ImageResolution,
    #[serde(default)]
    pub image_quality: ImageQuality,
    #[serde(default)]
    pub language: Language,
    #[serde(default)]
    pub theme: UiTheme,
    #[serde(default = "default_true")]
    pub show_main_window_on_startup: bool,
}

impl Default for AppConfig {
    fn default() -> Self {
        Self {
            audio_mode: AudioMode::Off,
            schema_version: 1,
            analysis_hz: 4.0,
            stability_wait_ms: 800,
            capture_mode: CaptureMode::Smart,
            binding_mode: BindingMode::Auto,
            first_bind_confirmed: false,
            confirmed_apps: Vec::new(),
            hotkey: "Ctrl+Shift+S".to_string(),
            hide_cursor: true,
            hide_border_when_supported: true,
            floating_bar: FloatingBarSettings::default(),
            auto_hide_bar_in_background: false,
            max_candidate_frames: 3,
            max_candidate_cache_bytes: 64 * 1024 * 1024,
            thumbnail_cache_bytes: 64 * 1024 * 1024,
            dedup_enabled: true,
            manual_bypass_dedup: true,
            vision_thresholds: VisionThresholds::default(),
            custom_process_rules: Vec::new(),
            region_memories: HashMap::new(),
            gpu_backend: GpuBackend::Auto,
            image_resolution: ImageResolution::Original,
            image_quality: ImageQuality::Lossless,
            language: Language::ZhCn,
            theme: UiTheme::System,
            show_main_window_on_startup: true,
        }
    }
}
