use super::*;
use crate::i18n::UiStrings;

pub(super) struct Candidate {
    pub window: WindowIdentity,
    label: String,
    search: String,
    score: i32,
}

impl SharedState {
    /// Re-score on discovery or a rule change, never on pointer movement.
    pub(super) fn set_candidates(&mut self, windows: Vec<WindowIdentity>) {
        let adapters = AdapterRegistry::new();
        let mode = if self.config.binding_mode == BindingMode::CustomProcessRule {
            BindingMode::CustomProcessRule
        } else {
            BindingMode::Auto
        };
        self.candidates = windows
            .into_iter()
            .map(|window| {
                let (kind, score) =
                    adapters.score_all(&window, mode, &self.config.custom_process_rules);
                let label = if score >= 0 {
                    app_kind_label(self.lang(), &kind)
                } else {
                    Path::new(&window.exe_name)
                        .file_stem()
                        .unwrap_or_default()
                        .to_string_lossy()
                        .into_owned()
                };
                let search =
                    format!("{} {} {}", label, window.exe_name, window.title).to_lowercase();
                Candidate {
                    window,
                    label,
                    score,
                    search,
                }
            })
            .collect();
        self.candidates
            .sort_by_key(|item| std::cmp::Reverse(item.score));
    }

    fn background_capture(&mut self) {
        use crate::ui::bridge::BackgroundError::*;
        let result = self
            .bridge
            .as_ref()
            .ok_or(TrayUnavailable)
            .and_then(Win32PlatformBridge::background_capture);
        if let Err(reason) = result {
            let msg = match (self.lang(), reason) {
                (Language::ZhCn, AlwaysOnTop) => "请先取消会议窗口置顶，再转到后台。",
                (Language::EnUs, AlwaysOnTop) => "Turn off Always on Top for the meeting first.",
                (Language::ZhCn, TrayUnavailable) => "系统托盘不可用，请先最小化工作台。",
                (Language::EnUs, TrayUnavailable) => {
                    "System tray unavailable. Minimize the workspace instead."
                }
                (Language::ZhCn, TargetUnavailable) => "请先还原会议窗口并确认采集已开始。",
                (Language::EnUs, TargetUnavailable) => {
                    "Restore the meeting window and start capture first."
                }
                (Language::ZhCn, ReorderFailed) => "无法调整会议窗口层级，采集仍在继续。",
                (Language::EnUs, ReorderFailed) => {
                    "Could not move the meeting behind other windows. Capture continues."
                }
            };
            self.push_toast(msg, true);
            return;
        }
        self.hide_to_tray();
    }

    pub(super) fn open_roi(&mut self) {
        if self.config.capture_mode == CaptureMode::FullPage {
            self.push_toast(
                match self.lang() {
                    Language::ZhCn => "请先将采集模式改为智能或高敏感。",
                    Language::EnUs => "Choose Smart or High Sensitivity to select a region.",
                },
                false,
            );
        } else if !self
            .bridge
            .as_ref()
            .is_some_and(|b| b.show_roi_overlay(self.current_roi))
        {
            self.push_toast(tr(self.lang()).roi_target_minimized_toast, true);
        }
    }

    fn pick_window(&mut self) {
        if let Some(bridge) = &self.bridge {
            self.crosshair_picking = true;
            bridge.start_crosshair_pick();
        }
    }

    fn bind_window(&mut self, win: WindowIdentity) {
        self.pending_confirm = None;
        self.ambiguous_notice = false;
        self.send_cmd(UiCommand::BindWindow(win));
    }
}

