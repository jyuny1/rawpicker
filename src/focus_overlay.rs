//! CPU builder for the 3B-A focus overlay: pixel-level focus peaking gated by the
//! focal-plane cell map, selective dimming of out-of-focus areas, and a smooth
//! contour around in-focus cells.
//!
//! The output is a premultiplied RGBA image that covers the sensor crop area in
//! unoriented (sensor) orientation. Blend it over the photo with normal
//! premultiplied alpha blending: `out = base * (1 - A) + C`.

use crate::focus::BayerLayout;

/// Brightness factor applied to out-of-focus areas (`0.65` = keep 65% brightness).
pub const OOF_DIM_BRIGHTNESS: f32 = 0.65;

/// One focal-plane cell in sensor pixel coordinates.
#[derive(Debug, Clone, Copy)]
pub struct OverlayCell {
    pub x0: usize,
    pub y0: usize,
    /// Sharpness percentage in `0..=100`.
    pub pct: u8,
    pub in_focus: bool,
}

/// Premultiplied RGBA overlay in unoriented sensor orientation covering the crop area.
#[derive(Debug, Clone)]
pub struct FocusOverlayImage {
    pub width: usize,
    pub height: usize,
    pub rgba: Vec<u8>,
}

/// Builds the 3B-A overlay from Bayer RAW data and the focal-plane cell map.
///
/// - `cell_px`: cell size in sensor pixels (for example `64`).
/// - `long_edge`: target long edge of the overlay in pixels.
#[allow(clippy::too_many_arguments)]
pub fn build_focus_overlay(
    pixels: &[u16],
    width: usize,
    height: usize,
    layout: BayerLayout,
    black_bayer: [f64; 4],
    crop_rect: (usize, usize, usize, usize),
    cells: &[OverlayCell],
    cell_px: usize,
    long_edge: usize,
    dim_brightness: f32,
) -> Option<FocusOverlayImage> {
    let (cx, cy, cw, ch) = crop_rect;
    if width < 4 || height < 4 || cw < 4 || ch < 4 || cell_px == 0 || long_edge < 16 {
        return None;
    }
    if pixels.len() < width * height {
        return None;
    }
    let cx = cx.min(width.saturating_sub(2));
    let cy = cy.min(height.saturating_sub(2));
    let cw = cw.min(width - cx);
    let ch = ch.min(height - cy);

    // Overlay size preserving aspect ratio, never larger than half-res.
    let max_edge = long_edge.min((cw / 2).max(ch / 2)).max(16);
    let (ow, oh) = if cw >= ch {
        let ow = max_edge;
        (ow, ((ow as f64) * ch as f64 / cw as f64).round().max(1.0) as usize)
    } else {
        let oh = max_edge;
        (((oh as f64) * cw as f64 / ch as f64).round().max(1.0) as usize, oh)
    };
    let scale = cw as f64 / ow as f64; // sensor px per overlay px

    // 1. Green luminance at overlay resolution (box average of G1+G2 inside each footprint).
    let (g1x, g1y) = layout.g1;
    let (g2x, g2y) = layout.g2;
    let bg1 = black_bayer[g1y * 2 + g1x];
    let bg2 = black_bayer[g2y * 2 + g2x];
    let mut lum = vec![0.0_f32; ow * oh];
    for oy in 0..oh {
        let sy0 = cy + ((oy as f64 * scale) as usize);
        let sy1 = (cy + (((oy + 1) as f64 * scale) as usize)).min(cy + ch).max(sy0 + 2);
        for ox in 0..ow {
            let sx0 = cx + ((ox as f64 * scale) as usize);
            let sx1 = (cx + (((ox + 1) as f64 * scale) as usize)).min(cx + cw).max(sx0 + 2);
            let mut sum = 0.0_f64;
            let mut n = 0usize;
            let mut by = sy0 & !1;
            while by + 1 < height && by < sy1 {
                let mut bx = sx0 & !1;
                while bx + 1 < width && bx < sx1 {
                    let g1 = pixels[(by + g1y) * width + bx + g1x] as f64 - bg1;
                    let g2 = pixels[(by + g2y) * width + bx + g2x] as f64 - bg2;
                    sum += 0.5 * (g1 + g2);
                    n += 1;
                    bx += 2;
                }
                by += 2;
            }
            lum[oy * ow + ox] = if n > 0 { (sum / n as f64).max(0.0) as f32 } else { 0.0 };
        }
    }

    // Normalize by p99.5 and apply display gamma so gradients match perceived edges.
    let mut sorted: Vec<f32> = lum.iter().copied().filter(|v| v.is_finite()).collect();
    sorted.sort_unstable_by(f32::total_cmp);
    let ref_level = if sorted.is_empty() {
        1.0
    } else {
        sorted[((sorted.len() - 1) as f64 * 0.995) as usize].max(1.0)
    };
    for v in &mut lum {
        *v = (*v / ref_level).clamp(0.0, 1.0).powf(1.0 / 2.2);
    }

    // 2. Focal-plane weights (sharpness pct and in-focus mask) upsampled from the cell grid.
    let grid_w = width.div_ceil(cell_px);
    let grid_h = height.div_ceil(cell_px);
    let mut pct_grid = vec![0.0_f32; grid_w * grid_h];
    let mut inf_grid = vec![0.0_f32; grid_w * grid_h];
    for c in cells {
        let gx = c.x0 / cell_px;
        let gy = c.y0 / cell_px;
        if gx < grid_w && gy < grid_h {
            pct_grid[gy * grid_w + gx] = f32::from(c.pct) / 100.0;
            inf_grid[gy * grid_w + gx] = if c.in_focus { 1.0 } else { 0.0 };
        }
    }
    let sample_grid = |grid: &[f32], sx: f64, sy: f64| -> f32 {
        let fx = (sx / cell_px as f64 - 0.5).clamp(0.0, (grid_w - 1) as f64);
        let fy = (sy / cell_px as f64 - 0.5).clamp(0.0, (grid_h - 1) as f64);
        let x0 = fx.floor() as usize;
        let y0 = fy.floor() as usize;
        let x1 = (x0 + 1).min(grid_w - 1);
        let y1 = (y0 + 1).min(grid_h - 1);
        let tx = (fx - x0 as f64) as f32;
        let ty = (fy - y0 as f64) as f32;
        let a = grid[y0 * grid_w + x0] * (1.0 - tx) + grid[y0 * grid_w + x1] * tx;
        let b = grid[y1 * grid_w + x0] * (1.0 - tx) + grid[y1 * grid_w + x1] * tx;
        a * (1.0 - ty) + b * ty
    };
    let mut pct_map = vec![0.0_f32; ow * oh];
    let mut inf_map = vec![0.0_f32; ow * oh];
    for oy in 0..oh {
        let sy = cy as f64 + (oy as f64 + 0.5) * scale;
        for ox in 0..ow {
            let sx = cx as f64 + (ox as f64 + 0.5) * scale;
            pct_map[oy * ow + ox] = sample_grid(&pct_grid, sx, sy);
            inf_map[oy * ow + ox] = sample_grid(&inf_grid, sx, sy);
        }
    }
    // Blur radius ~= 4 px at an 800 px long edge, scaled with the overlay size.
    let k = (ow.max(oh) as f32 / 800.0).max(0.25);
    gaussian_blur_approx(&mut pct_map, ow, oh, 4.0 * k);
    gaussian_blur_approx(&mut inf_map, ow, oh, 5.0 * k);

    // Light pre-smoothing suppresses RAW shot noise (the camera JPEG used in the design
    // prototype is already denoised), so peaking follows real edges only.
    gaussian_blur_approx(&mut lum, ow, oh, 0.9 * k);

    // 3. Compose premultiplied RGBA.
    let edge_lo = 0.022 / k.sqrt();
    let edge_span = 0.075 / k.sqrt();
    let dim = dim_brightness.clamp(0.0, 1.0);
    let mut rgba = vec![0u8; ow * oh * 4];
    for oy in 0..oh {
        for ox in 0..ow {
            let i = oy * ow + ox;
            let arr = pct_map[i];
            let inf = inf_map[i];
            let fp_w = ((arr - 0.35) / 0.45).clamp(0.0, 1.0).max(inf);

            let l = |x: usize, y: usize| lum[y * ow + x];
            let xm = ox.saturating_sub(1);
            let xp = (ox + 1).min(ow - 1);
            let ym = oy.saturating_sub(1);
            let yp = (oy + 1).min(oh - 1);
            let gx = (l(xp, oy) - l(xm, oy)) * 0.5;
            let gy = (l(ox, yp) - l(ox, ym)) * 0.5;
            let mag = (gx * gx + gy * gy).sqrt();
            let edge = ((mag - edge_lo) / edge_span).clamp(0.0, 1.0) * fp_w;
            let a_p = (edge * 1.45).clamp(0.0, 1.0);

            let hi = ((arr.max(inf) - 0.55) / 0.25).clamp(0.0, 1.0);
            let peak = [255.0 * (1.0 - hi), 200.0 * (1.0 - hi) + 255.0 * hi, 40.0 * (1.0 - hi) + 175.0 * hi];

            let im = |x: usize, y: usize| inf_map[y * ow + x];
            let gix = (im(xp, oy) - im(xm, oy)) * 0.5;
            let giy = (im(ox, yp) - im(ox, ym)) * 0.5;
            let gimag = (gix * gix + giy * giy).sqrt().max(1e-4);
            let a_c = if gimag > 0.01 {
                ((1.3 - (inf - 0.45).abs() / gimag).clamp(0.0, 1.0)) * 0.85
            } else {
                0.0
            };
            let contour = [16.0_f32, 255.0, 175.0];

            let dim_factor = dim + (1.0 - dim) * (fp_w * 1.4).clamp(0.0, 1.0);
            // base contribution: base * dim_factor * (1 - a_p) * (1 - a_c)
            let keep = dim_factor * (1.0 - a_p) * (1.0 - a_c);
            let alpha = (1.0 - keep).clamp(0.0, 1.0);
            let o = i * 4;
            for c in 0..3 {
                let col = peak[c] * a_p * (1.0 - a_c) + contour[c] * a_c;
                rgba[o + c] = col.round().clamp(0.0, 255.0) as u8;
            }
            rgba[o + 3] = (alpha * 255.0).round().clamp(0.0, 255.0) as u8;
        }
    }

    Some(FocusOverlayImage {
        width: ow,
        height: oh,
        rgba,
    })
}

