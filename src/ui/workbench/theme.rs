use super::*;

pub(super) struct Palette {
    pub(super) dark: bool,
    pub(super) canvas: Color32,
    pub(super) rail: Color32,
    pub(super) surface: Color32,
    pub(super) surface_alt: Color32,
    pub(super) mat: Color32,
    pub(super) divider: Color32,
    pub(super) ink: Color32,
    pub(super) secondary: Color32,
    pub(super) muted: Color32,
    pub(super) accent: Color32,
    pub(super) accent_btn: Color32,
    pub(super) accent_soft: Color32,
    pub(super) live: Color32,
    pub(super) live_soft: Color32,
    pub(super) amber: Color32,
    pub(super) danger: Color32,
    pub(super) danger_soft: Color32,
}

impl Palette {
    pub(super) fn from_dark_mode(dark: bool) -> Self {
        if dark {
            Self {
                dark: true,
                canvas: Color32::from_rgb(21, 27, 38),
                rail: Color32::from_rgb(16, 22, 32),
                surface: Color32::from_rgb(29, 38, 53),
                surface_alt: Color32::from_rgb(38, 50, 70),
                mat: Color32::from_rgb(16, 23, 35),
                divider: Color32::from_rgb(52, 65, 85),
                ink: Color32::from_rgb(240, 245, 255),
                secondary: Color32::from_rgb(193, 204, 224),
                muted: Color32::from_rgb(150, 167, 192),
                accent: Color32::from_rgb(139, 182, 255),
                accent_btn: Color32::from_rgb(41, 100, 214),
                accent_soft: Color32::from_rgb(38, 61, 97),
                live: Color32::from_rgb(101, 216, 175),
                live_soft: Color32::from_rgb(25, 62, 57),
                amber: Color32::from_rgb(255, 204, 111),
                danger: Color32::from_rgb(255, 149, 157),
                danger_soft: Color32::from_rgb(73, 41, 52),
            }
        } else {
            Self {
                dark: false,
                canvas: Color32::from_rgb(246, 248, 252),
                rail: Color32::from_rgb(255, 255, 255),
                surface: Color32::from_rgb(255, 255, 255),
                surface_alt: Color32::from_rgb(240, 244, 250),
                mat: Color32::from_rgb(233, 239, 247),
                divider: Color32::from_rgb(220, 227, 237),
                ink: Color32::from_rgb(23, 37, 61),
                secondary: Color32::from_rgb(66, 83, 108),
                muted: Color32::from_rgb(96, 113, 138),
                accent: Color32::from_rgb(32, 92, 202),
                accent_btn: Color32::from_rgb(33, 94, 208),
                accent_soft: Color32::from_rgb(232, 240, 255),
                live: Color32::from_rgb(8, 122, 89),
                live_soft: Color32::from_rgb(221, 246, 235),
                amber: Color32::from_rgb(152, 85, 9),
                danger: Color32::from_rgb(179, 40, 63),
                danger_soft: Color32::from_rgb(253, 236, 241),
            }
        }
    }

    pub(super) fn status_dot(&self, status: &CaptureStatus) -> Color32 {
        match status {
            CaptureStatus::Capturing => self.live,
            CaptureStatus::PausedByUser
            | CaptureStatus::PausedMinimized
            | CaptureStatus::AwaitingFirstConfirm(_)
            | CaptureStatus::Reconnecting => self.amber,
            CaptureStatus::DynamicVideo | CaptureStatus::SelectingTarget => self.accent,
            CaptureStatus::ProtectedBlack | CaptureStatus::Error(_) => self.danger,
            CaptureStatus::Idle => self.muted,
        }
    }
}

pub(super) fn bold(text: impl Into<String>, size: f32, color: Color32) -> RichText {
    RichText::new(text)
        .family(FontFamily::Name(BOLD_FAMILY.into()))
        .size(size)
        .color(color)
}

pub(super) fn regular(text: impl Into<String>, size: f32, color: Color32) -> RichText {
    RichText::new(text).size(size).color(color)
}

impl MeetingCaptureWorkbenchApp {
    pub(super) fn sync_theme(&mut self, ctx: &egui::Context, theme: UiTheme) -> Palette {
        let system_dark = ctx
            .system_theme()
            .map(|t| t == egui::Theme::Dark)
            .unwrap_or(false);
        let dark = match theme {
            UiTheme::System => system_dark,
            UiTheme::Light => false,
            UiTheme::Dark => true,
        };
        let pal = Palette::from_dark_mode(dark);

        if self.applied_theme != Some((theme, dark)) {
            let mut visuals = if dark {
                egui::Visuals::dark()
            } else {
                egui::Visuals::light()
            };
            visuals.panel_fill = pal.canvas;
            visuals.window_fill = pal.surface;
            visuals.extreme_bg_color = pal.surface;
            visuals.faint_bg_color = pal.surface_alt;
            visuals.selection.stroke = Stroke::new(1.0_f32, Color32::WHITE);

            visuals.widgets.noninteractive.bg_fill = pal.surface;
            visuals.widgets.noninteractive.bg_stroke = Stroke::new(1.0_f32, pal.divider);
            visuals.widgets.noninteractive.fg_stroke = Stroke::new(1.0_f32, pal.ink);
            visuals.widgets.noninteractive.corner_radius = CornerRadius::same(6);

            visuals.widgets.inactive.bg_fill = pal.surface;
            visuals.widgets.inactive.weak_bg_fill = pal.surface_alt;
            visuals.widgets.inactive.bg_stroke = Stroke::new(1.0_f32, pal.divider);
            visuals.widgets.inactive.fg_stroke = Stroke::new(1.0_f32, pal.ink);
            visuals.widgets.inactive.corner_radius = CornerRadius::same(6);

            visuals.widgets.hovered.bg_fill = pal.surface_alt;
            visuals.widgets.hovered.weak_bg_fill = pal.surface_alt;
            visuals.widgets.hovered.bg_stroke = Stroke::new(1.0_f32, pal.muted);
            visuals.widgets.hovered.fg_stroke = Stroke::new(1.0_f32, pal.ink);
            visuals.widgets.hovered.corner_radius = CornerRadius::same(6);

            visuals.widgets.active.bg_fill = pal.accent_btn;
            visuals.widgets.active.weak_bg_fill = pal.accent_btn;
            visuals.widgets.active.bg_stroke = Stroke::new(1.0_f32, pal.accent);
            visuals.widgets.active.fg_stroke = Stroke::new(1.0_f32, Color32::WHITE);
            visuals.widgets.active.corner_radius = CornerRadius::same(6);

            let mut style = (*ctx.style()).clone();
            visuals.widgets.hovered.expansion = 0.0;
            visuals.widgets.active.expansion = 0.0;
            visuals.interact_cursor = Some(egui::CursorIcon::PointingHand);
            visuals.selection.bg_fill = pal.accent_btn;
            style.visuals = visuals;
            style.animation_time = 0.12;
            style.spacing.item_spacing = Vec2::new(8.0, 6.0);
            style.spacing.button_padding = Vec2::new(12.0, 6.0);
            style.spacing.interact_size.y = 28.0;
            style.spacing.slider_width = 200.0;
            ctx.set_style(style);

            set_current_process_dark_titlebar(dark);

            self.applied_theme = Some((theme, dark));
        }

        pal
    }
}