impl MeetingCaptureWorkbenchApp {
    pub(super) fn render_workspace(
        &self,
        ui: &mut egui::Ui,
        st: &mut SharedState,
        pal: &Palette,
        s: &UiStrings,
    ) {
        let lang = st.lang();
        let active = matches!(
            st.status,
            CaptureStatus::Capturing
                | CaptureStatus::PausedByUser
                | CaptureStatus::PausedMinimized
                | CaptureStatus::Reconnecting
                | CaptureStatus::ProtectedBlack
                | CaptureStatus::DynamicVideo
        );
        ui.horizontal(|ui| {
            ui.label(bold(s.nav_workspace, 21.0, pal.ink));
            ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                if ghost_button(ui, pal, s.btn_open_folder).clicked() {
                    st.send_cmd(UiCommand::OpenSessionFolder(None));
                }
                if !active {
                    audio_controls::source_picker(ui, st, pal);
                } else if st.recording_mode != AudioMode::Off {
                    ui.label(bold(
                        audio_controls::recording_label(lang, st.recording_mode),
                        12.5,
                        pal.danger,
                    ));
                }
                if active && ghost_button(ui, pal, s.btn_manual_snapshot).clicked() {
                    st.send_cmd(UiCommand::ManualSnapshot);
                }
            });
        });
        ui.add_space(10.0);
        let compact = ui.available_height() < 530.0;
        let suggested = st.pending_confirm.is_none()
            && st.bound_target.is_none()
            && !st.ambiguous_notice
            && st.config.binding_mode != BindingMode::ManualWindow
            && st.candidates.first().is_some_and(|c| c.score >= 0);

        Frame::new()
            .fill(pal.surface)
            .corner_radius(10)
            .inner_margin(Margin::symmetric(18, if compact { 12 } else { 16 }))
            .stroke(Stroke::new(1.0_f32, pal.divider))
            .show(ui, |ui| {
                ui.set_width(ui.available_width());
                if let Some(win) = st.pending_confirm.clone() {
                    ui.label(bold(s.picker_confirm_banner, 15.0, pal.ink));
                    window_title(ui, &win, pal);
                    ui.horizontal_wrapped(|ui| {
                        if primary_shutter_button(ui, s.btn_confirm_and_start, pal.accent_btn)
                            .clicked()
                        {
                            st.pending_confirm = None;
                            st.send_cmd(UiCommand::ConfirmTarget {
                                hwnd: win.hwnd,
                                remember_app: st.remember_confirm_app,
                            });
                        }
                        if ghost_button(ui, pal, s.btn_cancel).clicked() {
                            st.pending_confirm = None;
                            st.send_cmd(UiCommand::CancelTargetConfirm);
                        }
                        ui.checkbox(&mut st.remember_confirm_app, s.picker_remember_app);
                    });
                } else if let Some(target) = st.bound_target.clone() {
                    bound_controls(ui, st, pal, s, &target, active);
                } else {
                    let ready = suggested.then(|| &st.candidates[0]);
                    let headline =
                        ready
                            .map(|item| display_name(&item.window))
                            .unwrap_or(match lang {
                                Language::ZhCn => "选择要采集的窗口",
                                Language::EnUs => "Choose a window to capture",
                            });
                    let detail = ready
                        .map(|item| format!("{}    {}", item.label, dimensions(&item.window)))
                        .unwrap_or_else(|| match lang {
                            Language::ZhCn => "从下方列表选择，或直接点选屏幕上的窗口。".into(),
                            Language::EnUs => {
                                "Choose from the list or pick a window on screen.".into()
                            }
                        });
                    let mut start = false;
                    ui.horizontal(|ui| {
                        slide_mark(ui, pal);
                        ui.add_space(4.0);
                        ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                            start = primary_shutter_button(
                                ui,
                                if suggested {
                                    s.btn_start_capture
                                } else {
                                    s.btn_crosshair_pick
                                },
                                pal.accent_btn,
                            )
                            .clicked();
                            ui.add_space(8.0);
                            ui.with_layout(Layout::top_down(Align::LEFT), |ui| {
                                ui.spacing_mut().item_spacing.y = 4.0;
                                ui.add(egui::Label::new(bold(headline, 16.0, pal.ink)).truncate())
                                    .on_hover_text(headline);
                                ui.add(
                                    egui::Label::new(regular(detail, 13.0, pal.secondary))
                                        .truncate(),
                                );
                            });
                        });
                    });
                    if start {
                        if let Some(item) = ready {
                            st.bind_window(item.window.clone());
                        } else {
                            st.pick_window();
                        }
                    }
                }
            });

        if st.crosshair_picking || st.ambiguous_notice {
            let (text, color) = if st.crosshair_picking {
                (s.picker_crosshair_tip, pal.accent)
            } else {
                (s.picker_ambiguous_banner, pal.amber)
            };
            ui.label(regular(text, 13.0, color));
        }
        if let CaptureStatus::Error(msg) = &st.status {
            ui.add(egui::Label::new(regular(msg, 12.5, pal.danger)).truncate())
                .on_hover_text(msg);
        }
        if !st.recent_slides.is_empty() {
            recent_slides(ui, st, pal, s, compact);
        }
        ui.add_space(if compact { 5.0 } else { 12.0 });
        window_list(ui, st, pal, s, suggested);
    }
}

