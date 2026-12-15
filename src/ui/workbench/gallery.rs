use super::*;
use crate::i18n::UiStrings;

pub(super) enum DeleteRequest {
    Slides { session: String, ids: Vec<u64> },
    Session(SessionSummary),
}

pub(super) fn conflict_hint(lang: Language) -> &'static str {
    match lang {
        Language::ZhCn => "发现同一场会议的多个副本。请把备份移出 sessions 目录，再点刷新。",
        Language::EnUs => {
            "Multiple copies of a meeting found. Move backups out of the sessions folder, then refresh."
        }
    }
}

impl MeetingCaptureWorkbenchApp {
    pub(super) fn render_gallery(
        &self,
        ui: &mut egui::Ui,
        st: &mut SharedState,
        pal: &Palette,
        s: &UiStrings,
        actions: &mut PendingActions,
    ) {
        ui.horizontal(|ui| {
            ui.label(bold(s.nav_gallery, 21.0, pal.ink));
            ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                if st.sessions.is_empty() {
                    refresh_button(ui, st, pal, s);
                } else if st.library.loading_selection().is_none() {
                    export_controls(ui, st, pal, s, actions);
                }
            });
        });
        ui.add_space(8.0);
        if st.sessions.is_empty() {
            empty_gallery(ui, st, pal, s.gallery_no_sessions);
            return;
        }
        ui.horizontal_wrapped(|ui| {
            refresh_button(ui, st, pal, s);
            if st.library.loading_selection().is_none() && !st.displayed_slides.is_empty() {
                slide_controls(ui, st, pal, s, actions);
            }
        });
        ui.add_space(6.0);
        hairline(ui, pal.divider);
        ui.add_space(6.0);
        let width = ui.available_width();
        let height = ui.available_height();
        let side = (width * 0.28).clamp(192., 284.);
        let gap = 16.0;
        ui.horizontal_top(|ui| {
            ui.spacing_mut().item_spacing.x = gap;
            ui.allocate_ui_with_layout(
                Vec2::new(side, height),
                Layout::top_down(Align::LEFT),
                |ui| {
                    ui.set_width(side);
                    session_list(ui, st, pal, s);
                },
            );
            ui.allocate_ui_with_layout(
                Vec2::new(width - side - gap, height),
                Layout::top_down(Align::LEFT),
                |ui| {
                    ui.spacing_mut().item_spacing = Vec2::new(8., 10.);
                    if st.library.loading_selection().is_some() {
                        ui.vertical_centered(|ui| {
                            ui.add_space((height * 0.4).max(0.));
                            ui.spinner();
                        });
                        return;
                    }
                    let show_audio = st.player.is_some() && !st.lightbox.open;
                    if st.displayed_slides.is_empty() {
                        if show_audio {
                            audio_controls::recording_only(ui, st, pal);
                        } else if st.selected_session_id.is_none()
                            && !st.library.conflicts.is_empty()
                        {
                            ui.label(regular(conflict_hint(st.lang()), 14., pal.secondary));
                        } else {
                            empty_gallery(ui, st, pal, s.gallery_no_slides);
                        }
                        return;
                    }
                    let content = height - if st.player.is_some() { 42.0 } else { 0.0 };
                    let preview_h = ((content - 10.) * 0.57).min(content - 156.).max(120.);
                    preview_pane(ui, st, pal, preview_h);
                    if show_audio {
                        audio_controls::transport(ui, st, pal);
                    }
                    slide_grid(ui, st, pal);
                },
            );
        });
    }

    pub(super) fn confirm_deletion(&self, ctx: &egui::Context, pal: &Palette) {
        let mut st = self.state.borrow_mut();
        let Some(req) = &st.pending_delete else {
            return;
        };
        let lang = st.lang();
        let s = tr(lang);
        let (name, count) = match req {
            DeleteRequest::Session(session) => (Some(&session.meeting_name), session.slide_count),
            DeleteRequest::Slides { ids, .. } => (None, ids.len()),
        };
        let has_recording =
            matches!(req,DeleteRequest::Session(session) if session.audio_duration_ms > 0);
        let title = match (lang, name) {
            (Language::ZhCn, Some(_)) if count == 0 && has_recording => {
                "永久删除这场会议的录音？".to_owned()
            }
            (Language::EnUs, Some(_)) if count == 0 && has_recording => {
                "Permanently delete this recording?".to_owned()
            }
            (Language::ZhCn, Some(_)) if count == 0 => "删除这条空记录？".to_owned(),
            (Language::EnUs, Some(_)) if count == 0 => "Delete this empty session?".to_owned(),
            (Language::ZhCn, Some(_)) if has_recording => {
                format!("永久删除这场会议的录音和 {count} 页截图？")
            }
            (Language::EnUs, Some(_)) if has_recording => {
                format!("Delete this recording and all {count} slides?")
            }
            (Language::ZhCn, Some(_)) => format!("删除这场会议和全部 {count} 页截图？"),
            (Language::EnUs, Some(_)) => format!("Delete this session and all {count} slides?"),
            (Language::ZhCn, None) => format!("永久删除 {count} 页截图？"),
            (Language::EnUs, None) => format!(
                "Permanently delete {}?",
                format_slide_count_badge(lang, count)
            ),
        };
        let mut confirmed = false;
        let mut cancel = false;
        let modal = egui::Modal::new(egui::Id::new("delete_slides"))
            .frame(
                Frame::new()
                    .fill(pal.surface)
                    .corner_radius(10)
                    .inner_margin(20)
                    .stroke(Stroke::new(1.0_f32, pal.divider)),
            )
            .show(ctx, |ui| {
                ui.set_width(338.);
                ui.label(bold(title, 16., pal.ink));
                if let Some(name) = name {
                    ui.add(egui::Label::new(regular(name, 13., pal.secondary)).truncate())
                        .on_hover_text(name);
                }
                ui.add_space(12.);
                ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                    confirmed = subtle_danger_button(ui, pal, s.gallery_btn_confirm_delete_session)
                        .clicked();
                    cancel = ghost_button(ui, pal, s.btn_cancel).clicked();
                });
            });
        if confirmed {
            if let Some(request) = st.pending_delete.take() {
                if matches!(&request, DeleteRequest::Session(summary) if Some(&summary.session_id) == st.selected_session_id.as_ref())
                {
                    st.stop_playback();
                }
                st.send_cmd(match request {
                    DeleteRequest::Slides { session, ids } => UiCommand::DeleteSlides {
                        session_id: session,
                        slide_ids: ids,
                    },
                    DeleteRequest::Session(summary) => UiCommand::DeleteSession {
                        session_id: summary.session_id,
                    },
                });
            }
        } else if cancel || modal.should_close() {
            st.pending_delete = None;
        }
    }
}

