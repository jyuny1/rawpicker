//! Deterministic synthetic Bayer mosaic generator for validating the v1
//! sharpness pipeline without external RNG or image crates.

use crate::sharpness::CellRect;
use rayon::prelude::*;

/// Standard synthetic canvas dimensions (8x8 noise tiles of 128x128 px; 16x16 cells of 64x64 px).
pub const WIDTH: usize = 1024;
pub const HEIGHT: usize = 1024;

/// Sensor black level and 14-bit saturation ceiling in DN.
pub const BLACK_LEVEL: f32 = 1008.0;
pub const MAX_DN: f32 = 15892.0;

/// Calibration band levels (DN above black) in the left 25% (`x in 0..256`),
/// each occupying 256 sensor rows (2 tile rows) aligned to 128x128 tile boundaries.
pub const CALIB_LEVELS: [f32; 4] = [0.0, 300.0, 1200.0, 4800.0];

/// Cell-grid rectangle (`cx in 5..16, cy in 0..16`) covering the structure region
/// (`x in 320..1024`), leaving a 64 px (1-cell) buffer after the calibration area (`x in 0..256`).
pub const STRUCTURE_CELL_RECT: CellRect = CellRect::new(5, 0, 11, 16);

/// Simulated sensor ISO settings.
///
/// Signal-to-noise parametrization:
/// - `gain` = `1 / a` (electrons per DN, so `gain_scale = 1 / a`)
/// - `electrons = radiance * gain`
/// - `shot_dn = Poisson(electrons) / gain = Poisson(radiance / a) * a`, with `Var = a * radiance`
/// - `read_dn = Normal(0, sigma_r)`, with `Var = sigma_r^2 = b`
/// - Total DN variance: `Var(DN) = a * mu + b`:
///   - ISO 64:  `a = 1.0`, `b = 9.0`  (`gain = 1.0 e-/DN`,    `sigma_r = 3.0 DN`)
///   - ISO 500: `a = 7.8`, `b = 70.0` (`gain = 1/7.8 e-/DN`,  `sigma_r = sqrt(70) ≈ 8.3666 DN`)
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Iso {
    Iso64,
    Iso500,
}

impl Iso {
    pub fn label(self) -> &'static str {
        match self {
            Iso::Iso64 => "ISO64",
            Iso::Iso500 => "ISO500",
        }
    }

    pub fn a(self) -> f32 {
        match self {
            Iso::Iso64 => 1.0,
            Iso::Iso500 => 7.8,
        }
    }

    pub fn b(self) -> f32 {
        match self {
            Iso::Iso64 => 9.0,
            Iso::Iso500 => 70.0,
        }
    }

    /// Electrons per DN (`1 / a`).
    pub fn gain(self) -> f64 {
        1.0 / (self.a() as f64)
    }

    /// Read-noise standard deviation in DN (`sqrt(b)`).
    pub fn sigma_r(self) -> f64 {
        (self.b() as f64).sqrt()
    }
}

/// Synthetic structure types placed in the right 75% (`x >= 320`).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Structure {
    Edge,
    Line,
    Point,
    Texture,
}

impl Structure {
    pub const ALL: [Structure; 4] = [
        Structure::Edge,
        Structure::Line,
        Structure::Point,
        Structure::Texture,
    ];

    pub fn label(self) -> &'static str {
        match self {
            Structure::Edge => "Edge",
            Structure::Line => "Line",
            Structure::Point => "Point",
            Structure::Texture => "Texture",
        }
    }
}

/// Deterministic PCG32 PRNG.
pub struct Pcg32 {
    state: u64,
    inc: u64,
}

impl Pcg32 {
    pub fn new(seed: u64) -> Self {
        let mut rng = Self {
            state: 0,
            inc: (seed << 1) | 1,
        };
        rng.next_u32();
        rng.state = rng.state.wrapping_add(seed);
        rng.next_u32();
        rng
    }

    #[inline]
    pub fn next_u32(&mut self) -> u32 {
        let old = self.state;
        self.state = old
            .wrapping_mul(6_364_136_223_846_793_005)
            .wrapping_add(self.inc);
        let xorshifted = (((old >> 18) ^ old) >> 27) as u32;
        let rot = (old >> 59) as u32;
        xorshifted.rotate_right(rot)
    }

    #[inline]
    pub fn next_f64(&mut self) -> f64 {
        let hi = (self.next_u32() >> 5) as u64;
        let lo = (self.next_u32() >> 6) as u64;
        ((hi << 26) | lo) as f64 * (1.0 / ((1u64 << 53) as f64))
    }