/// Loads Windows's native Simplified Chinese Regular (`msyh.ttc`) and True Bold (`msyhbd.ttc`)
/// UI fonts from `%SystemRoot%\Fonts` so headings have real weight contrast with zero binary bloat.
pub fn install_chinese_fonts(ctx: &egui::Context) {
    let mut fonts = FontDefinitions::default();

    let regular_loaded = load_first_windows_font(&[
        ("msyh.ttc", 1),
        ("msyh.ttc", 0),
        ("msyh.ttf", 0),
        ("msyhl.ttc", 1),
        ("msyhl.ttc", 0),
        ("Deng.ttf", 0),
        ("simhei.ttf", 0),
        ("simsun.ttc", 0),
        ("msjh.ttc", 1),
        ("msjh.ttc", 0),
        ("YuGothM.ttc", 0),
        ("msgothic.ttc", 0),
        ("malgun.ttf", 0),
    ]);

    let bold_loaded = load_first_windows_font(&[
        ("msyhbd.ttc", 1),
        ("msyhbd.ttc", 0),
        ("msyhbd.ttf", 0),
        ("Dengb.ttf", 0),
        ("msjhbd.ttc", 1),
        ("msjhbd.ttc", 0),
        ("YuGothB.ttc", 0),
        ("malgunbd.ttf", 0),
    ]);

    if let Some(reg_data) = regular_loaded {
        fonts
            .font_data
            .insert("win_cjk_regular".to_string(), Arc::new(reg_data));
        if let Some(prop) = fonts.families.get_mut(&FontFamily::Proportional) {
            prop.insert(0, "win_cjk_regular".to_string());
        }
        if let Some(mono) = fonts.families.get_mut(&FontFamily::Monospace) {
            mono.push("win_cjk_regular".to_string());
        }
    }

    let mut bold_chain = Vec::new();
    if let Some(bold_data) = bold_loaded {
        fonts
            .font_data
            .insert("win_cjk_bold".to_string(), Arc::new(bold_data));
        bold_chain.push("win_cjk_bold".to_string());
    }
    if let Some(prop) = fonts.families.get(&FontFamily::Proportional) {
        bold_chain.extend(prop.iter().cloned());
    }
    fonts
        .families
        .insert(FontFamily::Name(BOLD_FAMILY.into()), bold_chain);

    ctx.set_fonts(fonts);
}

fn is_valid_font_face_index(bytes: &[u8], face_index: u32) -> bool {
    if bytes.len() < 12 {
        return false;
    }
    if &bytes[0..4] == b"ttcf" {
        let num_fonts = u32::from_be_bytes([bytes[8], bytes[9], bytes[10], bytes[11]]);
        face_index < num_fonts
    } else {
        let is_sfnt = bytes[0..4] == [0x00, 0x01, 0x00, 0x00]
            || &bytes[0..4] == b"OTTO"
            || &bytes[0..4] == b"true";
        is_sfnt && face_index == 0
    }
}

fn load_first_windows_font(candidates: &[(&str, u32)]) -> Option<FontData> {
    let sys_root = std::env::var_os("SystemRoot")
        .map(PathBuf::from)
        .unwrap_or_else(|| PathBuf::from(r"C:\Windows"));
    let mut font_dirs = vec![sys_root.join("Fonts")];
    if let Some(local_app_data) = std::env::var_os("LOCALAPPDATA") {
        font_dirs.push(
            PathBuf::from(local_app_data)
                .join("Microsoft")
                .join("Windows")
                .join("Fonts"),
        );
    }

    for &(file_name, ttc_index) in candidates {
        for dir in &font_dirs {
            let path = dir.join(file_name);
            if let Ok(bytes) = std::fs::read(&path)
                && is_valid_font_face_index(&bytes, ttc_index)
            {
                let mut data = FontData::from_owned(bytes);
                data.index = ttc_index;
                tracing::info!(
                    font = %path.display(),
                    index = ttc_index,
                    "Loaded Windows CJK UI font"
                );
                return Some(data);
            }
        }
    }
    None
}
