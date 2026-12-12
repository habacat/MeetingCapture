use super::MeetingAppAdapter;
use super::common::{
    check_base_eligibility, contains_any_ci, has_wide_layout, is_auxiliary_panel_title,
    is_valid_roi_size, make_roi_proposal, matches_exe, size_score,
};
use crate::config::types::{AppKind, PixelSize, RegionProposal, WindowIdentity};

#[derive(Debug, Default, Clone, Copy)]
pub struct TencentMeetingAdapter;

impl TencentMeetingAdapter {
    const EXE_NAMES: &'static [&'static str] = &["wemeetapp.exe", "voovmeeting.exe"];

    fn is_floating_or_widget_title(title: &str, width: i32, height: i32) -> bool {
        let trimmed = title.trim();
        if matches!(
            trimmed.to_lowercase().as_str(),
            "悬浮窗" | "迷你窗口" | "floating window" | "mini window"
        ) {
            return true;
        }
        // Only apply generic widget keyword exclusions to compact/non-conference-sized windows
        // so full-size meetings titled e.g. "Floating Point Review" or "Widget Architecture" are not rejected.
        (width < 800 || height < 540)
            && contains_any_ci(
                trimmed,
                &[
                    "悬浮",
                    "floating",
                    "widget",
                    "迷你",
                    "mini window",
                    "toolbar",
                    "控制条",
                    "toast",
                ],
            )
    }
}

impl MeetingAppAdapter for TencentMeetingAdapter {
    fn app_kind(&self) -> AppKind {
        AppKind::TencentMeeting
    }

    fn exe_names(&self) -> &[&'static str] {
        Self::EXE_NAMES
    }

    fn score_window(&self, win: &WindowIdentity) -> i32 {
        let (width, height) = match check_base_eligibility(win) {
            Ok(dims) => dims,
            Err(neg) => return neg,
        };

        if !matches_exe(win, Self::EXE_NAMES) {
            return -1_000;
        }

        // Exclude small floating widgets / compact toolbars even without WS_EX_TOOLWINDOW.
        if width < 520 || height < 340 {
            return -400;
        }
        if Self::is_floating_or_widget_title(&win.title, width, height) {
            return -500;
        }
        if is_auxiliary_panel_title(&win.title) {
            return -350;
        }

        let mut score = 200;

        if win.class_name.eq_ignore_ascii_case("TXGuiFoundation") {
            score += 180;
        } else if contains_any_ci(&win.class_name, &["Qt", "Chrome_WidgetWin"]) {
            score += 40;
        }

        score += size_score(width, height, win.is_minimized);

        if contains_any_ci(&win.title, &["共享", "屏幕共享", "screen share", "sharing"]) {
            score += 120;
        } else if contains_any_ci(
            &win.title,
            &["腾讯会议", "tencent meeting", "wemeet", "meeting", "会议"],
        ) {
            score += 60;
        }

        score
    }

    fn suggest_content_roi(
        &self,
        win_size: PixelSize,
        app_state_hint: Option<&str>,
    ) -> Option<RegionProposal> {
        if !is_valid_roi_size(win_size) {
            return None;
        }

        let wide = has_wide_layout(win_size);
        let hint = app_state_hint.unwrap_or("").to_ascii_lowercase();
        if hint.contains("no_chrome") {
            return Some(make_roi_proposal(0.0, 0.0, 1.0, 1.0, 0.90, wide));
        }

        // Trim ~5% top title/meeting info bar and ~10% bottom control toolbar.
        Some(make_roi_proposal(0.0, 0.05, 1.0, 0.85, 0.85, wide))
    }
}
