//! CIE 1960 UCS Robertson (1968) white-balance Kelvin / tint (`Duv`) conversion
//! and perceptual log-Kelvin slider mapping.

/// Minimum supported white-balance color temperature in Kelvin.
pub const WB_TEMP_MIN_K: f32 = 2000.0;
/// Maximum supported white-balance color temperature in Kelvin.
pub const WB_TEMP_MAX_K: f32 = 50000.0;

/// Standard Robertson (1968) 31-entry isotemperature table:
/// `(mired, u, v, slope_t)` in CIE 1960 UCS `(u, v)` space, matching Adobe DNG SDK `dng_temperature`.
const ROBERTSON_TABLE: [(f64, f64, f64, f64); 31] = [
    (0.0, 0.18006, 0.26352, -0.24341),
    (10.0, 0.18066, 0.26589, -0.25479),
    (20.0, 0.18133, 0.26846, -0.26876),
    (30.0, 0.18208, 0.27119, -0.28539),
    (40.0, 0.18293, 0.27407, -0.30470),
    (50.0, 0.18388, 0.27709, -0.32675),
    (60.0, 0.18494, 0.28021, -0.35156),
    (70.0, 0.18611, 0.28342, -0.37915),
    (80.0, 0.18740, 0.28668, -0.40955),
    (90.0, 0.18880, 0.28997, -0.44278),
    (100.0, 0.19032, 0.29326, -0.47888),
    (125.0, 0.19462, 0.30141, -0.58204),
    (150.0, 0.19962, 0.30921, -0.70471),
    (175.0, 0.20525, 0.31647, -0.84901),
    (200.0, 0.21142, 0.32312, -1.0182),
    (225.0, 0.21807, 0.32909, -1.2168),
    (250.0, 0.22511, 0.33439, -1.4512),
    (275.0, 0.23247, 0.33904, -1.7298),
    (300.0, 0.24010, 0.34308, -2.0637),
    (325.0, 0.24792, 0.34655, -2.4681),
    (350.0, 0.25591, 0.34951, -2.9641),
    (375.0, 0.26400, 0.35200, -3.5814),
    (400.0, 0.27218, 0.35407, -4.3633),
    (425.0, 0.28039, 0.35577, -5.3762),
    (450.0, 0.28863, 0.35714, -6.7262),
    (475.0, 0.29685, 0.35823, -8.5955),
    (500.0, 0.30505, 0.35907, -11.324),
    (525.0, 0.31320, 0.35968, -15.628),
    (550.0, 0.32129, 0.36011, -23.325),
    (575.0, 0.32931, 0.36038, -40.770),
    (600.0, 0.33724, 0.36051, -116.45),
];

/// Unit normal to the isotemperature line of slope `t` pointing in the direction of
/// increasing mired (tangent to the Planckian locus).
#[inline]
fn isotemp_unit_normal(t: f64) -> (f64, f64) {
    let inv_h = 1.0 / (1.0 + t * t).sqrt();
    (-t * inv_h, inv_h)
}

/// Interpolated unit vector along the isotemperature line pointing in the `+duv`
/// direction (above the Planckian locus / greenish).
#[inline]
fn interpolated_iso_dir(t0: f64, t1: f64, f: f64) -> (f64, f64) {
    let (n0x, n0y) = isotemp_unit_normal(t0);
    let (n1x, n1y) = isotemp_unit_normal(t1);
    let nx = (1.0 - f) * n0x + f * n1x;
    let ny = (1.0 - f) * n0y + f * n1y;
    let inv_len = 1.0 / (nx * nx + ny * ny).sqrt();
    // Perpendicular to (nx, ny) pointing toward (-u, +v) = above the Planckian locus.
    (-ny * inv_len, nx * inv_len)
}

