//! Nikon Z8 / Z9 black-level -1 LSB notch fix.
//!
//! Ported from `GoldJohnKing/Save_Z8` (`src/SaveZ8.Core/BlackLevelFixer.cs`, MIT license),
//! algorithm by `y-g-jiang JO`.
//!
//! At certain ISOs on Nikon Z8 / Z9 sensors, ADC values at or below the nominal black level
//! (typically `1008`) can be shifted by `-1` (`stored = x - 1` for `x <= 1008`) independently
//! per 2x2 CFA quadrant, creating an artificial notch in the histogram just below `black_level`
//! (or `black_level - 1`). This module detects the notch per CFA quadrant using the `NOTCH_RATIO`
//! (`3`) criterion and increments affected pixels `<= threshold[q]` by `+1` in place.

use rayon::prelude::*;

/// Nominal 14-bit Nikon Z8 / Z9 black level.
pub const BLACK_LEVEL_DEFAULT: u16 = 1008;

/// Histogram notch ratio threshold (`c_upper * NOTCH_RATIO < c_lower`).
pub const NOTCH_RATIO: u64 = 3;

/// Summary of the per-CFA-quadrant black-level notch check and fix.
#[derive(Debug, Clone, Default, PartialEq)]
pub struct BlackLevelFixResult {
    pub applied: bool,
    pub pixels_fixed: u64,
    pub thresholds: [u16; 4],
    pub counts_b0: [u64; 4],
    pub counts_b1: [u64; 4],
    pub counts_b2: [u64; 4],
}

/// Returns `true` if `make` and `model` identify a Nikon Z 8 or Z 9 (case-insensitive).
pub fn is_nikon_z8_or_z9(make: &str, model: &str) -> bool {
    if !make.to_ascii_lowercase().contains("nikon") {
        return false;
    }
    let upper = model.trim().to_ascii_uppercase();
    let normalized = upper.strip_prefix("NIKON ").unwrap_or(&upper).trim();
    matches!(normalized, "Z 8" | "Z8" | "Z 9" | "Z9")
}

/// Computes the rounded green-channel black level from a 2x2 Bayer array, falling back to
/// [`BLACK_LEVEL_DEFAULT`] if unavailable or outside `[2, 4095]`.
pub fn green_black_level_or_default(
    black_bayer: Option<[f32; 4]>,
    g1: (usize, usize),
    g2: (usize, usize),
) -> u16 {
    let Some(b) = black_bayer else {
        return BLACK_LEVEL_DEFAULT;
    };
    let i1 = g1.1.saturating_mul(2).saturating_add(g1.0);
    let i2 = g2.1.saturating_mul(2).saturating_add(g2.0);
    let (Some(&v1), Some(&v2)) = (b.get(i1), b.get(i2)) else {
        return BLACK_LEVEL_DEFAULT;
    };
    let avg = (f64::from(v1) + f64::from(v2)) * 0.5;
    if avg.is_finite() {
        let rounded = avg.round();
        if (2.0..=4095.0).contains(&rounded) {
            return rounded as u16;
        }
    }
    BLACK_LEVEL_DEFAULT
}