    /// Standard normal `N(0, 1)` via Box-Muller transform.
    #[inline]
    pub fn next_normal(&mut self) -> f64 {
        let u1 = self.next_f64().max(1e-12);
        let u2 = self.next_f64();
        let r = (-2.0 * u1.ln()).sqrt();
        let theta = 2.0 * std::f64::consts::PI * u2;
        r * theta.cos()
    }

    /// Poisson sample: exact Knuth algorithm for `lambda <= 20`, Gaussian approx for `lambda > 20`.
    #[inline]
    pub fn next_poisson(&mut self, lambda: f64) -> f64 {
        if lambda <= 0.0 {
            return 0.0;
        }
        if lambda <= 20.0 {
            let l = (-lambda).exp();
            let mut k = 0u64;
            let mut p = 1.0_f64;
            loop {
                k += 1;
                p *= self.next_f64();
                if p <= l {
                    break;
                }
            }
            (k - 1) as f64
        } else {
            (lambda + lambda.sqrt() * self.next_normal()).max(0.0).round()
        }
    }
}

pub fn gaussian_kernel(sigma: f32) -> (Vec<f32>, usize) {
    let radius = (3.0 * sigma).ceil().max(1.0) as usize;
    let len = 2 * radius + 1;
    let mut k = vec![0.0_f32; len];
    let inv_2s2 = 0.5 / (sigma * sigma);
    let mut sum = 0.0_f64;
    for (i, slot) in k.iter_mut().enumerate() {
        let d = i as f32 - radius as f32;
        let v = (-d * d * inv_2s2).exp();
        *slot = v;
        sum += v as f64;
    }
    let inv_sum = (1.0 / sum) as f32;
    for v in &mut k {
        *v *= inv_sum;
    }
    (k, radius)
}

pub fn blur_separable(src: &[f32], w: usize, h: usize, sigma: f32) -> Vec<f32> {
    if sigma <= 0.0 {
        return src.to_vec();
    }
    let (kernel, radius) = gaussian_kernel(sigma);
    let r = radius as isize;
    let max_x = (w - 1) as isize;
    let max_y = (h - 1) as isize;

    let mut horiz = vec![0.0_f32; w * h];
    horiz
        .par_chunks_exact_mut(w)
        .enumerate()
        .for_each(|(y, out_row)| {
            let in_row = &src[y * w..(y + 1) * w];
            for (x, out) in out_row.iter_mut().enumerate() {
                let xi = x as isize;
                let mut acc = 0.0_f32;
                for (ki, &kv) in kernel.iter().enumerate() {
                    let sx = (xi + ki as isize - r).clamp(0, max_x) as usize;
                    acc += kv * in_row[sx];
                }
                *out = acc;
            }
        });

    let mut out = vec![0.0_f32; w * h];
    out.par_chunks_exact_mut(w)
        .enumerate()
        .for_each(|(y, out_row)| {
            let yi = y as isize;
            for (ki, &kv) in kernel.iter().enumerate() {
                let sy = (yi + ki as isize - r).clamp(0, max_y) as usize;
                let in_row = &horiz[sy * w..(sy + 1) * w];
                for x in 0..w {
                    out_row[x] += kv * in_row[x];
                }
            }
        });
    out
}

/// Convert a continuous radiance plane (DN above black) into a noisy RGGB `u16` Bayer mosaic.
pub fn add_sensor_noise(radiance: &[f32], iso: Iso, seed: u64) -> Vec<u16> {
    let gain = iso.gain();
    let sigma_r = iso.sigma_r();
    let mut rng = Pcg32::new(seed);
    let mut out = Vec::with_capacity(radiance.len());

    for &rad in radiance {
        let electrons = (rad.max(0.0) as f64) * gain;
        let shot_dn = rng.next_poisson(electrons) / gain;
        let read_dn = rng.next_normal() * sigma_r;
        let dn = (shot_dn + read_dn + BLACK_LEVEL as f64)
            .round()
            .clamp(0.0, MAX_DN as f64) as u16;
        out.push(dn);
    }
    out
}

