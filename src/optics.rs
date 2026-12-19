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

/// Nauticam WWL-C effective focal length conversion factor in water (24mm -> ~130 deg FOV).
pub const WWL_C_MAGNIFICATION: f64 = 0.56;

/// Minimum magnification (1:4) for applying the macro balanced DoF formula.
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

#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, serde::Serialize, serde::Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum WetLensDiopter {
    #[default]
    None,
    Plus5,
    Plus10,
    Plus15,
    Plus20,
}

impl WetLensDiopter {
    pub const ALL: [Self; 5] = [
        Self::None,
        Self::Plus5,
        Self::Plus10,
        Self::Plus15,
        Self::Plus20,
    ];

    #[inline]
    pub fn diopters(self) -> f64 {
        match self {
            Self::None => 0.0,
            Self::Plus5 => 5.0,
            Self::Plus10 => 10.0,
            Self::Plus15 => 15.0,
            Self::Plus20 => 20.0,
        }
    }

    #[inline]
    pub fn label(self) -> &'static str {
        match self {
            Self::None => "None",
            Self::Plus5 => "+5D",
            Self::Plus10 => "+10D",
            Self::Plus15 => "+15D",
            Self::Plus20 => "+20D",
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq)]
pub enum StandardDofResult {
    FiniteMm(f64),
    HyperfocalInfinity,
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

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum MagnificationSource {
    SonyFocusPosition2,
    EstimatedFromFocusDistance,
    NikonEffectiveMaxAperture,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum LensCategory {
    Macro,
    Wide { is_fisheye: bool },
    Standard,
}

impl LensCategory {
    #[inline]
    pub fn label(&self) -> &'static str {
        match self {
            Self::Macro => "Macro",
            Self::Wide { is_fisheye: true } => "Fisheye",
            Self::Wide { is_fisheye: false } => "Wide",
            Self::Standard => "Standard",
        }
    }

    #[inline]
    pub fn is_macro(self) -> bool {
        matches!(self, Self::Macro)
    }

    #[inline]
    pub fn is_wide(self) -> bool {
        matches!(self, Self::Wide { .. })
    }
}

#[derive(Debug, Clone, Copy, PartialEq)]
pub enum ResolvedPort {
    Dome { diameter_mm: f64 },
    WwlC,
    FlatUnderwater,
    Air,
}

impl ResolvedPort {
    pub fn label(self) -> String {
        match self {
            Self::Dome { diameter_mm } => {
                if (diameter_mm - 100.0).abs() < 0.5 {
                    "4\" (100mm) Dome".to_owned()
                } else if (diameter_mm - 110.0).abs() < 0.5 {
                    "4.33\" (110mm) Dome".to_owned()
                } else if (diameter_mm - 140.0).abs() < 0.5 {
                    "5.5\" (140mm) Dome".to_owned()
                } else if (diameter_mm - 170.0).abs() < 0.5 {
                    "7\" (170mm) Dome".to_owned()
                } else if (diameter_mm - 200.0).abs() < 0.5 {
                    "8\" (200mm) Dome".to_owned()
                } else if (diameter_mm - 230.0).abs() < 0.5 {
                    "9\" (230mm) Dome".to_owned()
                } else {
                    format!("{diameter_mm:.0}mm Dome")
                }
            }
            Self::WwlC => "WWL-C".to_owned(),
            Self::FlatUnderwater => "Flat UW".to_owned(),
            Self::Air => "Air".to_owned(),
        }
    }

    #[inline]
    pub fn short_label(self) -> &'static str {
        match self {
            Self::Dome { diameter_mm } => {
                if (diameter_mm - 100.0).abs() < 0.5 {
                    "4\" Dome"
                } else if (diameter_mm - 110.0).abs() < 0.5 {
                    "4.33\" Dome"
                } else if (diameter_mm - 140.0).abs() < 0.5 {
                    "5.5\" Dome"
                } else if (diameter_mm - 170.0).abs() < 0.5 {
                    "7\" Dome"
                } else if (diameter_mm - 200.0).abs() < 0.5 {
                    "8\" Dome"
                } else if (diameter_mm - 230.0).abs() < 0.5 {
                    "9\" Dome"
                } else {
                    "Dome"
                }
            }
            Self::WwlC => "WWL-C",
            Self::FlatUnderwater => "Flat UW",
            Self::Air => "Air",
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, serde::Serialize, serde::Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum OpticalPort {
    #[default]
    Auto,
    Dome100mm,
    Dome110mm,
    Dome140mm,
    Dome170mm,
    Dome200mm,
    Dome230mm,
    WwlC,
    FlatUnderwater,
    Air,
}

impl OpticalPort {
    pub const ALL: [Self; 10] = [
        Self::Auto,
        Self::Dome100mm,
        Self::Dome110mm,
        Self::Dome140mm,
        Self::Dome170mm,
        Self::Dome200mm,
        Self::Dome230mm,
        Self::WwlC,
        Self::FlatUnderwater,
        Self::Air,
    ];

    #[inline]
    pub fn label(self) -> &'static str {
        match self {
            Self::Auto => "Auto",
            Self::Dome100mm => "4\" (100mm)",
            Self::Dome110mm => "4.33\" (110mm)",
            Self::Dome140mm => "5.5\" (140mm)",
            Self::Dome170mm => "7\" (170mm)",
            Self::Dome200mm => "8\" (200mm)",
            Self::Dome230mm => "9\" (230mm)",
            Self::WwlC => "WWL-C",
            Self::FlatUnderwater => "Flat UW",
            Self::Air => "Air",
        }
    }

    #[inline]
    pub fn short_label(self) -> &'static str {
        match self {
            Self::Auto => "Auto",
            Self::Dome100mm => "4\" Dome",
            Self::Dome110mm => "4.33\" Dome",
            Self::Dome140mm => "5.5\" Dome",
            Self::Dome170mm => "7\" Dome",
            Self::Dome200mm => "8\" Dome",
            Self::Dome230mm => "9\" Dome",
            Self::WwlC => "WWL-C",
            Self::FlatUnderwater => "Flat UW",
            Self::Air => "Air",
        }
    }

    #[inline]
    pub fn dome_diameter_mm(self) -> Option<f64> {
        match self {
            Self::Dome100mm => Some(100.0),
            Self::Dome110mm => Some(110.0),
            Self::Dome140mm => Some(140.0),
            Self::Dome170mm => Some(170.0),
            Self::Dome200mm => Some(200.0),
            Self::Dome230mm => Some(230.0),
            Self::Auto | Self::WwlC | Self::FlatUnderwater | Self::Air => None,
        }
    }

