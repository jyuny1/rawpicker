//! Pure-Rust optical, diffraction, and magnification calculations.
//!
//! Equations and perceptual thresholds follow:
//! <https://ljyphotography.com/blog/z8-underwater-macro-best-aperture/>

use crate::meta::nikon::NikonExifSummary;
use crate::meta::quirks::Vendor;

/// Reference green wavelength (550 nm) in millimeters.
pub const LAMBDA_GREEN_MM: f64 = 0.00055;

/// Refractive index of seawater / freshwater near 20 C.
pub const WATER_REFRACTIVE_INDEX: f64 = 1.333;

/// Reference diffraction-balanced depth-of-field tiers in millimeters.
pub const REFERENCE_DOF_TIERS_MM: [f64; 3] = [0.4, 0.9, 1.4];

/// Minimum magnification (1:4) for applying the macro optimal-aperture DoF verdict.
pub const MACRO_VERDICT_MIN_MAGNIFICATION: f64 = 0.25;

#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum Medium {
    #[default]
    Underwater,
    Air,
}

impl Medium {
    #[inline]
    pub fn refractive_index(self) -> f64 {
        match self {
            Self::Underwater => WATER_REFRACTIVE_INDEX,
            Self::Air => 1.0,
        }
    }

    #[inline]
    pub fn label(self) -> &'static str {
        match self {
            Self::Underwater => "Underwater (n=1.333)",
            Self::Air => "Air",
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum EffectiveApertureSource {
    NikonExif,
    SonyFNumber2,
    EstimatedFromMagnification,
    NominalOnly,
}

impl EffectiveApertureSource {
    #[inline]
    pub fn short_tag(self) -> &'static str {
        match self {
            Self::NikonExif | Self::SonyFNumber2 => "cam",
            Self::EstimatedFromMagnification => "est",
            Self::NominalOnly => "nom",
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord)]
pub enum SharpnessBand {
    Clear,
    SlightSoftening,
    StartingToSoften,
    Soft,
    ObviouslySoft,
    Severe,
}

impl SharpnessBand {
    #[inline]
    pub fn label(self) -> &'static str {
        match self {
            Self::Clear => "Clear",
            Self::SlightSoftening => "Slight softening",
            Self::StartingToSoften => "Starting to soften",
            Self::Soft => "Soft",
            Self::ObviouslySoft => "Obviously soft",
            Self::Severe => "Severe",
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq)]
pub struct BodySharpnessThresholds {
    pub onset_n_eff: f64,
    pub slight_n_eff: f64,
    pub soft_n_eff: f64,
}

#[derive(Debug, Clone, Copy, PartialEq)]
pub struct DofTierRecommendation {
    pub dof_mm: f64,
    pub optimal_n_eff: f64,
    pub stop_delta_from_shot: f64,
}

#[derive(Debug, Clone, Copy)]
pub struct OpticsInput<'a> {
    pub vendor: Vendor,
    pub model: Option<&'a str>,
    pub f_number: Option<f64>,
    pub sony_f_number_2: Option<f32>,
    pub focal_length_mm: Option<f64>,
    pub focal_length_35mm: Option<f32>,
    pub sony_focus_position2: Option<u8>,
    pub focus_distance_m: Option<f32>,
    pub image_width_px: usize,
    pub medium: Medium,
}

#[derive(Debug, Clone, Copy, PartialEq)]
pub enum ApertureVerdict {
    Optimal {
        target_min: f64,
        target_max: f64,
    },
    ShallowDof {
        target_min: f64,
        target_max: f64,
        delta_stops: f64,
    },
    StoppedDown {
        target_min: f64,
        target_max: f64,
        delta_stops: f64,
    },
    DiffractionLimited {
        target_min: f64,
        target_max: f64,
        delta_stops: Option<f64>,
    },
    DiffractionOnly {
        band: SharpnessBand,
    },
}

impl ApertureVerdict {
    pub fn pill_label(&self) -> String {
        match *self {
            Self::Optimal { .. } => "Optimal".to_string(),
            Self::ShallowDof { delta_stops, .. } => {
                format!("Shallow DoF ({delta_stops:+.1} EV)")
            }
            Self::StoppedDown { delta_stops, .. } => {
                format!("Stopped down ({delta_stops:+.1} EV)")
            }
            Self::DiffractionLimited {
                delta_stops: Some(d),
                ..
            } => format!("Diffraction-limited ({d:+.1} EV)"),
            Self::DiffractionLimited {
                delta_stops: None, ..
            } => "Diffraction-limited (Severe)".to_string(),
            Self::DiffractionOnly { band } => match band {
                SharpnessBand::Clear => "Sharp".to_string(),
                SharpnessBand::SlightSoftening => "Slight diff.".to_string(),
                SharpnessBand::StartingToSoften | SharpnessBand::Soft => "Soft".to_string(),
                SharpnessBand::ObviouslySoft | SharpnessBand::Severe => {
                    "Diffraction-limited".to_string()
                }
            },
        }
    }

