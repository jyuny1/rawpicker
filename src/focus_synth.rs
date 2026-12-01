//! Synthetic generator and validation suite (T1-T7, T9) for `focus_map` v1.

use std::time::Instant;

use rayon::prelude::*;

use crate::focus::{
    analyze_image, compute_gate_sweep_data, count_clumps_per_cell, region_stats, BayerLayout,
    FocusAnalysis, FocusParams, NoiseFitKind, Order, ReferenceStats, RegionState,
};
use crate::sharpness::CellRect;
use crate::synth::{
    add_sensor_noise, blur_separable, generate_multilevel_flat, Iso, Pcg32, BLACK_LEVEL,
    CALIB_LEVELS, HEIGHT, MAX_DN, STRUCTURE_CELL_RECT, WIDTH,
};

/// Synthetic structures evaluated in `focus_synth`.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum FocusStructure {
    SlantedEdge,
    Line1px,
    Line2px,
    Point2x2,
    Texture,
}

impl FocusStructure {
    pub const ALL: [FocusStructure; 5] = [
        FocusStructure::SlantedEdge,
        FocusStructure::Line1px,
        FocusStructure::Line2px,
        FocusStructure::Point2x2,
        FocusStructure::Texture,
    ];

    pub fn label(self) -> &'static str {
        match self {
            FocusStructure::SlantedEdge => "SlantedEdge5deg",
            FocusStructure::Line1px => "Line1px",
            FocusStructure::Line2px => "Line2px",
            FocusStructure::Point2x2 => "Point2x2",
            FocusStructure::Texture => "Texture",
        }
    }
}

pub const SIGMA_SYS_LIST: [f64; 4] = [0.6, 0.85, 1.1, 1.5];
pub const SIGMA_B_LIST: [f64; 6] = [0.0, 0.5, 1.0, 1.5, 2.0, 3.0];
pub const N_SEEDS: usize = 8;

/// Compute near-white level above black: `L_nw = (white - black) - 2 * margin(ISO)`.
pub fn near_white_level(iso: Iso) -> f64 {
    let white = MAX_DN as f64;
    let black = BLACK_LEVEL as f64;
    let margin = 3.0 * (iso.a() as f64 * (white - black) + iso.b() as f64).sqrt();
    (white - black) - 2.0 * margin
}

/// Abramowitz & Stegun 7.1.26 rational approximation for `erf(x)` (max error 1.5e-7).
#[inline]
fn erf_approx(x: f64) -> f64 {
    let sign = if x < 0.0 { -1.0 } else { 1.0 };
    let ax = x.abs();
    let t = 1.0 / (1.0 + 0.3275911 * ax);
    let poly = t
        * (0.254829592
            + t * (-0.284496736 + t * (1.421413741 + t * (-1.453152027 + t * 1.061405429))));
    sign * (1.0 - poly * (-ax * ax).exp())
}

/// Add shot + read noise with optional G1/G2 gain mismatch `eps` (`G2 = rad / (1 + eps)`).
pub fn add_sensor_noise_with_mismatch(
    radiance: &[f32],
    width: usize,
    height: usize,
    layout: BayerLayout,
    iso: Iso,
    eps: f64,
    seed: u64,
) -> Vec<u16> {
    if eps == 0.0 {
        return add_sensor_noise(radiance, iso, seed);
    }
    let gain = iso.gain();
    let sigma_r = iso.sigma_r();
    let (g2x, g2y) = layout.g2;
    let g2_scale = 1.0 / (1.0 + eps);
    let mut rng = Pcg32::new(seed);
    let mut out = Vec::with_capacity(width * height);

    for y in 0..height {
        let is_g2_y = (y & 1) == g2y;
        let row = &radiance[y * width..(y + 1) * width];
        for (x, &rad) in row.iter().enumerate() {
            let scaled = if is_g2_y && (x & 1) == g2x {
                (rad.max(0.0) as f64) * g2_scale
            } else {
                rad.max(0.0) as f64
            };
            let electrons = scaled * gain;
            let shot_dn = rng.next_poisson(electrons) / gain;
            let read_dn = rng.next_normal() * sigma_r;
            let dn = (shot_dn + read_dn + BLACK_LEVEL as f64)
                .round()
                .clamp(0.0, MAX_DN as f64) as u16;
            out.push(dn);
        }
    }
    out
}

/// Generate a 1024x1024 multi-level flat image with calibration bands on left 256 px and level 0 on right 768 px.
pub fn generate_t2_flat_scene(iso: Iso, seed: u64) -> Vec<u16> {
    let mut rad = vec![0.0_f32; WIDTH * HEIGHT];
    for y in 0..HEIGHT {
        let band = (y / 256).min(CALIB_LEVELS.len() - 1);
        let cal = CALIB_LEVELS[band];
        let row = &mut rad[y * WIDTH..(y + 1) * WIDTH];
        for slot in &mut row[..256] {
            *slot = cal;
        }
    }
    add_sensor_noise(&rad, iso, seed)
}

