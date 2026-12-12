#![forbid(unsafe_code)]

use crate::config::types::{
    ActiveGpuBackend, AppKind, BindingMode, CaptureMode, CaptureReason, CaptureStatus, GpuBackend,
    ImageQuality, ImageResolution, Language, RoiSource, SessionLifecycleStatus, SlideRecord,
    UiTheme, WgcCapabilities,
};

/// Exhaustive compile-time string table for MeetingCapture UI.
#[derive(Debug, Clone, Copy)]
pub struct UiStrings {
    pub app_name: &'static str,
    pub app_subtitle: &'static str,
    pub window_title_main: &'static str,

    // Sidebar navigation
    pub nav_workspace: &'static str,
    pub nav_gallery: &'static str,
    pub nav_settings: &'static str,
    pub nav_hide_to_tray: &'static str,
    pub nav_quit: &'static str,

    // Top status & quick actions
    pub status_idle: &'static str,
    pub status_selecting: &'static str,
    pub status_confirm: &'static str,
    pub status_capturing: &'static str,
    pub status_paused: &'static str,
    pub status_paused_minimized: &'static str,
    pub status_dynamic_video: &'static str,
    pub status_protected_black: &'static str,
    pub status_reconnecting: &'static str,
    pub status_error: &'static str,

    pub target_unbound: &'static str,
    pub target_label: &'static str,
    pub gpu_label: &'static str,
    pub roi_label: &'static str,
    pub slides_count_label: &'static str,

    // Primary buttons
    pub btn_bind_window: &'static str,
    pub btn_start_capture: &'static str,
    pub btn_pause_capture: &'static str,
    pub btn_resume_capture: &'static str,
    pub btn_stop_capture: &'static str,
    pub btn_manual_snapshot: &'static str,
    pub btn_select_roi: &'static str,
    pub btn_reset_roi: &'static str,
    pub btn_open_folder: &'static str,
    pub btn_open_settings: &'static str,
    pub btn_refresh_windows: &'static str,
    pub btn_crosshair_pick: &'static str,
    pub btn_cancel: &'static str,
    pub btn_save: &'static str,
    pub btn_reset_defaults: &'static str,
    pub btn_confirm_and_start: &'static str,

    // Onboarding & guidance
    pub guide_title: &'static str,
    pub guide_step_1_title: &'static str,
    pub guide_step_1_desc: &'static str,
    pub guide_step_2_title: &'static str,
    pub guide_step_2_desc: &'static str,
    pub guide_step_3_title: &'static str,
    pub guide_step_3_desc: &'static str,
    pub guide_hotkey_hint: &'static str,
    pub guide_tray_hint: &'static str,

    // Window picker section
    pub picker_section_title: &'static str,
    pub picker_meeting_group: &'static str,
    pub picker_other_group: &'static str,
    pub picker_confirm_banner: &'static str,
    pub picker_ambiguous_banner: &'static str,
    pub picker_empty_hint: &'static str,
    pub picker_remember_app: &'static str,
    pub picker_col_app: &'static str,
    pub picker_col_title: &'static str,
    pub picker_col_size: &'static str,
    pub picker_col_match: &'static str,
    pub picker_btn_bind: &'static str,
    pub picker_recommended: &'static str,
    pub picker_candidate: &'static str,
    pub picker_other: &'static str,
    pub picker_crosshair_tip: &'static str,

    // Gallery view
    pub gallery_sessions_title: &'static str,
    pub gallery_no_sessions: &'static str,
    pub gallery_no_slides: &'static str,
    pub gallery_select_slide_hint: &'static str,
    pub gallery_btn_refresh: &'static str,
    pub gallery_sort_asc: &'static str,
    pub gallery_sort_desc: &'static str,
    pub gallery_btn_copy: &'static str,
    pub gallery_btn_open_orig: &'static str,
    pub gallery_btn_delete: &'static str,
    pub gallery_btn_export_images: &'static str,
    pub gallery_btn_export_pdf: &'static str,
    pub gallery_btn_merge_pdf: &'static str,
    pub gallery_chk_a4_fit: &'static str,
    pub gallery_select_all: &'static str,
    pub gallery_clear_selection: &'static str,
    pub gallery_preview_title: &'static str,
    pub gallery_copied_toast: &'static str,
    pub gallery_deleted_toast: &'static str,
    pub gallery_btn_delete_session: &'static str,
    pub gallery_btn_confirm_delete_session: &'static str,
    pub gallery_btn_clean_empty: &'static str,
    pub gallery_session_deleted_toast: &'static str,
    pub gallery_empty_cleaned_toast: &'static str,

    // Settings view
    pub settings_title: &'static str,
    pub settings_sec_general: &'static str,
    pub settings_sec_capture: &'static str,
    pub settings_sec_options: &'static str,
    pub settings_sec_thresholds: &'static str,
    pub settings_sec_about: &'static str,
    pub settings_language: &'static str,
    pub settings_theme: &'static str,
    pub settings_show_on_startup: &'static str,
    pub settings_auto_hide_bar: &'static str,
    pub settings_capture_mode: &'static str,
    pub settings_binding_mode: &'static str,
    pub settings_image_resolution: &'static str,
    pub settings_image_quality: &'static str,
    pub settings_gpu_backend: &'static str,
    pub settings_gpu_status: &'static str,
    pub settings_analysis_hz: &'static str,
    pub settings_stability_ms: &'static str,
    pub settings_hotkey: &'static str,
    pub settings_hotkey_invalid: &'static str,
    pub settings_hide_cursor: &'static str,
    pub settings_hide_border: &'static str,
    pub settings_dedup_enabled: &'static str,
    pub settings_manual_bypass: &'static str,
    pub settings_unsaved_hint: &'static str,
    pub settings_btn_reset_thresholds: &'static str,
    pub settings_thresh_hint: &'static str,
    pub settings_thresh_advanced_toggle: &'static str,
    pub settings_thresh_global_mad: &'static str,
    pub settings_thresh_global_mad_tip: &'static str,
    pub settings_thresh_changed_area: &'static str,
    pub settings_thresh_changed_area_tip: &'static str,
    pub settings_thresh_phash: &'static str,
    pub settings_thresh_phash_tip: &'static str,
    pub settings_thresh_ssim: &'static str,
    pub settings_thresh_ssim_tip: &'static str,
    pub settings_thresh_grid_mad: &'static str,
    pub settings_thresh_grid_mad_tip: &'static str,
    pub settings_thresh_grid_blocks: &'static str,
    pub settings_thresh_grid_blocks_tip: &'static str,
    pub settings_thresh_high_res: &'static str,
    pub settings_thresh_high_res_tip: &'static str,
    pub settings_thresh_pixel_eps: &'static str,
    pub settings_thresh_pixel_eps_tip: &'static str,
    pub settings_thresh_roi_frames: &'static str,
    pub settings_thresh_roi_frames_tip: &'static str,
    pub settings_thresh_dynamic_ms: &'static str,
    pub settings_thresh_dynamic_ms_tip: &'static str,
    pub settings_thresh_cursor_px: &'static str,
    pub settings_thresh_cursor_px_tip: &'static str,
    pub settings_thresh_black_luma: &'static str,
    pub settings_thresh_black_luma_tip: &'static str,
    pub settings_thresh_black_std: &'static str,
    pub settings_thresh_black_std_tip: &'static str,
    pub settings_saved_toast: &'static str,
    pub settings_about_desc: &'static str,

