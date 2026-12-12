use super::MeetingAppAdapter;
use super::common::{
    check_base_eligibility, contains_any_ci, contains_word_ci, has_wide_layout,
    is_auxiliary_panel_title, is_valid_roi_size, make_roi_proposal, matches_exe, size_score,
};
use crate::config::types::{AppKind, PixelSize, RegionProposal, WindowIdentity};

#[derive(Debug, Default, Clone, Copy)]
pub struct TeamsAdapter;

impl TeamsAdapter {
    const EXE_NAMES: &'static [&'static str] = &["ms-teams.exe", "teams.exe"];
}

impl MeetingAppAdapter for TeamsAdapter {
    fn app_kind(&self) -> AppKind {
        AppKind::Teams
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

        if width < 500 || height < 320 {
            return -400;
        }
        if (width < 800 || height < 540)
            && (contains_word_ci(&win.title, "mini")
                || contains_any_ci(
                    &win.title,
                    &["compact view", "floating", "notification", "toast"],
                ))
        {
            return -500;
        }
        if is_auxiliary_panel_title(&win.title) {
            return -350;
        }

        let mut score = 200;

        if contains_any_ci(
            &win.class_name,
            &[
                "TeamsWebView",
                "Chrome_WidgetWin",
                "WinUIDesktopWin32WindowClass",
            ],
        ) {
            score += 110;
        }

        score += size_score(width, height, win.is_minimized);

        if contains_any_ci(
            &win.title,
            &["meeting", "sharing", "screen share", "共享", "会议"],
        ) || contains_word_ci(&win.title, "call")
        {
            score += 80;
        } else if contains_any_ci(&win.title, &["microsoft teams", "teams"]) {
            score += 40;
        }

        score
    }

    fn suggest_content_roi(
        &self,
        win_size: PixelSize,
        _app_state_hint: Option<&str>,
    ) -> Option<RegionProposal> {
        if !is_valid_roi_size(win_size) {
            return None;
        }
        let wide = has_wide_layout(win_size);
        Some(make_roi_proposal(0.0, 0.07, 1.0, 0.85, 0.78, wide))
    }
}
