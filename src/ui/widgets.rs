//! Custom-painted Obsidian Studio widgets (`DESIGN.md §7.2 & §7.3`).

use egui::{
    epaint::Vertex, pos2, vec2, Align2, Color32, CornerRadius, Id, Mesh, Order, Pos2, Rect,
    Response, Sense, Shape, Stroke, StrokeKind, Ui, Vec2,
};

use super::icons::{paint_icon, Icon};
use super::theme::{self, font_inter_medium, font_inter_semibold, font_mono};

/// Exact pixel width of a [`studio_segmented_control`] for layout centering.
pub fn studio_segmented_control_width<T: Copy + PartialEq>(
    ui: &Ui,
    items: &[(T, Option<Icon>, &str)],
) -> f32 {
    if items.is_empty() {
        return 0.0;
    }
    let inner_w: f32 = items
        .iter()
        .map(|&(_, icon, label)| {
            let text_w = ui
                .painter()
                .layout_no_wrap(
                    label.to_owned(),
                    font_inter_semibold(12.0),
                    theme::ON_SURFACE,
                )
                .size()
                .x;
            let icon_w = if icon.is_some() { 15.0 } else { 0.0 };
            10.0 + icon_w + text_w + 10.0
        })
        .sum();
    let gaps = 2.0 * (items.len().saturating_sub(1) as f32);
    2.0 + inner_w + gaps + 2.0
}

/// Recessed `#0c0e11` segmented pill container (`28px` exact outer height) with
/// `#282a2d` active segment and `#4edea3` text.
pub fn studio_segmented_control<T: Copy + PartialEq>(
    ui: &mut Ui,
    current: &mut T,
    items: &[(T, Option<Icon>, &str)],
    enabled: bool,
) -> bool {
    let mut changed = false;
    let total_w = studio_segmented_control_width(ui, items);
    let (outer_rect, _) = ui.allocate_exact_size(vec2(total_w, 28.0), Sense::hover());

    ui.painter().rect(
        outer_rect,
        CornerRadius::same(7),
        theme::SURFACE_LOWEST,
        Stroke::new(1.0_f32, theme::OUTLINE_VARIANT),
        StrokeKind::Inside,
    );

    let mut cur_x = outer_rect.left() + 2.0;
    let seg_top = outer_rect.top() + 2.0;
    let seg_h = 24.0;
    let sense = if enabled {
        Sense::click()
    } else {
        Sense::hover()
    };

    for (idx, &(val, icon, label)) in items.iter().enumerate() {
        let active = *current == val;
        let measured_w = ui
            .painter()
            .layout_no_wrap(
                label.to_owned(),
                font_inter_semibold(12.0),
                theme::ON_SURFACE,
            )
            .size()
            .x;
        let text_galley = ui.painter().layout_no_wrap(
            label.to_owned(),
            if active {
                font_inter_semibold(12.0)
            } else {
                font_inter_medium(12.0)
            },
            if !enabled {
                theme::OUTLINE
            } else if active {
                theme::PRIMARY
            } else {
                theme::ON_SURFACE_VARIANT
            },
        );
        let icon_w = if icon.is_some() { 15.0 } else { 0.0 };
        let w = 10.0 + icon_w + measured_w + 10.0;
        let rect = Rect::from_min_size(pos2(cur_x, seg_top), vec2(w, seg_h));
        let resp = ui.interact(rect, ui.id().with(("seg_item", idx, label)), sense);
        resp.widget_info(|| {
            egui::WidgetInfo::selected(egui::WidgetType::Button, enabled, active, label)
        });
        let hovered = enabled && resp.hovered();

        if active {
            ui.painter()
                .rect_filled(rect, CornerRadius::same(5), theme::SURFACE_HIGH);
        } else if hovered {
            ui.painter().rect_filled(
                rect,
                CornerRadius::same(5),
                Color32::from_rgba_unmultiplied(40, 42, 45, 140),
            );
        }

        let content_w = icon_w + text_galley.size().x;
        let mut x = rect.center().x - content_w * 0.5;
        let fg = if !enabled {
            theme::OUTLINE
        } else if active {
            theme::PRIMARY
        } else if hovered {
            theme::ON_SURFACE
        } else {
            theme::ON_SURFACE_VARIANT
        };

        if let Some(ic) = icon {
            let ir = Rect::from_center_size(pos2(x + 6.0, rect.center().y), vec2(12.0, 12.0));
            paint_icon(ui.painter(), ir, ic, fg);
            x += icon_w;
        }

        let text_pos = pos2(x, rect.center().y - text_galley.size().y * 0.5);
        ui.painter().galley(text_pos, text_galley, fg);

        if enabled && resp.clicked() && !active {
            *current = val;
            changed = true;
        }

        cur_x += w + 2.0;
    }

    changed
}