    // Floating bar
    pub bar_btn_start: &'static str,
    pub bar_btn_pause: &'static str,
    pub bar_btn_resume: &'static str,
    pub bar_btn_snap: &'static str,
    pub bar_btn_roi: &'static str,
    pub bar_btn_home: &'static str,
    pub bar_btn_bind: &'static str,

    // ROI Overlay
    pub roi_overlay_title: &'static str,
    pub roi_overlay_banner: &'static str,
    pub roi_overlay_reset: &'static str,
    pub roi_overlay_cancel: &'static str,

    // Tray menu & balloon
    pub tray_open_main: &'static str,
    pub tray_bind_window: &'static str,
    pub tray_start: &'static str,
    pub tray_pause: &'static str,
    pub tray_resume: &'static str,
    pub tray_stop: &'static str,
    pub tray_snapshot: &'static str,
    pub tray_open_folder: &'static str,
    pub tray_export_pdf: &'static str,
    pub tray_settings: &'static str,
    pub tray_exit: &'static str,
    pub tray_minimized_title: &'static str,
    pub tray_minimized_body: &'static str,
    pub tray_no_session_to_export: &'static str,
    pub roi_target_minimized_toast: &'static str,
    pub hotkey_conflict_badge: &'static str,

    // Recent activity card
    pub recent_slides_title: &'static str,
    pub recent_slides_empty: &'static str,
    pub view_all_in_gallery: &'static str,
}

