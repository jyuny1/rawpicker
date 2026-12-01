//! Synthetic generator and validation suite (T1-T7, T9) for `focus_map` v1.

use std::time::Instant;

use rayon::prelude::*;

use crate::focus::{
    analyze_image, compute_gate_sweep_data, compute_reference_stats, count_clumps_per_cell,
    region_stats_for_pair, BayerLayout, FocusParams, Order, RegionState, RegionSummary,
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

/// Generate a 1024x1024 synthetic scene for `focus_synth` with independent content and noise seeds.
///
/// Phase and texture geometry depend ONLY on `content_seed`; sensor noise depends ONLY on `noise_seed`.
pub fn generate_focus_scene_split_seed(
    structure: FocusStructure,
    sigma_total: f64,
    level: f64,
    iso: Iso,
    eps: f64,
    content_seed: u64,
    noise_seed: u64,
) -> Vec<u16> {
    let mut phase_rng = Pcg32::new(
        0x5EED_CAFE_u64.wrapping_add(content_seed.wrapping_mul(0x9E37_79B9)),
    );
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
            let mut geom_rng = Pcg32::new(
                0x7E87_1234_u64.wrapping_add(content_seed.wrapping_mul(0x517C_C1B7)),
            );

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

    add_sensor_noise_with_mismatch(&rad, WIDTH, HEIGHT, BayerLayout::rggb(), iso, eps, noise_seed)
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
    generate_focus_scene_split_seed(structure, sigma_total, level, iso, eps, seed, seed)
}

/// Generate T9 scene pair: `(with_clipped_highlight, unclipped_reference)`.
///
/// The sharp 5-deg edge spans `y in 0..1024` around `x = 480` (bright 4800 on left, dark 0 on right).
/// The clipped blurred highlight (`25000`, `sigma = 2.5`) sits adjacent on the right for `y in 256..768`
/// starting at `x_edge(y) + 26` sensor px (~2.2 * R_max, within 1..3 * R_max of the edge line),
/// so its dilated clip support (`R_max = 12` sensor px) enters `sharp_rect` (`x in 320..576`).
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

    // Sharp 5-deg edge across full height around x = 480 (bright on left, dark on right), L = 4800, sigma = 0.85.
    let angle = 5.0_f64.to_radians();
    let cos_a = angle.cos();
    let sin_a = angle.sin();
    let xc = 480.0 + phase_x;
    let yc = 512.0 + phase_y;
    let inv_s_sharp = 1.0 / (std::f64::consts::SQRT_2 * 0.85);
    for y in 0..HEIGHT {
        let dy = y as f64 - yc;
        let row = &mut rad_ref[y * WIDTH..(y + 1) * WIDTH];
        for x in 320..WIDTH {
            let d = (x as f64 - xc) * cos_a + dy * sin_a;
            row[x] = (0.5 * 4800.0 * (1.0 - erf_approx(d * inv_s_sharp))) as f32;
        }
    }

    let mut rad_clip = rad_ref.clone();
    // Adjacent clipped blurred highlight on the right side (y in 256..768, x in [x_edge(y) + 26, 896)),
    // peak 25000, sigma = 2.5. Distance between clipped area and edge line is ~26.5 sensor px (~2.2 * R_max).
    let struct_x0 = 256usize;
    let struct_w = WIDTH - struct_x0;
    let mut hi_buf = vec![0.0_f32; struct_w * HEIGHT];
    let tan_a = sin_a / cos_a;
    for y in 256..768 {
        let x_edge = xc - (y as f64 - yc) * tan_a;
        let x_hi_start = ((x_edge + 26.0).round() as usize).max(struct_x0);
        let x_hi_end = 896usize.min(WIDTH);
        for x in x_hi_start..x_hi_end {
            hi_buf[y * struct_w + (x - struct_x0)] = 25000.0;
        }
    }
    let hi_blurred = blur_separable(&hi_buf, struct_w, HEIGHT, 2.5);
    for y in 0..HEIGHT {
        let dst = &mut rad_clip[y * WIDTH + struct_x0..(y + 1) * WIDTH];
        let src = &hi_blurred[y * struct_w..(y + 1) * struct_w];
        for (d, &s) in dst.iter_mut().zip(src.iter()) {
            if s > *d {
                *d = s;
            }
        }
    }

    // Independent noise draws so reference is not pixel-identical outside the highlight.
    let img_clip = add_sensor_noise(&rad_clip, iso, seed);
    let img_ref = add_sensor_noise(&rad_ref, iso, seed.wrapping_add(0x517C_C1B7_2722_0A95));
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
    /// True when the image is excluded (clipped, or analysis errored; see `errored`).
    clipped: bool,
    /// True when analysis of this case returned an error (case is excluded and printed).
    errored: bool,
    /// Region summaries `[order_idx][pair_k]` for `k in {0, 1}`.
    regions_by_pair: [[RegionSummary; 2]; 2],
}

impl SweepRecord {
    /// Finest valid pair summary for `order_idx` (equivalent to `region_stats`).
    fn finest_region(&self, order_idx: usize) -> RegionSummary {
        let r0 = self.regions_by_pair[order_idx][0];
        if r0.is_valid() {
            return r0;
        }
        let r1 = self.regions_by_pair[order_idx][1];
        if r1.is_valid() {
            return r1;
        }
        RegionSummary {
            pair: None,
            state: RegionState::NoTexture,
            ln_r: None,
            se: None,
            se_lnr_cov: None,
            se_lnr_indep: None,
            se_cov_clamped: false,
            z_k: None,
            z_k1: None,
            textured_cells: r0.textured_cells,
            clipped_frac: r0.clipped_frac,
            n_r: r0.n_r,
            s_g: r0.s_g,
        }
    }
}

/// Split labelled per-case results into successes and an error count.
/// Print one `ERROR,<test>,<case>,<error>` line per failed case. Never abort the suite.
fn split_results<T>(test: &str, items: Vec<(String, Result<T, String>)>) -> (Vec<T>, usize) {
    let mut ok = Vec::with_capacity(items.len());
    let mut n_err = 0usize;
    for (case, res) in items {
        match res {
            Ok(v) => ok.push(v),
            Err(e) => {
                n_err += 1;
                println!("ERROR,{test},{case},{e}");
            }
        }
    }
    (ok, n_err)
}

/// Placeholder region for a failed sweep case (state `NoTexture`, no values).
fn errored_region() -> RegionSummary {
    RegionSummary {
        pair: None,
        state: RegionState::NoTexture,
        ln_r: None,
        se: None,
        se_lnr_cov: None,
        se_lnr_indep: None,
        se_cov_clamped: false,
        z_k: None,
        z_k1: None,
        textured_cells: 0,
        clipped_frac: 0.0,
        n_r: 0,
        s_g: 0.0,
    }
}

