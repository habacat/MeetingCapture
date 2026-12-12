use super::*;

pub(super) fn render_settings(
    ui: &mut egui::Ui,
    st: &mut SharedState,
    pal: &Palette,
    s: &crate::i18n::UiStrings,
) {
    let lang = st.lang();
    let mut immediate_save: Option<AppConfig> = None;
    st.settings_dirty = st.draft_config != st.config;
    let mut appearance_change: Option<(Option<Language>, Option<UiTheme>)> = None;

    ui.horizontal(|ui| {
        ui.label(bold(s.settings_title, 21.0, pal.ink));
        ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
            let hotkey_valid = parse_hotkey(&st.draft_config.hotkey).is_some()
                && !st
                    .draft_config
                    .custom_process_rules
                    .iter()
                    .any(|rule| rule.enabled && rule.exe_name.trim().is_empty());
            if ui
                .add_enabled(
                    hotkey_valid,
                    egui::Button::new(bold(s.btn_save, 13.0, Color32::WHITE))
                        .fill(pal.accent_btn)
                        .stroke(Stroke::NONE)
                        .corner_radius(CornerRadius::same(6))
                        .min_size(Vec2::new(96.0, 32.0)),
                )
                .clicked()
            {
                immediate_save = Some(st.draft_config.clone());
            }

            if ghost_button(ui, pal, s.btn_reset_defaults).clicked() {
                let cur_lang = st.draft_config.language;
                let cur_theme = st.draft_config.theme;
                let preserved_rules = st.draft_config.custom_process_rules.clone();
                let preserved_regions = st.config.region_memories.clone();
                let preserved_apps = st.config.confirmed_apps.clone();
                let preserved_first = st.config.first_bind_confirmed;
                st.draft_config = AppConfig {
                    language: cur_lang,
                    theme: cur_theme,
                    custom_process_rules: preserved_rules,
                    region_memories: preserved_regions,
                    confirmed_apps: preserved_apps,
                    first_bind_confirmed: preserved_first,
                    ..Default::default()
                };
                st.settings_dirty = true;
            }

            if st.settings_dirty {
                let discard_lbl = match lang {
                    Language::ZhCn => "放弃修改",
                    Language::EnUs => "Discard",
                };
                if ghost_button(ui, pal, discard_lbl).clicked() {
                    st.draft_config = st.config.clone();
                    st.settings_dirty = false;
                }
                ui.add_space(3.0);
                ui.label(regular(s.settings_unsaved_hint, 12.0, pal.amber));
                let (dot_r, _) = ui.allocate_exact_size(Vec2::splat(7.0), Sense::hover());
                ui.painter().circle_filled(dot_r.center(), 3.2, pal.amber);
            }
        });
    });

    ui.add_space(10.0);

    ScrollArea::vertical()
        .id_salt("mc_settings_scroll")
        .auto_shrink([false, false])
        .show(ui, |ui| {
            ui.set_width(ui.available_width());

            // Section 1: General & Appearance
            pref_section(ui, pal, s.settings_sec_general, |ui| {
                pref_row(ui, pal, s.settings_language, |ui| {
                    let opts = [Language::ZhCn, Language::EnUs];
                    let items: Vec<(&str, bool)> = opts
                        .iter()
                        .map(|&o| (language_label(o), st.draft_config.language == o))
                        .collect();
                    if let Some(idx) = segmented_choice(ui, pal, &items) {
                        let option = opts[idx];
                        if st.draft_config.language != option {
                            appearance_change = Some((Some(option), None));
                        }
                    }
                });
                hairline(ui, pal.divider);

                pref_row(ui, pal, s.settings_theme, |ui| {
                    let opts = [UiTheme::System, UiTheme::Light, UiTheme::Dark];
                    let items: Vec<(&str, bool)> = opts
                        .iter()
                        .map(|&o| (theme_label(lang, o), st.draft_config.theme == o))
                        .collect();
                    if let Some(idx) = segmented_choice(ui, pal, &items) {
                        let option = opts[idx];
                        if st.draft_config.theme != option {
                            appearance_change = Some((None, Some(option)));
                        }
                    }
                });
                hairline(ui, pal.divider);

                pref_toggle_row(
                    ui,
                    pal,
                    s.settings_show_on_startup,
                    &mut st.draft_config.show_main_window_on_startup,
                    &mut st.settings_dirty,
                );
            });

            ui.add_space(12.0);

            audio_controls::settings(ui, st, pal);
            ui.add_space(12.0);
            bar_controls::preferences(ui, st, pal);
            ui.add_space(12.0);

            // Section 2: Capture Policy & Graphics Engine
            pref_section(ui, pal, s.settings_sec_capture, |ui| {
                st.settings_dirty |= choice(
                    ui,
                    pal,
                    s.settings_capture_mode,
                    &mut st.draft_config.capture_mode,
                    &[
                        CaptureMode::Smart,
                        CaptureMode::FullPage,
                        CaptureMode::HighSensitivity,
                    ],
                    |mode| capture_mode_label(lang, mode),
                );
                hairline(ui, pal.divider);
                st.settings_dirty |= choice(
                    ui,
                    pal,
                    s.settings_binding_mode,
                    &mut st.draft_config.binding_mode,
                    &[
                        BindingMode::Auto,
                        BindingMode::ManualWindow,
                        BindingMode::CustomProcessRule,
                    ],
                    |mode| binding_mode_label(lang, mode),
                );
                if st.draft_config.binding_mode == BindingMode::CustomProcessRule
                    || !st.draft_config.custom_process_rules.is_empty()
                {
                    hairline(ui, pal.divider);
                    render_custom_process_rules_editor(ui, st, pal, lang);
                }
                hairline(ui, pal.divider);

                st.settings_dirty |= choice(
                    ui,
                    pal,
                    s.settings_image_resolution,
                    &mut st.draft_config.image_resolution,
                    &[
                        ImageResolution::Original,
                        ImageResolution::Uhd4K,
                        ImageResolution::Qhd2K,
                        ImageResolution::Fhd1080p,
                        ImageResolution::Hd720p,
                    ],
                    |res| image_resolution_label(lang, res),
                );
                hairline(ui, pal.divider);
                st.settings_dirty |= choice(
                    ui,
                    pal,
                    s.settings_image_quality,
                    &mut st.draft_config.image_quality,
                    &[
                        ImageQuality::Lossless,
                        ImageQuality::High,
                        ImageQuality::Balanced,
                        ImageQuality::Compact,
                    ],
                    |quality| image_quality_label(lang, quality),
                );
                hairline(ui, pal.divider);
                pref_row(ui, pal, s.settings_gpu_backend, |ui| {
                    let opts = [
                        GpuBackend::Auto,
                        GpuBackend::Direct3D11,
                        GpuBackend::Direct3D12,
                    ];
                    let items: Vec<(&str, bool)> = opts
                        .iter()
                        .map(|&b| (gpu_backend_label(lang, b), st.draft_config.gpu_backend == b))
                        .collect();
                    if let Some(idx) = segmented_choice(ui, pal, &items)
                        && st.draft_config.gpu_backend != opts[idx]
                    {
                        st.draft_config.gpu_backend = opts[idx];
                        st.settings_dirty = true;
                    }
                });
                hairline(ui, pal.divider);

                pref_row(ui, pal, s.settings_gpu_status, |ui| {
                    ui.label(regular(
                        format_gpu_capabilities(lang, &st.capabilities),
                        12.5,
                        pal.secondary,
                    ));
                });
                hairline(ui, pal.divider);

                pref_slider_row(ui, pal, s.settings_analysis_hz, None, |ui| {
                    if ui
                        .add(
                            egui::Slider::new(&mut st.draft_config.analysis_hz, 1.0..=10.0)
                                .step_by(0.5)
                                .fixed_decimals(1)
                                .suffix(" Hz"),
                        )
                        .changed()
                    {
                        st.settings_dirty = true;
                    }
                });
                hairline(ui, pal.divider);

                pref_slider_row(ui, pal, s.settings_stability_ms, None, |ui| {
                    if ui
                        .add(
                            egui::Slider::new(&mut st.draft_config.stability_wait_ms, 300..=3000)
                                .step_by(50.0)
                                .suffix(" ms"),
                        )
                        .changed()
                    {
                        st.settings_dirty = true;
                    }
                });
                hairline(ui, pal.divider);

                pref_row(ui, pal, s.settings_hotkey, |ui| {
                    if parse_hotkey(&st.draft_config.hotkey).is_none() {
                        ui.label(regular(s.settings_hotkey_invalid, 12.0, pal.danger));
                    } else if !st.hotkey_registered && st.draft_config.hotkey == st.config.hotkey {
                        ui.label(regular(s.hotkey_conflict_badge, 12.0, pal.amber));
                    }
                    if ui
                        .add(
                            egui::TextEdit::singleline(&mut st.draft_config.hotkey)
                                .margin(Margin::symmetric(9, 6))
                                .desired_width(180.0),
                        )
                        .changed()
                    {
                        st.settings_dirty = true;
                    }
                });
            });

            ui.add_space(12.0);

            // Section 3: Capture Behavior & 3-Tier Deduplication
            pref_section(ui, pal, s.settings_sec_options, |ui| {
                pref_toggle_row(
                    ui,
                    pal,
                    s.settings_hide_cursor,
                    &mut st.draft_config.hide_cursor,
                    &mut st.settings_dirty,
                );
                hairline(ui, pal.divider);
                pref_toggle_row(
                    ui,
                    pal,
                    s.settings_hide_border,
                    &mut st.draft_config.hide_border_when_supported,
                    &mut st.settings_dirty,
                );
                hairline(ui, pal.divider);
                pref_toggle_row(
                    ui,
                    pal,
                    s.settings_dedup_enabled,
                    &mut st.draft_config.dedup_enabled,
                    &mut st.settings_dirty,
                );
                hairline(ui, pal.divider);
                pref_toggle_row(
                    ui,
                    pal,
                    s.settings_manual_bypass,
                    &mut st.draft_config.manual_bypass_dedup,
                    &mut st.settings_dirty,
                );
            });

            ui.add_space(12.0);

            // Section 4: Slide & Change Detection Thresholds (all 13 VisionThresholds live-tunable)
            ui.horizontal(|ui| {
                ui.label(bold(s.settings_sec_thresholds, 14.0, pal.ink));
                ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                    if inline_action_link(
                        ui,
                        s.settings_btn_reset_thresholds,
                        12.0,
                        pal.accent,
                        pal.ink,
                        false,
                    )
                    .clicked()
                    {
                        st.draft_config.vision_thresholds = VisionThresholds::default();
                        st.settings_dirty = true;
                    }
                });
            });
            ui.add_space(3.0);
            Frame::new()
                .fill(pal.surface)
                .corner_radius(CornerRadius::same(8))
                .inner_margin(Margin::symmetric(16, 4))
                .stroke(Stroke::new(1.0_f32, pal.divider))
                .show(ui, |ui| {
                    ui.set_width(ui.available_width());
                    ui.spacing_mut().item_spacing.y = 2.0;
                    st.settings_dirty |= thresholds(
                        ui,
                        pal,
                        s,
                        &mut st.draft_config.vision_thresholds,
                        &mut st.show_advanced_thresholds,
                    );
                });
            ui.add_space(14.);
        });

    if let Some((new_lang, new_theme)) = appearance_change {
        st.apply_appearance_only(new_lang, new_theme);
    }
    if let Some(cfg) = immediate_save {
        st.apply_config_update(cfg);
    }
}