/// Converts CIE 1931 `(x, y)` chromaticity to `(kelvin, duv)` using Robertson (1968)
/// isotemperature lines in CIE 1960 UCS `(u, v)` space.
///
/// Positive `duv` lies above the Planckian locus (greenish); negative `duv` lies below
/// (magenta). Returns `None` for non-finite or degenerate chromaticities.
pub fn xy_to_cct_duv(x: f64, y: f64) -> Option<(f64, f64)> {
    if !x.is_finite() || !y.is_finite() || y <= 1e-9 {
        return None;
    }
    let denom = -2.0 * x + 12.0 * y + 3.0;
    if !denom.is_finite() || denom.abs() <= 1e-12 {
        return None;
    }
    let u = 4.0 * x / denom;
    let v = 6.0 * y / denom;

    let dist_to_line = |entry: (f64, f64, f64, f64)| -> f64 {
        let (_, ui, vi, ti) = entry;
        ((v - vi) - ti * (u - ui)) / (1.0 + ti * ti).sqrt()
    };

    let mut prev_d = dist_to_line(ROBERTSON_TABLE[0]);
    if !prev_d.is_finite() {
        return None;
    }
    if prev_d <= 0.0 {
        // Cooler than r = 0 (infinite Kelvin): clamp to minimal positive mired.
        let (_, u0, v0, t0) = ROBERTSON_TABLE[0];
        let (iso_u, iso_v) = interpolated_iso_dir(t0, t0, 0.0);
        let duv = (u - u0) * iso_u + (v - v0) * iso_v;
        return Some((1_000_000.0, duv));
    }

    for i in 1..ROBERTSON_TABLE.len() {
        let curr_d = dist_to_line(ROBERTSON_TABLE[i]);
        if !curr_d.is_finite() {
            return None;
        }
        if curr_d <= 0.0 {
            let prev = ROBERTSON_TABLE[i - 1];
            let curr = ROBERTSON_TABLE[i];
            let span = prev_d - curr_d;
            let f = if span > 1e-15 {
                (prev_d / span).clamp(0.0, 1.0)
            } else {
                0.0
            };
            let r = prev.0 + f * (curr.0 - prev.0);
            let u0 = prev.1 + f * (curr.1 - prev.1);
            let v0 = prev.2 + f * (curr.2 - prev.2);
            let (iso_u, iso_v) = interpolated_iso_dir(prev.3, curr.3, f);
            let duv = (u - u0) * iso_u + (v - v0) * iso_v;
            let kelvin = 1_000_000.0 / r.max(1.0);
            if kelvin.is_finite() && duv.is_finite() {
                return Some((kelvin, duv));
            }
            return None;
        }
        prev_d = curr_d;
    }

    // Warmer than r = 600 (~1666.7 K): clamp to the warmest table entry.
    let last = ROBERTSON_TABLE[ROBERTSON_TABLE.len() - 1];
    let (iso_u, iso_v) = interpolated_iso_dir(last.3, last.3, 0.0);
    let duv = (u - last.1) * iso_u + (v - last.2) * iso_v;
    let kelvin = 1_000_000.0 / last.0;
    if kelvin.is_finite() && duv.is_finite() {
        Some((kelvin, duv))
    } else {
        None
    }
}

