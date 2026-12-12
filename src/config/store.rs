use super::hotkey::parse_hotkey;
use crate::config::types::{AppConfig, NormalizedRoi, Result, VisionThresholds};
use crate::storage::{read_to_string_with_retry, write_bytes_atomic};
use std::collections::{HashMap, HashSet};
use std::path::{Path, PathBuf};

const CONFIG_FILE_NAME: &str = "config.toml";
const DATA_DIR_ENV: &str = "MEETING_CAPTURE_DATA_DIR";

fn clean_env_path(raw: &str) -> &str {
    raw.trim().trim_matches('"').trim()
}

fn normalize_exe_basename(raw: &str) -> String {
    let stripped = clean_env_path(raw);
    stripped
        .rsplit(['\\', '/'])
        .next()
        .unwrap_or("")
        .trim()
        .trim_matches('"')
        .trim()
        .to_ascii_lowercase()
}

pub fn resolve_data_dir() -> PathBuf {
    resolve_data_dir_with(|key| std::env::var(key).ok())
}

pub(crate) fn resolve_data_dir_with<F>(lookup: F) -> PathBuf
where
    F: Fn(&str) -> Option<String>,
{
    if let Some(override_dir) = lookup(DATA_DIR_ENV) {
        let trimmed = clean_env_path(&override_dir);
        if !trimmed.is_empty() {
            return PathBuf::from(trimmed);
        }
    }

    if let Some(local_app_data) = lookup("LOCALAPPDATA") {
        let trimmed = clean_env_path(&local_app_data);
        if !trimmed.is_empty() {
            return PathBuf::from(trimmed).join("MeetingCapture");
        }
    }

    if let Some(app_data) = lookup("APPDATA") {
        let trimmed = clean_env_path(&app_data);
        if !trimmed.is_empty() {
            return PathBuf::from(trimmed).join("MeetingCapture");
        }
    }

    if let Some(user_profile) = lookup("USERPROFILE") {
        let trimmed = clean_env_path(&user_profile);
        if !trimmed.is_empty() {
            return PathBuf::from(trimmed)
                .join("AppData")
                .join("Local")
                .join("MeetingCapture");
        }
    }

    std::env::temp_dir().join("MeetingCaptureData")
}

fn clamp_f32(val: f32, min: f32, max: f32, default: f32) -> f32 {
    if val.is_finite() {
        val.clamp(min, max)
    } else {
        default
    }
}

impl VisionThresholds {
    pub fn validate_in_place(&mut self) {
        let def = Self::default();
        self.global_mad_threshold = clamp_f32(
            self.global_mad_threshold,
            0.5,
            64.0,
            def.global_mad_threshold,
        );
        self.changed_area_threshold = clamp_f32(
            self.changed_area_threshold,
            0.001,
            0.9,
            def.changed_area_threshold,
        );
        self.pixel_diff_eps = self.pixel_diff_eps.clamp(1, 100);
        self.phash_hamming_threshold = self.phash_hamming_threshold.clamp(0, 32);
        self.ssim_threshold = clamp_f32(self.ssim_threshold, 0.5, 0.9999, def.ssim_threshold);
        self.grid_block_mad_threshold = clamp_f32(
            self.grid_block_mad_threshold,
            0.5,
            64.0,
            def.grid_block_mad_threshold,
        );
        self.grid_changed_blocks_threshold = self.grid_changed_blocks_threshold.clamp(1, 144);
        self.high_res_detail_threshold = clamp_f32(
            self.high_res_detail_threshold,
            0.5,
            64.0,
            def.high_res_detail_threshold,
        );
        self.roi_stability_frames = self.roi_stability_frames.clamp(1, 30);
        self.dynamic_video_duration_ms = self.dynamic_video_duration_ms.clamp(500, 30_000);
        self.black_luma_threshold = clamp_f32(
            self.black_luma_threshold,
            0.5,
            64.0,
            def.black_luma_threshold,
        );
        self.black_stddev_threshold = clamp_f32(
            self.black_stddev_threshold,
            0.1,
            32.0,
            def.black_stddev_threshold,
        );
        self.cursor_ignore_radius_px = self.cursor_ignore_radius_px.clamp(0, 64);
    }
}

impl AppConfig {
    pub fn default_data_dir() -> PathBuf {
        resolve_data_dir()
    }

    pub fn with_root_dir(dir: &Path) -> Result<Self> {
        Self::load_from_dir(dir)
    }

