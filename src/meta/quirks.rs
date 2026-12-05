//! Per-model behavior flags. Add new camera-specific behavior here, not as ad-hoc model checks at call sites. Metadata parsing is dispatched by data format version (see meta::nikon), not by model.

/// Camera manufacturer resolved from EXIF `Make`.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum Vendor {
    #[default]
    Other,
    Nikon,
    Sony,
    Canon,
    Olympus,
}

/// Resolves [`Vendor`] from a camera `make` string (case-insensitive).
pub fn vendor_from_make(make: &str) -> Vendor {
    let lower = make.to_ascii_lowercase();
    if lower.contains("nikon") {
        Vendor::Nikon
    } else if lower.contains("sony") {
        Vendor::Sony
    } else if lower.contains("canon") {
        Vendor::Canon
    } else if lower.contains("olympus") || lower.contains("om digital") {
        Vendor::Olympus
    } else {
        Vendor::Other
    }
}

/// Per-camera capability flags resolved from make and model strings.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub struct CameraCaps {
    pub vendor: Vendor,
    /// Apply the Nikon Z 8 / Z 9 `-1` LSB black-level histogram notch fix.
    pub black_level_notch_fix: bool,
    /// Camera uses lossless-compressed NEF output supported by the NEF writer.
    pub lossless_nef_writer: bool,
    /// Supports Nikon NX Studio Picture Control `.cube` LUT matching.
    pub picture_control_lut: bool,
    /// MakerNote records camera in-focus / out-of-focus result.
    pub has_camera_focus_result: bool,
    /// Supports vendor AF box / grid region decoding.
    pub af_regions: bool,
}

/// Returns [`CameraCaps`] for the resolved [`Vendor`] and camera `model` (case-insensitive).
pub fn caps_for_vendor_model(vendor: Vendor, model: &str) -> CameraCaps {
    let is_z8_z9 = is_nikon_z8_or_z9_for_vendor(vendor, model);
    CameraCaps {
        vendor,
        black_level_notch_fix: is_z8_z9,
        lossless_nef_writer: is_z8_z9,
        picture_control_lut: vendor == Vendor::Nikon,
        has_camera_focus_result: vendor == Vendor::Nikon,
        af_regions: matches!(
            vendor,
            Vendor::Nikon | Vendor::Sony | Vendor::Canon | Vendor::Olympus
        ),
    }
}

/// Returns [`CameraCaps`] for the given camera `make` and `model` (case-insensitive).
pub fn caps_for(make: &str, model: &str) -> CameraCaps {
    caps_for_vendor_model(vendor_from_make(make), model)
}

/// Per-camera behavioral flags resolved from make and model strings.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub struct CameraQuirks {
    /// Apply the Nikon Z 8 / Z 9 `-1` LSB black-level histogram notch fix.
    pub black_level_notch_fix: bool,
    /// Camera uses lossless-compressed NEF output supported by the NEF writer.
    pub lossless_nef_writer: bool,
}

/// Returns [`CameraQuirks`] for the given camera `make` and `model` (case-insensitive).
pub fn quirks_for(make: &str, model: &str) -> CameraQuirks {
    if is_nikon_z8_or_z9(make, model) {
        CameraQuirks {
            black_level_notch_fix: true,
            lossless_nef_writer: true,
        }
    } else {
        CameraQuirks::default()
    }
}

fn is_nikon_z8_or_z9_for_vendor(vendor: Vendor, model: &str) -> bool {
    if vendor != Vendor::Nikon {
        return false;
    }
    let upper = model.trim().to_ascii_uppercase();
    let normalized = upper.strip_prefix("NIKON ").unwrap_or(&upper).trim();
    matches!(normalized, "Z 8" | "Z8" | "Z 9" | "Z9")
}

