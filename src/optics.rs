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
    EstimatedFromBellowsRatio,
    NominalOnly,
}

impl EffectiveApertureSource {
    #[inline]
    pub fn short_tag(self) -> &'static str {
        match self {
            Self::NikonExif | Self::SonyFNumber2 => "cam",
            Self::EstimatedFromMagnification | Self::EstimatedFromBellowsRatio => "est",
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

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum MagnificationSource {
    SonyFocusPosition2,
    EstimatedFromFocusDistance,
}

#[derive(Debug, Clone, Copy)]
pub struct OpticsInput<'a> {
    pub vendor: Vendor,
    pub model: Option<&'a str>,
    pub lens_model: Option<&'a str>,
    pub f_number: Option<f64>,
    pub sony_f_number_2: Option<f32>,
    pub focal_length_mm: Option<f64>,
    pub focal_length_35mm: Option<f32>,
    pub sony_focus_position2: Option<u8>,
    pub focus_distance_m: Option<f32>,
    pub image_width_px: usize,
    pub image_height_px: Option<usize>,
    pub focal_plane_diagonal_mm: Option<f32>,
    pub focal_plane_x_res_ppmm: Option<f64>,
    pub olympus_effective_aperture_ratio: Option<f64>,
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
    pub magnification_source: Option<MagnificationSource>,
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

fn is_canon_apsc_model(model: Option<&str>) -> bool {
    let Some(raw) = model else {
        return false;
    };
    let upper = raw.trim().to_ascii_uppercase();
    if upper.is_empty() {
        return false;
    }
    const PATTERNS: &[&str] = &[
        "EOS R7", "EOS R10", "EOS R50", "EOS R100", "EOS M", "EOS 90D", "EOS 80D", "EOS 70D",
        "EOS 77D", "EOS 7D", "REBEL", "KISS", "100D", "200D", "250D", "750D", "800D", "850D",
    ];
    PATTERNS.iter().any(|p| upper.contains(p))
}

fn is_canon_ff_model(model: Option<&str>) -> bool {
    let Some(raw) = model else {
        return false;
    };
    let upper = raw.trim().to_ascii_uppercase();
    const PATTERNS: &[&str] = &[
        "5D", "6D", "1D X", "1DX", "1DS", "EOS R1", "EOS R3", "EOS R5", "EOS R6", "EOS R8",
        "EOS RP", "EOS R",
    ];
    !is_canon_apsc_model(model) && PATTERNS.iter().any(|p| upper.contains(p))
}

fn is_m43_model(vendor: Vendor, model: Option<&str>) -> bool {
    if vendor == Vendor::Olympus {
        return true;
    }
    let Some(raw) = model else {
        return false;
    };
    let upper = raw.trim().to_ascii_uppercase();
    upper.contains("OM-1")
        || upper.contains("OM-5")
        || upper.contains("E-M1")
        || upper.contains("E-M5")
        || upper.contains("GH")
        || upper.contains("G9")
}

/// Infers sensor width in mm from `(focal_length_mm, focal_length_35mm)` crop ratio when
/// valid in `[0.9, 2.5]`, falling back to known APS-C (`23.5 mm`) vs full-frame (`35.9 mm`).
pub fn infer_sensor_width_mm(
    fl_mm: Option<f32>,
    fl35_mm: Option<f32>,
    model: Option<&str>,
) -> f64 {
    infer_sensor_width_mm_ex(
        Vendor::Other,
        fl_mm,
        fl35_mm,
        model,
        None,
        0,
        None,
        None,
    )
}

#[allow(clippy::too_many_arguments)]
pub fn infer_sensor_width_mm_ex(
    vendor: Vendor,
    fl_mm: Option<f32>,
    fl35_mm: Option<f32>,
    model: Option<&str>,
    focal_plane_diagonal_mm: Option<f32>,
    image_w_px: usize,
    image_h_px: Option<usize>,
    focal_plane_x_res_ppmm: Option<f64>,
) -> f64 {
    // 1. Exact FocalPlaneDiagonal + aspect ratio (e.g. Olympus OM-1 = 21.6 mm -> 17.28 mm width)
    if let (Some(diag), Some(h_px)) = (focal_plane_diagonal_mm, image_h_px) {
        if diag.is_finite() && diag > 4.0 && image_w_px > 0 && h_px > 0 {
            let w = image_w_px as f64;
            let h = h_px as f64;
            let sensor_w = f64::from(diag) * w / w.hypot(h);
            if sensor_w.is_finite() && (8.0..=60.0).contains(&sensor_w) {
                return sensor_w;
            }
        }
    }
    // 2. EXIF 35mm equivalent crop ratio
    if let (Some(fl), Some(fl35)) = (fl_mm, fl35_mm) {
        if fl > 0.0 && fl35 > 0.0 && fl.is_finite() && fl35.is_finite() {
            let crop = f64::from(fl35) / f64::from(fl);
            if (0.9..=2.5).contains(&crop) {
                return 36.0 / crop;
            }
        }
    }
    // 3. Known vendor / model sensor format table
    if is_m43_model(vendor, model) {
        return 17.3;
    }
    if vendor == Vendor::Canon || is_canon_apsc_model(model) || is_canon_ff_model(model) {
        if is_canon_apsc_model(model) {
            return 22.3;
        }
        if is_canon_ff_model(model) {
            return 36.0;
        }
    }
    if is_apsc_model(model) {
        return 23.5;
    }
    // 4. FocalPlaneXResolution fallback when no model/crop match exists
    if let Some(ppmm) = focal_plane_x_res_ppmm {
        if ppmm.is_finite() && ppmm > 10.0 && image_w_px > 0 {
            let sensor_w = image_w_px as f64 / ppmm;
            if (10.0..=55.0).contains(&sensor_w) {
                return sensor_w;
            }
        }
    }
    // 5. Default full-frame width
    35.9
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
    resolve_effective_aperture_ex(vendor, f_number, sony_f_number_2, magnification, None)
}

pub fn resolve_effective_aperture_ex(
    vendor: Vendor,
    f_number: Option<f64>,
    sony_f_number_2: Option<f32>,
    magnification: Option<f64>,
    olympus_bellows_ratio: Option<f64>,
) -> Option<(f64, EffectiveApertureSource)> {
    let valid_f = f_number.filter(|v| v.is_finite() && *v > 0.0);
    let valid_sony_f2 = sony_f_number_2
        .map(f64::from)
        .filter(|v| v.is_finite() && *v > 0.0);
    let valid_m = magnification.filter(|m| m.is_finite() && *m > 0.0 && *m <= 1.2);
    let valid_ratio = olympus_bellows_ratio.filter(|r| r.is_finite() && *r > 1.01 && *r <= 4.0);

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
        Vendor::Olympus => {
            if let (Some(f), Some(ratio)) = (valid_f, valid_ratio) {
                Some((f * ratio, EffectiveApertureSource::EstimatedFromBellowsRatio))
            } else {
                valid_f.map(|f| (f, EffectiveApertureSource::NominalOnly))
            }
        }
        Vendor::Canon | Vendor::Other => {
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

#[derive(Debug, Clone, Copy)]
struct MacroLensSpec {
    keywords: &'static [&'static str],
    focal_mm: Option<f64>,
    mod_mm: f64,
    max_mag: f64,
}

const MACRO_LENS_SPECS: &[MacroLensSpec] = &[
    MacroLensSpec {
        keywords: &["Z MC 50"],
        focal_mm: Some(50.0),
        mod_mm: 160.0,
        max_mag: 1.0,
    },
    MacroLensSpec {
        keywords: &["Z MC 105"],
        focal_mm: Some(105.0),
        mod_mm: 290.0,
        max_mag: 1.0,
    },
    MacroLensSpec {
        keywords: &["MICRO-NIKKOR 105", "105MM F/2.8G", "105MM F2.8"],
        focal_mm: Some(105.0),
        mod_mm: 314.0,
        max_mag: 1.0,
    },
    MacroLensSpec {
        keywords: &["MICRO", "60MM"],
        focal_mm: Some(60.0),
        mod_mm: 185.0,
        max_mag: 1.0,
    },
    MacroLensSpec {
        keywords: &["90MM F3.5", "OM 90MM"],
        focal_mm: Some(90.0),
        mod_mm: 224.0,
        max_mag: 2.0,
    },
    MacroLensSpec {
        keywords: &["60MM F2.8"],
        focal_mm: Some(60.0),
        mod_mm: 190.0,
        max_mag: 1.0,
    },
    MacroLensSpec {
        keywords: &["30MM F3.5"],
        focal_mm: Some(30.0),
        mod_mm: 95.0,
        max_mag: 1.25,
    },
    MacroLensSpec {
        keywords: &["RF100MM", "RF 100MM"],
        focal_mm: Some(100.0),
        mod_mm: 260.0,
        max_mag: 1.4,
    },
    MacroLensSpec {
        keywords: &["EF100MM", "EF 100MM"],
        focal_mm: Some(100.0),
        mod_mm: 300.0,
        max_mag: 1.0,
    },
    MacroLensSpec {
        keywords: &["FE 90MM"],
        focal_mm: Some(90.0),
        mod_mm: 280.0,
        max_mag: 1.0,
    },
    MacroLensSpec {
        keywords: &["FE 50MM F2.8 MACRO"],
        focal_mm: Some(50.0),
        mod_mm: 160.0,
        max_mag: 1.0,
    },
];

fn lookup_macro_lens_spec(
    lens_model: Option<&str>,
    focal_length_mm: Option<f64>,
) -> Option<MacroLensSpec> {
    let raw = lens_model?;
    let upper = raw.trim().to_ascii_uppercase();
    if upper.is_empty() {
        return None;
    }
    MACRO_LENS_SPECS.iter().copied().find(|spec| {
        let kw_match = spec.keywords.iter().all(|kw| upper.contains(kw));
        let fl_match = spec
            .focal_mm
            .zip(focal_length_mm)
            .is_none_or(|(sf, ef)| (sf - ef).abs() <= 5.0);
        kw_match && fl_match
    })
}

/// Estimates optical magnification `m` from `FocusDistance` using a linear focus-breathing
/// model parameterized by known macro lens `(MOD, max_mag)` specs (`±10–15%` uncertainty).
pub fn estimate_magnification_from_focus_distance(
    focus_distance_m: f32,
    focal_length_mm: f64,
    lens_model: Option<&str>,
) -> Option<f64> {
    let d_mm = f64::from(focus_distance_m) * 1000.0;
    if !d_mm.is_finite() || d_mm <= 0.0 || !focal_length_mm.is_finite() || focal_length_mm <= 0.0 {
        return None;
    }
    if let Some(spec) = lookup_macro_lens_spec(lens_model, Some(focal_length_mm)) {
        if d_mm < spec.mod_mm * 0.5 {
            return None;
        }
        if d_mm <= spec.mod_mm * 1.005 {
            return Some(spec.max_mag);
        }
        let f_min =
            (spec.mod_mm / (2.0 + spec.max_mag + 1.0 / spec.max_mag)).min(focal_length_mm);
        let dist_for_m = |m: f64| -> f64 {
            let f_eff = focal_length_mm - (focal_length_mm - f_min) * (m / spec.max_mag);
            f_eff * (2.0 + m + 1.0 / m)
        };
        if d_mm > dist_for_m(1e-4) {
            return None;
        }
        let mut lo = 1e-4_f64;
        let mut hi = spec.max_mag;
        for _ in 0..48 {
            let mid = 0.5 * (lo + hi);
            if dist_for_m(mid) > d_mm {
                lo = mid;
            } else {
                hi = mid;
            }
        }
        let m = 0.5 * (lo + hi);
        return if m.is_finite() && m > 0.0 {
            Some(m)
        } else {
            None
        };
    }

    if d_mm > 4.5 * focal_length_mm {
        let m = focal_length_mm / (d_mm - focal_length_mm);
        if m.is_finite() && m > 0.0 {
            return Some(m);
        }
    }
    None
}

/// Computes the complete optical and diffraction readout for a frame.
pub fn analyze_optics(input: &OpticsInput<'_>) -> Option<OpticsReport> {
    let (mut magnification, is_infinity) = match input.vendor {
        Vendor::Sony => input
            .sony_focus_position2
            .map(sony_magnification_from_focus_position2)
            .unwrap_or((None, false)),
        _ => (None, false),
    };
    let mut magnification_source = magnification.map(|_| MagnificationSource::SonyFocusPosition2);

    if !is_infinity && magnification.is_none() {
        if let (Some(dist_m), Some(fl_mm)) = (input.focus_distance_m, input.focal_length_mm) {
            if let Some(est_m) =
                estimate_magnification_from_focus_distance(dist_m, fl_mm, input.lens_model)
            {
                magnification = Some(est_m);
                magnification_source = Some(MagnificationSource::EstimatedFromFocusDistance);
            }
        }
    }

    let (effective_f_number, effective_source) = resolve_effective_aperture_ex(
        input.vendor,
        input.f_number,
        input.sony_f_number_2,
        magnification,
        input.olympus_effective_aperture_ratio,
    )?;

    let sensor_width_mm = infer_sensor_width_mm_ex(
        input.vendor,
        input.focal_length_mm.map(|v| v as f32),
        input.focal_length_35mm,
        input.model,
        input.focal_plane_diagonal_mm,
        input.image_width_px,
        input.image_height_px,
        input.focal_plane_x_res_ppmm,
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
        magnification_source,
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
    let (resolved_w, resolved_h) = if image_width_px > 0 {
        (
            image_width_px,
            exif.image_dims_exif.map(|(_, h)| h as usize),
        )
    } else if let Some((w, h)) = exif.image_dims_exif {
        (w as usize, Some(h as usize))
    } else {
        (0, None)
    };
    let input = OpticsInput {
        vendor: exif.vendor,
        model: exif.camera_model.as_deref(),
        lens_model: exif.lens_model.as_deref(),
        f_number: exif.f_number,
        sony_f_number_2: exif.sony_f_number_2,
        focal_length_mm: exif.focal_length_mm,
        focal_length_35mm: exif.focal_length_35mm,
        sony_focus_position2: exif.sony_focus_position2,
        focus_distance_m: exif.focus_distance_m,
        image_width_px: resolved_w,
        image_height_px: resolved_h,
        focal_plane_diagonal_mm: exif.focal_plane_diagonal_mm,
        focal_plane_x_res_ppmm: exif.focal_plane_x_res_ppmm,
        olympus_effective_aperture_ratio: exif.olympus_effective_aperture_ratio,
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
            image_height_px: None,
            focal_plane_diagonal_mm: None,
            focal_plane_x_res_ppmm: None,
            lens_model: None,
            olympus_effective_aperture_ratio: None,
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
            image_height_px: None,
            focal_plane_diagonal_mm: None,
            focal_plane_x_res_ppmm: None,
            lens_model: None,
            olympus_effective_aperture_ratio: None,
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
            image_height_px: None,
            focal_plane_diagonal_mm: None,
            focal_plane_x_res_ppmm: None,
            lens_model: None,
            olympus_effective_aperture_ratio: None,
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
            image_height_px: None,
            focal_plane_diagonal_mm: None,
            focal_plane_x_res_ppmm: None,
            lens_model: None,
            olympus_effective_aperture_ratio: None,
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
            image_height_px: None,
            focal_plane_diagonal_mm: None,
            focal_plane_x_res_ppmm: None,
            lens_model: None,
            olympus_effective_aperture_ratio: None,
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
            image_height_px: None,
            focal_plane_diagonal_mm: None,
            focal_plane_x_res_ppmm: None,
            lens_model: None,
            olympus_effective_aperture_ratio: None,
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
            image_height_px: None,
            focal_plane_diagonal_mm: None,
            focal_plane_x_res_ppmm: None,
            lens_model: None,
            olympus_effective_aperture_ratio: None,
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
            image_height_px: None,
            focal_plane_diagonal_mm: None,
            focal_plane_x_res_ppmm: None,
            lens_model: None,
            olympus_effective_aperture_ratio: None,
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
            image_height_px: None,
            focal_plane_diagonal_mm: None,
            focal_plane_x_res_ppmm: None,
            lens_model: None,
            olympus_effective_aperture_ratio: None,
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
            image_height_px: None,
            focal_plane_diagonal_mm: None,
            focal_plane_x_res_ppmm: None,
            lens_model: None,
            olympus_effective_aperture_ratio: None,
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
            image_height_px: None,
            focal_plane_diagonal_mm: None,
            focal_plane_x_res_ppmm: None,
            lens_model: None,
            olympus_effective_aperture_ratio: None,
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
            image_height_px: None,
            focal_plane_diagonal_mm: None,
            focal_plane_x_res_ppmm: None,
            lens_model: None,
            olympus_effective_aperture_ratio: None,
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
            image_height_px: None,
            focal_plane_diagonal_mm: None,
            focal_plane_x_res_ppmm: None,
            lens_model: None,
            olympus_effective_aperture_ratio: None,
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
            image_height_px: None,
            focal_plane_diagonal_mm: None,
            focal_plane_x_res_ppmm: None,
            lens_model: None,
            olympus_effective_aperture_ratio: None,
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
            image_height_px: None,
            focal_plane_diagonal_mm: None,
            focal_plane_x_res_ppmm: None,
            lens_model: None,
            olympus_effective_aperture_ratio: None,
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
            image_height_px: None,
            focal_plane_diagonal_mm: None,
            focal_plane_x_res_ppmm: None,
            lens_model: None,
            olympus_effective_aperture_ratio: None,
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

    #[test]
    fn magnification_estimator_handles_macro_lenses_and_fallbacks() {
        let m_z50 = estimate_magnification_from_focus_distance(
            0.1944,
            50.0,
            Some("NIKKOR Z MC 50mm f/2.8"),
        )
        .expect("z mc 50");
        assert!((m_z50 - 0.55).abs() < 0.08, "m_z50={m_z50}");

        let m_om90 = estimate_magnification_from_focus_distance(
            0.235,
            90.0,
            Some("OM 90mm F3.5"),
        )
        .expect("om 90");
        assert!((m_om90 - 1.78).abs() < 0.15, "m_om90={m_om90}");

        // Unlisted lens inside focus-breathing regime returns None
        assert_eq!(
            estimate_magnification_from_focus_distance(0.20, 50.0, Some("Unknown 50mm")),
            None
        );
        // Unlisted lens far beyond 4.5*f uses thin lens approximation
        let m_far = estimate_magnification_from_focus_distance(1.0, 50.0, Some("Unknown 50mm"))
            .expect("far thin lens");
        assert!((m_far - 50.0 / 950.0).abs() < 1e-6);
    }

    #[test]
    #[ignore = "requires /mnt/e/rawpicker/sample_raw local files"]
    fn verify_sample_raw_four_vendors() {
        let base = std::path::Path::new("/mnt/e/rawpicker/sample_raw");
        if !base.exists() {
            return;
        }
        let cases = [
            "_BWD1286.NEF",
            "PB090191.ORF",
            "DSC09047.ARW",
            "DSC01381.ARW",
            "5F1A6868.CR2",
        ];
        for name in cases {
            let p = base.join(name);
            let bytes = std::fs::read(&p).expect(name);
            let exif = crate::meta::parse_nikon_metadata(&bytes).expect(name);
            let raw = rawler::decode_file(&p).expect(name);
            let img_w = exif
                .image_dims_exif
                .map(|(w, _)| w as usize)
                .unwrap_or(raw.width);
            let report = analyze_optics_from_exif(&exif, img_w, Medium::Underwater)
                .expect(name);
            println!(
                "{name}: vendor={:?} model={:?} raw={}x{} pitch={:?} n_eff={:.2} ({:?}) m={:?} dist={:?} af_regions={} focus_mode={:?} verdict={:?}",
                exif.vendor,
                exif.camera_model,
                raw.width,
                raw.height,
                report.pixel_pitch_um,
                report.effective_f_number,
                report.effective_source,
                report.magnification,
                report.focus_distance_m,
                exif.af_regions.len(),
                exif.focus_mode,
                report.verdict
            );
            match name {
                "PB090191.ORF" => {
                    assert_eq!(exif.vendor, Vendor::Olympus);
                    let pitch = report.pixel_pitch_um.unwrap();
                    assert!((pitch - 3.31).abs() < 0.05, "OM-1 pitch={pitch}");
                    let dist = report.focus_distance_m.unwrap();
                    assert!((dist - 0.235).abs() < 0.02, "OM-1 dist={dist}");
                    assert_eq!(
                        report.effective_source,
                        EffectiveApertureSource::EstimatedFromBellowsRatio
                    );
                    assert!(
                        report.effective_f_number > 30.0,
                        "OM-1 n_eff={}",
                        report.effective_f_number
                    );
                    let m = report.magnification.expect("OM-1 mag");
                    assert!((1.5..=2.0).contains(&m), "OM-1 m={m}");
                    assert_eq!(
                        report.magnification_source,
                        Some(MagnificationSource::EstimatedFromFocusDistance)
                    );
                    assert!(report.verdict.target_range().is_some());
                    assert!(!exif.af_regions.is_empty(), "OM-1 AF regions empty");
                }
                "5F1A6868.CR2" => {
                    assert_eq!(exif.vendor, Vendor::Canon);
                    let pitch = report.pixel_pitch_um.unwrap();
                    assert!((pitch - 5.36).abs() < 0.05, "5D4 pitch={pitch}");
                    assert!((report.effective_f_number - 8.0).abs() < 0.01);
                    assert_eq!(report.effective_source, EffectiveApertureSource::NominalOnly);
                    assert_eq!(exif.focus_mode, crate::meta::FocusMode::AfC);
                    assert!(!exif.af_regions.is_empty(), "5D4 AF regions empty");
                }
                "_BWD1286.NEF" => {
                    assert_eq!(exif.vendor, Vendor::Nikon);
                    let pitch = report.pixel_pitch_um.unwrap();
                    assert!((pitch - 4.35).abs() < 0.05, "Z8 pitch={pitch}");
                    assert!((report.effective_f_number - 14.0).abs() < 0.01);
                    assert_eq!(report.effective_source, EffectiveApertureSource::NikonExif);
                    let dist = report.focus_distance_m.unwrap();
                    assert!((dist - 0.1944).abs() < 0.005, "Z8 dist={dist}");
                    let m = report.magnification.expect("Z8 mag");
                    assert!((0.45..=0.65).contains(&m), "Z8 m={m}");
                    assert_eq!(
                        report.magnification_source,
                        Some(MagnificationSource::EstimatedFromFocusDistance)
                    );
                    assert!(report.verdict.target_range().is_some());
                }
                "DSC09047.ARW" | "DSC01381.ARW" => {
                    assert_eq!(exif.vendor, Vendor::Sony);
                    assert!(report.magnification.is_some());
                    assert!(report.verdict.target_range().is_some());
                }
                _ => {}
            }
        }
    }
}