/// Converts `(kelvin, duv)` back to CIE 1931 `(x, y)` chromaticity using the exact
/// Robertson (1968) table inverse in mired space (`r = 1e6 / kelvin`).
///
/// Matches the exact sign convention of [`xy_to_cct_duv`] so the two functions are
/// mutual inverses across `2000 K ..= 50000 K`.
pub fn cct_duv_to_xy(kelvin: f64, duv: f64) -> Option<(f64, f64)> {
    if !kelvin.is_finite() || kelvin <= 0.0 || !duv.is_finite() {
        return None;
    }
    let last_r = ROBERTSON_TABLE[ROBERTSON_TABLE.len() - 1].0;
    let r = (1_000_000.0 / kelvin).clamp(0.0, last_r);

    let mut idx = ROBERTSON_TABLE.len() - 1;
    for i in 1..ROBERTSON_TABLE.len() {
        if ROBERTSON_TABLE[i].0 >= r {
            idx = i;
            break;
        }
    }
    let prev = ROBERTSON_TABLE[idx - 1];
    let curr = ROBERTSON_TABLE[idx];
    let f = ((r - prev.0) / (curr.0 - prev.0)).clamp(0.0, 1.0);

    let u0 = prev.1 + f * (curr.1 - prev.1);
    let v0 = prev.2 + f * (curr.2 - prev.2);
    let (iso_u, iso_v) = interpolated_iso_dir(prev.3, curr.3, f);
    let u = u0 + duv * iso_u;
    let v = v0 + duv * iso_v;

    let d = 2.0 * u - 8.0 * v + 4.0;
    if !d.is_finite() || d.abs() <= 1e-12 {
        return None;
    }
    let x = 3.0 * u / d;
    let y = 2.0 * v / d;
    if x.is_finite() && y.is_finite() && y > 1e-6 {
        Some((x, y))
    } else {
        None
    }
}

fn to_f64_mat3(m: [[f32; 3]; 3]) -> Option<[[f64; 3]; 3]> {
    let mut out = [[0.0f64; 3]; 3];
    for r in 0..3 {
        for c in 0..3 {
            let v = f64::from(m[r][c]);
            if !v.is_finite() {
                return None;
            }
            out[r][c] = v;
        }
    }
    Some(out)
}

fn invert_mat3_f64(m: [[f64; 3]; 3]) -> Option<[[f64; 3]; 3]> {
    let c00 = m[1][1] * m[2][2] - m[1][2] * m[2][1];
    let c01 = m[1][2] * m[2][0] - m[1][0] * m[2][2];
    let c02 = m[1][0] * m[2][1] - m[1][1] * m[2][0];
    let det = m[0][0] * c00 + m[0][1] * c01 + m[0][2] * c02;
    if !det.is_finite() || det.abs() <= 1e-12 {
        return None;
    }
    let inv_det = 1.0 / det;
    let inv = [
        [
            c00 * inv_det,
            (m[0][2] * m[2][1] - m[0][1] * m[2][2]) * inv_det,
            (m[0][1] * m[1][2] - m[0][2] * m[1][1]) * inv_det,
        ],
        [
            c01 * inv_det,
            (m[0][0] * m[2][2] - m[0][2] * m[2][0]) * inv_det,
            (m[0][2] * m[1][0] - m[0][0] * m[1][2]) * inv_det,
        ],
        [
            c02 * inv_det,
            (m[0][1] * m[2][0] - m[0][0] * m[2][1]) * inv_det,
            (m[0][0] * m[1][1] - m[0][1] * m[1][0]) * inv_det,
        ],
    ];
    if inv.iter().flatten().all(|v| v.is_finite()) {
        Some(inv)
    } else {
        None
    }
}

#[inline]
fn mat3_mul_vec_f64(m: [[f64; 3]; 3], v: [f64; 3]) -> [f64; 3] {
    [
        m[0][0] * v[0] + m[0][1] * v[1] + m[0][2] * v[2],
        m[1][0] * v[0] + m[1][1] * v[1] + m[1][2] * v[2],
        m[2][0] * v[0] + m[2][1] * v[1] + m[2][2] * v[2],
    ]
}

fn as_shot_xy(as_shot_wb: [f32; 4], xyz_to_cam: [[f32; 3]; 3]) -> Option<(f64, f64, [[f64; 3]; 3])> {
    if !as_shot_wb[0..3].iter().all(|v| v.is_finite() && *v > 1e-6) {
        return None;
    }
    let wb_r = f64::from(as_shot_wb[0]);
    let wb_g = f64::from(as_shot_wb[1]);
    let wb_b = f64::from(as_shot_wb[2]);
    let cam_n = [wb_g / wb_r, 1.0, wb_g / wb_b];

    let m = to_f64_mat3(xyz_to_cam)?;
    let inv = invert_mat3_f64(m)?;
    let xyz = mat3_mul_vec_f64(inv, cam_n);
    let sum = xyz[0] + xyz[1] + xyz[2];
    if !sum.is_finite() || sum <= 1e-9 {
        return None;
    }
    let x = xyz[0] / sum;
    let y = xyz[1] / sum;
    if !x.is_finite() || !y.is_finite() || y <= 1e-9 {
        return None;
    }
    Some((x, y, m))
}