    #[inline]
    pub fn resolve(self, category: LensCategory) -> ResolvedPort {
        match self {
            Self::Auto => match category {
                LensCategory::Wide { is_fisheye: true } => {
                    ResolvedPort::Dome { diameter_mm: 110.0 }
                }
                LensCategory::Wide { is_fisheye: false } => {
                    ResolvedPort::Dome { diameter_mm: 170.0 }
                }
                LensCategory::Macro | LensCategory::Standard => ResolvedPort::FlatUnderwater,
            },
            Self::Dome100mm => ResolvedPort::Dome { diameter_mm: 100.0 },
            Self::Dome110mm => ResolvedPort::Dome { diameter_mm: 110.0 },
            Self::Dome140mm => ResolvedPort::Dome { diameter_mm: 140.0 },
            Self::Dome170mm => ResolvedPort::Dome { diameter_mm: 170.0 },
            Self::Dome200mm => ResolvedPort::Dome { diameter_mm: 200.0 },
            Self::Dome230mm => ResolvedPort::Dome { diameter_mm: 230.0 },
            Self::WwlC => ResolvedPort::WwlC,
            Self::FlatUnderwater => ResolvedPort::FlatUnderwater,
            Self::Air => ResolvedPort::Air,
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq)]
pub enum WideFocusDistance {
    FiniteM(f64),
    PastDomeInfinity,
    InsideDome,
    Infinity,
}

#[derive(Debug, Clone, Copy, PartialEq)]
pub struct WideDofReport {
    pub port: ResolvedPort,
    pub is_auto_port: bool,
    pub focus_distance: Option<WideFocusDistance>,
    pub virtual_image_sensor_m: Option<f64>,
    pub virtual_image_dome_m: Option<f64>,
    pub dome_infinity_sensor_m: Option<f64>,
    pub near_m: Option<f64>,
    pub far_m: Option<f64>,
    pub hyperfocal_m: f64,
    pub hyperfocal_near_m: f64,
    pub used_lens_table: bool,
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
    pub is_infinity: bool,
    pub image_width_px: usize,
    pub image_height_px: Option<usize>,
    pub focal_plane_diagonal_mm: Option<f32>,
    pub focal_plane_x_res_ppmm: Option<f64>,
    pub sensor_pixel_pitch_um: Option<f64>,
    pub olympus_effective_aperture_ratio: Option<f64>,
    pub nikon_effective_max_aperture: Option<f32>,
    pub nikon_nominal_max_aperture: Option<f32>,
    pub nikon_lens_position_abs: Option<i32>,
    pub nikon_focus_distance_range_width: Option<u8>,
    pub medium: Medium,
    pub wet_lens: WetLensDiopter,
    pub port: Option<OpticalPort>,
}

#[derive(Debug, Clone, PartialEq)]
pub struct OpticsReport {
    pub nominal_f_number: Option<f64>,
    pub effective_f_number: f64,
    pub effective_source: EffectiveApertureSource,
    pub magnification: Option<f64>,
    pub effective_magnification: Option<f64>,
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
    pub standard_dof: Option<StandardDofResult>,
    pub lens_category: LensCategory,
    pub equiv_35mm_focal_length_mm: Option<f64>,
    pub wide_dof: Option<WideDofReport>,
    pub lens_position_abs: Option<i32>,
    pub focus_distance_range_width: Option<u8>,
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
            if (0.98..=1.02).contains(&crop) && vendor == Vendor::Nikon && !is_apsc_model(model) {
                return 35.9;
            }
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

/// Decodes Sony magnification `m` and infinity flag from `sony_focus_position2`,
/// dividing raw full-frame magnification by `crop_factor`.
///
/// Returns `(magnification, is_infinity)`. Values outside `(0.0, 1.2]` are discarded.
pub fn sony_magnification_from_focus_position2_with_crop(
    fp: u8,
    crop_factor: f64,
) -> (Option<f64>, bool) {
    if fp == 255 {
        return (None, true);
    }
    if (1..255).contains(&fp) && crop_factor.is_finite() && crop_factor > 0.0 {
        let m = 2.0_f64.powf(5.0 - f64::from(fp) / 16.0) / crop_factor;
        if m.is_finite() && m > 0.0 && m <= 1.2 {
            return (Some(m), false);
        }
    }
    (None, false)
}

/// Decodes Sony magnification `m` and infinity flag from `sony_focus_position2` (full-frame).
///
/// Returns `(magnification, is_infinity)`. Values outside `(0.0, 1.2]` are discarded.
pub fn sony_magnification_from_focus_position2(fp: u8) -> (Option<f64>, bool) {
    sony_magnification_from_focus_position2_with_crop(fp, 1.0)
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

/// Full-frame reference `N_eff` diffraction ceilings for 4K and Phone/Web outputs.
pub const OUTPUT_4K_CLEAR_FF_N_EFF: f64 = 14.0;
pub const OUTPUT_PHONE_CLEAR_FF_N_EFF: f64 = 22.0;

/// Per-format `N_eff` diffraction ceilings `(4K, Phone/Web)` scaled by sensor width.
#[inline]
pub fn output_diffraction_limits(sensor_w_mm: f64) -> (f64, f64) {
    let scale = sensor_w_mm.max(1e-6) / 35.9;
    (
        OUTPUT_4K_CLEAR_FF_N_EFF * scale,
        OUTPUT_PHONE_CLEAR_FF_N_EFF * scale,
    )
}

/// 4K-output sharpness band scaled by sensor format only (not pixel pitch).
pub fn sharpness_band_4k(n_eff: f64, sensor_w_mm: f64) -> SharpnessBand {
    let equiv_ff = n_eff * (35.9 / sensor_w_mm.max(1e-6));
    if equiv_ff <= OUTPUT_4K_CLEAR_FF_N_EFF {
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
    if equiv_ff <= OUTPUT_PHONE_CLEAR_FF_N_EFF {
        SharpnessBand::Clear
    } else if equiv_ff <= 32.0 {
        SharpnessBand::SlightSoftening
    } else {
        SharpnessBand::Soft
    }
}

/// Standard Circle-of-Confusion depth of field for non-macro distances.
pub fn standard_coc_dof(
    n_eff: f64,
    m: f64,
    focal_length_mm: f64,
    sensor_width_mm: f64,
    medium: Medium,
) -> Option<StandardDofResult> {
    if !n_eff.is_finite()
        || !m.is_finite()
        || !focal_length_mm.is_finite()
        || !sensor_width_mm.is_finite()
        || n_eff <= 0.0
        || m <= 0.0
        || focal_length_mm <= 0.0
        || sensor_width_mm <= 0.0
    {
        return None;
    }
    let coc_mm = 0.03 * (sensor_width_mm / 36.0);
    let k = coc_mm * n_eff;
    if focal_length_mm * m <= k {
        return Some(StandardDofResult::HyperfocalInfinity);
    }
    let ratio = k / focal_length_mm;
    let denom = m * m - ratio * ratio;
    if denom <= 0.0 || !denom.is_finite() {
        return Some(StandardDofResult::HyperfocalInfinity);
    }
    let dof_mm = medium.refractive_index() * (2.0 * k) / denom;
    dof_mm
        .is_finite()
        .then_some(StandardDofResult::FiniteMm(dof_mm))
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

#[derive(Debug, Clone, Copy)]
struct MacroLensSpec {
    vendor: Option<Vendor>,
    any_patterns: &'static [&'static [&'static str]],
    focal_mm: Option<f64>,
    mod_mm: f64,
    max_mag: f64,
    /// Pupil magnification used to convert bellows extension (effective max aperture ratio)
    /// into optical magnification: `m = pupil_mag * (eff_max_f / nom_max_f - 1)`.
    pupil_mag: Option<f64>,
}

const MACRO_LENS_SPECS: &[MacroLensSpec] = &[
    MacroLensSpec {
        vendor: Some(Vendor::Nikon),
        any_patterns: &[&["Z MC 50"]],
        focal_mm: Some(50.0),
        mod_mm: 160.0,
        max_mag: 1.0,
        pupil_mag: Some(1.0),
    },
    MacroLensSpec {
        vendor: Some(Vendor::Nikon),
        any_patterns: &[&["Z MC 105"]],
        focal_mm: Some(105.0),
        mod_mm: 290.0,
        max_mag: 1.0,
        pupil_mag: Some(1.70),
    },
    MacroLensSpec {
        vendor: Some(Vendor::Nikon),
        any_patterns: &[
            &["MICRO-NIKKOR", "105"],
            &["MICRO NIKKOR", "105"],
            &["VR 105MM F/2.8G"],
            &["105MM F/2.8G"],
            &["105.0 MM F/2.8"],
        ],
        focal_mm: Some(105.0),
        mod_mm: 314.0,
        max_mag: 1.0,
        pupil_mag: Some(1.43),
    },
    MacroLensSpec {
        vendor: Some(Vendor::Nikon),
        any_patterns: &[&["MICRO", "60MM"], &["60MM F/2.8G"], &["60.0 MM F/2.8"]],
        focal_mm: Some(60.0),
        mod_mm: 185.0,
        max_mag: 1.0,
        pupil_mag: Some(1.43),
    },
    MacroLensSpec {
        vendor: Some(Vendor::Olympus),
        any_patterns: &[&["90MM F3.5"], &["OM 90MM"]],
        focal_mm: Some(90.0),
        mod_mm: 224.0,
        max_mag: 2.0,
        pupil_mag: None,
    },
    MacroLensSpec {
        vendor: Some(Vendor::Olympus),
        any_patterns: &[&["60MM F2.8"], &["60MM F/2.8"]],
        focal_mm: Some(60.0),
        mod_mm: 190.0,
        max_mag: 1.0,
        pupil_mag: None,
    },
    MacroLensSpec {
        vendor: Some(Vendor::Olympus),
        any_patterns: &[&["30MM F3.5"], &["30MM F/3.5"]],
        focal_mm: Some(30.0),
        mod_mm: 95.0,
        max_mag: 1.25,
        pupil_mag: None,
    },
    MacroLensSpec {
        vendor: Some(Vendor::Canon),
        any_patterns: &[&["RF100MM"], &["RF 100MM"]],
        focal_mm: Some(100.0),
        mod_mm: 260.0,
        max_mag: 1.4,
        pupil_mag: None,
    },
    MacroLensSpec {
        vendor: Some(Vendor::Canon),
        any_patterns: &[&["EF100MM"], &["EF 100MM"]],
        focal_mm: Some(100.0),
        mod_mm: 300.0,
        max_mag: 1.0,
        pupil_mag: None,
    },
    MacroLensSpec {
        vendor: Some(Vendor::Sony),
        any_patterns: &[&["FE 90MM"]],
        focal_mm: Some(90.0),
        mod_mm: 280.0,
        max_mag: 1.0,
        pupil_mag: None,
    },
    MacroLensSpec {
        vendor: Some(Vendor::Sony),
        any_patterns: &[&["FE 50MM F2.8 MACRO"], &["FE 50MM F/2.8 MACRO"]],
        focal_mm: Some(50.0),
        mod_mm: 160.0,
        max_mag: 1.0,
        pupil_mag: None,
    },
];

fn lookup_macro_lens_spec(
    vendor: Vendor,
    lens_model: Option<&str>,
    focal_length_mm: Option<f64>,
) -> Option<MacroLensSpec> {
    let raw = lens_model?;
    let upper = raw.trim().to_ascii_uppercase();
    if upper.is_empty() {
        return None;
    }
    MACRO_LENS_SPECS.iter().copied().find(|spec| {
        let vendor_match = spec
            .vendor
            .is_none_or(|v| v == vendor || vendor == Vendor::Other);
        let kw_match = spec
            .any_patterns
            .iter()
            .any(|group| group.iter().all(|kw| upper.contains(kw)));
        let fl_match = spec
            .focal_mm
            .zip(focal_length_mm)
            .is_none_or(|(sf, ef)| (sf - ef).abs() <= 5.0);
        vendor_match && kw_match && fl_match
    })
}

/// Derives Nikon magnification from the LensData effective max aperture (bellows extension).
///
/// `eff_max_f / nom_max_f - 1` is proportional to the extra extension of a unit-focusing macro
/// lens; multiplying by the lens `pupil_mag` yields `m`. Only trusted when the ratio exceeds
/// `1.03`, because at far distances the extension is tiny and `FocusDistance` is more accurate.
pub fn nikon_magnification_from_effective_max_aperture(
    eff_max_f: f32,
    nom_max_f: f32,
    focal_length_mm: Option<f64>,
    lens_model: Option<&str>,
) -> Option<f64> {
    if !eff_max_f.is_finite() || !nom_max_f.is_finite() || eff_max_f <= 0.0 || nom_max_f <= 0.0 {
        return None;
    }
    let spec = lookup_macro_lens_spec(Vendor::Nikon, lens_model, focal_length_mm)?;
    let p = spec.pupil_mag?;
    let ratio = f64::from(eff_max_f) / f64::from(nom_max_f);
    if !ratio.is_finite() || ratio <= 1.03 {
        return None;
    }
    let m = (p * (ratio - 1.0)).min(spec.max_mag * 1.05);
    (m.is_finite() && m > 0.0).then_some(m)
}

/// Estimates optical magnification `m` from `FocusDistance` using a linear focus-breathing
/// model parameterized by known macro lens `(MOD, max_mag)` specs (`±10–15%` uncertainty).
pub fn estimate_magnification_from_focus_distance(
    focus_distance_m: f32,
    focal_length_mm: f64,
    lens_model: Option<&str>,
) -> Option<f64> {
    estimate_magnification_from_focus_distance_for_vendor(
        Vendor::Other,
        focus_distance_m,
        focal_length_mm,
        lens_model,
    )
}

/// Vendor-aware variant of [`estimate_magnification_from_focus_distance`].
pub fn estimate_magnification_from_focus_distance_for_vendor(
    vendor: Vendor,
    focus_distance_m: f32,
    focal_length_mm: f64,
    lens_model: Option<&str>,
) -> Option<f64> {
    let d_mm = f64::from(focus_distance_m) * 1000.0;
    if !d_mm.is_finite() || d_mm <= 0.0 || !focal_length_mm.is_finite() || focal_length_mm <= 0.0 {
        return None;
    }
    if let Some(spec) = lookup_macro_lens_spec(vendor, lens_model, Some(focal_length_mm)) {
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
        let u = d_mm / focal_length_mm - 2.0;
        let disc = u * u - 4.0;
        if disc > 0.0 {
            let m = 2.0 / (u + disc.sqrt());
            if m.is_finite() && m > 0.0 {
                return Some(m);
            }
        }
    }
    None
}

#[derive(Debug, Clone, Copy)]
struct WideLensSpec {
    vendor: Option<Vendor>,
    any_patterns: &'static [&'static [&'static str]],
    exact_uppercase: Option<(&'static str, (f64, f64))>,
    is_fisheye: bool,
    hh_prime_mm: f64,
    entrance_pupil_from_sensor_mm: f64,
    pupil_mag: f64,
}

const WIDE_LENS_SPECS: &[WideLensSpec] = &[
    WideLensSpec {
        vendor: Some(Vendor::Nikon),
        any_patterns: &[&["8-15MM"]],
        exact_uppercase: None,
        is_fisheye: true,
        hh_prime_mm: 80.8,
        entrance_pupil_from_sensor_mm: 105.0,
        pupil_mag: 2.5,
    },
    WideLensSpec {
        vendor: Some(Vendor::Nikon),
        any_patterns: &[&["16MM F/2.8"], &["16.0 MM F/2.8"]],
        exact_uppercase: None,
        is_fisheye: true,
        hh_prime_mm: 55.0,
        entrance_pupil_from_sensor_mm: 88.0,
        pupil_mag: 2.2,
    },
    WideLensSpec {
        vendor: Some(Vendor::Canon),
        any_patterns: &[&["8-15MM"]],
        exact_uppercase: None,
        is_fisheye: true,
        hh_prime_mm: 70.8,
        entrance_pupil_from_sensor_mm: 103.0,
        pupil_mag: 2.5,
    },
    WideLensSpec {
        vendor: None,
        any_patterns: &[&["15MM", "FISHEYE"]],
        exact_uppercase: Some(("15MM", (14.0, 16.0))),
        is_fisheye: true,
        hh_prime_mm: 59.0,
        entrance_pupil_from_sensor_mm: 90.0,
        pupil_mag: 2.2,
    },
    WideLensSpec {
        vendor: None,
        any_patterns: &[&["10-17MM"]],
        exact_uppercase: None,
        is_fisheye: true,
        hh_prime_mm: 55.8,
        entrance_pupil_from_sensor_mm: 95.0,
        pupil_mag: 2.2,
    },
    WideLensSpec {
        vendor: Some(Vendor::Olympus),
        any_patterns: &[&["8MM F1.8"], &["8MM F/1.8"], &["8MM", "FISHEYE"]],
        exact_uppercase: None,
        is_fisheye: true,
        hh_prime_mm: 62.4,
        entrance_pupil_from_sensor_mm: 82.0,
        pupil_mag: 2.5,
    },
    WideLensSpec {
        vendor: Some(Vendor::Nikon),
        any_patterns: &[&["14-30MM"]],
        exact_uppercase: None,
        is_fisheye: false,
        hh_prime_mm: 35.0,
        entrance_pupil_from_sensor_mm: 90.0,
        pupil_mag: 1.8,
    },
    WideLensSpec {
        vendor: Some(Vendor::Nikon),
        any_patterns: &[&["14-24MM"]],
        exact_uppercase: None,
        is_fisheye: false,
        hh_prime_mm: 44.3,
        entrance_pupil_from_sensor_mm: 115.0,
        pupil_mag: 2.0,
    },
    WideLensSpec {
        vendor: Some(Vendor::Sony),
        any_patterns: &[&["16-35MM"]],
        exact_uppercase: None,
        is_fisheye: false,
        hh_prime_mm: 40.0,
        entrance_pupil_from_sensor_mm: 105.0,
        pupil_mag: 1.8,
    },
    WideLensSpec {
        vendor: Some(Vendor::Sony),
        any_patterns: &[&["12-24MM"]],
        exact_uppercase: None,
        is_fisheye: false,
        hh_prime_mm: 45.0,
        entrance_pupil_from_sensor_mm: 110.0,
        pupil_mag: 2.0,
    },
    WideLensSpec {
        vendor: Some(Vendor::Canon),
        any_patterns: &[&["15-35MM"], &["14-35MM"], &["16-35MM"]],
        exact_uppercase: None,
        is_fisheye: false,
        hh_prime_mm: 40.0,
        entrance_pupil_from_sensor_mm: 110.0,
        pupil_mag: 1.8,
    },
    WideLensSpec {
        vendor: Some(Vendor::Olympus),
        any_patterns: &[&["7-14MM"], &["8-25MM"]],
        exact_uppercase: None,
        is_fisheye: false,
        hh_prime_mm: 45.0,
        entrance_pupil_from_sensor_mm: 95.0,
        pupil_mag: 2.0,
    },
];

fn lookup_wide_lens_spec(
    vendor: Vendor,
    lens_model: Option<&str>,
    focal_length_mm: Option<f64>,
) -> Option<WideLensSpec> {
    let raw = lens_model?;
    let upper = raw.trim().to_ascii_uppercase();
    if upper.is_empty() {
        return None;
    }
    WIDE_LENS_SPECS.iter().copied().find(|spec| {
        let vendor_match = spec
            .vendor
            .is_none_or(|v| v == vendor || vendor == Vendor::Other);
        let kw_match = spec
            .any_patterns
            .iter()
            .any(|group| group.iter().all(|kw| upper.contains(kw)));
        let exact_match = spec.exact_uppercase.is_some_and(|(exact, (lo, hi))| {
            upper == exact
                && focal_length_mm.is_some_and(|fl| fl.is_finite() && (lo..=hi).contains(&fl))
        });
        vendor_match && (kw_match || exact_match)
    })
}

/// Computes 35mm-equivalent focal length in mm from EXIF `FocalLengthIn35mmFormat`
/// or `focal_length_mm * (36.0 / sensor_width_mm)`.
pub fn equiv_35mm_focal_length(
    fl_mm: Option<f64>,
    fl35_mm: Option<f32>,
    sensor_width_mm: f64,
) -> Option<f64> {
    if let Some(fl35) = fl35_mm.map(f64::from).filter(|v| v.is_finite() && *v > 0.0) {
        return Some(fl35);
    }
    let fl = fl_mm.filter(|v| v.is_finite() && *v > 0.0)?;
    if !sensor_width_mm.is_finite() || sensor_width_mm <= 0.0 {
        return None;
    }
    Some(fl * (36.0 / sensor_width_mm))
}

/// Classifies a shot/lens into [`LensCategory`] using EXIF lens names, focal length,
/// magnification, and wet diopter state.
pub fn classify_lens(
    vendor: Vendor,
    lens_model: Option<&str>,
    focal_length_mm: Option<f64>,
    equiv_35mm_mm: Option<f64>,
    effective_magnification: Option<f64>,
    wet_lens: WetLensDiopter,
) -> LensCategory {
    if lookup_macro_lens_spec(vendor, lens_model, focal_length_mm).is_some() {
        return LensCategory::Macro;
    }
    let upper = lens_model
        .map(|s| s.trim().to_ascii_uppercase())
        .unwrap_or_default();
    if !upper.is_empty()
        && (upper.contains("MACRO")
            || upper.contains("MICRO-NIKKOR")
            || upper.contains("MICRO NIKKOR")
            || upper.contains("Z MC")
            || upper.contains(" MC "))
    {
        return LensCategory::Macro;
    }
    if let Some(spec) = lookup_wide_lens_spec(vendor, lens_model, focal_length_mm) {
        if spec.is_fisheye {
            return LensCategory::Wide { is_fisheye: true };
        } else if equiv_35mm_mm.is_none_or(|eq| eq <= 35.0) {
            return LensCategory::Wide { is_fisheye: false };
        }
    }
    if !upper.is_empty() && (upper.contains("FISHEYE") || upper.contains("FISH-EYE")) {
        return LensCategory::Wide { is_fisheye: true };
    }
    if let Some(eq) = equiv_35mm_mm.filter(|v| v.is_finite() && *v > 0.0) {
        if eq <= 15.5 {
            return LensCategory::Wide { is_fisheye: true };
        }
        if eq <= 28.0 {
            return LensCategory::Wide { is_fisheye: false };
        }
    }
    if effective_magnification
        .is_some_and(|m| m.is_finite() && m >= MACRO_VERDICT_MIN_MAGNIFICATION)
        || wet_lens != WetLensDiopter::None
    {
        return LensCategory::Macro;
    }
    LensCategory::Standard
}

#[derive(Debug, Clone, Copy)]
enum DomeMappedMm {
    InsideDome,
    FiniteMm(f64),
    Infinity,
}

/// Computes thick-lens asymmetrical DoF and dome-port virtual image mapping for
/// wide-angle and standard lenses.
#[allow(clippy::too_many_arguments)]
pub fn compute_wide_dof(
    vendor: Vendor,
    model: Option<&str>,
    lens_model: Option<&str>,
    category: LensCategory,
    focal_length_mm: f64,
    f_number: f64,
    sensor_width_mm: f64,
    focus_distance_m: Option<f32>,
    is_infinity: bool,
    port: OpticalPort,
) -> Option<WideDofReport> {
    if !focal_length_mm.is_finite()
        || focal_length_mm <= 0.0
        || !f_number.is_finite()
        || f_number <= 0.0
        || !sensor_width_mm.is_finite()
        || sensor_width_mm <= 0.0
    {
        return None;
    }

    let coc_mm = 0.03 * (sensor_width_mm / 36.0);
    let (hh, l_ep, p, used_lens_table) =
        if let Some(spec) = lookup_wide_lens_spec(vendor, lens_model, Some(focal_length_mm)) {
            (
                spec.hh_prime_mm,
                spec.entrance_pupil_from_sensor_mm,
                spec.pupil_mag,
                true,
            )
        } else {
            let is_m43 = is_m43_model(vendor, model);
            let (hh_g, lep_g, p_g) = match category {
                LensCategory::Wide { is_fisheye: true } => {
                    (60.0, if is_m43 { 80.0 } else { 100.0 }, 2.2)
                }
                LensCategory::Wide { is_fisheye: false } => {
                    (40.0, if is_m43 { 80.0 } else { 95.0 }, 1.8)
                }
                LensCategory::Standard | LensCategory::Macro => (0.0, 90.0, 1.0),
            };
            (hh_g, lep_g, p_g, false)
        };

    let q = f_number * coc_mm / (p * focal_length_mm);
    let pq = f_number * coc_mm / focal_length_mm;
    if !q.is_finite() || !pq.is_finite() || q >= 0.99 || pq <= 0.0 {
        return None;
    }

    let air_near_far_mm = |d_sensor_mm: f64| -> Option<(f64, Option<f64>)> {
        if !d_sensor_mm.is_finite() || d_sensor_mm <= 4.05 * focal_length_mm {
            return None;
        }
        let hh_eff = if d_sensor_mm <= hh + 4.05 * focal_length_mm {
            (d_sensor_mm - 4.05 * focal_length_mm).max(0.0)
        } else {
            hh
        };
        let d_eff = d_sensor_mm - hh_eff;
        let u = d_eff / focal_length_mm - 2.0;
        let disc = u * u - 4.0;
        if !disc.is_finite() || disc <= 0.0 {
            return None;
        }
        let m = 2.0 / (u + disc.sqrt());
        if !m.is_finite() || m <= 0.0 {
            return None;
        }
        let l_h1 = focal_length_mm * (1.0 + m) + hh_eff;
        let m_near = (m + pq) / (1.0 - q);
        let d_near = l_h1 + focal_length_mm * (1.0 + 1.0 / m_near);
        let d_far = if m <= pq {
            None
        } else {
            let m_far = (m - pq) / (1.0 + q);
            Some(l_h1 + focal_length_mm * (1.0 + 1.0 / m_far))
        };
        Some((d_near, d_far))
    };

    let m_h = pq;
    let l_h1_h = focal_length_mm * (1.0 + m_h) + hh;
    let h_air_mm = l_h1_h + focal_length_mm * (1.0 + 1.0 / m_h);
    let h_air_near_mm = air_near_far_mm(h_air_mm)
        .map(|(n, _)| n)
        .unwrap_or(h_air_mm * 0.5);
    if !h_air_mm.is_finite() || !h_air_near_mm.is_finite() {
        return None;
    }

    let resolved = port.resolve(category);
    let is_auto_port = port == OpticalPort::Auto;
    let valid_dist_m = if is_infinity {
        None
    } else {
        focus_distance_m
            .map(f64::from)
            .filter(|d| d.is_finite() && *d > 0.0)
    };

    match resolved {
        ResolvedPort::Air => {
            let hyperfocal_m = h_air_mm / 1000.0;
            let hyperfocal_near_m = h_air_near_mm / 1000.0;
            let (focus_distance, near_m, far_m) = if is_infinity {
                (
                    Some(WideFocusDistance::Infinity),
                    Some(hyperfocal_m),
                    None,
                )
            } else if let Some(d_m) = valid_dist_m {
                let (near, far) = if let Some((dn, df)) = air_near_far_mm(d_m * 1000.0) {
                    (Some(dn / 1000.0), df.map(|v| v / 1000.0))
                } else {
                    (None, None)
                };
                (Some(WideFocusDistance::FiniteM(d_m)), near, far)
            } else {
                (None, None, None)
            };
            Some(WideDofReport {
                port: resolved,
                is_auto_port,
                focus_distance,
                virtual_image_sensor_m: None,
                virtual_image_dome_m: None,
                dome_infinity_sensor_m: None,
                near_m,
                far_m,
                hyperfocal_m,
                hyperfocal_near_m,
                used_lens_table,
            })
        }
        ResolvedPort::WwlC => {
            // Afocal water-contact wide converter (M_w = 0.56): longitudinal distance and DoF
            // scale in water by n * M_w^2 (~0.418x relative to host lens air focus distance).
            let scale = WATER_REFRACTIVE_INDEX * WWL_C_MAGNIFICATION * WWL_C_MAGNIFICATION;
            let hyperfocal_m = (h_air_mm / 1000.0) * scale;
            let hyperfocal_near_m = (h_air_near_mm / 1000.0) * scale;
            let (focus_distance, near_m, far_m) = if is_infinity {
                (
                    Some(WideFocusDistance::Infinity),
                    Some(hyperfocal_m),
                    None,
                )
            } else if let Some(d_m) = valid_dist_m {
                let (near, far) = if let Some((dn, df)) = air_near_far_mm(d_m * 1000.0) {
                    (Some((dn / 1000.0) * scale), df.map(|v| (v / 1000.0) * scale))
                } else {
                    (None, None)
                };
                (Some(WideFocusDistance::FiniteM(d_m * scale)), near, far)
            } else {
                (None, None, None)
            };
            Some(WideDofReport {
                port: resolved,
                is_auto_port,
                focus_distance,
                virtual_image_sensor_m: valid_dist_m,
                virtual_image_dome_m: None,
                dome_infinity_sensor_m: None,
                near_m,
                far_m,
                hyperfocal_m,
                hyperfocal_near_m,
                used_lens_table,
            })
        }
        ResolvedPort::FlatUnderwater => {
            let hyperfocal_m = (h_air_mm / 1000.0) * WATER_REFRACTIVE_INDEX;
            let hyperfocal_near_m = (h_air_near_mm / 1000.0) * WATER_REFRACTIVE_INDEX;
            let (focus_distance, near_m, far_m) = if is_infinity {
                (
                    Some(WideFocusDistance::Infinity),
                    Some(hyperfocal_m),
                    None,
                )
            } else if let Some(d_m) = valid_dist_m {
                let (near, far) = if let Some((dn, df)) = air_near_far_mm(d_m * 1000.0) {
                    (
                        Some((dn / 1000.0) * WATER_REFRACTIVE_INDEX),
                        df.map(|v| (v / 1000.0) * WATER_REFRACTIVE_INDEX),
                    )
                } else {
                    (None, None)
                };
                (
                    Some(WideFocusDistance::FiniteM(d_m * WATER_REFRACTIVE_INDEX)),
                    near,
                    far,
                )
            } else {
                (None, None, None)
            };
            Some(WideDofReport {
                port: resolved,
                is_auto_port,
                focus_distance,
                virtual_image_sensor_m: None,
                virtual_image_dome_m: None,
                dome_infinity_sensor_m: None,
                near_m,
                far_m,
                hyperfocal_m,
                hyperfocal_near_m,
                used_lens_table,
            })
        }
        ResolvedPort::Dome { diameter_mm } => {
            let r = diameter_mm * 0.5;
            let l_dome = l_ep + r;
            let dv_inf = r / (WATER_REFRACTIVE_INDEX - 1.0);
            let d_inf_sensor = l_dome + dv_inf;
            if d_inf_sensor <= 4.05 * focal_length_mm {
                return None;
            }

            let map_dome = |d_sensor_mm: f64| -> DomeMappedMm {
                let dv = d_sensor_mm - l_dome;
                if dv <= 0.0 {
                    DomeMappedMm::InsideDome
                } else if dv >= dv_inf {
                    DomeMappedMm::Infinity
                } else {
                    let denom = r - (WATER_REFRACTIVE_INDEX - 1.0) * dv;
                    if denom <= 1e-9 {
                        DomeMappedMm::Infinity
                    } else {
                        let dw_mm = WATER_REFRACTIVE_INDEX * r * dv / denom;
                        DomeMappedMm::FiniteMm(dw_mm)
                    }
                }
            };

            let lo_init = (4.05 * focal_length_mm + 0.1).max(l_dome + 0.5);
            if lo_init >= d_inf_sensor {
                return None;
            }
            let reaches_dome_inf = |d_focus: f64| -> bool {
                match air_near_far_mm(d_focus) {
                    Some((_, None)) => true,
                    Some((_, Some(d_far))) => d_far >= d_inf_sensor,
                    None => false,
                }
            };
            let (hyperfocal_m, hyperfocal_near_m) = if reaches_dome_inf(lo_init) {
                (0.0, 0.0)
            } else if !reaches_dome_inf(d_inf_sensor) {
                return None;
            } else {
                let mut lo = lo_init;
                let mut hi = d_inf_sensor;
                for _ in 0..60 {
                    let mid = 0.5 * (lo + hi);
                    if reaches_dome_inf(mid) {
                        hi = mid;
                    } else {
                        lo = mid;
                    }
                }
                let d_focus_air = hi;
                let h_m = match map_dome(d_focus_air) {
                    DomeMappedMm::InsideDome => 0.0,
                    DomeMappedMm::FiniteMm(mm) => mm / 1000.0,
                    DomeMappedMm::Infinity => match map_dome(lo) {
                        DomeMappedMm::FiniteMm(mm) => mm / 1000.0,
                        DomeMappedMm::InsideDome | DomeMappedMm::Infinity => 0.0,
                    },
                };
                let h_near_m = air_near_far_mm(d_focus_air)
                    .map(|(d_near, _)| match map_dome(d_near) {
                        DomeMappedMm::InsideDome => 0.0,
                        DomeMappedMm::FiniteMm(mm) => mm / 1000.0,
                        DomeMappedMm::Infinity => h_m,
                    })
                    .unwrap_or(0.0);
                (h_m, h_near_m)
            };

            let virtual_image_sensor_m = valid_dist_m;
            let virtual_image_dome_m =
                valid_dist_m.map(|d_m| (d_m * 1000.0 - l_dome) / 1000.0);
            let dome_infinity_sensor_m = Some(d_inf_sensor / 1000.0);

            let (focus_distance, near_m, far_m) = if is_infinity {
                let near = if h_air_mm < d_inf_sensor {
                    match map_dome(h_air_mm) {
                        DomeMappedMm::InsideDome => Some(0.0),
                        DomeMappedMm::FiniteMm(mm) => Some(mm / 1000.0),
                        DomeMappedMm::Infinity => None,
                    }
                } else {
                    None
                };
                (Some(WideFocusDistance::PastDomeInfinity), near, None)
            } else if let Some(d_m) = valid_dist_m {
                let d_mm = d_m * 1000.0;
                if d_mm <= l_dome {
                    (Some(WideFocusDistance::InsideDome), None, None)
                } else if d_mm >= d_inf_sensor {
                    let near = air_near_far_mm(d_mm).and_then(|(d_near, _)| {
                        if d_near < d_inf_sensor {
                            match map_dome(d_near) {
                                DomeMappedMm::InsideDome => Some(0.0),
                                DomeMappedMm::FiniteMm(mm) => Some(mm / 1000.0),
                                DomeMappedMm::Infinity => None,
                            }
                        } else {
                            None
                        }
                    });
                    (Some(WideFocusDistance::PastDomeInfinity), near, None)
                } else {
                    let focus_dist = match map_dome(d_mm) {
                        DomeMappedMm::InsideDome => Some(WideFocusDistance::InsideDome),
                        DomeMappedMm::FiniteMm(mm) => {
                            Some(WideFocusDistance::FiniteM(mm / 1000.0))
                        }
                        DomeMappedMm::Infinity => Some(WideFocusDistance::PastDomeInfinity),
                    };
                    let (near, far) = if let Some((d_near, d_far)) = air_near_far_mm(d_mm) {
                        let near_mapped = match map_dome(d_near) {
                            DomeMappedMm::InsideDome => Some(0.0),
                            DomeMappedMm::FiniteMm(mm) => Some(mm / 1000.0),
                            DomeMappedMm::Infinity => None,
                        };
                        let far_mapped = d_far.and_then(|df| {
                            if df >= d_inf_sensor {
                                None
                            } else {
                                match map_dome(df) {
                                    DomeMappedMm::InsideDome => Some(0.0),
                                    DomeMappedMm::FiniteMm(mm) => Some(mm / 1000.0),
                                    DomeMappedMm::Infinity => None,
                                }
                            }
                        });
                        (near_mapped, far_mapped)
                    } else {
                        (None, None)
                    };
                    (focus_dist, near, far)
                }
            } else {
                (None, None, None)
            };

            Some(WideDofReport {
                port: resolved,
                is_auto_port,
                focus_distance,
                virtual_image_sensor_m,
                virtual_image_dome_m,
                dome_infinity_sensor_m,
                near_m,
                far_m,
                hyperfocal_m,
                hyperfocal_near_m,
                used_lens_table,
            })
        }
    }
}

/// Computes the complete optical and diffraction readout for a frame.
pub fn analyze_optics(input: &OpticsInput<'_>) -> Option<OpticsReport> {
    let sony_crop = match (input.focal_length_mm, input.focal_length_35mm) {
        (Some(fl), Some(fl35))
            if fl.is_finite() && fl > 0.0 && fl35.is_finite() && fl35 > 0.0 =>
        {
            let raw_crop = f64::from(fl35) / fl;
            if (0.95..=1.05).contains(&raw_crop) {
                1.0
            } else if (0.9..=2.5).contains(&raw_crop) {
                raw_crop
            } else if is_apsc_model(input.model) {
                1.5
            } else {
                1.0
            }
        }
        _ if is_apsc_model(input.model) => 1.5,
        _ => 1.0,
    };

    let (mut magnification, sony_is_inf) = match input.vendor {
        Vendor::Sony => input
            .sony_focus_position2
            .map(|fp| sony_magnification_from_focus_position2_with_crop(fp, sony_crop))
            .unwrap_or((None, false)),
        _ => (None, false),
    };
    let is_infinity = input.is_infinity || sony_is_inf;
    let mut magnification_source = magnification.map(|_| MagnificationSource::SonyFocusPosition2);

    if !is_infinity && magnification.is_none() && input.vendor == Vendor::Nikon {
        if let (Some(eff), Some(nom)) = (
            input.nikon_effective_max_aperture,
            input.nikon_nominal_max_aperture,
        ) {
            if let Some(m) = nikon_magnification_from_effective_max_aperture(
                eff,
                nom,
                input.focal_length_mm,
                input.lens_model,
            ) {
                magnification = Some(m);
                magnification_source = Some(MagnificationSource::NikonEffectiveMaxAperture);
            }
        }
    }

    if !is_infinity && magnification.is_none() {
        if let (Some(dist_m), Some(fl_mm)) = (input.focus_distance_m, input.focal_length_mm) {
            if let Some(est_m) = estimate_magnification_from_focus_distance_for_vendor(
                input.vendor,
                dist_m,
                fl_mm,
                input.lens_model,
            ) {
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
    let pitch_um = input
        .sensor_pixel_pitch_um
        .filter(|p| p.is_finite() && *p > 0.0)
        .or_else(|| pixel_pitch_um(sensor_width_mm, input.image_width_px));
    let airy_um = airy_disk_um(effective_f_number);
    let airy_px = pitch_um.map(|p| airy_um / p);
    let sharpness_100pct = airy_px.map(sharpness_band_100pct);
    let body_thresholds = pitch_um.map(body_thresholds_100pct);
    let sharpness_4k = sharpness_band_4k(effective_f_number, sensor_width_mm);
    let sharpness_phone = sharpness_band_phone(effective_f_number, sensor_width_mm);

    let equiv_35mm_focal_length_mm =
        equiv_35mm_focal_length(input.focal_length_mm, input.focal_length_35mm, sensor_width_mm);
    let prelim_category = classify_lens(
        input.vendor,
        input.lens_model,
        input.focal_length_mm,
        equiv_35mm_focal_length_mm,
        magnification,
        WetLensDiopter::None,
    );
    let active_wet_lens = if prelim_category.is_wide()
        || (input.port.is_some() && !prelim_category.is_macro())
    {
        WetLensDiopter::None
    } else {
        input.wet_lens
    };

    let d_diopter = active_wet_lens.diopters();
    let (effective_is_infinity, display_focus_distance_m, effective_mag) = if d_diopter > 0.0 {
        let display_dist = if is_infinity {
            Some((1.0 / d_diopter) as f32)
        } else if let Some(dl_f32) = input.focus_distance_m.filter(|d| d.is_finite() && *d > 0.0) {
            let dl = f64::from(dl_f32);
            Some((1.0 / (d_diopter + 1.0 / dl)) as f32)
        } else {
            Some((1.0 / d_diopter) as f32)
        };
        let eff_m = if let Some(fl_mm) = input.focal_length_mm.filter(|v| v.is_finite() && *v > 0.0)
        {
            Some(magnification.unwrap_or(0.0) + (fl_mm / 1000.0) * d_diopter)
        } else {
            magnification
        };
        (false, display_dist, eff_m)
    } else {
        let display_dist = if is_infinity {
            None
        } else {
            input.focus_distance_m
        };
        (is_infinity, display_dist, magnification)
    };

    let lens_category = classify_lens(
        input.vendor,
        input.lens_model,
        input.focal_length_mm,
        equiv_35mm_focal_length_mm,
        effective_mag,
        active_wet_lens,
    );

    let dof_medium = if lens_category.is_macro() {
        input.medium
    } else {
        match input.port {
            Some(OpticalPort::Air) => Medium::Air,
            Some(_) => Medium::Underwater,
            None => input.medium,
        }
    };

    let (shot_balanced_dof_mm, standard_dof) = if let Some(m) =
        effective_mag.filter(|&m| !effective_is_infinity && m.is_finite() && m > 0.0)
    {
        if m >= MACRO_VERDICT_MIN_MAGNIFICATION {
            let shot_dof = balanced_dof_mm(effective_f_number, m, dof_medium);
            (Some(shot_dof), None)
        } else {
            let std_dof = input.focal_length_mm.and_then(|fl| {
                standard_coc_dof(effective_f_number, m, fl, sensor_width_mm, dof_medium)
            });
            (None, std_dof)
        }
    } else {
        (None, None)
    };

    let nominal_f_number = input.f_number.filter(|v| v.is_finite() && *v > 0.0);
    let selected_port = input.port.unwrap_or(match input.medium {
        Medium::Air => OpticalPort::Air,
        Medium::Underwater => OpticalPort::Auto,
    });
    let wide_dof = if !lens_category.is_macro() {
        input.focal_length_mm.and_then(|fl| {
            compute_wide_dof(
                input.vendor,
                input.model,
                input.lens_model,
                lens_category,
                fl,
                nominal_f_number.unwrap_or(effective_f_number),
                sensor_width_mm,
                input.focus_distance_m,
                is_infinity,
                selected_port,
            )
        })
    } else {
        None
    };

    Some(OpticsReport {
        nominal_f_number,
        effective_f_number,
        effective_source,
        magnification,
        effective_magnification: effective_mag,
        magnification_source,
        is_infinity: effective_is_infinity,
        focus_distance_m: display_focus_distance_m,
        sensor_width_mm,
        pixel_pitch_um: pitch_um,
        airy_disk_um: airy_um,
        airy_disk_px: airy_px,
        sharpness_100pct,
        sharpness_4k,
        sharpness_phone,
        body_thresholds,
        shot_balanced_dof_mm,
        standard_dof,
        lens_category,
        equiv_35mm_focal_length_mm,
        wide_dof,
        lens_position_abs: input.nikon_lens_position_abs,
        focus_distance_range_width: input.nikon_focus_distance_range_width,
    })
}

fn build_exif_optics_input<'a>(
    exif: &'a NikonExifSummary,
    image_width_px: usize,
    medium: Medium,
    wet_lens: WetLensDiopter,
    port: Option<OpticalPort>,
) -> OpticsInput<'a> {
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
    OpticsInput {
        vendor: exif.vendor,
        model: exif.camera_model.as_deref(),
        lens_model: exif.lens_model.as_deref(),
        f_number: exif.f_number,
        sony_f_number_2: exif.sony_f_number_2,
        focal_length_mm: exif.focal_length_mm,
        focal_length_35mm: exif.focal_length_35mm,
        sony_focus_position2: exif.sony_focus_position2,
        focus_distance_m: exif.focus_distance_m,
        is_infinity: exif.is_infinity,
        image_width_px: resolved_w,
        image_height_px: resolved_h,
        focal_plane_diagonal_mm: exif.focal_plane_diagonal_mm,
        focal_plane_x_res_ppmm: exif.focal_plane_x_res_ppmm,
        sensor_pixel_pitch_um: exif.sensor_pixel_pitch_um,
        olympus_effective_aperture_ratio: exif.olympus_effective_aperture_ratio,
        nikon_effective_max_aperture: exif.nikon_effective_max_aperture,
        nikon_nominal_max_aperture: exif.nikon_nominal_max_aperture,
        nikon_lens_position_abs: exif.nikon_lens_position_abs,
        nikon_focus_distance_range_width: exif.nikon_focus_distance_range_width,
        medium,
        wet_lens,
        port,
    }
}

/// Convenience wrapper building [`OpticsInput`] from [`NikonExifSummary`] with an explicit [`OpticalPort`].
pub fn analyze_optics_from_exif_with_port(
    exif: &NikonExifSummary,
    image_width_px: usize,
    wet_lens: WetLensDiopter,
    port: OpticalPort,
) -> Option<OpticsReport> {
    let input = build_exif_optics_input(exif, image_width_px, Medium::Underwater, wet_lens, Some(port));
    analyze_optics(&input)
}

/// Convenience wrapper building [`OpticsInput`] from [`NikonExifSummary`] with an optional wet lens.
pub fn analyze_optics_from_exif_with_wet_lens(
    exif: &NikonExifSummary,
    image_width_px: usize,
    medium: Medium,
    wet_lens: WetLensDiopter,
) -> Option<OpticsReport> {
    let input = build_exif_optics_input(exif, image_width_px, medium, wet_lens, None);
    analyze_optics(&input)
}

/// Convenience wrapper building [`OpticsInput`] from [`NikonExifSummary`].
pub fn analyze_optics_from_exif(
    exif: &NikonExifSummary,
    image_width_px: usize,
    medium: Medium,
) -> Option<OpticsReport> {
    analyze_optics_from_exif_with_wet_lens(exif, image_width_px, medium, WetLensDiopter::None)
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
            nikon_effective_max_aperture: None,
            nikon_nominal_max_aperture: None,
            nikon_lens_position_abs: None,
            nikon_focus_distance_range_width: None,
            is_infinity: false,
            sensor_pixel_pitch_um: None,
            medium: Medium::Underwater,
            wet_lens: WetLensDiopter::None,
            port: None,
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
            nikon_effective_max_aperture: None,
            nikon_nominal_max_aperture: None,
            nikon_lens_position_abs: None,
            nikon_focus_distance_range_width: None,
            is_infinity: false,
            sensor_pixel_pitch_um: None,
            medium: Medium::Underwater,
            wet_lens: WetLensDiopter::None,
            port: None,
        })
        .expect("z8 f16");
        assert_eq!(report_f16.sharpness_100pct, Some(SharpnessBand::Soft));
        assert_eq!(report_f16.sharpness_4k, SharpnessBand::SlightSoftening);
        assert_eq!(report_f16.sharpness_phone, SharpnessBand::Clear);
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
            nikon_effective_max_aperture: None,
            nikon_nominal_max_aperture: None,
            nikon_lens_position_abs: None,
            nikon_focus_distance_range_width: None,
            is_infinity: false,
            sensor_pixel_pitch_um: None,
            medium: Medium::Underwater,
            wet_lens: WetLensDiopter::None,
            port: None,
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
            nikon_effective_max_aperture: None,
            nikon_nominal_max_aperture: None,
            nikon_lens_position_abs: None,
            nikon_focus_distance_range_width: None,
            is_infinity: false,
            sensor_pixel_pitch_um: None,
            medium: Medium::Underwater,
            wet_lens: WetLensDiopter::None,
            port: None,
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
            nikon_effective_max_aperture: None,
            nikon_nominal_max_aperture: None,
            nikon_lens_position_abs: None,
            nikon_focus_distance_range_width: None,
            is_infinity: false,
            sensor_pixel_pitch_um: None,
            medium: Medium::Underwater,
            wet_lens: WetLensDiopter::None,
            port: None,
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
            nikon_effective_max_aperture: None,
            nikon_nominal_max_aperture: None,
            nikon_lens_position_abs: None,
            nikon_focus_distance_range_width: None,
            is_infinity: false,
            sensor_pixel_pitch_um: None,
            medium: Medium::Underwater,
            wet_lens: WetLensDiopter::None,
            port: None,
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
            nikon_effective_max_aperture: None,
            nikon_nominal_max_aperture: None,
            nikon_lens_position_abs: None,
            nikon_focus_distance_range_width: None,
            is_infinity: false,
            sensor_pixel_pitch_um: None,
            medium: Medium::Air,
            wet_lens: WetLensDiopter::None,
            port: None,
        })
        .unwrap();
        assert!(inf.is_infinity);
        assert_eq!(inf.magnification, None);
        assert_eq!(inf.focus_distance_m, None);
        assert_eq!(inf.shot_balanced_dof_mm, None);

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
            nikon_effective_max_aperture: None,
            nikon_nominal_max_aperture: None,
            nikon_lens_position_abs: None,
            nikon_focus_distance_range_width: None,
            is_infinity: false,
            sensor_pixel_pitch_um: None,
            medium: Medium::Underwater,
            wet_lens: WetLensDiopter::None,
            port: None,
        })
        .unwrap();
        assert_eq!(
            est.effective_source,
            EffectiveApertureSource::EstimatedFromMagnification
        );
        assert!((est.sensor_width_mm - 23.5).abs() < 0.01);
        let expected_apsc_m = 2.0_f64.powf(5.0 - 109.0 / 16.0) / 1.5;
        assert!((est.magnification.unwrap() - expected_apsc_m).abs() < 1e-6);
        assert!((est.magnification.unwrap() - 0.190).abs() < 0.002);
        assert!((est.effective_f_number - 4.0 * (1.0 + est.magnification.unwrap())).abs() < 1e-6);

        // Explicit fl=90, fl35=135 on APS-C ILCE-6700 yields the same 1.5x crop-scaled magnification
        let est_explicit = analyze_optics(&OpticsInput {
            vendor: Vendor::Sony,
            model: Some("ILCE-6700"),
            f_number: Some(4.0),
            sony_f_number_2: None,
            focal_length_mm: Some(90.0),
            focal_length_35mm: Some(135.0),
            sony_focus_position2: Some(109),
            focus_distance_m: None,
            image_width_px: 6192,
            image_height_px: None,
            focal_plane_diagonal_mm: None,
            focal_plane_x_res_ppmm: None,
            lens_model: None,
            olympus_effective_aperture_ratio: None,
            nikon_effective_max_aperture: None,
            nikon_nominal_max_aperture: None,
            nikon_lens_position_abs: None,
            nikon_focus_distance_range_width: None,
            is_infinity: false,
            sensor_pixel_pitch_um: None,
            medium: Medium::Underwater,
            wet_lens: WetLensDiopter::None,
            port: None,
        })
        .unwrap();
        assert!((est_explicit.magnification.unwrap() - expected_apsc_m).abs() < 1e-6);

        // Full-frame ILCE-7RM5 with fp=109 remains unscaled (~0.285)
        let ff_7rm5 = analyze_optics(&OpticsInput {
            vendor: Vendor::Sony,
            model: Some("ILCE-7RM5"),
            f_number: Some(4.0),
            sony_f_number_2: Some(5.16),
            focal_length_mm: Some(90.0),
            focal_length_35mm: Some(90.0),
            sony_focus_position2: Some(109),
            focus_distance_m: None,
            image_width_px: 9504,
            image_height_px: None,
            focal_plane_diagonal_mm: None,
            focal_plane_x_res_ppmm: None,
            lens_model: None,
            olympus_effective_aperture_ratio: None,
            nikon_effective_max_aperture: None,
            nikon_nominal_max_aperture: None,
            nikon_lens_position_abs: None,
            nikon_focus_distance_range_width: None,
            is_infinity: false,
            sensor_pixel_pitch_um: None,
            medium: Medium::Underwater,
            wet_lens: WetLensDiopter::None,
            port: None,
        })
        .unwrap();
        assert!((ff_7rm5.magnification.unwrap() - 0.285).abs() < 0.002);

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
        }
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
        // Unlisted lens far beyond 4.5*f uses exact sensor-to-subject thin lens formula
        let m_far = estimate_magnification_from_focus_distance(1.0, 50.0, Some("Unknown 50mm"))
            .expect("far thin lens");
        assert!((m_far - (18.0 - 320.0_f64.sqrt()) * 0.5).abs() < 1e-9);

        let m_half = estimate_magnification_from_focus_distance(0.5, 100.0, Some("Unknown 100mm"))
            .expect("0.5m 100mm thin lens");
        assert!((m_half - (3.0 - 5.0_f64.sqrt()) * 0.5).abs() < 1e-9);
    }