/// TopNavBar / Sub-toolbar toggle pill (`Heatmap`, `AF Box`).
pub fn studio_toggle_pill(
    ui: &mut Ui,
    label: &str,
    icon: Option<Icon>,
    active: bool,
    enabled: bool,
) -> Response {
    let fg = if !enabled {
        theme::OUTLINE
    } else if active {
        theme::PRIMARY
    } else {
        theme::ON_SURFACE_VARIANT
    };
    let icon_only = label.is_empty() && icon.is_some();
    let galley = ui
        .painter()
        .layout_no_wrap(label.to_owned(), font_inter_medium(12.0), fg);
    let icon_w = if icon.is_some() { 16.0 } else { 0.0 };
    let w = if icon_only {
        28.0
    } else {
        10.0 + icon_w + galley.size().x + 10.0
    };
    let h = 28.0;

    let sense = if enabled {
        Sense::click()
    } else {
        Sense::hover()
    };
    let (rect, resp) = ui.allocate_exact_size(vec2(w, h), sense);
    resp.widget_info(|| {
        egui::WidgetInfo::selected(egui::WidgetType::Button, enabled, active, label)
    });

    let hovered = enabled && resp.hovered();
    let (bg, border) = if !enabled {
        (theme::SURFACE_CONTAINER, theme::OUTLINE_VARIANT)
    } else if active {
        (theme::PRIMARY_TINT_BG, theme::PRIMARY_CONTAINER)
    } else if hovered {
        (theme::SURFACE_HIGH, theme::OUTLINE)
    } else {
        (theme::SURFACE_CONTAINER, theme::OUTLINE_VARIANT)
    };

    ui.painter().rect(
        rect,
        CornerRadius::same(6),
        bg,
        Stroke::new(1.0_f32, border),
        StrokeKind::Inside,
    );

    let draw_fg = if hovered && !active {
        theme::ON_SURFACE
    } else {
        fg
    };
    if icon_only {
        if let Some(ic) = icon {
            let ir = Rect::from_center_size(rect.center(), vec2(13.0, 13.0));
            paint_icon(ui.painter(), ir, ic, draw_fg);
        }
    } else {
        let mut x = rect.left() + 10.0;
        if let Some(ic) = icon {
            let ir = Rect::from_center_size(pos2(x + 6.0, rect.center().y), vec2(12.0, 12.0));
            paint_icon(ui.painter(), ir, ic, draw_fg);
            x += icon_w;
        }
        ui.painter().galley(
            pos2(x, rect.center().y - galley.size().y * 0.5),
            galley,
            draw_fg,
        );
    }
    resp
}