fn refresh_button(ui: &mut egui::Ui, st: &mut SharedState, pal: &Palette, s: &UiStrings) {
    if ghost_button(ui, pal, s.gallery_btn_refresh).clicked() {
        st.thumb_textures.clear();
        st.preview.clear();
        st.force_reload_gallery = true;
        st.send_cmd(UiCommand::RequestGalleryRefresh(None));
    }
}

fn empty_gallery(ui: &mut egui::Ui, st: &mut SharedState, pal: &Palette, label: &str) {
    ui.vertical_centered(|ui| {
        ui.add_space(((ui.available_height() - 134.) * 0.44).max(0.));
        workspace::slide_mark(ui, pal);
        ui.add_space(5.);
        ui.label(bold(label, 16., pal.secondary));
        ui.add_space(4.);
        let go = match st.lang() {
            Language::ZhCn => "选择窗口",
            Language::EnUs => "Choose a window",
        };
        if ghost_button(ui, pal, go).clicked() {
            st.active_tab = WorkbenchTab::Workspace;
            st.send_cmd(UiCommand::RequestWindowList);
        }
    });
}

fn export_controls(
    ui: &mut egui::Ui,
    st: &mut SharedState,
    pal: &Palette,
    s: &UiStrings,
    actions: &mut PendingActions,
) {
    let layout = if st.a4_fit {
        PdfLayoutMode::A4Fit
    } else {
        PdfLayoutMode::OriginalAspect
    };
    let has_slides = !st.displayed_slides.is_empty();
    let merge = st
        .sessions
        .iter()
        .filter(|x| x.slide_count > 0)
        .nth(1)
        .is_some();
    if !has_slides && !merge {
        return;
    }
    if let Some(sid) = &st.selected_session_id
        && has_slides
    {
        if primary_shutter_button(ui, s.gallery_btn_export_pdf, pal.accent_btn).clicked() {
            actions.export_pdf = Some(DeferredPdfExport {
                session_ids: vec![sid.clone()],
                slide_ids: (!st.selected_slide_ids.is_empty())
                    .then(|| st.selected_slide_ids.iter().copied().collect()),
                layout,
            });
        }
        if ghost_button(ui, pal, s.gallery_btn_export_images).clicked() {
            actions.export_images =
                Some((sid.clone(), st.selected_slide_ids.iter().copied().collect()));
        }
    }
    if merge && ghost_button(ui, pal, s.gallery_btn_merge_pdf).clicked() {
        let mut sessions: Vec<_> = st.sessions.iter().filter(|x| x.slide_count > 0).collect();
        if sessions
            .iter()
            .any(|s| st.library.conflicts.contains(&s.session_id))
        {
            st.push_toast(conflict_hint(st.lang()), true);
            return;
        }
        sessions.sort_by_key(|x| (&x.start_time_utc, &x.session_id));
        actions.export_pdf = Some(DeferredPdfExport {
            session_ids: sessions.iter().map(|x| x.session_id.clone()).collect(),
            slide_ids: None,
            layout,
        });
    }
    toggle_row(ui, pal, s.gallery_chk_a4_fit, &mut st.a4_fit);
}

