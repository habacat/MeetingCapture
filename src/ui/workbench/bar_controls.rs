use super::*;
use crate::FloatingBarSettings;
use crate::ui::floating_bar::appearance::{BarColors, BarLayout, Rgb, button_label, mix};

fn labels(lang: Language) -> [&'static str; 3] {
    match lang {
        Language::ZhCn => ["完整", "精简", "关闭"],
        Language::EnUs => ["Full", "Compact", "Off"],
    }
}

fn share_label(lang: Language) -> &'static str {
    match lang {
        Language::ZhCn => "在远控和共享屏幕中显示",
        Language::EnUs => "Show in remote access and screen sharing",
    }
}

/// Update only the chosen options. Preserve any unsaved colour, transparency or other
/// settings the user was editing on the Settings page.
pub(super) fn quick_picker(ui: &mut egui::Ui, st: &mut SharedState, pal: &Palette) {
    let lang = st.lang();
    let names = labels(lang);
    let style = st.config.floating_bar;
    let current = if style.enabled {
        usize::from(style.compact)
    } else {
        2
    };
    let mut next = current;
    let mut auto_hide = st.config.auto_hide_bar_in_background;
    let mut share = style.visible_in_screen_share;
    let title = if lang == Language::ZhCn {
        "悬浮窗"
    } else {
        "Bar"
    };
    egui::ComboBox::from_id_salt("floating_bar_mode")
        .width(126.)
        .selected_text(regular(
            format!("{title} · {}", names[current]),
            13.,
            pal.ink,
        ))
        .show_ui(ui, |ui| {
            ui.set_min_width(if lang == Language::ZhCn { 184. } else { 300. });
            for (idx, label) in names.into_iter().enumerate() {
                ui.selectable_value(&mut next, idx, label);
            }
            if style.enabled {
                ui.separator();
                ui.checkbox(&mut auto_hide, tr(lang).settings_auto_hide_bar);
                ui.checkbox(&mut share, share_label(lang));
            }
        });
    if current != next
        || auto_hide != st.config.auto_hide_bar_in_background
        || share != style.visible_in_screen_share
    {
        let mut config = st.config.clone();
        config.floating_bar.enabled = next != 2;
        if next != 2 {
            config.floating_bar.compact = next == 1;
        }
        let background_changed = auto_hide != config.auto_hide_bar_in_background;
        config.auto_hide_bar_in_background = auto_hide;
        config.floating_bar.visible_in_screen_share = share;
        if st.commit_config(config) {
            if current != next {
                st.draft_config.floating_bar.enabled = st.config.floating_bar.enabled;
                if next != 2 {
                    st.draft_config.floating_bar.compact = st.config.floating_bar.compact;
                }
            }
            if share != style.visible_in_screen_share {
                st.draft_config.floating_bar.visible_in_screen_share = share;
            }
            if background_changed {
                st.draft_config.auto_hide_bar_in_background = auto_hide;
            }
            st.settings_dirty = st.draft_config != st.config;
        }
    }
}

pub(super) fn preferences(ui: &mut egui::Ui, st: &mut SharedState, pal: &Palette) {
    let lang = st.lang();
    let zh = lang == Language::ZhCn;
    let mut style = st.draft_config.floating_bar;
    let mut auto_hide = st.draft_config.auto_hide_bar_in_background;
    let mut changed = false;
    settings::pref_section(
        ui,
        pal,
        if zh { "悬浮窗" } else { "Floating controls" },
        |ui| {
            settings::pref_toggle_row(
                ui,
                pal,
                if zh {
                    "在采集窗口旁显示"
                } else {
                    "Show on the capture window"
                },
                &mut style.enabled,
                &mut changed,
            );
            if !style.enabled {
                return;
            }
            hairline(ui, pal.divider);
            settings::pref_row(ui, pal, if zh { "显示样式" } else { "Layout" }, |ui| {
                let [full, compact, _] = labels(lang);
                if let Some(choice) = settings::segmented_choice(
                    ui,
                    pal,
                    &[(full, !style.compact), (compact, style.compact)],
                ) {
                    style.compact = choice == 1;
                }
            });
            hairline(ui, pal.divider);
            settings::pref_row(ui, pal, if zh { "背景色" } else { "Background" }, |ui| {
                color_choices(ui, pal, &mut style.background, zh);
            });
            hairline(ui, pal.divider);
            settings::pref_slider_row(
                ui,
                pal,
                if zh { "透明度" } else { "Transparency" },
                None,
                |ui| {
                    ui.add(
                        egui::Slider::new(
                            &mut style.transparency,
                            0..=FloatingBarSettings::MAX_TRANSPARENCY,
                        )
                        .suffix("%"),
                    );
                },
            );
            hairline(ui, pal.divider);
            settings::pref_toggle_row(
                ui,
                pal,
                tr(lang).settings_auto_hide_bar,
                &mut auto_hide,
                &mut changed,
            );
            hairline(ui, pal.divider);
            settings::pref_toggle_row(
                ui,
                pal,
                share_label(lang),
                &mut style.visible_in_screen_share,
                &mut changed,
            );
            ui.add_space(5.);
            preview(ui, pal, style, lang);
            ui.add_space(7.);
        },
    );
    if style != st.draft_config.floating_bar
        || auto_hide != st.draft_config.auto_hide_bar_in_background
    {
        st.draft_config.floating_bar = style;
        st.draft_config.auto_hide_bar_in_background = auto_hide;
        st.settings_dirty = true;
    }
}

