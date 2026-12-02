//! Pure CPU image pyramid and exact-scale area-averaged downsampling helpers.

use rayon::prelude::*;

pub const PYRAMID_LEVELS: usize = 5;
pub const MAX_PYRAMID_LEVEL: usize = PYRAMID_LEVELS - 1;

#[derive(Clone)]
pub struct PyramidLevel {
    pub width: usize,
    pub height: usize,
    pub rgba: Vec<u8>,
}

pub fn level_scale(level: usize) -> f32 {
    0.5_f32.powi(level as i32)
}

/// Choose the coarsest pyramid level L in `0..=max_level` with `scale(L) >= zoom_phys`,
/// so minification factor `scale(L) / zoom_phys` is in `[1, 2)` for `zoom_phys in [2^-max_level, 1)`.
/// For `zoom_phys >= 1.0`, returns level `0`.
pub fn choose_level(zoom_phys: f32, max_level: usize) -> usize {
    if !zoom_phys.is_finite() || zoom_phys >= 1.0 {
        return 0;
    }
    let mut best = 0usize;
    for level in 1..=max_level {
        if level_scale(level) >= zoom_phys {
            best = level;
        } else {
            break;
        }
    }
    best
}

pub fn needs_exact_scale(zoom_phys: f32) -> bool {
    if !zoom_phys.is_finite() || zoom_phys <= 0.0 || zoom_phys >= 1.0 - 1e-4 {
        return false;
    }
    const POT_SCALES: [f32; 4] = [0.5, 0.25, 0.125, 0.0625];
    !POT_SCALES.iter().any(|&s| (zoom_phys - s).abs() < 1e-4)
}

pub fn exact_target_dims(orig_w: usize, orig_h: usize, zoom_phys: f32) -> (usize, usize) {
    let z = if zoom_phys.is_finite() && zoom_phys > 0.0 {
        zoom_phys
    } else {
        1.0
    };
    let tw = ((orig_w as f32 * z).round() as usize).max(1);
    let th = ((orig_h as f32 * z).round() as usize).max(1);
    (tw, th)
}

/// 2x2 box-filter downsample of an RGBA8 buffer, matching the integer rounding `(sum + 2) >> 2`.
pub fn downsample_2x_rgba(rgba: &[u8], w: usize, h: usize) -> (usize, usize, Vec<u8>) {
    if w == 0 || h == 0 {
        return (0, 0, Vec::new());
    }
    let ds_w = (w / 2).max(1);
    let ds_h = (h / 2).max(1);
    let mut ds = vec![0u8; ds_w * ds_h * 4];
    ds.par_chunks_exact_mut(ds_w * 4)
        .enumerate()
        .for_each(|(y, out_row)| {
            let y0 = (y * 2).min(h - 1);
            let y1 = (y0 + 1).min(h - 1);
            let row0 = y0 * w * 4;
            let row1 = y1 * w * 4;
            for x in 0..ds_w {
                let x0 = (x * 2).min(w - 1);
                let x1 = (x0 + 1).min(w - 1);
                let i00 = row0 + x0 * 4;
                let i01 = row0 + x1 * 4;
                let i10 = row1 + x0 * 4;
                let i11 = row1 + x1 * 4;
                let dst = x * 4;
                for c in 0..4 {
                    let sum = u16::from(rgba[i00 + c])
                        + u16::from(rgba[i01 + c])
                        + u16::from(rgba[i10 + c])
                        + u16::from(rgba[i11 + c])
                        + 2;
                    out_row[dst + c] = (sum >> 2) as u8;
                }
            }
        });
    (ds_w, ds_h, ds)
}

/// Build a 5-level pyramid: level 0 (1x), 1 (1/2), 2 (1/4), 3 (1/8), 4 (1/16).
pub fn build_pyramid(level0_rgba: Vec<u8>, w: usize, h: usize) -> Vec<PyramidLevel> {
    let mut levels = Vec::with_capacity(PYRAMID_LEVELS);
    levels.push(PyramidLevel {
        width: w,
        height: h,
        rgba: level0_rgba,
    });
    for _ in 1..PYRAMID_LEVELS {
        let prev = levels.last().expect("pyramid has level 0");
        let (nw, nh, nrgba) = downsample_2x_rgba(&prev.rgba, prev.width, prev.height);
        levels.push(PyramidLevel {
            width: nw,
            height: nh,
            rgba: nrgba,
        });
    }
    levels
}