fn is_nikon_z8_or_z9(make: &str, model: &str) -> bool {
    is_nikon_z8_or_z9_for_vendor(vendor_from_make(make), model)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn default_is_all_false() {
        let q = CameraQuirks::default();
        assert!(!q.black_level_notch_fix);
        assert!(!q.lossless_nef_writer);
    }

    #[test]
    fn z8_and_z9_enable_both_quirks() {
        let both = CameraQuirks {
            black_level_notch_fix: true,
            lossless_nef_writer: true,
        };
        assert_eq!(quirks_for("Nikon", "Z 8"), both);
        assert_eq!(quirks_for("Nikon", "Z 9"), both);
        assert_eq!(quirks_for("Nikon", "Z8"), both);
        assert_eq!(quirks_for("Nikon", "Z9"), both);
        assert_eq!(quirks_for("NIKON CORPORATION", "NIKON Z 8"), both);
        assert_eq!(quirks_for("NIKON CORPORATION", "NIKON Z 9"), both);
        assert_eq!(quirks_for("Nikon", "nikon z 9"), both);
    }

    #[test]
    fn d300s_and_other_cameras_are_all_false() {
        let none = CameraQuirks::default();
        assert_eq!(quirks_for("Nikon", "D300S"), none);
        assert_eq!(quirks_for("NIKON CORPORATION", "NIKON D300S"), none);
        assert_eq!(quirks_for("Nikon", "Z 80"), none);
        assert_eq!(quirks_for("Nikon", "Z 90"), none);
        assert_eq!(quirks_for("Nikon", "Z 6_2"), none);
        assert_eq!(quirks_for("Canon", "Z 8"), none);
        assert_eq!(quirks_for("Kodak", "EasyShare Z981"), none);
    }

    #[test]
    fn empty_strings_are_all_false() {
        let none = CameraQuirks::default();
        assert_eq!(quirks_for("", ""), none);
        assert_eq!(quirks_for("Nikon", ""), none);
        assert_eq!(quirks_for("", "Z 8"), none);
    }

    #[test]
    fn vendor_from_make_resolves_vendors() {
        assert_eq!(vendor_from_make("NIKON CORPORATION"), Vendor::Nikon);
        assert_eq!(vendor_from_make("Nikon"), Vendor::Nikon);
        assert_eq!(vendor_from_make("SONY"), Vendor::Sony);
        assert_eq!(vendor_from_make("Sony Corporation"), Vendor::Sony);
        assert_eq!(vendor_from_make("Canon"), Vendor::Canon);
        assert_eq!(vendor_from_make("OM Digital Solutions"), Vendor::Olympus);
        assert_eq!(vendor_from_make("OLYMPUS CORPORATION"), Vendor::Olympus);
        assert_eq!(vendor_from_make(""), Vendor::Other);
    }

    #[test]
    fn caps_for_models() {
        let z8 = caps_for("NIKON CORPORATION", "NIKON Z 8");
        assert_eq!(
            z8,
            CameraCaps {
                vendor: Vendor::Nikon,
                black_level_notch_fix: true,
                lossless_nef_writer: true,
                picture_control_lut: true,
                has_camera_focus_result: true,
                af_regions: true,
            }
        );

        let z9 = caps_for("Nikon", "Z9");
        assert_eq!(z9, z8);

        let d300s = caps_for("NIKON CORPORATION", "NIKON D300S");
        assert_eq!(
            d300s,
            CameraCaps {
                vendor: Vendor::Nikon,
                black_level_notch_fix: false,
                lossless_nef_writer: false,
                picture_control_lut: true,
                has_camera_focus_result: true,
                af_regions: true,
            }
        );

        let a7rv = caps_for("SONY", "ILCE-7RM5");
        assert_eq!(
            a7rv,
            CameraCaps {
                vendor: Vendor::Sony,
                black_level_notch_fix: false,
                lossless_nef_writer: false,
                picture_control_lut: false,
                has_camera_focus_result: false,
                af_regions: true,
            }
        );

        let a7s3 = caps_for("SONY", "ILCE-7SM3");
        assert_eq!(a7s3, a7rv);

        let canon = caps_for("Canon", "EOS R5");
        assert_eq!(
            canon,
            CameraCaps {
                vendor: Vendor::Canon,
                black_level_notch_fix: false,
                lossless_nef_writer: false,
                picture_control_lut: false,
                has_camera_focus_result: false,
                af_regions: true,
            }
        );

        let om = caps_for("OM Digital Solutions", "OM-1");
        assert_eq!(
            om,
            CameraCaps {
                vendor: Vendor::Olympus,
                black_level_notch_fix: false,
                lossless_nef_writer: false,
                picture_control_lut: false,
                has_camera_focus_result: false,
                af_regions: true,
            }
        );
    }

    #[test]
    fn caps_for_vendor_model_preserves_nikon_caps() {
        assert_eq!(
            caps_for_vendor_model(Vendor::Nikon, "NIKON Z 8"),
            CameraCaps {
                vendor: Vendor::Nikon,
                black_level_notch_fix: true,
                lossless_nef_writer: true,
                picture_control_lut: true,
                has_camera_focus_result: true,
                af_regions: true,
            }
        );

        assert_eq!(
            caps_for_vendor_model(Vendor::Nikon, "D300S"),
            CameraCaps {
                vendor: Vendor::Nikon,
                black_level_notch_fix: false,
                lossless_nef_writer: false,
                picture_control_lut: true,
                has_camera_focus_result: true,
                af_regions: true,
            }
        );

        assert_eq!(
            caps_for_vendor_model(Vendor::Other, "NIKON Z 8"),
            CameraCaps::default()
        );
    }
}
