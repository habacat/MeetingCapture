use super::*;

pub(super) fn fit_size_in_box(src: Vec2, bounds: Vec2) -> Vec2 {
    if src.x <= 0.0 || src.y <= 0.0 || bounds.x <= 0.0 || bounds.y <= 0.0 {
        return bounds.max(Vec2::splat(1.0));
    }
    let scale = (bounds.x / src.x).min(bounds.y / src.y);
    Vec2::new((src.x * scale).max(1.0), (src.y * scale).max(1.0))
}

pub(super) fn hairline(ui: &mut egui::Ui, color: Color32) {
    let (rect, _) = ui.allocate_exact_size(Vec2::new(ui.available_width(), 1.0), Sense::hover());
    ui.painter().rect_filled(rect, CornerRadius::ZERO, color);
}

pub(super) fn rail_nav_item(
    ui: &mut egui::Ui,
    pal: &Palette,
    tab: WorkbenchTab,
    label: &str,
    dot: Option<Color32>,
    count: Option<&str>,
    selected: bool,
) -> bool {
    let (rect, resp) =
        ui.allocate_exact_size(Vec2::new(ui.available_width(), 42.0), Sense::click());
    let p = ui.painter();
    let color = if selected { pal.accent } else { pal.secondary };
    if selected || resp.hovered() {
        p.rect_filled(
            rect,
            8,
            if selected {
                pal.accent_soft
            } else {
                pal.surface_alt
            },
        );
    }
    if resp.has_focus() {
        p.rect_stroke(
            rect,
            8,
            Stroke::new(1.5_f32, pal.accent),
            egui::StrokeKind::Inside,
        );
    }
    let c = Pos2::new(rect.left() + 21.0, rect.center().y);
    let stroke = Stroke::new(1.5_f32, color);
    let at = |x, y| c + Vec2::new(x, y);
    let line = |a, b| p.line_segment([a, b], stroke);
    match tab {
        WorkbenchTab::Workspace => {
            p.rect_stroke(
                Rect::from_min_max(at(-8., -7.), at(8., 4.)),
                2,
                stroke,
                egui::StrokeKind::Middle,
            );
            line(at(0., 4.), at(0., 7.));
            line(at(-5., 7.), at(5., 7.));
            p.circle_filled(at(0., -1.5), 2.0, color);
        }
        WorkbenchTab::Gallery => {
            for x in [-7.5, 1.5] {
                for y in [-7.5, 1.5] {
                    p.rect_stroke(
                        Rect::from_min_size(at(x, y), Vec2::splat(6.0)),
                        1,
                        stroke,
                        egui::StrokeKind::Middle,
                    );
                }
            }
        }
        WorkbenchTab::Settings => {
            for (y, x) in [(-6., -3.), (0., 3.), (6., -2.)] {
                line(at(-8., y), at(x - 2., y));
                line(at(x + 2., y), at(8., y));
                p.circle_stroke(at(x, y), 2.0, stroke);
            }
        }
    }
    let font = if selected {
        egui::FontId::new(14.0, FontFamily::Name(BOLD_FAMILY.into()))
    } else {
        egui::FontId::proportional(14.0)
    };
    p.text(at(19., 0.), egui::Align2::LEFT_CENTER, label, font, color);
    if let Some(color) = dot {
        p.circle_filled(rect.right_center() - Vec2::new(14.0, 0.0), 3.5, color);
    } else if let Some(count) = count {
        p.text(
            rect.right_center() - Vec2::new(10.0, 0.0),
            egui::Align2::RIGHT_CENTER,
            count,
            egui::FontId::proportional(12.),
            color,
        );
    }
    resp.widget_info(|| {
        egui::WidgetInfo::selected(
            egui::WidgetType::SelectableLabel,
            ui.is_enabled(),
            selected,
            label,
        )
    });
    resp.clicked()
}

pub(super) fn primary_shutter_button(
    ui: &mut egui::Ui,
    label: &str,
    fill: Color32,
) -> egui::Response {
    ui.add(
        egui::Button::new(bold(label, 13.0, Color32::WHITE))
            .fill(fill)
            .stroke(Stroke::NONE)
            .corner_radius(CornerRadius::same(6))
            .min_size(Vec2::new(0.0, 32.0)),
    )
}

