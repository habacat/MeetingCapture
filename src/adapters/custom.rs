use super::MeetingAppAdapter;
use super::common::{check_base_eligibility, contains_ascii_ci, size_score};
use crate::config::types::{AppKind, CustomProcessRule, PixelSize, RegionProposal, WindowIdentity};

#[derive(Debug, Default, Clone)]
pub struct CustomProcessAdapter {
    rules: Vec<CustomProcessRule>,
}

impl CustomProcessAdapter {
    pub fn new(rules: Vec<CustomProcessRule>) -> Self {
        Self { rules }
    }

    pub fn from_rules(rules: &[CustomProcessRule]) -> Self {
        Self {
            rules: rules.to_vec(),
        }
    }

    pub fn rules(&self) -> &[CustomProcessRule] {
        &self.rules
    }

    fn normalize_rule_exe(exe: &str) -> &str {
        let trimmed = exe.trim().trim_matches('"').trim();
        trimmed
            .rsplit(['\\', '/'])
            .next()
            .unwrap_or(trimmed)
            .trim()
            .trim_matches('"')
            .trim()
    }

    pub fn rule_matches(win: &WindowIdentity, rule: &CustomProcessRule) -> bool {
        if !rule.enabled {
            return false;
        }
        let target_exe = Self::normalize_rule_exe(&rule.exe_name);
        if target_exe.is_empty() || !win.exe_name.eq_ignore_ascii_case(target_exe) {
            return false;
        }
        if let Some(ref class_filter) = rule.class_name_contains {
            let trimmed = class_filter.trim();
            if !trimmed.is_empty() && !contains_ascii_ci(&win.class_name, trimmed) {
                return false;
            }
        }
        if let Some(ref title_filter) = rule.title_contains {
            let trimmed = title_filter.trim();
            if !trimmed.is_empty() && !contains_ascii_ci(&win.title, trimmed) {
                return false;
            }
        }
        true
    }

    pub fn matching_rule(&self, win: &WindowIdentity) -> Option<&CustomProcessRule> {
        self.rules.iter().find(|rule| Self::rule_matches(win, rule))
    }

    fn rule_label(rule: &CustomProcessRule, win: &WindowIdentity) -> String {
        let name = rule.name.trim();
        if !name.is_empty() {
            name.to_string()
        } else {
            let exe = Self::normalize_rule_exe(&rule.exe_name);
            if !exe.is_empty() {
                exe.to_ascii_lowercase()
            } else {
                win.exe_name.clone()
            }
        }
    }

    pub fn best_matching_rule_kind(&self, win: &WindowIdentity) -> Option<AppKind> {
        let mut best: Option<(AppKind, i32)> = None;
        for rule in &self.rules {
            if !Self::rule_matches(win, rule) {
                continue;
            }
            let mut specificity = 1;
            if rule
                .class_name_contains
                .as_ref()
                .is_some_and(|s| !s.trim().is_empty())
            {
                specificity += 1;
            }
            if rule
                .title_contains
                .as_ref()
                .is_some_and(|s| !s.trim().is_empty())
            {
                specificity += 1;
            }
            let kind = AppKind::Custom(Self::rule_label(rule, win));
            match &best {
                Some((_, best_spec)) if *best_spec >= specificity => {}
                _ => best = Some((kind, specificity)),
            }
        }
        best.map(|(k, _)| k)
    }

    pub fn score_window_with_kind(&self, win: &WindowIdentity) -> (AppKind, i32) {
        let (width, height) = match check_base_eligibility(win) {
            Ok(dims) => dims,
            Err(neg) => {
                let kind = self
                    .best_matching_rule_kind(win)
                    .unwrap_or(AppKind::Unknown);
                return (kind, neg);
            }
        };

        let mut best: Option<(AppKind, i32)> = None;
        for rule in &self.rules {
            if !Self::rule_matches(win, rule) {
                continue;
            }
            let mut score = 300;
            if rule
                .class_name_contains
                .as_ref()
                .is_some_and(|s| !s.trim().is_empty())
            {
                score += 60;
            }
            if rule
                .title_contains
                .as_ref()
                .is_some_and(|s| !s.trim().is_empty())
            {
                score += 60;
            }
            score += size_score(width, height, win.is_minimized);

            let kind = AppKind::Custom(Self::rule_label(rule, win));
            match &best {
                Some((_, best_score)) if *best_score >= score => {}
                _ => best = Some((kind, score)),
            }
        }

        best.unwrap_or((AppKind::Unknown, -1_000))
    }
}

impl MeetingAppAdapter for CustomProcessAdapter {
    fn app_kind(&self) -> AppKind {
        let label = self
            .rules
            .iter()
            .find(|r| r.enabled && !r.name.trim().is_empty())
            .map(|r| r.name.trim().to_string())
            .unwrap_or_else(|| "custom".to_string());
        AppKind::Custom(label)
    }

    fn exe_names(&self) -> &[&'static str] {
        &[]
    }

    fn score_window(&self, win: &WindowIdentity) -> i32 {
        self.score_window_with_kind(win).1
    }

    fn suggest_content_roi(
        &self,
        _win_size: PixelSize,
        _app_state_hint: Option<&str>,
    ) -> Option<RegionProposal> {
        // Match `AdapterRegistry::suggest_roi` so Tier-2 automatic bar/letterbox detection stays enabled.
        None
    }
}
