//! Crisp vector icons painted with `egui::Painter` to match the Material
//! Symbols Outlined glyphs specified in `DESIGN.md §3 & §7.1`.

use egui::{Color32, CornerRadius, Painter, Pos2, Rect, Stroke, Vec2, pos2, vec2};

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Icon {
    BrandAperture,
    Folder,
    Grid,
    Single,
    Download,
    MoreHoriz,
    Sparkle,
    Sort,
    Focus,
    Heatmap,
    FitScreen,
    Check,
    Close,
    ChevronDown,
    Info,
    Cloud,
}

pub fn paint_icon(painter: &Painter, rect: Rect, icon: Icon, color: Color32) {
    let c = rect.center();
    let s = rect.width().min(rect.height());
    let sw = (s * 0.105).clamp(1.15, 1.8);
    let stroke = Stroke::new(sw, color);

    match icon {
        Icon::BrandAperture => {
            // Focus brackets + inner circle/aperture mark
            let r = rect.shrink(s * 0.12);
            let arm = r.width() * 0.28;
            paint_corner_brackets(painter, r, arm, Stroke::new(sw * 1.1, color));
            painter.circle_stroke(c, s * 0.18, Stroke::new(sw, color));
            painter.circle_filled(c, s * 0.06, color);
        }
        Icon::Folder => {
            let w = s * 0.80;
            let h = s * 0.62;
            let x0 = c.x - w * 0.5;
            let y0 = c.y - h * 0.5;
            let tab_w = w * 0.38;
            let tab_h = h * 0.22;
            let pts = vec![
                pos2(x0, y0 + tab_h),
                pos2(x0, y0),
                pos2(x0 + tab_w, y0),
                pos2(x0 + tab_w + tab_h * 0.7, y0 + tab_h),
                pos2(x0 + w, y0 + tab_h),
                pos2(x0 + w, y0 + h),
                pos2(x0, y0 + h),
                pos2(x0, y0 + tab_h),
            ];
            painter.add(egui::Shape::line(pts, stroke));
        }
        Icon::Grid => {
            let pad = s * 0.16;
            let gap = s * 0.10;
            let cell = (s - pad * 2.0 - gap) * 0.5;
            let x0 = rect.left() + pad;
            let y0 = rect.top() + pad;
            for r in 0..2 {
                for col in 0..2 {
                    let b = Rect::from_min_size(
                        pos2(x0 + col as f32 * (cell + gap), y0 + r as f32 * (cell + gap)),
                        vec2(cell, cell),
                    );
                    painter.rect_stroke(
                        b,
                        CornerRadius::same(1),
                        stroke,
                        egui::StrokeKind::Middle,
                    );
                }
            }
        }
        Icon::Single => {
            let r = rect.shrink(s * 0.16);
            paint_corner_brackets(painter, r, r.width() * 0.30, stroke);
        }
        Icon::Download => {
            let top = c.y - s * 0.30;
            let mid = c.y + s * 0.12;
            let bot = c.y + s * 0.30;
            let hw = s * 0.28;
            painter.line_segment([pos2(c.x, top), pos2(c.x, mid)], stroke);
            painter.line_segment([pos2(c.x - hw * 0.65, mid - hw * 0.55), pos2(c.x, mid)], stroke);
            painter.line_segment([pos2(c.x + hw * 0.65, mid - hw * 0.55), pos2(c.x, mid)], stroke);
            painter.line_segment([pos2(c.x - hw, bot), pos2(c.x + hw, bot)], stroke);
        }
        Icon::MoreHoriz => {
            let r = (s * 0.085).clamp(1.2, 2.0);
            let dx = s * 0.24;
            painter.circle_filled(pos2(c.x - dx, c.y), r, color);
            painter.circle_filled(c, r, color);
            painter.circle_filled(pos2(c.x + dx, c.y), r, color);
        }
        Icon::Sparkle => {
            let r = s * 0.34;
            let ir = s * 0.11;
            let pts = vec![
                pos2(c.x, c.y - r),
                pos2(c.x + ir, c.y - ir),
                pos2(c.x + r, c.y),
                pos2(c.x + ir, c.y + ir),
                pos2(c.x, c.y + r),
                pos2(c.x - ir, c.y + ir),
                pos2(c.x - r, c.y),
                pos2(c.x - ir, c.y - ir),
                pos2(c.x, c.y - r),
            ];
            painter.add(egui::Shape::line(pts, stroke));
        }
        Icon::Sort => {
            let x0 = c.x - s * 0.30;
            let dy = s * 0.22;
            painter.line_segment([pos2(x0, c.y - dy), pos2(x0 + s * 0.60, c.y - dy)], stroke);
            painter.line_segment([pos2(x0, c.y), pos2(x0 + s * 0.42, c.y)], stroke);
            painter.line_segment([pos2(x0, c.y + dy), pos2(x0 + s * 0.24, c.y + dy)], stroke);
        }
        Icon::Focus => {
            let r = rect.shrink(s * 0.14);
            paint_corner_brackets(painter, r, r.width() * 0.26, stroke);
            painter.circle_filled(c, (s * 0.10).clamp(1.4, 2.4), color);
        }
        Icon::Heatmap => {
            let r = rect.shrink(s * 0.16);
            painter.rect_stroke(r, CornerRadius::same(2), stroke, egui::StrokeKind::Middle);
            let step = r.width() / 3.0;
            for i in 1..3 {
                let x = r.left() + step * i as f32;
                let y = r.top() + step * i as f32;
                painter.line_segment([pos2(x, r.top()), pos2(x, r.bottom())], Stroke::new(sw * 0.75, color));
                painter.line_segment([pos2(r.left(), y), pos2(r.right(), y)], Stroke::new(sw * 0.75, color));
            }
        }
        Icon::FitScreen => {
            let r = rect.shrink(s * 0.16);
            paint_corner_brackets(painter, r, r.width() * 0.28, stroke);
            let inner = rect.shrink(s * 0.33);
            painter.rect_stroke(inner, CornerRadius::same(1), Stroke::new(sw * 0.85, color), egui::StrokeKind::Middle);
        }
        Icon::Check => {
            let p1 = pos2(c.x - s * 0.26, c.y + s * 0.02);
            let p2 = pos2(c.x - s * 0.06, c.y + s * 0.22);
            let p3 = pos2(c.x + s * 0.28, c.y - s * 0.20);
            painter.line_segment([p1, p2], stroke);
            painter.line_segment([p2, p3], stroke);
        }
        Icon::Close => {
            let d = s * 0.24;
            painter.line_segment([pos2(c.x - d, c.y - d), pos2(c.x + d, c.y + d)], stroke);
            painter.line_segment([pos2(c.x + d, c.y - d), pos2(c.x - d, c.y + d)], stroke);
        }
        Icon::ChevronDown => {
            let hw = s * 0.22;
            let hh = s * 0.11;
            painter.line_segment([pos2(c.x - hw, c.y - hh), pos2(c.x, c.y + hh)], stroke);
            painter.line_segment([pos2(c.x, c.y + hh), pos2(c.x + hw, c.y - hh)], stroke);
        }
        Icon::Info => {
            painter.circle_stroke(c, s * 0.34, stroke);
            painter.circle_filled(pos2(c.x, c.y - s * 0.14), (s * 0.055).clamp(1.0, 1.5), color);
            painter.line_segment([pos2(c.x, c.y - s * 0.02), pos2(c.x, c.y + s * 0.18)], stroke);
        }
        Icon::Cloud => {
            let r = s * 0.20;
            painter.circle_stroke(pos2(c.x - r * 0.65, c.y + r * 0.2), r * 0.72, stroke);
            painter.circle_stroke(pos2(c.x + r * 0.1, c.y - r * 0.15), r * 0.90, stroke);
            painter.circle_stroke(pos2(c.x + r * 0.85, c.y + r * 0.25), r * 0.65, stroke);
            painter.line_segment(
                [pos2(c.x - r * 1.15, c.y + r * 0.90), pos2(c.x + r * 1.30, c.y + r * 0.90)],
                stroke,
            );
        }
    }
}

fn paint_corner_brackets(painter: &Painter, r: Rect, arm: f32, stroke: Stroke) {
    let corners: [(Pos2, Vec2, Vec2); 4] = [
        (r.left_top(), vec2(arm, 0.0), vec2(0.0, arm)),
        (r.right_top(), vec2(-arm, 0.0), vec2(0.0, arm)),
        (r.left_bottom(), vec2(arm, 0.0), vec2(0.0, -arm)),
        (r.right_bottom(), vec2(-arm, 0.0), vec2(0.0, -arm)),
    ];
    for (p, dx, dy) in corners {
        painter.line_segment([p, p + dx], stroke);
        painter.line_segment([p, p + dy], stroke);
    }
}