pub(super) fn ghost_btn_widget<'a>(pal: &Palette, label: &'a str) -> egui::Button<'a> {
    egui::Button::new(regular(label, 13.0, pal.ink))
        .fill(pal.surface)
        .stroke(Stroke::new(1.0_f32, pal.divider))
        .corner_radius(CornerRadius::same(6))
        .min_size(Vec2::new(0.0, 32.0))
}

pub(super) fn ghost_button(ui: &mut egui::Ui, pal: &Palette, label: &str) -> egui::Response {
    ui.add(ghost_btn_widget(pal, label))
}

pub(super) fn subtle_danger_button(
    ui: &mut egui::Ui,
    pal: &Palette,
    label: &str,
) -> egui::Response {
    ui.add(
        egui::Button::new(regular(label, 13.0, pal.danger))
            .fill(pal.danger_soft)
            .stroke(Stroke::new(1.0_f32, pal.danger.gamma_multiply(0.35)))
            .corner_radius(CornerRadius::same(6))
            .min_size(Vec2::new(0.0, 32.0)),
    )
}

pub(super) fn collapsible_section_toggle(
    ui: &mut egui::Ui,
    pal: &Palette,
    expanded: bool,
    label: &str,
) -> bool {
    ui.horizontal(|ui| {
        let (tri_rect, tri_resp) = ui.allocate_exact_size(Vec2::splat(14.0), Sense::click());
        let lbl_resp =
            ui.add(egui::Label::new(regular(label, 12.0, pal.muted)).sense(Sense::click()));
        let hovered = tri_resp.hovered() || lbl_resp.hovered();
        let color = if hovered { pal.ink } else { pal.muted };
        if hovered {
            ui.ctx().set_cursor_icon(egui::CursorIcon::PointingHand);
        }
        let c = tri_rect.center();
        let pts = if expanded {
            vec![
                egui::pos2(c.x - 4.0, c.y - 2.0),
                egui::pos2(c.x + 4.0, c.y - 2.0),
                egui::pos2(c.x, c.y + 3.0),
            ]
        } else {
            vec![
                egui::pos2(c.x - 2.0, c.y - 4.0),
                egui::pos2(c.x + 3.0, c.y),
                egui::pos2(c.x - 2.0, c.y + 4.0),
            ]
        };
        ui.painter()
            .add(egui::Shape::convex_polygon(pts, color, Stroke::NONE));
        tri_resp.clicked() || lbl_resp.clicked()
    })
    .inner
}

pub(super) fn quiet_link_button(
    ui: &mut egui::Ui,
    label: &str,
    color: Color32,
    hover_color: Color32,
) -> egui::Response {
    inline_action_link_padded(
        ui,
        label,
        12.5,
        color,
        hover_color,
        false,
        Vec2::new(4.0, 2.0),
    )
}

pub(super) fn inline_action_link(
    ui: &mut egui::Ui,
    label: &str,
    size: f32,
    color: Color32,
    hover_color: Color32,
    is_bold: bool,
) -> egui::Response {
    inline_action_link_padded(
        ui,
        label,
        size,
        color,
        hover_color,
        is_bold,
        Vec2::new(2.0, 1.0),
    )
}

pub(super) fn inline_action_link_padded(
    ui: &mut egui::Ui,
    label: &str,
    size: f32,
    color: Color32,
    hover_color: Color32,
    is_bold: bool,
    pad: Vec2,
) -> egui::Response {
    let font_id = if is_bold {
        egui::FontId::new(size, FontFamily::Name(BOLD_FAMILY.into()))
    } else {
        egui::FontId::proportional(size)
    };
    let galley = ui
        .painter()
        .layout_no_wrap(label.to_string(), font_id, Color32::PLACEHOLDER);
    let desired = galley.size() + pad * 2.0;
    let (rect, resp) = ui.allocate_exact_size(desired, Sense::click());
    if ui.is_rect_visible(rect) {
        let draw_color = if resp.hovered() { hover_color } else { color };
        let text_pos = egui::pos2(rect.left() + pad.x, rect.center().y - galley.size().y * 0.5);
        ui.painter().galley(text_pos, galley, draw_color);
    }
    if resp.hovered() {
        ui.ctx().set_cursor_icon(egui::CursorIcon::PointingHand);
    }
    resp
}