/// TopNavBar primary CTA button (`Export JPG`) — emerald solid `#10b981` with `#003824` text.
pub fn studio_cta_button(
    ui: &mut Ui,
    label: &str,
    icon: Option<Icon>,
    enabled: bool,
    full_width: bool,
) -> Response {
    let fg = if enabled {
        theme::ON_PRIMARY
    } else {
        theme::OUTLINE
    };
    let galley = ui
        .painter()
        .layout_no_wrap(label.to_owned(), font_inter_semibold(12.0), fg);
    let icon_w = if icon.is_some() { 17.0 } else { 0.0 };
    let content_w = icon_w + galley.size().x;
    let w = if full_width {
        ui.available_width().max(content_w + 24.0)
    } else {
        content_w + 22.0
    };
    let h = if full_width { 36.0 } else { 28.0 };

    let sense = if enabled {
        Sense::click()
    } else {
        Sense::hover()
    };
    let (rect, resp) = ui.allocate_exact_size(vec2(w, h), sense);
    resp.widget_info(|| egui::WidgetInfo::labeled(egui::WidgetType::Button, enabled, label));

    let hovered = enabled && resp.hovered();
    let (bg, border) = if !enabled {
        (theme::SURFACE_CONTAINER, theme::OUTLINE_VARIANT)
    } else if hovered {
        (theme::PRIMARY_CONTAINER_HOVER, theme::PRIMARY)
    } else {
        (theme::PRIMARY_CONTAINER, theme::PRIMARY_CONTAINER)
    };

    ui.painter().rect(
        rect,
        CornerRadius::same(6),
        bg,
        Stroke::new(1.0_f32, border),
        StrokeKind::Inside,
    );

    let mut x = rect.center().x - content_w * 0.5;
    if let Some(ic) = icon {
        let ir = Rect::from_center_size(pos2(x + 6.5, rect.center().y), vec2(13.0, 13.0));
        paint_icon(ui.painter(), ir, ic, fg);
        x += icon_w;
    }
    ui.painter()
        .galley(pos2(x, rect.center().y - galley.size().y * 0.5), galley, fg);
    resp
}

/// Square icon-only button (`28×28`, e.g. TopNavBar overflow `···` or modal `close`).
pub fn studio_icon_button(ui: &mut Ui, icon: Icon, active: bool, tooltip: &str) -> Response {
    let (rect, resp) = ui.allocate_exact_size(vec2(28.0, 28.0), Sense::click());
    resp.widget_info(|| egui::WidgetInfo::labeled(egui::WidgetType::Button, true, tooltip));
    let hovered = resp.hovered();
    let (bg, border, fg) = if active {
        (
            theme::PRIMARY_TINT_BG,
            theme::PRIMARY_CONTAINER,
            theme::PRIMARY,
        )
    } else if hovered {
        (theme::SURFACE_HIGH, theme::OUTLINE, theme::ON_SURFACE)
    } else {
        (
            theme::SURFACE_CONTAINER,
            theme::OUTLINE_VARIANT,
            theme::ON_SURFACE_VARIANT,
        )
    };
    ui.painter().rect(
        rect,
        CornerRadius::same(6),
        bg,
        Stroke::new(1.0_f32, border),
        StrokeKind::Inside,
    );
    paint_icon(ui.painter(), rect.shrink(6.0), icon, fg);
    resp.on_hover_text(tooltip)
}

/// Compact pill toggle switch (`32×18px`) for the Overflow RAW Pipeline popover.
pub fn studio_switch(
    ui: &mut Ui,
    on: &mut bool,
    accent: Color32,
    label_for_a11y: &str,
) -> Response {
    let enabled = ui.is_enabled();
    let sense = if enabled {
        Sense::click()
    } else {
        Sense::hover()
    };
    let (rect, mut resp) = ui.allocate_exact_size(vec2(32.0, 18.0), sense);
    resp.widget_info(|| {
        egui::WidgetInfo::selected(egui::WidgetType::Checkbox, enabled, *on, label_for_a11y)
    });
    if enabled && resp.clicked() {
        *on = !*on;
        resp.mark_changed();
    }
    let track_fill = if !enabled {
        theme::SURFACE_CONTAINER
    } else if *on {
        accent
    } else {
        theme::SURFACE_HIGHEST
    };
    let border = if !enabled {
        theme::OUTLINE_VARIANT
    } else if *on {
        accent
    } else {
        theme::OUTLINE_VARIANT
    };
    ui.painter().rect(
        rect,
        CornerRadius::same(9),
        track_fill,
        Stroke::new(1.0_f32, border),
        StrokeKind::Inside,
    );
    let knob_x = if *on && enabled {
        rect.right() - 9.0
    } else {
        rect.left() + 9.0
    };
    let knob_color = if enabled {
        Color32::WHITE
    } else {
        theme::OUTLINE
    };
    ui.painter()
        .circle_filled(pos2(knob_x, rect.center().y), 6.5, knob_color);
    resp
}