/// Approximates a Gaussian blur with three separable box-blur passes.
fn gaussian_blur_approx(buf: &mut [f32], w: usize, h: usize, sigma: f32) {
    if sigma <= 0.4 || w == 0 || h == 0 {
        return;
    }
    // Box radius for 3 passes: r = round(sqrt(12*sigma^2/3 + 1) / 2 - 0.5).
    let r = (((4.0 * sigma * sigma + 1.0).sqrt() - 1.0) / 2.0).round().max(1.0) as usize;
    let mut tmp = vec![0.0_f32; w * h];
    for _ in 0..3 {
        box_blur_h(buf, &mut tmp, w, h, r);
        box_blur_v(&tmp, buf, w, h, r);
    }
}

fn box_blur_h(src: &[f32], dst: &mut [f32], w: usize, h: usize, r: usize) {
    let norm = 1.0 / (2 * r + 1) as f32;
    for y in 0..h {
        let row = &src[y * w..(y + 1) * w];
        let out = &mut dst[y * w..(y + 1) * w];
        let at = |x: isize| row[x.clamp(0, w as isize - 1) as usize];
        let mut acc = 0.0_f32;
        for k in -(r as isize)..=(r as isize) {
            acc += at(k);
        }
        for x in 0..w {
            out[x] = acc * norm;
            acc += at(x as isize + r as isize + 1) - at(x as isize - r as isize);
        }
    }
}