static ZH_CN: UiStrings = UiStrings {
    app_name: "MeetingCapture",
    app_subtitle: "本地轻量会议课件自动采集工具",
    window_title_main: "MeetingCapture - 会议课件自动采集工具",

    nav_workspace: "采集工作台",
    nav_gallery: "历史课件",
    nav_settings: "设置",
    nav_hide_to_tray: "隐藏到托盘",
    nav_quit: "退出",

    status_idle: "待机",
    status_selecting: "正在选择窗口",
    status_confirm: "等待确认",
    status_capturing: "自动采集中",
    status_paused: "已暂停",
    status_paused_minimized: "窗口已最小化，采集暂停",
    status_dynamic_video: "视频播放中，暂停自动截图",
    status_protected_black: "画面受保护或黑屏",
    status_reconnecting: "正在自动重连窗口...",
    status_error: "运行异常",

    target_unbound: "尚未绑定目标会议窗口",
    target_label: "当前窗口",
    gpu_label: "图形引擎",
    roi_label: "采集区域",
    slides_count_label: "本次已采集",

    btn_bind_window: "选择会议窗口",
    btn_start_capture: "开始采集",
    btn_pause_capture: "暂停采集",
    btn_resume_capture: "继续采集",
    btn_stop_capture: "停止采集",
    btn_manual_snapshot: "立即截图",
    btn_select_roi: "框选区域",
    btn_reset_roi: "恢复自动",
    btn_open_folder: "打开保存目录",
    btn_open_settings: "参数设置",
    btn_refresh_windows: "刷新",
    btn_crosshair_pick: "屏幕选窗",
    btn_cancel: "取消",
    btn_save: "保存设置",
    btn_reset_defaults: "恢复默认",
    btn_confirm_and_start: "确认并采集",

    guide_title: "三步上手 MeetingCapture",
    guide_step_1_title: "1. 选择会议窗口",
    guide_step_1_desc: "从下方列表点击腾讯会议 / 钉钉 / 飞书 / Teams / Zoom 等共享窗口，或直接用「十字准星拾取」点选任意窗口。",
    guide_step_2_title: "2. 开启后台自动采集",
    guide_step_2_desc: "点击「开始采集」后可照常切到其他应用办公；窗口被遮挡仍可持续采集，PPT 翻页稳定后自动无损保存。",
    guide_step_3_title: "3. 整理与无损导出",
    guide_step_3_desc: "在「历史课件」中按会议浏览、复制图片、筛选删除、批量导出 PNG 或按原始宽高比无损合并为 PDF。",
    guide_hotkey_hint: "全局手动截图快捷键：",
    guide_tray_hint: "关闭主窗口将最小化至系统托盘继续后台采集；单击托盘图标可随时唤回。",

    picker_section_title: "可用窗口",
    picker_meeting_group: "会议窗口",
    picker_other_group: "其他窗口",
    picker_confirm_banner: "允许采集这个窗口吗？",
    picker_ambiguous_banner: "找到多个会议窗口，请选择正在共享的窗口。",
    picker_empty_hint: "打开演示窗口后，点击刷新。",
    picker_remember_app: "记住此应用",
    picker_col_app: "应用",
    picker_col_title: "窗口标题",
    picker_col_size: "分辨率",
    picker_col_match: "识别",
    picker_btn_bind: "采集",
    picker_recommended: "会议窗口",
    picker_candidate: "候选",
    picker_other: "其他",
    picker_crosshair_tip: "单击目标窗口，按 Esc 或右键取消。",

    gallery_sessions_title: "会议记录",
    gallery_no_sessions: "还没有采集记录",
    gallery_no_slides: "这场会议还没有截图",
    gallery_select_slide_hint: "选择一张截图预览",
    gallery_btn_refresh: "刷新",
    gallery_sort_asc: "时间正序",
    gallery_sort_desc: "时间倒序",
    gallery_btn_copy: "复制图片",
    gallery_btn_open_orig: "打开原图",
    gallery_btn_delete: "删除",
    gallery_btn_export_images: "导出 PNG",
    gallery_btn_export_pdf: "导出 PDF",
    gallery_btn_merge_pdf: "合并全部会议",
    gallery_chk_a4_fit: "适配 A4",
    gallery_select_all: "全选",
    gallery_clear_selection: "取消全选",
    gallery_preview_title: "高清大图预览",
    gallery_copied_toast: "已将原图复制到系统剪贴板",
    gallery_deleted_toast: "截图已删除",
    gallery_btn_delete_session: "删除",
    gallery_btn_confirm_delete_session: "确认删除",
    gallery_btn_clean_empty: "清理空记录",
    gallery_session_deleted_toast: "会议记录已删除",
    gallery_empty_cleaned_toast: "已清理空记录",

    settings_title: "设置",
    settings_sec_general: "外观与启动",
    settings_sec_capture: "采集与保存",
    settings_sec_options: "画面与去重",
    settings_sec_thresholds: "翻页识别",
    settings_sec_about: "运行特性与隐私说明",
    settings_language: "语言",
    settings_theme: "主题",
    settings_show_on_startup: "启动时显示主窗口",
    settings_auto_hide_bar: "切到其他应用时隐藏",
    settings_capture_mode: "采集模式",
    settings_binding_mode: "选窗方式",
    settings_image_resolution: "图片分辨率",
    settings_image_quality: "图片质量",
    settings_gpu_backend: "采集引擎",
    settings_gpu_status: "当前设备",
    settings_analysis_hz: "分析频率",
    settings_stability_ms: "翻页后等待",
    settings_hotkey: "截图快捷键",
    settings_hotkey_invalid: "格式有误",
    settings_hide_cursor: "隐藏鼠标指针（系统支持时）",
    settings_hide_border: "隐藏采集边框（系统支持时）",
    settings_dedup_enabled: "跳过重复课件",
    settings_manual_bypass: "手动截图保留重复页",
    settings_unsaved_hint: "未保存",
    settings_btn_reset_thresholds: "重置阈值",
    settings_thresh_hint: "悬停查看每项的作用。",
    settings_thresh_advanced_toggle: "更多识别选项",
    settings_thresh_global_mad: "全局像素差异阈值 (MAD)",
    settings_thresh_global_mad_tip: "整帧平均灰度变化超过此值时判定为明显翻页（默认 4.5，越小越敏感）",
    settings_thresh_changed_area: "变化面积占比阈值 (%)",
    settings_thresh_changed_area_tip: "发生明显变化的像素占画面比例阈值（默认 1.5%，越小越敏感）",
    settings_thresh_phash: "感知哈希距离阈值 (pHash)",
    settings_thresh_phash_tip: "64 位感知哈希汉明距离，用于快速判定翻页与相似去重（默认 5，越小越敏感）",
    settings_thresh_ssim: "结构相似度阈值 (SSIM)",
    settings_thresh_ssim_tip: "结构相似度低于此值时视为有效内容变化（默认 0.985，越高越敏感）",
    settings_thresh_grid_mad: "局部网格块差异阈值 (16×9)",
    settings_thresh_grid_mad_tip: "单个 16×9 局部网格区域的灰度变化阈值，用于检测文字或图表局部更新（默认 6.0）",
    settings_thresh_grid_blocks: "触发变化的局部块数",
    settings_thresh_grid_blocks_tip: "至少达到该数量的 16×9 网格块变化时才进入候选页面（默认 2）",
    settings_thresh_high_res: "高分辨率复核差异阈值",
    settings_thresh_high_res_tip: "对变化区域执行高分辨率二次比对的阈值，避免漏检小字号数字/表格变化（默认 8.0）",
    settings_thresh_pixel_eps: "单像素变化容差 (Epsilon)",
    settings_thresh_pixel_eps_tip: "单像素灰度差超过此值才计入变化面积，可抑制视频压缩噪点（默认 12）",
    settings_thresh_roi_frames: "自动区域稳定帧数",
    settings_thresh_roi_frames_tip: "自动识别 PPT 区域边界前需要连续稳定的帧数（默认 3）",
    settings_thresh_dynamic_ms: "动态视频判定时长 (毫秒)",
    settings_thresh_dynamic_ms_tip: "画面持续变化超过此时长后自动进入视频暂停模式，防止播放视频时频繁误截（默认 2500 ms）",
    settings_thresh_cursor_px: "光标移动忽略半径 (像素)",
    settings_thresh_cursor_px_tip: "孤立小范围光标或激光笔抖动的忽略半径（默认 16 px）",
    settings_thresh_black_luma: "黑屏平均亮度阈值",
    settings_thresh_black_luma_tip: "平均亮度低于此值且极度平坦时判定为加载黑屏或受保护画面（默认 8.0）",
    settings_thresh_black_std: "黑屏亮度标准差阈值",
    settings_thresh_black_std_tip: "配合黑屏亮度阈值过滤纯黑加载过渡画面（默认 2.0）",
    settings_saved_toast: "设置已保存并立即生效",
    settings_about_desc: "100% 本地离线运行（零网络通信）、不注入目标进程、支持 Direct3D 11 / 12 后台窗口采集与无损 PNG / PDF 导出。",

    bar_btn_start: "开始",
    bar_btn_pause: "暂停",
    bar_btn_resume: "继续",
    bar_btn_snap: "截图",
    bar_btn_roi: "区域",
    bar_btn_home: "课件",
    bar_btn_bind: "选窗",

    roi_overlay_title: "MeetingCapture - 手动框选课件区域",
    roi_overlay_banner: "按住鼠标左键拖动框选 PPT 课件区域，松开确认；按 Esc 键取消",
    roi_overlay_reset: "恢复自动识别",
    roi_overlay_cancel: "取消",

    tray_open_main: "打开工作台",
    tray_bind_window: "选择窗口",
    tray_start: "开始自动采集",
    tray_pause: "暂停采集",
    tray_resume: "继续采集",
    tray_stop: "停止采集",
    tray_snapshot: "立即手动截图",
    tray_open_folder: "打开保存目录",
    tray_export_pdf: "导出最近会话为 PDF...",
    tray_settings: "设置",
    tray_exit: "退出程序",
    tray_minimized_title: "MeetingCapture 仍在后台运行",
    tray_minimized_body: "单击托盘图标可重新打开工作台。",
    tray_no_session_to_export: "当前尚无已采集的会议会话可供导出。",
    roi_target_minimized_toast: "请先还原目标窗口，再框选区域。",
    hotkey_conflict_badge: "快捷键冲突",

    recent_slides_title: "最近截图",
    recent_slides_empty: "开始采集后，每一页稳定的 PPT 课件会按时间顺序实时排列于此。",
    view_all_in_gallery: "查看全部",
};