fn choice<T: Copy + PartialEq>(
    ui: &mut egui::Ui,
    pal: &Palette,
    label: &str,
    value: &mut T,
    options: &[T],
    name: impl Fn(T) -> &'static str,
) -> bool {
    let before = *value;
    pref_row(ui, pal, label, |ui| {
        egui::ComboBox::from_id_salt(label)
            .width(300.)
            .selected_text(name(*value))
            .show_ui(ui, |ui| {
                for &option in options {
                    ui.selectable_value(value, option, name(option));
                }
            });
    });
    *value != before
}

fn thresholds(
    ui: &mut egui::Ui,
    pal: &Palette,
    s: &crate::i18n::UiStrings,
    vt: &mut VisionThresholds,
    advanced: &mut bool,
) -> bool {
    let mut changed = false;
    let mut field = |ui: &mut egui::Ui, label: &str, help: &str, slider: egui::Slider<'_>| {
        pref_slider_row(ui, pal, label, Some(help), |ui| {
            changed |= ui
                .add(slider.clamping(egui::SliderClamping::Edits))
                .changed();
        });
        hairline(ui, pal.divider);
    };
    let mut pct = vt.changed_area_threshold * 100.;
    let previous_pct = pct;
    field(
        ui,
        s.settings_thresh_global_mad,
        s.settings_thresh_global_mad_tip,
        egui::Slider::new(&mut vt.global_mad_threshold, 0.5..=64.)
            .step_by(0.5)
            .fixed_decimals(1),
    );
    field(
        ui,
        s.settings_thresh_changed_area,
        s.settings_thresh_changed_area_tip,
        egui::Slider::new(&mut pct, 0.1..=90.)
            .step_by(0.1)
            .fixed_decimals(1)
            .suffix(" %"),
    );
    if pct != previous_pct {
        vt.changed_area_threshold = pct / 100.;
    }
    field(
        ui,
        s.settings_thresh_phash,
        s.settings_thresh_phash_tip,
        egui::Slider::new(&mut vt.phash_hamming_threshold, 0..=32).suffix(" bit"),
    );
    field(
        ui,
        s.settings_thresh_ssim,
        s.settings_thresh_ssim_tip,
        egui::Slider::new(&mut vt.ssim_threshold, 0.5..=0.9999)
            .step_by(0.0001)
            .fixed_decimals(4),
    );
    field(
        ui,
        s.settings_thresh_grid_mad,
        s.settings_thresh_grid_mad_tip,
        egui::Slider::new(&mut vt.grid_block_mad_threshold, 0.5..=64.)
            .step_by(0.5)
            .fixed_decimals(1),
    );
    field(
        ui,
        s.settings_thresh_grid_blocks,
        s.settings_thresh_grid_blocks_tip,
        egui::Slider::new(&mut vt.grid_changed_blocks_threshold, 1..=144),
    );
    field(
        ui,
        s.settings_thresh_high_res,
        s.settings_thresh_high_res_tip,
        egui::Slider::new(&mut vt.high_res_detail_threshold, 0.5..=64.)
            .step_by(0.5)
            .fixed_decimals(1),
    );
    ui.add_space(5.);
    if collapsible_section_toggle(ui, pal, *advanced, s.settings_thresh_advanced_toggle) {
        *advanced = !*advanced;
    }
    ui.add_space(5.);
    if *advanced {
        field(
            ui,
            s.settings_thresh_pixel_eps,
            s.settings_thresh_pixel_eps_tip,
            egui::Slider::new(&mut vt.pixel_diff_eps, 1..=100),
        );
        field(
            ui,
            s.settings_thresh_roi_frames,
            s.settings_thresh_roi_frames_tip,
            egui::Slider::new(&mut vt.roi_stability_frames, 1..=30),
        );
        field(
            ui,
            s.settings_thresh_dynamic_ms,
            s.settings_thresh_dynamic_ms_tip,
            egui::Slider::new(&mut vt.dynamic_video_duration_ms, 500..=30_000)
                .step_by(250.)
                .suffix(" ms"),
        );
        field(
            ui,
            s.settings_thresh_cursor_px,
            s.settings_thresh_cursor_px_tip,
            egui::Slider::new(&mut vt.cursor_ignore_radius_px, 0..=64).suffix(" px"),
        );
        field(
            ui,
            s.settings_thresh_black_luma,
            s.settings_thresh_black_luma_tip,
            egui::Slider::new(&mut vt.black_luma_threshold, 0.5..=64.)
                .step_by(0.5)
                .fixed_decimals(1),
        );
        field(
            ui,
            s.settings_thresh_black_std,
            s.settings_thresh_black_std_tip,
            egui::Slider::new(&mut vt.black_stddev_threshold, 0.1..=32.)
                .step_by(0.1)
                .fixed_decimals(1),
        );
    }
    changed
}