/// Estimates the camera's As-Shot correlated color temperature (Kelvin) from its
/// white-balance multipliers and `xyz_to_cam` matrix.
///
/// Returns `None` if `as_shot_wb` is invalid or `xyz_to_cam` is singular/non-finite.
pub fn as_shot_kelvin(as_shot_wb: [f32; 4], xyz_to_cam: [[f32; 3]; 3]) -> Option<f32> {
    let (x, y, _) = as_shot_xy(as_shot_wb, xyz_to_cam)?;
    let (k, _) = xy_to_cct_duv(x, y)?;
    if !k.is_finite() {
        return None;
    }
    Some((k as f32).clamp(WB_TEMP_MIN_K, WB_TEMP_MAX_K))
}

/// Computes camera white-balance multipliers `[wb_r, 1.0, wb_b, 1.0]` for `target_kelvin`
/// while preserving the photo's As-Shot tint (`Duv`).
///
/// - When `target_kelvin` is `None` or non-finite, returns `as_shot_wb` unchanged
///   (bit-exact As-Shot identity).
/// - Higher `target_kelvin` represents a cooler/bluer scene illuminant, raising `wb_r`
///   and lowering `wb_b` so the developed image renders warmer (matching Lightroom/ACR).
pub fn wb_coeffs_for_kelvin(
    as_shot_wb: [f32; 4],
    xyz_to_cam: [[f32; 3]; 3],
    target_kelvin: Option<f32>,
) -> [f32; 4] {
    let Some(k) = target_kelvin.filter(|v| v.is_finite()) else {
        return as_shot_wb;
    };
    let target_k = f64::from(k.clamp(WB_TEMP_MIN_K, WB_TEMP_MAX_K));
    let Some((x0, y0, m)) = as_shot_xy(as_shot_wb, xyz_to_cam) else {
        return as_shot_wb;
    };
    let Some((_, duv0)) = xy_to_cct_duv(x0, y0) else {
        return as_shot_wb;
    };
    let duv_safe = duv0.clamp(-0.08, 0.08);

    let eval_cam = |duv: f64| -> Option<[f64; 3]> {
        let (x1, y1) = cct_duv_to_xy(target_k, duv)?;
        let z1 = 1.0 - x1 - y1;
        if x1 <= 1e-4 || y1 <= 1e-4 || z1 <= 1e-4 {
            return None;
        }
        let xyz1 = [x1 / y1, 1.0, z1 / y1];
        let cam_n1 = mat3_mul_vec_f64(m, xyz1);
        if cam_n1.iter().any(|v| !v.is_finite() || *v <= 1e-6) {
            return None;
        }
        Some(cam_n1)
    };

    let cam_n1 = if let Some(c) = eval_cam(duv_safe) {
        c
    } else if let Some(c_zero) = eval_cam(0.0) {
        // Extreme tints (e.g. underwater green) can cross z = 0 near 2000 K; smoothly
        // attenuate duv toward the Planckian locus to stay strictly inside positive gamut.
        let mut lo = 0.0f64;
        let mut hi = 1.0f64;
        let mut best = c_zero;
        for _ in 0..16 {
            let mid = 0.5 * (lo + hi);
            if let Some(c_mid) = eval_cam(duv_safe * mid) {
                lo = mid;
                best = c_mid;
            } else {
                hi = mid;
            }
        }
        best
    } else {
        return as_shot_wb;
    };

    let wb_r = (cam_n1[1] / cam_n1[0]).clamp(0.05, 20.0) as f32;
    let wb_b = (cam_n1[1] / cam_n1[2]).clamp(0.05, 20.0) as f32;
    [wb_r, 1.0, wb_b, 1.0]
}