    pub fn validate_in_place(&mut self) {
        if self.schema_version == 0 {
            self.schema_version = 1;
        }
        self.floating_bar.transparency = self
            .floating_bar
            .transparency
            .min(crate::FloatingBarSettings::MAX_TRANSPARENCY);
        self.analysis_hz = clamp_f32(self.analysis_hz, 1.0, 10.0, 4.0);
        self.stability_wait_ms = self.stability_wait_ms.clamp(300, 3000);
        self.max_candidate_frames = self.max_candidate_frames.clamp(1, 8);
        self.max_candidate_cache_bytes = self
            .max_candidate_cache_bytes
            .clamp(4 * 1024 * 1024, 256 * 1024 * 1024);
        self.thumbnail_cache_bytes = self
            .thumbnail_cache_bytes
            .clamp(4 * 1024 * 1024, 512 * 1024 * 1024);

        let trimmed_hotkey = self.hotkey.trim();
        if trimmed_hotkey.is_empty() || parse_hotkey(trimmed_hotkey).is_none() {
            self.hotkey = "Ctrl+Shift+S".to_string();
        } else {
            self.hotkey = trimmed_hotkey.to_string();
        }

        let mut seen = HashSet::new();
        let mut normalized_confirmed = Vec::with_capacity(self.confirmed_apps.len());
        for exe in &self.confirmed_apps {
            let lower = normalize_exe_basename(exe);
            if !lower.is_empty() && seen.insert(lower.clone()) {
                normalized_confirmed.push(lower);
            }
        }
        self.confirmed_apps = normalized_confirmed;

        for rule in &mut self.custom_process_rules {
            rule.exe_name = normalize_exe_basename(&rule.exe_name);
            rule.name = rule.name.trim().to_string();
            rule.class_name_contains = rule
                .class_name_contains
                .take()
                .map(|s| s.trim().to_string())
                .filter(|s| !s.is_empty());
            rule.title_contains = rule
                .title_contains
                .take()
                .map(|s| s.trim().to_string())
                .filter(|s| !s.is_empty());
            if rule.exe_name.is_empty() {
                rule.enabled = false;
            }
        }

        // Sort raw keys before normalizing so case/path-variant duplicates resolve deterministically.
        let mut memory_entries: Vec<(&String, &NormalizedRoi)> =
            self.region_memories.iter().collect();
        memory_entries.sort_by_key(|(a, _)| *a);
        let mut cleaned_memories = HashMap::with_capacity(self.region_memories.len());
        for (k, roi) in memory_entries {
            let lower = normalize_exe_basename(k);
            if !lower.is_empty() {
                cleaned_memories.insert(
                    lower,
                    NormalizedRoi::new_clamped(roi.x, roi.y, roi.width, roi.height),
                );
            }
        }
        self.region_memories = cleaned_memories;

        self.vision_thresholds.validate_in_place();
    }

    pub fn validated(mut self) -> Self {
        self.validate_in_place();
        self
    }

    pub fn load_default() -> Result<Self> {
        let dir = resolve_data_dir();
        Self::load_from_dir(&dir)
    }

    pub fn save_default(&self) -> Result<()> {
        let dir = resolve_data_dir();
        self.save_to_dir(&dir)
    }

    pub fn load_from_dir(dir: &Path) -> Result<Self> {
        let path = dir.join(CONFIG_FILE_NAME);
        let raw = match read_to_string_with_retry(&path) {
            Ok(text) => text,
            Err(err) if err.kind() == std::io::ErrorKind::NotFound => {
                let mut cfg = Self::default();
                cfg.validate_in_place();
                return Ok(cfg);
            }
            Err(err) => return Err(err.into()),
        };

        // Tolerate UTF-8 BOM written by Windows editors or PowerShell `Set-Content -Encoding UTF8`.
        let content = raw.strip_prefix('\u{FEFF}').unwrap_or(&raw);
        let mut cfg: Self = toml::from_str(content)?;
        cfg.validate_in_place();
        Ok(cfg)
    }