/// Generate a 1024x1024 synthetic RGGB mosaic containing:
/// - Left 25% (`x in 0..256`): 4 flat horizontal calibration bands (`{0, 300, 1200, 4800}`),
///   256 rows each, aligned to 128x128 tile boundaries.
/// - Right 75% (`x in 256..1024`): black buffer `256..320`, then `structure` at `x in 320..1024`
///   blurred with `sigma_b` sensor px.
pub fn generate_scene(
    structure: Structure,
    sigma_b: f32,
    level: f32,
    iso: Iso,
    seed: u64,
) -> Vec<u16> {
    let calib_w = 256usize;
    let struct_x0 = 256usize;
    let struct_w = WIDTH - struct_x0; // 768 px
    let active_x0 = 320usize; // 64 px buffer after calibration bands

    let mut struct_rad = vec![0.0_f32; struct_w * HEIGHT];
    match structure {
        Structure::Edge => {
            let edge_x = 672usize - struct_x0;
            for y in 0..HEIGHT {
                let row = &mut struct_rad[y * struct_w..(y + 1) * struct_w];
                for x in edge_x..struct_w {
                    row[x] = level;
                }
            }
        }
        Structure::Line => {
            let local_start = active_x0 - struct_x0; // 64
            let mut lx = local_start + 32;
            while lx + 1 < struct_w {
                for y in 0..HEIGHT {
                    let row = &mut struct_rad[y * struct_w..(y + 1) * struct_w];
                    row[lx] = level;
                    row[lx + 1] = level;
                }
                lx += 64;
            }
        }
        Structure::Point => {
            let local_start = active_x0 - struct_x0;
            let mut py = 16usize;
            while py + 1 < HEIGHT {
                let mut px = local_start + 16;
                while px + 1 < struct_w {
                    struct_rad[py * struct_w + px] = level;
                    struct_rad[py * struct_w + px + 1] = level;
                    struct_rad[(py + 1) * struct_w + px] = level;
                    struct_rad[(py + 1) * struct_w + px + 1] = level;
                    px += 32;
                }
                py += 32;
            }
        }
        Structure::Texture => {
            // Deterministic jittered 8x8 grid of 2x2 px dots (spacing ~6-10 px).
            let mut geom_rng = Pcg32::new(0x7E87_0001);
            let local_start = active_x0 - struct_x0;
            let mut gy = 0usize;
            while gy + 7 < HEIGHT {
                let mut gx = local_start;
                while gx + 7 < struct_w {
                    let dx = 1 + (geom_rng.next_u32() % 5) as usize;
                    let dy = 1 + (geom_rng.next_u32() % 5) as usize;
                    let px = gx + dx;
                    let py = gy + dy;
                    if px + 1 < struct_w && py + 1 < HEIGHT {
                        struct_rad[py * struct_w + px] = level;
                        struct_rad[py * struct_w + px + 1] = level;
                        struct_rad[(py + 1) * struct_w + px] = level;
                        struct_rad[(py + 1) * struct_w + px + 1] = level;
                    }
                    gx += 8;
                }
                gy += 8;
            }
        }
    }

    let blurred_struct = blur_separable(&struct_rad, struct_w, HEIGHT, sigma_b);

    let mut full_rad = vec![0.0_f32; WIDTH * HEIGHT];
    for y in 0..HEIGHT {
        let band = (y / 256).min(CALIB_LEVELS.len() - 1);
        let calib_val = CALIB_LEVELS[band];
        let dst_row = &mut full_rad[y * WIDTH..(y + 1) * WIDTH];
        for slot in &mut dst_row[..calib_w] {
            *slot = calib_val;
        }
        let src_row = &blurred_struct[y * struct_w..(y + 1) * struct_w];
        dst_row[struct_x0..].copy_from_slice(src_row);
    }

    add_sensor_noise(&full_rad, iso, seed)
}

/// Generate a constant flat-level noisy RGGB mosaic of arbitrary dimensions.
pub fn generate_constant_flat(
    width: usize,
    height: usize,
    level: f32,
    iso: Iso,
    seed: u64,
) -> Vec<u16> {
    let rad = vec![level; width * height];
    add_sensor_noise(&rad, iso, seed)
}

/// Generate a 1024x1024 multi-level flat calibration mosaic (4 horizontal bands across full width).
pub fn generate_multilevel_flat(iso: Iso, seed: u64) -> Vec<u16> {
    let mut rad = vec![0.0_f32; WIDTH * HEIGHT];
    for y in 0..HEIGHT {
        let band = (y / 256).min(CALIB_LEVELS.len() - 1);
        let val = CALIB_LEVELS[band];
        let row = &mut rad[y * WIDTH..(y + 1) * WIDTH];
        for slot in row.iter_mut() {
            *slot = val;
        }
    }
    add_sensor_noise(&rad, iso, seed)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn generator_is_deterministic() {
        let a = generate_scene(Structure::Texture, 1.0, 1200.0, Iso::Iso64, 99);
        let b = generate_scene(Structure::Texture, 1.0, 1200.0, Iso::Iso64, 99);
        assert_eq!(a, b);
        assert_eq!(a.len(), WIDTH * HEIGHT);
    }
}