static EN_US: UiStrings = UiStrings {
    app_name: "MeetingCapture",
    app_subtitle: "Lightweight Local Meeting Slide Auto-Capture",
    window_title_main: "MeetingCapture - Automatic Meeting Slide Capture",

    nav_workspace: "Workspace",
    nav_gallery: "Gallery",
    nav_settings: "Settings",
    nav_hide_to_tray: "Hide to tray",
    nav_quit: "Exit",

    status_idle: "Idle",
    status_selecting: "Selecting Window",
    status_confirm: "Awaiting confirmation",
    status_capturing: "Capturing",
    status_paused: "Paused",
    status_paused_minimized: "Paused while minimized",
    status_dynamic_video: "Video detected, auto-capture paused",
    status_protected_black: "Protected or Blank Content",
    status_reconnecting: "Reconnecting Target Window...",
    status_error: "Error",

    target_unbound: "No meeting window bound yet",
    target_label: "Current",
    gpu_label: "Graphics Engine",
    roi_label: "Capture Region",
    slides_count_label: "Captured Slides",

    btn_bind_window: "Select Meeting Window",
    btn_start_capture: "Start capture",
    btn_pause_capture: "Pause",
    btn_resume_capture: "Resume",
    btn_stop_capture: "Stop",
    btn_manual_snapshot: "Snapshot",
    btn_select_roi: "Select region",
    btn_reset_roi: "Auto region",
    btn_open_folder: "Open folder",
    btn_open_settings: "Settings",
    btn_refresh_windows: "Refresh",
    btn_crosshair_pick: "Pick on screen",
    btn_cancel: "Cancel",
    btn_save: "Save changes",
    btn_reset_defaults: "Restore defaults",
    btn_confirm_and_start: "Confirm and start",

    guide_title: "Quick Start in 3 Steps",
    guide_step_1_title: "1. Bind Meeting Window",
    guide_step_1_desc: "Pick Tencent Meeting, DingTalk, Feishu, Teams, or Zoom from the list below, or click Crosshair Picker to target any window.",
    guide_step_2_title: "2. Capture in Background",
    guide_step_2_desc: "Click Start Capture and keep working normally. Occluded windows stay captured and stable slide changes save losslessly.",
    guide_step_3_title: "3. Browse & Export PDF",
    guide_step_3_desc: "Open Slide Gallery to review sessions, copy slides to clipboard, delete duplicates, batch export PNGs, or merge lossless PDFs.",
    guide_hotkey_hint: "Global Manual Snapshot Hotkey: ",
    guide_tray_hint: "Closing the main window minimizes to the system tray while background capture continues. Click the tray icon anytime to restore.",

    picker_section_title: "Windows",
    picker_meeting_group: "Meeting windows",
    picker_other_group: "Other windows",
    picker_confirm_banner: "Capture this window?",
    picker_ambiguous_banner: "Choose the window sharing the presentation.",
    picker_empty_hint: "Open the presentation window and click Refresh.",
    picker_remember_app: "Remember this app",
    picker_col_app: "App",
    picker_col_title: "Window Title",
    picker_col_size: "Size",
    picker_col_match: "Match",
    picker_btn_bind: "Capture",
    picker_recommended: "Meeting",
    picker_candidate: "Candidate",
    picker_other: "Other",
    picker_crosshair_tip: "Click a window. Press Esc or right-click to cancel.",

    gallery_sessions_title: "Sessions",
    gallery_no_sessions: "No sessions yet",
    gallery_no_slides: "No slides in this session",
    gallery_select_slide_hint: "Select a slide to preview",
    gallery_btn_refresh: "Refresh",
    gallery_sort_asc: "Oldest first",
    gallery_sort_desc: "Newest first",
    gallery_btn_copy: "Copy image",
    gallery_btn_open_orig: "Open image",
    gallery_btn_delete: "Delete",
    gallery_btn_export_images: "Export PNG",
    gallery_btn_export_pdf: "Export PDF",
    gallery_btn_merge_pdf: "Merge all sessions",
    gallery_chk_a4_fit: "Fit A4",
    gallery_select_all: "Select all",
    gallery_clear_selection: "Clear all",
    gallery_preview_title: "Full Preview",
    gallery_copied_toast: "Copied full-resolution image to clipboard",
    gallery_deleted_toast: "Slides deleted",
    gallery_btn_delete_session: "Delete",
    gallery_btn_confirm_delete_session: "Confirm",
    gallery_btn_clean_empty: "Clear empty",
    gallery_session_deleted_toast: "Session deleted",
    gallery_empty_cleaned_toast: "Empty sessions removed",

    settings_title: "Settings",
    settings_sec_general: "Appearance and startup",
    settings_sec_capture: "Capture and storage",
    settings_sec_options: "Image and duplicates",
    settings_sec_thresholds: "Slide detection",
    settings_sec_about: "Privacy & Architecture",
    settings_language: "Language",
    settings_theme: "Theme",
    settings_show_on_startup: "Show the main window at startup",
    settings_auto_hide_bar: "Hide when using other apps",
    settings_capture_mode: "Capture mode",
    settings_binding_mode: "Window selection",
    settings_image_resolution: "Resolution",
    settings_image_quality: "Image quality",
    settings_gpu_backend: "Capture engine",
    settings_gpu_status: "Current device",
    settings_analysis_hz: "Analysis rate",
    settings_stability_ms: "Wait after page change",
    settings_hotkey: "Snapshot hotkey",
    settings_hotkey_invalid: "Invalid shortcut",
    settings_hide_cursor: "Hide the pointer when supported",
    settings_hide_border: "Hide the capture border when supported",
    settings_dedup_enabled: "Skip duplicate slides",
    settings_manual_bypass: "Keep duplicates for manual snapshots",
    settings_unsaved_hint: "Unsaved",
    settings_btn_reset_thresholds: "Reset thresholds",
    settings_thresh_hint: "Hover over a setting for details.",
    settings_thresh_advanced_toggle: "More detection options",
    settings_thresh_global_mad: "Global Pixel Diff (MAD)",
    settings_thresh_global_mad_tip: "Average frame luma delta required to trigger global slide change (default 4.5, lower = more sensitive)",
    settings_thresh_changed_area: "Changed Area Ratio (%)",
    settings_thresh_changed_area_tip: "Percentage of pixels that must change to trigger detection (default 1.5%, lower = more sensitive)",
    settings_thresh_phash: "Perceptual Hash Distance (pHash)",
    settings_thresh_phash_tip: "64-bit pHash Hamming distance for slide transitions & similarity dedup (default 5, lower = more sensitive)",
    settings_thresh_ssim: "Structural Similarity (SSIM)",
    settings_thresh_ssim_tip: "Triggers change when frame SSIM drops below this value (default 0.985, higher = more sensitive)",
    settings_thresh_grid_mad: "Local Grid Block MAD (16×9)",
    settings_thresh_grid_mad_tip: "Per-block luma delta in the 16×9 grid for catching local text or chart edits (default 6.0)",
    settings_thresh_grid_blocks: "Changed Grid Blocks Required",
    settings_thresh_grid_blocks_tip: "Minimum changed 16×9 grid blocks required to enter candidate state (default 2)",
    settings_thresh_high_res: "High-Res Detail Verify Threshold",
    settings_thresh_high_res_tip: "High-resolution patch verification threshold to catch small number/table updates (default 8.0)",
    settings_thresh_pixel_eps: "Per-Pixel Diff Tolerance (Eps)",
    settings_thresh_pixel_eps_tip: "Minimum per-pixel luma change counted toward changed area to suppress compression noise (default 12)",
    settings_thresh_roi_frames: "Auto-ROI Stability Frames",
    settings_thresh_roi_frames_tip: "Consecutive stable frames required before locking an auto-detected slide region (default 3)",
    settings_thresh_dynamic_ms: "Dynamic Video Duration (ms)",
    settings_thresh_dynamic_ms_tip: "Continuous motion duration before pausing auto-capture for video playback (default 2500 ms)",
    settings_thresh_cursor_px: "Cursor Ignore Radius (px)",
    settings_thresh_cursor_px_tip: "Radius for ignoring isolated cursor or laser-pointer jitter (default 16 px)",
    settings_thresh_black_luma: "Black Screen Mean Luma",
    settings_thresh_black_luma_tip: "Mean frame luma below which a flat frame is treated as blank or protected (default 8.0)",
    settings_thresh_black_std: "Black Screen Luma StdDev",
    settings_thresh_black_std_tip: "Maximum luma standard deviation used with mean luma to filter black transitions (default 2.0)",
    settings_saved_toast: "Settings saved and applied",
    settings_about_desc: "100% offline local execution (0 network calls), zero process injection, Direct3D 11 & Direct3D 12 WGC capture, lossless PNG & PDF export.",

    bar_btn_start: "Start",
    bar_btn_pause: "Pause",
    bar_btn_resume: "Resume",
    bar_btn_snap: "Snap",
    bar_btn_roi: "Region",
    bar_btn_home: "Gallery",
    bar_btn_bind: "Pick",

    roi_overlay_title: "MeetingCapture - Select Slide Region",
    roi_overlay_banner: "Drag with left mouse button to select the PPT slide area; release to confirm, press Esc to cancel",
    roi_overlay_reset: "Reset to Auto",
    roi_overlay_cancel: "Cancel",

    tray_open_main: "Open workspace",
    tray_bind_window: "Choose window",
    tray_start: "Start Capture",
    tray_pause: "Pause Capture",
    tray_resume: "Resume Capture",
    tray_stop: "Stop Capture",
    tray_snapshot: "Manual Snapshot Now",
    tray_open_folder: "Open Save Folder",
    tray_export_pdf: "Export Latest Session to PDF...",
    tray_settings: "Settings",
    tray_exit: "Exit MeetingCapture",
    tray_minimized_title: "MeetingCapture is running in the tray",
    tray_minimized_body: "Click the tray icon to reopen the workspace.",
    tray_no_session_to_export: "No captured sessions are available to export yet.",
    roi_target_minimized_toast: "Restore the window before selecting a region.",
    hotkey_conflict_badge: "Hotkey conflict",

    recent_slides_title: "Recent slides",
    recent_slides_empty: "Captured slides appear here chronologically as each page settles.",
    view_all_in_gallery: "View all",
};