/// Detects and fixes the Nikon Z8 / Z9 `-1` LSB black-level defect in place on a row-major
/// `width * height` Bayer `u16` buffer.
///
/// Quadrants are indexed by `q = ((row & 1) << 1) | (col & 1)`.
/// Only quadrants whose notch criterion triggers (`threshold[q] > 0`) are modified.
pub fn fix_black_level_in_place(
    pixels: &mut [u16],
    width: usize,
    height: usize,
    black_level: u16,
) -> BlackLevelFixResult {
    let Some(total) = width.checked_mul(height) else {
        return BlackLevelFixResult::default();
    };
    if width == 0 || height == 0 || pixels.len() < total || black_level < 2 {
        return BlackLevelFixResult::default();
    }

    let b0 = black_level - 2;
    let b1 = black_level - 1;
    let b2 = black_level;

    let active = &mut pixels[..total];

    // Pass 1: count b0, b1, b2 occurrences per CFA quadrant over all rows.
    let (counts_b0, counts_b1, counts_b2) = (&*active)
        .par_chunks(width)
        .enumerate()
        .fold(
            || ([0u64; 4], [0u64; 4], [0u64; 4]),
            |(mut c0, mut c1, mut c2), (row, row_slice)| {
                let row_bit = (row & 1) << 1;
                for (col, &v) in row_slice.iter().enumerate() {
                    let q = row_bit | (col & 1);
                    if v == b0 {
                        c0[q] += 1;
                    } else if v == b1 {
                        c1[q] += 1;
                    } else if v == b2 {
                        c2[q] += 1;
                    }
                }
                (c0, c1, c2)
            },
        )
        .reduce(
            || ([0u64; 4], [0u64; 4], [0u64; 4]),
            |(mut a0, mut a1, mut a2), (b0s, b1s, b2s)| {
                for q in 0..4 {
                    a0[q] += b0s[q];
                    a1[q] += b1s[q];
                    a2[q] += b2s[q];
                }
                (a0, a1, a2)
            },
        );

    // Decision per CFA quadrant.
    let mut thresholds = [0u16; 4];
    for q in 0..4 {
        let c0 = counts_b0[q];
        let c1 = counts_b1[q];
        let c2 = counts_b2[q];
        thresholds[q] = if c2.saturating_mul(NOTCH_RATIO) < c1 {
            b1
        } else if c2 > c1 && c1.saturating_mul(NOTCH_RATIO) < c0 {
            b0
        } else {
            0
        };
    }

    let any_threshold = thresholds.iter().any(|&t| t > 0);
    if !any_threshold {
        return BlackLevelFixResult {
            applied: false,
            pixels_fixed: 0,
            thresholds,
            counts_b0,
            counts_b1,
            counts_b2,
        };
    }

    // Pass 2: increment pixels <= threshold[q] in affected quadrants.
    let pixels_fixed: u64 = active
        .par_chunks_mut(width)
        .enumerate()
        .map(|(row, row_slice)| {
            let row_bit = (row & 1) << 1;
            let t0 = thresholds[row_bit];
            let t1 = thresholds[row_bit | 1];
            if t0 == 0 && t1 == 0 {
                return 0u64;
            }
            let mut fixed = 0u64;
            for (col, v) in row_slice.iter_mut().enumerate() {
                let t = if (col & 1) == 0 { t0 } else { t1 };
                if t > 0 && *v <= t {
                    *v = v.saturating_add(1);
                    fixed += 1;
                }
            }
            fixed
        })
        .sum();

    BlackLevelFixResult {
        applied: true,
        pixels_fixed,
        thresholds,
        counts_b0,
        counts_b1,
        counts_b2,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn fix_black_level_seq(
        pixels: &mut [u16],
        width: usize,
        height: usize,
        black_level: u16,
    ) -> BlackLevelFixResult {
        let Some(total) = width.checked_mul(height) else {
            return BlackLevelFixResult::default();
        };
        if width == 0 || height == 0 || pixels.len() < total || black_level < 2 {
            return BlackLevelFixResult::default();
        }
        let b0 = black_level - 2;
        let b1 = black_level - 1;
        let b2 = black_level;

        let mut counts_b0 = [0u64; 4];
        let mut counts_b1 = [0u64; 4];
        let mut counts_b2 = [0u64; 4];
        for row in 0..height {
            for col in 0..width {
                let q = ((row & 1) << 1) | (col & 1);
                let v = pixels[row * width + col];
                if v == b0 {
                    counts_b0[q] += 1;
                } else if v == b1 {
                    counts_b1[q] += 1;
                } else if v == b2 {
                    counts_b2[q] += 1;
                }
            }
        }

        let mut thresholds = [0u16; 4];
        for q in 0..4 {
            let c0 = counts_b0[q];
            let c1 = counts_b1[q];
            let c2 = counts_b2[q];
            thresholds[q] = if c2 * NOTCH_RATIO < c1 {
                b1
            } else if c2 > c1 && c1 * NOTCH_RATIO < c0 {
                b0
            } else {
                0
            };
        }

        let any_threshold = thresholds.iter().any(|&t| t > 0);
        if !any_threshold {
            return BlackLevelFixResult {
                applied: false,
                pixels_fixed: 0,
                thresholds,
                counts_b0,
                counts_b1,
                counts_b2,
            };
        }

        let mut pixels_fixed = 0u64;
        for row in 0..height {
            for col in 0..width {
                let q = ((row & 1) << 1) | (col & 1);
                let t = thresholds[q];
                if t > 0 {
                    let p = &mut pixels[row * width + col];
                    if *p <= t {
                        *p += 1;
                        pixels_fixed += 1;
                    }
                }
            }
        }

        BlackLevelFixResult {
            applied: true,
            pixels_fixed,
            thresholds,
            counts_b0,
            counts_b1,
            counts_b2,
        }
    }

    #[test]
    fn healthy_frame_is_untouched() {
        let w = 64usize;
        let h = 64usize;
        // Cycle roughly symmetric values around 1008: equal counts of 1006, 1007, 1008, 1009, 1010
        let pattern = [1006u16, 1007, 1008, 1009, 1010, 1008, 1007, 1008];
        let mut buf = vec![0u16; w * h];
        for row in 0..h {
            for col in 0..w {
                let idx = (row / 2 * (w / 2) + col / 2) % pattern.len();
                buf[row * w + col] = pattern[idx];
            }
        }
        let orig = buf.clone();

        let res = fix_black_level_in_place(&mut buf, w, h, BLACK_LEVEL_DEFAULT);
        assert!(!res.applied);
        assert_eq!(res.pixels_fixed, 0);
        assert_eq!(res.thresholds, [0, 0, 0, 0]);
        assert_eq!(buf, orig);
    }

    #[test]
    fn defective_frame_fixes_quadrants_0_and_3_only() {
        let w = 64usize;
        let h = 64usize;
        // True values distributed near 1008
        let true_vals = [1005u16, 1006, 1007, 1008, 1008, 1009, 1010];
        let mut buf = vec![0u16; w * h];
        let mut expected = vec![0u16; w * h];
        let mut expected_fixed = 0u64;

        for row in 0..h {
            for col in 0..w {
                let q = ((row & 1) << 1) | (col & 1);
                let base_idx = (row / 2 * (w / 2) + col / 2) % true_vals.len();
                let tv = true_vals[base_idx];
                expected[row * w + col] = tv;
                if q == 0 || q == 3 {
                    // Simulate stored = x - 1 for x <= 1008 (plus keep a tiny number of 1008s = 0)
                    let stored = if tv <= 1008 { tv - 1 } else { tv };
                    buf[row * w + col] = stored;
                    if stored <= 1007 {
                        expected_fixed += 1;
                    }
                } else {
                    buf[row * w + col] = tv;
                }
            }
        }

        let res = fix_black_level_in_place(&mut buf, w, h, BLACK_LEVEL_DEFAULT);
        assert!(res.applied);
        assert_eq!(res.thresholds, [1007, 0, 0, 1007]);
        assert_eq!(res.pixels_fixed, expected_fixed);
        assert_eq!(buf, expected);
    }

    #[test]
    fn second_branch_triggers_b0_threshold() {
        let w = 32usize;
        let h = 32usize;
        let mut buf = vec![1010u16; w * h];
        // For quadrant 1 only: c2 = 40 (at 1008), c1 = 10 (at 1007), c0 = 50 (at 1006).
        // Condition 1: c2 * 3 < c1 => 120 < 10 (false)
        // Condition 2: c2 > c1 && c1 * 3 < c0 => 40 > 10 && 30 < 50 (true) => threshold = 1006.
        // Also place some pixels at 1005 in quadrant 1 to ensure <= 1006 are incremented.
        let mut q1_positions = Vec::new();
        for row in 0..h {
            for col in 0..w {
                if (((row & 1) << 1) | (col & 1)) == 1 {
                    q1_positions.push(row * w + col);
                }
            }
        }
        assert!(q1_positions.len() >= 110);
        for &pos in &q1_positions[0..40] {
            buf[pos] = 1008;
        }
        for &pos in &q1_positions[40..50] {
            buf[pos] = 1007;
        }
        for &pos in &q1_positions[50..100] {
            buf[pos] = 1006;
        }
        for &pos in &q1_positions[100..110] {
            buf[pos] = 1005;
        }

        let before = buf.clone();
        let res = fix_black_level_in_place(&mut buf, w, h, BLACK_LEVEL_DEFAULT);
        assert!(res.applied);
        assert_eq!(res.thresholds, [0, 1006, 0, 0]);
        assert_eq!(res.counts_b0[1], 50);
        assert_eq!(res.counts_b1[1], 10);
        assert_eq!(res.counts_b2[1], 40);
        // 50 pixels at 1006 + 10 pixels at 1005 = 60 fixed
        assert_eq!(res.pixels_fixed, 60);

        for row in 0..h {
            for col in 0..w {
                let idx = row * w + col;
                let q = ((row & 1) << 1) | (col & 1);
                if q == 1 && before[idx] <= 1006 {
                    assert_eq!(buf[idx], before[idx] + 1);
                } else {
                    assert_eq!(buf[idx], before[idx]);
                }
            }
        }
    }

    #[test]
    fn parallel_matches_sequential_on_odd_dimensions() {
        let w = 257usize;
        let h = 131usize;
        let mut seed = 0x1234_5678_9abc_def0_u64;
        let mut next_u64 = || {
            seed ^= seed << 13;
            seed ^= seed >> 7;
            seed ^= seed << 17;
            seed
        };

        let mut buf_par = Vec::with_capacity(w * h);
        for row in 0..h {
            for col in 0..w {
                let q = ((row & 1) << 1) | (col & 1);
                let r = (next_u64() % 100) as u16;
                let v = match q {
                    // Quadrant 0: heavy 1007 notch -> threshold 1007
                    0 => {
                        if r < 60 {
                            1007
                        } else if r < 65 {
                            1008
                        } else {
                            1005 + (r % 6)
                        }
                    }
                    // Quadrant 2: second branch -> threshold 1006
                    2 => {
                        if r < 45 {
                            1006
                        } else if r < 52 {
                            1007
                        } else if r < 70 {
                            1008
                        } else {
                            1009 + (r % 4)
                        }
                    }
                    // Quadrants 1 and 3: healthy
                    _ => 1006 + (r % 5),
                };
                buf_par.push(v);
            }
        }
        // Add extra trailing element to verify only width * height is touched
        buf_par.push(1000);
        let mut buf_seq = buf_par.clone();

        let res_par = fix_black_level_in_place(&mut buf_par, w, h, BLACK_LEVEL_DEFAULT);
        let res_seq = fix_black_level_seq(&mut buf_seq, w, h, BLACK_LEVEL_DEFAULT);

        assert_eq!(res_par, res_seq);
        assert_eq!(buf_par, buf_seq);
        assert_eq!(buf_par[w * h], 1000);
    }

    #[test]
    fn invalid_inputs_return_default_without_panic() {
        let mut buf = vec![1007u16; 16];
        let orig = buf.clone();

        assert_eq!(
            fix_black_level_in_place(&mut buf, 0, 4, BLACK_LEVEL_DEFAULT),
            BlackLevelFixResult::default()
        );
        assert_eq!(
            fix_black_level_in_place(&mut buf, 4, 0, BLACK_LEVEL_DEFAULT),
            BlackLevelFixResult::default()
        );
        assert_eq!(
            fix_black_level_in_place(&mut buf, 5, 4, BLACK_LEVEL_DEFAULT),
            BlackLevelFixResult::default()
        );
        assert_eq!(
            fix_black_level_in_place(&mut buf, 4, 4, 1),
            BlackLevelFixResult::default()
        );
        assert_eq!(
            fix_black_level_in_place(&mut buf, usize::MAX, 2, BLACK_LEVEL_DEFAULT),
            BlackLevelFixResult::default()
        );
        assert_eq!(buf, orig);
    }

    #[test]
    fn model_and_black_level_helpers() {
        assert!(is_nikon_z8_or_z9("Nikon", "Z 8"));
        assert!(is_nikon_z8_or_z9("NIKON CORPORATION", "NIKON Z 9"));
        assert!(is_nikon_z8_or_z9("Nikon", "nikon z 9"));
        assert!(is_nikon_z8_or_z9("Nikon", "Z8"));
        assert!(is_nikon_z8_or_z9("Nikon", "Z9"));
        assert!(!is_nikon_z8_or_z9("Nikon", "Z 80"));
        assert!(!is_nikon_z8_or_z9("Nikon", "Z 90"));
        assert!(!is_nikon_z8_or_z9("Canon", "Z 8"));
        assert!(!is_nikon_z8_or_z9("Nikon", "Z 6_2"));
        assert!(!is_nikon_z8_or_z9("Kodak", "EasyShare Z981"));

        assert_eq!(
            green_black_level_or_default(Some([1008.0, 1008.0, 1008.0, 1008.0]), (1, 0), (0, 1)),
            1008
        );
        assert_eq!(
            green_black_level_or_default(Some([500.0, 1008.4, 1007.8, 500.0]), (1, 0), (0, 1)),
            1008
        );
        assert_eq!(
            green_black_level_or_default(Some([0.0, 0.0, 0.0, 0.0]), (1, 0), (0, 1)),
            BLACK_LEVEL_DEFAULT
        );
        assert_eq!(
            green_black_level_or_default(Some([5000.0, 5000.0, 5000.0, 5000.0]), (1, 0), (0, 1)),
            BLACK_LEVEL_DEFAULT
        );
        assert_eq!(green_black_level_or_default(None, (1, 0), (0, 1)), BLACK_LEVEL_DEFAULT);
    }
}