    #[test]
    fn macro_lens_specs_match_real_exif_names() {
        assert!(lookup_macro_lens_spec(
            Vendor::Nikon,
            Some("AF-S VR Micro-Nikkor 105mm f/2.8G IF-ED"),
            Some(105.0),
        )
        .is_some());
        assert!(lookup_macro_lens_spec(
            Vendor::Canon,
            Some("RF100mm F2.8 L MACRO"),
            Some(100.0),
        )
        .is_some());
        assert!(lookup_macro_lens_spec(
            Vendor::Canon,
            Some("EF100mm f/2.8L Macro IS USM"),
            Some(100.0),
        )
        .is_some());
        assert!(lookup_macro_lens_spec(
            Vendor::Olympus,
            Some("M.ZUIKO DIGITAL ED 60mm F2.8 Macro"),
            Some(60.0),
        )
        .is_some());
        assert!(lookup_macro_lens_spec(
            Vendor::Nikon,
            Some("AF-S Micro NIKKOR 60mm f/2.8G ED"),
            Some(60.0),
        )
        .is_some());
    }

    #[test]
    fn nikon_z8_fx_sensor_width_35_9_and_pitch_priority() {
        let w = infer_sensor_width_mm_ex(
            Vendor::Nikon,
            Some(50.0),
            Some(50.0),
            Some("NIKON Z 8"),
            None,
            8256,
            Some(5504),
            None,
        );
        assert!((w - 35.9).abs() < 1e-6, "w={w}");
        let pitch = pixel_pitch_um(w, 8256).expect("pitch");
        assert!((pitch - 4.35).abs() < 0.01, "pitch={pitch}");

        // Explicit sensor_pixel_pitch_um takes priority over computed pitch
        let rep = analyze_optics(&OpticsInput {
            vendor: Vendor::Nikon,
            model: Some("NIKON Z 8"),
            lens_model: Some("NIKKOR Z MC 50mm f/2.8"),
            f_number: Some(8.0),
            sony_f_number_2: None,
            focal_length_mm: Some(50.0),
            focal_length_35mm: Some(50.0),
            sony_focus_position2: None,
            focus_distance_m: Some(1.0),
            is_infinity: false,
            image_width_px: 4128, // e.g. half-res preview width
            image_height_px: None,
            focal_plane_diagonal_mm: None,
            focal_plane_x_res_ppmm: None,
            sensor_pixel_pitch_um: Some(4.35),
            olympus_effective_aperture_ratio: None,
            nikon_effective_max_aperture: None,
            nikon_nominal_max_aperture: None,
            nikon_lens_position_abs: None,
            nikon_focus_distance_range_width: None,
            medium: Medium::Underwater,
            wet_lens: WetLensDiopter::None,
            port: None,
        })
        .expect("z8 pitch priority");
        assert!((rep.pixel_pitch_um.unwrap() - 4.35).abs() < 1e-6);
    }

