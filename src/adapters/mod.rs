#![forbid(unsafe_code)]

mod common;
mod custom;
mod dingtalk;
mod feishu;
mod registry;
mod teams;
mod tencent;
mod zoom;

pub use custom::CustomProcessAdapter;
pub use dingtalk::DingTalkAdapter;
pub use feishu::FeishuAdapter;
pub use registry::AdapterRegistry;
pub use teams::TeamsAdapter;
pub use tencent::TencentMeetingAdapter;
pub use zoom::ZoomAdapter;

use crate::config::types::{AppKind, PixelSize, RegionProposal, WindowIdentity};

pub trait MeetingAppAdapter: Send + Sync {
    fn app_kind(&self) -> AppKind;
    fn exe_names(&self) -> &[&'static str];
    fn score_window(&self, win: &WindowIdentity) -> i32;
    fn suggest_content_roi(
        &self,
        win_size: PixelSize,
        app_state_hint: Option<&str>,
    ) -> Option<RegionProposal>;
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::config::types::{BindingMode, CustomProcessRule};

    fn make_win(
        hwnd: isize,
        exe_name: &str,
        class_name: &str,
        title: &str,
        rect: [i32; 4],
    ) -> WindowIdentity {
        WindowIdentity {
            hwnd,
            pid: 1000,
            process_start_time_100ns: 42,
            exe_path: format!(r"C:\Apps\{exe_name}"),
            exe_name: exe_name.to_string(),
            class_name: class_name.to_string(),
            title: title.to_string(),
            rect,
            dpi: 96,
            ex_style: 0,
            is_tool_window: false,
            is_cloaked: false,
            is_visible: true,
            is_minimized: false,
        }
    }

    #[test]
    fn excludes_invisible_cloaked_tool_tiny_and_empty_exe_windows() {
        let adapter = TencentMeetingAdapter;

        let mut hidden = make_win(
            1,
            "wemeetapp.exe",
            "TXGuiFoundation",
            "腾讯会议",
            [0, 0, 1280, 720],
        );
        hidden.is_visible = false;
        assert!(adapter.score_window(&hidden) < 0);

        let mut cloaked = make_win(
            2,
            "wemeetapp.exe",
            "TXGuiFoundation",
            "腾讯会议",
            [0, 0, 1280, 720],
        );
        cloaked.is_cloaked = true;
        assert!(adapter.score_window(&cloaked) < 0);

        let mut tool = make_win(
            3,
            "wemeetapp.exe",
            "TXGuiFoundation",
            "腾讯会议",
            [0, 0, 1280, 720],
        );
        tool.is_tool_window = true;
        assert!(adapter.score_window(&tool) < 0);

        let mut ex_tool = make_win(
            4,
            "wemeetapp.exe",
            "TXGuiFoundation",
            "腾讯会议",
            [0, 0, 1280, 720],
        );
        ex_tool.ex_style = 0x0000_0080;
        assert!(adapter.score_window(&ex_tool) < 0);

        let tiny = make_win(
            5,
            "wemeetapp.exe",
            "TXGuiFoundation",
            "腾讯会议",
            [0, 0, 300, 200],
        );
        assert!(adapter.score_window(&tiny) < 0);

        let empty_exe = make_win(6, "", "TXGuiFoundation", "腾讯会议", [0, 0, 1280, 720]);
        assert!(adapter.score_window(&empty_exe) < 0);
    }

    #[test]
    fn tencent_meeting_ranks_main_above_floating_and_chat() {
        let adapter = TencentMeetingAdapter;

        let main_win = make_win(
            10,
            "wemeetapp.exe",
            "TXGuiFoundation",
            "Q3 Architecture Review",
            [0, 0, 1920, 1080],
        );
        let share_win = make_win(
            11,
            "wemeetapp.exe",
            "TXGuiFoundation",
            "腾讯会议 - 屏幕共享",
            [0, 0, 1920, 1080],
        );
        let floating_widget = make_win(
            12,
            "wemeetapp.exe",
            "TXGuiFoundation",
            "悬浮窗",
            [100, 100, 480, 380],
        );
        let small_widget = make_win(
            13,
            "wemeetapp.exe",
            "TXGuiFoundation",
            "",
            [100, 100, 500, 380],
        );
        let chat_win = make_win(
            14,
            "wemeetapp.exe",
            "TXGuiFoundation",
            "聊天",
            [100, 100, 700, 700],
        );

        let main_score = adapter.score_window(&main_win);
        let share_score = adapter.score_window(&share_win);
        assert!(main_score > 0);
        assert!(share_score > main_score);
        assert!(adapter.score_window(&floating_widget) < 0);
        assert!(adapter.score_window(&small_widget) < 0);
        assert!(adapter.score_window(&chat_win) < 0);
    }

    #[test]
    fn tencent_roi_trims_bars_and_hints_right_sidebar_on_wide_windows() {
        let adapter = TencentMeetingAdapter;

        let wide = adapter
            .suggest_content_roi(
                PixelSize {
                    width: 1920,
                    height: 1080,
                },
                None,
            )
            .expect("wide ROI proposal");
        assert!((wide.roi.y - 0.05).abs() < 1e-4);
        assert!((wide.roi.height - 0.85).abs() < 1e-4);
        assert!(wide.has_right_sidebar_hint);
        assert!(wide.confidence > 0.5);

        let narrow = adapter
            .suggest_content_roi(
                PixelSize {
                    width: 800,
                    height: 600,
                },
                None,
            )
            .expect("narrow ROI proposal");
        assert!(!narrow.has_right_sidebar_hint);

        assert!(
            adapter
                .suggest_content_roi(
                    PixelSize {
                        width: 200,
                        height: 150
                    },
                    None
                )
                .is_none()
        );
    }

    #[test]
    fn zoom_prefers_content_view_and_conf_multi_tab_classes() {
        let adapter = ZoomAdapter;

        let content = make_win(
            20,
            "Zoom.exe",
            "ZPContentViewWndClass",
            "Zoom Meeting",
            [0, 0, 1280, 720],
        );
        let multi_tab = make_win(
            21,
            "Zoom.exe",
            "ConfMultiTabFrame",
            "Zoom Meeting",
            [0, 0, 1280, 720],
        );
        let generic = make_win(
            22,
            "Zoom.exe",
            "ZPPTMainFrmWndClassEx",
            "Zoom",
            [0, 0, 1280, 720],
        );
        let float_bar = make_win(
            23,
            "Zoom.exe",
            "ZPFloatToolbarClass",
            "Zoom",
            [0, 0, 700, 400],
        );

        assert!(adapter.score_window(&content) > adapter.score_window(&multi_tab));
        assert!(adapter.score_window(&multi_tab) > adapter.score_window(&generic));
        assert!(adapter.score_window(&float_bar) < 0);
    }

    #[test]
    fn dingtalk_feishu_and_teams_adapters_match_and_score() {
        let registry = AdapterRegistry::new();

        let ding = make_win(
            30,
            "DingTalk.exe",
            "StandardFrame_DingTalk",
            "钉钉会议",
            [0, 0, 1280, 720],
        );
        let feishu = make_win(
            31,
            "Feishu.exe",
            "Chrome_WidgetWin_1",
            "飞书会议",
            [0, 0, 1280, 720],
        );
        let lark = make_win(
            32,
            "Lark.exe",
            "Chrome_WidgetWin_1",
            "Lark Meeting",
            [0, 0, 1280, 720],
        );
        let teams = make_win(
            33,
            "ms-teams.exe",
            "TeamsWebView",
            "Microsoft Teams Meeting",
            [0, 0, 1280, 720],
        );

        assert_eq!(
            registry.score_all(&ding, BindingMode::Auto, &[]).0,
            AppKind::DingTalk
        );
        assert!(registry.score_all(&ding, BindingMode::Auto, &[]).1 > 0);
        assert_eq!(
            registry.score_all(&feishu, BindingMode::Auto, &[]).0,
            AppKind::Feishu
        );
        assert_eq!(
            registry.score_all(&lark, BindingMode::Auto, &[]).0,
            AppKind::Feishu
        );
        assert_eq!(
            registry.score_all(&teams, BindingMode::Auto, &[]).0,
            AppKind::Teams
        );

        assert!(
            registry
                .suggest_roi(
                    &AppKind::Teams,
                    PixelSize {
                        width: 1280,
                        height: 720
                    },
                    None
                )
                .is_some()
        );
    }

    #[test]
    fn custom_process_rule_filters_and_scores() {
        let rules = vec![
            CustomProcessRule {
                name: "Browser Meet".to_string(),
                exe_name: "chrome.exe".to_string(),
                class_name_contains: Some("Chrome_WidgetWin".to_string()),
                title_contains: Some("Meet".to_string()),
                enabled: true,
            },
            CustomProcessRule {
                name: "Disabled App".to_string(),
                exe_name: "notepad.exe".to_string(),
                class_name_contains: None,
                title_contains: None,
                enabled: false,
            },
        ];

        let registry = AdapterRegistry::new();

        let meet = make_win(
            40,
            "chrome.exe",
            "Chrome_WidgetWin_1",
            "Google Meet - Weekly Sync",
            [0, 0, 1440, 900],
        );
        let other_tab = make_win(
            41,
            "chrome.exe",
            "Chrome_WidgetWin_1",
            "GitHub Dashboard",
            [0, 0, 1440, 900],
        );
        let disabled = make_win(42, "notepad.exe", "Notepad", "notes.txt", [0, 0, 1000, 800]);

        let (kind, score) = registry.score_all(&meet, BindingMode::CustomProcessRule, &rules);
        assert_eq!(kind, AppKind::Custom("Browser Meet".to_string()));
        assert!(score > 0);

        let (_, other_score) =
            registry.score_all(&other_tab, BindingMode::CustomProcessRule, &rules);
        assert!(other_score < 0);

        let (_, disabled_score) =
            registry.score_all(&disabled, BindingMode::CustomProcessRule, &rules);
        assert!(disabled_score < 0);

        // ManualWindow mode still allows picking eligible generic windows.
        let (manual_kind, manual_score) =
            registry.score_all(&other_tab, BindingMode::ManualWindow, &rules);
        assert_eq!(manual_kind, AppKind::Unknown);
        assert!(manual_score > 0);
    }

    #[test]
    fn regression_self_exclusion_clickthrough_overlays_voov_winui_teams_and_title_false_positives()
    {
        let registry = AdapterRegistry::new();

        // 1. meeting_capture.exe itself is always excluded
        let self_win = make_win(
            90,
            "meeting_capture.exe",
            "Window",
            "MeetingCapture",
            [0, 0, 1280, 720],
        );
        assert!(
            registry
                .score_all(&self_win, BindingMode::ManualWindow, &[])
                .1
                < 0
        );

        // 2. Click-through WS_EX_LAYERED (0x80000) | WS_EX_TRANSPARENT (0x20) green share border is excluded
        let mut share_border = make_win(
            91,
            "wemeetapp.exe",
            "TXGuiFoundation",
            "腾讯会议 - 正在共享屏幕",
            [0, 0, 1920, 1080],
        );
        share_border.ex_style = 0x0008_0020;
        assert!(registry.score_all(&share_border, BindingMode::Auto, &[]).1 < 0);

        // 3. International VooV Meeting (voovmeeting.exe) and Win11 Teams (WinUIDesktopWin32WindowClass)
        let voov = make_win(
            92,
            "voovmeeting.exe",
            "TXGuiFoundation",
            "VooV Meeting - Architecture Sync",
            [0, 0, 1600, 900],
        );
        assert_eq!(
            registry.score_all(&voov, BindingMode::Auto, &[]).0,
            AppKind::TencentMeeting
        );
        assert!(registry.score_all(&voov, BindingMode::Auto, &[]).1 >= 200);

        let teams_winui = make_win(
            93,
            "ms-teams.exe",
            "WinUIDesktopWin32WindowClass",
            "System Administration & Gemini Roadmap | Microsoft Teams",
            [0, 0, 1600, 900],
        );
        assert_eq!(
            registry.score_all(&teams_winui, BindingMode::Auto, &[]).0,
            AppKind::Teams
        );
        assert!(
            registry.score_all(&teams_winui, BindingMode::Auto, &[]).1 >= 200,
            "Full-size meeting titles with 'Administration' or 'Gemini' must never hit mini/widget blacklist"
        );

        let feishu_full = make_win(
            94,
            "Feishu.exe",
            "Chrome_WidgetWin_1",
            "Push Notification Service & Floating Rate Review - 飞书视频会议",
            [0, 0, 1600, 900],
        );
        assert!(registry.score_all(&feishu_full, BindingMode::Auto, &[]).1 >= 200);

        // 4. ManualWindow keeps a known meeting app's non-conference main window selectable (score > 0)
        let ding_im = make_win(
            95,
            "DingTalk.exe",
            "StandardFrame_DingTalk",
            "聊天",
            [0, 0, 1100, 760],
        );
        assert!(registry.score_all(&ding_im, BindingMode::Auto, &[]).1 < 0);
        assert!(
            registry
                .score_all(&ding_im, BindingMode::ManualWindow, &[])
                .1
                > 0
        );
    }

    #[test]
    fn regression_hidpi_floating_widget_aux_panels_zoom_cn_and_quoted_custom_exe() {
        let registry = AdapterRegistry::new();

        // 1. HiDPI 200% (dpi=192): physical 760x480 == logical 380x240 floating video widget
        //    must still be excluded by meeting adapters.
        let mut hidpi_float = make_win(
            101,
            "wemeetapp.exe",
            "TXGuiFoundation",
            "",
            [100, 100, 860, 580],
        );
        hidpi_float.dpi = 192;
        assert!(
            TencentMeetingAdapter.score_window(&hidpi_float) < 0,
            "200% HiDPI floating widget must be excluded using logical dimensions"
        );

        // 2. Brand-prefixed auxiliary panels must be excluded in Auto mode.
        let tencent_settings = make_win(
            102,
            "wemeetapp.exe",
            "TXGuiFoundation",
            "腾讯会议 - 设置",
            [0, 0, 960, 680],
        );
        let zoom_settings = make_win(
            103,
            "Zoom.exe",
            "ZPPTMainFrmWndClassEx",
            "Zoom Settings",
            [0, 0, 960, 680],
        );
        let feishu_chat = make_win(
            104,
            "Feishu.exe",
            "Chrome_WidgetWin_1",
            "Feishu Chat",
            [0, 0, 960, 680],
        );
        assert!(
            registry
                .score_all(&tencent_settings, BindingMode::Auto, &[])
                .1
                < 0
        );
        assert!(registry.score_all(&zoom_settings, BindingMode::Auto, &[]).1 < 0);
        assert!(registry.score_all(&feishu_chat, BindingMode::Auto, &[]).1 < 0);
        let tencent_real_meeting = make_win(
            108,
            "wemeetapp.exe",
            "TXGuiFoundation",
            "Chat Architecture Review - 腾讯会议",
            [0, 0, 1600, 900],
        );
        assert!(
            registry
                .score_all(&tencent_real_meeting, BindingMode::Auto, &[])
                .1
                > 0
        );

        // 3. ZoomAdapter excludes ZPFloatVideoWndClass and scores Chinese Webinar/Meeting titles.
        let zoom_float_video = make_win(
            105,
            "Zoom.exe",
            "ZPFloatVideoWndClass",
            "Zoom",
            [0, 0, 1280, 720],
        );
        let zoom_cn_webinar = make_win(
            106,
            "Zoom.exe",
            "ZPContentViewWndClass",
            "产品架构研讨会",
            [0, 0, 1600, 900],
        );
        assert!(ZoomAdapter.score_window(&zoom_float_video) < 0);
        assert!(ZoomAdapter.score_window(&zoom_cn_webinar) >= 350);

        // 4. CustomProcessAdapter strips surrounding quotes & paths on exe_name rules.
        let custom_rules = vec![CustomProcessRule {
            name: "Demo Player".to_string(),
            exe_name: "\"C:\\Apps\\DemoPlayer.exe\"".to_string(),
            class_name_contains: None,
            title_contains: None,
            enabled: true,
        }];
        let demo_win = make_win(
            107,
            "DemoPlayer.exe",
            "CustomMainWnd",
            "Q4 Demo",
            [0, 0, 1280, 720],
        );
        let (kind, score) =
            registry.score_all(&demo_win, BindingMode::CustomProcessRule, &custom_rules);
        assert_eq!(kind, AppKind::Custom("Demo Player".to_string()));
        assert!(score > 0);
    }
}