pub const fn tr(lang: Language) -> &'static UiStrings {
    match lang {
        Language::ZhCn => &ZH_CN,
        Language::EnUs => &EN_US,
    }
}

pub const fn language_label(lang: Language) -> &'static str {
    match lang {
        Language::ZhCn => "简体中文",
        Language::EnUs => "English",
    }
}

pub const fn theme_label(lang: Language, theme: UiTheme) -> &'static str {
    match (lang, theme) {
        (Language::ZhCn, UiTheme::System) => "跟随系统",
        (Language::ZhCn, UiTheme::Light) => "浅色模式",
        (Language::ZhCn, UiTheme::Dark) => "深色模式",
        (Language::EnUs, UiTheme::System) => "Follow System",
        (Language::EnUs, UiTheme::Light) => "Light",
        (Language::EnUs, UiTheme::Dark) => "Dark",
    }
}

pub const fn capture_mode_label(lang: Language, mode: CaptureMode) -> &'static str {
    match (lang, mode) {
        (Language::ZhCn, CaptureMode::Smart) => "智能模式（推荐）",
        (Language::ZhCn, CaptureMode::FullPage) => "完整页面模式（保留整个窗口）",
        (Language::ZhCn, CaptureMode::HighSensitivity) => "高敏感模式（保留细微数字/文字变化）",
        (Language::EnUs, CaptureMode::Smart) => "Smart (Recommended)",
        (Language::EnUs, CaptureMode::FullPage) => "Full window",
        (Language::EnUs, CaptureMode::HighSensitivity) => "High Sensitivity (Subtle Edits)",
    }
}