    #[test]
    fn standard_coc_dof_finite_and_hyperfocal() {
        // Finite non-macro: f/8, m=0.1, fl=50mm, FF 36mm, Air -> CoC=0.03, k=0.24, ratio=0.0048
        // denom = 0.01 - 0.00002304 = 0.00997696 -> dof ≈ 48.11 mm
        let finite = standard_coc_dof(8.0, 0.1, 50.0, 36.0, Medium::Air).expect("finite");
        match finite {
            StandardDofResult::FiniteMm(mm) => {
                assert!((mm - 48.11).abs() < 0.2, "mm={mm}");
            }
            other => panic!("expected FiniteMm, got {other:?}"),
        }

        // Hyperfocal: f/16, m=0.005, fl=24mm, FF 36mm -> fl*m = 0.12 <= k = 0.48
        let hyper = standard_coc_dof(16.0, 0.005, 24.0, 36.0, Medium::Underwater).expect("hyper");
        assert_eq!(hyper, StandardDofResult::HyperfocalInfinity);
    }

    #[test]
    fn wet_lens_recalculates_distance_dof_while_preserving_native_mag_and_neff() {
        let base_input = OpticsInput {
            vendor: Vendor::Nikon,
            model: Some("NIKON Z 8"),
            lens_model: Some("NIKKOR Z MC 105mm f/2.8 VR S"),
            f_number: Some(11.0),
            sony_f_number_2: None,
            focal_length_mm: Some(105.0),
            focal_length_35mm: Some(105.0),
            sony_focus_position2: None,
            focus_distance_m: Some(1.0),
            is_infinity: false,
            image_width_px: 8256,
            image_height_px: Some(5504),
            focal_plane_diagonal_mm: None,
            focal_plane_x_res_ppmm: None,
            sensor_pixel_pitch_um: Some(4.35),
            olympus_effective_aperture_ratio: None,
            nikon_effective_max_aperture: None,
            nikon_nominal_max_aperture: None,
            nikon_lens_position_abs: None,
            nikon_focus_distance_range_width: None,
            medium: Medium::Underwater,
            wet_lens: WetLensDiopter::None,
            port: None,
        };
        let dry = analyze_optics(&base_input).expect("dry");
        let native_mag = dry.magnification.expect("native mag");
        assert_eq!(dry.effective_magnification, dry.magnification);
        assert!(native_mag < MACRO_VERDICT_MIN_MAGNIFICATION);
        assert!(dry.shot_balanced_dof_mm.is_none());
        assert!(dry.standard_dof.is_some());

        // With +10D wet lens:
        let mut plus10_input = base_input;
        plus10_input.wet_lens = WetLensDiopter::Plus10;
        let plus10 = analyze_optics(&plus10_input).expect("plus10");
        // Native magnification and effective aperture remain unchanged
        assert!((plus10.magnification.unwrap() - native_mag).abs() < 1e-9);
        assert!((plus10.effective_magnification.unwrap() - (native_mag + 0.105 * 10.0)).abs() < 1e-9);
        assert!((plus10.effective_f_number - dry.effective_f_number).abs() < 1e-9);
        // Working distance becomes 1 / (10 + 1/1.0) = 1/11 ≈ 0.0909 m
        assert!((plus10.focus_distance_m.unwrap() - (1.0 / 11.0) as f32).abs() < 1e-4);
        // Effective magnification = native_mag + 0.105 * 10 > 1.0 -> macro DoF active
        assert!(plus10.shot_balanced_dof_mm.is_some());
        assert!(plus10.standard_dof.is_none());

        // With +20D on infinity: working distance = 1/20 = 0.05 m, effective_mag = 0.105 * 20 = 2.1
        let mut plus20_inf = base_input;
        plus20_inf.is_infinity = true;
        plus20_inf.focus_distance_m = None;
        plus20_inf.wet_lens = WetLensDiopter::Plus20;
        let plus20 = analyze_optics(&plus20_inf).expect("plus20");
        assert!(!plus20.is_infinity);
        assert_eq!(plus20.magnification, None);
        assert!((plus20.effective_magnification.unwrap() - (0.105 * 20.0)).abs() < 1e-9);
        assert!((plus20.effective_f_number - 11.0).abs() < 1e-9);
        assert!((plus20.focus_distance_m.unwrap() - 0.05).abs() < 1e-4);
        assert!(plus20.shot_balanced_dof_mm.is_some());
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
            "_UMA1196.NEF",
            "_UMA2708.NEF",
            "PB090191.ORF",
            "DSC09047.ARW",
            "DSC01381.ARW",
            "5F1A6868.CR2",
        ];
        for name in cases {
            let p = base.join(name);
            if !p.exists() {
                continue;
            }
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
                "{name}: vendor={:?} model={:?} raw={}x{} pitch={:?} n_eff={:.2} ({:?}) m={:?} dist={:?} std_dof={:?} af_regions={} focus_mode={:?}",
                exif.vendor,
                exif.camera_model,
                raw.width,
                raw.height,
                report.pixel_pitch_um,
                report.effective_f_number,
                report.effective_source,
                report.magnification,
                report.focus_distance_m,
                report.standard_dof,
                exif.af_regions.len(),
                exif.focus_mode,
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
                    assert!((0.65..=0.70).contains(&m), "Z8 m={m}");
                    assert_eq!(
                        report.magnification_source,
                        Some(MagnificationSource::NikonEffectiveMaxAperture)
                    );
                    assert_eq!(report.lens_position_abs, Some(5235));
                    assert_eq!(report.focus_distance_range_width, Some(2));
                }
                "_UMA1196.NEF" => {
                    assert_eq!(exif.vendor, Vendor::Nikon);
                    let dist = report.focus_distance_m.expect("Z8 FTZ dist");
                    assert!((dist - 0.266).abs() < 0.01, "Z8 FTZ dist={dist}");
                    let m = report.magnification.expect("Z8 FTZ mag");
                    assert!((0.05..=0.08).contains(&m), "Z8 FTZ m={m}");
                    let report_air = analyze_optics_from_exif(&exif, img_w, Medium::Air)
                        .expect("_UMA1196.NEF air");
                    match (report.standard_dof, report_air.standard_dof) {
                        (
                            Some(StandardDofResult::FiniteMm(uw_mm)),
                            Some(StandardDofResult::FiniteMm(air_mm)),
                        ) => {
                            assert!(
                                ((uw_mm / air_mm) - WATER_REFRACTIVE_INDEX).abs() < 1e-6,
                                "uw_mm={uw_mm} air_mm={air_mm}"
                            );
                        }
                        other => panic!("expected finite underwater/air std_dof, got {other:?}"),
                    }
                }
                "_UMA2708.NEF" => {
                    assert_eq!(exif.vendor, Vendor::Nikon);
                    assert!(!report.is_infinity, "Z8 24-50mm at 7.37m must not be infinity");
                    let dist = report.focus_distance_m.expect("Z8 24-50mm dist");
                    assert!((dist - 7.37).abs() < 0.02, "Z8 24-50mm dist={dist}");
                    let m = report.magnification.expect("Z8 24-50mm mag");
                    assert!((0.005..=0.01).contains(&m), "Z8 24-50mm m={m}");
                    let report_air = analyze_optics_from_exif(&exif, img_w, Medium::Air)
                        .expect("_UMA2708.NEF air");
                    match (report.standard_dof, report_air.standard_dof) {
                        (
                            Some(StandardDofResult::FiniteMm(uw_mm)),
                            Some(StandardDofResult::FiniteMm(air_mm)),
                        ) => {
                            assert!(
                                ((uw_mm / air_mm) - WATER_REFRACTIVE_INDEX).abs() < 1e-6,
                                "uw_mm={uw_mm} air_mm={air_mm}"
                            );
                        }
                        other => panic!("expected finite underwater/air std_dof, got {other:?}"),
                    }
                }
                "DSC09047.ARW" | "DSC01381.ARW" => {
                    assert_eq!(exif.vendor, Vendor::Sony);
                    assert!(report.magnification.is_some());
                }
                _ => {}
            }
        }
    }

    #[test]
    fn output_diffraction_limits_scale_with_sensor_width() {
        let (ff_4k, ff_web) = output_diffraction_limits(35.9);
        assert!((ff_4k - 14.0).abs() < 1e-9);
        assert!((ff_web - 22.0).abs() < 1e-9);
        assert_eq!(sharpness_band_4k(ff_4k, 35.9), SharpnessBand::Clear);
        assert_eq!(sharpness_band_phone(ff_web, 35.9), SharpnessBand::Clear);

        let (m43_4k, m43_web) = output_diffraction_limits(17.3);
        assert!((m43_4k - 14.0 * 17.3 / 35.9).abs() < 1e-9);
        assert!((m43_web - 22.0 * 17.3 / 35.9).abs() < 1e-9);
        assert_eq!(
            sharpness_band_4k(m43_4k - 1e-6, 17.3),
            SharpnessBand::Clear
        );
        assert_eq!(
            sharpness_band_4k(m43_4k + 1e-3, 17.3),
            SharpnessBand::SlightSoftening
        );
        assert_eq!(
            sharpness_band_phone(m43_web - 1e-6, 17.3),
            SharpnessBand::Clear
        );
        assert_eq!(
            sharpness_band_phone(m43_web + 1e-3, 17.3),
            SharpnessBand::SlightSoftening
        );
    }

    #[test]
    fn classify_lens_handles_macro_fisheye_wide_and_standard() {
        // Known macro lens
        assert_eq!(
            classify_lens(
                Vendor::Nikon,
                Some("NIKKOR Z MC 105mm f/2.8 VR S"),
                Some(105.0),
                Some(105.0),
                Some(0.5),
                WetLensDiopter::None,
            ),
            LensCategory::Macro
        );

        // D300S 60mm no-model macro inferred from magnification >= 0.25
        let d300s_rep = analyze_optics(&OpticsInput {
            vendor: Vendor::Nikon,
            model: Some("NIKON D300S"),
            lens_model: None,
            f_number: Some(11.0),
            sony_f_number_2: None,
            focal_length_mm: Some(60.0),
            focal_length_35mm: Some(90.0),
            sony_focus_position2: None,
            focus_distance_m: Some(0.28),
            is_infinity: false,
            image_width_px: 4288,
            image_height_px: Some(2848),
            focal_plane_diagonal_mm: None,
            focal_plane_x_res_ppmm: None,
            sensor_pixel_pitch_um: None,
            olympus_effective_aperture_ratio: None,
            nikon_effective_max_aperture: None,
            nikon_nominal_max_aperture: None,
            nikon_lens_position_abs: None,
            nikon_focus_distance_range_width: None,
            medium: Medium::Underwater,
            wet_lens: WetLensDiopter::None,
            port: None,
        })
        .expect("d300s 60mm");
        assert_eq!(d300s_rep.lens_category, LensCategory::Macro);
        assert!(d300s_rep.wide_dof.is_none());

        // Nikon 8-15mm fisheye (even at MOD where mag ~0.34 >= 0.25)
        assert_eq!(
            classify_lens(
                Vendor::Nikon,
                Some("AF-S Fisheye NIKKOR 8-15mm f/3.5-4.5E ED"),
                Some(15.0),
                Some(15.0),
                Some(0.34),
                WetLensDiopter::None,
            ),
            LensCategory::Wide { is_fisheye: true }
        );

        // Sigma 15mm fisheye reported simply as "15mm"
        assert_eq!(
            classify_lens(
                Vendor::Canon,
                Some("15mm"),
                Some(15.0),
                Some(15.0),
                None,
                WetLensDiopter::None,
            ),
            LensCategory::Wide { is_fisheye: true }
        );

        // Nikon Z 14-30mm rectilinear wide (even at 30mm <= 35mm)
        assert_eq!(
            classify_lens(
                Vendor::Nikon,
                Some("NIKKOR Z 14-30mm f/4 S"),
                Some(30.0),
                Some(30.0),
                None,
                WetLensDiopter::None,
            ),
            LensCategory::Wide { is_fisheye: false }
        );

        // Nikon Z 24-50mm @ 50mm is Standard
        assert_eq!(
            classify_lens(
                Vendor::Nikon,
                Some("NIKKOR Z 24-50mm f/4-6.3"),
                Some(50.0),
                Some(50.0),
                Some(0.01),
                WetLensDiopter::None,
            ),
            LensCategory::Standard
        );
    }

    #[test]
    fn nikon_8_15_thick_lens_hh_prime_consistency_at_mod() {
        let rep = analyze_optics(&OpticsInput {
            vendor: Vendor::Nikon,
            model: Some("NIKON Z 8"),
            lens_model: Some("AF-S Fisheye NIKKOR 8-15mm f/3.5-4.5E ED"),
            f_number: Some(11.0),
            sony_f_number_2: None,
            focal_length_mm: Some(15.0),
            focal_length_35mm: Some(15.0),
            sony_focus_position2: None,
            focus_distance_m: Some(0.16),
            is_infinity: false,
            image_width_px: 8256,
            image_height_px: Some(5504),
            focal_plane_diagonal_mm: None,
            focal_plane_x_res_ppmm: None,
            sensor_pixel_pitch_um: None,
            olympus_effective_aperture_ratio: None,
            nikon_effective_max_aperture: None,
            nikon_nominal_max_aperture: None,
            nikon_lens_position_abs: None,
            nikon_focus_distance_range_width: None,
            medium: Medium::Air,
            wet_lens: WetLensDiopter::None,
            port: Some(OpticalPort::Air),
        })
        .expect("8-15 MOD air");
        let w = rep.wide_dof.expect("wide_dof");
        assert!(w.used_lens_table);
        match w.focus_distance {
            Some(WideFocusDistance::FiniteM(d)) => {
                assert!((d - 0.16).abs() < 1e-6, "focus_distance={d}");
            }
            other => panic!("expected FiniteM, got {other:?}"),
        }
        let near = w.near_m.expect("near");
        let far = w.far_m.expect("far");
        assert!(near < 0.16 && far > 0.16, "near={near} far={far}");
        // Verify thick-lens HH' = 80.8 mm gives m ~ 0.34 at MOD 0.16 m
        let d_eff: f64 = 160.0 - 80.8;
        let u = d_eff / 15.0 - 2.0;
        let m = 2.0 / (u + (u * u - 4.0).sqrt());
        assert!((m - 0.34).abs() < 0.01, "m={m}");
    }

    #[test]
    fn dome_port_dof_z8_8_15mm_across_domes_and_air() {
        let base = |port: OpticalPort| {
            analyze_optics(&OpticsInput {
                vendor: Vendor::Nikon,
                model: Some("NIKON Z 8"),
                lens_model: Some("AF-S Fisheye NIKKOR 8-15mm f/3.5-4.5E ED"),
                f_number: Some(11.0),
                sony_f_number_2: None,
                focal_length_mm: Some(15.0),
                focal_length_35mm: Some(15.0),
                sony_focus_position2: None,
                focus_distance_m: Some(0.266),
                is_infinity: false,
                image_width_px: 8256,
                image_height_px: Some(5504),
                focal_plane_diagonal_mm: None,
                focal_plane_x_res_ppmm: None,
                sensor_pixel_pitch_um: None,
                olympus_effective_aperture_ratio: None,
                nikon_effective_max_aperture: None,
                nikon_nominal_max_aperture: None,
                nikon_lens_position_abs: None,
                nikon_focus_distance_range_width: None,
                medium: Medium::Underwater,
                wet_lens: WetLensDiopter::None,
                port: Some(port),
            })
            .expect("z8 8-15")
            .wide_dof
            .expect("wide_dof")
        };

        let d100 = base(OpticalPort::Dome100mm);
        assert_eq!(d100.far_m, None, "100mm dome far should be infinity");
        assert!(d100.near_m.is_some());

        let d110 = base(OpticalPort::Dome110mm);
        let uw110 = match d110.focus_distance {
            Some(WideFocusDistance::FiniteM(uw)) => {
                assert!((uw - 0.394).abs() < 0.02, "110mm uw={uw}");
                uw
            }
            other => panic!("expected FiniteM, got {other:?}"),
        };
        let far110 = d110.far_m.expect("110mm far finite");
        assert!(far110 > 1.5, "110mm far={far110}");
        assert!(
            (0.45..=0.52).contains(&d110.hyperfocal_m),
            "110mm H={}",
            d110.hyperfocal_m
        );

        let d140 = base(OpticalPort::Dome140mm);
        let d230 = base(OpticalPort::Dome230mm);
        match (d140.focus_distance, d230.focus_distance) {
            (
                Some(WideFocusDistance::FiniteM(uw140)),
                Some(WideFocusDistance::FiniteM(uw230)),
            ) => {
                assert!(
                    uw110 > uw140 && uw140 > uw230 && uw230 > 0.0,
                    "uw110={uw110} uw140={uw140} uw230={uw230}"
                );
                assert!((uw140 - 0.214).abs() < 0.02, "140mm uw={uw140}");
                assert!((uw230 - 0.071).abs() < 0.02, "230mm uw={uw230}");
            }
            other => panic!("expected FiniteM for 140/230 domes, got {other:?}"),
        }

        assert!(
            d100.hyperfocal_m > d110.hyperfocal_m
                && d110.hyperfocal_m > d140.hyperfocal_m
                && d140.hyperfocal_m > d230.hyperfocal_m,
            "H order failed: 100={} 110={} 140={} 230={}",
            d100.hyperfocal_m,
            d110.hyperfocal_m,
            d140.hyperfocal_m,
            d230.hyperfocal_m
        );
        for (name, h) in [
            ("d100", d100.hyperfocal_m),
            ("d110", d110.hyperfocal_m),
            ("d140", d140.hyperfocal_m),
            ("d230", d230.hyperfocal_m),
        ] {
            assert!((0.38..=0.55).contains(&h), "{name} H={h}");
        }

        let air = base(OpticalPort::Air);
        assert_eq!(air.port, ResolvedPort::Air);
        match air.focus_distance {
            Some(WideFocusDistance::FiniteM(d)) => assert!((d - 0.266).abs() < 1e-4),
            other => panic!("expected Air FiniteM, got {other:?}"),
        }
    }

    #[test]
    fn wwl_c_wide_dof_scales_by_n_times_m_squared() {
        let make = |port: OpticalPort, focus_distance_m: Option<f32>, is_infinity: bool| {
            analyze_optics(&OpticsInput {
                vendor: Vendor::Nikon,
                model: Some("NIKON Z 8"),
                lens_model: Some("NIKKOR Z 24-50mm f/4-6.3"),
                f_number: Some(11.0),
                sony_f_number_2: None,
                focal_length_mm: Some(24.0),
                focal_length_35mm: Some(24.0),
                sony_focus_position2: None,
                focus_distance_m,
                is_infinity,
                image_width_px: 8256,
                image_height_px: Some(5504),
                focal_plane_diagonal_mm: None,
                focal_plane_x_res_ppmm: None,
                sensor_pixel_pitch_um: None,
                olympus_effective_aperture_ratio: None,
                nikon_effective_max_aperture: None,
                nikon_nominal_max_aperture: None,
                nikon_lens_position_abs: None,
                nikon_focus_distance_range_width: None,
                medium: Medium::Underwater,
                wet_lens: WetLensDiopter::None,
                port: Some(port),
            })
            .expect("report")
            .wide_dof
            .expect("wide_dof")
        };

        let air = make(OpticalPort::Air, Some(1.0), false);
        let wwl = make(OpticalPort::WwlC, Some(1.0), false);
        let scale = WATER_REFRACTIVE_INDEX * WWL_C_MAGNIFICATION * WWL_C_MAGNIFICATION;
        assert_eq!(wwl.port, ResolvedPort::WwlC);
        assert_eq!(wwl.virtual_image_sensor_m, Some(1.0));
        match wwl.focus_distance {
            Some(WideFocusDistance::FiniteM(d)) => assert!((d - scale).abs() < 1e-5),
            other => panic!("expected WWL-C FiniteM, got {other:?}"),
        }
        assert!((wwl.hyperfocal_m - air.hyperfocal_m * scale).abs() < 1e-5);
        assert!((wwl.near_m.unwrap() - air.near_m.unwrap() * scale).abs() < 1e-5);
        assert!((wwl.far_m.unwrap() - air.far_m.unwrap() * scale).abs() < 1e-5);

        let wwl_inf = make(OpticalPort::WwlC, None, true);
        assert_eq!(wwl_inf.focus_distance, Some(WideFocusDistance::Infinity));
        assert_eq!(wwl_inf.far_m, None);
        assert!((wwl_inf.near_m.unwrap() - wwl.hyperfocal_m).abs() < 1e-5);
    }

    #[test]
    fn dome_past_infinity_and_inside_dome_edge_cases() {
        let past_inf = analyze_optics(&OpticsInput {
            vendor: Vendor::Nikon,
            model: Some("NIKON Z 8"),
            lens_model: Some("AF-S Fisheye NIKKOR 8-15mm f/3.5-4.5E ED"),
            f_number: Some(11.0),
            sony_f_number_2: None,
            focal_length_mm: Some(15.0),
            focal_length_35mm: Some(15.0),
            sony_focus_position2: None,
            focus_distance_m: Some(2.0),
            is_infinity: false,
            image_width_px: 8256,
            image_height_px: Some(5504),
            focal_plane_diagonal_mm: None,
            focal_plane_x_res_ppmm: None,
            sensor_pixel_pitch_um: None,
            olympus_effective_aperture_ratio: None,
            nikon_effective_max_aperture: None,
            nikon_nominal_max_aperture: None,
            nikon_lens_position_abs: None,
            nikon_focus_distance_range_width: None,
            medium: Medium::Underwater,
            wet_lens: WetLensDiopter::None,
            port: Some(OpticalPort::Dome110mm),
        })
        .expect("past inf")
        .wide_dof
        .expect("wide_dof");
        assert_eq!(
            past_inf.focus_distance,
            Some(WideFocusDistance::PastDomeInfinity)
        );
        assert_eq!(past_inf.far_m, None);

        let inside = analyze_optics(&OpticsInput {
            vendor: Vendor::Nikon,
            model: Some("NIKON Z 8"),
            lens_model: Some("AF-S Fisheye NIKKOR 8-15mm f/3.5-4.5E ED"),
            f_number: Some(11.0),
            sony_f_number_2: None,
            focal_length_mm: Some(15.0),
            focal_length_35mm: Some(15.0),
            sony_focus_position2: None,
            focus_distance_m: Some(0.16),
            is_infinity: false,
            image_width_px: 8256,
            image_height_px: Some(5504),
            focal_plane_diagonal_mm: None,
            focal_plane_x_res_ppmm: None,
            sensor_pixel_pitch_um: None,
            olympus_effective_aperture_ratio: None,
            nikon_effective_max_aperture: None,
            nikon_nominal_max_aperture: None,
            nikon_lens_position_abs: None,
            nikon_focus_distance_range_width: None,
            medium: Medium::Underwater,
            wet_lens: WetLensDiopter::None,
            port: Some(OpticalPort::Dome230mm),
        })
        .expect("inside dome")
        .wide_dof
        .expect("wide_dof");
        assert_eq!(inside.focus_distance, Some(WideFocusDistance::InsideDome));
        assert_eq!(inside.near_m, None);
        assert_eq!(inside.far_m, None);
    }

    #[test]
    fn missing_focus_distance_still_computes_hyperfocal_and_ignores_wet_lens_on_wide() {
        let exif = NikonExifSummary {
            vendor: Vendor::Canon,
            camera_model: Some("Canon EOS 5D Mark IV".to_owned()),
            lens_model: Some("15mm".to_owned()),
            f_number: Some(8.0),
            focal_length_mm: Some(15.0),
            focus_distance_m: None,
            image_dims_exif: Some((6720, 4480)),
            ..Default::default()
        };

        let rep = analyze_optics_from_exif_with_port(
            &exif,
            6720,
            WetLensDiopter::Plus10,
            OpticalPort::Auto,
        )
        .expect("canon 15mm");
        assert_eq!(rep.lens_category, LensCategory::Wide { is_fisheye: true });
        assert_eq!(rep.effective_magnification, None);
        let w = rep.wide_dof.expect("wide_dof");
        assert_eq!(w.port, ResolvedPort::Dome { diameter_mm: 110.0 });
        assert!(w.is_auto_port);
        assert_eq!(w.focus_distance, None);
        assert_eq!(w.near_m, None);
        assert_eq!(w.far_m, None);
        assert!(w.hyperfocal_m > 0.1 && w.hyperfocal_m < 2.0, "H={}", w.hyperfocal_m);
    }

    #[test]
    fn standard_85mm_in_dome100mm_returns_none_wide_dof() {
        let rep = analyze_optics(&OpticsInput {
            vendor: Vendor::Nikon,
            model: Some("NIKON Z 8"),
            lens_model: Some("NIKKOR Z 85mm f/1.8 S"),
            f_number: Some(8.0),
            sony_f_number_2: None,
            focal_length_mm: Some(85.0),
            focal_length_35mm: Some(85.0),
            sony_focus_position2: None,
            focus_distance_m: Some(1.0),
            is_infinity: false,
            image_width_px: 8256,
            image_height_px: Some(5504),
            focal_plane_diagonal_mm: None,
            focal_plane_x_res_ppmm: None,
            sensor_pixel_pitch_um: None,
            olympus_effective_aperture_ratio: None,
            nikon_effective_max_aperture: None,
            nikon_nominal_max_aperture: None,
            nikon_lens_position_abs: None,
            nikon_focus_distance_range_width: None,
            medium: Medium::Underwater,
            wet_lens: WetLensDiopter::None,
            port: Some(OpticalPort::Dome100mm),
        })
        .expect("z8 85mm");
        assert_eq!(rep.lens_category, LensCategory::Standard);
        assert_eq!(rep.wide_dof, None);
    }

    #[test]
    fn macro_shot_with_air_port_preserves_underwater_dof() {
        let exif = NikonExifSummary {
            vendor: Vendor::Nikon,
            camera_model: Some("NIKON Z 8".to_owned()),
            lens_model: Some("NIKKOR Z MC 105mm f/2.8 VR S".to_owned()),
            f_number: Some(16.0),
            focal_length_mm: Some(105.0),
            focal_length_35mm: Some(105.0),
            focus_distance_m: Some(0.29),
            image_dims_exif: Some((8256, 5504)),
            ..Default::default()
        };

        let with_air_port = analyze_optics_from_exif_with_port(
            &exif,
            8256,
            WetLensDiopter::None,
            OpticalPort::Air,
        )
        .expect("macro with air port");
        let uw_ref = analyze_optics_from_exif(&exif, 8256, Medium::Underwater)
            .expect("macro underwater ref");
        let air_ref =
            analyze_optics_from_exif(&exif, 8256, Medium::Air).expect("macro air ref");

        assert_eq!(with_air_port.lens_category, LensCategory::Macro);
        assert_eq!(with_air_port.wide_dof, None);
        let dof_air_port = with_air_port
            .shot_balanced_dof_mm
            .expect("macro shot_balanced_dof_mm");
        let dof_uw = uw_ref
            .shot_balanced_dof_mm
            .expect("uw ref shot_balanced_dof_mm");
        let dof_air = air_ref
            .shot_balanced_dof_mm
            .expect("air ref shot_balanced_dof_mm");
        assert!((dof_air_port - dof_uw).abs() < 1e-6);
        assert!((dof_uw / dof_air - WATER_REFRACTIVE_INDEX).abs() < 1e-4);
    }

    #[test]
    fn standard_50mm_stays_standard_with_session_plus10_wet_lens() {
        let exif = NikonExifSummary {
            vendor: Vendor::Nikon,
            camera_model: Some("NIKON Z 8".to_owned()),
            lens_model: Some("NIKKOR Z 24-50mm f/4-6.3".to_owned()),
            f_number: Some(6.3),
            focal_length_mm: Some(50.0),
            focal_length_35mm: Some(50.0),
            focus_distance_m: Some(7.37),
            image_dims_exif: Some((8256, 5504)),
            ..Default::default()
        };

        let rep = analyze_optics_from_exif_with_port(
            &exif,
            8256,
            WetLensDiopter::Plus10,
            OpticalPort::Auto,
        )
        .expect("standard 50mm");
        assert_eq!(rep.lens_category, LensCategory::Standard);
        let w = rep.wide_dof.expect("wide_dof");
        assert_eq!(w.port, ResolvedPort::FlatUnderwater);
    }

    fn z8_macro_input<'a>(
        lens_model: &'a str,
        focal_length_mm: f64,
        f_number: f64,
        focus_distance_m: f32,
    ) -> OpticsInput<'a> {
        OpticsInput {
            vendor: Vendor::Nikon,
            model: Some("NIKON Z 8"),
            lens_model: Some(lens_model),
            f_number: Some(f_number),
            sony_f_number_2: None,
            focal_length_mm: Some(focal_length_mm),
            focal_length_35mm: Some(focal_length_mm as f32),
            sony_focus_position2: None,
            focus_distance_m: Some(focus_distance_m),
            is_infinity: false,
            image_width_px: 8256,
            image_height_px: Some(5504),
            focal_plane_diagonal_mm: None,
            focal_plane_x_res_ppmm: None,
            sensor_pixel_pitch_um: None,
            olympus_effective_aperture_ratio: None,
            nikon_effective_max_aperture: None,
            nikon_nominal_max_aperture: None,
            nikon_lens_position_abs: None,
            nikon_focus_distance_range_width: None,
            medium: Medium::Air,
            wet_lens: WetLensDiopter::None,
            port: None,
        }
    }

    #[test]
    fn nikon_effective_max_aperture_z_mc50_beats_distance_estimate() {
        let lens = "NIKKOR Z MC 50mm f/2.8";
        let legacy = analyze_optics(&z8_macro_input(lens, 50.0, 14.0, 0.1944)).expect("legacy");
        assert_eq!(
            legacy.magnification_source,
            Some(MagnificationSource::EstimatedFromFocusDistance)
        );
        let legacy_m = legacy.magnification.expect("legacy m");
        assert!((0.5..0.6).contains(&legacy_m), "legacy_m={legacy_m}");

        let rep = analyze_optics(&OpticsInput {
            nikon_effective_max_aperture: Some(4.6886),
            nikon_nominal_max_aperture: Some(2.8),
            nikon_lens_position_abs: Some(5235),
            nikon_focus_distance_range_width: Some(2),
            ..z8_macro_input(lens, 50.0, 14.0, 0.1944)
        })
        .expect("z8 mc50");
        assert_eq!(
            rep.magnification_source,
            Some(MagnificationSource::NikonEffectiveMaxAperture)
        );
        let m = rep.magnification.expect("m");
        assert!((m - 0.6745).abs() < 0.001, "m={m}");
        assert_eq!(rep.effective_magnification, rep.magnification);
        assert!(m > legacy_m);
        assert_eq!(rep.lens_category, LensCategory::Macro);
        assert_eq!(rep.effective_source, EffectiveApertureSource::NikonExif);
        assert_eq!(rep.effective_f_number, 14.0);
        assert_eq!(rep.lens_position_abs, Some(5235));
        assert_eq!(rep.focus_distance_range_width, Some(2));
        assert_eq!(rep.focus_distance_m, Some(0.1944));

        // Larger magnification => tighter diffraction-balanced DoF.
        let dof_new = rep.shot_balanced_dof_mm.expect("new dof");
        let dof_old = legacy.shot_balanced_dof_mm.expect("old dof");
        assert!(dof_new < dof_old, "new={dof_new} old={dof_old}");
        let expected = balanced_dof_mm(14.0, m, Medium::Air);
        assert!((dof_new - expected).abs() < 1e-9);
        assert!(rep.standard_dof.is_none());
    }

    #[test]
    fn nikon_effective_max_aperture_z_mc105_reaches_one_to_one() {
        let rep = analyze_optics(&OpticsInput {
            nikon_effective_max_aperture: Some(4.49),
            nikon_nominal_max_aperture: Some(2.828),
            ..z8_macro_input("NIKKOR Z MC 105mm f/2.8 VR S", 105.0, 16.0, 0.29)
        })
        .expect("z8 mc105");
        assert_eq!(
            rep.magnification_source,
            Some(MagnificationSource::NikonEffectiveMaxAperture)
        );
        let m = rep.magnification.expect("m");
        assert!((m - 1.0).abs() < 0.01, "m={m}");
    }

    #[test]
    fn nikon_effective_max_aperture_far_distance_falls_back_to_distance_estimate() {
        // ratio = 2.85 / 2.8 ≈ 1.018 <= 1.03 => bellows extension untrusted
        let rep = analyze_optics(&OpticsInput {
            nikon_effective_max_aperture: Some(2.85),
            nikon_nominal_max_aperture: Some(2.8),
            ..z8_macro_input("NIKKOR Z MC 50mm f/2.8", 50.0, 8.0, 0.3)
        })
        .expect("far");
        assert_eq!(
            rep.magnification_source,
            Some(MagnificationSource::EstimatedFromFocusDistance)
        );
        assert!(rep.magnification.is_some());
    }

    #[test]
    fn nikon_effective_max_aperture_ignored_at_infinity() {
        let rep = analyze_optics(&OpticsInput {
            nikon_effective_max_aperture: Some(4.6886),
            nikon_nominal_max_aperture: Some(2.8),
            is_infinity: true,
            focus_distance_m: None,
            ..z8_macro_input("NIKKOR Z MC 50mm f/2.8", 50.0, 8.0, 1.0)
        })
        .expect("infinity");
        assert!(rep.is_infinity);
        assert_eq!(rep.magnification, None);
        assert_eq!(rep.magnification_source, None);
        assert_eq!(rep.effective_magnification, None);
        assert_eq!(rep.shot_balanced_dof_mm, None);
    }

    #[test]
    fn nikon_effective_max_aperture_requires_nikon_vendor_and_both_apertures() {
        let lens = "NIKKOR Z MC 50mm f/2.8";
        let only_eff = analyze_optics(&OpticsInput {
            nikon_effective_max_aperture: Some(4.6886),
            ..z8_macro_input(lens, 50.0, 14.0, 0.1944)
        })
        .expect("only eff");
        assert_eq!(
            only_eff.magnification_source,
            Some(MagnificationSource::EstimatedFromFocusDistance)
        );
        let only_nom = analyze_optics(&OpticsInput {
            nikon_nominal_max_aperture: Some(2.8),
            ..z8_macro_input(lens, 50.0, 14.0, 0.1944)
        })
        .expect("only nom");
        assert_eq!(
            only_nom.magnification_source,
            Some(MagnificationSource::EstimatedFromFocusDistance)
        );
        let canon = analyze_optics(&OpticsInput {
            vendor: Vendor::Canon,
            nikon_effective_max_aperture: Some(4.6886),
            nikon_nominal_max_aperture: Some(2.8),
            ..z8_macro_input(lens, 50.0, 14.0, 0.1944)
        })
        .expect("canon");
        assert_ne!(
            canon.magnification_source,
            Some(MagnificationSource::NikonEffectiveMaxAperture)
        );
    }

    #[test]
    fn nikon_magnification_helper_validates_inputs_and_clamps() {
        let mc50 = Some("NIKKOR Z MC 50mm f/2.8");
        let m = nikon_magnification_from_effective_max_aperture(4.6886, 2.8, Some(50.0), mc50)
            .expect("mc50");
        assert!((m - 0.6745).abs() < 0.001, "m={m}");

        // Invalid apertures
        for (eff, nom) in [
            (f32::NAN, 2.8),
            (4.0, f32::NAN),
            (f32::INFINITY, 2.8),
            (4.0, f32::INFINITY),
            (0.0, 2.8),
            (4.0, 0.0),
            (-1.0, 2.8),
            (4.0, -2.8),
        ] {
            assert_eq!(
                nikon_magnification_from_effective_max_aperture(eff, nom, Some(50.0), mc50),
                None,
                "eff={eff} nom={nom}"
            );
        }

        // Threshold: ratio must exceed 1.03
        assert_eq!(
            nikon_magnification_from_effective_max_aperture(2.8, 2.8, Some(50.0), mc50),
            None
        );
        assert_eq!(
            nikon_magnification_from_effective_max_aperture(2.85, 2.8, Some(50.0), mc50),
            None
        );
        assert!(nikon_magnification_from_effective_max_aperture(2.95, 2.8, Some(50.0), mc50)
            .is_some());
        // Eff smaller than nominal never yields magnification
        assert_eq!(
            nikon_magnification_from_effective_max_aperture(2.0, 2.8, Some(50.0), mc50),
            None
        );

        // Clamp to max_mag * 1.05
        let clamped =
            nikon_magnification_from_effective_max_aperture(20.0, 2.8, Some(50.0), mc50)
                .expect("clamped");
        assert!((clamped - 1.05).abs() < 1e-9, "clamped={clamped}");

        // Unknown lens, missing lens model, wrong focal length, non-Nikon lens
        assert_eq!(
            nikon_magnification_from_effective_max_aperture(4.6886, 2.8, Some(50.0), None),
            None
        );
        assert_eq!(
            nikon_magnification_from_effective_max_aperture(
                4.6886,
                2.8,
                Some(50.0),
                Some("NIKKOR Z 24-50mm f/4-6.3")
            ),
            None
        );
        assert_eq!(
            nikon_magnification_from_effective_max_aperture(4.6886, 2.8, Some(105.0), mc50),
            None
        );
        // Sony macro has no pupil_mag
        assert_eq!(
            nikon_magnification_from_effective_max_aperture(
                4.6886,
                2.8,
                Some(90.0),
                Some("FE 90mm F2.8 Macro G OSS")
            ),
            None
        );
    }

    #[test]
    fn nikon_magnification_helper_uses_per_lens_pupil_magnification() {
        // Z MC 105: p = 1.70
        let m105 = nikon_magnification_from_effective_max_aperture(
            4.49,
            2.828,
            Some(105.0),
            Some("NIKKOR Z MC 105mm f/2.8 VR S"),
        )
        .expect("z mc105");
        assert!((m105 - 1.70 * (4.49 / 2.828 - 1.0)).abs() < 1e-4);

        // AF-S VR Micro-Nikkor 105mm f/2.8G and AF-S Micro-Nikkor 60mm f/2.8G: p = 1.43
        let m_f105 = nikon_magnification_from_effective_max_aperture(
            4.0,
            2.8,
            Some(105.0),
            Some("AF-S VR Micro-Nikkor 105mm f/2.8G IF-ED"),
        )
        .expect("f105");
        assert!((m_f105 - 1.43 * (4.0 / 2.8 - 1.0)).abs() < 1e-4, "m={m_f105}");
        let m_f60 = nikon_magnification_from_effective_max_aperture(
            4.0,
            2.8,
            Some(60.0),
            Some("AF-S Micro Nikkor 60mm f/2.8G ED"),
        )
        .expect("f60");
        assert!((m_f60 - 1.43 * (4.0 / 2.8 - 1.0)).abs() < 1e-4, "m={m_f60}");
    }

    #[test]
    fn nikon_macro_specs_pupil_magnification_table() {
        let pupil = |name: &str, fl: f64| {
            lookup_macro_lens_spec(Vendor::Nikon, Some(name), Some(fl)).map(|s| s.pupil_mag)
        };
        assert_eq!(pupil("NIKKOR Z MC 50mm f/2.8", 50.0), Some(Some(1.0)));
        assert_eq!(pupil("NIKKOR Z MC 105mm f/2.8 VR S", 105.0), Some(Some(1.70)));
        assert_eq!(
            pupil("AF-S VR Micro-Nikkor 105mm f/2.8G IF-ED", 105.0),
            Some(Some(1.43))
        );
        assert_eq!(
            pupil("AF-S Micro Nikkor 60mm f/2.8G ED", 60.0),
            Some(Some(1.43))
        );
        for spec in MACRO_LENS_SPECS
            .iter()
            .filter(|s| s.vendor != Some(Vendor::Nikon))
        {
            assert_eq!(spec.pupil_mag, None);
        }
    }

    #[test]
    fn exif_wrapper_wires_nikon_z8_fields_into_optics_report() {
        let exif = NikonExifSummary {
            vendor: Vendor::Nikon,
            camera_model: Some("NIKON Z 8".to_owned()),
            lens_model: Some("NIKKOR Z MC 50mm f/2.8".to_owned()),
            f_number: Some(14.0),
            focal_length_mm: Some(50.0),
            focal_length_35mm: Some(50.0),
            focus_distance_m: Some(0.1944),
            nikon_effective_max_aperture: Some(4.6886),
            nikon_nominal_max_aperture: Some(2.8),
            nikon_lens_position_abs: Some(5235),
            nikon_focus_distance_range_width: Some(2),
            image_dims_exif: Some((8256, 5504)),
            ..Default::default()
        };
        for rep in [
            analyze_optics_from_exif(&exif, 8256, Medium::Air).expect("plain"),
            analyze_optics_from_exif_with_wet_lens(&exif, 8256, Medium::Air, WetLensDiopter::None)
                .expect("wet"),
            analyze_optics_from_exif_with_port(
                &exif,
                8256,
                WetLensDiopter::None,
                OpticalPort::Air,
            )
            .expect("port"),
        ] {
            assert_eq!(
                rep.magnification_source,
                Some(MagnificationSource::NikonEffectiveMaxAperture)
            );
            assert!((rep.magnification.expect("m") - 0.6745).abs() < 0.001);
            assert_eq!(rep.lens_position_abs, Some(5235));
            assert_eq!(rep.focus_distance_range_width, Some(2));
        }
    }
}
