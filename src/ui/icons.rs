//! Crisp vector icons painted with `egui::Painter` to match the Material
//! Symbols Outlined glyphs specified in `DESIGN.md §3 & §7.1`.

use egui::{pos2, vec2, Color32, CornerRadius, Painter, Pos2, Rect, Stroke, Vec2};

use super::theme;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Icon {
    BrandAperture,
    Folder,
    Grid,
    Single,
    Download,
    MoreHoriz,
    Focus,
    Heatmap,
    Check,
    Close,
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
                    painter.rect_stroke(b, CornerRadius::same(1), stroke, egui::StrokeKind::Middle);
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
            painter.line_segment(
                [pos2(c.x - hw * 0.65, mid - hw * 0.55), pos2(c.x, mid)],
                stroke,
            );
            painter.line_segment(
                [pos2(c.x + hw * 0.65, mid - hw * 0.55), pos2(c.x, mid)],
                stroke,
            );
            painter.line_segment([pos2(c.x - hw, bot), pos2(c.x + hw, bot)], stroke);
        }
        Icon::MoreHoriz => {
            let r = (s * 0.085).clamp(1.2, 2.0);
            let dx = s * 0.24;
            painter.circle_filled(pos2(c.x - dx, c.y), r, color);
            painter.circle_filled(c, r, color);
            painter.circle_filled(pos2(c.x + dx, c.y), r, color);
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
                painter.line_segment(
                    [pos2(x, r.top()), pos2(x, r.bottom())],
                    Stroke::new(sw * 0.75, color),
                );
                painter.line_segment(
                    [pos2(r.left(), y), pos2(r.right(), y)],
                    Stroke::new(sw * 0.75, color),
                );
            }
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
        Icon::Info => {
            painter.circle_stroke(c, s * 0.34, stroke);
            painter.circle_filled(
                pos2(c.x, c.y - s * 0.14),
                (s * 0.055).clamp(1.0, 1.5),
                color,
            );
            painter.line_segment(
                [pos2(c.x, c.y - s * 0.02), pos2(c.x, c.y + s * 0.18)],
                stroke,
            );
        }
        Icon::Cloud => {
            let r = s * 0.20;
            painter.circle_stroke(pos2(c.x - r * 0.65, c.y + r * 0.2), r * 0.72, stroke);
            painter.circle_stroke(pos2(c.x + r * 0.1, c.y - r * 0.15), r * 0.90, stroke);
            painter.circle_stroke(pos2(c.x + r * 0.85, c.y + r * 0.25), r * 0.65, stroke);
            painter.line_segment(
                [
                    pos2(c.x - r * 1.15, c.y + r * 0.90),
                    pos2(c.x + r * 1.30, c.y + r * 0.90),
                ],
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

#[inline]
fn sd_round_rect(dx: f32, dy: f32, half: f32, radius: f32) -> f32 {
    let qx = dx.abs() - (half - radius);
    let qy = dy.abs() - (half - radius);
    qx.max(0.0).hypot(qy.max(0.0)) + qx.max(qy).min(0.0) - radius
}

#[inline]
fn sd_segment(px: f32, py: f32, ax: f32, ay: f32, bx: f32, by: f32) -> f32 {
    let pax = px - ax;
    let pay = py - ay;
    let bax = bx - ax;
    let bay = by - ay;
    let denom = bax * bax + bay * bay;
    let h = if denom > 0.0 {
        ((pax * bax + pay * bay) / denom).clamp(0.0, 1.0)
    } else {
        0.0
    };
    (pax - bax * h).hypot(pay - bay * h)
}

/// Rasterize the rawpicker brand aperture emblem (`Icon::BrandAperture` on a
/// rounded Obsidian Studio tile) at `size x size` with 4x4 supersampled
/// anti-aliasing, returning straight RGBA8 bytes.
pub fn render_brand_icon_rgba(size: u32) -> Vec<u8> {
    if size == 0 {
        return Vec::new();
    }
    let Some(byte_len) = (size as usize)
        .checked_mul(size as usize)
        .and_then(|n| n.checked_mul(4))
    else {
        return Vec::new();
    };

    let bg = [
        theme::SURFACE_LOWEST.r() as f32,
        theme::SURFACE_LOWEST.g() as f32,
        theme::SURFACE_LOWEST.b() as f32,
    ];
    let border = [
        theme::OUTLINE_VARIANT.r() as f32,
        theme::OUTLINE_VARIANT.g() as f32,
        theme::OUTLINE_VARIANT.b() as f32,
    ];
    let fg = [
        theme::PRIMARY.r() as f32,
        theme::PRIMARY.g() as f32,
        theme::PRIMARY.b() as f32,
    ];

    let s = size as f32;
    let half = s * 0.5;
    let cx = half;
    let cy = half;
    let corner_r = s * 0.21;
    let border_w = (s * 0.032).max(1.0);

    // Inner BrandAperture glyph matching Icon::BrandAperture proportions
    // (0.12 inset, 0.28 corner arm ratio, 0.18 aperture ring, 0.06 center dot).
    let icon_s = s * 0.72;
    let b_half = icon_s * 0.38;
    let arm = (b_half * 2.0) * 0.28;
    let sw = (icon_s * 0.105).max(1.1);
    let bracket_half_sw = sw * 1.1 * 0.5;
    let circle_r = icon_s * 0.18;
    let circle_half_sw = sw * 0.5;
    let dot_r = (icon_s * 0.06).max(0.75);

    let segments: [((f32, f32), (f32, f32)); 8] = [
        ((cx - b_half, cy - b_half), (cx - b_half + arm, cy - b_half)),
        ((cx - b_half, cy - b_half), (cx - b_half, cy - b_half + arm)),
        ((cx + b_half, cy - b_half), (cx + b_half - arm, cy - b_half)),
        ((cx + b_half, cy - b_half), (cx + b_half, cy - b_half + arm)),
        ((cx - b_half, cy + b_half), (cx - b_half + arm, cy + b_half)),
        ((cx - b_half, cy + b_half), (cx - b_half, cy + b_half - arm)),
        ((cx + b_half, cy + b_half), (cx + b_half - arm, cy + b_half)),
        ((cx + b_half, cy + b_half), (cx + b_half, cy + b_half - arm)),
    ];

    let mut rgba = vec![0u8; byte_len];
    let size_usize = size as usize;

    for py in 0..size_usize {
        for px in 0..size_usize {
            let mut sum_r = 0.0_f32;
            let mut sum_g = 0.0_f32;
            let mut sum_b = 0.0_f32;
            let mut opaque_count = 0u32;

            for sy in 0..4u32 {
                let y = py as f32 + (sy as f32 + 0.5) * 0.25;
                for sx in 0..4u32 {
                    let x = px as f32 + (sx as f32 + 0.5) * 0.25;
                    let d_box = sd_round_rect(x - cx, y - cy, half, corner_r);
                    if d_box > 0.0 {
                        continue;
                    }
                    let dist_c = (x - cx).hypot(y - cy);
                    let is_fg = dist_c <= dot_r
                        || (dist_c - circle_r).abs() <= circle_half_sw
                        || segments
                            .iter()
                            .any(|&(a, b)| sd_segment(x, y, a.0, a.1, b.0, b.1) <= bracket_half_sw);

                    let col = if is_fg {
                        fg
                    } else if d_box >= -border_w {
                        border
                    } else {
                        bg
                    };
                    sum_r += col[0];
                    sum_g += col[1];
                    sum_b += col[2];
                    opaque_count += 1;
                }
            }

            if opaque_count > 0 {
                let inv = 1.0 / opaque_count as f32;
                let idx = (py * size_usize + px) * 4;
                rgba[idx] = (sum_r * inv).round().clamp(0.0, 255.0) as u8;
                rgba[idx + 1] = (sum_g * inv).round().clamp(0.0, 255.0) as u8;
                rgba[idx + 2] = (sum_b * inv).round().clamp(0.0, 255.0) as u8;
                rgba[idx + 3] = ((opaque_count as f32 / 16.0) * 255.0)
                    .round()
                    .clamp(0.0, 255.0) as u8;
            }
        }
    }

    rgba
}

/// Build the 64x64 `egui::IconData` window icon matching `Icon::BrandAperture`.
pub fn app_window_icon() -> egui::IconData {
    const SIZE: u32 = 64;
    egui::IconData {
        rgba: render_brand_icon_rgba(SIZE),
        width: SIZE,
        height: SIZE,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn app_window_icon_dimensions_and_colors() {
        assert!(render_brand_icon_rgba(0).is_empty());

        let icon = app_window_icon();
        assert_eq!(icon.width, 64);
        assert_eq!(icon.height, 64);
        assert_eq!(icon.rgba.len(), 64 * 64 * 4);

        // Top-left corner outside the rounded tile is fully transparent.
        assert_eq!(&icon.rgba[0..4], &[0, 0, 0, 0]);

        // Center pixel lies inside the filled PRIMARY aperture dot (#4edea3).
        let c_idx = (32 * 64 + 32) * 4;
        assert_eq!(
            &icon.rgba[c_idx..c_idx + 4],
            &[
                theme::PRIMARY.r(),
                theme::PRIMARY.g(),
                theme::PRIMARY.b(),
                255
            ]
        );

        // Background inside tile (between center dot and outer edge) is SURFACE_LOWEST.
        let bg_idx = (8 * 64 + 32) * 4;
        assert_eq!(
            &icon.rgba[bg_idx..bg_idx + 4],
            &[
                theme::SURFACE_LOWEST.r(),
                theme::SURFACE_LOWEST.g(),
                theme::SURFACE_LOWEST.b(),
                255
            ]
        );
    }
}