fn render_custom_process_rules_editor(
    ui: &mut egui::Ui,
    st: &mut SharedState,
    pal: &Palette,
    lang: Language,
) {
    ui.add_space(3.0);
    ui.horizontal(|ui| {
        let title = match lang {
            Language::ZhCn => "自定义选窗规则",
            Language::EnUs => "Custom window rules",
        };
        ui.label(bold(title, 12.5, pal.secondary));
        ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
            let add_lbl = match lang {
                Language::ZhCn => "+ 添加规则",
                Language::EnUs => "+ Add Rule",
            };
            if inline_action_link(ui, add_lbl, 12.0, pal.accent, pal.ink, true).clicked() {
                let idx = st.draft_config.custom_process_rules.len() + 1;
                st.draft_config
                    .custom_process_rules
                    .push(CustomProcessRule {
                        name: format!("CustomApp{idx}"),
                        exe_name: String::new(),
                        class_name_contains: None,
                        title_contains: None,
                        enabled: true,
                    });
                st.settings_dirty = true;
            }
        });
    });

    if st.draft_config.custom_process_rules.is_empty() {
        let hint = match lang {
            Language::ZhCn => "添加要识别的进程名，例如 app.exe。",
            Language::EnUs => "Add a process name, such as app.exe.",
        };
        ui.add_space(4.0);
        ui.label(regular(hint, 11.5, pal.muted));
    } else {
        let mut remove_idx: Option<usize> = None;
        for (idx, rule) in st.draft_config.custom_process_rules.iter_mut().enumerate() {
            ui.add_space(3.0);
            let missing_exe = rule.enabled && rule.exe_name.trim().is_empty();
            ui.push_id(idx, |ui| {
                Frame::new()
                    .fill(pal.surface_alt)
                    .corner_radius(CornerRadius::same(6))
                    .inner_margin(Margin::symmetric(10, 7))
                    .stroke(Stroke::new(
                        1.0_f32,
                        if missing_exe { pal.amber } else { pal.divider },
                    ))
                    .show(ui, |ui| {
                        ui.set_width(ui.available_width());
                        ui.horizontal(|ui| {
                            if draw_mini_checkbox(ui, pal, &mut rule.enabled).changed() {
                                st.settings_dirty = true;
                            }
                            if ui
                                .add(
                                    egui::TextEdit::singleline(&mut rule.name)
                                        .desired_width(140.0)
                                        .hint_text(if lang == Language::ZhCn {
                                            "规则名称"
                                        } else {
                                            "Rule Name"
                                        }),
                                )
                                .changed()
                            {
                                st.settings_dirty = true;
                            }
                            if ui
                                .add(
                                    egui::TextEdit::singleline(&mut rule.exe_name)
                                        .desired_width(190.0)
                                        .hint_text(if lang == Language::ZhCn {
                                            "必填进程名 (如 app.exe)"
                                        } else {
                                            "Required exe (e.g. app.exe)"
                                        }),
                                )
                                .changed()
                            {
                                st.settings_dirty = true;
                            }
                            if missing_exe {
                                ui.label(regular(
                                    if lang == Language::ZhCn {
                                        "请填写进程名"
                                    } else {
                                        "Exe required"
                                    },
                                    11.0,
                                    pal.amber,
                                ));
                            }
                            ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                                let del_lbl = match lang {
                                    Language::ZhCn => "移除",
                                    Language::EnUs => "Remove",
                                };
                                if inline_action_link(
                                    ui, del_lbl, 11.5, pal.muted, pal.danger, false,
                                )
                                .clicked()
                                {
                                    remove_idx = Some(idx);
                                }
                            });
                        });
                        ui.add_space(5.0);
                        ui.horizontal(|ui| {
                            ui.add_space(25.0);
                            let mut title_kw = rule.title_contains.clone().unwrap_or_default();
                            if ui
                                .add(
                                    egui::TextEdit::singleline(&mut title_kw)
                                        .desired_width(210.0)
                                        .hint_text(if lang == Language::ZhCn {
                                            "窗口标题包含 (可选)"
                                        } else {
                                            "Title contains (optional)"
                                        }),
                                )
                                .changed()
                            {
                                let trimmed = title_kw.trim();
                                rule.title_contains = if trimmed.is_empty() {
                                    None
                                } else {
                                    Some(title_kw)
                                };
                                st.settings_dirty = true;
                            }
                            let mut class_kw = rule.class_name_contains.clone().unwrap_or_default();
                            if ui
                                .add(
                                    egui::TextEdit::singleline(&mut class_kw)
                                        .desired_width(190.0)
                                        .hint_text(if lang == Language::ZhCn {
                                            "窗口类名包含 (可选)"
                                        } else {
                                            "Class contains (optional)"
                                        }),
                                )
                                .changed()
                            {
                                let trimmed = class_kw.trim();
                                rule.class_name_contains = if trimmed.is_empty() {
                                    None
                                } else {
                                    Some(class_kw)
                                };
                                st.settings_dirty = true;
                            }
                        });
                    });
            });
        }
        if let Some(i) = remove_idx {
            st.draft_config.custom_process_rules.remove(i);
            st.settings_dirty = true;
        }
    }
    ui.add_space(3.0);
}