fn slide_controls(
    ui: &mut egui::Ui,
    st: &mut SharedState,
    pal: &Palette,
    s: &UiStrings,
    actions: &mut PendingActions,
) {
    if ghost_button(
        ui,
        pal,
        if st.sort_ascending {
            s.gallery_sort_asc
        } else {
            s.gallery_sort_desc
        },
    )
    .clicked()
    {
        st.sort_ascending = !st.sort_ascending;
        st.apply_sort();
    }
    let count = st.selected_slide_ids.len();
    let all = count == st.displayed_slides.len();
    if ghost_button(
        ui,
        pal,
        if all {
            s.gallery_clear_selection
        } else {
            s.gallery_select_all
        },
    )
    .clicked()
    {
        if all {
            st.selected_slide_ids.clear();
        } else {
            st.selected_slide_ids = st.displayed_slides.iter().map(|x| x.slide_id).collect();
        }
    }
    if let (Some(dir), Some(slide)) = (&st.selected_session_dir, st.preview_slide()) {
        if ghost_button(ui, pal, s.gallery_btn_copy).clicked() {
            actions.copy_path = Some(dir.join("slides").join(&slide.filename));
        }
        if ghost_button(ui, pal, s.gallery_btn_open_orig).clicked() {
            actions.open_orig = Some(dir.join("slides").join(&slide.filename));
        }
    }
    let label = if count == 0 {
        s.gallery_btn_delete.to_owned()
    } else {
        format!("{} ({count})", s.gallery_btn_delete)
    };
    if subtle_danger_button(ui, pal, &label).clicked()
        && let Some(session) = &st.selected_session_id
    {
        let ids: Vec<u64> = if count > 0 {
            st.selected_slide_ids.iter().copied().collect()
        } else {
            st.preview_slide_id.into_iter().collect()
        };
        if !ids.is_empty() {
            st.pending_delete = Some(DeleteRequest::Slides {
                session: session.clone(),
                ids,
            });
        }
    }
}