    pub fn save_to_dir(&self, dir: &Path) -> Result<()> {
        std::fs::create_dir_all(dir)?;

        let mut validated = self.clone();
        validated.validate_in_place();

        let toml_text = toml::to_string_pretty(&validated)?;
        let target_path = dir.join(CONFIG_FILE_NAME);
        write_bytes_atomic(&target_path, toml_text.as_bytes())?;
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::config::types::{
        BindingMode, CaptureMode, CustomProcessRule, GpuBackend, PixelRect,
    };

    fn unique_temp_dir(label: &str) -> PathBuf {
        let nanos = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .map(|d| d.as_nanos())
            .unwrap_or(0);
        let dir = std::env::temp_dir().join(format!(
            "mc_cfg_test_{}_{}_{}",
            label,
            std::process::id(),
            nanos
        ));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        dir
    }

    #[test]
    fn config_toml_roundtrip_and_atomic_save() {
        let dir = unique_temp_dir("roundtrip");
        let mut cfg = AppConfig {
            analysis_hz: 6.5,
            stability_wait_ms: 1200,
            capture_mode: CaptureMode::HighSensitivity,
            binding_mode: BindingMode::CustomProcessRule,
            first_bind_confirmed: true,
            confirmed_apps: vec!["WeMeetApp.exe".into(), "wemeetapp.exe".into()],
            gpu_backend: GpuBackend::Direct3D12,
            ..Default::default()
        };
        cfg.region_memories.insert(
            "WeMeetApp.exe".into(),
            NormalizedRoi::new_clamped(0.05, 0.1, 0.8, 0.75),
        );
        cfg.custom_process_rules.push(CustomProcessRule {
            name: "Webinar".into(),
            exe_name: "WebinarPlayer.exe".into(),
            class_name_contains: Some("Frame".into()),
            title_contains: None,
            enabled: true,
        });

        cfg.save_to_dir(&dir).unwrap();
        assert!(dir.join("config.toml").exists());
        assert!(!dir.join("config.toml.tmp").exists());

        let loaded = AppConfig::load_from_dir(&dir).unwrap();
        assert_eq!(loaded.analysis_hz, 6.5);
        assert_eq!(loaded.stability_wait_ms, 1200);
        assert_eq!(loaded.capture_mode, CaptureMode::HighSensitivity);
        assert_eq!(loaded.binding_mode, BindingMode::CustomProcessRule);
        assert!(loaded.first_bind_confirmed);
        assert_eq!(loaded.confirmed_apps, vec!["wemeetapp.exe".to_string()]);
        assert!(loaded.region_memories.contains_key("wemeetapp.exe"));
        assert_eq!(loaded.custom_process_rules[0].exe_name, "webinarplayer.exe");
        assert_eq!(loaded.gpu_backend, GpuBackend::Direct3D12);

        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn config_clamps_out_of_range_values() {
        let dir = unique_temp_dir("clamp");
        let bad_toml = r#"
schema_version = 0
analysis_hz = 99.0
stability_wait_ms = 10
max_candidate_frames = 50
max_candidate_cache_bytes = 128
thumbnail_cache_bytes = 256
hotkey = "   "

[vision_thresholds]
global_mad_threshold = -10.0
changed_area_threshold = 5.0
ssim_threshold = 1.5
grid_changed_blocks_threshold = 999
roi_stability_frames = 0
"#;
        std::fs::write(dir.join("config.toml"), bad_toml).unwrap();

        let loaded = AppConfig::load_from_dir(&dir).unwrap();
        assert_eq!(loaded.schema_version, 1);
        assert_eq!(loaded.analysis_hz, 10.0);
        assert_eq!(loaded.stability_wait_ms, 300);
        assert_eq!(loaded.max_candidate_frames, 8);
        assert_eq!(loaded.max_candidate_cache_bytes, 4 * 1024 * 1024);
        assert_eq!(loaded.thumbnail_cache_bytes, 4 * 1024 * 1024);
        assert_eq!(loaded.hotkey, "Ctrl+Shift+S");
        assert_eq!(loaded.vision_thresholds.global_mad_threshold, 0.5);
        assert_eq!(loaded.vision_thresholds.changed_area_threshold, 0.9);
        assert!((loaded.vision_thresholds.ssim_threshold - 0.9999).abs() < 1e-6);
        assert_eq!(loaded.vision_thresholds.grid_changed_blocks_threshold, 144);
        assert_eq!(loaded.vision_thresholds.roi_stability_frames, 1);
        assert_eq!(loaded.gpu_backend, GpuBackend::Auto);

        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn normalized_roi_invariants_and_pixel_conversion() {
        let full = NormalizedRoi::full();
        assert!(full.is_valid());
        assert_eq!(
            full.to_pixel_rect(1920, 1080),
            PixelRect {
                x: 0,
                y: 0,
                width: 1920,
                height: 1080
            }
        );

        let clamped = NormalizedRoi::new_clamped(f32::NAN, -0.5, 2.0, 0.0);
        assert!(clamped.is_valid());
        assert!(clamped.x >= 0.0 && clamped.y >= 0.0);
        assert!(clamped.width > 0.0 && clamped.height > 0.0);
        assert!(clamped.x + clamped.width <= 1.0 + 1e-6);
        assert!(clamped.y + clamped.height <= 1.0 + 1e-6);

        // Tiny ROI must clamp to >= 2x2 pixels and stay inside frame
        let tiny = NormalizedRoi::new_clamped(0.999, 0.999, 0.0005, 0.0005);
        let px = tiny.to_pixel_rect(100, 100);
        assert!(px.width >= 2 && px.height >= 2);
        assert!(px.x + px.width <= 100);
        assert!(px.y + px.height <= 100);

        let back = NormalizedRoi::from_pixel_rect(
            PixelRect {
                x: 192,
                y: 54,
                width: 1536,
                height: 972,
            },
            1920,
            1080,
        )
        .unwrap();
        assert!(back.is_valid());
        let roundtrip = back.to_pixel_rect(1920, 1080);
        assert_eq!(roundtrip.x, 192);
        assert_eq!(roundtrip.y, 54);
        assert_eq!(roundtrip.width, 1536);
        assert_eq!(roundtrip.height, 972);

        assert!(
            NormalizedRoi::from_pixel_rect(
                PixelRect {
                    x: 0,
                    y: 0,
                    width: 0,
                    height: 10
                },
                100,
                100
            )
            .is_none()
        );
    }

    #[test]
    fn env_var_overrides_default_data_dir() {
        let dir = unique_temp_dir("env_override");
        let dir_str = dir.to_string_lossy().to_string();

        let overridden = resolve_data_dir_with(|k| match k {
            DATA_DIR_ENV => Some(dir_str.clone()),
            "LOCALAPPDATA" => Some("C:\\Users\\Other\\AppData\\Local".to_string()),
            _ => None,
        });
        assert_eq!(overridden, dir);

        let fallback_local = resolve_data_dir_with(|k| match k {
            DATA_DIR_ENV => Some("   ".to_string()),
            "LOCALAPPDATA" => Some("C:\\Users\\Tester\\AppData\\Local".to_string()),
            _ => None,
        });
        assert_eq!(
            fallback_local,
            PathBuf::from("C:\\Users\\Tester\\AppData\\Local").join("MeetingCapture")
        );

        let loaded = AppConfig::with_root_dir(&dir).unwrap();
        assert_eq!(loaded.schema_version, 1);
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn config_loads_with_utf8_bom_and_strips_quotes_deterministically() {
        let dir = unique_temp_dir("bom_quotes");
        let bom_toml = "\u{FEFF}schema_version = 1\nconfirmed_apps = ['\"WeMeetApp.exe\"', ' wemeetapp.exe ']\n\n[[custom_process_rules]]\nname = \"Demo\"\nexe_name = '\"C:\\\\Apps\\\\Demo.exe\"'\nenabled = true\n\n[region_memories.\"WeMeetApp.exe\"]\nx = 0.05\ny = 0.05\nwidth = 0.9\nheight = 0.9\n\n[region_memories.\"wemeetapp.exe\"]\nx = 0.1\ny = 0.1\nwidth = 0.8\nheight = 0.8\n";
        std::fs::write(dir.join("config.toml"), bom_toml.as_bytes()).unwrap();

        let loaded = AppConfig::load_from_dir(&dir).unwrap();
        assert_eq!(loaded.confirmed_apps, vec!["wemeetapp.exe".to_string()]);
        assert_eq!(loaded.custom_process_rules.len(), 1);
        assert_eq!(loaded.custom_process_rules[0].exe_name, "demo.exe");
        // Deterministic case-insensitive normalization retains a single lowercase key
        assert_eq!(loaded.region_memories.len(), 1);
        assert!(loaded.region_memories.contains_key("wemeetapp.exe"));

        let _ = std::fs::remove_dir_all(&dir);
    }
}

#[test]
fn floating_bar_settings_support_legacy_files_and_clamp_opacity() {
    let legacy: AppConfig = toml::from_str("auto_hide_bar_in_background = true").unwrap();
    assert!(legacy.floating_bar.enabled && legacy.auto_hide_bar_in_background);
    assert!(!legacy.floating_bar.compact);
    assert!(legacy.floating_bar.visible_in_screen_share);
    let cfg: AppConfig = toml::from_str("[floating_bar]\nenabled = false\ncompact = true\ntransparency = 99\nbackground = [19, 79, 255]").unwrap();
    let cfg = cfg.validated();
    assert!(!cfg.floating_bar.enabled && cfg.floating_bar.compact);
    assert!(cfg.floating_bar.visible_in_screen_share);
    assert_eq!(cfg.floating_bar.transparency, 75);
    assert_eq!(cfg.floating_bar.alpha(), 64);
    assert_eq!(cfg.floating_bar.background, [19, 79, 255]);
    assert_eq!(
        toml::from_str::<AppConfig>(&toml::to_string(&cfg).unwrap()).unwrap(),
        cfg
    );
}
