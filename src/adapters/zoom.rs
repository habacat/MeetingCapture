use super::MeetingAppAdapter;
use super::common::{
    check_base_eligibility, contains_any_ci, has_wide_layout, is_auxiliary_panel_title,
    is_valid_roi_size, make_roi_proposal, matches_exe, size_score,
};
use crate::config::types::{AppKind, PixelSize, RegionProposal, WindowIdentity};

#[derive(Debug, Default, Clone, Copy)]
pub struct ZoomAdapter;

impl ZoomAdapter {
    const EXE_NAMES: &'static [&'static str] = &["zoom.exe"];
}

impl MeetingAppAdapter for ZoomAdapter {
    fn app_kind(&self) -> AppKind {
        AppKind::Zoom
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

        if contains_any_ci(
            &win.class_name,
            &[
                "ZPFloatToolbarClass",
                "ZPShareToolbarWndClass",
                "ZPFloatingPanelClass",
                "ZPFloatVideoWndClass",
                "ZPFloatingVideoWndClass",
                "ZPShareFrameWndClass",
                "ZPFTEWndClass",
                "ZPToolBarParentWndClass",
            ],
        ) {
            return -500;
        }

        if width < 500 || height < 320 {
            return -400;
        }
        if (width < 800 || height < 540)
            && contains_any_ci(
                &win.title,
                &[
                    "悬浮",
                    "迷你",
                    "floating",
                    "mini window",
                    "widget",
                    "toolbar",
                    "toast",
                ],
            )
        {
            return -500;
        }
        if is_auxiliary_panel_title(&win.title) {
            return -350;
        }

        let mut score = 200;

        if win.class_name.eq_ignore_ascii_case("ZPContentViewWndClass") {
            score += 240;
        } else if win.class_name.eq_ignore_ascii_case("ConfMultiTabFrame") {
            score += 200;
        } else if contains_any_ci(&win.class_name, &["ZP", "Zoom"]) {
            score += 60;
        }

        score += size_score(width, height, win.is_minimized);

        if contains_any_ci(
            &win.title,
            &[
                "zoom meeting",
                "screen share",
                "sharing",
                "共享",
                "share",
                "会议",
                "研讨会",
                "webinar",
            ],
        ) {
            score += 80;
        } else if contains_any_ci(&win.title, &["zoom"]) {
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
        Some(make_roi_proposal(0.0, 0.05, 1.0, 0.86, 0.82, wide))
    }
}
