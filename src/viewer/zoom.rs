//! Pure NX Studio zoom math: physical-pixel scaling, presets, input parsing, and pixel-grid snapping.

pub const MIN_ZOOM: f32 = 0.0625;
pub const MAX_ZOOM: f32 = 4.0;

pub const PRESETS: [f32; 8] = [0.0625, 0.125, 0.25, 0.5, 1.0, 2.0, 3.0, 4.0];

fn sanitize_ppp(ppp: f32) -> f32 {
    if ppp.is_finite() && ppp > 0.0 {
        ppp
    } else {
        1.0
    }
}

pub fn clamp(zoom_phys: f32) -> f32 {
    if !zoom_phys.is_finite() {
        return 1.0;
    }
    zoom_phys.clamp(MIN_ZOOM, MAX_ZOOM)
}

pub fn phys_to_points(zoom_phys: f32, ppp: f32) -> f32 {
    zoom_phys / sanitize_ppp(ppp)
}

pub fn points_to_phys(zoom_points: f32, ppp: f32) -> f32 {
    zoom_points * sanitize_ppp(ppp)
}

pub fn next_preset(cur_phys: f32, dir: i32) -> f32 {
    if dir == 0 || !cur_phys.is_finite() {
        return clamp(cur_phys);
    }
    const EPS: f32 = 1e-5;
    if dir > 0 {
        for &p in &PRESETS {
            if p > cur_phys + EPS {
                return p;
            }
        }
        PRESETS[PRESETS.len() - 1]
    } else {
        for &p in PRESETS.iter().rev() {
            if p < cur_phys - EPS {
                return p;
            }
        }
        PRESETS[0]
    }
}

pub fn parse_zoom_input(s: &str) -> Option<f32> {
    let trimmed = s.trim();
    if trimmed.is_empty() {
        return None;
    }
    let num_str = trimmed
        .strip_suffix('%')
        .map(str::trim)
        .unwrap_or(trimmed);
    if num_str.is_empty() {
        return None;
    }
    let pct: f32 = num_str.parse().ok()?;
    if !pct.is_finite() || pct <= 0.0 {
        return None;
    }
    Some(clamp(pct / 100.0))
}

pub fn label(zoom_phys: f32) -> String {
    if !zoom_phys.is_finite() {
        return "100%".to_string();
    }
    let pct = (zoom_phys * 100.0).round() as i32;
    format!("{pct}%")
}

pub fn fit_label(zoom_phys: f32) -> String {
    format!("Fit ({})", label(zoom_phys))
}

pub fn snap_rect_min(min_points: f32, ppp: f32) -> f32 {
    let p = sanitize_ppp(ppp);
    (min_points * p).round() / p
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn presets_and_labels_match_nx() {
        let expected_labels = ["6%", "13%", "25%", "50%", "100%", "200%", "300%", "400%"];
        for (p, exp) in PRESETS.iter().zip(expected_labels.iter()) {
            assert_eq!(label(*p), *exp);
        }
        assert_eq!(fit_label(0.125), "Fit (13%)");
    }

    #[test]
    fn clamp_bounds() {
        assert_eq!(clamp(0.01), MIN_ZOOM);
        assert_eq!(clamp(0.0625), 0.0625);
        assert_eq!(clamp(1.5), 1.5);
        assert_eq!(clamp(5.0), MAX_ZOOM);
        assert_eq!(clamp(f32::NAN), 1.0);
        assert_eq!(clamp(f32::INFINITY), 1.0);
    }

    #[test]
    fn phys_points_roundtrip_multiple_ppp() {
        for ppp in [1.0_f32, 1.25, 1.5] {
            for &z in &PRESETS {
                let pts = phys_to_points(z, ppp);
                assert!((pts * ppp - z).abs() < 1e-6);
                let back = points_to_phys(pts, ppp);
                assert!((back - z).abs() < 1e-6);
            }
            assert!((phys_to_points(1.0, ppp) - 1.0 / ppp).abs() < 1e-6);
        }
    }

    #[test]
    fn next_preset_stepping() {
        // Stepping up through all presets
        let mut z = 0.04; // Fit below 6.25%
        let mut seen = Vec::new();
        for _ in 0..8 {
            z = next_preset(z, 1);
            seen.push(z);
        }
        assert_eq!(seen, PRESETS);
        // At top end, stay at 400%
        assert_eq!(next_preset(4.0, 1), 4.0);

        // Stepping down from above
        assert_eq!(next_preset(4.0, -1), 3.0);
        assert_eq!(next_preset(0.35, -1), 0.25);
        assert_eq!(next_preset(0.35, 1), 0.5);
        assert_eq!(next_preset(0.0625, -1), 0.0625);
        assert_eq!(next_preset(0.04, -1), 0.0625);
        assert_eq!(next_preset(0.5, 0), 0.5);
    }

    #[test]
    fn parse_zoom_input_cases() {
        assert_eq!(parse_zoom_input("427"), Some(4.0));
        assert_eq!(parse_zoom_input("427%"), Some(4.0));
        assert_eq!(parse_zoom_input(" 50 % "), Some(0.5));
        assert_eq!(parse_zoom_input("6.25"), Some(0.0625));
        assert_eq!(parse_zoom_input("6.25%"), Some(0.0625));
        assert_eq!(parse_zoom_input("2"), Some(0.0625));
        assert_eq!(parse_zoom_input("100"), Some(1.0));
        assert_eq!(parse_zoom_input("250%"), Some(2.5));

        assert_eq!(parse_zoom_input(""), None);
        assert_eq!(parse_zoom_input("%"), None);
        assert_eq!(parse_zoom_input("0"), None);
        assert_eq!(parse_zoom_input("-50"), None);
        assert_eq!(parse_zoom_input("NaN"), None);
        assert_eq!(parse_zoom_input("inf"), None);
        assert_eq!(parse_zoom_input("abc"), None);
        assert_eq!(parse_zoom_input("50%%"), None);
        assert_eq!(parse_zoom_input("50px"), None);
    }

    #[test]
    fn snap_rect_min_aligns_to_physical_pixels() {
        for ppp in [1.0_f32, 1.25, 1.5] {
            for min_pts in [0.0_f32, 10.3, 123.7, -45.4, 333.333] {
                let snapped = snap_rect_min(min_pts, ppp);
                let phys = snapped * ppp;
                assert!(
                    (phys - phys.round()).abs() < 1e-4,
                    "ppp={ppp}, min_pts={min_pts}, snapped={snapped}, phys={phys}"
                );
            }
        }
    }
}