pub(super) fn pref_section(
    ui: &mut egui::Ui,
    pal: &Palette,
    title: &str,
    add_rows: impl FnOnce(&mut egui::Ui),
) {
    ui.label(bold(title, 14.0, pal.ink));
    ui.add_space(3.0);
    Frame::new()
        .fill(pal.surface)
        .corner_radius(CornerRadius::same(8))
        .inner_margin(Margin::symmetric(16, 4))
        .stroke(Stroke::new(1.0_f32, pal.divider))
        .show(ui, |ui| {
            ui.set_width(ui.available_width());
            ui.spacing_mut().item_spacing.y = 2.0;
            add_rows(ui);
        });
}

pub(super) fn pref_row(
    ui: &mut egui::Ui,
    pal: &Palette,
    label: &str,
    add_control: impl FnOnce(&mut egui::Ui),
) {
    ui.add_space(4.0);
    ui.horizontal(|ui| {
        ui.add(egui::Label::new(regular(label, 13.0, pal.ink)).truncate());
        ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
            add_control(ui);
        });
    });
    ui.add_space(4.0);
}

/// Preference row with an explicit left-to-right 300px slider slot, crisp visible track groove,
/// optical-teal trailing fill, and right-aligned numeric input box aligned with ComboBoxes above.
pub(super) fn pref_slider_row(
    ui: &mut egui::Ui,
    pal: &Palette,
    label: &str,
    tooltip: Option<&str>,
    add_slider: impl FnOnce(&mut egui::Ui),
) {
    ui.add_space(4.0);
    ui.horizontal(|ui| {
        let lbl_resp = ui.add(egui::Label::new(regular(label, 13.0, pal.ink)).truncate());
        if let Some(tip) = tooltip {
            lbl_resp.on_hover_text(tip);
        }
        ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
            ui.allocate_ui_with_layout(
                Vec2::new(300.0, 24.0),
                Layout::left_to_right(Align::Center),
                |ui| {
                    let track_fill = if pal.dark {
                        Color32::from_rgb(56, 65, 76)
                    } else {
                        Color32::from_rgb(208, 216, 224)
                    };
                    let handle_fill = if pal.dark {
                        Color32::from_rgb(237, 241, 245)
                    } else {
                        Color32::WHITE
                    };
                    let style = ui.style_mut();
                    style.spacing.slider_width = 216.0;
                    style.spacing.slider_rail_height = 5.0;
                    style.visuals.slider_trailing_fill = true;
                    style.visuals.handle_shape = egui::style::HandleShape::Circle;
                    style.visuals.selection.bg_fill = pal.accent;
                    style.visuals.widgets.inactive.bg_fill = track_fill;
                    style.visuals.widgets.inactive.weak_bg_fill = pal.surface_alt;
                    style.visuals.widgets.inactive.fg_stroke = Stroke::new(1.5_f32, pal.ink);
                    style.visuals.widgets.hovered.bg_fill = handle_fill;
                    style.visuals.widgets.hovered.fg_stroke = Stroke::new(1.8_f32, pal.accent);
                    style.visuals.widgets.active.bg_fill = handle_fill;
                    style.visuals.widgets.active.fg_stroke = Stroke::new(2.0_f32, pal.accent);
                    add_slider(ui);
                },
            );
        });
    });
    ui.add_space(4.0);
}