/// Generate a 1024x1024 synthetic scene for `focus_synth`.
pub fn generate_focus_scene(
    structure: FocusStructure,
    sigma_total: f64,
    level: f64,
    iso: Iso,
    eps: f64,
    seed: u64,
) -> Vec<u16> {
    let mut phase_rng = Pcg32::new(0x5EED_CAFE_u64.wrapping_add(seed * 0x9E37_79B9));
    let phase_x = phase_rng.next_f64() * 2.0;
    let phase_y = phase_rng.next_f64() * 2.0;

    let mut rad = vec![0.0_f32; WIDTH * HEIGHT];
    // Left 256 px: 4 calibration bands {0, 300, 1200, 4800}.
    for y in 0..HEIGHT {
        let band = (y / 256).min(CALIB_LEVELS.len() - 1);
        let cal = CALIB_LEVELS[band];
        let row = &mut rad[y * WIDTH..(y + 1) * WIDTH];
        for slot in &mut row[..256] {
            *slot = cal;
        }
    }

    let inv_sqrt2_s = 1.0 / (std::f64::consts::SQRT_2 * sigma_total.max(1e-6));

    match structure {
        FocusStructure::SlantedEdge => {
            let angle = 5.0_f64.to_radians();
            let cos_a = angle.cos();
            let sin_a = angle.sin();
            let xc = 672.0 + phase_x;
            let yc = 512.0 + phase_y;
            for y in 0..HEIGHT {
                let dy = y as f64 - yc;
                let row = &mut rad[y * WIDTH..(y + 1) * WIDTH];
                for x in 320..WIDTH {
                    let d = (x as f64 - xc) * cos_a + dy * sin_a;
                    // Analytic Gaussian-convolved step edge: 0.5 * L * (1 + erf(d / (sqrt(2)*sigma))).
                    row[x] = (0.5 * level * (1.0 + erf_approx(d * inv_sqrt2_s))) as f32;
                }
            }
        }
        FocusStructure::Line1px | FocusStructure::Line2px => {
            let half_w = if structure == FocusStructure::Line1px {
                0.5
            } else {
                1.0
            };
            let mut centers = Vec::new();
            let mut lx = 352.0 + phase_x;
            while lx + 8.0 < WIDTH as f64 {
                centers.push(lx);
                lx += 64.0;
            }
            for y in 0..HEIGHT {
                let row = &mut rad[y * WIDTH..(y + 1) * WIDTH];
                for x in 320..WIDTH {
                    let xf = x as f64;
                    let mut sum = 0.0_f64;
                    for &c in &centers {
                        if (xf - c).abs() < 6.0 * sigma_total + 4.0 {
                            sum += 0.5
                                * (erf_approx((xf - (c - half_w)) * inv_sqrt2_s)
                                    - erf_approx((xf - (c + half_w)) * inv_sqrt2_s));
                        }
                    }
                    row[x] = (level * sum.min(1.0)) as f32;
                }
            }
        }
        FocusStructure::Point2x2 => {
            let mut x_centers = Vec::new();
            let mut px = 336.0 + phase_x;
            while px + 4.0 < WIDTH as f64 {
                x_centers.push(px);
                px += 32.0;
            }
            let mut y_centers = Vec::new();
            let mut py = 16.0 + phase_y;
            while py + 4.0 < HEIGHT as f64 {
                y_centers.push(py);
                py += 32.0;
            }

            let mut row_x = vec![0.0_f64; WIDTH];
            for x in 320..WIDTH {
                let xf = x as f64;
                let mut sx = 0.0_f64;
                for &cx in &x_centers {
                    if (xf - cx).abs() < 6.0 * sigma_total + 4.0 {
                        sx += 0.5
                            * (erf_approx((xf - (cx - 1.0)) * inv_sqrt2_s)
                                - erf_approx((xf - (cx + 1.0)) * inv_sqrt2_s));
                    }
                }
                row_x[x] = sx.min(1.0);
            }

            for y in 0..HEIGHT {
                let yf = y as f64;
                let mut sy = 0.0_f64;
                for &cy in &y_centers {
                    if (yf - cy).abs() < 6.0 * sigma_total + 4.0 {
                        sy += 0.5
                            * (erf_approx((yf - (cy - 1.0)) * inv_sqrt2_s)
                                - erf_approx((yf - (cy + 1.0)) * inv_sqrt2_s));
                    }
                }
                let sy = sy.min(1.0);
                let row = &mut rad[y * WIDTH..(y + 1) * WIDTH];
                for x in 320..WIDTH {
                    row[x] = (level * row_x[x] * sy) as f32;
                }
            }
        }
        FocusStructure::Texture => {
            // Random 2x2 dots on jittered 6x6 grid (<= 40% area coverage) in x in 320..1024.
            let struct_x0 = 256usize;
            let struct_w = WIDTH - struct_x0;
            let mut struct_rad = vec![0.0_f32; struct_w * HEIGHT];
            let mut geom_rng = Pcg32::new(0x7E87_1234_u64.wrapping_add(seed * 0x517C_C1B7));

            let mut gy = 4usize;
            while gy + 6 < HEIGHT {
                let mut gx = 64usize; // corresponds to sensor x = 320
                while gx + 6 < struct_w {
                    let dx = (geom_rng.next_f64() * 3.0) + phase_x * 0.5;
                    let dy = (geom_rng.next_f64() * 3.0) + phase_y * 0.5;
                    let x0 = gx as f64 + dx;
                    let y0 = gy as f64 + dy;
                    // Area-weighted 2x2 box splat for sub-pixel phase.
                    let ix0 = x0.floor() as usize;
                    let iy0 = y0.floor() as usize;
                    let fx = x0 - ix0 as f64;
                    let fy = y0 - iy0 as f64;
                    for oy in 0..3 {
                        let wy = match oy {
                            0 => 1.0 - fy,
                            1 => 1.0,
                            _ => fy,
                        };
                        for ox in 0..3 {
                            let wx = match ox {
                                0 => 1.0 - fx,
                                1 => 1.0,
                                _ => fx,
                            };
                            let px = ix0 + ox;
                            let py = iy0 + oy;
                            if px >= 64 && px < struct_w && py < HEIGHT {
                                let cur = struct_rad[py * struct_w + px];
                                let add = (level * wx * wy) as f32;
                                struct_rad[py * struct_w + px] = (cur + add).min(level as f32);
                            }
                        }
                    }
                    gx += 6;
                }
                gy += 6;
            }

            let blurred = blur_separable(&struct_rad, struct_w, HEIGHT, sigma_total as f32);
            for y in 0..HEIGHT {
                let dst = &mut rad[y * WIDTH + struct_x0..(y + 1) * WIDTH];
                let src = &blurred[y * struct_w..(y + 1) * struct_w];
                dst.copy_from_slice(src);
            }
        }
    }

    add_sensor_noise_with_mismatch(&rad, WIDTH, HEIGHT, BayerLayout::rggb(), iso, eps, seed)
}