/// Studio slider (`DESIGN.md §7.3`): `2px` `#3c4a42` track, `10px` `#e2e2e6`
/// circular thumb with `2px` `#0c0e11` stroke (hover `#4edea3`), double-click resets.
pub fn studio_slider(
    ui: &mut Ui,
    value: &mut f32,
    range: std::ops::RangeInclusive<f32>,
    default_value: f32,
    step: f32,
    enabled: bool,
    a11y_label: &str,
) -> Response {
    let desired_w = ui.available_width().max(60.0);
    let (rect, mut resp) = ui.allocate_exact_size(
        vec2(desired_w, 20.0),
        if enabled {
            Sense::click_and_drag()
        } else {
            Sense::hover()
        },
    );
    resp.widget_info(|| egui::WidgetInfo::slider(enabled, f64::from(*value), a11y_label));

    let min = *range.start();
    let max = *range.end();
    let span = (max - min).max(f32::EPSILON);

    let pad_x = 6.0;
    let track_left = rect.left() + pad_x;
    let track_right = (rect.right() - pad_x).max(track_left + 1.0);
    let track_w = track_right - track_left;

    if enabled {
        if resp.double_clicked() {
            if (*value - default_value).abs() > f32::EPSILON {
                *value = default_value;
                resp.mark_changed();
            }
        } else if resp.dragged() || resp.clicked() {
            if let Some(pos) = resp.interact_pointer_pos() {
                let t = ((pos.x - track_left) / track_w).clamp(0.0, 1.0);
                let mut next = min + t * span;
                if step > 0.0 {
                    next = (next / step).round() * step;
                }
                next = next.clamp(min, max);
                if (*value - next).abs() > f32::EPSILON {
                    *value = next;
                    resp.mark_changed();
                }
            }
        }
    }

    let t = ((*value - min) / span).clamp(0.0, 1.0);
    let zero_t = ((default_value - min) / span).clamp(0.0, 1.0);
    let cy = rect.center().y;

    // Base track (2px #3c4a42)
    let track_rect = Rect::from_min_max(pos2(track_left, cy - 1.0), pos2(track_right, cy + 1.0));
    ui.painter().rect_filled(
        track_rect,
        CornerRadius::same(1),
        if enabled {
            theme::OUTLINE_VARIANT
        } else {
            theme::SURFACE_HIGHEST
        },
    );

    // Subtle active fill from default/zero to current thumb
    if enabled && (t - zero_t).abs() > 0.005 {
        let x0 = track_left + zero_t.min(t) * track_w;
        let x1 = track_left + zero_t.max(t) * track_w;
        ui.painter().rect_filled(
            Rect::from_min_max(pos2(x0, cy - 1.0), pos2(x1, cy + 1.0)),
            CornerRadius::same(1),
            theme::PRIMARY,
        );
    }

    // Thumb (10px circle, 2px #0c0e11 stroke)
    let thumb_x = track_left + t * track_w;
    let thumb_fill = if !enabled {
        theme::OUTLINE
    } else if resp.hovered() || resp.dragged() {
        theme::PRIMARY
    } else {
        theme::ON_SURFACE
    };
    ui.painter().circle(
        pos2(thumb_x, cy),
        5.0,
        thumb_fill,
        Stroke::new(2.0_f32, theme::SURFACE_LOWEST),
    );

    resp
}

