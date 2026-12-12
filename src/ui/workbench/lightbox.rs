use super::*;

impl MeetingCaptureWorkbenchApp {
    pub(super) fn render_lightbox_modal(
        &self,
        ctx: &egui::Context,
        st: &mut SharedState,
        pal: &Palette,
        actions: &mut PendingActions,
    ) {
        if st.displayed_slides.is_empty() {
            st.lightbox.close();
            return;
        }

        let lang = st.lang();
        let total = st.displayed_slides.len();
        let cur_idx = st
            .preview_slide_id
            .and_then(|pid| st.displayed_slides.iter().position(|x| x.slide_id == pid))
            .unwrap_or(0);
        let cur_slide = st.displayed_slides[cur_idx].clone();
        if st.preview_slide_id != Some(cur_slide.slide_id) {
            st.preview_slide_id = Some(cur_slide.slide_id);
        }
        if st.lightbox.last_slide_id != Some(cur_slide.slide_id) {
            st.lightbox.reset_view();
            st.lightbox.wheel_flip_accum = 0.0;
            st.lightbox.confirm_delete_slide_id = None;
            st.lightbox.last_slide_id = Some(cur_slide.slide_id);
            st.lightbox.scroll_filmstrip_to_active = true;
        }

        st.ensure_preview_texture();
        let tex_info = st.preview.texture().map(|t| (t.id(), t.size_vec2()));
        let slide_path = st
            .selected_session_dir
            .as_ref()
            .map(|dir| dir.join("slides").join(&cur_slide.filename));
        let is_checked = st.selected_slide_ids.contains(&cur_slide.slide_id);
        let was_confirming_delete = st.lightbox.confirm_delete_slide_id == Some(cur_slide.slide_id);

        // Keyboard shortcuts while lightbox is active.
        let mut nav_target_idx: Option<usize> = None;
        let mut kb_zoom_factor: Option<f32> = None;
        let mut kb_reset_fit = false;
        let mut kb_actual_1_1 = false;
        let mut esc_pressed = false;
        if !ctx.wants_keyboard_input() {
            ctx.input(|i| {
                if i.key_pressed(egui::Key::Escape) {
                    esc_pressed = true;
                }
                if i.key_pressed(egui::Key::ArrowLeft)
                    || i.key_pressed(egui::Key::ArrowUp)
                    || i.key_pressed(egui::Key::PageUp)
                    || i.key_pressed(egui::Key::A)
                {
                    nav_target_idx = lightbox_step_index(cur_idx, total, -1);
                } else if i.key_pressed(egui::Key::ArrowRight)
                    || i.key_pressed(egui::Key::ArrowDown)
                    || i.key_pressed(egui::Key::PageDown)
                    || i.key_pressed(egui::Key::Space)
                    || i.key_pressed(egui::Key::D)
                {
                    nav_target_idx = lightbox_step_index(cur_idx, total, 1);
                } else if i.key_pressed(egui::Key::Home) && cur_idx != 0 {
                    nav_target_idx = Some(0);
                } else if i.key_pressed(egui::Key::End) && cur_idx + 1 < total {
                    nav_target_idx = Some(total - 1);
                }
                if i.key_pressed(egui::Key::Plus) || i.key_pressed(egui::Key::Equals) {
                    kb_zoom_factor = Some(1.25);
                } else if i.key_pressed(egui::Key::Minus) {
                    kb_zoom_factor = Some(0.8);
                } else if i.key_pressed(egui::Key::Num0) {
                    kb_reset_fit = true;
                } else if i.key_pressed(egui::Key::Num1) {
                    kb_actual_1_1 = true;
                }
            });
        }

        let vp_size = ctx.input(|i| i.viewport_rect().size());
        let modal_w = (vp_size.x - 64.0).clamp(560.0, 2200.0);
        let modal_h = (vp_size.y - 68.0).clamp(400.0, 1400.0);
        let ppp = ctx.pixels_per_point().max(1.0);

        let mut close_requested = false;
        let mut delete_confirmed = false;
        let mut toggle_checked = false;

        let modal = egui::Modal::new(egui::Id::new("mc_image_lightbox_modal"))
            .backdrop_color(Color32::from_rgba_unmultiplied(10, 14, 20, 218))
            .frame(
                Frame::new()
                    .fill(pal.surface)
                    .corner_radius(CornerRadius::same(10))
                    .inner_margin(Margin::symmetric(14, 12))
                    .stroke(Stroke::new(1.0_f32, pal.divider)),
            )
            .show(ctx, |ui| {
                ui.set_min_size(Vec2::new(modal_w, modal_h));
                ui.set_max_size(Vec2::new(modal_w, modal_h));

                ui.spacing_mut().item_spacing.y = 0.0;
                ui.spacing_mut().button_padding = Vec2::new(if modal_w < 900. { 8. } else { 12. }, 5.);
                let header_h = 34.0_f32;
                let footer_h = 34.0_f32;
                let filmstrip_h = if st.lightbox.show_filmstrip && total > 1 {
                    76.0_f32
                } else {
                    0.0_f32
                };
                let chrome_gaps = if filmstrip_h > 0.0 { 22.0 } else { 16.0 };
                let audio_height = if st.player.is_some() {40.0} else {0.0};
                let canvas_h = (modal_h - header_h - footer_h - filmstrip_h - chrome_gaps - audio_height).max(120.0);

                // ── Top Header Bar ──────────────────────────────────────────────
                ui.allocate_ui_with_layout(
                    Vec2::new(modal_w, header_h),
                    Layout::right_to_left(Align::Center),
                    |ui| {
                        ui.spacing_mut().item_spacing.x = 6.0;

                        let close_txt = if lang == Language::ZhCn {
                            "关闭"
                        } else {
                            "Close"
                        };
                        if ghost_button(ui, pal, close_txt).clicked() {
                            close_requested = true;
                        }

                        if st.selected_session_id.is_some() {
                            if st.lightbox.confirm_delete_slide_id == Some(cur_slide.slide_id) {
                                let cancel_lbl = if lang == Language::ZhCn {
                                    "取消"
                                } else {
                                    "Cancel"
                                };
                                if ghost_button(ui, pal, cancel_lbl).clicked() {
                                    st.lightbox.confirm_delete_slide_id = None;
                                }
                                let confirm_lbl = if lang == Language::ZhCn {
                                    "确认删除"
                                } else {
                                    "Confirm Delete"
                                };
                                if ui
                                    .add(
                                        egui::Button::new(bold(confirm_lbl, 12.0, Color32::WHITE))
                                            .fill(pal.danger)
                                            .stroke(Stroke::NONE)
                                            .corner_radius(CornerRadius::same(6))
                                            .min_size(Vec2::new(0.0, 28.0)),
                                    )
                                    .clicked()
                                {
                                    delete_confirmed = true;
                                }
                            } else {
                                let del_lbl = if lang == Language::ZhCn {
                                    "删除"
                                } else {
                                    "Delete"
                                };
                                if ui
                                    .add(
                                        egui::Button::new(regular(del_lbl, 12.0, pal.danger))
                                            .fill(Color32::TRANSPARENT)
                                            .stroke(Stroke::new(1.0_f32, pal.divider))
                                            .corner_radius(CornerRadius::same(6))
                                            .min_size(Vec2::new(0.0, 28.0)),
                                    )
                                    .clicked()
                                {
                                    st.lightbox.confirm_delete_slide_id = Some(cur_slide.slide_id);
                                }
                            }
                        }

                        if let Some(ref p) = slide_path {
                            let dir_lbl = if lang == Language::ZhCn {
                                "打开目录"
                            } else {
                                "Folder"
                            };
                            if ghost_button(ui, pal, dir_lbl).clicked() {
                                actions.reveal_path = Some(p.clone());
                            }
                            let open_lbl = if lang == Language::ZhCn {
                                "系统打开"
                            } else {
                                "Open"
                            };
                            if ghost_button(ui, pal, open_lbl).clicked() {
                                actions.open_orig = Some(p.clone());
                            }
                            let copy_lbl = if lang == Language::ZhCn {
                                "复制图片"
                            } else {
                                "Copy"
                            };
                            if ghost_button(ui, pal, copy_lbl).clicked() {
                                actions.copy_path = Some(p.clone());
                            }
                        }

                        let sel_lbl = match (lang, is_checked) {
                            (Language::ZhCn, true) => "已勾选",
                            (Language::ZhCn, false) => "勾选",
                            (Language::EnUs, true) => "Selected",
                            (Language::EnUs, false) => "Select",
                        };
                        let sel_btn = egui::Button::new(regular(
                            sel_lbl,
                            12.0,
                            if is_checked { pal.accent } else { pal.secondary },
                        ))
                        .fill(if is_checked {
                            pal.accent_soft
                        } else {
                            Color32::TRANSPARENT
                        })
                        .stroke(Stroke::new(
                            1.0_f32,
                            if is_checked { pal.accent } else { pal.divider },
                        ))
                        .corner_radius(CornerRadius::same(6))
                        .min_size(Vec2::new(0.0, 28.0));
                        if ui.add(sel_btn).clicked() {
                            toggle_checked = true;
                        }

                        // Left metadata cluster inside remaining horizontal space.
                        let rem_w = ui.available_width().max(80.0);
                        ui.allocate_ui_with_layout(
                            Vec2::new(rem_w, header_h),
                            Layout::left_to_right(Align::Center),
                            |ui| {
                                let page_badge = match lang {
                                    Language::ZhCn => format!("第 {} / {} 页", cur_idx + 1, total),
                                    Language::EnUs => format!("{} / {}", cur_idx + 1, total),
                                };
                                Frame::new()
                                    .fill(pal.accent_soft)
                                    .corner_radius(CornerRadius::same(6))
                                    .inner_margin(Margin::symmetric(8, 3))
                                    .show(ui, |ui| {
                                        ui.label(bold(page_badge, 12.5, pal.accent));
                                    });
                                ui.add_space(4.0);
                                ui.add(
                                    egui::Label::new(regular(
                                        format!("{} × {}    {}", cur_slide.width, cur_slide.height, format_utc_rfc3339_local(&cur_slide.captured_at_utc)),
                                        12.0,
                                        pal.secondary,
                                    ))
                                    .truncate(),
                                );
                            },
                        );
                    },
                );

                ui.add_space(8.0);

                // ── Center Interactive Canvas ───────────────────────────────────
                let (canvas_rect, canvas_resp) =
                    ui.allocate_exact_size(Vec2::new(modal_w, canvas_h), Sense::click_and_drag());
                let canvas_bg = Color32::from_rgb(16, 20, 26);
                ui.painter()
                    .rect_filled(canvas_rect, CornerRadius::same(8), canvas_bg);
                ui.painter().rect_stroke(
                    canvas_rect,
                    CornerRadius::same(8),
                    Stroke::new(1.0_f32, pal.divider),
                    egui::StrokeKind::Inside,
                );

                let nav_btn_w = 40.0_f32;
                let nav_btn_h = 64.0_f32;
                let prev_rect = Rect::from_center_size(
                    Pos2::new(canvas_rect.left() + 14.0 + nav_btn_w * 0.5, canvas_rect.center().y),
                    Vec2::new(nav_btn_w, nav_btn_h),
                );
                let next_rect = Rect::from_center_size(
                    Pos2::new(canvas_rect.right() - 14.0 - nav_btn_w * 0.5, canvas_rect.center().y),
                    Vec2::new(nav_btn_w, nav_btn_h),
                );
                let hover_pos = ctx.input(|i| i.pointer.hover_pos());
                let pointer_over_nav = total > 1
                    && hover_pos.is_some_and(|p| prev_rect.contains(p) || next_rect.contains(p));

                let mut display_actual_pct = 100u32;
                let mut fit_scale_for_footer = 1.0_f32;
                let mut base_fit_for_footer = Vec2::new(1.0, 1.0);

                if let Some((tex_id, tex_sz)) = tex_info {
                    let fit_scale = lightbox_fit_scale(canvas_rect.size(), tex_sz);
                    let base_fit_size = tex_sz * fit_scale;
                    fit_scale_for_footer = fit_scale;
                    base_fit_for_footer = base_fit_size;
                    let one_to_one_zoom =
                        (1.0 / (fit_scale * ppp)).clamp(LIGHTBOX_MIN_ZOOM, LIGHTBOX_MAX_ZOOM);

                    // Apply keyboard zoom commands.
                    if kb_reset_fit {
                        st.lightbox.reset_view();
                    } else if kb_actual_1_1 {
                        st.lightbox.zoom = one_to_one_zoom;
                        st.lightbox.pan = Vec2::ZERO;
                    } else if let Some(factor) = kb_zoom_factor {
                        let anchor = hover_pos
                            .filter(|p| canvas_rect.contains(*p))
                            .unwrap_or(canvas_rect.center());
                        let (nz, np) = lightbox_zoom_at_point(
                            st.lightbox.zoom,
                            st.lightbox.zoom * factor,
                            st.lightbox.pan,
                            canvas_rect.center(),
                            anchor,
                            canvas_rect.size(),
                            base_fit_size,
                        );
                        st.lightbox.zoom = nz;
                        st.lightbox.pan = np;
                    }

                    // Mouse wheel & pinch handling over canvas.
                    if let Some(ptr) = hover_pos
                        && canvas_rect.contains(ptr)
                    {
                        let (zoom_delta, scroll_delta, ctrl, shift) = ctx.input(|i| {
                            (
                                i.zoom_delta(),
                                i.raw_scroll_delta,
                                i.modifiers.ctrl || i.modifiers.command,
                                i.modifiers.shift,
                            )
                        });
                        if (zoom_delta - 1.0).abs() > 1e-4 {
                            let (nz, np) = lightbox_zoom_at_point(
                                st.lightbox.zoom,
                                st.lightbox.zoom * zoom_delta,
                                st.lightbox.pan,
                                canvas_rect.center(),
                                ptr,
                                canvas_rect.size(),
                                base_fit_size,
                            );
                            st.lightbox.zoom = nz;
                            st.lightbox.pan = np;
                        } else if scroll_delta != Vec2::ZERO {
                            let horiz_flip = scroll_delta.x.abs() > scroll_delta.y.abs()
                                && scroll_delta.x.abs() > 0.1;
                            if horiz_flip {
                                st.lightbox.wheel_flip_accum += scroll_delta.x;
                                if st.lightbox.wheel_flip_accum <= -30.0 {
                                    nav_target_idx = lightbox_step_index(cur_idx, total, 1);
                                    st.lightbox.wheel_flip_accum = 0.0;
                                } else if st.lightbox.wheel_flip_accum >= 30.0 {
                                    nav_target_idx = lightbox_step_index(cur_idx, total, -1);
                                    st.lightbox.wheel_flip_accum = 0.0;
                                }
                            } else if scroll_delta.y.abs() > 0.1 {
                                let should_flip = !ctrl
                                    && (shift
                                        || st.lightbox.wheel_mode == LightboxWheelMode::FlipPage);
                                if should_flip {
                                    st.lightbox.wheel_flip_accum += scroll_delta.y;
                                    if st.lightbox.wheel_flip_accum <= -30.0 {
                                        nav_target_idx = lightbox_step_index(cur_idx, total, 1);
                                        st.lightbox.wheel_flip_accum = 0.0;
                                    } else if st.lightbox.wheel_flip_accum >= 30.0 {
                                        nav_target_idx = lightbox_step_index(cur_idx, total, -1);
                                        st.lightbox.wheel_flip_accum = 0.0;
                                    }
                                } else {
                                    let factor = 1.18_f32.powf((scroll_delta.y / 50.0).clamp(-3.0, 3.0));
                                    let (nz, np) = lightbox_zoom_at_point(
                                        st.lightbox.zoom,
                                        st.lightbox.zoom * factor,
                                        st.lightbox.pan,
                                        canvas_rect.center(),
                                        ptr,
                                        canvas_rect.size(),
                                        base_fit_size,
                                    );
                                    st.lightbox.zoom = nz;
                                    st.lightbox.pan = np;
                                }
                            }
                        }
                    }

                    // Double-click toggles between Fit Window and 2×/1:1 inspection anchored at click.
                    if !pointer_over_nav && canvas_resp.double_clicked() {
                        if (st.lightbox.zoom - 1.0).abs() > 0.08 {
                            st.lightbox.reset_view();
                        } else {
                            let target_zoom = one_to_one_zoom.max(2.0).clamp(1.5, 4.0);
                            let anchor = canvas_resp
                                .interact_pointer_pos()
                                .unwrap_or(canvas_rect.center());
                            let (nz, np) = lightbox_zoom_at_point(
                                st.lightbox.zoom,
                                target_zoom,
                                st.lightbox.pan,
                                canvas_rect.center(),
                                anchor,
                                canvas_rect.size(),
                                base_fit_size,
                            );
                            st.lightbox.zoom = nz;
                            st.lightbox.pan = np;
                        }
                    }

                    let draw_size = base_fit_size * st.lightbox.zoom;
                    let can_pan = draw_size.x > canvas_rect.width() + 0.5
                        || draw_size.y > canvas_rect.height() + 0.5;
                    if !pointer_over_nav && can_pan && canvas_resp.dragged() {
                        st.lightbox.pan = lightbox_clamp_pan(
                            st.lightbox.pan + canvas_resp.drag_delta(),
                            canvas_rect.size(),
                            draw_size,
                        );
                    } else {
                        st.lightbox.pan =
                            lightbox_clamp_pan(st.lightbox.pan, canvas_rect.size(), draw_size);
                    }

                    if !pointer_over_nav {
                        if can_pan && canvas_resp.dragged() {
                            ctx.set_cursor_icon(egui::CursorIcon::Grabbing);
                        } else if canvas_resp.hovered() {
                            ctx.set_cursor_icon(if can_pan {
                                egui::CursorIcon::Grab
                            } else {
                                egui::CursorIcon::ZoomIn
                            });
                        }
                    }

                    let img_rect =
                        Rect::from_center_size(canvas_rect.center() + st.lightbox.pan, draw_size);
                    let clipped_painter = ui.painter().with_clip_rect(canvas_rect.shrink(1.0));
                    clipped_painter.image(
                        tex_id,
                        img_rect,
                        Rect::from_min_max(Pos2::ZERO, Pos2::new(1.0, 1.0)),
                        Color32::WHITE,
                    );
                    clipped_painter.rect_stroke(
                        img_rect,
                        CornerRadius::same(1),
                        Stroke::new(1.0_f32, Color32::from_rgba_unmultiplied(255, 255, 255, 36)),
                        egui::StrokeKind::Outside,
                    );

                    display_actual_pct =
                        ((fit_scale * st.lightbox.zoom * ppp) * 100.0).round().max(1.0) as u32;
                } else {
                    let err_txt = match (st.preview.loading(), lang) {
                        (true, Language::ZhCn) => "加载中…",
                        (true, Language::EnUs) => "Loading…",
                        (_, Language::ZhCn) => "无法读取原图",
                        (_, Language::EnUs) => "Image unavailable",
                    };
                    ui.painter().text(
                        canvas_rect.center(),
                        egui::Align2::CENTER_CENTER,
                        err_txt,
                        egui::FontId::proportional(14.0),
                        pal.muted,
                    );
                }

                // Floating Left / Right Page Overlay Arrows
                if total > 1 {
                    let can_prev = cur_idx > 0;
                    let can_next = cur_idx + 1 < total;

                    let prev_resp = ui.interact(
                        prev_rect,
                        egui::Id::new("mc_lightbox_prev_arrow"),
                        Sense::click(),
                    );
                    let next_resp = ui.interact(
                        next_rect,
                        egui::Id::new("mc_lightbox_next_arrow"),
                        Sense::click(),
                    );

                    let paint_nav_pill = |rect: Rect, glyph: &str, enabled: bool, hovered: bool| {
                        let bg = if !enabled {
                            Color32::from_rgba_unmultiplied(20, 26, 34, 80)
                        } else if hovered {
                            Color32::from_rgba_unmultiplied(14, 116, 144, 210)
                        } else {
                            Color32::from_rgba_unmultiplied(20, 26, 34, 168)
                        };
                        let fg = if !enabled {
                            Color32::from_rgba_unmultiplied(180, 190, 200, 75)
                        } else {
                            Color32::WHITE
                        };
                        ui.painter().rect_filled(rect, CornerRadius::same(10), bg);
                        ui.painter().rect_stroke(
                            rect,
                            CornerRadius::same(10),
                            Stroke::new(1.0_f32, Color32::from_rgba_unmultiplied(255, 255, 255, 36)),
                            egui::StrokeKind::Inside,
                        );
                        ui.painter().text(
                            rect.center(),
                            egui::Align2::CENTER_CENTER,
                            glyph,
                            egui::FontId::proportional(28.0),
                            fg,
                        );
                    };

                    paint_nav_pill(prev_rect, "‹", can_prev, prev_resp.hovered());
                    paint_nav_pill(next_rect, "›", can_next, next_resp.hovered());

                    if can_prev {
                        if prev_resp.hovered() {
                            ctx.set_cursor_icon(egui::CursorIcon::PointingHand);
                        }
                        if prev_resp.clicked() {
                            nav_target_idx = Some(cur_idx - 1);
                        }
                    }
                    if can_next {
                        if next_resp.hovered() {
                            ctx.set_cursor_icon(egui::CursorIcon::PointingHand);
                        }
                        if next_resp.clicked() {
                            nav_target_idx = Some(cur_idx + 1);
                        }
                    }
                }

                ui.add_space(8.0);

                if st.player.is_some() {
                    audio_controls::transport(ui,st,pal);
                    ui.add_space(8.);
                }

                // ── Bottom Control Bar ──────────────────────────────────────────
                ui.allocate_ui_with_layout(
                    Vec2::new(modal_w, footer_h),
                    Layout::left_to_right(Align::Center),
                    |ui| {
                        ui.spacing_mut().item_spacing.x = 6.0;

                        let prev_lbl = if lang == Language::ZhCn {
                            "‹ 上一页"
                        } else {
                            "‹ Prev"
                        };
                        if ui
                            .add_enabled(cur_idx > 0, ghost_btn_widget(pal, prev_lbl))
                            .clicked()
                        {
                            nav_target_idx = Some(cur_idx - 1);
                        }

                        let next_lbl = if lang == Language::ZhCn {
                            "下一页 ›"
                        } else {
                            "Next ›"
                        };
                        if ui
                            .add_enabled(cur_idx + 1 < total, ghost_btn_widget(pal, next_lbl))
                            .clicked()
                        {
                            nav_target_idx = Some(cur_idx + 1);
                        }

                        if total > 1 {
                            let strip_lbl = match (lang, st.lightbox.show_filmstrip) {
                                (Language::ZhCn, true) => "隐藏缩略图",
                                (Language::ZhCn, false) => "显示缩略图",
                                (Language::EnUs, true) => "Hide Strip",
                                (Language::EnUs, false) => "Show Strip",
                            };
                            if ghost_button(ui, pal, strip_lbl).clicked() {
                                st.lightbox.show_filmstrip = !st.lightbox.show_filmstrip;
                                if st.lightbox.show_filmstrip {
                                    st.lightbox.scroll_filmstrip_to_active = true;
                                }
                            }
                        }

                        ui.add_space(8.0);

                        // Zoom controls
                        if ghost_button(ui, pal, "−").clicked() {
                            let (nz, np) = lightbox_zoom_at_point(
                                st.lightbox.zoom,
                                st.lightbox.zoom / 1.25,
                                st.lightbox.pan,
                                canvas_rect.center(),
                                canvas_rect.center(),
                                canvas_rect.size(),
                                base_fit_for_footer,
                            );
                            st.lightbox.zoom = nz;
                            st.lightbox.pan = np;
                        }
                        let pct_txt = format!("{display_actual_pct}%");
                        if ghost_button(ui, pal, &pct_txt).clicked() {
                            if (st.lightbox.zoom - 1.0).abs() > 0.08 {
                                st.lightbox.reset_view();
                            } else {
                                st.lightbox.zoom = (1.0 / (fit_scale_for_footer * ppp))
                                    .clamp(LIGHTBOX_MIN_ZOOM, LIGHTBOX_MAX_ZOOM);
                                st.lightbox.pan = Vec2::ZERO;
                            }
                        }
                        if ghost_button(ui, pal, "+").clicked() {
                            let (nz, np) = lightbox_zoom_at_point(
                                st.lightbox.zoom,
                                st.lightbox.zoom * 1.25,
                                st.lightbox.pan,
                                canvas_rect.center(),
                                canvas_rect.center(),
                                canvas_rect.size(),
                                base_fit_for_footer,
                            );
                            st.lightbox.zoom = nz;
                            st.lightbox.pan = np;
                        }

                        let fit_lbl = if lang == Language::ZhCn {
                            "适应窗口"
                        } else {
                            "Fit"
                        };
                        if ghost_button(ui, pal, fit_lbl).clicked() {
                            st.lightbox.reset_view();
                        }
                        let native_lbl = if lang == Language::ZhCn {
                            "1:1 原图"
                        } else {
                            "1:1"
                        };
                        if ghost_button(ui, pal, native_lbl).clicked() {
                            st.lightbox.zoom = (1.0 / (fit_scale_for_footer * ppp))
                                .clamp(LIGHTBOX_MIN_ZOOM, LIGHTBOX_MAX_ZOOM);
                            st.lightbox.pan = Vec2::ZERO;
                        }

                        // Right side: Wheel mode toggle + concise shortcut hint
                        ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                            let wheel_lbl = match (lang, st.lightbox.wheel_mode) {
                                (Language::ZhCn, LightboxWheelMode::Zoom) => "滚轮: 缩放",
                                (Language::ZhCn, LightboxWheelMode::FlipPage) => "滚轮: 翻页",
                                (Language::EnUs, LightboxWheelMode::Zoom) => "Wheel: Zoom",
                                (Language::EnUs, LightboxWheelMode::FlipPage) => "Wheel: Flip",
                            };
                            let wheel_tip = match (lang, st.lightbox.wheel_mode) {
                                (Language::ZhCn, LightboxWheelMode::Zoom) => {
                                    "当前滚轮默认缩放（Shift+滚轮可翻页），点击切换为滚轮直接翻页"
                                }
                                (Language::ZhCn, LightboxWheelMode::FlipPage) => {
                                    "当前滚轮默认翻页（Ctrl+滚轮可缩放），点击切换为滚轮缩放"
                                }
                                (Language::EnUs, LightboxWheelMode::Zoom) => {
                                    "Wheel zooms by default (Shift+Wheel flips pages). Click to switch."
                                }
                                (Language::EnUs, LightboxWheelMode::FlipPage) => {
                                    "Wheel flips pages by default (Ctrl+Wheel zooms). Click to switch."
                                }
                            };
                            let wheel_btn = egui::Button::new(regular(
                                wheel_lbl,
                                12.0,
                                pal.accent,
                            ))
                            .fill(pal.accent_soft)
                            .stroke(Stroke::new(1.0_f32, pal.accent))
                            .corner_radius(CornerRadius::same(6))
                            .min_size(Vec2::new(0.0, 28.0));
                            if ui.add(wheel_btn).on_hover_text(wheel_tip).clicked() {
                                st.lightbox.wheel_mode = match st.lightbox.wheel_mode {
                                    LightboxWheelMode::Zoom => LightboxWheelMode::FlipPage,
                                    LightboxWheelMode::FlipPage => LightboxWheelMode::Zoom,
                                };
                                st.lightbox.wheel_flip_accum = 0.0;
                            }

                        });
                    },
                );

                // ── Optional Bottom Thumbnail Filmstrip ─────────────────────────
                if filmstrip_h > 0.0 {
                    ui.add_space(6.0);
                    if let Some(idx) = filmstrip(ui, st, pal, modal_w, filmstrip_h, cur_idx) {
                        nav_target_idx = Some(idx);
                    }
                }
            });

        // Apply deferred lightbox state transitions cleanly after modal rendering.
        if toggle_checked && !st.selected_slide_ids.remove(&cur_slide.slide_id) {
            st.selected_slide_ids.insert(cur_slide.slide_id);
        }

        if delete_confirmed && let Some(sid) = st.selected_session_id.clone() {
            let next_after_del = if cur_idx + 1 < total {
                Some(st.displayed_slides[cur_idx + 1].slide_id)
            } else if cur_idx > 0 {
                Some(st.displayed_slides[cur_idx - 1].slide_id)
            } else {
                None
            };
            st.lightbox.confirm_delete_slide_id = None;
            st.selected_slide_ids.remove(&cur_slide.slide_id);
            st.send_cmd(UiCommand::DeleteSlides {
                session_id: sid,
                slide_ids: vec![cur_slide.slide_id],
            });
            if let Some(next_id) = next_after_del {
                st.preview_slide_id = Some(next_id);

                st.lightbox.reset_view();
                st.lightbox.last_slide_id = Some(next_id);
                st.lightbox.scroll_filmstrip_to_active = true;
            } else {
                st.lightbox.close();
            }
            return;
        }

        if let Some(target_idx) = nav_target_idx
            && let Some(target_slide) = st.displayed_slides.get(target_idx)
        {
            let target_id = target_slide.slide_id;
            st.preview_slide_id = Some(target_id);

            st.lightbox.reset_view();
            st.lightbox.confirm_delete_slide_id = None;
            st.lightbox.wheel_flip_accum = 0.0;
            st.lightbox.last_slide_id = Some(target_id);
            st.lightbox.scroll_filmstrip_to_active = true;
            return;
        }

        if esc_pressed && was_confirming_delete {
            st.lightbox.confirm_delete_slide_id = None;
        } else if close_requested || modal.should_close() {
            st.lightbox.close();
        }
    }
}