/// Generate T9 scene pair: `(with_clipped_highlight, unclipped_reference)`.
pub fn generate_t9_pair(iso: Iso, seed: u64) -> (Vec<u16>, Vec<u16>) {
    let mut phase_rng = Pcg32::new(0x9999_0001_u64.wrapping_add(seed * 0x9E37_79B9));
    let phase_x = phase_rng.next_f64() * 2.0;
    let phase_y = phase_rng.next_f64() * 2.0;

    let mut rad_ref = vec![0.0_f32; WIDTH * HEIGHT];
    for y in 0..HEIGHT {
        let band = (y / 256).min(CALIB_LEVELS.len() - 1);
        let cal = CALIB_LEVELS[band];
        for slot in &mut rad_ref[y * WIDTH..y * WIDTH + 256] {
            *slot = cal;
        }
    }

    // Upper sharp edge (y in 0..448, x in 320..1024), L = 4800, sigma = 0.85.
    let angle = 5.0_f64.to_radians();
    let cos_a = angle.cos();
    let sin_a = angle.sin();
    let xc = 672.0 + phase_x;
    let yc = 224.0 + phase_y;
    let inv_s_sharp = 1.0 / (std::f64::consts::SQRT_2 * 0.85);
    for y in 0..448 {
        let dy = y as f64 - yc;
        let row = &mut rad_ref[y * WIDTH..(y + 1) * WIDTH];
        for x in 320..WIDTH {
            let d = (x as f64 - xc) * cos_a + dy * sin_a;
            row[x] = (0.5 * 4800.0 * (1.0 + erf_approx(d * inv_s_sharp))) as f32;
        }
    }

    let mut rad_clip = rad_ref.clone();
    // Lower clipped blurred highlight (y in 576..1024, x in 320..1024), peak 25000, sigma = 2.5.
    let struct_w = WIDTH - 256;
    let mut hi_buf = vec![0.0_f32; struct_w * 448];
    for y in 64..384 {
        for x in 192..(struct_w - 128) {
            hi_buf[y * struct_w + x] = 25000.0;
        }
    }
    let hi_blurred = blur_separable(&hi_buf, struct_w, 448, 2.5);
    for y in 0..448 {
        let dst = &mut rad_clip[(y + 576) * WIDTH + 256..(y + 576 + 1) * WIDTH];
        let src = &hi_blurred[y * struct_w..(y + 1) * struct_w];
        dst.copy_from_slice(src);
    }

    let img_clip = add_sensor_noise(&rad_clip, iso, seed);
    let img_ref = add_sensor_noise(&rad_ref, iso, seed);
    (img_clip, img_ref)
}

fn median_f64(vals: &mut [f64]) -> f64 {
    if vals.is_empty() {
        return 0.0;
    }
    vals.sort_unstable_by(f64::total_cmp);
    let n = vals.len();
    if n % 2 == 1 {
        vals[n / 2]
    } else {
        0.5 * (vals[n / 2 - 1] + vals[n / 2])
    }
}

/// Spearman rank correlation between two equal-length slices (handles ties via average ranks).
fn spearman_rho(xs: &[f64], ys: &[f64]) -> f64 {
    let n = xs.len();
    if n < 2 || ys.len() != n {
        return 0.0;
    }
    let ranks = |vals: &[f64]| -> Vec<f64> {
        let mut idx: Vec<usize> = (0..n).collect();
        idx.sort_by(|&a, &b| vals[a].total_cmp(&vals[b]));
        let mut r = vec![0.0_f64; n];
        let mut i = 0;
        while i < n {
            let mut j = i + 1;
            while j < n && vals[idx[j]] == vals[idx[i]] {
                j += 1;
            }
            let avg_rank = 0.5 * ((i + 1) + j) as f64;
            for k in i..j {
                r[idx[k]] = avg_rank;
            }
            i = j;
        }
        r
    };
    let rx = ranks(xs);
    let ry = ranks(ys);
    let mx = rx.iter().sum::<f64>() / n as f64;
    let my = ry.iter().sum::<f64>() / n as f64;
    let mut num = 0.0_f64;
    let mut dx2 = 0.0_f64;
    let mut dy2 = 0.0_f64;
    for i in 0..n {
        let dx = rx[i] - mx;
        let dy = ry[i] - my;
        num += dx * dy;
        dx2 += dx * dx;
        dy2 += dy * dy;
    }
    if dx2 <= 0.0 || dy2 <= 0.0 {
        0.0
    } else {
        num / (dx2 * dy2).sqrt()
    }
}

#[derive(Clone)]
struct SweepRecord {
    struct_idx: usize,
    sys_idx: usize,
    b_idx: usize,
    lvl_idx: usize,
    iso_idx: usize,
    seed: usize,
    clipped: bool,
    regions: [crate::focus::RegionSummary; 2],
}