fn dimensions(win: &WindowIdentity) -> String {
    let [l, t, r, b] = win.rect;
    format!(
        "{} × {}",
        r.saturating_sub(l).max(0),
        b.saturating_sub(t).max(0)
    )
}

fn display_name(win: &WindowIdentity) -> &str {
    if win.title.trim().is_empty() {
        &win.exe_name
    } else {
        &win.title
    }
}

fn window_title(ui: &mut egui::Ui, win: &WindowIdentity, pal: &Palette) {
    let name = display_name(win);
    ui.add(egui::Label::new(bold(name, 16.0, pal.ink)).truncate())
        .on_hover_text(name);
}

fn bound_controls(
    ui: &mut egui::Ui,
    st: &mut SharedState,
    pal: &Palette,
    s: &UiStrings,
    win: &WindowIdentity,
    active: bool,
) {
    let lang = st.lang();
    let paused = matches!(
        st.status,
        CaptureStatus::PausedByUser | CaptureStatus::PausedMinimized
    );
    ui.horizontal(|ui| {
        let (dot, _) = ui.allocate_exact_size(Vec2::splat(14.0), Sense::hover());
        ui.painter()
            .circle_filled(dot.center(), 5.0, pal.status_dot(&st.status));
        ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
            if active {
                ui.label(bold(
                    format_slide_count_badge(lang, st.active_session_slide_count),
                    16.0,
                    pal.ink,
                ));
            }
            ui.with_layout(Layout::left_to_right(Align::Center), |ui| {
                window_title(ui, win, pal)
            });
        });
    });
    let meta = format!(
        "{}    {}    {}    {}",
        dimensions(win),
        capture_mode_label(lang, st.config.capture_mode),
        roi_source_label(lang, st.roi_source),
        status_label(lang, &st.status)
    );
    ui.add(egui::Label::new(regular(&meta, 12.5, pal.secondary)).truncate())
        .on_hover_text(meta);
    ui.add_space(4.0);
    ui.horizontal_wrapped(|ui| {
        let action = if paused {
            s.btn_resume_capture
        } else if active {
            s.btn_pause_capture
        } else {
            s.btn_start_capture
        };
        if primary_shutter_button(ui, action, pal.accent_btn).clicked() {
            st.toggle_capture_action();
        }
        if active && subtle_danger_button(ui, pal, s.btn_stop_capture).clicked() {
            st.send_cmd(UiCommand::StopCapture);
        }
        if matches!(
            st.status,
            CaptureStatus::Capturing | CaptureStatus::DynamicVideo
        ) {
            let (label, tip) = match lang {
                Language::ZhCn => (
                    "后台采集",
                    "工作台收起到托盘，会议窗口放到其他窗口后面，继续采集。",
                ),
                Language::EnUs => (
                    "Background",
                    "Send the meeting behind other windows and keep capturing from the tray.",
                ),
            };
            if ui
                .add(ghost_btn_widget(pal, label))
                .on_hover_text(tip)
                .clicked()
            {
                st.background_capture();
            }
        }
        let full = st.config.capture_mode == CaptureMode::FullPage;
        let available = !win.is_minimized
            && !matches!(
                st.status,
                CaptureStatus::PausedMinimized | CaptureStatus::Reconnecting
            );
        let tip = if full {
            match lang {
                Language::ZhCn => "智能和高敏感模式支持框选区域。",
                Language::EnUs => "Use Smart or High Sensitivity to select a region.",
            }
        } else {
            s.roi_target_minimized_toast
        };
        if ui
            .add_enabled(!full && available, ghost_btn_widget(pal, s.btn_select_roi))
            .on_disabled_hover_text(tip)
            .clicked()
        {
            st.open_roi();
        }
        if st.roi_source == RoiSource::Manual && ghost_button(ui, pal, s.btn_reset_roi).clicked() {
            st.send_cmd(UiCommand::ResetRoiToAuto);
        }
        bar_controls::quick_picker(ui, st, pal);
    });
}

