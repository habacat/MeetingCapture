use crate::config::types::{NormalizedRoi, PixelSize, RegionProposal, WindowIdentity};

pub const WS_EX_TRANSPARENT_FLAG: u32 = 0x0000_0020;
pub const WS_EX_TOOLWINDOW_FLAG: u32 = 0x0000_0080;
pub const WS_EX_LAYERED_FLAG: u32 = 0x0008_0000;
pub const MIN_CANDIDATE_WIDTH: i32 = 320;
pub const MIN_CANDIDATE_HEIGHT: i32 = 240;
pub const MIN_LOGICAL_CANDIDATE_WIDTH: i32 = 240;
pub const MIN_LOGICAL_CANDIDATE_HEIGHT: i32 = 180;

#[inline]
pub fn window_dimensions(win: &WindowIdentity) -> (i32, i32) {
    let width = win.rect[2].saturating_sub(win.rect[0]);
    let height = win.rect[3].saturating_sub(win.rect[1]);
    (width, height)
}

/// Normalizes physical window dimensions to 96-DPI logical pixels (DIPs) so HiDPI
/// monitors (125%–200%+) never let compact floating widgets/toasts bypass size exclusions.
#[inline]
pub fn logical_dimensions(win: &WindowIdentity) -> (i32, i32) {
    let (phys_w, phys_h) = window_dimensions(win);
    let dpi = win.dpi.max(96);
    if dpi == 96 {
        return (phys_w, phys_h);
    }
    let scale = 96.0_f32 / dpi as f32;
    (
        ((phys_w as f32) * scale).round() as i32,
        ((phys_h as f32) * scale).round() as i32,
    )
}

#[inline]
pub fn contains_ascii_ci(haystack: &str, needle: &str) -> bool {
    if needle.is_empty() {
        return true;
    }
    haystack.to_lowercase().contains(&needle.to_lowercase())
}

#[inline]
pub fn contains_any_ci(haystack: &str, needles: &[&str]) -> bool {
    if needles.is_empty() {
        return false;
    }
    let lower = haystack.to_lowercase();
    needles
        .iter()
        .any(|needle| lower.contains(&needle.to_lowercase()))
}

#[inline]
pub fn contains_word_ci(haystack: &str, word: &str) -> bool {
    if word.is_empty() {
        return false;
    }
    let lower_word = word.to_lowercase();
    let is_ascii_word = lower_word.is_ascii();
    haystack
        .to_lowercase()
        .split(|c: char| {
            if is_ascii_word {
                !c.is_ascii_alphanumeric()
            } else {
                !c.is_alphanumeric()
            }
        })
        .any(|tok| tok == lower_word)
}

#[inline]
pub fn matches_exe(win: &WindowIdentity, exe_names: &[&str]) -> bool {
    exe_names
        .iter()
        .any(|candidate| win.exe_name.eq_ignore_ascii_case(candidate))
}

/// Checks baseline window eligibility before adapter-specific ranking.
/// Returns `Ok((width, height))` if eligible, or `Err(negative_score)` if excluded.
pub fn check_base_eligibility(win: &WindowIdentity) -> Result<(i32, i32), i32> {
    if !win.is_visible || win.is_cloaked {
        return Err(-10_000);
    }
    if win.is_tool_window || (win.ex_style & WS_EX_TOOLWINDOW_FLAG) != 0 {
        return Err(-10_000);
    }
    // Exclude click-through transparent layered overlays (e.g. screen-sharing green borders).
    if (win.ex_style & WS_EX_LAYERED_FLAG) != 0 && (win.ex_style & WS_EX_TRANSPARENT_FLAG) != 0 {
        return Err(-10_000);
    }
    if win.exe_name.trim().is_empty()
        || win.exe_name.eq_ignore_ascii_case("meeting_capture.exe")
        || win.exe_name.eq_ignore_ascii_case("meeting-capture.exe")
        || win.exe_name.eq_ignore_ascii_case("meetingcapture.exe")
        || is_own_native_ui_window(win)
    {
        return Err(-10_000);
    }
    let (phys_w, phys_h) = window_dimensions(win);
    let (log_w, log_h) = logical_dimensions(win);
    if phys_w < MIN_CANDIDATE_WIDTH
        || phys_h < MIN_CANDIDATE_HEIGHT
        || log_w < MIN_LOGICAL_CANDIDATE_WIDTH
        || log_h < MIN_LOGICAL_CANDIDATE_HEIGHT
    {
        return Err(-5_000);
    }
    Ok((log_w, log_h))
}

fn is_own_native_ui_window(win: &WindowIdentity) -> bool {
    win.pid != 0
        && win.pid == std::process::id()
        && matches!(
            win.class_name.as_str(),
            "MeetingCaptureBridgeClass"
                | "MeetingCaptureUiHostClass"
                | "MeetingCaptureCrosshairClass"
                | "MeetingCaptureFloatingBarClass"
                | "MeetingCaptureRoiOverlayClass"
                | "MeetingCaptureHistoryGalleryClass"
                | "MeetingCapturePreviewPanelClass"
                | "MeetingCaptureSettingsDialogClass"
                | "MeetingCaptureWindowPickerClass"
        )
}

/// Computes common positive size bonus for eligible windows (>= 320x240).
pub fn size_score(width: i32, height: i32, is_minimized: bool) -> i32 {
    let mut score = 0;
    if width >= 640 && height >= 360 {
        score += 120;
    }
    if width >= 960 && height >= 540 {
        score += 100;
    }
    if width >= 1280 && height >= 720 {
        score += 80;
    }
    let area = (width as i64).saturating_mul(height as i64);
    let area_bonus = (area / 100_000).clamp(0, 100) as i32;
    score += area_bonus;

    if is_minimized {
        score -= 250;
    }
    score
}

