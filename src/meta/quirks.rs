//! Per-model behavior flags. Add new camera-specific behavior here, not as ad-hoc model checks at call sites. Metadata parsing is dispatched by data format version (see meta::nikon), not by model.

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

fn is_nikon_z8_or_z9(make: &str, model: &str) -> bool {
    if !make.to_ascii_lowercase().contains("nikon") {
        return false;
    }
    let upper = model.trim().to_ascii_uppercase();
    let normalized = upper.strip_prefix("NIKON ").unwrap_or(&upper).trim();
    matches!(normalized, "Z 8" | "Z8" | "Z 9" | "Z9")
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
}