pub(super) fn slide_mark(ui: &mut egui::Ui, pal: &Palette) {
    let (r, _) = ui.allocate_exact_size(Vec2::new(58., 48.), Sense::hover());
    let p = ui.painter();
    let c = r.center();
    let frame = Rect::from_center_size(c, Vec2::new(40., 28.));
    p.rect_filled(frame, 4, pal.accent_soft);
    let stroke = Stroke::new(1.8_f32, pal.accent);
    for x in [-1., 1.] {
        for y in [-1., 1.] {
            let pos = c + Vec2::new(x * 26., y * 20.);
            p.line_segment([pos, pos - Vec2::new(x * 8., 0.)], stroke);
            p.line_segment([pos, pos - Vec2::new(0., y * 8.)], stroke);
        }
    }
    for (i, width) in [19., 28., 23.].into_iter().enumerate() {
        let a = c + Vec2::new(-14., i as f32 * 6. - 7.);
        p.rect_filled(
            Rect::from_min_size(a, Vec2::new(width, 2.5)),
            1,
            if i == 0 {
                pal.accent
            } else {
                pal.accent.gamma_multiply(0.55)
            },
        );
    }
}

fn recent_slides(
    ui: &mut egui::Ui,
    st: &mut SharedState,
    pal: &Palette,
    s: &UiStrings,
    compact: bool,
) {
    ui.add_space(if compact { 3.0 } else { 9.0 });
    ui.horizontal(|ui| {
        ui.label(bold(s.recent_slides_title, 14.0, pal.ink));
        ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
            if quiet_link_button(ui, s.view_all_in_gallery, pal.accent, pal.ink).clicked() {
                st.active_tab = WorkbenchTab::Gallery;
                if let Some(sid) = st.recent_session_id.clone() {
                    st.load_session_slides(&sid);
                }
                st.send_cmd(UiCommand::RequestGalleryRefresh(None));
            }
        });
    });
    let (Some(dir), Some(sid)) = (&st.recent_session_dir, &st.recent_session_id) else {
        return;
    };
    let mut clicked = None;
    let h = if compact { 61.0 } else { 88.0 };
    ScrollArea::horizontal()
        .id_salt(("mc_contact_strip", sid))
        .show(ui, |ui| {
            ui.horizontal(|ui| {
                for slide in &st.recent_slides {
                    let (r, resp) =
                        ui.allocate_exact_size(Vec2::new(h * 16. / 9., h), Sense::click());
                    if !ui.is_rect_visible(r) {
                        continue;
                    }
                    ui.painter().rect_filled(r, 5, pal.mat);
                    if let Some(tex) = st.thumb_textures.get_or_load_for_session(
                        ui.ctx(),
                        sid,
                        slide.slide_id,
                        &dir.join("thumbnails").join(&slide.thumbnail_filename),
                        &dir.join("slides").join(&slide.filename),
                        &mut st.thumb_byte_cache,
                    ) {
                        let size = fit_size_in_box(tex.size_vec2(), r.size());
                        egui::Image::new((tex.id(), size))
                            .corner_radius(5)
                            .paint_at(ui, Rect::from_center_size(r.center(), size));
                    }
                    ui.painter().rect_stroke(
                        r,
                        5,
                        Stroke::new(
                            1.0_f32,
                            if resp.hovered() || resp.has_focus() {
                                pal.accent
                            } else {
                                pal.divider
                            },
                        ),
                        egui::StrokeKind::Inside,
                    );
                    let chip = Rect::from_min_size(
                        r.left_bottom() + Vec2::new(5., -22.),
                        Vec2::new(34., 17.),
                    );
                    ui.painter()
                        .rect_filled(chip, 4, Color32::from_black_alpha(172));
                    ui.painter().text(
                        chip.center(),
                        egui::Align2::CENTER_CENTER,
                        slide.index.to_string(),
                        egui::FontId::proportional(11.),
                        Color32::WHITE,
                    );
                    if resp.clicked() {
                        clicked = Some(slide.slide_id);
                    }
                }
            });
        });
    if let Some(id) = clicked {
        let sid = sid.clone();
        if st.load_session_slides(&sid) && st.displayed_slides.iter().any(|x| x.slide_id == id) {
            st.open_lightbox_for_slide(id);
        }
    }
}