pub fn has_wide_layout(win_size: PixelSize) -> bool {
    if win_size.width < 960 || win_size.height == 0 {
        return false;
    }
    let aspect = win_size.width as f32 / win_size.height as f32;
    aspect >= 1.45
}

pub fn make_roi_proposal(
    x: f32,
    y: f32,
    width: f32,
    height: f32,
    confidence: f32,
    has_right_sidebar_hint: bool,
) -> RegionProposal {
    RegionProposal {
        roi: NormalizedRoi::new_clamped(x, y, width, height),
        confidence: confidence.clamp(0.0, 1.0),
        has_right_sidebar_hint,
    }
}

pub fn is_valid_roi_size(win_size: PixelSize) -> bool {
    win_size.width >= MIN_CANDIDATE_WIDTH as u32 && win_size.height >= MIN_CANDIDATE_HEIGHT as u32
}

/// Returns `true` for standalone auxiliary pop-out panels (Chat, Settings, Participants, Invite)
/// that should be rejected during automatic conference discovery and auto-reconnect.
pub fn is_auxiliary_panel_title(title: &str) -> bool {
    let lower = title.trim().to_lowercase();
    if lower.is_empty() {
        return false;
    }
    // Check explicit auxiliary panel phrases FIRST (even if prefixed with a meeting brand name
    // like "腾讯会议 - 会议设置", "Zoom Meeting - Chat Window", or "Chat | Microsoft Teams").
    if contains_any_ci(
        &lower,
        &[
            "聊天窗口",
            "chat window",
            "成员列表",
            "participant list",
            "会议设置",
            "meeting settings",
            "zoom meeting chat",
            "chat | microsoft teams",
            "settings | microsoft teams",
            "activity | microsoft teams",
            "calendar | microsoft teams",
        ],
    ) {
        return true;
    }
    if lower.starts_with("participants (")
        || lower.starts_with("participants(")
        || lower.starts_with("成员 (")
        || lower.starts_with("成员(")
        || lower.starts_with("参会者 (")
        || lower.starts_with("参会者(")
    {
        return true;
    }
    if is_brand_and_auxiliary_panel_title(&lower) {
        return true;
    }
    if contains_any_ci(
        &lower,
        &[
            "腾讯会议",
            "tencent meeting",
            "wemeet",
            "voov",
            "钉钉会议",
            "飞书会议",
            "视频会议",
            "zoom meeting",
            "共享",
            "screen share",
            "sharing",
        ],
    ) {
        return false;
    }
    is_exact_auxiliary_segment(&lower)
}

fn is_exact_auxiliary_segment(seg: &str) -> bool {
    matches!(
        seg,
        "聊天"
            | "chat"
            | "设置"
            | "settings"
            | "偏好设置"
            | "preferences"
            | "成员"
            | "参会者"
            | "participants"
            | "邀请"
            | "invite"
            | "activity"
            | "calendar"
    )
}

fn is_exact_meeting_brand_segment(seg: &str) -> bool {
    matches!(
        seg,
        "腾讯会议"
            | "tencent meeting"
            | "wemeet"
            | "voov"
            | "voov meeting"
            | "zoom"
            | "zoom meeting"
            | "zoom workplace"
            | "飞书"
            | "飞书会议"
            | "feishu"
            | "lark"
            | "钉钉"
            | "钉钉会议"
            | "dingtalk"
            | "teams"
            | "microsoft teams"
    )
}

/// Detects brand-qualified auxiliary windows such as `"腾讯会议 - 设置"`, `"Zoom Settings"`,
/// `"Feishu Chat"`, or `"Settings | Microsoft Teams"` without rejecting real meeting titles
/// like `"Chat Architecture Review - 腾讯会议"`.
fn is_brand_and_auxiliary_panel_title(lower: &str) -> bool {
    // 1. Delimiter-separated segments (" - ", " | ", " — ", " – "): every segment must be either
    //    a known meeting brand or an exact auxiliary panel word, with at least one auxiliary word.
    let normalized = lower
        .replace(" | ", "\x1f")
        .replace(" - ", "\x1f")
        .replace(" — ", "\x1f")
        .replace(" – ", "\x1f");
    if normalized.contains('\x1f') {
        let mut saw_aux = false;
        let mut saw_brand = false;
        let mut all_known = true;
        for raw_seg in normalized.split('\x1f') {
            let seg = raw_seg.trim();
            if seg.is_empty() {
                continue;
            }
            if is_exact_auxiliary_segment(seg) {
                saw_aux = true;
            } else if is_exact_meeting_brand_segment(seg) {
                saw_brand = true;
            } else {
                all_known = false;
                break;
            }
        }
        if all_known && saw_aux && saw_brand {
            return true;
        }
    }

    // 2. Space-joined "<brand> <aux>" or "<aux> <brand>" (e.g. "Zoom Settings", "Feishu Chat").
    const BRAND_PREFIXES: &[&str] = &[
        "tencent meeting ",
        "microsoft teams ",
        "zoom workplace ",
        "zoom meeting ",
        "voov meeting ",
        "腾讯会议 ",
        "飞书会议 ",
        "钉钉会议 ",
        "dingtalk ",
        "wemeet ",
        "feishu ",
        "teams ",
        "zoom ",
        "lark ",
        "voov ",
        "飞书 ",
        "钉钉 ",
    ];
    for prefix in BRAND_PREFIXES {
        if let Some(rest) = lower.strip_prefix(prefix)
            && is_exact_auxiliary_segment(rest.trim())
        {
            return true;
        }
    }
    false
}
