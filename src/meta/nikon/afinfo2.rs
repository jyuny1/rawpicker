//! Nikon AFInfo2 decoder.

use std::fmt;

use super::{AfBox, FocusResult};
use crate::meta::tiff::Endian;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum AfAreaMode {
    Single,
    Pinpoint,
    DynamicS,
    DynamicM,
    DynamicL,
    WideS,
    WideL,
    WideCustom,
    AutoArea,
    Tracking3D,
    Unknown(u8),
}

impl AfAreaMode {
    pub fn from_code(code: u8) -> Self {
        match code {
            0 | 193 => Self::Single,
            194 => Self::Pinpoint,
            1 | 199 => Self::DynamicS,
            200 => Self::DynamicM,
            201 => Self::DynamicL,
            195 => Self::WideS,
            196 => Self::WideL,
            208 => Self::WideCustom,
            2 | 197 => Self::AutoArea,
            3 | 207 => Self::Tracking3D,
            other => Self::Unknown(other),
        }
    }

    pub fn display_label(&self) -> &'static str {
        match self {
            Self::Single => "Single-point AF",
            Self::Pinpoint => "Pinpoint AF",
            Self::DynamicS => "Dynamic-area AF (S)",
            Self::DynamicM => "Dynamic-area AF (M)",
            Self::DynamicL => "Dynamic-area AF (L)",
            Self::WideS => "Wide-area AF (S)",
            Self::WideL => "Wide-area AF (L)",
            Self::WideCustom => "Wide-area AF (C1/C2)",
            Self::AutoArea => "Auto-area AF",
            Self::Tracking3D => "3D-tracking",
            Self::Unknown(_) => "Unknown",
        }
    }
}

impl fmt::Display for AfAreaMode {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Unknown(code) => write!(f, "Unknown ({code})"),
            _ => f.write_str(self.display_label()),
        }
    }
}

pub(crate) fn parse_af_info2_v0400(
    af_bytes: &[u8],
    endian: Endian,
) -> Option<(Option<AfAreaMode>, Option<AfBox>, FocusResult)> {
    if af_bytes.len() < 0x4B {
        return None;
    }
    if af_bytes.get(0..4)? != b"0400" {
        return None;
    }

    let area_code = *af_bytes.get(0x05)?;
    let af_area_mode = Some(AfAreaMode::from_code(area_code));

    let af_image_w = u32::from(endian.read_u16(af_bytes.get(0x3E..0x40)?)?);
    let af_image_h = u32::from(endian.read_u16(af_bytes.get(0x40..0x42)?)?);
    let x = u32::from(endian.read_u16(af_bytes.get(0x42..0x44)?)?);
    let y = u32::from(endian.read_u16(af_bytes.get(0x44..0x46)?)?);
    let w = u32::from(endian.read_u16(af_bytes.get(0x46..0x48)?)?);
    let h = u32::from(endian.read_u16(af_bytes.get(0x48..0x4A)?)?);

    let af_box = if w > 0 && h > 0 && af_image_w > 0 && af_image_h > 0 {
        Some(AfBox {
            x,
            y,
            w,
            h,
            af_image_w,
            af_image_h,
        })
    } else {
        None
    };

    let focus_result = match *af_bytes.get(0x4A)? {
        0 => FocusResult::OutOfFocus,
        1 => FocusResult::Focus,
        other => FocusResult::Unknown(other),
    };

    Some((af_area_mode, af_box, focus_result))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn test_af_area_mode_codes_and_labels() {
        let cases = [
            (0, AfAreaMode::Single, "Single-point AF"),
            (193, AfAreaMode::Single, "Single-point AF"),
            (194, AfAreaMode::Pinpoint, "Pinpoint AF"),
            (1, AfAreaMode::DynamicS, "Dynamic-area AF (S)"),
            (199, AfAreaMode::DynamicS, "Dynamic-area AF (S)"),
            (200, AfAreaMode::DynamicM, "Dynamic-area AF (M)"),
            (201, AfAreaMode::DynamicL, "Dynamic-area AF (L)"),
            (195, AfAreaMode::WideS, "Wide-area AF (S)"),
            (196, AfAreaMode::WideL, "Wide-area AF (L)"),
            (208, AfAreaMode::WideCustom, "Wide-area AF (C1/C2)"),
            (2, AfAreaMode::AutoArea, "Auto-area AF"),
            (197, AfAreaMode::AutoArea, "Auto-area AF"),
            (3, AfAreaMode::Tracking3D, "3D-tracking"),
            (207, AfAreaMode::Tracking3D, "3D-tracking"),
            (250, AfAreaMode::Unknown(250), "Unknown"),
        ];
        for (code, expected, label) in cases {
            let mode = AfAreaMode::from_code(code);
            assert_eq!(mode, expected);
            assert_eq!(mode.display_label(), label);
        }
    }
}