/// Area-averaging box filter with exact fractional pixel coverage.
pub fn downsample_box_exact_rgba(
    src: &[u8],
    src_w: usize,
    src_h: usize,
    dst_w: usize,
    dst_h: usize,
) -> Vec<u8> {
    if src_w == 0 || src_h == 0 || dst_w == 0 || dst_h == 0 {
        return Vec::new();
    }
    if src_w == dst_w && src_h == dst_h {
        return src.to_vec();
    }

    let scale_x = src_w as f64 / dst_w as f64;
    let scale_y = src_h as f64 / dst_h as f64;

    let mut x_ranges = Vec::with_capacity(dst_w);
    let mut x_taps: Vec<(usize, f32)> = Vec::with_capacity(dst_w * 3);
    for dx in 0..dst_w {
        let x0 = dx as f64 * scale_x;
        let x1 = (dx + 1) as f64 * scale_x;
        let sx_start = (x0.floor() as usize).min(src_w - 1);
        let sx_end = (x1.ceil() as usize).min(src_w);
        let tap_start = x_taps.len();
        for sx in sx_start..sx_end {
            let wx = ((sx as f64 + 1.0).min(x1) - (sx as f64).max(x0)) as f32;
            if wx > 0.0 {
                x_taps.push((sx, wx));
            }
        }
        if x_taps.len() == tap_start {
            x_taps.push((sx_start, 1.0));
        }
        x_ranges.push((tap_start, x_taps.len()));
    }

    let mut out = vec![0u8; dst_w * dst_h * 4];
    out.par_chunks_exact_mut(dst_w * 4)
        .enumerate()
        .for_each(|(dy, out_row)| {
            let y0 = dy as f64 * scale_y;
            let y1 = (dy + 1) as f64 * scale_y;
            let sy_start = (y0.floor() as usize).min(src_h - 1);
            let sy_end = (y1.ceil() as usize).min(src_h);
            let mut y_taps: [(usize, f32); 16] = [(0, 0.0); 16];
            let mut y_len = 0usize;
            let mut y_heap: Vec<(usize, f32)> = Vec::new();

            if sy_end.saturating_sub(sy_start) <= y_taps.len() {
                for sy in sy_start..sy_end {
                    let wy = ((sy as f64 + 1.0).min(y1) - (sy as f64).max(y0)) as f32;
                    if wy > 0.0 {
                        y_taps[y_len] = (sy, wy);
                        y_len += 1;
                    }
                }
                if y_len == 0 {
                    y_taps[0] = (sy_start, 1.0);
                    y_len = 1;
                }
            } else {
                for sy in sy_start..sy_end {
                    let wy = ((sy as f64 + 1.0).min(y1) - (sy as f64).max(y0)) as f32;
                    if wy > 0.0 {
                        y_heap.push((sy, wy));
                    }
                }
                if y_heap.is_empty() {
                    y_heap.push((sy_start, 1.0));
                }
            }

            let y_slice = if y_heap.is_empty() {
                &y_taps[..y_len]
            } else {
                y_heap.as_slice()
            };

            for (dx, &(tx0, tx1)) in x_ranges.iter().enumerate() {
                let mut acc = [0.0_f32; 4];
                let mut w_sum = 0.0_f32;
                for &(sy, wy) in y_slice {
                    let row_off = sy * src_w * 4;
                    for &(sx, wx) in &x_taps[tx0..tx1] {
                        let w = wx * wy;
                        let idx = row_off + sx * 4;
                        acc[0] += f32::from(src[idx]) * w;
                        acc[1] += f32::from(src[idx + 1]) * w;
                        acc[2] += f32::from(src[idx + 2]) * w;
                        acc[3] += f32::from(src[idx + 3]) * w;
                        w_sum += w;
                    }
                }
                let inv_w = if w_sum > 0.0 { 1.0 / w_sum } else { 1.0 };
                let dst = dx * 4;
                for c in 0..4 {
                    out_row[dst + c] = (acc[c] * inv_w + 0.5).clamp(0.0, 255.0) as u8;
                }
            }
        });

    out
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn downsample_2x_dims_and_average_correctness() {
        // 4x2 image with distinct 2x2 blocks
        #[rustfmt::skip]
        let src = vec![
            10, 20, 30, 255,   30, 40, 50, 255,   100, 100, 100, 255,  102, 102, 102, 255,
            50, 60, 70, 255,   70, 80, 90, 255,   100, 100, 100, 255,  104, 104, 104, 255,
        ];
        let (w, h, ds) = downsample_2x_rgba(&src, 4, 2);
        assert_eq!((w, h), (2, 1));
        // Block 0: R avg = (10+30+50+70+2)/4 = 40, G=50, B=60, A=255
        assert_eq!(&ds[0..4], &[40, 50, 60, 255]);
        // Block 1: (100+102+100+104+2)/4 = 101
        assert_eq!(&ds[4..8], &[101, 101, 101, 255]);
    }

    #[test]
    fn downsample_2x_odd_and_tiny_sizes() {
        let src = vec![42u8; 5 * 3 * 4];
        let (w, h, ds) = downsample_2x_rgba(&src, 5, 3);
        assert_eq!((w, h), (2, 1));
        assert_eq!(ds.len(), 2 * 1 * 4);
        assert!(ds.iter().all(|&v| v == 42));

        let one = vec![10, 20, 30, 255];
        let (w1, h1, ds1) = downsample_2x_rgba(&one, 1, 1);
        assert_eq!((w1, h1), (1, 1));
        assert_eq!(ds1, one);
    }

    #[test]
    fn build_pyramid_dims() {
        let img = vec![128u8; 64 * 32 * 4];
        let pyr = build_pyramid(img, 64, 32);
        let dims: Vec<(usize, usize)> = pyr.iter().map(|l| (l.width, l.height)).collect();
        assert_eq!(dims, vec![(64, 32), (32, 16), (16, 8), (8, 4), (4, 2)]);

        let odd = vec![64u8; 35 * 21 * 4];
        let pyr_odd = build_pyramid(odd, 35, 21);
        let dims_odd: Vec<(usize, usize)> = pyr_odd.iter().map(|l| (l.width, l.height)).collect();
        assert_eq!(
            dims_odd,
            vec![(35, 21), (17, 10), (8, 5), (4, 2), (2, 1)]
        );
    }

    #[test]
    fn choose_level_matches_minification_band() {
        assert_eq!(choose_level(4.0, MAX_PYRAMID_LEVEL), 0);
        assert_eq!(choose_level(1.0, MAX_PYRAMID_LEVEL), 0);
        assert_eq!(choose_level(0.75, MAX_PYRAMID_LEVEL), 0);
        assert_eq!(choose_level(0.5, MAX_PYRAMID_LEVEL), 1);
        assert_eq!(choose_level(0.30, MAX_PYRAMID_LEVEL), 1);
        assert_eq!(choose_level(0.25, MAX_PYRAMID_LEVEL), 2);
        assert_eq!(choose_level(0.15, MAX_PYRAMID_LEVEL), 2);
        assert_eq!(choose_level(0.125, MAX_PYRAMID_LEVEL), 3);
        assert_eq!(choose_level(0.07, MAX_PYRAMID_LEVEL), 3);
        assert_eq!(choose_level(0.0625, MAX_PYRAMID_LEVEL), 4);
        assert_eq!(choose_level(0.03, MAX_PYRAMID_LEVEL), 4);

        for pct in 625..=9999 {
            let z = pct as f32 / 10000.0;
            let lvl = choose_level(z, MAX_PYRAMID_LEVEL);
            let ratio = level_scale(lvl) / z;
            assert!(
                (1.0 - 1e-5..2.0 + 1e-5).contains(&ratio),
                "z={z}, lvl={lvl}, ratio={ratio}"
            );
        }
    }

    #[test]
    fn exact_box_filter_fractional_coverage_and_constants() {
        // 3x1 -> 2x1: [0, 100, 200] -> left [0..1.5] = 33, right [1.5..3.0] = 167
        let src = vec![
            0, 0, 0, 255, //
            100, 100, 100, 255, //
            200, 200, 200, 255,
        ];
        let out = downsample_box_exact_rgba(&src, 3, 1, 2, 1);
        assert_eq!(&out[0..4], &[33, 33, 33, 255]);
        assert_eq!(&out[4..8], &[167, 167, 167, 255]);

        // Constant image stays constant at arbitrary odd target size
        let solid = vec![77u8; 17 * 13 * 4];
        let out_solid = downsample_box_exact_rgba(&solid, 17, 13, 9, 7);
        assert_eq!(out_solid.len(), 9 * 7 * 4);
        assert!(out_solid.iter().all(|&v| v == 77));
    }

    #[test]
    fn needs_exact_scale_skips_power_of_two_and_magnification() {
        assert!(!needs_exact_scale(1.0));
        assert!(!needs_exact_scale(2.0));
        assert!(!needs_exact_scale(0.5));
        assert!(!needs_exact_scale(0.25));
        assert!(!needs_exact_scale(0.125));
        assert!(!needs_exact_scale(0.0625));
        assert!(needs_exact_scale(0.75));
        assert!(needs_exact_scale(0.33));
        assert!(needs_exact_scale(0.15));
        assert!(needs_exact_scale(0.04));
    }
}