/// Run all synthetic validation tests T1-T7 and T9 and print raw CSV blocks + summary.
pub fn run_all_synth_tests() -> Result<bool, String> {
    let t_start = Instant::now();
    let mut params = FocusParams::default();
    params.parallel_inner = false;
    let ref_stats = compute_reference_stats(&params)?;

    let layout = BayerLayout::rggb();
    let black = [BLACK_LEVEL as f64; 4];
    let white = [MAX_DN as f64; 4];

    println!("=== Startup Calibration ===");
    println!("s_analytic={:.6}", ref_stats.s_analytic);
    println!(
        "L_nw_ISO64={:.1}, L_nw_ISO500={:.1}",
        near_white_level(Iso::Iso64),
        near_white_level(Iso::Iso500)
    );
    for o in Order::ALL {
        let oi = o.idx();
        println!(
            "order={}, n_k=[{:.6}, {:.6}, {:.6}], c_k=[{:.4}, {:.4}, {:.4}]",
            o.label(),
            ref_stats.n_k[oi][0],
            ref_stats.n_k[oi][1],
            ref_stats.n_k[oi][2],
            ref_stats.c_k[oi][0],
            ref_stats.c_k[oi][1],
            ref_stats.c_k[oi][2]
        );
    }

    // =========================================================================
    // T1: Noise fit on 100 multi-level flat images (50 ISO64 + 50 ISO500)
    // =========================================================================
    println!("\n=== T1 Noise Fit (CSV) ===");
    println!("iso,seed,kind,a_true,a_fit,se_a,a_rel_err,b_true,b_fit,se_b,b_in_ci");
    let t1_cases: Vec<(Iso, u64)> = (0..100)
        .map(|i| {
            let iso = if i < 50 { Iso::Iso64 } else { Iso::Iso500 };
            (iso, 10_000 + i as u64)
        })
        .collect();

    let t1_res: Vec<_> = t1_cases
        .par_iter()
        .map(|&(iso, seed)| {
            let img = generate_multilevel_flat(iso, seed);
            let an = analyze_image(
                &img,
                WIDTH,
                HEIGHT,
                layout,
                black,
                white,
                None,
                None,
                &ref_stats,
                &params,
            )?;
            Ok::<_, String>((iso, seed, an.noise_fit))
        })
        .collect::<Result<Vec<_>, _>>()?;

    let mut t1_b_cov = 0usize;
    let mut t1_a_errs = Vec::with_capacity(t1_res.len());
    for &(iso, seed, fit) in &t1_res {
        let a_true = iso.a() as f64;
        let b_true = iso.b() as f64;
        let a_rel_err = (fit.a - a_true).abs() / a_true;
        let b_in_ci = (fit.b - b_true).abs() <= 1.96 * fit.se_b;
        if b_in_ci {
            t1_b_cov += 1;
        }
        t1_a_errs.push(a_rel_err);
        println!(
            "{},{},{},{:.4},{:.6},{:.6},{:.6},{:.4},{:.4},{:.4},{}",
            iso.label(),
            seed,
            fit.kind.label(),
            a_true,
            fit.a,
            fit.se_a,
            a_rel_err,
            b_true,
            fit.b,
            fit.se_b,
            b_in_ci
        );
    }
    let t1_cov_frac = t1_b_cov as f64 / t1_res.len() as f64;
    let t1_med_a_err = median_f64(&mut t1_a_errs);
    let t1_pass = t1_cov_frac >= 0.90 && t1_med_a_err < 0.02;

    // =========================================================================
    // T2: Gate calibration (100 images) and validation (100 images)
    // =========================================================================
    println!("\n=== T2 Gate Calibration & Validation (CSV) ===");
    let cal_cases: Vec<(Iso, u64)> = (0..100)
        .map(|i| {
            let iso = if i < 50 { Iso::Iso64 } else { Iso::Iso500 };
            (iso, 20_000 + i as u64)
        })
        .collect();

    let cal_sweeps: Vec<(Iso, crate::focus::GateSweepData)> = cal_cases
        .par_iter()
        .map(|&(iso, seed)| {
            let img = generate_t2_flat_scene(iso, seed);
            let gs = compute_gate_sweep_data(
                &img,
                WIDTH,
                HEIGHT,
                layout,
                black,
                white,
                &ref_stats,
                &params,
            )?;
            Ok::<_, String>((iso, gs))
        })
        .collect::<Result<Vec<_>, _>>()?;

    // Sensitivity images: sigma_sys=1.1, sigma_b in {0, 0.5, 1}, L in {1200, 4800, L_nw}, ISO64, SlantedEdge & Texture, 8 seeds.
    let mut sens_specs = Vec::new();
    let l_nw64 = near_white_level(Iso::Iso64);
    for &st in &[FocusStructure::SlantedEdge, FocusStructure::Texture] {
        for &sb in &[0.0_f64, 0.5, 1.0] {
            for &lvl in &[1200.0_f64, 4800.0, l_nw64] {
                for seed in 0..N_SEEDS {
                    let s_tot = (1.1_f64 * 1.1 + sb * sb).sqrt();
                    sens_specs.push((st, s_tot, lvl, seed as u64));
                }
            }
        }
    }
    let sens_sweeps: Vec<crate::focus::GateSweepData> = sens_specs
        .par_iter()
        .map(|&(st, s_tot, lvl, seed)| {
            let img = generate_focus_scene(st, s_tot, lvl, Iso::Iso64, 0.0, 30_000 + seed);
            compute_gate_sweep_data(
                &img,
                WIDTH,
                HEIGHT,
                layout,
                black,
                white,
                &ref_stats,
                &params,
            )
        })
        .collect::<Result<Vec<_>, _>>()?;

    let struct_cells_per_img = STRUCTURE_CELL_RECT.w * STRUCTURE_CELL_RECT.h;
    let total_cal_cells = cal_sweeps.len() * struct_cells_per_img;
    let total_sens_cells = sens_sweeps.len() * struct_cells_per_img;

    let count_textured_in_struct =
        |gs: &crate::focus::GateSweepData, k: f64, n_min: u32| -> usize {
            let thresh = k * gs.s_analytic;
            let (_, clumps) = count_clumps_per_cell(
                &gs.e_c,
                &gs.dilated_clip,
                gs.half_w,
                gs.half_h,
                params.cell_size_half_res,
                thresh,
            );
            let mut cnt = 0usize;
            for cy in STRUCTURE_CELL_RECT.y..(STRUCTURE_CELL_RECT.y + STRUCTURE_CELL_RECT.h) {
                for cx in STRUCTURE_CELL_RECT.x..(STRUCTURE_CELL_RECT.x + STRUCTURE_CELL_RECT.w) {
                    if clumps[cy * gs.grid_w + cx] >= n_min {
                        cnt += 1;
                    }
                }
            }
            cnt
        };

    println!("n_min,k,cal_false_cells,cal_total_cells,cal_false_rate,t6_sensitivity");
    let mut best_choice: Option<(f64, u32, f64, f64)> = None;
    for n_min in 1u32..=3 {
        let mut found: Option<(f64, usize, f64)> = None;
        let mut step = 0usize;
        while step <= 18 {
            let k = 3.5 + 0.25 * step as f64;
            let false_cells: usize = cal_sweeps
                .par_iter()
                .map(|(_, gs)| count_textured_in_struct(gs, k, n_min))
                .sum();
            let rate = false_cells as f64 / total_cal_cells as f64;
            if rate <= 1e-4 {
                found = Some((k, false_cells, rate));
                break;
            }
            step += 1;
        }
        if let Some((k, false_cells, rate)) = found {
            let sens_cells: usize = sens_sweeps
                .par_iter()
                .map(|gs| count_textured_in_struct(gs, k, n_min))
                .sum();
            let sens = sens_cells as f64 / total_sens_cells as f64;
            println!(
                "{},{:.2},{},{},{:.6},{:.6}",
                n_min, k, false_cells, total_cal_cells, rate, sens
            );
            let better = match best_choice {
                None => true,
                Some((_, best_n, _, best_sens)) => {
                    sens > best_sens + 1e-12 || ((sens - best_sens).abs() <= 1e-12 && n_min < best_n)
                }
            };
            if better {
                best_choice = Some((k, n_min, rate, sens));
            }
        } else {
            println!("{},NA,NA,{},NA,NA", n_min, total_cal_cells);
        }
    }

    let (chosen_k, chosen_n_min, _, _) = best_choice.unwrap_or((5.5, 2, 0.0, 0.0));
    params.gate_k = chosen_k;
    params.gate_n_min = chosen_n_min;

    // Validation set: 100 different multi-level flat images (50 ISO64 + 50 ISO500).
    let val_cases: Vec<(Iso, u64)> = (0..100)
        .map(|i| {
            let iso = if i < 50 { Iso::Iso64 } else { Iso::Iso500 };
            (iso, 40_000 + i as u64)
        })
        .collect();

    let val_counts: Vec<(Iso, usize)> = val_cases
        .par_iter()
        .map(|&(iso, seed)| {
            let img = generate_t2_flat_scene(iso, seed);
            let an = analyze_image(
                &img,
                WIDTH,
                HEIGHT,
                layout,
                black,
                white,
                None,
                None,
                &ref_stats,
                &params,
            )?;
            let mut false_cells = 0usize;
            for cy in STRUCTURE_CELL_RECT.y..(STRUCTURE_CELL_RECT.y + STRUCTURE_CELL_RECT.h) {
                for cx in STRUCTURE_CELL_RECT.x..(STRUCTURE_CELL_RECT.x + STRUCTURE_CELL_RECT.w) {
                    if an.cells[cy * an.grid_w + cx].textured {
                        false_cells += 1;
                    }
                }
            }
            Ok::<_, String>((iso, false_cells))
        })
        .collect::<Result<Vec<_>, _>>()?;

    let val_iso64: usize = val_counts
        .iter()
        .filter(|(iso, _)| *iso == Iso::Iso64)
        .map(|(_, c)| *c)
        .sum();
    let val_iso500: usize = val_counts
        .iter()
        .filter(|(iso, _)| *iso == Iso::Iso500)
        .map(|(_, c)| *c)
        .sum();
    let val_total = val_iso64 + val_iso500;
    println!(
        "validation_k={:.2},validation_n_min={},iso64_false={},iso500_false={},total_false={}",
        chosen_k, chosen_n_min, val_iso64, val_iso500, val_total
    );
    let t2_pass = best_choice.is_some() && val_total <= 6;

    // =========================================================================
    // Main sweep (7,680 images) for T3, T4, T5, T6
    // =========================================================================
    let mut sweep_jobs = Vec::with_capacity(7680);
    for struct_idx in 0..FocusStructure::ALL.len() {
        for sys_idx in 0..SIGMA_SYS_LIST.len() {
            for b_idx in 0..SIGMA_B_LIST.len() {
                for lvl_idx in 0..4 {
                    for iso_idx in 0..2 {
                        for seed in 0..N_SEEDS {
                            sweep_jobs.push((struct_idx, sys_idx, b_idx, lvl_idx, iso_idx, seed));
                        }
                    }
                }
            }
        }
    }

    let sweep_records: Vec<SweepRecord> = sweep_jobs
        .par_iter()
        .map(|&(struct_idx, sys_idx, b_idx, lvl_idx, iso_idx, seed)| {
            let st = FocusStructure::ALL[struct_idx];
            let s_sys = SIGMA_SYS_LIST[sys_idx];
            let s_b = SIGMA_B_LIST[b_idx];
            let s_tot = (s_sys * s_sys + s_b * s_b).sqrt();
            let iso = if iso_idx == 0 { Iso::Iso64 } else { Iso::Iso500 };
            let lvl = match lvl_idx {
                0 => 300.0,
                1 => 1200.0,
                2 => 4800.0,
                _ => near_white_level(iso),
            };
            let img_seed = 100_000
                + (((((struct_idx * 4 + sys_idx) * 6 + b_idx) * 4 + lvl_idx) * 2 + iso_idx) * 8
                    + seed) as u64;
            let img = generate_focus_scene(st, s_tot, lvl, iso, 0.0, img_seed);
            let an = analyze_image(
                &img,
                WIDTH,
                HEIGHT,
                layout,
                black,
                white,
                None,
                None,
                &ref_stats,
                &params,
            )?;
            let rl = region_stats(&an, STRUCTURE_CELL_RECT, Order::L);
            let rg = region_stats(&an, STRUCTURE_CELL_RECT, Order::G);
            let clipped = rl.clipped_frac > 0.05;
            Ok::<_, String>(SweepRecord {
                struct_idx,
                sys_idx,
                b_idx,
                lvl_idx,
                iso_idx,
                seed,
                clipped,
                regions: [rl, rg],
            })
        })
        .collect::<Result<Vec<_>, _>>()?;

    let rec_at = |si: usize, syi: usize, bi: usize, li: usize, ii: usize, sd: usize| -> &SweepRecord {
        let idx = ((((si * 4 + syi) * 6 + bi) * 4 + li) * 2 + ii) * 8 + sd;
        &sweep_records[idx]
    };

    // =========================================================================
    // T5: Order choice (L vs G)
    // =========================================================================
    println!("\n=== T5 Order Choice (CSV) ===");
    println!("order,n_transitions,median_discriminability");
    let mut disc_med = [0.0_f64; 2];
    for o in Order::ALL {
        let oi = o.idx();
        let mut discs = Vec::new();
        for si in 0..FocusStructure::ALL.len() {
            for syi in [1usize, 2] {
                // sigma_sys in {0.85, 1.1}
                for li in 1..4 {
                    // L >= 1200
                    for ii in 0..2 {
                        for sd in 0..N_SEEDS {
                            for bi in 0..(SIGMA_B_LIST.len() - 1) {
                                let r0 = rec_at(si, syi, bi, li, ii, sd);
                                let r1 = rec_at(si, syi, bi + 1, li, ii, sd);
                                if r0.clipped || r1.clipped {
                                    continue;
                                }
                                let s0 = r0.regions[oi];
                                let s1 = r1.regions[oi];
                                if s0.pair == s1.pair {
                                    if let (Some(l0), Some(se0), Some(l1), Some(se1)) =
                                        (s0.ln_r, s0.se, s1.ln_r, s1.se)
                                    {
                                        let se_c = (se0 * se0 + se1 * se1).sqrt();
                                        if se_c > 0.0 {
                                            discs.push((l0 - l1).abs() / se_c);
                                        }
                                    }
                                }
                            }
                        }
                    }
                }
            }
        }
        let n_tr = discs.len();
        let med = median_f64(&mut discs);
        disc_med[oi] = med;
        println!("{},{},{:.6}", o.label(), n_tr, med);
    }
    let winning_order = if disc_med[0] >= disc_med[1] {
        Order::L
    } else {
        Order::G
    };
    let wo = winning_order.idx();
    let t5_pass = disc_med[0] > 0.0 && disc_med[1] > 0.0;

    // =========================================================================
    // T3: Monotonicity (winning order)
    // =========================================================================
    println!("\n=== T3 Monotonicity (CSV, order={}) ===", winning_order.label());
    println!("structure,sigma_sys,level_idx,iso,pair,n_steps,strict_dec,median_spearman_rho,pass");
    let mut t3_groups = 0usize;
    let mut t3_fails = 0usize;
    for si in 0..FocusStructure::ALL.len() {
        for syi in 0..SIGMA_SYS_LIST.len() {
            for li in 0..4 {
                for ii in 0..2 {
                    // Check finest pair k in {0, 1} that has >= 3 sigma_b steps detected in >= 6/8 seeds.
                    let mut chosen_eval: Option<(usize, Vec<usize>, Vec<f64>)> = None;
                    for k in 0..2 {
                        let mut valid_steps = Vec::new();
                        let mut step_means = Vec::new();
                        for bi in 0..SIGMA_B_LIST.len() {
                            let mut vals = Vec::new();
                            for sd in 0..N_SEEDS {
                                let r = rec_at(si, syi, bi, li, ii, sd);
                                if !r.clipped {
                                    let reg = r.regions[wo];
                                    if reg.pair == Some(k) {
                                        if let Some(lr) = reg.ln_r {
                                            vals.push(lr);
                                        }
                                    }
                                }
                            }
                            if vals.len() >= 6 {
                                valid_steps.push(bi);
                                step_means.push(vals.iter().sum::<f64>() / vals.len() as f64);
                            }
                        }
                        if valid_steps.len() >= 3 {
                            chosen_eval = Some((k, valid_steps, step_means));
                            break;
                        }
                    }

                    if let Some((k, steps, means)) = chosen_eval {
                        t3_groups += 1;
                        let strict_dec = means.windows(2).all(|w| w[1] < w[0]);
                        let mut rhos = Vec::new();
                        for sd in 0..N_SEEDS {
                            let mut xs = Vec::new();
                            let mut ys = Vec::new();
                            for &bi in &steps {
                                let r = rec_at(si, syi, bi, li, ii, sd);
                                if !r.clipped {
                                    let reg = r.regions[wo];
                                    if reg.pair == Some(k) {
                                        if let Some(lr) = reg.ln_r {
                                            let s_sys = SIGMA_SYS_LIST[syi];
                                            let s_b = SIGMA_B_LIST[bi];
                                            xs.push((s_sys * s_sys + s_b * s_b).sqrt());
                                            ys.push(lr);
                                        }
                                    }
                                }
                            }
                            if xs.len() >= 3 {
                                rhos.push(spearman_rho(&xs, &ys));
                            }
                        }
                        let med_rho = median_f64(&mut rhos);
                        let pass = strict_dec && med_rho <= -0.9;
                        if !pass {
                            t3_fails += 1;
                        }
                        println!(
                            "{},{:.2},{},{},{},{},{},{:.4},{}",
                            FocusStructure::ALL[si].label(),
                            SIGMA_SYS_LIST[syi],
                            li,
                            if ii == 0 { "ISO64" } else { "ISO500" },
                            k,
                            steps.len(),
                            strict_dec,
                            med_rho,
                            pass
                        );
                    }
                }
            }
        }
    }
    let t3_pass = t3_groups > 0 && t3_fails == 0;

    // =========================================================================
    // T4: Invariance across L (>= 1200) and ISO (winning order)
    // =========================================================================
    println!("\n=== T4 Invariance Summary by Structure (CSV, order={}) ===", winning_order.label());
    println!("structure,n_pairs,within_2se_frac,mean_rel_bias");
    let mut t4_total_pairs = 0usize;
    let mut t4_within_2se = 0usize;
    let mut t4_rel_bias_sum = 0.0_f64;

    for si in 0..FocusStructure::ALL.len() {
        let mut s_pairs = 0usize;
        let mut s_within = 0usize;
        let mut s_bias = 0.0_f64;

        for syi in 0..SIGMA_SYS_LIST.len() {
            for bi in 0..SIGMA_B_LIST.len() {
                for sd in 0..N_SEEDS {
                    let mut conds = Vec::new();
                    for li in 1..4 {
                        for ii in 0..2 {
                            let r = rec_at(si, syi, bi, li, ii, sd);
                            if !r.clipped {
                                conds.push(r.regions[wo]);
                            }
                        }
                    }
                    for i in 0..conds.len() {
                        for j in (i + 1)..conds.len() {
                            if conds[i].pair == conds[j].pair {
                                if let (Some(l1), Some(se1), Some(l2), Some(se2)) = (
                                    conds[i].ln_r,
                                    conds[i].se,
                                    conds[j].ln_r,
                                    conds[j].se,
                                ) {
                                    let d = l1 - l2;
                                    let se_c = (se1 * se1 + se2 * se2).sqrt();
                                    s_pairs += 1;
                                    if d.abs() < 2.0 * se_c {
                                        s_within += 1;
                                    }
                                    s_bias += (d.exp() - 1.0).abs();
                                }
                            }
                        }
                    }
                }
            }
        }
        t4_total_pairs += s_pairs;
        t4_within_2se += s_within;
        t4_rel_bias_sum += s_bias;
        let frac = if s_pairs > 0 {
            s_within as f64 / s_pairs as f64
        } else {
            0.0
        };
        let mb = if s_pairs > 0 {
            s_bias / s_pairs as f64
        } else {
            0.0
        };
        println!(
            "{},{},{:.4},{:.4}",
            FocusStructure::ALL[si].label(),
            s_pairs,
            frac,
            mb
        );
    }
    let t4_frac = if t4_total_pairs > 0 {
        t4_within_2se as f64 / t4_total_pairs as f64
    } else {
        0.0
    };
    let t4_mean_bias = if t4_total_pairs > 0 {
        t4_rel_bias_sum / t4_total_pairs as f64
    } else {
        1.0
    };
    let t4_pass = t4_total_pairs > 0 && t4_frac >= 0.95 && t4_mean_bias < 0.05;

    // =========================================================================
    // T6: Detection at sigma_sys = 1.1, sigma_b <= 1, L >= 1200, ISO64
    // =========================================================================
    println!("\n=== T6 Detection (CSV, order={}) ===", winning_order.label());
    println!("structure,sigma_b,level_idx,n_total,n_clipped,n_detected,not_detected_frac,status");
    let mut t6_eligible = 0usize;
    let mut t6_detected = 0usize;
    let mut t6_max_nd_frac = 0.0_f64;

    for si in 0..FocusStructure::ALL.len() {
        for bi in 0..3 {
            // sigma_b in {0.0, 0.5, 1.0}
            for li in 1..4 {
                // L in {1200, 4800, L_nw}
                let mut n_clipped = 0usize;
                let mut n_det = 0usize;
                for sd in 0..N_SEEDS {
                    let r = rec_at(si, 2, bi, li, 0, sd); // sys_idx=2 -> 1.1, iso_idx=0 -> ISO64
                    if r.clipped {
                        n_clipped += 1;
                    } else if r.regions[wo].state == RegionState::Detected {
                        n_det += 1;
                    }
                }
                let elig = N_SEEDS - n_clipped;
                t6_eligible += elig;
                t6_detected += n_det;
                let nd_frac = if elig > 0 {
                    1.0 - (n_det as f64 / elig as f64)
                } else {
                    1.0
                };
                let status = if elig == 0 { "clipped" } else { "ok" };
                if elig > 0 && nd_frac > t6_max_nd_frac {
                    t6_max_nd_frac = nd_frac;
                }
                println!(
                    "{},{:.1},{},{},{},{},{:.4},{}",
                    FocusStructure::ALL[si].label(),
                    SIGMA_B_LIST[bi],
                    li,
                    N_SEEDS,
                    n_clipped,
                    n_det,
                    nd_frac,
                    status
                );
            }
        }
    }
    let t6_det_rate = if t6_eligible > 0 {
        t6_detected as f64 / t6_eligible as f64
    } else {
        0.0
    };
    let t6_pass = t6_eligible > 0 && t6_det_rate >= 0.90;

    // =========================================================================
    // T7: Gain mismatch eps in {0, 0.2%, 0.5%} on SlantedEdge and Texture
    // =========================================================================
    println!("\n=== T7 Gain Mismatch (CSV, order={}) ===", winning_order.label());
    println!("structure,level,iso,sigma_b,eps,seed,equalized,eps_est,ln_r,se,bias_vs_eps0_in_se");
    let mut t7_jobs = Vec::new();
    for st in [FocusStructure::SlantedEdge, FocusStructure::Texture] {
        for lvl in [1200.0_f64, 4800.0] {
            for iso in [Iso::Iso64, Iso::Iso500] {
                for s_b in [0.0_f64, 1.0] {
                    for seed in 0..N_SEEDS {
                        t7_jobs.push((st, lvl, iso, s_b, seed));
                    }
                }
            }
        }
    }

    let t7_rows: Vec<_> = t7_jobs
        .par_iter()
        .map(|&(st, lvl, iso, s_b, seed)| {
            let s_tot = (0.85_f64 * 0.85 + s_b * s_b).sqrt();
            let mut per_eps = Vec::with_capacity(3);
            for &eps in &[0.0_f64, 0.002, 0.005] {
                let img = generate_focus_scene(
                    st,
                    s_tot,
                    lvl,
                    iso,
                    eps,
                    200_000 + seed as u64,
                );
                let an = analyze_image(
                    &img,
                    WIDTH,
                    HEIGHT,
                    layout,
                    black,
                    white,
                    None,
                    None,
                    &ref_stats,
                    &params,
                )?;
                let reg = region_stats(&an, STRUCTURE_CELL_RECT, winning_order);
                per_eps.push((eps, an.mismatch, reg));
            }
            Ok::<_, String>((st, lvl, iso, s_b, seed, per_eps))
        })
        .collect::<Result<Vec<_>, _>>()?;

    let mut t7_max_bias_se_4800 = 0.0_f64;
    for (st, lvl, iso, s_b, seed, per_eps) in &t7_rows {
        let base = per_eps[0].2;
        for &(eps, mm, reg) in per_eps {
            let bias_se = match (base.ln_r, base.se, reg.ln_r, reg.se) {
                (Some(l0), Some(se0), Some(l1), Some(se1)) => {
                    (l1 - l0).abs() / (0.5 * (se0 + se1)).max(1e-9)
                }
                _ => f64::NAN,
            };
            if (*lvl - 4800.0).abs() < 1.0 && (eps - 0.005).abs() < 1e-9 && bias_se.is_finite() {
                if bias_se > t7_max_bias_se_4800 {
                    t7_max_bias_se_4800 = bias_se;
                }
            }
            println!(
                "{},{:.0},{},{:.1},{:.3},{},{},{:.5},{},{},{:.4}",
                st.label(),
                lvl,
                iso.label(),
                s_b,
                eps,
                seed,
                mm.equalized,
                mm.eps,
                reg.ln_r.map_or("NA".to_string(), |v| format!("{v:.5}")),
                reg.se.map_or("NA".to_string(), |v| format!("{v:.5}")),
                bias_se
            );
        }
    }
    // Check mean bias at eps=0.5%, L=4800 across seeds per condition < 1 SE.
    let mut t7_pass = true;
    for st in [FocusStructure::SlantedEdge, FocusStructure::Texture] {
        for iso in [Iso::Iso64, Iso::Iso500] {
            for s_b in [0.0_f64, 1.0] {
                let mut diffs = Vec::new();
                let mut ses = Vec::new();
                for (rst, rlvl, riso, rsb, _, per_eps) in &t7_rows {
                    if *rst == st && (*rlvl - 4800.0).abs() < 1.0 && *riso == iso && *rsb == s_b {
                        if let (Some(l0), Some(se0), Some(l5), Some(se5)) = (
                            per_eps[0].2.ln_r,
                            per_eps[0].2.se,
                            per_eps[2].2.ln_r,
                            per_eps[2].2.se,
                        ) {
                            diffs.push(l5 - l0);
                            ses.push(0.5 * (se0 + se5));
                        }
                    }
                }
                if diffs.is_empty() {
                    t7_pass = false;
                } else {
                    let mean_diff = (diffs.iter().sum::<f64>() / diffs.len() as f64).abs();
                    let mean_se = ses.iter().sum::<f64>() / ses.len() as f64;
                    if mean_diff >= mean_se {
                        t7_pass = false;
                    }
                }
            }
        }
    }

    // =========================================================================
    // T9: Clipping exclusion
    // =========================================================================
    println!("\n=== T9 Clipping (CSV, order={}) ===", winning_order.label());
    println!("iso,seed,sharp_lnR,sharp_se,ref_lnR,ref_se,diff_in_2se,highlight_state,highlight_lnR,pass");
    let sharp_rect = CellRect::new(5, 0, 11, 7);
    let hi_rect = CellRect::new(5, 9, 11, 7);
    let mut t9_jobs = Vec::new();
    for iso in [Iso::Iso64, Iso::Iso500] {
        for seed in 0..N_SEEDS {
            t9_jobs.push((iso, seed as u64));
        }
    }
    let t9_res: Vec<_> = t9_jobs
        .par_iter()
        .map(|&(iso, seed)| {
            let (img_c, img_r) = generate_t9_pair(iso, 300_000 + seed);
            let an_c = analyze_image(
                &img_c,
                WIDTH,
                HEIGHT,
                layout,
                black,
                white,
                None,
                None,
                &ref_stats,
                &params,
            )?;
            let an_r = analyze_image(
                &img_r,
                WIDTH,
                HEIGHT,
                layout,
                black,
                white,
                None,
                None,
                &ref_stats,
                &params,
            )?;
            Ok::<_, String>((
                iso,
                seed,
                region_stats(&an_c, sharp_rect, winning_order),
                region_stats(&an_c, hi_rect, winning_order),
                region_stats(&an_r, sharp_rect, winning_order),
            ))
        })
        .collect::<Result<Vec<_>, _>>()?;

    let mut t9_pass = true;
    for &(iso, seed, s_c, hi_c, s_r) in &t9_res {
        let within_2se = match (s_c.ln_r, s_c.se, s_r.ln_r, s_r.se) {
            (Some(lc), Some(sec), Some(lr), Some(ser)) => {
                (lc - lr).abs() <= 2.0 * (sec * sec + ser * ser).sqrt()
            }
            _ => false,
        };
        let hi_never_higher = match (hi_c.ln_r, s_c.ln_r) {
            (Some(lh), Some(ls)) => lh < ls,
            (None, Some(_)) => true,
            _ => false,
        };
        let row_pass = within_2se && hi_never_higher;
        if !row_pass {
            t9_pass = false;
        }
        println!(
            "{},{},{},{},{},{},{},{},{},{}",
            iso.label(),
            seed,
            s_c.ln_r.map_or("NA".to_string(), |v| format!("{v:.5}")),
            s_c.se.map_or("NA".to_string(), |v| format!("{v:.5}")),
            s_r.ln_r.map_or("NA".to_string(), |v| format!("{v:.5}")),
            s_r.se.map_or("NA".to_string(), |v| format!("{v:.5}")),
            within_2se,
            hi_c.state.label(),
            hi_c.ln_r.map_or("NA".to_string(), |v| format!("{v:.5}")),
            row_pass
        );
    }

    // =========================================================================
    // Summary block
    // =========================================================================
    let elapsed_s = t_start.elapsed().as_secs_f64();
    println!("\n=== Summary ===");
    println!(
        "T1_noise_fit: {} (b_95CI_coverage={:.3}, median_a_rel_err={:.4})",
        if t1_pass { "PASS" } else { "FAIL" },
        t1_cov_frac,
        t1_med_a_err
    );
    println!(
        "T2_gate: {} (chosen_k={:.2}, chosen_n_min={}, val_false={}/{} [iso64={}, iso500={}])",
        if t2_pass { "PASS" } else { "FAIL" },
        chosen_k,
        chosen_n_min,
        val_total,
        val_cases.len() * struct_cells_per_img,
        val_iso64,
        val_iso500
    );
    println!(
        "T3_monotonicity: {} (groups={}, fails={}, order={})",
        if t3_pass { "PASS" } else { "FAIL" },
        t3_groups,
        t3_fails,
        winning_order.label()
    );
    println!(
        "T4_invariance: {} (pairs={}, within_2se={:.4}, mean_rel_bias={:.4})",
        if t4_pass { "PASS" } else { "FAIL" },
        t4_total_pairs,
        t4_frac,
        t4_mean_bias
    );
    println!(
        "T5_order_choice: {} (L_disc={:.4}, G_disc={:.4}, winner={})",
        if t5_pass { "PASS" } else { "FAIL" },
        disc_med[0],
        disc_med[1],
        winning_order.label()
    );
    println!(
        "T6_detection: {} (detected_frac={:.4}, max_not_detected_frac={:.4}, eligible={})",
        if t6_pass { "PASS" } else { "FAIL" },
        t6_det_rate,
        t6_max_nd_frac,
        t6_eligible
    );
    println!(
        "T7_gain_mismatch: {} (max_seed_bias_in_se_4800={:.4})",
        if t7_pass { "PASS" } else { "FAIL" },
        t7_max_bias_se_4800
    );
    println!(
        "T9_clipping: {} (trials={})",
        if t9_pass { "PASS" } else { "FAIL" },
        t9_res.len()
    );
    println!("elapsed_s={:.2}", elapsed_s);

    Ok(t1_pass && t2_pass && t3_pass && t4_pass && t5_pass && t6_pass && t7_pass && t9_pass)
}