fn window_list(
    ui: &mut egui::Ui,
    st: &mut SharedState,
    pal: &Palette,
    s: &UiStrings,
    suggested: bool,
) {
    let lang = st.lang();
    ui.horizontal(|ui| {
        ui.label(bold(s.picker_section_title, 14.0, pal.ink));
        ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
            if (suggested || st.bound_target.is_some() || st.pending_confirm.is_some())
                && ghost_button(ui, pal, s.btn_crosshair_pick).clicked()
            {
                st.pick_window();
            }
            if ghost_button(ui, pal, s.btn_refresh_windows).clicked() {
                st.send_cmd(UiCommand::RequestWindowList);
            }
            let width = (ui.available_width() - 24.).clamp(100., 240.);
            ui.add(
                egui::TextEdit::singleline(&mut st.window_filter)
                    .desired_width(width)
                    .margin(Margin::symmetric(10, 7))
                    .hint_text(match lang {
                        Language::ZhCn => "搜索应用或窗口标题",
                        Language::EnUs => "Search apps and titles",
                    }),
            );
        });
    });
    let query = st.window_filter.trim().to_lowercase();
    let filtering = !query.is_empty();
    let matches: Vec<_> = st
        .candidates
        .iter()
        .enumerate()
        .filter(|(i, item)| !(*i == 0 && suggested && !filtering) && item.search.contains(&query))
        .map(|(_, item)| item)
        .collect();
    let split = matches.partition_point(|item| item.score >= 0);
    let (meetings, others) = matches.split_at(split);
    let mut clicked = None;
    let current = st.bound_target.as_ref().map(|win| win.hwnd);
    ScrollArea::vertical()
        .id_salt("window_list")
        .auto_shrink([false, false])
        .show(ui, |ui| {
            ui.spacing_mut().item_spacing.y = 2.0;
            if matches.is_empty() {
                ui.add_space(18.0);
                ui.vertical_centered(|ui| {
                    let hint = match (filtering, lang) {
                        (true, Language::ZhCn) => "没有匹配的窗口",
                        (true, Language::EnUs) => "No matching windows",
                        (false, _) if suggested => return,
                        _ => s.picker_empty_hint,
                    };
                    ui.label(regular(hint, 13.0, pal.muted));
                    if filtering
                        && quiet_link_button(
                            ui,
                            if lang == Language::ZhCn {
                                "清除搜索"
                            } else {
                                "Clear search"
                            },
                            pal.accent,
                            pal.ink,
                        )
                        .clicked()
                    {
                        st.window_filter.clear();
                    }
                });
                return;
            }
            if !meetings.is_empty() {
                ui.label(regular(s.picker_meeting_group, 12.0, pal.muted));
                for item in meetings {
                    if window_row(ui, pal, item, current, s) {
                        clicked = Some(item.window.clone());
                    }
                }
            }
            if !others.is_empty() {
                let can_fold = !meetings.is_empty() && !filtering;
                let expanded = !can_fold || st.show_other_windows.unwrap_or(false);
                if can_fold
                    && collapsible_section_toggle(
                        ui,
                        pal,
                        expanded,
                        &format!("{} ({})", s.picker_other_group, others.len()),
                    )
                {
                    st.show_other_windows = Some(!expanded);
                }
                if expanded {
                    for item in others {
                        if window_row(ui, pal, item, current, s) {
                            clicked = Some(item.window.clone());
                        }
                    }
                }
            }
        });
    if let Some(win) = clicked {
        st.bind_window(win);
    }
}