fn session_list(ui: &mut egui::Ui, st: &mut SharedState, pal: &Palette, s: &UiStrings) {
    let lang = st.lang();
    ui.horizontal(|ui| {
        ui.label(bold(s.gallery_sessions_title, 14., pal.ink));
        if st.sessions.iter().any(|x| {
            x.slide_count == 0
                && x.audio_duration_ms == 0
                && x.status != SessionLifecycleStatus::Active
        }) {
            ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                if inline_action_link(
                    ui,
                    s.gallery_btn_clean_empty,
                    12.,
                    pal.secondary,
                    pal.danger,
                    false,
                )
                .clicked()
                {
                    st.send_cmd(UiCommand::CleanEmptySessions);
                }
            });
        }
    });
    let mut pick = None;
    ui.spacing_mut().item_spacing.y = 5.;
    ScrollArea::vertical()
        .id_salt("sessions")
        .auto_shrink([false, false])
        .show_rows(ui, 64., st.sessions.len(), |ui, range| {
            for session in &st.sessions[range] {
                let conflict = st.library.conflicts.contains(&session.session_id);
                let selected = st
                    .library
                    .loading_selection()
                    .or(st.selected_session_id.as_deref())
                    == Some(&session.session_id);
                let (r, _) =
                    ui.allocate_exact_size(Vec2::new(ui.available_width(), 64.), Sense::hover());
                let can_delete = !conflict && session.status != SessionLifecycleStatus::Active;
                let del =
                    Rect::from_min_max(r.right_bottom() - Vec2::new(58., 30.), r.right_bottom());
                let id = ui.id().with(&session.dir_name);
                let click = ui.interact(r, id, Sense::click());
                let delete =
                    can_delete.then(|| ui.interact(del, id.with("delete"), Sense::click()));
                let over_delete = delete.as_ref().is_some_and(|x| x.hovered());
                let p = ui.painter();
                if selected || click.hovered() || over_delete {
                    p.rect_filled(
                        r,
                        7,
                        if selected {
                            pal.accent_soft
                        } else {
                            pal.surface
                        },
                    );
                }
                if click.has_focus() {
                    p.rect_stroke(
                        r,
                        7,
                        Stroke::new(1.0_f32, pal.accent),
                        egui::StrokeKind::Inside,
                    );
                }
                let title_y = r.top() + 19.;
                let badge = if session.audio_duration_ms > 0 {
                    let duration = audio_controls::format_time(session.audio_duration_ms);
                    if session.slide_count == 0 {
                        duration
                    } else {
                        format!(
                            "{} · {duration}",
                            format_slide_count_badge(lang, session.slide_count)
                        )
                    }
                } else {
                    format_slide_count_badge(lang, session.slide_count)
                };
                let badge_rect = p.text(
                    Pos2::new(r.right() - 10., title_y),
                    egui::Align2::RIGHT_CENTER,
                    badge,
                    egui::FontId::proportional(12.),
                    if selected { pal.accent } else { pal.muted },
                );
                let mut job = egui::text::LayoutJob::simple_singleline(
                    session.meeting_name.clone(),
                    egui::FontId::new(13.5, FontFamily::Name(BOLD_FAMILY.into())),
                    pal.ink,
                );
                job.wrap.max_width = (badge_rect.left() - r.left() - 19.).max(10.);
                job.wrap.max_rows = 1;
                job.wrap.break_anywhere = true;
                let title = p.layout_job(job);
                p.galley(
                    Pos2::new(r.left() + 10., title_y - title.size().y * 0.5),
                    title,
                    pal.ink,
                );
                let ts = format_utc_rfc3339_local(&session.start_time_utc);
                let time: String = ts.chars().take(16).collect();
                let meta_y = r.bottom() - 17.;
                p.text(
                    Pos2::new(r.left() + 10., meta_y),
                    egui::Align2::LEFT_CENTER,
                    time,
                    egui::FontId::proportional(11.5),
                    pal.secondary,
                );
                let action = if conflict {
                    match lang {
                        Language::ZhCn => "重复副本",
                        Language::EnUs => "Duplicate",
                    }
                } else if can_delete {
                    s.gallery_btn_delete_session
                } else {
                    session_status_label(lang, session.status)
                };
                p.text(
                    Pos2::new(r.right() - 10., meta_y),
                    egui::Align2::RIGHT_CENTER,
                    action,
                    egui::FontId::proportional(11.5),
                    if conflict {
                        pal.amber
                    } else if !can_delete {
                        pal.live
                    } else if over_delete {
                        pal.danger
                    } else {
                        pal.muted
                    },
                );
                if let Some(delete) = delete {
                    delete.widget_info(|| {
                        egui::WidgetInfo::labeled(
                            egui::WidgetType::Button,
                            true,
                            s.gallery_btn_delete_session,
                        )
                    });
                    if delete.has_focus() {
                        p.rect_stroke(
                            del,
                            4,
                            Stroke::new(1.0_f32, pal.danger),
                            egui::StrokeKind::Inside,
                        );
                    }
                    if delete.clicked() {
                        st.pending_delete = Some(DeleteRequest::Session(session.clone()));
                        continue;
                    }
                }
                if click.clicked() && !over_delete && !selected {
                    pick = Some(session.session_id.clone());
                }
                click.on_hover_text(if conflict {
                    format!("{}\n{}", session.dir_name, conflict_hint(lang))
                } else {
                    format!(
                        "{}\n{}  {}",
                        session.meeting_name,
                        ts,
                        session_status_label(lang, session.status)
                    )
                });
            }
        });
    if let Some(id) = pick {
        st.load_session_slides(&id);
    }
}