pub(super) fn toggle_row(ui: &mut egui::Ui, pal: &Palette, label: &str, value: &mut bool) -> bool {
    let mut changed = false;
    let rtl = ui.layout().prefer_right_to_left();
    ui.horizontal(|ui| {
        if rtl {
            let lbl_resp =
                ui.add(egui::Label::new(regular(label, 12.5, pal.secondary)).sense(Sense::click()));
            if lbl_resp.clicked() {
                *value = !*value;
                changed = true;
            }
            if draw_toggle_switch(ui, pal, value).changed() {
                changed = true;
            }
        } else {
            if draw_toggle_switch(ui, pal, value).changed() {
                changed = true;
            }
            let lbl_resp =
                ui.add(egui::Label::new(regular(label, 12.5, pal.secondary)).sense(Sense::click()));
            if lbl_resp.clicked() {
                *value = !*value;
                changed = true;
            }
        }
    });
    changed
}

pub(super) fn draw_mini_checkbox(
    ui: &mut egui::Ui,
    pal: &Palette,
    checked: &mut bool,
) -> egui::Response {
    let (rect, mut response) = ui.allocate_exact_size(Vec2::splat(15.0), Sense::click());
    if response.clicked() {
        *checked = !*checked;
        response.mark_changed();
    }
    if response.hovered() {
        ui.ctx().set_cursor_icon(egui::CursorIcon::PointingHand);
    }
    if ui.is_rect_visible(rect) {
        let fill = if *checked {
            pal.accent_btn
        } else {
            pal.surface
        };
        let border = if *checked {
            pal.accent_btn
        } else if response.hovered() {
            pal.accent
        } else {
            pal.muted
        };
        ui.painter().rect(
            rect,
            CornerRadius::same(3),
            fill,
            Stroke::new(1.2_f32, border),
            egui::StrokeKind::Inside,
        );
        if *checked {
            let p1 = egui::pos2(rect.left() + 3.5, rect.center().y + 0.5);
            let p2 = egui::pos2(rect.left() + 6.2, rect.bottom() - 4.0);
            let p3 = egui::pos2(rect.right() - 3.2, rect.top() + 4.0);
            ui.painter()
                .line_segment([p1, p2], Stroke::new(1.8_f32, Color32::WHITE));
            ui.painter()
                .line_segment([p2, p3], Stroke::new(1.8_f32, Color32::WHITE));
        }
    }
    response
}

pub(super) fn draw_toggle_switch(
    ui: &mut egui::Ui,
    pal: &Palette,
    on: &mut bool,
) -> egui::Response {
    let desired_size = Vec2::new(36.0, 20.0);
    let (rect, mut response) = ui.allocate_exact_size(desired_size, Sense::click());
    if response.clicked() {
        *on = !*on;
        response.mark_changed();
    }
    if response.has_focus() {
        ui.painter().rect_stroke(
            rect.expand(3.0),
            12,
            Stroke::new(1.5_f32, pal.accent),
            egui::StrokeKind::Outside,
        );
    }
    if ui.is_rect_visible(rect) {
        let how_on = ui.ctx().animate_bool_responsive(response.id, *on);
        let radius = rect.height() * 0.5;
        let bg = if *on {
            pal.accent_btn
        } else {
            pal.muted.gamma_multiply(0.72)
        };
        ui.painter()
            .rect_filled(rect, CornerRadius::same(radius as u8), bg);
        let circle_x = egui::lerp((rect.left() + radius)..=(rect.right() - radius), how_on);
        let center = egui::pos2(circle_x, rect.center().y);
        ui.painter()
            .circle_filled(center, radius - 2.8, Color32::WHITE);
    }
    response
}
