use crate::adapters::AdapterRegistry;
use crate::config::types::{AppKind, BindingMode, CustomProcessRule, WindowIdentity};
use std::time::Duration;

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum AutoMatchResult {
    Unique(WindowIdentity),
    Ambiguous(Vec<WindowIdentity>),
    NotFound,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct CandidateWindow {
    pub window: WindowIdentity,
    pub app_kind: AppKind,
    pub score: i32,
}

#[derive(Default)]
pub struct WindowTracker {
    registry: AdapterRegistry,
}

impl WindowTracker {
    pub fn new() -> Self {
        Self {
            registry: AdapterRegistry::new(),
        }
    }

    pub fn registry(&self) -> &AdapterRegistry {
        &self.registry
    }

    #[inline]
    fn window_area(win: &WindowIdentity) -> i64 {
        let w = (win.rect[2].saturating_sub(win.rect[0])).max(0) as i64;
        let h = (win.rect[3].saturating_sub(win.rect[1])).max(0) as i64;
        w.saturating_mul(h)
    }

    pub fn list_scored_candidates(
        &self,
        mode: BindingMode,
        custom_rules: &[CustomProcessRule],
        candidates: &[WindowIdentity],
    ) -> Vec<CandidateWindow> {
        let mut scored: Vec<CandidateWindow> = candidates
            .iter()
            .filter_map(|win| {
                let (app_kind, score) = self.registry.score_all(win, mode, custom_rules);
                if score >= 0 {
                    Some(CandidateWindow {
                        window: win.clone(),
                        app_kind,
                        score,
                    })
                } else {
                    None
                }
            })
            .collect();

        scored.sort_by(|a, b| {
            b.score
                .cmp(&a.score)
                .then_with(|| Self::window_area(&b.window).cmp(&Self::window_area(&a.window)))
                .then_with(|| a.window.hwnd.cmp(&b.window.hwnd))
        });

        scored
    }

    pub fn list_candidate_windows(
        &self,
        mode: BindingMode,
        custom_rules: &[CustomProcessRule],
        candidates: &[WindowIdentity],
    ) -> Vec<WindowIdentity> {
        self.list_scored_candidates(mode, custom_rules, candidates)
            .into_iter()
            .map(|c| c.window)
            .collect()
    }

    pub fn discover_targets(
        &self,
        mode: BindingMode,
        custom_rules: &[CustomProcessRule],
        candidates: &[WindowIdentity],
    ) -> AutoMatchResult {
        let scored = self.list_scored_candidates(mode, custom_rules, candidates);
        if scored.is_empty() {
            return AutoMatchResult::NotFound;
        }
        if scored.len() == 1 {
            return AutoMatchResult::Unique(scored.into_iter().next().unwrap().window);
        }

        if mode == BindingMode::ManualWindow {
            return AutoMatchResult::Ambiguous(scored.into_iter().map(|c| c.window).collect());
        }

        let top_score = scored[0].score;
        let top_kind = &scored[0].app_kind;
        let competitive: Vec<WindowIdentity> = scored
            .iter()
            .filter(|c| c.score >= 200 && ((top_score - c.score) <= 220 || &c.app_kind != top_kind))
            .map(|c| c.window.clone())
            .collect();

        if competitive.len() > 1 {
            return AutoMatchResult::Ambiguous(competitive);
        }
        if competitive.is_empty() || top_score < 320 {
            // Candidates in low/borderline score ranges (e.g. minimized windows straddling 200):
            // treat close ties or cross-app candidates as Ambiguous rather than guessing.
            let low_ties: Vec<WindowIdentity> = scored
                .iter()
                .filter(|c| (top_score - c.score) <= 120 || &c.app_kind != top_kind)
                .map(|c| c.window.clone())
                .collect();
            if low_ties.len() > 1 {
                return AutoMatchResult::Ambiguous(low_ties);
            }
        }
        AutoMatchResult::Unique(scored.into_iter().next().unwrap().window)
    }

    pub fn find_reconnect_target(
        &self,
        prev: &WindowIdentity,
        candidates: &[WindowIdentity],
        custom_rules: &[CustomProcessRule],
    ) -> Option<WindowIdentity> {
        self.find_reconnect_target_excluding(prev, candidates, custom_rules, &[])
    }

    /// Finds a replacement window for `prev` when its HWND closes, prioritizing the exact same
    /// process `(pid, process_start_time_100ns)` over a newly relaunched instance of the same
    /// executable, while excluding `excluded_hwnds` (e.g. pre-existing IM lobby/chat sibling
    /// windows that were already open before capture started) and rejecting auxiliary/chat
    /// windows of known meeting apps.
    pub fn find_reconnect_target_excluding(
        &self,
        prev: &WindowIdentity,
        candidates: &[WindowIdentity],
        custom_rules: &[CustomProcessRule],
        excluded_hwnds: &[isize],
    ) -> Option<WindowIdentity> {
        let same_exe_path = |c: &WindowIdentity| -> bool {
            if !prev.exe_path.is_empty() && !c.exe_path.is_empty() {
                c.exe_path.eq_ignore_ascii_case(&prev.exe_path)
            } else if !prev.exe_name.is_empty() && !c.exe_name.is_empty() {
                c.exe_name.eq_ignore_ascii_case(&prev.exe_name)
            } else {
                false
            }
        };

        let prev_kind = self.registry.match_app_kind(prev, custom_rules);
        // Normalize transient visibility flags (minimized/cloaked/hidden right before destruction)
        // so the conference anti-hijack guard is never bypassed into ManualWindow mode.
        let mut prev_norm = prev.clone();
        prev_norm.is_visible = true;
        prev_norm.is_cloaked = false;
        prev_norm.is_minimized = false;
        let prev_auto_score = self
            .registry
            .score_all(&prev_norm, BindingMode::Auto, custom_rules)
            .1;
        // If the original target was a recognized meeting conference window (`prev_auto_score >= 0`),
        // require the reconnect candidate to ALSO pass conference-level scoring (`BindingMode::Auto`)
        // so closing a meeting never silently hijacks an auxiliary chat/settings/widget window.
        let score_mode = if !matches!(prev_kind, AppKind::Unknown) && prev_auto_score >= 0 {
            BindingMode::Auto
        } else {
            BindingMode::ManualWindow
        };

        let mut tier1: Vec<(i32, i64, &WindowIdentity)> = Vec::new();
        let mut tier2: Vec<(i32, i64, &WindowIdentity)> = Vec::new();

        for cand in candidates {
            if cand.hwnd == prev.hwnd || excluded_hwnds.contains(&cand.hwnd) {
                continue;
            }
            if !same_exe_path(cand) {
                continue;
            }
            let (_, mut score) = self.registry.score_all(cand, score_mode, custom_rules);
            if score < 0 {
                continue;
            }
            if !prev.class_name.is_empty() && cand.class_name.eq_ignore_ascii_case(&prev.class_name)
            {
                score += 40;
            }
            if !prev.title.is_empty() && cand.title == prev.title {
                score += 60;
            }

            let area = Self::window_area(cand);
            let same_process_instance = cand.pid == prev.pid
                && (prev.process_start_time_100ns == 0
                    || cand.process_start_time_100ns == prev.process_start_time_100ns);

            if same_process_instance {
                tier1.push((score, area, cand));
            } else {
                tier2.push((score, area, cand));
            }
        }

        let pick_best = |mut list: Vec<(i32, i64, &WindowIdentity)>| -> Option<WindowIdentity> {
            if list.is_empty() {
                return None;
            }
            list.sort_by(|a, b| {
                b.0.cmp(&a.0)
                    .then_with(|| b.1.cmp(&a.1))
                    .then_with(|| a.2.hwnd.cmp(&b.2.hwnd))
            });
            Some(list[0].2.clone())
        };

        pick_best(tier1).or_else(|| pick_best(tier2))
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ReconnectBackoff {
    attempt: u32,
    max_attempts: u32,
    max_total_duration: Duration,
    elapsed_total: Duration,
    base_delay: Duration,
    max_step_delay: Duration,
}

impl Default for ReconnectBackoff {
    fn default() -> Self {
        Self::new()
    }
}

impl ReconnectBackoff {
    pub const DEFAULT_MAX_ATTEMPTS: u32 = 20;
    pub const DEFAULT_MAX_TOTAL_SECS: u64 = 30;
    pub const DEFAULT_BASE_DELAY_MS: u64 = 500;
    pub const DEFAULT_MAX_STEP_SECS: u64 = 2;

    pub fn new() -> Self {
        Self {
            attempt: 0,
            max_attempts: Self::DEFAULT_MAX_ATTEMPTS,
            max_total_duration: Duration::from_secs(Self::DEFAULT_MAX_TOTAL_SECS),
            elapsed_total: Duration::ZERO,
            base_delay: Duration::from_millis(Self::DEFAULT_BASE_DELAY_MS),
            max_step_delay: Duration::from_secs(Self::DEFAULT_MAX_STEP_SECS),
        }
    }

    pub fn with_limits(
        max_attempts: u32,
        max_total_duration: Duration,
        base_delay: Duration,
        max_step_delay: Duration,
    ) -> Self {
        Self {
            attempt: 0,
            max_attempts,
            max_total_duration,
            elapsed_total: Duration::ZERO,
            base_delay,
            max_step_delay,
        }
    }

    pub fn reset(&mut self) {
        self.attempt = 0;
        self.elapsed_total = Duration::ZERO;
    }

    pub fn attempts(&self) -> u32 {
        self.attempt
    }

    pub fn elapsed(&self) -> Duration {
        self.elapsed_total
    }

    pub fn is_exhausted(&self) -> bool {
        self.attempt >= self.max_attempts || self.elapsed_total >= self.max_total_duration
    }

    pub fn next_delay(&mut self) -> Option<Duration> {
        if self.is_exhausted() {
            return None;
        }
        let remaining = self.max_total_duration.saturating_sub(self.elapsed_total);
        if remaining.is_zero() {
            return None;
        }

        let shift = self.attempt.min(10);
        let factor = 1u32.checked_shl(shift).unwrap_or(u32::MAX);
        let raw_step = self
            .base_delay
            .saturating_mul(factor)
            .min(self.max_step_delay);
        let delay = raw_step.min(remaining);

        self.attempt += 1;
        self.elapsed_total = self.elapsed_total.saturating_add(delay);
        Some(delay)
    }
}