/// Studio Kelvin white-balance slider (`DESIGN.md §7.3`): log-Kelvin mapping over
/// `2000 K..=50000 K`, `50 K` drag step, double-click resets to `as_shot_kelvin`,
/// `2px` cool-to-warm track (`#4ea8de -> #8a939e -> #e8a848`), subtle As-Shot tick,
/// and `10px` studio circular thumb with `2px` `#0c0e11` stroke.
pub fn studio_kelvin_slider(
    ui: &mut Ui,
    value: &mut f32,
    as_shot_kelvin: f32,
    enabled: bool,
    a11y_label: &str,
) -> Response {
    use rawpicker::wb::{kelvin_to_slider_t, slider_t_to_kelvin, WB_TEMP_MAX_K, WB_TEMP_MIN_K};

    let desired_w = ui.available_width().max(60.0);
    let (rect, mut resp) = ui.allocate_exact_size(
        vec2(desired_w, 20.0),
        if enabled {
            Sense::click_and_drag()
        } else {
            Sense::hover()
        },
    );
    resp.widget_info(|| egui::WidgetInfo::slider(enabled, f64::from(*value), a11y_label));

    let pad_x = 6.0;
    let track_left = rect.left() + pad_x;
    let track_right = (rect.right() - pad_x).max(track_left + 1.0);
    let track_w = track_right - track_left;

    if enabled {
        if resp.double_clicked() {
            let target = as_shot_kelvin.clamp(WB_TEMP_MIN_K, WB_TEMP_MAX_K);
            *value = target;
            resp.mark_changed();
        } else if resp.dragged() || resp.clicked() {
            if let Some(pos) = resp.interact_pointer_pos() {
                let t = ((pos.x - track_left) / track_w).clamp(0.0, 1.0);
                let raw_k = slider_t_to_kelvin(t);
                let next = ((raw_k / 50.0).round() * 50.0).clamp(WB_TEMP_MIN_K, WB_TEMP_MAX_K);
                if (*value - next).abs() > f32::EPSILON {
                    *value = next;
                    resp.mark_changed();
                }
            }
        }
    }

    let t = kelvin_to_slider_t(*value);
    let cy = rect.center().y;
    let top_y = cy - 1.0;
    let bot_y = cy + 1.0;

    if enabled {
        // 2px cool-to-warm horizontal gradient track (#4ea8de -> #8a939e -> #e8a848)
        let cool = Color32::from_rgb(0x4e, 0xa8, 0xde);
        let neutral = Color32::from_rgb(0x8a, 0x93, 0x9e);
        let warm = Color32::from_rgb(0xe8, 0xa8, 0x48);
        let mid_x = 0.5 * (track_left + track_right);
        let mut mesh = Mesh::default();
        mesh.vertices.push(Vertex {
            pos: pos2(track_left, top_y),
            uv: Pos2::ZERO,
            color: cool,
        });
        mesh.vertices.push(Vertex {
            pos: pos2(mid_x, top_y),
            uv: Pos2::ZERO,
            color: neutral,
        });
        mesh.vertices.push(Vertex {
            pos: pos2(track_right, top_y),
            uv: Pos2::ZERO,
            color: warm,
        });
        mesh.vertices.push(Vertex {
            pos: pos2(track_left, bot_y),
            uv: Pos2::ZERO,
            color: cool,
        });
        mesh.vertices.push(Vertex {
            pos: pos2(mid_x, bot_y),
            uv: Pos2::ZERO,
            color: neutral,
        });
        mesh.vertices.push(Vertex {
            pos: pos2(track_right, bot_y),
            uv: Pos2::ZERO,
            color: warm,
        });
        mesh.indices
            .extend_from_slice(&[0, 1, 4, 0, 4, 3, 1, 2, 5, 1, 5, 4]);
        ui.painter().add(Shape::mesh(mesh));

        // Subtle tick at As-Shot Kelvin position
        if as_shot_kelvin.is_finite() {
            let as_shot_t = kelvin_to_slider_t(as_shot_kelvin);
            let tick_x = track_left + as_shot_t * track_w;
            ui.painter().line_segment(
                [pos2(tick_x, cy - 3.5), pos2(tick_x, cy + 3.5)],
                Stroke::new(1.0_f32, theme::ON_SURFACE_VARIANT.gamma_multiply(0.7)),
            );
        }
    } else {
        let track_rect = Rect::from_min_max(pos2(track_left, top_y), pos2(track_right, bot_y));
        ui.painter()
            .rect_filled(track_rect, CornerRadius::same(1), theme::SURFACE_HIGHEST);
    }

    // Thumb (10px circle, 2px #0c0e11 stroke)
    let thumb_x = track_left + t * track_w;
    let thumb_fill = if !enabled {
        theme::OUTLINE
    } else if resp.hovered() || resp.dragged() {
        theme::PRIMARY
    } else {
        theme::ON_SURFACE
    };
    ui.painter().circle(
        pos2(thumb_x, cy),
        5.0,
        thumb_fill,
        Stroke::new(2.0_f32, theme::SURFACE_LOWEST),
    );

    resp
}