pub const fn binding_mode_label(lang: Language, mode: BindingMode) -> &'static str {
    match (lang, mode) {
        (Language::ZhCn, BindingMode::Auto) => "自动识别会议窗口",
        (Language::ZhCn, BindingMode::ManualWindow) => "手动选择目标窗口",
        (Language::ZhCn, BindingMode::CustomProcessRule) => "自定义进程规则",
        (Language::EnUs, BindingMode::Auto) => "Auto Detect Meeting Window",
        (Language::EnUs, BindingMode::ManualWindow) => "Manual Window Selection",
        (Language::EnUs, BindingMode::CustomProcessRule) => "Custom Process Rules",
    }
}

pub const fn gpu_backend_label(lang: Language, backend: GpuBackend) -> &'static str {
    match (lang, backend) {
        (Language::ZhCn, GpuBackend::Auto) => "自动选择（推荐）",
        (Language::ZhCn, GpuBackend::Direct3D11) => "Direct3D 11",
        (Language::ZhCn, GpuBackend::Direct3D12) => "Direct3D 12",
        (Language::EnUs, GpuBackend::Auto) => "Auto (Recommended)",
        (Language::EnUs, GpuBackend::Direct3D11) => "Direct3D 11",
        (Language::EnUs, GpuBackend::Direct3D12) => "Direct3D 12",
    }
}

pub const fn image_resolution_label(lang: Language, res: ImageResolution) -> &'static str {
    match (lang, res) {
        (Language::ZhCn, ImageResolution::Original) => "原始分辨率",
        (Language::ZhCn, ImageResolution::Uhd4K) => "4K（最高 3840×2160）",
        (Language::ZhCn, ImageResolution::Qhd2K) => "2K（最高 2560×1440）",
        (Language::ZhCn, ImageResolution::Fhd1080p) => "1080p（最高 1920×1080）",
        (Language::ZhCn, ImageResolution::Hd720p) => "720p（最高 1280×720）",
        (Language::EnUs, ImageResolution::Original) => "Original (Native)",
        (Language::EnUs, ImageResolution::Uhd4K) => "4K (Max 3840×2160)",
        (Language::EnUs, ImageResolution::Qhd2K) => "2K (Max 2560×1440)",
        (Language::EnUs, ImageResolution::Fhd1080p) => "1080p (Max 1920×1080)",
        (Language::EnUs, ImageResolution::Hd720p) => "720p (Max 1280×720)",
    }
}

pub const fn image_quality_label(lang: Language, quality: ImageQuality) -> &'static str {
    match (lang, quality) {
        (Language::ZhCn, ImageQuality::Lossless) => "无损原画（默认）",
        (Language::ZhCn, ImageQuality::High) => "高清无损（高压缩比）",
        (Language::ZhCn, ImageQuality::Balanced) => "均衡（减少颜色）",
        (Language::ZhCn, ImageQuality::Compact) => "小体积（进一步减少颜色）",
        (Language::EnUs, ImageQuality::Lossless) => "Lossless Original (Default)",
        (Language::EnUs, ImageQuality::High) => "High Lossless (Best Compression)",
        (Language::EnUs, ImageQuality::Balanced) => "Balanced (Smaller, Sharp Text)",
        (Language::EnUs, ImageQuality::Compact) => "Compact (Smallest File Size)",
    }
}

pub const fn active_gpu_label(lang: Language, backend: ActiveGpuBackend) -> &'static str {
    match (lang, backend) {
        (Language::ZhCn, ActiveGpuBackend::None) => "待机未激活",
        (Language::ZhCn, ActiveGpuBackend::Direct3D11Hardware) => "Direct3D 11（硬件加速）",
        (Language::ZhCn, ActiveGpuBackend::Direct3D11Warp) => "Direct3D 11（WARP 软渲染）",
        (Language::ZhCn, ActiveGpuBackend::Direct3D12Hardware) => "Direct3D 12（硬件加速）",
        (Language::ZhCn, ActiveGpuBackend::Direct3D12Warp) => "Direct3D 12（WARP 软渲染）",
        (Language::EnUs, ActiveGpuBackend::None) => "Standby",
        (Language::EnUs, ActiveGpuBackend::Direct3D11Hardware) => "Direct3D 11 (Hardware)",
        (Language::EnUs, ActiveGpuBackend::Direct3D11Warp) => "Direct3D 11 (WARP)",
        (Language::EnUs, ActiveGpuBackend::Direct3D12Hardware) => "Direct3D 12 (Hardware)",
        (Language::EnUs, ActiveGpuBackend::Direct3D12Warp) => "Direct3D 12 (WARP)",
    }
}

pub const fn active_gpu_short_tag(lang: Language, backend: ActiveGpuBackend) -> &'static str {
    match (lang, backend) {
        (_, ActiveGpuBackend::None) => "",
        (Language::ZhCn, ActiveGpuBackend::Direct3D11Hardware) => "D3D11 硬件",
        (Language::ZhCn, ActiveGpuBackend::Direct3D11Warp) => "D3D11 软渲染",
        (Language::ZhCn, ActiveGpuBackend::Direct3D12Hardware) => "D3D12 硬件",
        (Language::ZhCn, ActiveGpuBackend::Direct3D12Warp) => "D3D12 软渲染",
        (Language::EnUs, ActiveGpuBackend::Direct3D11Hardware) => "D3D11 HW",
        (Language::EnUs, ActiveGpuBackend::Direct3D11Warp) => "D3D11 WARP",
        (Language::EnUs, ActiveGpuBackend::Direct3D12Hardware) => "D3D12 HW",
        (Language::EnUs, ActiveGpuBackend::Direct3D12Warp) => "D3D12 WARP",
    }
}