    #[inline]
    pub fn target_range(&self) -> Option<(f64, f64)> {
        match *self {
            Self::Optimal {
                target_min,
                target_max,
            }
            | Self::ShallowDof {
                target_min,
                target_max,
                ..
            }
            | Self::StoppedDown {
                target_min,
                target_max,
                ..
            }
            | Self::DiffractionLimited {
                target_min,
                target_max,
                ..
            } => Some((target_min, target_max)),
            Self::DiffractionOnly { .. } => None,
        }
    }
}

#[derive(Debug, Clone, PartialEq)]
pub struct OpticsReport {
    pub nominal_f_number: Option<f64>,
    pub effective_f_number: f64,
    pub effective_source: EffectiveApertureSource,
    pub magnification: Option<f64>,
    pub is_infinity: bool,
    pub focus_distance_m: Option<f32>,
    pub sensor_width_mm: f64,
    pub pixel_pitch_um: Option<f64>,
    pub airy_disk_um: f64,
    pub airy_disk_px: Option<f64>,
    pub sharpness_100pct: Option<SharpnessBand>,
    pub sharpness_4k: SharpnessBand,
    pub sharpness_phone: SharpnessBand,
    pub body_thresholds: Option<BodySharpnessThresholds>,
    pub shot_balanced_dof_mm: Option<f64>,
    pub dof_tiers: Vec<DofTierRecommendation>,
    pub verdict: ApertureVerdict,
}

fn is_apsc_model(model: Option<&str>) -> bool {
    let Some(raw) = model else {
        return false;
    };
    let upper = raw.trim().to_ascii_uppercase();
    if upper.is_empty() {
        return false;
    }
    const PATTERNS: &[&str] = &[
        "D300", "D500", "D7000", "D7100", "D7200", "D7500", "Z 50", "Z50", "Z 30", "Z30",
        "Z FC", "ZFC", "ILCE-6", "NEX", "ZV-E10", "FX30",
    ];
    if PATTERNS.iter().any(|p| upper.contains(p)) {
        return true;
    }
    // Older D70 / D70s are APS-C, whereas D700 / D750 / D780 are full-frame.
    upper.contains("D70") && !upper.contains("D700")
}

/// Infers sensor width in mm from `(focal_length_mm, focal_length_35mm)` crop ratio when
/// valid in `[0.9, 2.5]`, falling back to known APS-C (`23.5 mm`) vs full-frame (`35.9 mm`).
pub fn infer_sensor_width_mm(
    fl_mm: Option<f32>,
    fl35_mm: Option<f32>,
    model: Option<&str>,
) -> f64 {
    if let (Some(fl), Some(fl35)) = (fl_mm, fl35_mm) {
        if fl > 0.0 && fl35 > 0.0 && fl.is_finite() && fl35.is_finite() {
            let crop = f64::from(fl35) / f64::from(fl);
            if (0.9..=2.5).contains(&crop) {
                return 36.0 / crop;
            }
        }
    }
    if is_apsc_model(model) {
        23.5
    } else {
        35.9
    }
}

/// Computes sensor pixel pitch in micrometers (`um`).
pub fn pixel_pitch_um(sensor_w_mm: f64, image_w_px: usize) -> Option<f64> {
    if image_w_px == 0 || !sensor_w_mm.is_finite() || sensor_w_mm <= 0.0 {
        return None;
    }
    Some((sensor_w_mm * 1000.0) / image_w_px as f64)
}

/// Decodes Sony magnification `m` and infinity flag from `sony_focus_position2`.
///
/// Returns `(magnification, is_infinity)`. Values outside `(0.0, 1.2]` are discarded.
pub fn sony_magnification_from_focus_position2(fp: u8) -> (Option<f64>, bool) {
    if fp == 255 {
        return (None, true);
    }
    if (1..255).contains(&fp) {
        let m = 2.0_f64.powf(5.0 - f64::from(fp) / 16.0);
        if m.is_finite() && m > 0.0 && m <= 1.2 {
            return (Some(m), false);
        }
    }
    (None, false)
}

/// Resolves effective aperture `N_eff` and its source according to vendor precedence.
pub fn resolve_effective_aperture(
    vendor: Vendor,
    f_number: Option<f64>,
    sony_f_number_2: Option<f32>,
    magnification: Option<f64>,
) -> Option<(f64, EffectiveApertureSource)> {
    let valid_f = f_number.filter(|v| v.is_finite() && *v > 0.0);
    let valid_sony_f2 = sony_f_number_2
        .map(f64::from)
        .filter(|v| v.is_finite() && *v > 0.0);
    let valid_m = magnification.filter(|m| m.is_finite() && *m > 0.0 && *m <= 1.2);

    match vendor {
        Vendor::Nikon => valid_f.map(|f| (f, EffectiveApertureSource::NikonExif)),
        Vendor::Sony => {
            if let Some(f2) = valid_sony_f2 {
                Some((f2, EffectiveApertureSource::SonyFNumber2))
            } else if let (Some(f), Some(m)) = (valid_f, valid_m) {
                Some((f * (1.0 + m), EffectiveApertureSource::EstimatedFromMagnification))
            } else {
                valid_f.map(|f| (f, EffectiveApertureSource::NominalOnly))
            }
        }
        Vendor::Other => {
            if let (Some(f), Some(m)) = (valid_f, valid_m) {
                Some((f * (1.0 + m), EffectiveApertureSource::EstimatedFromMagnification))
            } else {
                valid_f.map(|f| (f, EffectiveApertureSource::NominalOnly))
            }
        }
    }
}

/// Airy disk diameter in micrometers (`um`) for green light (`0.55 um`).
#[inline]
pub fn airy_disk_um(n_eff: f64) -> f64 {
    2.44 * 0.55 * n_eff
}

/// 100%-view sharpness band from Airy disk diameter in pixels.
pub fn sharpness_band_100pct(airy_px: f64) -> SharpnessBand {
    if airy_px <= 3.1 {
        SharpnessBand::Clear
    } else if airy_px <= 3.7 {
        SharpnessBand::SlightSoftening
    } else if airy_px <= 4.5 {
        SharpnessBand::StartingToSoften
    } else if airy_px <= 5.8 {
        SharpnessBand::Soft
    } else if airy_px <= 8.0 {
        SharpnessBand::ObviouslySoft
    } else {
        SharpnessBand::Severe
    }
}

/// Per-body 100%-view `N_eff` diffraction thresholds from pixel pitch (`um`).
pub fn body_thresholds_100pct(pitch_um: f64) -> BodySharpnessThresholds {
    BodySharpnessThresholds {
        onset_n_eff: 2.45 * pitch_um / 1.342,
        slight_n_eff: 3.4 * pitch_um / 1.342,
        soft_n_eff: 4.9 * pitch_um / 1.342,
    }
}

/// 4K-output sharpness band scaled by sensor format only (not pixel pitch).
pub fn sharpness_band_4k(n_eff: f64, sensor_w_mm: f64) -> SharpnessBand {
    let equiv_ff = n_eff * (35.9 / sensor_w_mm.max(1e-6));
    if equiv_ff <= 14.0 {
        SharpnessBand::Clear
    } else if equiv_ff <= 18.0 {
        SharpnessBand::SlightSoftening
    } else if equiv_ff <= 25.0 {
        SharpnessBand::Soft
    } else {
        SharpnessBand::ObviouslySoft
    }
}

/// Phone/IG-output sharpness band scaled by sensor format only (not pixel pitch).
pub fn sharpness_band_phone(n_eff: f64, sensor_w_mm: f64) -> SharpnessBand {
    let equiv_ff = n_eff * (35.9 / sensor_w_mm.max(1e-6));
    if equiv_ff <= 22.0 {
        SharpnessBand::Clear
    } else if equiv_ff <= 32.0 {
        SharpnessBand::SlightSoftening
    } else {
        SharpnessBand::Soft
    }
}

/// Diffraction-balanced depth of field in millimeters at effective aperture `n_eff` and
/// magnification `m`.
#[inline]
pub fn balanced_dof_mm(n_eff: f64, m: f64, medium: Medium) -> f64 {
    if !n_eff.is_finite() || !m.is_finite() || n_eff <= 0.0 || m <= 0.0 {
        return 0.0;
    }
    let val = medium.refractive_index() * 4.88 * LAMBDA_GREEN_MM * n_eff * n_eff / (m * m);
    if val.is_finite() {
        val
    } else {
        0.0
    }
}

/// Diffraction-balanced optimal effective aperture `N_eff` for a target `dof_mm` and
/// magnification `m`.
#[inline]
pub fn optimal_n_eff_for_dof(dof_mm: f64, m: f64, medium: Medium) -> f64 {
    if !dof_mm.is_finite() || !m.is_finite() || dof_mm <= 0.0 || m <= 0.0 {
        return 0.0;
    }
    let val =
        (1.0 / (4.88 * LAMBDA_GREEN_MM * medium.refractive_index())).sqrt() * m * dof_mm.sqrt();
    if val.is_finite() {
        val
    } else {
        0.0
    }
}

/// Signed exposure-stop difference `2 * log2(shot_n_eff / target_n_eff)`.
#[inline]
pub fn stop_delta(shot_n_eff: f64, target_n_eff: f64) -> f64 {
    if !shot_n_eff.is_finite()
        || !target_n_eff.is_finite()
        || shot_n_eff <= 0.0
        || target_n_eff <= 0.0
    {
        return 0.0;
    }
    let val = 2.0 * (shot_n_eff / target_n_eff).log2();
    if val.is_finite() {
        val
    } else {
        0.0
    }
}

/// Computes the underwater/medium optimal-aperture verdict for a frame.
pub fn compute_aperture_verdict(
    effective_f_number: f64,
    magnification: Option<f64>,
    is_infinity: bool,
    medium: Medium,
    sharpness_100pct: Option<SharpnessBand>,
    sharpness_4k: SharpnessBand,
) -> ApertureVerdict {
    let Some(m) = magnification
        .filter(|&m| !is_infinity && m.is_finite() && m >= MACRO_VERDICT_MIN_MAGNIFICATION)
    else {
        return ApertureVerdict::DiffractionOnly {
            band: sharpness_100pct.unwrap_or(sharpness_4k),
        };
    };

    let target_min = optimal_n_eff_for_dof(0.4, m, medium);
    let target_max = optimal_n_eff_for_dof(1.4, m, medium);

    if sharpness_100pct == Some(SharpnessBand::Severe) {
        let delta_stops = if effective_f_number > target_max {
            Some(stop_delta(effective_f_number, target_max))
        } else {
            None
        };
        return ApertureVerdict::DiffractionLimited {
            target_min,
            target_max,
            delta_stops,
        };
    }

    if effective_f_number < target_min {
        ApertureVerdict::ShallowDof {
            target_min,
            target_max,
            delta_stops: stop_delta(effective_f_number, target_min),
        }
    } else if effective_f_number <= target_max {
        ApertureVerdict::Optimal {
            target_min,
            target_max,
        }
    } else {
        let delta_stops = stop_delta(effective_f_number, target_max);
        if delta_stops > 1.0 {
            ApertureVerdict::DiffractionLimited {
                target_min,
                target_max,
                delta_stops: Some(delta_stops),
            }
        } else {
            ApertureVerdict::StoppedDown {
                target_min,
                target_max,
                delta_stops,
            }
        }
    }
}

/// Computes the complete optical and diffraction readout for a frame.
pub fn analyze_optics(input: &OpticsInput<'_>) -> Option<OpticsReport> {
    let (magnification, is_infinity) = match input.vendor {
        Vendor::Sony => input
            .sony_focus_position2
            .map(sony_magnification_from_focus_position2)
            .unwrap_or((None, false)),
        _ => (None, false),
    };

    let (effective_f_number, effective_source) = resolve_effective_aperture(
        input.vendor,
        input.f_number,
        input.sony_f_number_2,
        magnification,
    )?;

    let sensor_width_mm = infer_sensor_width_mm(
        input.focal_length_mm.map(|v| v as f32),
        input.focal_length_35mm,
        input.model,
    );
    let pitch_um = pixel_pitch_um(sensor_width_mm, input.image_width_px);
    let airy_um = airy_disk_um(effective_f_number);
    let airy_px = pitch_um.map(|p| airy_um / p);
    let sharpness_100pct = airy_px.map(sharpness_band_100pct);
    let body_thresholds = pitch_um.map(body_thresholds_100pct);
    let sharpness_4k = sharpness_band_4k(effective_f_number, sensor_width_mm);
    let sharpness_phone = sharpness_band_phone(effective_f_number, sensor_width_mm);

    let (shot_balanced_dof_mm, dof_tiers) = if let Some(m) = magnification {
        let shot_dof = balanced_dof_mm(effective_f_number, m, input.medium);
        let tiers = REFERENCE_DOF_TIERS_MM
            .iter()
            .map(|&dof_mm| {
                let opt = optimal_n_eff_for_dof(dof_mm, m, input.medium);
                DofTierRecommendation {
                    dof_mm,
                    optimal_n_eff: opt,
                    stop_delta_from_shot: stop_delta(effective_f_number, opt),
                }
            })
            .collect();
        (Some(shot_dof), tiers)
    } else {
        (None, Vec::new())
    };

    let verdict = compute_aperture_verdict(
        effective_f_number,
        magnification,
        is_infinity,
        input.medium,
        sharpness_100pct,
        sharpness_4k,
    );

    Some(OpticsReport {
        nominal_f_number: input.f_number.filter(|v| v.is_finite() && *v > 0.0),
        effective_f_number,
        effective_source,
        magnification,
        is_infinity,
        focus_distance_m: if is_infinity {
            None
        } else {
            input.focus_distance_m
        },
        sensor_width_mm,
        pixel_pitch_um: pitch_um,
        airy_disk_um: airy_um,
        airy_disk_px: airy_px,
        sharpness_100pct,
        sharpness_4k,
        sharpness_phone,
        body_thresholds,
        shot_balanced_dof_mm,
        dof_tiers,
        verdict,
    })
}

/// Convenience wrapper building [`OpticsInput`] from [`NikonExifSummary`].
pub fn analyze_optics_from_exif(
    exif: &NikonExifSummary,
    image_width_px: usize,
    medium: Medium,
) -> Option<OpticsReport> {
    let input = OpticsInput {
        vendor: exif.vendor,
        model: exif.camera_model.as_deref(),
        f_number: exif.f_number,
        sony_f_number_2: exif.sony_f_number_2,
        focal_length_mm: exif.focal_length_mm,
        focal_length_35mm: exif.focal_length_35mm,
        sony_focus_position2: exif.sony_focus_position2,
        focus_distance_m: exif.focus_distance_m,
        image_width_px,
        medium,
    };
    analyze_optics(&input)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn z8_table_values_match_article() {
        let sensor_w = infer_sensor_width_mm(Some(105.0), Some(105.0), Some("NIKON Z 8"));
        assert!((sensor_w - 36.0).abs() < 0.2);

        let pitch = pixel_pitch_um(35.9, 8256).expect("pitch");
        assert!((pitch - 4.35).abs() < 0.01);

        let th = body_thresholds_100pct(pitch);
        assert!((th.onset_n_eff - 7.94).abs() < 0.1);
        assert!((th.slight_n_eff - 11.02).abs() < 0.1);
        assert!((th.soft_n_eff - 15.88).abs() < 0.15);

        let report_f8 = analyze_optics(&OpticsInput {
            vendor: Vendor::Nikon,
            model: Some("NIKON Z 8"),
            f_number: Some(8.0),
            sony_f_number_2: None,
            focal_length_mm: Some(105.0),
            focal_length_35mm: None,
            sony_focus_position2: None,
            focus_distance_m: None,
            image_width_px: 8256,
            medium: Medium::Underwater,
        })
        .expect("z8 report");
        assert_eq!(report_f8.effective_source, EffectiveApertureSource::NikonExif);
        assert_eq!(report_f8.sharpness_100pct, Some(SharpnessBand::Clear));
        assert_eq!(report_f8.sharpness_4k, SharpnessBand::Clear);
        assert_eq!(report_f8.sharpness_phone, SharpnessBand::Clear);

        let report_f16 = analyze_optics(&OpticsInput {
            vendor: Vendor::Nikon,
            model: Some("NIKON Z 8"),
            f_number: Some(16.0),
            sony_f_number_2: None,
            focal_length_mm: Some(105.0),
            focal_length_35mm: None,
            sony_focus_position2: None,
            focus_distance_m: None,
            image_width_px: 8256,
            medium: Medium::Underwater,
        })
        .expect("z8 f16");
        assert_eq!(report_f16.sharpness_100pct, Some(SharpnessBand::Soft));
        assert_eq!(report_f16.sharpness_4k, SharpnessBand::SlightSoftening);
        assert_eq!(report_f16.sharpness_phone, SharpnessBand::Clear);

        // At m=1.0 underwater, 0.43 mm DoF gives ~f/11 optimal aperture
        let n_opt = optimal_n_eff_for_dof(0.4329, 1.0, Medium::Underwater);
        assert!((n_opt - 11.0).abs() < 0.05);
    }

    #[test]
    fn sony_7rm5_fp109_and_7sm3_fp106() {
        let r_7rm5 = analyze_optics(&OpticsInput {
            vendor: Vendor::Sony,
            model: Some("ILCE-7RM5"),
            f_number: Some(4.0),
            sony_f_number_2: Some(5.16),
            focal_length_mm: Some(90.0),
            focal_length_35mm: Some(90.0),
            sony_focus_position2: Some(109),
            focus_distance_m: Some(0.41),
            image_width_px: 9504,
            medium: Medium::Underwater,
        })
        .expect("7rm5");

        assert_eq!(
            r_7rm5.effective_source,
            EffectiveApertureSource::SonyFNumber2
        );
        assert!((r_7rm5.effective_f_number - 5.16).abs() < 0.01);
        let m_7rm5 = r_7rm5.magnification.expect("m");
        assert!((m_7rm5 - 0.285).abs() < 0.002);
        let pitch_7rm5 = r_7rm5.pixel_pitch_um.expect("pitch");
        assert!((pitch_7rm5 - 3.79).abs() < 0.02);
        assert_eq!(r_7rm5.sharpness_100pct, Some(SharpnessBand::Clear));
        assert!(r_7rm5.shot_balanced_dof_mm.is_some());
        assert_eq!(r_7rm5.dof_tiers.len(), 3);

        let r_7sm3 = analyze_optics(&OpticsInput {
            vendor: Vendor::Sony,
            model: Some("ILCE-7SM3"),
            f_number: Some(3.2),
            sony_f_number_2: Some(4.33),
            focal_length_mm: Some(70.0),
            focal_length_35mm: Some(70.0),
            sony_focus_position2: Some(106),
            focus_distance_m: Some(0.28),
            image_width_px: 4240,
            medium: Medium::Underwater,
        })
        .expect("7sm3");
        let m_7sm3 = r_7sm3.magnification.expect("m");
        assert!((m_7sm3 - 0.324).abs() < 0.002);
        let pitch_7sm3 = r_7sm3.pixel_pitch_um.expect("pitch");
        assert!((pitch_7sm3 - 8.49).abs() < 0.02);
    }

    #[test]
    fn four_k_scaling_depends_only_on_format_not_pixel_pitch() {
        let r_7rm5 = analyze_optics(&OpticsInput {
            vendor: Vendor::Sony,
            model: Some("ILCE-7RM5"),
            f_number: Some(16.0),
            sony_f_number_2: Some(16.0),
            focal_length_mm: Some(50.0),
            focal_length_35mm: Some(50.0),
            sony_focus_position2: None,
            focus_distance_m: None,
            image_width_px: 9504,
            medium: Medium::Underwater,
        })
        .unwrap();

        let r_7sm3 = analyze_optics(&OpticsInput {
            vendor: Vendor::Sony,
            model: Some("ILCE-7SM3"),
            f_number: Some(16.0),
            sony_f_number_2: Some(16.0),
            focal_length_mm: Some(50.0),
            focal_length_35mm: Some(50.0),
            sony_focus_position2: None,
            focus_distance_m: None,
            image_width_px: 4240,
            medium: Medium::Underwater,
        })
        .unwrap();

        // 100% sharpness differs due to 3.79 um vs 8.49 um pixel pitch:
        assert_ne!(r_7rm5.sharpness_100pct, r_7sm3.sharpness_100pct);
        // 4K and Phone sharpness depend only on sensor format (both FF -> identical):
        assert_eq!(r_7rm5.sharpness_4k, r_7sm3.sharpness_4k);
        assert_eq!(r_7rm5.sharpness_phone, r_7sm3.sharpness_phone);
        assert_eq!(r_7rm5.sharpness_4k, SharpnessBand::SlightSoftening);
    }

    #[test]
    fn sony_fp255_infinity_guard_and_apsc_fallback() {
        let inf = analyze_optics(&OpticsInput {
            vendor: Vendor::Sony,
            model: Some("ILCE-7RM5"),
            f_number: Some(8.0),
            sony_f_number_2: Some(8.0),
            focal_length_mm: Some(50.0),
            focal_length_35mm: Some(50.0),
            sony_focus_position2: Some(255),
            focus_distance_m: Some(99.0),
            image_width_px: 9504,
            medium: Medium::Air,
        })
        .unwrap();
        assert!(inf.is_infinity);
        assert_eq!(inf.magnification, None);
        assert_eq!(inf.focus_distance_m, None);
        assert_eq!(inf.shot_balanced_dof_mm, None);
        assert!(inf.dof_tiers.is_empty());

        // EstimatedFromMagnification fallback when sony_f_number_2 is absent
        let est = analyze_optics(&OpticsInput {
            vendor: Vendor::Sony,
            model: Some("ILCE-6700"),
            f_number: Some(4.0),
            sony_f_number_2: None,
            focal_length_mm: None,
            focal_length_35mm: None,
            sony_focus_position2: Some(109),
            focus_distance_m: None,
            image_width_px: 6192,
            medium: Medium::Underwater,
        })
        .unwrap();
        assert_eq!(
            est.effective_source,
            EffectiveApertureSource::EstimatedFromMagnification
        );
        assert!((est.sensor_width_mm - 23.5).abs() < 0.01);
        assert!((est.effective_f_number - 4.0 * (1.0 + est.magnification.unwrap())).abs() < 1e-6);

        // Nikon D750 is FF while D7500 is APS-C
        assert!((infer_sensor_width_mm(None, None, Some("NIKON D750")) - 35.9).abs() < 0.01);
        assert!((infer_sensor_width_mm(None, None, Some("NIKON D7500")) - 23.5).abs() < 0.01);
    }

    #[test]
    fn optics_helpers_guard_non_positive_and_non_finite_inputs() {
        let bad_vals = [0.0, -1.0, f64::NAN, f64::INFINITY, f64::NEG_INFINITY];
        for &bad in &bad_vals {
            assert_eq!(balanced_dof_mm(bad, 1.0, Medium::Air), 0.0);
            assert_eq!(balanced_dof_mm(8.0, bad, Medium::Underwater), 0.0);
            assert_eq!(optimal_n_eff_for_dof(bad, 1.0, Medium::Air), 0.0);
            assert_eq!(optimal_n_eff_for_dof(1.0, bad, Medium::Underwater), 0.0);
            assert_eq!(stop_delta(bad, 8.0), 0.0);
            assert_eq!(stop_delta(8.0, bad), 0.0);
        }
    }

    #[test]
    fn verdict_dsc09047_optimal() {
        let report = analyze_optics(&OpticsInput {
            vendor: Vendor::Sony,
            model: Some("ILCE-7RM5"),
            f_number: Some(4.0),
            sony_f_number_2: Some(5.16),
            focal_length_mm: Some(90.0),
            focal_length_35mm: Some(90.0),
            sony_focus_position2: Some(109), // m ≈ 0.285
            focus_distance_m: Some(0.41),
            image_width_px: 9504,
            medium: Medium::Underwater,
        })
        .expect("DSC09047 report");
        assert!(matches!(report.verdict, ApertureVerdict::Optimal { .. }));
        assert_eq!(report.verdict.pill_label(), "Optimal");
    }

    #[test]
    fn verdict_shallow_dof_stopped_down_and_diffraction_limited() {
        // fp = 96 -> m = 2^(5 - 96/16) = 0.5
        let shallow = analyze_optics(&OpticsInput {
            vendor: Vendor::Sony,
            model: Some("ILCE-7RM5"),
            f_number: Some(2.8),
            sony_f_number_2: Some(3.5),
            focal_length_mm: Some(90.0),
            focal_length_35mm: Some(90.0),
            sony_focus_position2: Some(96),
            focus_distance_m: Some(0.28),
            image_width_px: 9504,
            medium: Medium::Underwater,
        })
        .unwrap();
        match shallow.verdict {
            ApertureVerdict::ShallowDof { delta_stops, .. } => {
                assert!(delta_stops < 0.0);
                assert!(shallow.verdict.pill_label().starts_with("Shallow DoF (-"));
            }
            other => panic!("expected ShallowDof, got {other:?}"),
        }

        let stopped = analyze_optics(&OpticsInput {
            vendor: Vendor::Sony,
            model: Some("ILCE-7RM5"),
            f_number: Some(8.0),
            sony_f_number_2: Some(12.0),
            focal_length_mm: Some(90.0),
            focal_length_35mm: Some(90.0),
            sony_focus_position2: Some(96),
            focus_distance_m: Some(0.28),
            image_width_px: 9504,
            medium: Medium::Underwater,
        })
        .unwrap();
        match stopped.verdict {
            ApertureVerdict::StoppedDown { delta_stops, .. } => {
                assert!(delta_stops > 0.0 && delta_stops <= 1.0);
                assert!(stopped.verdict.pill_label().starts_with("Stopped down (+"));
            }
            other => panic!("expected StoppedDown, got {other:?}"),
        }

        let diff_lim = analyze_optics(&OpticsInput {
            vendor: Vendor::Sony,
            model: Some("ILCE-7RM5"),
            f_number: Some(16.0),
            sony_f_number_2: Some(22.0),
            focal_length_mm: Some(90.0),
            focal_length_35mm: Some(90.0),
            sony_focus_position2: Some(96),
            focus_distance_m: Some(0.28),
            image_width_px: 9504,
            medium: Medium::Underwater,
        })
        .unwrap();
        match diff_lim.verdict {
            ApertureVerdict::DiffractionLimited {
                delta_stops: Some(d),
                ..
            } => {
                assert!(d > 1.0);
                assert!(diff_lim
                    .verdict
                    .pill_label()
                    .starts_with("Diffraction-limited (+"));
            }
            other => panic!("expected DiffractionLimited with Some(delta), got {other:?}"),
        }
    }

    #[test]
    fn verdict_high_mag_severe_never_emits_negative_ev() {
        // On A7RV (3.79 um pitch), N_eff=23.0 -> Airy = 8.14 px > 8.0 (Severe).
        // At m=1.2, target_max ≈ 23.74 >= 23.0 so delta_stops must be None (no negative EV).
        let pitch = pixel_pitch_um(35.9, 9504).unwrap();
        let airy_px = airy_disk_um(23.0) / pitch;
        assert!(airy_px > 8.0);
        let band = sharpness_band_100pct(airy_px);
        assert_eq!(band, SharpnessBand::Severe);

        let verdict_m12 = compute_aperture_verdict(
            23.0,
            Some(1.2),
            false,
            Medium::Underwater,
            Some(band),
            sharpness_band_4k(23.0, 35.9),
        );
        assert!(matches!(
            verdict_m12,
            ApertureVerdict::DiffractionLimited {
                delta_stops: None,
                ..
            }
        ));
        assert_eq!(verdict_m12.pill_label(), "Diffraction-limited (Severe)");

        // Also via analyze_optics at fp=76 (m ≈ 1.189, target_max ≈ 23.53 >= 23.0)
        let report = analyze_optics(&OpticsInput {
            vendor: Vendor::Sony,
            model: Some("ILCE-7RM5"),
            f_number: Some(11.0),
            sony_f_number_2: Some(23.0),
            focal_length_mm: Some(90.0),
            focal_length_35mm: Some(90.0),
            sony_focus_position2: Some(76),
            focus_distance_m: Some(0.24),
            image_width_px: 9504,
            medium: Medium::Underwater,
        })
        .unwrap();
        assert!(matches!(
            report.verdict,
            ApertureVerdict::DiffractionLimited {
                delta_stops: None,
                ..
            }
        ));
        assert_eq!(report.verdict.pill_label(), "Diffraction-limited (Severe)");
    }

    #[test]
    fn verdict_non_macro_infinity_and_nikon_fall_back_to_diffraction_only() {
        // Non-macro: fp=133 -> m = 2^(5 - 133/16) ≈ 0.1006 < 0.25
        let non_macro = analyze_optics(&OpticsInput {
            vendor: Vendor::Sony,
            model: Some("ILCE-7RM5"),
            f_number: Some(4.0),
            sony_f_number_2: Some(4.4),
            focal_length_mm: Some(90.0),
            focal_length_35mm: Some(90.0),
            sony_focus_position2: Some(133),
            focus_distance_m: Some(1.1),
            image_width_px: 9504,
            medium: Medium::Underwater,
        })
        .unwrap();
        assert!(non_macro.magnification.unwrap() < MACRO_VERDICT_MIN_MAGNIFICATION);
        assert_eq!(
            non_macro.verdict,
            ApertureVerdict::DiffractionOnly {
                band: SharpnessBand::Clear
            }
        );
        assert_eq!(non_macro.verdict.pill_label(), "Sharp");

        // Infinity: fp=255
        let inf = analyze_optics(&OpticsInput {
            vendor: Vendor::Sony,
            model: Some("ILCE-7RM5"),
            f_number: Some(16.0),
            sony_f_number_2: Some(16.0),
            focal_length_mm: Some(50.0),
            focal_length_35mm: Some(50.0),
            sony_focus_position2: Some(255),
            focus_distance_m: None,
            image_width_px: 9504,
            medium: Medium::Underwater,
        })
        .unwrap();
        assert_eq!(
            inf.verdict,
            ApertureVerdict::DiffractionOnly {
                band: SharpnessBand::Soft
            }
        );
        assert_eq!(inf.verdict.pill_label(), "Soft");

        // Nikon: m unavailable
        let nikon = analyze_optics(&OpticsInput {
            vendor: Vendor::Nikon,
            model: Some("NIKON Z 8"),
            f_number: Some(11.0),
            sony_f_number_2: None,
            focal_length_mm: Some(105.0),
            focal_length_35mm: Some(105.0),
            sony_focus_position2: None,
            focus_distance_m: None,
            image_width_px: 8256,
            medium: Medium::Underwater,
        })
        .unwrap();
        assert_eq!(
            nikon.verdict,
            ApertureVerdict::DiffractionOnly {
                band: SharpnessBand::SlightSoftening
            }
        );
        assert_eq!(nikon.verdict.pill_label(), "Slight diff.");
    }

    #[test]
    fn verdict_non_finite_magnification_falls_back_to_diffraction_only() {
        let inf_verdict = compute_aperture_verdict(
            11.0,
            Some(f64::INFINITY),
            false,
            Medium::Underwater,
            Some(SharpnessBand::SlightSoftening),
            SharpnessBand::Clear,
        );
        assert_eq!(
            inf_verdict,
            ApertureVerdict::DiffractionOnly {
                band: SharpnessBand::SlightSoftening
            }
        );

        let nan_verdict = compute_aperture_verdict(
            11.0,
            Some(f64::NAN),
            false,
            Medium::Underwater,
            None,
            SharpnessBand::Clear,
        );
        assert_eq!(
            nan_verdict,
            ApertureVerdict::DiffractionOnly {
                band: SharpnessBand::Clear
            }
        );
    }
}