fn box_blur_v(src: &[f32], dst: &mut [f32], w: usize, h: usize, r: usize) {
    let norm = 1.0 / (2 * r + 1) as f32;
    for x in 0..w {
        let at = |y: isize| src[(y.clamp(0, h as isize - 1) as usize) * w + x];
        let mut acc = 0.0_f32;
        for k in -(r as isize)..=(r as isize) {
            acc += at(k);
        }
        for y in 0..h {
            dst[y * w + x] = acc * norm;
            acc += at(y as isize + r as isize + 1) - at(y as isize - r as isize);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn overlay_dims_alpha_and_dimming() {
        let w = 512;
        let h = 384;
        let mut px = vec![600u16; w * h];
        // Sharp vertical edge in the left half (in-focus), flat right half.
        for y in 0..h {
            for x in 0..w / 4 {
                px[y * w + x] = 3000;
            }
        }
        let layout = BayerLayout::rggb();
        let mut cells = Vec::new();
        for gy in 0..(h / 64) {
            for gx in 0..(w / 64) {
                let sharp = gx < 4;
                cells.push(OverlayCell {
                    x0: gx * 64,
                    y0: gy * 64,
                    pct: if sharp { 100 } else { 0 },
                    in_focus: sharp,
                });
            }
        }
        let ov = build_focus_overlay(
            &px,
            w,
            h,
            layout,
            [0.0; 4],
            (0, 0, w, h),
            &cells,
            64,
            256,
            OOF_DIM_BRIGHTNESS,
        )
        .expect("overlay");
        assert_eq!(ov.width, 256);
        assert_eq!(ov.height, 192);
        assert_eq!(ov.rgba.len(), 256 * 192 * 4);
        // Far right (OOF, flat) => dim only: alpha ~= 1 - 0.65, black color.
        let o = (100 * 256 + 250) * 4;
        let a = ov.rgba[o + 3] as f32 / 255.0;
        assert!((a - 0.35).abs() < 0.03, "oof alpha={a}");
        assert_eq!(&ov.rgba[o..o + 3], &[0, 0, 0]);
        // Sharp edge at x=128 sensor px => overlay x=64: peaking color present.
        let e = (100 * 256 + 64) * 4;
        assert!(ov.rgba[e + 1] > 100, "peaking green={}", ov.rgba[e + 1]);
    }
}