fn color_choices(ui: &mut egui::Ui, pal: &Palette, rgb: &mut Rgb, zh: bool) {
    let custom = if zh { "自定义" } else { "Custom" };
    ui.spacing_mut().item_spacing.x = 8.;
    ui.color_edit_button_srgb(rgb).on_hover_text(custom);
    ui.label(regular(custom, 12., pal.secondary));
    ui.add_space(4.);
    for (value, cn, en) in [
        ([29, 38, 53], "深灰", "Slate"),
        ([35, 75, 148], "靛蓝", "Blue"),
        ([14, 104, 98], "青绿", "Teal"),
        ([103, 70, 143], "紫色", "Purple"),
        ([243, 247, 254], "浅灰", "Mist"),
        ([255, 255, 255], "白色", "White"),
    ]
    .into_iter()
    .rev()
    {
        let label = if zh { cn } else { en };
        let (r, response) = ui.allocate_exact_size(Vec2::splat(25.), Sense::click());
        response.widget_info(|| {
            egui::WidgetInfo::selected(egui::WidgetType::RadioButton, true, *rgb == value, label)
        });
        if response.clicked() {
            *rgb = value;
        }
        let p = ui.painter();
        p.circle(
            r.center(),
            9.,
            Color32::from_rgb(value[0], value[1], value[2]),
            Stroke::new(1.0_f32, pal.divider),
        );
        if value == *rgb || response.has_focus() || response.hovered() {
            p.circle_stroke(
                r.center(),
                12.,
                Stroke::new(1.5_f32, if *rgb == value { pal.accent } else { pal.muted }),
            );
        }
        response.on_hover_text(label);
    }
}

fn preview(ui: &mut egui::Ui, pal: &Palette, style: FloatingBarSettings, lang: Language) {
    let layout = BarLayout::new(style.compact);
    let colors = BarColors::new(style);
    let (area, response) =
        ui.allocate_exact_size(Vec2::new(ui.available_width(), 60.), Sense::hover());
    let p = ui.painter();
    p.rect_filled(area, 6, pal.mat);
    let tint = |value: Rgb| {
        let [r, g, b] = mix(
            [pal.mat.r(), pal.mat.g(), pal.mat.b()],
            value,
            style.alpha(),
        );
        Color32::from_rgb(r, g, b)
    };
    let (w, h) = layout.size;
    let bar = Rect::from_center_size(area.center(), Vec2::new(w as f32, h as f32));
    let at = |x: f32, y: f32| bar.min + Vec2::new(x, y);
    let mid = bar.height() / 2.;
    p.rect(
        bar,
        4,
        tint(colors.background),
        Stroke::new(1.0_f32, tint(colors.border)),
        egui::StrokeKind::Inside,
    );
    for x in [8., 12.] {
        for y in [mid - 4., mid, mid + 4.] {
            p.circle_filled(at(x, y), 1.25, tint(colors.grip));
        }
    }
    p.circle_filled(at(24., mid), 4., tint(colors.live));
    let status = CaptureStatus::Capturing;
    let badge = match (style.compact, lang) {
        (true, Language::ZhCn) => "预览",
        (true, Language::EnUs) => "Preview",
        (false, Language::ZhCn) => "预览 · 12页",
        (false, Language::EnUs) => "Preview · 12",
    };
    p.text(
        at(34., mid),
        egui::Align2::LEFT_CENTER,
        badge,
        egui::FontId::proportional(12.),
        tint(colors.text),
    );
    for (action, [l, t, r, b]) in layout.slots(w, h, 96) {
        let slot = Rect::from_min_max(at(l as f32, t as f32), at(r as f32, b as f32));
        p.rect(
            slot,
            3,
            tint(colors.button),
            Stroke::new(1.0_f32, tint(colors.border)),
            egui::StrokeKind::Inside,
        );
        p.text(
            slot.center(),
            egui::Align2::CENTER_CENTER,
            button_label(lang, &status, action),
            egui::FontId::proportional(12.),
            tint(colors.button_text),
        );
    }
    response.on_hover_text(if lang == Language::ZhCn {
        "样式预览。拖动悬浮窗左侧可移动，双击可归位。"
    } else {
        "Preview. Drag the left edge to move the bar. Double-click to reset."
    });
}