/// Maps color temperature in Kelvin (`WB_TEMP_MIN_K..=WB_TEMP_MAX_K`) to a perceptual
/// log-Kelvin normalized slider position in `0.0..=1.0`.
pub fn kelvin_to_slider_t(kelvin: f32) -> f32 {
    if !kelvin.is_finite() {
        return 0.0;
    }
    let k = kelvin.clamp(WB_TEMP_MIN_K, WB_TEMP_MAX_K);
    if k <= WB_TEMP_MIN_K {
        return 0.0;
    }
    if k >= WB_TEMP_MAX_K {
        return 1.0;
    }
    let ln_min = WB_TEMP_MIN_K.ln();
    let ln_max = WB_TEMP_MAX_K.ln();
    ((k.ln() - ln_min) / (ln_max - ln_min)).clamp(0.0, 1.0)
}

/// Maps a normalized slider position `t` in `0.0..=1.0` back to Kelvin using the
/// inverse perceptual log-Kelvin scale over `WB_TEMP_MIN_K..=WB_TEMP_MAX_K`.
pub fn slider_t_to_kelvin(t: f32) -> f32 {
    if !t.is_finite() || t <= 0.0 {
        return WB_TEMP_MIN_K;
    }
    if t >= 1.0 {
        return WB_TEMP_MAX_K;
    }
    let ln_min = WB_TEMP_MIN_K.ln();
    let ln_max = WB_TEMP_MAX_K.ln();
    (ln_min + t * (ln_max - ln_min))
        .exp()
        .clamp(WB_TEMP_MIN_K, WB_TEMP_MAX_K)
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Realistic Nikon Z 8 D65 XYZ-to-camera matrix.
    const NIKON_Z8_XYZ_TO_CAM: [[f32; 3]; 3] = [
        [0.8691, -0.2738, -0.0725],
        [-0.4535, 1.2421, 0.2367],
        [-0.0882, 0.1725, 0.6540],
    ];

    #[test]
    fn standard_illuminants_d65_d50_a() {
        let (k65, duv65) = xy_to_cct_duv(0.31271, 0.32902).expect("D65");
        assert!((k65 - 6504.0).abs() <= 30.0, "D65 got {k65}K");
        assert!((duv65 - 0.0032).abs() <= 0.001, "D65 duv got {duv65}");

        let (k50, duv50) = xy_to_cct_duv(0.34567, 0.35850).expect("D50");
        assert!((k50 - 5003.0).abs() <= 30.0, "D50 got {k50}K");
        assert!((duv50 - 0.0032).abs() <= 0.001, "D50 duv got {duv50}");

        let (ka, duva) = xy_to_cct_duv(0.44757, 0.40745).expect("Illuminant A");
        assert!((ka - 2856.0).abs() <= 30.0, "IllA got {ka}K");
        assert!(duva.abs() <= 0.001, "IllA duv got {duva}");
    }

    #[test]
    fn xy_cct_duv_round_trip_across_range() {
        let temps = [
            2000.0, 2400.0, 2856.0, 3500.0, 4200.0, 5000.0, 5500.0, 6500.0, 8000.0, 12000.0,
            20000.0, 35000.0, 50000.0,
        ];
        for &duv in &[0.0_f64, 0.015, -0.015] {
            for &k in &temps {
                let (x, y) = cct_duv_to_xy(k, duv)
                    .unwrap_or_else(|| panic!("cct_duv_to_xy failed for ({k}K, duv={duv})"));
                let (k2, duv2) = xy_to_cct_duv(x, y)
                    .unwrap_or_else(|| panic!("xy_to_cct_duv failed for ({x}, {y})"));
                let rel_err = (k2 - k).abs() / k;
                assert!(
                    rel_err < 1e-3,
                    "round-trip K mismatch for ({k}K, duv={duv}): got {k2}K (rel_err={rel_err})"
                );
                assert!(
                    (duv2 - duv).abs() < 1e-4,
                    "round-trip duv mismatch for ({k}K, duv={duv}): got {duv2}"
                );
            }
        }
    }

    #[test]
    fn as_shot_wb_round_trip_with_camera_matrix() {
        let as_shot_wb = [2.15f32, 1.0, 1.42, 1.0];
        let k = as_shot_kelvin(as_shot_wb, NIKON_Z8_XYZ_TO_CAM).expect("as_shot_kelvin");
        assert!(k >= WB_TEMP_MIN_K && k <= WB_TEMP_MAX_K, "k={k}");
        let recovered = wb_coeffs_for_kelvin(as_shot_wb, NIKON_Z8_XYZ_TO_CAM, Some(k));
        assert!(
            (recovered[0] - as_shot_wb[0]).abs() < 1e-3,
            "wb_r mismatch: got {} vs {}",
            recovered[0],
            as_shot_wb[0]
        );
        assert_eq!(recovered[1], 1.0);
        assert!(
            (recovered[2] - as_shot_wb[2]).abs() < 1e-3,
            "wb_b mismatch: got {} vs {}",
            recovered[2],
            as_shot_wb[2]
        );
    }

    #[test]
    fn target_none_returns_bit_exact_as_shot_wb() {
        let as_shot_wb = [2.1234567f32, 1.0001234, 1.5432109, 0.9987654];
        let out = wb_coeffs_for_kelvin(as_shot_wb, NIKON_Z8_XYZ_TO_CAM, None);
        for i in 0..4 {
            assert_eq!(out[i].to_bits(), as_shot_wb[i].to_bits());
        }
        let out_nan = wb_coeffs_for_kelvin(as_shot_wb, NIKON_Z8_XYZ_TO_CAM, Some(f32::NAN));
        for i in 0..4 {
            assert_eq!(out_nan[i].to_bits(), as_shot_wb[i].to_bits());
        }
    }

    #[test]
    fn monotonic_warm_cool_shift() {
        let as_shot_wb = [2.25f32, 1.0, 1.35, 1.0];
        let temps = [
            2000.0f32, 2500.0, 3200.0, 4000.0, 5000.0, 6500.0, 8500.0, 12000.0, 20000.0, 35000.0,
            50000.0,
        ];
        let mut prev = wb_coeffs_for_kelvin(as_shot_wb, NIKON_Z8_XYZ_TO_CAM, Some(temps[0]));
        for &k in &temps[1..] {
            let curr = wb_coeffs_for_kelvin(as_shot_wb, NIKON_Z8_XYZ_TO_CAM, Some(k));
            assert!(
                curr[0] > prev[0],
                "expected wb_r to strictly increase at {k}K: curr={} <= prev={}",
                curr[0],
                prev[0]
            );
            assert!(
                curr[2] < prev[2],
                "expected wb_b to strictly decrease at {k}K: curr={} >= prev={}",
                curr[2],
                prev[2]
            );
            prev = curr;
        }
    }

    #[test]
    fn extreme_underwater_tint_stays_finite_and_positive() {
        // Construct an underwater As-Shot WB with strong green tint (duv = +0.03 at 5500 K).
        let (x, y) = cct_duv_to_xy(5500.0, 0.03).expect("underwater xy");
        let xyz = [x / y, 1.0, (1.0 - x - y) / y];
        let m = to_f64_mat3(NIKON_Z8_XYZ_TO_CAM).unwrap();
        let cam = mat3_mul_vec_f64(m, xyz);
        let uw_wb = [
            (cam[1] / cam[0]) as f32,
            1.0,
            (cam[1] / cam[2]) as f32,
            1.0,
        ];

        for target_k in [2000.0f32, 3500.0, 5500.0, 15000.0, 50000.0] {
            let out = wb_coeffs_for_kelvin(uw_wb, NIKON_Z8_XYZ_TO_CAM, Some(target_k));
            assert!(
                out.iter().all(|v| v.is_finite() && *v > 0.0),
                "non-finite or non-positive WB at {target_k}K: {out:?}"
            );
        }

        let wb_2000 = wb_coeffs_for_kelvin(uw_wb, NIKON_Z8_XYZ_TO_CAM, Some(2000.0));
        let wb_50000 = wb_coeffs_for_kelvin(uw_wb, NIKON_Z8_XYZ_TO_CAM, Some(50000.0));
        assert!(wb_50000[0] > wb_2000[0]);
        assert!(wb_50000[2] < wb_2000[2]);
    }

    #[test]
    fn singular_matrix_and_nan_inputs_fall_back_safely() {
        let zero_mat = [[0.0f32; 3]; 3];
        let singular_mat = [[1.0, 2.0, 3.0], [2.0, 4.0, 6.0], [3.0, 6.0, 9.0]];
        let nan_mat = [
            [f32::NAN, 0.0, 0.0],
            [0.0, 1.0, 0.0],
            [0.0, 0.0, 1.0],
        ];
        let as_shot = [2.0f32, 1.0, 1.5, 1.0];

        assert_eq!(as_shot_kelvin(as_shot, zero_mat), None);
        assert_eq!(as_shot_kelvin(as_shot, singular_mat), None);
        assert_eq!(as_shot_kelvin(as_shot, nan_mat), None);
        assert_eq!(as_shot_kelvin([f32::NAN, 1.0, 1.5, 1.0], NIKON_Z8_XYZ_TO_CAM), None);
        assert_eq!(as_shot_kelvin([0.0, 1.0, 1.5, 1.0], NIKON_Z8_XYZ_TO_CAM), None);

        assert_eq!(wb_coeffs_for_kelvin(as_shot, zero_mat, Some(6500.0)), as_shot);
        assert_eq!(wb_coeffs_for_kelvin(as_shot, singular_mat, Some(6500.0)), as_shot);
        assert_eq!(wb_coeffs_for_kelvin(as_shot, nan_mat, Some(6500.0)), as_shot);
        assert_eq!(xy_to_cct_duv(f64::NAN, 0.3), None);
        assert_eq!(cct_duv_to_xy(f64::NAN, 0.0), None);
        assert_eq!(cct_duv_to_xy(-100.0, 0.0), None);
    }

    #[test]
    fn slider_log_kelvin_round_trip_and_endpoints() {
        assert_eq!(kelvin_to_slider_t(WB_TEMP_MIN_K), 0.0);
        assert_eq!(kelvin_to_slider_t(WB_TEMP_MAX_K), 1.0);
        assert_eq!(slider_t_to_kelvin(0.0), WB_TEMP_MIN_K);
        assert_eq!(slider_t_to_kelvin(1.0), WB_TEMP_MAX_K);

        // Clamping beyond endpoints
        assert_eq!(kelvin_to_slider_t(500.0), 0.0);
        assert_eq!(kelvin_to_slider_t(100000.0), 1.0);
        assert_eq!(slider_t_to_kelvin(-0.5), WB_TEMP_MIN_K);
        assert_eq!(slider_t_to_kelvin(1.5), WB_TEMP_MAX_K);

        // Midpoint of log-Kelvin over [2000, 50000] is sqrt(2000 * 50000) = 10000 K
        let mid_k = slider_t_to_kelvin(0.5);
        assert!((mid_k - 10000.0).abs() < 1e-2, "mid_k={mid_k}");

        for &k in &[2000.0f32, 2850.0, 4200.0, 5500.0, 6500.0, 10000.0, 25000.0, 50000.0] {
            let t = kelvin_to_slider_t(k);
            let k2 = slider_t_to_kelvin(t);
            assert!((k2 - k).abs() < 1e-2, "slider round-trip {k} -> {t} -> {k2}");
        }
    }
}
