use super::MeetingAppAdapter;
use super::common::{
    check_base_eligibility, contains_any_ci, has_wide_layout, is_auxiliary_panel_title,
    is_valid_roi_size, make_roi_proposal, matches_exe, size_score,
};
use crate::config::types::{AppKind, PixelSize, RegionProposal, WindowIdentity};

#[derive(Debug, Default, Clone, Copy)]
pub struct DingTalkAdapter;

impl DingTalkAdapter {
    const EXE_NAMES: &'static [&'static str] = &["dingtalk.exe"];
}

impl MeetingAppAdapter for DingTalkAdapter {
    fn app_kind(&self) -> AppKind {
        AppKind::DingTalk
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
            && contains_any_ci(&win.title, &["悬浮", "floating", "widget", "toast"])
        {
            return -500;
        }
        if is_auxiliary_panel_title(&win.title) {
            return -350;
        }

        let mut score = 200;

        if contains_any_ci(&win.class_name, &["StandardFrame"]) {
            score += 120;
        } else if win.class_name.eq_ignore_ascii_case("Chrome_WidgetWin_1") {
            score += 100;
        }

        score += size_score(width, height, win.is_minimized);

        if contains_any_ci(
            &win.title,
            &["钉钉会议", "视频会议", "共享", "meeting", "sharing", "会议"],
        ) {
            score += 100;
        } else if contains_any_ci(&win.title, &["dingtalk", "钉钉"]) {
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
        Some(make_roi_proposal(0.0, 0.06, 1.0, 0.84, 0.80, wide))
    }
}