/// Standard Obsidian Studio card frame (`bg: #1a1c1f`, `1px #3c4a42`, `rounded: 12px`, `p: 12px`).
pub fn studio_card_frame() -> egui::Frame {
    egui::Frame::new()
        .fill(theme::SURFACE_LOW)
        .stroke(Stroke::new(1.0_f32, theme::OUTLINE_VARIANT))
        .corner_radius(CornerRadius::same(12))
        .inner_margin(egui::Margin::same(12))
}

/// Amber-accented card frame for Nikon Z8/Z9 Black Level Fix (`DESIGN.md §5.3`).
pub fn studio_amber_card_frame() -> egui::Frame {
    egui::Frame::new()
        .fill(theme::AMBER_CARD_BG)
        .stroke(Stroke::new(1.0_f32, theme::AMBER_BORDER))
        .corner_radius(CornerRadius::same(10))
        .inner_margin(egui::Margin::same(12))
}

/// Draws a vertical 2-stop gradient mesh (`transparent -> rgba(0,0,0,217)`) over
/// the bottom `height` pixels of a filmstrip thumbnail (`DESIGN.md §7.2`).
pub fn paint_bottom_gradient(painter: &egui::Painter, rect: Rect, height: f32) {
    let top_y = (rect.bottom() - height).max(rect.top());
    let grad_rect = Rect::from_min_max(pos2(rect.left(), top_y), rect.right_bottom());
    let top_col = Color32::from_rgba_unmultiplied(0, 0, 0, 0);
    let bot_col = Color32::from_rgba_unmultiplied(0, 0, 0, 217);

    let mut mesh = Mesh::default();
    mesh.vertices.push(Vertex {
        pos: grad_rect.left_top(),
        uv: Pos2::ZERO,
        color: top_col,
    });
    mesh.vertices.push(Vertex {
        pos: grad_rect.right_top(),
        uv: Pos2::ZERO,
        color: top_col,
    });
    mesh.vertices.push(Vertex {
        pos: grad_rect.right_bottom(),
        uv: Pos2::ZERO,
        color: bot_col,
    });
    mesh.vertices.push(Vertex {
        pos: grad_rect.left_bottom(),
        uv: Pos2::ZERO,
        color: bot_col,
    });
    mesh.indices.extend_from_slice(&[0, 1, 2, 0, 2, 3]);
    painter.add(Shape::mesh(mesh));
}

