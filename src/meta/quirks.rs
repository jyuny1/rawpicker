//! Per-model behavior flags. Add new camera-specific behavior here, not as ad-hoc model checks at call sites. Metadata parsing is dispatched by data format version (see meta::nikon), not by model.

/// Camera manufacturer resolved from EXIF `Make`.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Default)]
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

/// Autofocus hardware architecture class inferred from camera vendor and model.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum AfHardwareClass {
    DslrOvfGrid,
    MirrorlessHybrid,
    #[default]
    Unknown,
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
    /// Autofocus hardware class (DSLR OVF grid vs mirrorless hybrid PDAF).
    pub af_hardware_class: AfHardwareClass,
}

fn af_hardware_class_for_vendor_model(vendor: Vendor, model: &str) -> AfHardwareClass {
    let upper = model.trim().to_ascii_uppercase();
    if upper.is_empty() {
        return AfHardwareClass::Unknown;
    }
    match vendor {
        Vendor::Nikon => {
            let norm = upper.strip_prefix("NIKON ").unwrap_or(&upper).trim();
            if norm.starts_with("Z ")
                || norm.starts_with("Z_")
                || norm.starts_with("ZR")
                || norm.starts_with("ZF")
                || (norm.starts_with('Z') && norm.as_bytes().get(1).is_some_and(|b| b.is_ascii_digit()))
            {
                AfHardwareClass::MirrorlessHybrid
            } else if norm == "DF"
                || (norm.starts_with('D')
                    && norm.as_bytes().get(1).is_some_and(|b| b.is_ascii_digit()))
            {
                AfHardwareClass::DslrOvfGrid
            } else {
                AfHardwareClass::Unknown
            }
        }
        Vendor::Canon => {
            let norm = upper.strip_prefix("CANON ").unwrap_or(&upper).trim();
            let is_eos_r = norm.find("EOS R").is_some_and(|idx| {
                let after = &norm[idx + 5..];
                after.is_empty()
                    || after.starts_with(' ')
                    || after.starts_with('P')
                    || after.starts_with('A')
                    || after.as_bytes().first().is_some_and(|b| b.is_ascii_digit())
            });
            let is_eos_m = norm.find("EOS M").is_some_and(|idx| {
                let after = &norm[idx + 5..];
                after.is_empty()
                    || after.starts_with(' ')
                    || after.as_bytes().first().is_some_and(|b| b.is_ascii_digit())
            });
            if is_eos_r || is_eos_m {
                AfHardwareClass::MirrorlessHybrid
            } else if norm.contains("EOS ") || norm.contains("EOS-") {
                AfHardwareClass::DslrOvfGrid
            } else {
                AfHardwareClass::Unknown
            }
        }
        Vendor::Sony => {
            if upper.contains("ILCE-")
                || upper.contains("ZV-")
                || upper.contains("ILME-")
                || upper.contains("NEX-")
            {
                AfHardwareClass::MirrorlessHybrid
            } else if upper.contains("SLT-") || upper.contains("DSLR-") {
                AfHardwareClass::DslrOvfGrid
            } else {
                AfHardwareClass::Unknown
            }
        }
        Vendor::Olympus => {
            if upper.contains("OM-")
                || upper.contains("E-M")
                || upper.contains("E-P")
                || upper.contains("PEN")
            {
                AfHardwareClass::MirrorlessHybrid
            } else if let Some(idx) = upper.find("E-") {
                if upper.as_bytes().get(idx + 2).is_some_and(|b| b.is_ascii_digit()) {
                    AfHardwareClass::DslrOvfGrid
                } else {
                    AfHardwareClass::Unknown
                }
            } else {
                AfHardwareClass::Unknown
            }
        }
        Vendor::Other => AfHardwareClass::Unknown,
    }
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
        af_hardware_class: af_hardware_class_for_vendor_model(vendor, model),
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
                af_hardware_class: AfHardwareClass::MirrorlessHybrid,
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
                af_hardware_class: AfHardwareClass::DslrOvfGrid,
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
                af_hardware_class: AfHardwareClass::MirrorlessHybrid,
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
                af_hardware_class: AfHardwareClass::MirrorlessHybrid,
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
                af_hardware_class: AfHardwareClass::MirrorlessHybrid,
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
                af_hardware_class: AfHardwareClass::MirrorlessHybrid,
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
                af_hardware_class: AfHardwareClass::DslrOvfGrid,
            }
        );

        assert_eq!(
            caps_for_vendor_model(Vendor::Other, "NIKON Z 8"),
            CameraCaps::default()
        );
    }

    #[test]
    fn af_hardware_class_classification_covers_all_vendors() {
        // Nikon
        for m in ["NIKON Z 8", "Z 6_2", "Zf", "Zfc", "Z30", "Z50", "Z9", "ZR"] {
            assert_eq!(
                caps_for_vendor_model(Vendor::Nikon, m).af_hardware_class,
                AfHardwareClass::MirrorlessHybrid,
                "Nikon mirrorless {m}"
            );
        }
        for m in ["D850", "D500", "NIKON D300S", "D750", "Df"] {
            assert_eq!(
                caps_for_vendor_model(Vendor::Nikon, m).af_hardware_class,
                AfHardwareClass::DslrOvfGrid,
                "Nikon DSLR {m}"
            );
        }
        assert_eq!(
            caps_for_vendor_model(Vendor::Nikon, "COOLPIX P1000").af_hardware_class,
            AfHardwareClass::Unknown
        );

        // Canon
        for m in ["Canon EOS R5", "EOS R6m2", "EOS RP", "EOS R", "EOS M50"] {
            assert_eq!(
                caps_for_vendor_model(Vendor::Canon, m).af_hardware_class,
                AfHardwareClass::MirrorlessHybrid,
                "Canon mirrorless {m}"
            );
        }
        for m in ["Canon EOS 5D Mark IV", "EOS-1D X Mark III", "EOS 80D", "EOS Rebel T7"] {
            assert_eq!(
                caps_for_vendor_model(Vendor::Canon, m).af_hardware_class,
                AfHardwareClass::DslrOvfGrid,
                "Canon DSLR {m}"
            );
        }
        assert_eq!(
            caps_for_vendor_model(Vendor::Canon, "PowerShot G7 X").af_hardware_class,
            AfHardwareClass::Unknown
        );

        // Sony
        for m in ["ILCE-7RM5", "ZV-E10", "ILME-FX3", "NEX-7"] {
            assert_eq!(
                caps_for_vendor_model(Vendor::Sony, m).af_hardware_class,
                AfHardwareClass::MirrorlessHybrid,
                "Sony mirrorless {m}"
            );
        }
        for m in ["SLT-A99V", "DSLR-A700"] {
            assert_eq!(
                caps_for_vendor_model(Vendor::Sony, m).af_hardware_class,
                AfHardwareClass::DslrOvfGrid,
                "Sony DSLR/SLT {m}"
            );
        }
        assert_eq!(
            caps_for_vendor_model(Vendor::Sony, "DSC-RX100M7").af_hardware_class,
            AfHardwareClass::Unknown
        );

        // Olympus / OM SYSTEM
        for m in ["OM-1", "OM-5", "E-M1MarkIII", "E-P7", "PEN-F"] {
            assert_eq!(
                caps_for_vendor_model(Vendor::Olympus, m).af_hardware_class,
                AfHardwareClass::MirrorlessHybrid,
                "Olympus mirrorless {m}"
            );
        }
        for m in ["E-1", "E-3", "E-5", "E-30", "E-300"] {
            assert_eq!(
                caps_for_vendor_model(Vendor::Olympus, m).af_hardware_class,
                AfHardwareClass::DslrOvfGrid,
                "Olympus DSLR {m}"
            );
        }
        assert_eq!(
            caps_for_vendor_model(Vendor::Olympus, "TG-6").af_hardware_class,
            AfHardwareClass::Unknown
        );
    }
}