pub(super) fn pref_toggle_row(
    ui: &mut egui::Ui,
    pal: &Palette,
    label: &str,
    value: &mut bool,
    dirty: &mut bool,
) {
    ui.add_space(4.0);
    ui.horizontal(|ui| {
        let lbl_resp =
            ui.add(egui::Label::new(regular(label, 13.0, pal.ink)).sense(Sense::click()));
        if lbl_resp.clicked() {
            *value = !*value;
            *dirty = true;
        }
        ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
            if draw_toggle_switch(ui, pal, value).changed() {
                *dirty = true;
            }
        });
    });
    ui.add_space(4.0);
}

pub(super) fn segmented_choice(
    ui: &mut egui::Ui,
    pal: &Palette,
    items: &[(&str, bool)],
) -> Option<usize> {
    let mut clicked = None;
    let rtl = ui.layout().prefer_right_to_left();
    Frame::new()
        .fill(pal.surface_alt)
        .corner_radius(CornerRadius::same(7))
        .inner_margin(Margin::same(3))
        .stroke(Stroke::new(1.0_f32, pal.divider))
        .show(ui, |ui| {
            ui.horizontal(|ui| {
                ui.spacing_mut().item_spacing.x = 3.0;
                ui.spacing_mut().button_padding = Vec2::new(12.0, 4.0);
                if rtl {
                    for (idx, &(label, selected)) in items.iter().enumerate().rev() {
                        if seg_pill(ui, pal, label, selected).clicked() {
                            clicked = Some(idx);
                        }
                    }
                } else {
                    for (idx, &(label, selected)) in items.iter().enumerate() {
                        if seg_pill(ui, pal, label, selected).clicked() {
                            clicked = Some(idx);
                        }
                    }
                }
            });
        });
    clicked
}

fn seg_pill(ui: &mut egui::Ui, pal: &Palette, label: &str, selected: bool) -> egui::Response {
    let text = if selected {
        bold(label, 12.0, pal.ink)
    } else {
        regular(label, 12.0, pal.muted)
    };
    ui.add(
        egui::Button::new(text)
            .fill(if selected {
                pal.surface
            } else {
                Color32::TRANSPARENT
            })
            .stroke(if selected {
                Stroke::new(1.0_f32, pal.divider)
            } else {
                Stroke::NONE
            })
            .corner_radius(CornerRadius::same(5))
            .min_size(Vec2::new(0.0, 24.0)),
    )
}
