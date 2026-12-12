use super::*;

impl MeetingCaptureWorkbenchApp {
    pub(super) fn render_shell(
        &self,
        ctx: &egui::Context,
        pal: &Palette,
        s: &crate::i18n::UiStrings,
        lang: Language,
    ) {
        let rail = egui::SidePanel::left("mc_rail")
            .resizable(false)
            .exact_width(188.0)
            .show_separator_line(false)
            .frame(
                Frame::new()
                    .fill(pal.rail)
                    .inner_margin(Margin::symmetric(12, 18)),
            )
            .show(ctx, |ui| {
                let mut st = self.state.borrow_mut();
                ui.horizontal(|ui| {
                    ui.image((self.logo_texture.id(), Vec2::splat(32.0)));
                    ui.label(bold(s.app_name, 14.5, pal.ink));
                });
                ui.add_space(20.0);
                let count: usize = st.sessions.iter().map(|sess| sess.slide_count).sum();
                for (tab, label) in [
                    (WorkbenchTab::Workspace, s.nav_workspace),
                    (WorkbenchTab::Gallery, s.nav_gallery),
                    (WorkbenchTab::Settings, s.nav_settings),
                ] {
                    let dot = match tab {
                        WorkbenchTab::Workspace if !matches!(st.status, CaptureStatus::Idle) => {
                            Some(pal.status_dot(&st.status))
                        }
                        WorkbenchTab::Settings if st.settings_dirty => Some(pal.amber),
                        _ => None,
                    };
                    let badge =
                        (tab == WorkbenchTab::Gallery && count > 0).then(|| count.to_string());
                    if rail_nav_item(
                        ui,
                        pal,
                        tab,
                        label,
                        dot,
                        badge.as_deref(),
                        st.active_tab == tab,
                    ) {
                        st.active_tab = tab;
                        st.pending_delete = None;
                        match tab {
                            WorkbenchTab::Workspace => st.send_cmd(UiCommand::RequestWindowList),
                            WorkbenchTab::Gallery => {
                                st.send_cmd(UiCommand::RequestGalleryRefresh(None))
                            }
                            WorkbenchTab::Settings if !st.settings_dirty => {
                                st.draft_config = st.config.clone()
                            }
                            _ => {}
                        }
                    }
                }
                ui.with_layout(Layout::bottom_up(Align::LEFT), |ui| {
                    ui.horizontal(|ui| {
                        if quiet_link_button(ui, s.nav_hide_to_tray, pal.secondary, pal.accent)
                            .clicked()
                        {
                            st.hide_to_tray();
                        }
                        ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                            if quiet_link_button(ui, s.nav_quit, pal.muted, pal.danger).clicked() {
                                st.request_quit();
                            }
                        });
                    });
                    ui.horizontal(|ui| {
                        let (language, label) = match lang {
                            Language::ZhCn => (Language::EnUs, "English"),
                            Language::EnUs => (Language::ZhCn, "简体中文"),
                        };
                        if quiet_link_button(ui, label, pal.secondary, pal.accent).clicked() {
                            st.apply_appearance_only(Some(language), None);
                        }
                        ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                            let theme = if pal.dark {
                                UiTheme::Light
                            } else {
                                UiTheme::Dark
                            };
                            if quiet_link_button(
                                ui,
                                theme_label(lang, theme),
                                pal.secondary,
                                pal.accent,
                            )
                            .clicked()
                            {
                                st.apply_appearance_only(None, Some(theme));
                            }
                        });
                    });
                    ui.add_space(3.0);
                    hairline(ui, pal.divider);
                });
            });
        let edge = rail.response.rect;
        ctx.layer_painter(rail.response.layer_id).vline(
            edge.right() - 0.5,
            edge.y_range(),
            Stroke::new(1.0_f32, pal.divider),
        );

        egui::TopBottomPanel::bottom("mc_statusbar")
            .exact_height(34.0)
            .show_separator_line(false)
            .frame(
                Frame::new()
                    .fill(pal.canvas)
                    .inner_margin(Margin::symmetric(24, 0)),
            )
            .show(ctx, |ui| {
                let st = self.state.borrow();
                let edge = ui.max_rect().expand2(Vec2::new(24.0, 0.0));
                ui.painter().hline(
                    edge.x_range(),
                    edge.top(),
                    Stroke::new(1.0_f32, pal.divider),
                );
                ui.with_layout(Layout::left_to_right(Align::Center), |ui| {
                    let (r, _) = ui.allocate_exact_size(Vec2::splat(8.0), Sense::hover());
                    ui.painter()
                        .circle_filled(r.center(), 3.5, pal.status_dot(&st.status));
                    ui.add(
                        egui::Label::new(regular(
                            status_label(lang, &st.status),
                            12.0,
                            pal.secondary,
                        ))
                        .truncate(),
                    );
                    ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                        let key_label = if st.hotkey_registered {
                            s.btn_manual_snapshot
                        } else {
                            s.hotkey_conflict_badge
                        };
                        let color = if st.hotkey_registered {
                            pal.muted
                        } else {
                            pal.amber
                        };
                        ui.label(regular(
                            format!("{key_label}  {}", st.config.hotkey),
                            12.0,
                            color,
                        ));
                        if st.recording_mode != AudioMode::Off
                            && st.active_tab != WorkbenchTab::Workspace
                        {
                            ui.add(
                                egui::Label::new(bold(
                                    audio_controls::recording_label(lang, st.recording_mode),
                                    12.,
                                    pal.danger,
                                ))
                                .truncate(),
                            );
                        } else if st.capabilities.active_gpu_backend
                            != crate::ActiveGpuBackend::None
                        {
                            ui.with_layout(Layout::left_to_right(Align::Center), |ui| {
                                ui.add_space(10.0);
                                ui.add(
                                    egui::Label::new(regular(
                                        active_gpu_label(lang, st.capabilities.active_gpu_backend),
                                        12.0,
                                        pal.muted,
                                    ))
                                    .truncate(),
                                );
                            });
                        }
                    });
                });
            });
    }
}