/// Full-viewport dimmed modal scrim + centered dialog container (`DESIGN.md §5.4 & §7.2`).
/// Returns `true` if the user clicked the scrim or pressed Escape to request closing.
pub fn show_studio_modal(
    ctx: &egui::Context,
    id: &str,
    width: f32,
    title: &str,
    subtitle: &str,
    body: impl FnOnce(&mut Ui),
    footer: impl FnOnce(&mut Ui),
) -> bool {
    let mut close_requested = false;
    let screen = ctx.content_rect();

    // Dimmed backdrop that blocks clicks behind the modal
    egui::Area::new(Id::new(id).with("scrim"))
        .order(Order::Foreground)
        .fixed_pos(screen.left_top())
        .show(ctx, |ui| {
            let (rect, resp) = ui.allocate_exact_size(screen.size(), Sense::click());
            ui.painter()
                .rect_filled(rect, CornerRadius::ZERO, theme::MODAL_SCRIM);
            if resp.clicked() {
                close_requested = true;
            }
        });

    if ctx.input(|i| i.key_pressed(egui::Key::Escape)) {
        close_requested = true;
    }

    egui::Area::new(Id::new(id).with("dialog"))
        .order(Order::Foreground)
        .anchor(Align2::CENTER_CENTER, Vec2::ZERO)
        .show(ctx, |ui| {
            let modal_frame = egui::Frame::new()
                .fill(theme::SURFACE_LOW)
                .stroke(Stroke::new(1.0_f32, theme::OUTLINE_VARIANT))
                .corner_radius(CornerRadius::same(12))
                .shadow(theme::popup_shadow());

            modal_frame.show(ui, |ui| {
                ui.set_width(width);
                ui.spacing_mut().item_spacing.y = 0.0;

                // Header (#1e2023)
                egui::Frame::new()
                    .fill(theme::SURFACE_CONTAINER)
                    .corner_radius(CornerRadius {
                        nw: 12,
                        ne: 12,
                        sw: 0,
                        se: 0,
                    })
                    .inner_margin(egui::Margin::symmetric(20, 14))
                    .show(ui, |ui| {
                        ui.horizontal(|ui| {
                            ui.vertical(|ui| {
                                ui.spacing_mut().item_spacing.y = 2.0;
                                ui.label(
                                    egui::RichText::new(title)
                                        .font(font_inter_semibold(16.0))
                                        .color(theme::ON_SURFACE),
                                );
                                if !subtitle.is_empty() {
                                    ui.label(
                                        egui::RichText::new(subtitle)
                                            .font(font_mono(11.5))
                                            .color(theme::ON_SURFACE_VARIANT),
                                    );
                                }
                            });
                            ui.with_layout(
                                egui::Layout::right_to_left(egui::Align::Center),
                                |ui| {
                                    if studio_icon_button(ui, Icon::Close, false, "Close").clicked()
                                    {
                                        close_requested = true;
                                    }
                                },
                            );
                        });
                    });

                // Header bottom 1px hairline
                let (sep_rect, _) = ui.allocate_exact_size(vec2(width, 1.0), Sense::hover());
                ui.painter()
                    .rect_filled(sep_rect, CornerRadius::ZERO, theme::OUTLINE_VARIANT);

                // Body (#1a1c1f)
                egui::Frame::new()
                    .fill(theme::SURFACE_LOW)
                    .inner_margin(egui::Margin::symmetric(20, 16))
                    .show(ui, |ui| {
                        ui.spacing_mut().item_spacing = vec2(8.0, 10.0);
                        body(ui);
                    });

                // Footer top 1px hairline
                let (fsep_rect, _) = ui.allocate_exact_size(vec2(width, 1.0), Sense::hover());
                ui.painter()
                    .rect_filled(fsep_rect, CornerRadius::ZERO, theme::OUTLINE_VARIANT);

                // Footer (#1e2023)
                egui::Frame::new()
                    .fill(theme::SURFACE_CONTAINER)
                    .corner_radius(CornerRadius {
                        nw: 0,
                        ne: 0,
                        sw: 12,
                        se: 12,
                    })
                    .inner_margin(egui::Margin::symmetric(20, 12))
                    .show(ui, |ui| {
                        footer(ui);
                    });
            });
        });

    close_requested
}