fn preview_pane(ui: &mut egui::Ui, st: &mut SharedState, pal: &Palette, height: f32) {
    st.ensure_preview_texture();
    let (area, _) = ui.allocate_exact_size(Vec2::new(ui.available_width(), height), Sense::hover());
    let p = ui.painter();
    p.rect_filled(area, 8, pal.mat);
    let lang = st.lang();
    let Some(slide) = st.preview_slide() else {
        return;
    };
    let id = slide.slide_id;
    let top = area.left_top() + Vec2::new(12., 17.);
    let time = format_utc_rfc3339_local(&slide.captured_at_utc);
    let name = match lang {
        Language::ZhCn => format!("第 {} 页", slide.index),
        Language::EnUs => format!("Slide {}", slide.index),
    };
    let meta = format!(
        "{name}    {} × {}    {}",
        slide.width,
        slide.height,
        time.split_whitespace().nth(1).unwrap_or("")
    );
    let meta_r = p.text(
        top,
        egui::Align2::LEFT_CENTER,
        meta,
        egui::FontId::proportional(12.),
        pal.secondary,
    );
    ui.interact(meta_r, ui.id().with("slide_metadata"), Sense::hover())
        .on_hover_text(format_slide_meta(lang, slide));
    let canvas = Rect::from_min_max(
        area.left_top() + Vec2::new(10., 33.),
        area.right_bottom() - Vec2::splat(10.),
    );
    if let Some(tex) = st.preview.texture() {
        let size = fit_size_in_box(tex.size_vec2(), canvas.size()).min(tex.size_vec2());
        let r = Rect::from_center_size(canvas.center(), size);
        egui::Image::new((tex.id(), size)).paint_at(ui, r);
        let view = ui
            .interact(r, ui.id().with("preview"), Sense::click())
            .on_hover_cursor(egui::CursorIcon::ZoomIn);
        let label = match lang {
            Language::ZhCn => "查看大图",
            Language::EnUs => "Full view",
        };
        let link = p.text(
            Pos2::new(area.right() - 12., top.y),
            egui::Align2::RIGHT_CENTER,
            label,
            egui::FontId::proportional(12.5),
            pal.accent,
        );
        if view.clicked()
            || ui
                .interact(link.expand(3.), ui.id().with("view_full"), Sense::click())
                .clicked()
        {
            st.open_lightbox_for_slide(id);
        }
    } else {
        let text = match (st.preview.loading(), lang) {
            (true, Language::ZhCn) => "加载中…",
            (true, Language::EnUs) => "Loading…",
            (_, Language::ZhCn) => "无法读取原图，请刷新后重试。",
            (_, Language::EnUs) => "Could not load the image. Refresh to retry.",
        };
        p.text(
            canvas.center(),
            egui::Align2::CENTER_CENTER,
            text,
            egui::FontId::proportional(13.),
            pal.muted,
        );
    }
}