/// Return finest common valid pair `k in {0, 1}` for two `[RegionSummary; 2]` slices.
#[inline]
fn finest_common_valid_pair(a: &[RegionSummary; 2], b: &[RegionSummary; 2]) -> Option<usize> {
    (0..2).find(|&k| a[k].is_valid() && b[k].is_valid())
}

/// Return covariance-adjusted `se_lnr_cov` for a region summary (falling back to `se`).
#[inline]
fn region_se_cov(reg: &RegionSummary) -> Option<f64> {
    reg.se_lnr_cov.or(reg.se)
}

/// Count per-seed inversions between adjacent detected steps `(i, i + 1)` that violate
/// `|mean_i - mean_{i+1}| < 2 * sqrt(se_i^2 + se_{i+1}^2)`.
///
/// Each element of `step_seed_lnr[i]` is the per-seed `Option<f64>` (already filtered for unclipped).
fn count_disallowed_inversions(
    step_means: &[f64],
    step_mean_ses: &[f64],
    step_seed_lnr: &[Vec<Option<f64>>],
) -> usize {
    let m = step_means.len();
    if m < 2 || step_mean_ses.len() != m || step_seed_lnr.len() != m {
        return 0;
    }
    let mut disallowed = 0usize;
    for i in 0..(m - 1) {
        let d_mean = (step_means[i] - step_means[i + 1]).abs();
        let se_pair =
            (step_mean_ses[i] * step_mean_ses[i] + step_mean_ses[i + 1] * step_mean_ses[i + 1])
                .sqrt();
        let allowed = d_mean < 2.0 * se_pair;
        if allowed {
            continue;
        }
        let s0 = &step_seed_lnr[i];
        let s1 = &step_seed_lnr[i + 1];
        for (v0, v1) in s0.iter().zip(s1.iter()) {
            if let (Some(lr0), Some(lr1)) = (*v0, *v1) {
                if lr1 >= lr0 {
                    disallowed += 1;
                }
            }
        }
    }
    disallowed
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

    let t1_labelled: Vec<(String, Result<_, String>)> = t1_cases
        .par_iter()
        .map(|&(iso, seed)| {
            let res = (|| -> Result<_, String> {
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
                Ok((iso, seed, an.noise_fit))
            })();
            (format!("{},{}", iso.label(), seed), res)
        })
        .collect();
    let (t1_res, t1_errors) = split_results("T1", t1_labelled);

    let mut t1_b_cov = 0usize;
    let mut t1_a_errs = Vec::with_capacity(t1_res.len());
    for &(iso, seed, fit) in &t1_res {
        let a_true = iso.a() as f64;
        // Integer DN rounding adds 1/12 DN^2 per sample: Var(d) gains 2/12, v = Var(d)/2 gains 1/12,
        // so b_eff = b + 1/12 (ISO64: 9.083; ISO500: 70.083).
        let b_true = iso.b() as f64 + 1.0 / 12.0;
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
    let t1_cov_frac = if t1_res.is_empty() {
        0.0
    } else {
        t1_b_cov as f64 / t1_res.len() as f64
    };
    let t1_med_a_err = if t1_a_errs.is_empty() {
        f64::INFINITY
    } else {
        median_f64(&mut t1_a_errs)
    };
    // Errored cases count as failures of T1.
    let t1_pass = t1_errors == 0 && t1_cov_frac >= 0.90 && t1_med_a_err < 0.02;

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

    // Errored calibration images are printed, excluded from the false-rate totals, and counted as T2 errors.
    let cal_labelled: Vec<(String, Result<(Iso, crate::focus::GateSweepData), String>)> = cal_cases
        .par_iter()
        .map(|&(iso, seed)| {
            let img = generate_t2_flat_scene(iso, seed);
            let res = compute_gate_sweep_data(
                &img,
                WIDTH,
                HEIGHT,
                layout,
                black,
                white,
                &ref_stats,
                &params,
            )
            .map(|gs| (iso, gs));
            (format!("cal,{},{}", iso.label(), seed), res)
        })
        .collect();
    let (cal_sweeps, cal_errors) = split_results("T2", cal_labelled);

    // Sensitivity images: sigma_sys=1.1, sigma_b in {0, 0.5, 1}, L in {1200, 4800, L_nw}, ISO64, all T6 structures, 8 seeds.
    let mut sens_specs = Vec::new();
    let l_nw64 = near_white_level(Iso::Iso64);
    for &st in &FocusStructure::ALL {
        for &sb in &[0.0_f64, 0.5, 1.0] {
            for &lvl in &[1200.0_f64, 4800.0, l_nw64] {
                for seed in 0..N_SEEDS {
                    let s_tot = (1.1_f64 * 1.1 + sb * sb).sqrt();
                    sens_specs.push((st, s_tot, lvl, seed as u64));
                }
            }
        }
    }
    // Errored sensitivity images are printed, excluded from the sensitivity totals, and counted as T2 errors.
    let sens_labelled: Vec<(String, Result<crate::focus::GateSweepData, String>)> = sens_specs
        .par_iter()
        .map(|&(st, s_tot, lvl, seed)| {
            let img = generate_focus_scene(st, s_tot, lvl, Iso::Iso64, 0.0, 30_000 + seed);
            let res = compute_gate_sweep_data(
                &img,
                WIDTH,
                HEIGHT,
                layout,
                black,
                white,
                &ref_stats,
                &params,
            );
            (
                format!("sens,{},s_tot={:.3},L={},{}", st.label(), s_tot, lvl, seed),
                res,
            )
        })
        .collect();
    let (sens_sweeps, sens_errors) = split_results("T2", sens_labelled);

    let struct_clipped_frac = |gs: &crate::focus::GateSweepData| -> f64 {
        let cell_sz = params.cell_size_half_res;
        let x1 = (STRUCTURE_CELL_RECT.x + STRUCTURE_CELL_RECT.w).min(gs.grid_w);
        let y1 = (STRUCTURE_CELL_RECT.y + STRUCTURE_CELL_RECT.h).min(gs.grid_h);
        let mut clip_px = 0usize;
        let mut total_px = 0usize;
        for cy in STRUCTURE_CELL_RECT.y.min(gs.grid_h)..y1 {
            let hy0 = cy * cell_sz;
            let hy1 = (hy0 + cell_sz).min(gs.half_h);
            for cx in STRUCTURE_CELL_RECT.x.min(gs.grid_w)..x1 {
                let hx0 = cx * cell_sz;
                let hx1 = (hx0 + cell_sz).min(gs.half_w);
                total_px += (hx1 - hx0) * (hy1 - hy0);
                for hy in hy0..hy1 {
                    let row_off = hy * gs.half_w;
                    for hx in hx0..hx1 {
                        if gs.dilated_clip[row_off + hx] {
                            clip_px += 1;
                        }
                    }
                }
            }
        }
        if total_px > 0 {
            clip_px as f64 / total_px as f64
        } else {
            0.0
        }
    };

    let unclipped_sens_sweeps: Vec<&crate::focus::GateSweepData> = sens_sweeps
        .iter()
        .filter(|gs| struct_clipped_frac(gs) <= 0.05)
        .collect();
    let excluded_sens = sens_sweeps.len() - unclipped_sens_sweeps.len();
    println!(
        "t6_sensitivity_total_imgs={},t6_sensitivity_excluded_clipped_gt_5pct={},t6_sensitivity_eligible_imgs={}",
        sens_sweeps.len(),
        excluded_sens,
        unclipped_sens_sweeps.len()
    );

    let struct_cells_per_img = STRUCTURE_CELL_RECT.w * STRUCTURE_CELL_RECT.h;
    let total_cal_cells = cal_sweeps.len() * struct_cells_per_img;
    let total_sens_cells = unclipped_sens_sweeps.len() * struct_cells_per_img;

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
            let sens_cells: usize = unclipped_sens_sweeps
                .par_iter()
                .map(|gs| count_textured_in_struct(gs, k, n_min))
                .sum();
            let sens = if total_sens_cells > 0 {
                sens_cells as f64 / total_sens_cells as f64
            } else {
                0.0
            };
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

    let val_labelled: Vec<(String, Result<(Iso, usize), String>)> = val_cases
        .par_iter()
        .map(|&(iso, seed)| {
            let res = (|| -> Result<(Iso, usize), String> {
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
                    for cx in
                        STRUCTURE_CELL_RECT.x..(STRUCTURE_CELL_RECT.x + STRUCTURE_CELL_RECT.w)
                    {
                        if an.cells[cy * an.grid_w + cx].textured {
                            false_cells += 1;
                        }
                    }
                }
                Ok((iso, false_cells))
            })();
            (format!("val,{},{}", iso.label(), seed), res)
        })
        .collect();
    let (val_counts, val_errors) = split_results("T2", val_labelled);
    let t2_errors = cal_errors + sens_errors + val_errors;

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
    // Errored cases count as failures of T2.
    let t2_pass = t2_errors == 0 && best_choice.is_some() && val_total <= 6;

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
            let an = match analyze_image(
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
            ) {
                Ok(an) => an,
                Err(e) => {
                    // Keep the record slot (indexing in `rec_at`); exclude the case and print the error later.
                    return (
                        SweepRecord {
                            struct_idx,
                            sys_idx,
                            b_idx,
                            lvl_idx,
                            iso_idx,
                            seed,
                            clipped: true,
                            errored: true,
                            regions_by_pair: [[errored_region(); 2]; 2],
                        },
                        Some(e),
                    );
                }
            };
            let rl0 = region_stats_for_pair(&an, STRUCTURE_CELL_RECT, Order::L, 0);
            let rl1 = region_stats_for_pair(&an, STRUCTURE_CELL_RECT, Order::L, 1);
            let rg0 = region_stats_for_pair(&an, STRUCTURE_CELL_RECT, Order::G, 0);
            let rg1 = region_stats_for_pair(&an, STRUCTURE_CELL_RECT, Order::G, 1);
            let clipped = rl0.clipped_frac > 0.05;
            (
                SweepRecord {
                    struct_idx,
                    sys_idx,
                    b_idx,
                    lvl_idx,
                    iso_idx,
                    seed,
                    clipped,
                    errored: false,
                    regions_by_pair: [[rl0, rl1], [rg0, rg1]],
                },
                None,
            )
        })
        .collect::<Vec<_>>()
        .into_iter()
        .map(|(rec, err)| {
            if let Some(e) = err {
                println!(
                    "ERROR,sweep,{},{},{},{},{},{},{}",
                    FocusStructure::ALL[rec.struct_idx].label(),
                    SIGMA_SYS_LIST[rec.sys_idx],
                    SIGMA_B_LIST[rec.b_idx],
                    rec.lvl_idx,
                    if rec.iso_idx == 0 { "ISO64" } else { "ISO500" },
                    rec.seed,
                    e
                );
            }
            rec
        })
        .collect();
    // Errored sweep cases are excluded from T3-T6 and count as failures of each of these tests.
    let sweep_errors = sweep_records.iter().filter(|r| r.errored).count();

    let rec_at = |si: usize, syi: usize, bi: usize, li: usize, ii: usize, sd: usize| -> &SweepRecord {
        let idx = ((((si * 4 + syi) * 6 + bi) * 4 + li) * 2 + ii) * 8 + sd;
        &sweep_records[idx]
    };

    // =========================================================================
    // T5: Order choice (L vs G)
    // =========================================================================
    println!("\n=== T5 Order Choice (CSV) ===");
    println!("order,n_transitions,median_discriminability,skipped_clipped,skipped_no_common_valid,skipped_not_detected,skipped_zero_se");
    let mut disc_med = [0.0_f64; 2];
    let mut t5_skip_rows: Vec<(Order, usize, usize, usize, usize, [usize; 4])> = Vec::new();
    for o in Order::ALL {
        let oi = o.idx();
        let mut discs = Vec::new();
        let mut total_skips = [0usize; 4]; // [clipped, no_common_valid, not_detected, zero_se]
        for si in 0..FocusStructure::ALL.len() {
            for syi in [1usize, 2] {
                // sigma_sys in {0.85, 1.1}
                for li in 1..4 {
                    // L >= 1200
                    for ii in 0..2 {
                        let mut grp_skips = [0usize; 4];
                        for sd in 0..N_SEEDS {
                            for bi in 0..(SIGMA_B_LIST.len() - 1) {
                                let r0 = rec_at(si, syi, bi, li, ii, sd);
                                let r1 = rec_at(si, syi, bi + 1, li, ii, sd);
                                if r0.clipped || r1.clipped {
                                    grp_skips[0] += 1;
                                    continue;
                                }
                                let Some(common_k) = finest_common_valid_pair(
                                    &r0.regions_by_pair[oi],
                                    &r1.regions_by_pair[oi],
                                ) else {
                                    grp_skips[1] += 1;
                                    continue;
                                };
                                let s0 = r0.regions_by_pair[oi][common_k];
                                let s1 = r1.regions_by_pair[oi][common_k];
                                if let (Some(l0), Some(se0), Some(l1), Some(se1)) = (
                                    s0.ln_r,
                                    region_se_cov(&s0),
                                    s1.ln_r,
                                    region_se_cov(&s1),
                                ) {
                                    let se_c = (se0 * se0 + se1 * se1).sqrt();
                                    if se_c > 0.0 {
                                        discs.push((l0 - l1).abs() / se_c);
                                    } else {
                                        grp_skips[3] += 1;
                                    }
                                } else {
                                    grp_skips[2] += 1;
                                }
                            }
                        }
                        for idx in 0..4 {
                            total_skips[idx] += grp_skips[idx];
                        }
                        if grp_skips.iter().any(|&c| c > 0) {
                            t5_skip_rows.push((o, si, syi, li, ii, grp_skips));
                        }
                    }
                }
            }
        }
        let n_tr = discs.len();
        let med = median_f64(&mut discs);
        disc_med[oi] = med;
        println!(
            "{},{},{:.6},{},{},{},{}",
            o.label(),
            n_tr,
            med,
            total_skips[0],
            total_skips[1],
            total_skips[2],
            total_skips[3]
        );
    }
    println!("=== T5 Skipped Comparisons (CSV) ===");
    println!("order,structure,sigma_sys,level_idx,iso,skipped_clipped,skipped_no_common_valid,skipped_not_detected,skipped_zero_se");
    for (o, si, syi, li, ii, skips) in &t5_skip_rows {
        println!(
            "{},{},{:.2},{},{},{},{},{},{}",
            o.label(),
            FocusStructure::ALL[*si].label(),
            SIGMA_SYS_LIST[*syi],
            li,
            if *ii == 0 { "ISO64" } else { "ISO500" },
            skips[0],
            skips[1],
            skips[2],
            skips[3]
        );
    }
    let winning_order = if disc_med[0] >= disc_med[1] {
        Order::L
    } else {
        Order::G
    };
    let wo = winning_order.idx();
    // Errored sweep cases count as failures of T3-T6.
    let t5_pass = sweep_errors == 0 && disc_med[0] > 0.0 && disc_med[1] > 0.0;

    // =========================================================================
    // Z_LOW: minimum z_{k+1} of finest valid region over non-clipped ISO64, L in {1200, 4800}
    // =========================================================================
    let mut z_low: Option<f64> = None;
    for si in 0..FocusStructure::ALL.len() {
        for syi in 0..SIGMA_SYS_LIST.len() {
            for bi in 0..SIGMA_B_LIST.len() {
                for li in [1usize, 2] {
                    for sd in 0..N_SEEDS {
                        let r = rec_at(si, syi, bi, li, 0, sd);
                        if r.clipped {
                            continue;
                        }
                        let reg = r.finest_region(wo);
                        if reg.is_valid() {
                            if let Some(zk1) = reg.z_k1 {
                                z_low = Some(z_low.map_or(zk1, |m| m.min(zk1)));
                            }
                        }
                    }
                }
            }
        }
    }

    // =========================================================================
    // T3: Monotonicity (winning order), evaluated per pair k separately
    // =========================================================================
    println!("\n=== T3 Monotonicity (CSV, order={}) ===", winning_order.label());
    println!("structure,sigma_sys,level_idx,iso,pair,status,reason,n_steps,n_clipped_steps,strict_dec,disallowed_inversions,median_spearman_rho,pass");
    let mut t3_groups = 0usize;
    let mut t3_fails = 0usize;
    let mut t3_skipped = 0usize;
    for si in 0..FocusStructure::ALL.len() {
        for syi in 0..SIGMA_SYS_LIST.len() {
            for li in 0..4 {
                for ii in 0..2 {
                    for k in 0..2 {
                        let mut valid_steps = Vec::new();
                        let mut step_means = Vec::new();
                        let mut step_mean_ses = Vec::new();
                        let mut step_seed_lnr = Vec::new();
                        let mut n_clipped_steps = 0usize;
                        for bi in 0..SIGMA_B_LIST.len() {
                            let mut vals = Vec::new();
                            let mut ses = Vec::new();
                            let mut seed_vals = vec![None; N_SEEDS];
                            let mut unclipped_cnt = 0usize;
                            for sd in 0..N_SEEDS {
                                let r = rec_at(si, syi, bi, li, ii, sd);
                                if !r.clipped {
                                    unclipped_cnt += 1;
                                    let reg = r.regions_by_pair[wo][k];
                                    if let (Some(lr), Some(se_cov)) =
                                        (reg.ln_r, region_se_cov(&reg))
                                    {
                                        vals.push(lr);
                                        ses.push(se_cov);
                                        seed_vals[sd] = Some(lr);
                                    }
                                }
                            }
                            if unclipped_cnt < 6 {
                                n_clipped_steps += 1;
                            }
                            if vals.len() >= 6 {
                                valid_steps.push(bi);
                                step_means.push(vals.iter().sum::<f64>() / vals.len() as f64);
                                step_mean_ses.push(ses.iter().sum::<f64>() / ses.len() as f64);
                                step_seed_lnr.push(seed_vals);
                            }
                        }

                        if valid_steps.len() < 3 {
                            t3_skipped += 1;
                            let reason = if n_clipped_steps == SIGMA_B_LIST.len() {
                                "clipped"
                            } else if n_clipped_steps > 0 {
                                "clipped_and_fewer_than_3_detected_steps"
                            } else {
                                "fewer_than_3_detected_steps"
                            };
                            println!(
                                "{},{:.2},{},{},{},skipped,{},{},{},NA,NA,NA,NA",
                                FocusStructure::ALL[si].label(),
                                SIGMA_SYS_LIST[syi],
                                li,
                                if ii == 0 { "ISO64" } else { "ISO500" },
                                k,
                                reason,
                                valid_steps.len(),
                                n_clipped_steps
                            );
                            continue;
                        }

                        let strict_dec = step_means.windows(2).all(|w| w[1] < w[0]);
                        let disallowed_inversions = count_disallowed_inversions(
                            &step_means,
                            &step_mean_ses,
                            &step_seed_lnr,
                        );
                        let mut rhos = Vec::new();
                        for sd in 0..N_SEEDS {
                            let mut xs = Vec::new();
                            let mut ys = Vec::new();
                            for (step_pos, &bi) in valid_steps.iter().enumerate() {
                                if let Some(lr) = step_seed_lnr[step_pos][sd] {
                                    let s_sys = SIGMA_SYS_LIST[syi];
                                    let s_b = SIGMA_B_LIST[bi];
                                    xs.push((s_sys * s_sys + s_b * s_b).sqrt());
                                    ys.push(lr);
                                }
                            }
                            if xs.len() >= 3 {
                                rhos.push(spearman_rho(&xs, &ys));
                            }
                        }
                        let med_rho_str = if rhos.is_empty() {
                            "NA".to_string()
                        } else {
                            format!("{:.4}", median_f64(&mut rhos))
                        };

                        t3_groups += 1;
                        let pass = strict_dec && disallowed_inversions == 0;
                        if !pass {
                            t3_fails += 1;
                        }
                        println!(
                            "{},{:.2},{},{},{},evaluated,ok,{},{},{},{},{},{}",
                            FocusStructure::ALL[si].label(),
                            SIGMA_SYS_LIST[syi],
                            li,
                            if ii == 0 { "ISO64" } else { "ISO500" },
                            k,
                            valid_steps.len(),
                            n_clipped_steps,
                            strict_dec,
                            disallowed_inversions,
                            med_rho_str,
                            pass
                        );
                    }
                }
            }
        }
    }
    println!("t3_evaluated_groups={},t3_skipped_groups={},t3_fails={}", t3_groups, t3_skipped, t3_fails);
    let t3_pass = sweep_errors == 0 && t3_groups > 0 && t3_fails == 0;

    // =========================================================================
    // T4: Invariance across L (>= 1200) and ISO (winning order)
    // =========================================================================
    println!("\n=== T4 Clipped Cases (CSV, order={}) ===", winning_order.label());
    println!("structure,level_idx,iso,n_total,n_clipped,clipped_frac");
    for si in 0..FocusStructure::ALL.len() {
        for li in 1..4 {
            for ii in 0..2 {
                let mut n_tot = 0usize;
                let mut n_clip = 0usize;
                for syi in 0..SIGMA_SYS_LIST.len() {
                    for bi in 0..SIGMA_B_LIST.len() {
                        for sd in 0..N_SEEDS {
                            n_tot += 1;
                            if rec_at(si, syi, bi, li, ii, sd).clipped {
                                n_clip += 1;
                            }
                        }
                    }
                }
                println!(
                    "{},{},{},{},{},{:.4}",
                    FocusStructure::ALL[si].label(),
                    li,
                    if ii == 0 { "ISO64" } else { "ISO500" },
                    n_tot,
                    n_clip,
                    n_clip as f64 / n_tot as f64
                );
            }
        }
    }

    println!("\n=== T4 Invariance Summary by Structure (CSV, order={}) ===", winning_order.label());
    println!("structure,n_pairs,within_2se_frac,mean_rel_bias,skipped_clipped,skipped_no_common_valid,skipped_not_detected,skipped_zero_se");
    let mut t4_total_pairs = 0usize;
    let mut t4_within_2se = 0usize;
    let mut t4_rel_bias_sum = 0.0_f64;
    let mut t4_skip_rows: Vec<(usize, usize, usize, [usize; 4])> = Vec::new();

    for si in 0..FocusStructure::ALL.len() {
        let mut s_pairs = 0usize;
        let mut s_within = 0usize;
        let mut s_bias = 0.0_f64;
        let mut s_skips = [0usize; 4]; // [clipped, no_common_valid, not_detected, zero_se]

        for syi in 0..SIGMA_SYS_LIST.len() {
            for bi in 0..SIGMA_B_LIST.len() {
                let mut b_skips = [0usize; 4];
                for sd in 0..N_SEEDS {
                    let mut conds = Vec::with_capacity(6);
                    for li in 1..4 {
                        for ii in 0..2 {
                            conds.push(rec_at(si, syi, bi, li, ii, sd));
                        }
                    }
                    for i in 0..conds.len() {
                        for j in (i + 1)..conds.len() {
                            let ri = conds[i];
                            let rj = conds[j];
                            if ri.clipped || rj.clipped {
                                b_skips[0] += 1;
                                continue;
                            }
                            let Some(common_k) = finest_common_valid_pair(
                                &ri.regions_by_pair[wo],
                                &rj.regions_by_pair[wo],
                            ) else {
                                b_skips[1] += 1;
                                continue;
                            };
                            let ci = ri.regions_by_pair[wo][common_k];
                            let cj = rj.regions_by_pair[wo][common_k];
                            if let (Some(l1), Some(se1), Some(l2), Some(se2)) = (
                                ci.ln_r,
                                region_se_cov(&ci),
                                cj.ln_r,
                                region_se_cov(&cj),
                            ) {
                                let d = l1 - l2;
                                let se_c = (se1 * se1 + se2 * se2).sqrt();
                                if se_c <= 0.0 {
                                    b_skips[3] += 1;
                                    continue;
                                }
                                s_pairs += 1;
                                if d.abs() < 2.0 * se_c {
                                    s_within += 1;
                                }
                                s_bias += (d.exp() - 1.0).abs();
                            } else {
                                b_skips[2] += 1;
                            }
                        }
                    }
                }
                for idx in 0..4 {
                    s_skips[idx] += b_skips[idx];
                }
                if b_skips.iter().any(|&c| c > 0) {
                    t4_skip_rows.push((si, syi, bi, b_skips));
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
            "{},{},{:.4},{:.4},{},{},{},{}",
            FocusStructure::ALL[si].label(),
            s_pairs,
            frac,
            mb,
            s_skips[0],
            s_skips[1],
            s_skips[2],
            s_skips[3]
        );
    }
    println!("=== T4 Skipped Comparisons (CSV, order={}) ===", winning_order.label());
    println!("structure,sigma_sys,sigma_b,skipped_clipped,skipped_no_common_valid,skipped_not_detected,skipped_zero_se");
    for (si, syi, bi, skips) in &t4_skip_rows {
        println!(
            "{},{:.2},{:.1},{},{},{},{}",
            FocusStructure::ALL[*si].label(),
            SIGMA_SYS_LIST[*syi],
            SIGMA_B_LIST[*bi],
            skips[0],
            skips[1],
            skips[2],
            skips[3]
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
    let t4_pass = sweep_errors == 0 && t4_total_pairs > 0 && t4_frac >= 0.95 && t4_mean_bias < 0.05;

    // =========================================================================
    // T4b: Fixed-content SE calibration (split-seed, 16 cases x 30 noise seeds)
    // =========================================================================
    println!(
        "\n=== T4b SE Calibration (CSV, order={}) ===",
        winning_order.label()
    );
    println!("structure,sigma_b,level,iso,pair,n_detected,std_lnR,med_se_cov,med_se_indep,ratio_cov,ratio_indep,in_range");
    const T4B_NOISE_SEEDS: usize = 30;
    let mut t4b_cases = Vec::with_capacity(16);
    for st in [FocusStructure::SlantedEdge, FocusStructure::Texture] {
        for s_b in [0.0_f64, 1.0] {
            for lvl in [1200.0_f64, 4800.0] {
                for iso in [Iso::Iso64, Iso::Iso500] {
                    t4b_cases.push((st, s_b, lvl, iso));
                }
            }
        }
    }
    let mut t4b_jobs = Vec::with_capacity(t4b_cases.len() * T4B_NOISE_SEEDS);
    for (case_idx, &(st, s_b, lvl, iso)) in t4b_cases.iter().enumerate() {
        let content_seed = 400_000 + case_idx as u64;
        for noise_idx in 0..T4B_NOISE_SEEDS {
            let noise_seed = 500_000 + (case_idx * T4B_NOISE_SEEDS + noise_idx) as u64;
            t4b_jobs.push((
                case_idx,
                noise_idx,
                st,
                s_b,
                lvl,
                iso,
                content_seed,
                noise_seed,
            ));
        }
    }
    let t4b_raw: Vec<(usize, String, Result<[RegionSummary; 2], String>)> = t4b_jobs
        .par_iter()
        .map(
            |&(case_idx, noise_idx, st, s_b, lvl, iso, content_seed, noise_seed)| {
                let s_tot = (1.1_f64 * 1.1 + s_b * s_b).sqrt();
                let img = generate_focus_scene_split_seed(
                    st,
                    s_tot,
                    lvl,
                    iso,
                    0.0,
                    content_seed,
                    noise_seed,
                );
                let res = analyze_image(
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
                )
                .map(|an| {
                    [
                        region_stats_for_pair(&an, STRUCTURE_CELL_RECT, winning_order, 0),
                        region_stats_for_pair(&an, STRUCTURE_CELL_RECT, winning_order, 1),
                    ]
                });
                let label = format!(
                    "{},{:.1},{:.0},{},{}",
                    st.label(),
                    s_b,
                    lvl,
                    iso.label(),
                    noise_idx
                );
                (case_idx, label, res)
            },
        )
        .collect();

    let mut t4b_per_case: Vec<Vec<[RegionSummary; 2]>> = vec![Vec::new(); t4b_cases.len()];
    let mut t4b_errors = 0usize;
    for (case_idx, label, res) in t4b_raw {
        match res {
            Ok(regs) => t4b_per_case[case_idx].push(regs),
            Err(e) => {
                t4b_errors += 1;
                println!("ERROR,T4b,{label},{e}");
            }
        }
    }

    let mut t4b_in_range = 0usize;
    let mut t4b_cov_ratios = Vec::with_capacity(t4b_cases.len());
    let mut t4b_indep_ratios = Vec::with_capacity(t4b_cases.len());
    for (case_idx, &(st, s_b, lvl, iso)) in t4b_cases.iter().enumerate() {
        let det_seeds: Vec<&[RegionSummary; 2]> = t4b_per_case[case_idx]
            .iter()
            .filter(|regs| {
                regs[0].clipped_frac <= 0.05 && (regs[0].is_detected() || regs[1].is_detected())
            })
            .collect();
        let common_k = if det_seeds.is_empty() {
            None
        } else {
            (0..2).find(|&k| {
                det_seeds.iter().all(|regs| {
                    regs[k].is_valid()
                        && regs[k].is_detected()
                        && regs[k].ln_r.is_some()
                        && region_se_cov(&regs[k]).is_some()
                        && regs[k].se_lnr_indep.is_some()
                })
            })
        };

        if let (true, Some(k)) = (det_seeds.len() >= 2, common_k) {
            let mut ln_rs = Vec::with_capacity(det_seeds.len());
            let mut se_covs = Vec::with_capacity(det_seeds.len());
            let mut se_indeps = Vec::with_capacity(det_seeds.len());
            for regs in &det_seeds {
                if let (Some(lr), Some(sc), Some(si)) = (
                    regs[k].ln_r,
                    region_se_cov(&regs[k]),
                    regs[k].se_lnr_indep,
                ) {
                    ln_rs.push(lr);
                    se_covs.push(sc);
                    se_indeps.push(si);
                }
            }
            let n = ln_rs.len() as f64;
            let mean = ln_rs.iter().sum::<f64>() / n;
            let var = ln_rs.iter().map(|&x| (x - mean) * (x - mean)).sum::<f64>() / (n - 1.0);
            let std_lnr = var.sqrt();
            let med_cov = median_f64(&mut se_covs);
            let med_indep = median_f64(&mut se_indeps);
            let ratio_cov = if med_cov > 0.0 {
                std_lnr / med_cov
            } else {
                f64::NAN
            };
            let ratio_indep = if med_indep > 0.0 {
                std_lnr / med_indep
            } else {
                f64::NAN
            };
            let in_range = ratio_cov.is_finite() && (0.8..=1.25).contains(&ratio_cov);
            if in_range {
                t4b_in_range += 1;
            }
            if ratio_cov.is_finite() {
                t4b_cov_ratios.push(ratio_cov);
            }
            if ratio_indep.is_finite() {
                t4b_indep_ratios.push(ratio_indep);
            }
            println!(
                "{},{:.1},{:.0},{},{},{},{:.6},{:.6},{:.6},{:.4},{:.4},{}",
                st.label(),
                s_b,
                lvl,
                iso.label(),
                k,
                det_seeds.len(),
                std_lnr,
                med_cov,
                med_indep,
                ratio_cov,
                ratio_indep,
                in_range
            );
        } else {
            println!(
                "{},{:.1},{:.0},{},NA,{},NA,NA,NA,NA,NA,false",
                st.label(),
                s_b,
                lvl,
                iso.label(),
                det_seeds.len()
            );
        }
    }
    let fmt_ratio_range = |vals: &[f64]| -> String {
        let mut min_v = f64::INFINITY;
        let mut max_v = f64::NEG_INFINITY;
        let mut any = false;
        for &v in vals {
            if v.is_finite() {
                min_v = min_v.min(v);
                max_v = max_v.max(v);
                any = true;
            }
        }
        if any {
            format!("[{min_v:.4}, {max_v:.4}]")
        } else {
            "[NA, NA]".to_string()
        }
    };
    let t4b_cov_range_str = fmt_ratio_range(&t4b_cov_ratios);
    let t4b_indep_range_str = fmt_ratio_range(&t4b_indep_ratios);
    let t4b_pass = t4b_errors == 0 && t4b_in_range == t4b_cases.len();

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
                    } else if r.finest_region(wo).state == RegionState::Detected {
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
    let t6_pass = sweep_errors == 0 && t6_eligible > 0 && t6_det_rate >= 0.90;

    // =========================================================================
    // T7: Gain mismatch eps in {0, 0.2%, 0.5%} on SlantedEdge and Texture
    // =========================================================================
    println!("\n=== T7 Gain Mismatch (CSV, order={}) ===", winning_order.label());
    println!("structure,level,iso,sigma_b,eps,seed,equalized,eps_est,common_pair,base_state,eps_state,det_match,ln_r,se,bias_vs_eps0_in_se");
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

    // A job with any errored eps image is dropped (printed) and counted as a T7 failure.
    let t7_labelled: Vec<(String, Result<_, String>)> = t7_jobs
        .par_iter()
        .map(|&(st, lvl, iso, s_b, seed)| {
            let res = (|| -> Result<_, String> {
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
                    let regs = [
                        region_stats_for_pair(&an, STRUCTURE_CELL_RECT, winning_order, 0),
                        region_stats_for_pair(&an, STRUCTURE_CELL_RECT, winning_order, 1),
                    ];
                    per_eps.push((eps, an.mismatch, regs));
                }
                Ok((st, lvl, iso, s_b, seed, per_eps))
            })();
            (
                format!("{},{},{},{},{}", st.label(), lvl, iso.label(), s_b, seed),
                res,
            )
        })
        .collect();
    let (t7_rows, t7_errors) = split_results("T7", t7_labelled);

    let mut t7_max_bias_se_4800 = 0.0_f64;
    for (st, lvl, iso, s_b, seed, per_eps) in &t7_rows {
        let base_regs = &per_eps[0].2;
        for &(eps, mm, regs) in per_eps {
            let common_k = finest_common_valid_pair(base_regs, &regs);
            let (base_reg, cur_reg) = match common_k {
                Some(k) => (base_regs[k], regs[k]),
                None => (base_regs[0], regs[0]),
            };
            let det_match = common_k.is_some() && (base_reg.is_detected() == cur_reg.is_detected());
            let bias_se = if common_k.is_some() {
                match (
                    base_reg.ln_r,
                    region_se_cov(&base_reg),
                    cur_reg.ln_r,
                    region_se_cov(&cur_reg),
                ) {
                    (Some(l0), Some(se0), Some(l1), Some(se1)) => {
                        (l1 - l0).abs() / (0.5 * (se0 + se1)).max(1e-9)
                    }
                    _ => f64::NAN,
                }
            } else {
                f64::NAN
            };
            if (*lvl - 4800.0).abs() < 1.0 && (eps - 0.005).abs() < 1e-9 && bias_se.is_finite() {
                if bias_se > t7_max_bias_se_4800 {
                    t7_max_bias_se_4800 = bias_se;
                }
            }
            println!(
                "{},{:.0},{},{:.1},{:.3},{},{},{:.5},{},{},{},{},{},{},{:.4}",
                st.label(),
                lvl,
                iso.label(),
                s_b,
                eps,
                seed,
                mm.equalized,
                mm.eps,
                common_k.map_or("NA".to_string(), |k| k.to_string()),
                base_reg.state.label(),
                cur_reg.state.label(),
                det_match,
                cur_reg.ln_r.map_or("NA".to_string(), |v| format!("{v:.5}")),
                region_se_cov(&cur_reg).map_or("NA".to_string(), |v| format!("{v:.5}")),
                bias_se
            );
        }
    }
    // Check mean bias at eps=0.5%, L=4800 across seeds per condition < 1 SE on finest common valid pair,
    // and fail the condition if any seed changes detection state between eps=0 and eps=0.5%.
    let mut t7_pass = t7_errors == 0;
    for st in [FocusStructure::SlantedEdge, FocusStructure::Texture] {
        for iso in [Iso::Iso64, Iso::Iso500] {
            for s_b in [0.0_f64, 1.0] {
                let mut diffs = Vec::new();
                let mut ses = Vec::new();
                let mut cond_fail = false;
                for (rst, rlvl, riso, rsb, _, per_eps) in &t7_rows {
                    if *rst == st && (*rlvl - 4800.0).abs() < 1.0 && *riso == iso && *rsb == s_b {
                        let base_regs = &per_eps[0].2;
                        let eps5_regs = &per_eps[2].2;
                        match finest_common_valid_pair(base_regs, eps5_regs) {
                            None => {
                                cond_fail = true;
                            }
                            Some(k) => {
                                let b = base_regs[k];
                                let e5 = eps5_regs[k];
                                if b.is_detected() != e5.is_detected() {
                                    cond_fail = true;
                                } else if let (Some(l0), Some(se0), Some(l5), Some(se5)) = (
                                    b.ln_r,
                                    region_se_cov(&b),
                                    e5.ln_r,
                                    region_se_cov(&e5),
                                ) {
                                    diffs.push(l5 - l0);
                                    ses.push(0.5 * (se0 + se5));
                                }
                            }
                        }
                    }
                }
                if cond_fail || diffs.is_empty() {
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
    println!("iso,seed,common_sr_pair,sharp_clipped_frac,sharp_lnR,sharp_se,ref_lnR,ref_se,diff_in_2se,sharp_pair,highlight_pair,highlight_state,highlight_lnR,pass");
    let sharp_rect = CellRect::new(5, 0, 4, 16);
    let hi_rect = CellRect::new(9, 3, 6, 10);
    let mut t9_jobs = Vec::new();
    for iso in [Iso::Iso64, Iso::Iso500] {
        for seed in 0..N_SEEDS {
            t9_jobs.push((iso, seed as u64));
        }
    }
    let t9_labelled: Vec<(String, Result<_, String>)> = t9_jobs
        .par_iter()
        .map(|&(iso, seed)| {
            let res = (|| -> Result<_, String> {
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
                let sc = [
                    region_stats_for_pair(&an_c, sharp_rect, winning_order, 0),
                    region_stats_for_pair(&an_c, sharp_rect, winning_order, 1),
                ];
                let hic = [
                    region_stats_for_pair(&an_c, hi_rect, winning_order, 0),
                    region_stats_for_pair(&an_c, hi_rect, winning_order, 1),
                ];
                let sr = [
                    region_stats_for_pair(&an_r, sharp_rect, winning_order, 0),
                    region_stats_for_pair(&an_r, sharp_rect, winning_order, 1),
                ];
                Ok((iso, seed, sc, hic, sr))
            })();
            (format!("{},{}", iso.label(), seed), res)
        })
        .collect();
    let (t9_res, t9_errors) = split_results("T9", t9_labelled);

    // Errored cases count as failures of T9.
    let mut t9_pass = t9_errors == 0;
    for &(iso, seed, sc, hic, sr) in &t9_res {
        let common_sr = finest_common_valid_pair(&sc, &sr);
        let (sc_ref_row, sr_ref_row) = match common_sr {
            Some(k) => (sc[k], sr[k]),
            None => (sc[0], sr[0]),
        };
        let has_clip_overlap = sc_ref_row.clipped_frac > 0.0;
        let within_2se = if common_sr.is_some() && has_clip_overlap {
            match (
                sc_ref_row.ln_r,
                region_se_cov(&sc_ref_row),
                sr_ref_row.ln_r,
                region_se_cov(&sr_ref_row),
            ) {
                (Some(lc), Some(sec), Some(lr), Some(ser)) => {
                    (lc - lr).abs() <= 2.0 * (sec * sec + ser * ser).sqrt()
                }
                _ => false,
            }
        } else {
            false
        };

        // Compare highlight against sharp edge on a common pair; if sharp edge detects pair 0
        // and highlight detects only pair 1 or none, highlight counts as lower.
        let (sharp_det_pair, hi_det_pair, hi_reg_disp, hi_never_higher) = if sc[0].is_detected() {
            if let (Some(ls), Some(lh)) = (sc[0].ln_r, hic[0].ln_r) {
                (Some(0usize), Some(0usize), hic[0], lh < ls)
            } else if hic[1].is_detected() {
                (Some(0usize), Some(1usize), hic[1], true)
            } else {
                (Some(0usize), None, hic[0], true)
            }
        } else if sc[1].is_detected() {
            if hic[0].is_detected() {
                (Some(1usize), Some(0usize), hic[0], false)
            } else if let (Some(ls), Some(lh)) = (sc[1].ln_r, hic[1].ln_r) {
                (Some(1usize), Some(1usize), hic[1], lh < ls)
            } else {
                (Some(1usize), None, hic[1], true)
            }
        } else {
            (None, None, hic[0], false)
        };

        let row_pass = within_2se && hi_never_higher;
        if !row_pass {
            t9_pass = false;
        }
        println!(
            "{},{},{},{:.4},{},{},{},{},{},{},{},{},{},{}",
            iso.label(),
            seed,
            common_sr.map_or("NA".to_string(), |k| k.to_string()),
            sc_ref_row.clipped_frac,
            sc_ref_row.ln_r.map_or("NA".to_string(), |v| format!("{v:.5}")),
            region_se_cov(&sc_ref_row).map_or("NA".to_string(), |v| format!("{v:.5}")),
            sr_ref_row.ln_r.map_or("NA".to_string(), |v| format!("{v:.5}")),
            region_se_cov(&sr_ref_row).map_or("NA".to_string(), |v| format!("{v:.5}")),
            within_2se,
            sharp_det_pair.map_or("NA".to_string(), |k| k.to_string()),
            hi_det_pair.map_or("NA".to_string(), |k| k.to_string()),
            hi_reg_disp.state.label(),
            hi_reg_disp.ln_r.map_or("NA".to_string(), |v| format!("{v:.5}")),
            row_pass
        );
    }

    // =========================================================================
    // Summary block
    // =========================================================================
    let elapsed_s = t_start.elapsed().as_secs_f64();
    println!("\n=== Summary ===");
    println!(
        "T1_noise_fit: {} (b_95CI_coverage={:.3}, median_a_rel_err={:.4}, errors={})",
        if t1_pass { "PASS" } else { "FAIL" },
        t1_cov_frac,
        t1_med_a_err,
        t1_errors
    );
    println!(
        "T2_gate: {} (chosen_k={:.2}, chosen_n_min={}, val_false={}/{} [iso64={}, iso500={}], errors={})",
        if t2_pass { "PASS" } else { "FAIL" },
        chosen_k,
        chosen_n_min,
        val_total,
        val_cases.len() * struct_cells_per_img,
        val_iso64,
        val_iso500,
        t2_errors
    );
    println!(
        "T3_monotonicity: {} (groups={}, fails={}, order={}, errors={})",
        if t3_pass { "PASS" } else { "FAIL" },
        t3_groups,
        t3_fails,
        winning_order.label(),
        sweep_errors
    );
    println!(
        "T4_invariance: {} (pairs={}, within_2se={:.4}, mean_rel_bias={:.4}, errors={})",
        if t4_pass { "PASS" } else { "FAIL" },
        t4_total_pairs,
        t4_frac,
        t4_mean_bias,
        sweep_errors
    );
    println!(
        "T4b_se_calibration: {} (cases={}, in_range={}/{}, cov_ratio_range={}, indep_ratio_range={}, errors={})",
        if t4b_pass { "PASS" } else { "FAIL" },
        t4b_cases.len(),
        t4b_in_range,
        t4b_cases.len(),
        t4b_cov_range_str,
        t4b_indep_range_str,
        t4b_errors
    );
    println!(
        "T5_order_choice: {} (L_disc={:.4}, G_disc={:.4}, winner={}, errors={})",
        if t5_pass { "PASS" } else { "FAIL" },
        disc_med[0],
        disc_med[1],
        winning_order.label(),
        sweep_errors
    );
    println!(
        "T6_detection: {} (detected_frac={:.4}, max_not_detected_frac={:.4}, eligible={}, errors={})",
        if t6_pass { "PASS" } else { "FAIL" },
        t6_det_rate,
        t6_max_nd_frac,
        t6_eligible,
        sweep_errors
    );
    println!(
        "T7_gain_mismatch: {} (max_seed_bias_in_se_4800={:.4}, errors={})",
        if t7_pass { "PASS" } else { "FAIL" },
        t7_max_bias_se_4800,
        t7_errors
    );
    println!(
        "T9_clipping: {} (trials={}, errors={})",
        if t9_pass { "PASS" } else { "FAIL" },
        t9_res.len(),
        t9_errors
    );
    match z_low {
        Some(zl) => println!("Z_LOW={:.4}", zl),
        None => println!("Z_LOW=NA"),
    }
    println!("elapsed_s={:.2}", elapsed_s);

    Ok(t1_pass
        && t2_pass
        && t3_pass
        && t4_pass
        && t4b_pass
        && t5_pass
        && t6_pass
        && t7_pass
        && t9_pass)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn split_seed_matches_legacy_and_decouples_noise() {
        let a = generate_focus_scene(FocusStructure::Texture, 1.1, 1200.0, Iso::Iso64, 0.0, 42);
        let b = generate_focus_scene_split_seed(
            FocusStructure::Texture,
            1.1,
            1200.0,
            Iso::Iso64,
            0.0,
            42,
            42,
        );
        assert_eq!(a, b);

        let c = generate_focus_scene_split_seed(
            FocusStructure::Texture,
            1.1,
            1200.0,
            Iso::Iso64,
            0.0,
            42,
            43,
        );
        assert_ne!(a, c);
    }

    #[test]
    fn t3_disallowed_inversion_rule() {
        // Step 0 -> 1: |dmean| = 0.01 < 2 * sqrt(0.05^2 + 0.05^2) ≈ 0.1414 -> inversion allowed.
        // Step 1 -> 2: |dmean| = 0.50 >= 2 * sqrt(0.05^2 + 0.05^2) -> inversion disallowed.
        let means = [2.00, 1.99, 1.49];
        let ses = [0.05, 0.05, 0.05];
        let seed_lnr = vec![
            vec![Some(1.98), Some(2.02)], // step 0
            vec![Some(2.01), Some(1.97)], // step 1 (seed 0 inverted 1.98 -> 2.01, allowed)
            vec![Some(1.50), Some(1.98)], // step 2 (seed 1 inverted 1.97 -> 1.98, disallowed)
        ];
        assert_eq!(count_disallowed_inversions(&means, &ses, &seed_lnr), 1);
    }
}