fn filmstrip(
    ui: &mut egui::Ui,
    st: &mut SharedState,
    pal: &Palette,
    modal_w: f32,
    filmstrip_h: f32,
    cur_idx: usize,
) -> Option<usize> {
    let ctx = &ui.ctx().clone();
    let mut picked = None;
    let total = st.displayed_slides.len();
    let slides_snap = &st.displayed_slides;
    let session_dir = st.selected_session_dir.clone();
    let active_session_id = st.selected_session_id.clone().unwrap_or_default();
    let should_scroll_active = st.lightbox.scroll_filmstrip_to_active;
    st.lightbox.scroll_filmstrip_to_active = false;

    Frame::new()
        .fill(pal.mat)
        .corner_radius(CornerRadius::same(6))
        .inner_margin(Margin::symmetric(8, 6))
        .show(ui, |ui| {
            ui.set_width(modal_w - 16.0);
            ui.set_height(filmstrip_h - 14.0);
            ScrollArea::horizontal()
                .id_salt(("mc_lightbox_filmstrip", &active_session_id))
                .auto_shrink([false, false])
                .show_viewport(ui, |ui, viewport| {
                    let thumb_sz = Vec2::new(92.0, 52.0);
                    let pitch = thumb_sz.x + 8.0;
                    let (strip, _) = ui.allocate_exact_size(
                        Vec2::new(pitch * total as f32 - 8.0, thumb_sz.y),
                        Sense::hover(),
                    );
                    let slot = |idx: usize| {
                        Rect::from_min_size(strip.min + Vec2::new(idx as f32 * pitch, 0.), thumb_sz)
                    };
                    if should_scroll_active {
                        ui.scroll_to_rect(slot(cur_idx), Some(Align::Center));
                    }
                    for idx in visible_slots(viewport.x_range(), pitch, total) {
                        let slide = &slides_snap[idx];
                        let rect = slot(idx);
                        let resp = ui.interact(rect, ui.id().with(slide.slide_id), Sense::click());
                        let is_active = idx == cur_idx;
                        let slide_checked = st.selected_slide_ids.contains(&slide.slide_id);
                        let thumb_tex = session_dir.as_ref().and_then(|dir| {
                            let tp = dir.join("thumbnails").join(&slide.thumbnail_filename);
                            let sp = dir.join("slides").join(&slide.filename);
                            st.thumb_textures
                                .get_or_load_for_session(
                                    ctx,
                                    &active_session_id,
                                    slide.slide_id,
                                    &tp,
                                    &sp,
                                    &mut st.thumb_byte_cache,
                                )
                                .map(|t| (t.id(), t.size_vec2()))
                        });
                        let border_c = if is_active || slide_checked {
                            pal.accent
                        } else {
                            pal.divider
                        };
                        ui.painter()
                            .rect_filled(rect, CornerRadius::same(4), pal.surface);
                        if let Some((tid, tsz)) = thumb_tex {
                            let fitted =
                                fit_size_in_box(tsz, Vec2::new(thumb_sz.x - 4.0, thumb_sz.y - 4.0));
                            let ir = Rect::from_center_size(rect.center(), fitted);
                            egui::Image::new((tid, fitted)).paint_at(ui, ir);
                        }
                        ui.painter().rect_stroke(
                            rect,
                            CornerRadius::same(4),
                            Stroke::new(if is_active { 2.0_f32 } else { 1.0_f32 }, border_c),
                            egui::StrokeKind::Inside,
                        );
                        // Page index chip in bottom-left corner
                        let chip_rect = Rect::from_min_size(
                            Pos2::new(rect.left() + 3.0, rect.bottom() - 16.0),
                            Vec2::new(34.0, 13.0),
                        );
                        ui.painter().rect_filled(
                            chip_rect,
                            CornerRadius::same(3),
                            Color32::from_rgba_unmultiplied(12, 16, 22, 185),
                        );
                        ui.painter().text(
                            chip_rect.center(),
                            egui::Align2::CENTER_CENTER,
                            slide.index.to_string(),
                            egui::FontId::proportional(9.5),
                            Color32::WHITE,
                        );
                        if slide_checked {
                            ui.painter().circle_filled(
                                Pos2::new(rect.right() - 8.0, rect.top() + 8.0),
                                4.0,
                                pal.accent,
                            );
                        }
                        if resp.hovered() {
                            ctx.set_cursor_icon(egui::CursorIcon::PointingHand);
                        }
                        if resp.clicked() {
                            picked = Some(idx);
                        }
                    }
                });
        });
    picked
}

fn visible_slots(view: egui::Rangef, pitch: f32, count: usize) -> std::ops::Range<usize> {
    let start = ((view.min / pitch).floor() as usize).min(count);
    let end = ((view.max / pitch).ceil() as usize).min(count);
    start..end
}

#[test]
fn filmstrip_only_decodes_visible_pages_at_both_ends() {
    assert_eq!(
        visible_slots(egui::Rangef::new(0., 809.), 100., 12_000),
        0..9
    );
    assert_eq!(
        visible_slots(egui::Rangef::new(1_199_390., 1_200_200.), 100., 12_000),
        11993..12000
    );
    assert!(visible_slots(egui::Rangef::new(5_000., 6_000.), 100., 12).is_empty());
}
