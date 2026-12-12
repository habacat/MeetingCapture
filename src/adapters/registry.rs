use super::MeetingAppAdapter;
use super::common::{check_base_eligibility, matches_exe};
use super::custom::CustomProcessAdapter;
use super::dingtalk::DingTalkAdapter;
use super::feishu::FeishuAdapter;
use super::teams::TeamsAdapter;
use super::tencent::TencentMeetingAdapter;
use super::zoom::ZoomAdapter;
use crate::config::types::{
    AppKind, BindingMode, CustomProcessRule, PixelSize, RegionProposal, WindowIdentity,
};

pub struct AdapterRegistry {
    tencent: TencentMeetingAdapter,
    dingtalk: DingTalkAdapter,
    feishu: FeishuAdapter,
    teams: TeamsAdapter,
    zoom: ZoomAdapter,
}

impl Default for AdapterRegistry {
    fn default() -> Self {
        Self::new()
    }
}

impl AdapterRegistry {
    pub fn new() -> Self {
        Self {
            tencent: TencentMeetingAdapter,
            dingtalk: DingTalkAdapter,
            feishu: FeishuAdapter,
            teams: TeamsAdapter,
            zoom: ZoomAdapter,
        }
    }

    fn builtin_adapters(&self) -> [&dyn MeetingAppAdapter; 5] {
        [
            &self.tencent,
            &self.dingtalk,
            &self.feishu,
            &self.teams,
            &self.zoom,
        ]
    }

    pub fn match_app_kind(
        &self,
        win: &WindowIdentity,
        custom_rules: &[CustomProcessRule],
    ) -> AppKind {
        // Built-in meeting apps always retain their canonical `AppKind` (preserving built-in
        // ROI layout hints and auxiliary-window exclusions consistently across all modes).
        for adapter in self.builtin_adapters() {
            if matches_exe(win, adapter.exe_names()) {
                return adapter.app_kind();
            }
        }

        let custom = CustomProcessAdapter::from_rules(custom_rules);
        if let Some(kind) = custom.best_matching_rule_kind(win) {
            return kind;
        }

        AppKind::Unknown
    }

    pub fn score_all(
        &self,
        win: &WindowIdentity,
        mode: BindingMode,
        custom_rules: &[CustomProcessRule],
    ) -> (AppKind, i32) {
        let custom = CustomProcessAdapter::from_rules(custom_rules);

        match mode {
            BindingMode::CustomProcessRule => custom.score_window_with_kind(win),
            BindingMode::Auto => {
                // If `win` belongs to a built-in meeting executable, let its dedicated adapter
                // govern both positive ranking AND auxiliary/floating-widget exclusions.
                for adapter in self.builtin_adapters() {
                    if matches_exe(win, adapter.exe_names()) {
                        let s = adapter.score_window(win);
                        return (adapter.app_kind(), s);
                    }
                }

                let (custom_kind, custom_score) = custom.score_window_with_kind(win);
                if custom_score >= 0 {
                    (custom_kind, custom_score)
                } else {
                    (self.match_app_kind(win, custom_rules), custom_score)
                }
            }
            BindingMode::ManualWindow => {
                let (width, height) = match check_base_eligibility(win) {
                    Ok(dims) => dims,
                    Err(neg) => return (self.match_app_kind(win, custom_rules), neg),
                };

                let fallback_manual_score = || -> i32 {
                    let area = (width as i64).saturating_mul(height as i64);
                    let area_bonus = (area / 100_000).clamp(0, 100) as i32;
                    let mut s = 100 + area_bonus;
                    if win.is_minimized {
                        s -= 90;
                    }
                    s.max(10)
                };

                for adapter in self.builtin_adapters() {
                    if matches_exe(win, adapter.exe_names()) {
                        let s = adapter.score_window(win);
                        // In ManualWindow mode, keep any eligible (>=320x240, visible, non-tool)
                        // window selectable even if auto-discovery considered it a smaller pop-out,
                        // ranking main conference windows higher and smaller pop-outs at the bottom.
                        let manual_s = if s >= 0 {
                            s
                        } else if win.is_minimized {
                            5
                        } else {
                            20
                        };
                        return (adapter.app_kind(), manual_s);
                    }
                }

                if custom.matching_rule(win).is_some() {
                    let (kind, s) = custom.score_window_with_kind(win);
                    return (kind, s.max(10));
                }

                (AppKind::Unknown, fallback_manual_score())
            }
        }
    }

    pub fn suggest_roi(
        &self,
        app_kind: &AppKind,
        win_size: PixelSize,
        hint: Option<&str>,
    ) -> Option<RegionProposal> {
        match app_kind {
            AppKind::TencentMeeting => self.tencent.suggest_content_roi(win_size, hint),
            AppKind::DingTalk => self.dingtalk.suggest_content_roi(win_size, hint),
            AppKind::Feishu => self.feishu.suggest_content_roi(win_size, hint),
            AppKind::Teams => self.teams.suggest_content_roi(win_size, hint),
            AppKind::Zoom => self.zoom.suggest_content_roi(win_size, hint),
            AppKind::Custom(_) | AppKind::Unknown => None,
        }
    }
}