fn slide_grid(ui: &mut egui::Ui, st: &mut SharedState, pal: &Palette) {
    let (Some(dir), Some(session)) = (&st.selected_session_dir, &st.selected_session_id) else {
        return;
    };
    let gap = 9.0;
    let width = ui.available_width() - 12.;
    let cols = (((width + gap) / (148. + gap)).floor() as usize).max(1);
    let card_w = ((width + gap) / cols as f32 - gap).floor();
    let img_h = ((card_w - 12.) * 9. / 16.).min(106.);
    let row_h = img_h + 36.;
    let mut open = None;
    ui.spacing_mut().item_spacing = Vec2::splat(gap);
    let mut grid = ScrollArea::vertical()
        .id_salt(("slide_grid", session))
        .auto_shrink([false, false]);
    if std::mem::take(&mut st.scroll_to_cue)
        && let Some(idx) = st.preview_index()
    {
        grid = grid.vertical_scroll_offset((idx / cols) as f32 * (row_h + gap));
    }
    grid.show_rows(
        ui,
        row_h,
        st.displayed_slides.len().div_ceil(cols),
        |ui, range| {
            for row in range {
                let start = row * cols;
                let end = (start + cols).min(st.displayed_slides.len());
                ui.horizontal(|ui| {
                    for slide in &st.displayed_slides[start..end] {
                        let (r, _) =
                            ui.allocate_exact_size(Vec2::new(card_w, row_h), Sense::hover());
                        let key = ui.id().with((session, slide.slide_id));
                        let image = Rect::from_min_size(
                            r.min + Vec2::splat(6.),
                            Vec2::new(card_w - 12., img_h),
                        );
                        let resp = ui.interact(image, key, Sense::click());
                        let active = st.preview_slide_id == Some(slide.slide_id);
                        let checked = st.selected_slide_ids.contains(&slide.slide_id);
                        let p = ui.painter();
                        p.rect_filled(
                            r,
                            7,
                            if checked {
                                pal.accent_soft
                            } else {
                                pal.surface
                            },
                        );
                        p.rect_stroke(
                            r,
                            7,
                            Stroke::new(
                                if active { 2.0_f32 } else { 1.0_f32 },
                                if active || resp.hovered() || resp.has_focus() {
                                    pal.accent
                                } else {
                                    pal.divider
                                },
                            ),
                            egui::StrokeKind::Inside,
                        );
                        p.rect_filled(image, 3, pal.mat);
                        if let Some(tex) =
                            st.thumb_textures
                                .get_or_request(ui.ctx(), session, dir, slide)
                        {
                            let size = fit_size_in_box(tex.size_vec2(), image.size());
                            egui::Image::new((tex.id(), size))
                                .corner_radius(3)
                                .paint_at(ui, Rect::from_center_size(image.center(), size));
                        }
                        if resp.double_clicked() {
                            open = Some(slide.slide_id);
                        } else if resp.clicked() {
                            st.preview_slide_id = Some(slide.slide_id);
                            st.cued_slide = None;
                            ui.ctx().request_repaint();
                        }
                        let footer = Rect::from_min_max(
                            Pos2::new(r.left() + 8., image.bottom()),
                            r.max - Vec2::new(8., 0.),
                        );
                        {
                            let mut footer_ui = ui.new_child(
                                egui::UiBuilder::new()
                                    .id_salt(key.with("footer"))
                                    .max_rect(footer)
                                    .layout(Layout::left_to_right(Align::Center)),
                            );
                            let ui = &mut footer_ui;
                            let mut mark = checked;
                            if draw_mini_checkbox(ui, pal, &mut mark).changed() {
                                if mark {
                                    st.selected_slide_ids.insert(slide.slide_id);
                                } else {
                                    st.selected_slide_ids.remove(&slide.slide_id);
                                }
                            }
                            let time = format_utc_rfc3339_local(&slide.captured_at_utc);
                            let stamp = slide
                                .audio_offset_ms
                                .filter(|_| st.player.is_some())
                                .map(audio_controls::format_time);
                            let details = ui.available_rect_before_wrap();
                            ui.painter().text(
                                details.left_center(),
                                egui::Align2::LEFT_CENTER,
                                slide.index.to_string(),
                                egui::FontId::proportional(12.),
                                pal.ink,
                            );
                            ui.painter().text(
                                details.right_center(),
                                egui::Align2::RIGHT_CENTER,
                                stamp.as_deref().unwrap_or_else(|| {
                                    time.split_whitespace().nth(1).unwrap_or("")
                                }),
                                egui::FontId::proportional(11.5),
                                if stamp.is_some() {
                                    pal.accent
                                } else {
                                    pal.muted
                                },
                            );
                            if ui
                                .interact(details, key.with("caption"), Sense::click())
                                .clicked()
                            {
                                st.preview_slide_id = Some(slide.slide_id);
                                st.cued_slide = None;
                                ui.ctx().request_repaint();
                            }
                        }
                    }
                });
            }
        },
    );
    if let Some(id) = open {
        st.open_lightbox_for_slide(id);
    }
}
