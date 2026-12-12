mod enumerator;
mod events;
mod tracker;

pub use enumerator::{Win32WindowEnumerator, WindowEnumerator, get_window_display_affinity};
pub use events::{WinEventWatcher, WindowLifecycleEvent};
pub use tracker::{AutoMatchResult, CandidateWindow, ReconnectBackoff, WindowTracker};

#[cfg(test)]
mod tests {
    use super::*;
    use crate::config::types::{AppKind, BindingMode, CustomProcessRule, Result, WindowIdentity};
    use std::time::Duration;

    struct MockWindowEnumerator {
        windows: Vec<WindowIdentity>,
        foreground: Option<isize>,
    }

    impl WindowEnumerator for MockWindowEnumerator {
        fn enumerate_windows(&self) -> Result<Vec<WindowIdentity>> {
            Ok(self.windows.clone())
        }

        fn query_window(&self, hwnd: isize) -> Result<Option<WindowIdentity>> {
            Ok(self.windows.iter().find(|w| w.hwnd == hwnd).cloned())
        }

        fn foreground_hwnd(&self) -> Option<isize> {
            self.foreground
        }
    }

    fn make_win(
        hwnd: isize,
        pid: u32,
        start_time: u64,
        exe_name: &str,
        class_name: &str,
        title: &str,
        rect: [i32; 4],
    ) -> WindowIdentity {
        WindowIdentity {
            hwnd,
            pid,
            process_start_time_100ns: start_time,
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
    fn discover_targets_selects_unique_tencent_main_over_widget_and_chat() {
        let mut floating_tool = make_win(
            102,
            2000,
            100,
            "wemeetapp.exe",
            "TXGuiFoundation",
            "悬浮窗",
            [20, 20, 420, 320],
        );
        floating_tool.is_tool_window = true;

        let mock = MockWindowEnumerator {
            windows: vec![
                make_win(
                    101,
                    2000,
                    100,
                    "wemeetapp.exe",
                    "TXGuiFoundation",
                    "腾讯会议",
                    [0, 0, 1920, 1080],
                ),
                floating_tool,
                make_win(
                    103,
                    2000,
                    100,
                    "wemeetapp.exe",
                    "TXGuiFoundation",
                    "聊天",
                    [50, 50, 500, 700],
                ),
                make_win(
                    104,
                    3000,
                    200,
                    "chrome.exe",
                    "Chrome_WidgetWin_1",
                    "Browser",
                    [0, 0, 1920, 1080],
                ),
            ],
            foreground: Some(101),
        };

        let tracker = WindowTracker::new();
        let candidates = mock.enumerate_windows().unwrap();
        let result = tracker.discover_targets(BindingMode::Auto, &[], &candidates);

        match result {
            AutoMatchResult::Unique(win) => {
                assert_eq!(win.hwnd, 101);
                assert_eq!(mock.foreground_hwnd(), Some(101));
                assert_eq!(mock.query_window(101).unwrap().unwrap().hwnd, 101);
            }
            other => panic!("expected Unique(101), got {other:?}"),
        }
    }

    #[test]
    fn discover_targets_reports_ambiguous_and_not_found() {
        let tracker = WindowTracker::new();

        let multi = vec![
            make_win(
                201,
                1000,
                10,
                "wemeetapp.exe",
                "TXGuiFoundation",
                "腾讯会议",
                [0, 0, 1280, 720],
            ),
            make_win(
                202,
                1001,
                11,
                "Zoom.exe",
                "ZPContentViewWndClass",
                "Zoom Meeting",
                [0, 0, 1280, 720],
            ),
        ];

        match tracker.discover_targets(BindingMode::Auto, &[], &multi) {
            AutoMatchResult::Ambiguous(list) => {
                assert_eq!(list.len(), 2);
            }
            other => panic!("expected Ambiguous, got {other:?}"),
        }

        let none_matching = vec![make_win(
            301,
            4000,
            20,
            "notepad.exe",
            "Notepad",
            "Untitled",
            [0, 0, 1000, 800],
        )];
        assert_eq!(
            tracker.discover_targets(BindingMode::Auto, &[], &none_matching),
            AutoMatchResult::NotFound
        );
    }

    #[test]
    fn discover_targets_supports_custom_process_rule() {
        let rules = vec![CustomProcessRule {
            name: "Custom Meet".to_string(),
            exe_name: "obs64.exe".to_string(),
            class_name_contains: Some("Qt".to_string()),
            title_contains: Some("Projector".to_string()),
            enabled: true,
        }];
        let candidates = vec![
            make_win(
                401,
                5000,
                50,
                "obs64.exe",
                "Qt650QWindowIcon",
                "Windowed Projector (Preview)",
                [0, 0, 1280, 720],
            ),
            make_win(
                402,
                5000,
                50,
                "obs64.exe",
                "Qt650QWindowIcon",
                "OBS Main",
                [0, 0, 1280, 720],
            ),
        ];

        let tracker = WindowTracker::new();
        let listed =
            tracker.list_scored_candidates(BindingMode::CustomProcessRule, &rules, &candidates);
        assert_eq!(listed.len(), 1);
        assert_eq!(
            listed[0].app_kind,
            AppKind::Custom("Custom Meet".to_string())
        );

        match tracker.discover_targets(BindingMode::CustomProcessRule, &rules, &candidates) {
            AutoMatchResult::Unique(win) => assert_eq!(win.hwnd, 401),
            other => panic!("expected Unique(401), got {other:?}"),
        }
    }

    #[test]
    fn find_reconnect_target_prioritizes_same_pid_then_same_exe_path() {
        let tracker = WindowTracker::new();
        let prev = make_win(
            500,
            7000,
            999,
            "wemeetapp.exe",
            "TXGuiFoundation",
            "腾讯会议",
            [0, 0, 1280, 720],
        );

        let same_pid_new_hwnd = make_win(
            501,
            7000,
            999,
            "wemeetapp.exe",
            "TXGuiFoundation",
            "腾讯会议 - 共享",
            [0, 0, 1920, 1080],
        );
        let new_pid_same_exe = make_win(
            502,
            7001,
            1005,
            "wemeetapp.exe",
            "TXGuiFoundation",
            "腾讯会议 - 共享",
            [0, 0, 1920, 1080],
        );
        let other_app = make_win(
            503,
            8000,
            1006,
            "Zoom.exe",
            "ZPContentViewWndClass",
            "Zoom Meeting",
            [0, 0, 1920, 1080],
        );

        // Same PID + start_time wins over new PID even if both have same score.
        let found_same_pid = tracker
            .find_reconnect_target(
                &prev,
                &[
                    prev.clone(),
                    new_pid_same_exe.clone(),
                    same_pid_new_hwnd.clone(),
                ],
                &[],
            )
            .expect("should find same-pid target");
        assert_eq!(found_same_pid.hwnd, 501);

        // When same PID is gone, falls back to same exe_path (new PID).
        let found_new_pid = tracker
            .find_reconnect_target(
                &prev,
                &[prev.clone(), other_app.clone(), new_pid_same_exe.clone()],
                &[],
            )
            .expect("should find new-pid same-exe target");
        assert_eq!(found_new_pid.hwnd, 502);

        // Only dead hwnd or unrelated app -> None.
        assert!(
            tracker
                .find_reconnect_target(&prev, &[prev.clone(), other_app], &[])
                .is_none()
        );
    }

    #[test]
    fn reconnect_backoff_is_bounded_by_attempts_and_total_duration() {
        let mut backoff = ReconnectBackoff::new();
        assert_eq!(backoff.next_delay(), Some(Duration::from_millis(500)));
        assert_eq!(backoff.next_delay(), Some(Duration::from_secs(1)));
        assert_eq!(backoff.next_delay(), Some(Duration::from_secs(2)));
        assert_eq!(backoff.next_delay(), Some(Duration::from_secs(2)));

        let mut total = Duration::from_millis(500)
            + Duration::from_secs(1)
            + Duration::from_secs(2)
            + Duration::from_secs(2);
        while let Some(d) = backoff.next_delay() {
            total += d;
        }
        assert!(backoff.attempts() <= 20);
        assert!(total <= Duration::from_secs(30));
        assert_eq!(backoff.elapsed(), total);
        assert!(backoff.is_exhausted());

        backoff.reset();
        assert!(!backoff.is_exhausted());
        assert_eq!(backoff.attempts(), 0);
        assert_eq!(backoff.next_delay(), Some(Duration::from_millis(500)));
    }

    #[test]
    fn win32_window_enumerator_smoke_test() {
        let enumerator = Win32WindowEnumerator::new();
        let windows = enumerator
            .enumerate_windows()
            .expect("EnumWindows should succeed on Windows");

        if let Some(fg) = enumerator.foreground_hwnd() {
            let queried = enumerator.query_window(fg).unwrap();
            assert!(queried.is_some());
            assert!(!windows.is_empty());
            let _affinity = get_window_display_affinity(fg);
        }
        assert!(enumerator.query_window(0).unwrap().is_none());
        assert!(get_window_display_affinity(0).is_none());
    }

    #[test]
    fn win_event_watcher_registers_and_drops_cleanly() {
        let (tx, _rx) = crossbeam_channel::bounded(16);
        let invalid = WinEventWatcher::start(0, 0, tx.clone());
        assert!(invalid.is_err());

        // Register for a non-existent/current-skipped PID and drop immediately.
        let pid = std::process::id();
        let watcher = WinEventWatcher::start(pid, 1, tx).expect("SetWinEventHook should succeed");
        assert_eq!(watcher.target_pid(), pid);
        assert_eq!(watcher.target_hwnd(), 1);
        drop(watcher);
    }

    #[test]
    fn regression_reconnect_excludes_preexisting_siblings_and_non_conference_chat_windows() {
        let tracker = WindowTracker::new();
        let prev_conf = make_win(
            600,
            9000,
            777,
            "Feishu.exe",
            "Chrome_WidgetWin_1",
            "飞书视频会议",
            [0, 0, 1600, 900],
        );
        let preexisting_im_main = make_win(
            601,
            9000,
            777,
            "Feishu.exe",
            "Chrome_WidgetWin_1",
            "Feishu Workspace",
            [50, 50, 1280, 800],
        );
        let chat_popup = make_win(
            602,
            9000,
            777,
            "Feishu.exe",
            "Chrome_WidgetWin_1",
            "聊天",
            [100, 100, 700, 700],
        );
        let recreated_conf = make_win(
            603,
            9000,
            777,
            "Feishu.exe",
            "Chrome_WidgetWin_1",
            "飞书会议 - 屏幕共享",
            [0, 0, 1920, 1080],
        );

        // Before the conference window recreates, neither the pre-existing IM window (601)
        // nor the chat window (602) may be hijacked!
        assert!(
            tracker
                .find_reconnect_target_excluding(
                    &prev_conf,
                    &[
                        prev_conf.clone(),
                        preexisting_im_main.clone(),
                        chat_popup.clone()
                    ],
                    &[],
                    &[601],
                )
                .is_none()
        );

        // Once the new conference window (603) appears, reconnect binds cleanly to 603!
        let reconnected = tracker
            .find_reconnect_target_excluding(
                &prev_conf,
                &[
                    prev_conf.clone(),
                    preexisting_im_main,
                    chat_popup,
                    recreated_conf,
                ],
                &[],
                &[601],
            )
            .expect("should reconnect to newly created conference window 603");
        assert_eq!(reconnected.hwnd, 603);
    }
}