pub fn app_kind_label(lang: Language, kind: &AppKind) -> String {
    match (lang, kind) {
        (Language::ZhCn, AppKind::TencentMeeting) => "腾讯会议".to_string(),
        (Language::ZhCn, AppKind::DingTalk) => "钉钉".to_string(),
        (Language::ZhCn, AppKind::Feishu) => "飞书".to_string(),
        (Language::ZhCn, AppKind::Teams) => "Microsoft Teams".to_string(),
        (Language::ZhCn, AppKind::Zoom) => "Zoom".to_string(),
        (Language::ZhCn, AppKind::Custom(name)) => format!("自定义 ({name})"),
        (Language::ZhCn, AppKind::Unknown) => "其他应用".to_string(),
        (Language::EnUs, AppKind::TencentMeeting) => "Tencent Meeting".to_string(),
        (Language::EnUs, AppKind::DingTalk) => "DingTalk".to_string(),
        (Language::EnUs, AppKind::Feishu) => "Feishu".to_string(),
        (Language::EnUs, AppKind::Teams) => "Microsoft Teams".to_string(),
        (Language::EnUs, AppKind::Zoom) => "Zoom".to_string(),
        (Language::EnUs, AppKind::Custom(name)) => format!("Custom ({name})"),
        (Language::EnUs, AppKind::Unknown) => "Other App".to_string(),
    }
}

pub const fn roi_source_label(lang: Language, source: RoiSource) -> &'static str {
    match (lang, source) {
        (Language::ZhCn, RoiSource::Manual) => "手动框选",
        (Language::ZhCn, RoiSource::AppLayoutRule) => "应用布局自动识别",
        (Language::ZhCn, RoiSource::ImageFeatureAuto) => "图像边界自动识别",
        (Language::ZhCn, RoiSource::FullFrameFallback) => "全窗口画面",
        (Language::EnUs, RoiSource::Manual) => "Manual Region",
        (Language::EnUs, RoiSource::AppLayoutRule) => "App Layout Auto",
        (Language::EnUs, RoiSource::ImageFeatureAuto) => "Image Edge Auto",
        (Language::EnUs, RoiSource::FullFrameFallback) => "Full Window",
    }
}

pub const fn capture_reason_label(lang: Language, reason: CaptureReason) -> &'static str {
    match (lang, reason) {
        (Language::ZhCn, CaptureReason::AutoSlideChange) => "自动翻页",
        (Language::ZhCn, CaptureReason::AutoLocalDetailChange) => "局部内容变化",
        (Language::ZhCn, CaptureReason::ManualHotkey) => "快捷键截图",
        (Language::ZhCn, CaptureReason::ManualUiButton) => "手动截图",
        (Language::EnUs, CaptureReason::AutoSlideChange) => "Auto Slide Change",
        (Language::EnUs, CaptureReason::AutoLocalDetailChange) => "Local Detail Change",
        (Language::EnUs, CaptureReason::ManualHotkey) => "Hotkey Snapshot",
        (Language::EnUs, CaptureReason::ManualUiButton) => "Manual Snapshot",
    }
}

pub const fn session_status_label(lang: Language, status: SessionLifecycleStatus) -> &'static str {
    match (lang, status) {
        (Language::ZhCn, SessionLifecycleStatus::Active) => "进行中",
        (Language::ZhCn, SessionLifecycleStatus::Completed) => "已完成",
        (Language::ZhCn, SessionLifecycleStatus::RecoveredUnclean) => "已恢复",
        (Language::EnUs, SessionLifecycleStatus::Active) => "Active",
        (Language::EnUs, SessionLifecycleStatus::Completed) => "Completed",
        (Language::EnUs, SessionLifecycleStatus::RecoveredUnclean) => "Recovered",
    }
}

pub const fn status_label(lang: Language, status: &CaptureStatus) -> &'static str {
    let s = tr(lang);
    match status {
        CaptureStatus::Idle => s.status_idle,
        CaptureStatus::SelectingTarget => s.status_selecting,
        CaptureStatus::AwaitingFirstConfirm(_) => s.status_confirm,
        CaptureStatus::Capturing => s.status_capturing,
        CaptureStatus::PausedByUser => s.status_paused,
        CaptureStatus::PausedMinimized => s.status_paused_minimized,
        CaptureStatus::DynamicVideo => s.status_dynamic_video,
        CaptureStatus::ProtectedBlack => s.status_protected_black,
        CaptureStatus::Reconnecting => s.status_reconnecting,
        CaptureStatus::Error(_) => s.status_error,
    }
}

pub const fn floating_bar_status_short(lang: Language, status: &CaptureStatus) -> &'static str {
    match (lang, status) {
        (Language::ZhCn, CaptureStatus::Idle) => "待机",
        (Language::ZhCn, CaptureStatus::SelectingTarget) => "选窗",
        (Language::ZhCn, CaptureStatus::AwaitingFirstConfirm(_)) => "待确认",
        (Language::ZhCn, CaptureStatus::Capturing) => "采集中",
        (Language::ZhCn, CaptureStatus::PausedByUser) => "已暂停",
        (Language::ZhCn, CaptureStatus::PausedMinimized) => "最小化",
        (Language::ZhCn, CaptureStatus::DynamicVideo) => "视频中",
        (Language::ZhCn, CaptureStatus::ProtectedBlack) => "受保护",
        (Language::ZhCn, CaptureStatus::Reconnecting) => "重连中",
        (Language::ZhCn, CaptureStatus::Error(_)) => "异常",
        (Language::EnUs, CaptureStatus::Idle) => "Idle",
        (Language::EnUs, CaptureStatus::SelectingTarget) => "Select",
        (Language::EnUs, CaptureStatus::AwaitingFirstConfirm(_)) => "Confirm",
        (Language::EnUs, CaptureStatus::Capturing) => "Live",
        (Language::EnUs, CaptureStatus::PausedByUser | CaptureStatus::PausedMinimized) => "Paused",
        (Language::EnUs, CaptureStatus::DynamicVideo) => "Video",
        (Language::EnUs, CaptureStatus::ProtectedBlack) => "Locked",
        (Language::EnUs, CaptureStatus::Reconnecting) => "Reconn",
        (Language::EnUs, CaptureStatus::Error(_)) => "Error",
    }
}