fn window_row(
    ui: &mut egui::Ui,
    pal: &Palette,
    item: &Candidate,
    current: Option<isize>,
    s: &UiStrings,
) -> bool {
    let selected = current == Some(item.window.hwnd);
    let w = ui.available_width();
    let (r, resp) = ui.allocate_exact_size(
        Vec2::new(w, 46.),
        if selected {
            Sense::hover()
        } else {
            Sense::click()
        },
    );
    if !ui.is_rect_visible(r) {
        return false;
    }
    let p = ui.painter();
    let highlighted = resp.hovered() || resp.has_focus();
    if selected || highlighted {
        p.rect_filled(
            r,
            6,
            if selected {
                pal.accent_soft
            } else {
                pal.surface
            },
        );
    }
    if resp.has_focus() {
        p.rect_stroke(
            r,
            6,
            Stroke::new(1.0_f32, pal.accent),
            egui::StrokeKind::Inside,
        );
    } else {
        p.hline(r.x_range(), r.bottom(), Stroke::new(1.0_f32, pal.divider));
    }
    let pos = |x| Pos2::new(r.left() + x, r.center().y);
    let app_w = (w * 0.21).clamp(95., 165.);
    let app = Rect::from_center_size(pos(18.), Vec2::new(16., 13.));
    let icon = if item.score >= 0 || selected {
        pal.accent
    } else {
        pal.muted
    };
    p.rect_stroke(app, 2, Stroke::new(1.3_f32, icon), egui::StrokeKind::Middle);
    p.hline(app.x_range(), app.top() + 4., Stroke::new(1.0_f32, icon));
    let column = |text: &str, start: f32, width: f32, color: Color32| {
        let mut job = egui::text::LayoutJob::simple_singleline(
            text.to_owned(),
            egui::FontId::proportional(13.),
            color,
        );
        job.wrap.max_width = width.max(1.);
        job.wrap.max_rows = 1;
        job.wrap.break_anywhere = true;
        let galley = p.layout_job(job);
        p.galley(
            pos(start) - Vec2::new(0., galley.size().y * 0.5),
            galley,
            color,
        );
    };
    column(&item.label, 37., app_w - 12., pal.secondary);
    column(
        display_name(&item.window),
        37. + app_w,
        w - app_w - 222.,
        pal.ink,
    );
    p.text(
        pos(w - 90.),
        egui::Align2::RIGHT_CENTER,
        dimensions(&item.window),
        egui::FontId::proportional(12.),
        pal.muted,
    );
    p.text(
        pos(w - 10.),
        egui::Align2::RIGHT_CENTER,
        if selected {
            s.target_label
        } else {
            s.picker_btn_bind
        },
        egui::FontId::proportional(12.5),
        pal.accent,
    );
    resp.widget_info(|| {
        egui::WidgetInfo::labeled(
            egui::WidgetType::Button,
            !selected,
            display_name(&item.window),
        )
    });
    let clicked = !selected && resp.clicked();
    resp.on_hover_text(format!(
        "{}\n{}",
        display_name(&item.window),
        item.window.exe_name
    ));
    clicked
}