pub fn format_tray_tooltip(
    lang: Language,
    status: &CaptureStatus,
    active_gpu: ActiveGpuBackend,
) -> String {
    let base = match status {
        CaptureStatus::Error(msg) => {
            let short: String = msg.chars().take(48).collect();
            format!("{} ({short})", status_label(lang, status))
        }
        _ => status_label(lang, status).to_string(),
    };
    let gpu_tag = active_gpu_short_tag(lang, active_gpu);
    let full = if gpu_tag.is_empty() {
        format!("MeetingCapture - {base}")
    } else {
        format!("MeetingCapture - {base} [{gpu_tag}]")
    };
    // Truncate to at most 120 UTF-16 code units (leaving headroom under NOTIFYICONDATAW::szTip's
    // 128-code-unit limit) on scalar boundaries so supplementary characters never split.
    let mut out = String::new();
    let mut utf16_len = 0usize;
    for ch in full.chars() {
        let u = ch.len_utf16();
        if utf16_len + u > 120 {
            break;
        }
        out.push(ch);
        utf16_len += u;
    }
    out
}

/// Converts an RFC3339 UTC timestamp string into local wall-clock time (`YYYY-MM-DD HH:MM:SS`),
/// falling back safely to a cleaned prefix if parsing fails.
pub fn format_utc_rfc3339_local(ts: &str) -> String {
    if let Ok(dt) = chrono::DateTime::parse_from_rfc3339(ts) {
        return dt
            .with_timezone(&chrono::Local)
            .format("%Y-%m-%d %H:%M:%S")
            .to_string();
    }
    ts.replace('T', " ")
        .trim_end_matches('Z')
        .chars()
        .take(19)
        .collect()
}

pub fn format_gpu_capabilities(lang: Language, caps: &WgcCapabilities) -> String {
    let active = active_gpu_label(lang, caps.active_gpu_backend);
    match lang {
        Language::ZhCn => {
            let d11 = if caps.d3d11_supported {
                "可用"
            } else {
                "不可用"
            };
            let d12 = if caps.d3d12_supported {
                "可用"
            } else {
                "不可用"
            };
            format!("{active}  |  D3D11 {d11}  ·  D3D12 {d12}")
        }
        Language::EnUs => {
            let d11 = if caps.d3d11_supported { "Ready" } else { "N/A" };
            let d12 = if caps.d3d12_supported { "Ready" } else { "N/A" };
            format!("{active}  |  D3D11 {d11}  ·  D3D12 {d12}")
        }
    }
}

pub fn format_slide_meta(lang: Language, slide: &SlideRecord) -> String {
    let reason = capture_reason_label(lang, slide.capture_reason);
    let ts_short = format_utc_rfc3339_local(&slide.captured_at_utc);
    match lang {
        Language::ZhCn => format!(
            "第 {:04} 页  ·  {}×{}  ·  {}  ·  {}  ·  重复出现 {} 次",
            slide.index,
            slide.width,
            slide.height,
            ts_short,
            reason,
            slide.reappearances.len()
        ),
        Language::EnUs => format!(
            "Slide #{:04}  ·  {}×{}  ·  {}  ·  {}  ·  Reappearances: {}",
            slide.index,
            slide.width,
            slide.height,
            ts_short,
            reason,
            slide.reappearances.len()
        ),
    }
}

pub fn format_slide_count_badge(lang: Language, count: usize) -> String {
    match lang {
        Language::ZhCn => format!("{count} 页"),
        Language::EnUs => {
            if count == 1 {
                "1 slide".to_string()
            } else {
                format!("{count} slides")
            }
        }
    }
}

pub fn format_export_completed(lang: Language, page_count: usize, path_display: &str) -> String {
    match lang {
        Language::ZhCn => format!("导出完成（共 {page_count} 页）：{path_display}"),
        Language::EnUs => {
            let unit = if page_count == 1 { "page" } else { "pages" };
            format!("Export completed ({page_count} {unit}): {path_display}")
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn default_language_is_simplified_chinese_and_both_tables_populated() {
        assert_eq!(Language::default(), Language::ZhCn);
        let zh = tr(Language::ZhCn);
        let en = tr(Language::EnUs);
        assert_eq!(zh.nav_workspace, "采集工作台");
        assert_eq!(en.nav_workspace, "Workspace");
        assert_ne!(zh.btn_start_capture, en.btn_start_capture);
        assert_ne!(zh.settings_title, en.settings_title);
        assert_ne!(zh.gallery_btn_clean_empty, en.gallery_btn_clean_empty);
        assert_ne!(zh.settings_sec_thresholds, en.settings_sec_thresholds);
        assert!(!zh.settings_thresh_global_mad.is_empty());
        assert!(!en.settings_thresh_global_mad.is_empty());

        let tip_zh = format_tray_tooltip(
            Language::ZhCn,
            &CaptureStatus::Capturing,
            ActiveGpuBackend::Direct3D12Hardware,
        );
        assert!(tip_zh.contains("自动采集中"));
        assert!(tip_zh.contains("D3D12 硬件"));

        let tip_en = format_tray_tooltip(
            Language::EnUs,
            &CaptureStatus::Capturing,
            ActiveGpuBackend::Direct3D11Hardware,
        );
        assert!(tip_en.contains("Capturing"));
        assert!(tip_en.contains("D3D11 HW"));
    }

    #[test]
    fn tray_tooltip_respects_utf16_limit_with_surrogates_and_en_plurals() {
        let emoji_err = "🎉".repeat(80);
        let tip = format_tray_tooltip(
            Language::EnUs,
            &CaptureStatus::Error(emoji_err),
            ActiveGpuBackend::Direct3D12Hardware,
        );
        let utf16_units: usize = tip.encode_utf16().count();
        assert!(
            utf16_units <= 120,
            "Tooltip UTF-16 length {utf16_units} exceeded 120-unit budget"
        );
        assert!(String::from_utf16(&tip.encode_utf16().collect::<Vec<u16>>()).is_ok());

        assert_eq!(format_slide_count_badge(Language::EnUs, 1), "1 slide");
        assert_eq!(format_slide_count_badge(Language::EnUs, 0), "0 slides");
        assert_eq!(format_slide_count_badge(Language::EnUs, 3), "3 slides");
        assert_eq!(
            format_export_completed(Language::EnUs, 1, "out.pdf"),
            "Export completed (1 page): out.pdf"
        );
        assert_eq!(
            format_export_completed(Language::EnUs, 2, "out.pdf"),
            "Export completed (2 pages): out.pdf"
        );
    }
}
