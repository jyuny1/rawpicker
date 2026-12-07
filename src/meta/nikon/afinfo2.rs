//! Nikon AFInfo2 decoder.

use std::fmt;

use super::{AfBox, FocusResult};
use crate::meta::tiff::Endian;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum AfAreaMode {
    Single,
    Pinpoint,
    ContrastDetect,
    ContrastDetectNormal,
    ContrastDetectWide,
    ContrastDetectFacePriority,
    ContrastDetectSubjectTracking,
    Dynamic,
    DynamicClosestSubject,
    GroupDynamic,
    DynamicPoints(u8),
    DynamicPoints3D(u8),
    Dynamic3D,
    SingleWide,
    DynamicWide,
    DynamicWide3D,
    GroupArea,
    GroupAreaHL,
    GroupAreaVL,
    AutoPoints(u8),
    SubjectTrackingPoints(u8),
    FacePriorityPoints(u8),
    AutoPeople,
    AutoAnimal,
    NormalArea,
    WideArea,
    FacePriority,
    SubjectTracking,
    DynamicS,
    DynamicM,
    DynamicL,
    WideS,
    WideL,
    WideCustom,
    AutoArea,
    Tracking3D,
    Sony(&'static str),
    Canon(&'static str),
    Unknown(u8),
}

impl AfAreaMode {
    #[deprecated(note = "use `area_mode_v0400` or `area_mode_legacy` instead")]
    pub fn from_code(code: u8) -> Self {
        area_mode_v0400(code)
    }

    fn static_label(&self) -> Option<&'static str> {
        match self {
            Self::Single => Some("Single-point AF"),
            Self::Pinpoint => Some("Pinpoint AF"),
            Self::ContrastDetect => Some("Contrast-detect"),
            Self::ContrastDetectNormal => Some("Contrast-detect (normal area)"),
            Self::ContrastDetectWide => Some("Contrast-detect (wide area)"),
            Self::ContrastDetectFacePriority => Some("Contrast-detect (face priority)"),
            Self::ContrastDetectSubjectTracking => Some("Contrast-detect (subject tracking)"),
            Self::Dynamic => Some("Dynamic Area"),
            Self::DynamicClosestSubject => Some("Dynamic Area (closest subject)"),
            Self::GroupDynamic => Some("Group Dynamic"),
            Self::Dynamic3D => Some("Dynamic Area (3D-tracking)"),
            Self::SingleWide => Some("Single Area (wide)"),
            Self::DynamicWide => Some("Dynamic Area (wide)"),
            Self::DynamicWide3D => Some("Dynamic Area (wide, 3D-tracking)"),
            Self::GroupArea => Some("Group Area"),
            Self::GroupAreaHL => Some("Group Area (HL)"),
            Self::GroupAreaVL => Some("Group Area (VL)"),
            Self::AutoPeople => Some("Auto (People)"),
            Self::AutoAnimal => Some("Auto (Animal)"),
            Self::NormalArea => Some("Normal-area AF"),
            Self::WideArea => Some("Wide-area AF"),
            Self::FacePriority => Some("Face-priority AF"),
            Self::SubjectTracking => Some("Subject-tracking AF"),
            Self::DynamicS => Some("Dynamic-area AF (S)"),
            Self::DynamicM => Some("Dynamic-area AF (M)"),
            Self::DynamicL => Some("Dynamic-area AF (L)"),
            Self::WideS => Some("Wide-area AF (S)"),
            Self::WideL => Some("Wide-area AF (L)"),
            Self::WideCustom => Some("Wide-area AF (C1/C2)"),
            Self::AutoArea => Some("Auto-area AF"),
            Self::Tracking3D => Some("3D-tracking"),
            Self::Sony(s) => Some(*s),
            Self::Canon(s) => Some(*s),
            Self::Unknown(_) => Some("Unknown"),
            Self::DynamicPoints(_)
            | Self::DynamicPoints3D(_)
            | Self::AutoPoints(_)
            | Self::SubjectTrackingPoints(_)
            | Self::FacePriorityPoints(_) => None,
        }
    }

    pub fn label(&self) -> String {
        self.display_label()
    }

    pub fn display_label(&self) -> String {
        if let Some(label) = self.static_label() {
            return label.to_string();
        }
        match *self {
            Self::DynamicPoints(n) => format!("Dynamic Area ({n} points)"),
            Self::DynamicPoints3D(n) => format!("Dynamic Area ({n} points, 3D-tracking)"),
            Self::AutoPoints(n) => format!("Auto ({n} points)"),
            Self::SubjectTrackingPoints(n) => format!("Subject Tracking ({n} points)"),
            Self::FacePriorityPoints(n) => format!("Face Priority ({n} points)"),
            _ => unreachable!(),
        }
    }

    pub fn short_label(&self) -> String {
        if let Some(label) = self.static_label() {
            return label.to_string();
        }
        match *self {
            Self::DynamicPoints(_) => "Dynamic Area".to_string(),
            Self::DynamicPoints3D(_) => "Dynamic Area (3D-tracking)".to_string(),
            Self::AutoPoints(_) => "Auto".to_string(),
            Self::SubjectTrackingPoints(_) => "Subject Tracking".to_string(),
            Self::FacePriorityPoints(_) => "Face Priority".to_string(),
            _ => unreachable!(),
        }
    }
}

impl fmt::Display for AfAreaMode {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match *self {
            Self::DynamicPoints(n) => write!(f, "Dynamic Area ({n} points)"),
            Self::DynamicPoints3D(n) => write!(f, "Dynamic Area ({n} points, 3D-tracking)"),
            Self::AutoPoints(n) => write!(f, "Auto ({n} points)"),
            Self::SubjectTrackingPoints(n) => write!(f, "Subject Tracking ({n} points)"),
            Self::FacePriorityPoints(n) => write!(f, "Face Priority ({n} points)"),
            Self::Unknown(code) => write!(f, "Unknown ({code})"),
            _ => f.write_str(self.static_label().unwrap_or("Unknown")),
        }
    }
}

/// Decodes `AFAreaMode` for AFInfo2 version `0400` (Z8/Z9 etc.).
pub fn area_mode_v0400(code: u8) -> AfAreaMode {
    match code {
        192 => AfAreaMode::Pinpoint,
        193 => AfAreaMode::Single,
        195 => AfAreaMode::WideS,
        196 => AfAreaMode::WideL,
        197 => AfAreaMode::AutoArea,
        204 => AfAreaMode::DynamicS,
        205 => AfAreaMode::DynamicM,
        206 => AfAreaMode::DynamicL,
        207 => AfAreaMode::Tracking3D,
        208 => AfAreaMode::WideCustom,
        other => AfAreaMode::Unknown(other),
    }
}

/// Decodes `AFAreaMode` for legacy AFInfo2 tables (`0100`/`0101` etc.) based on `ContrastDetectAF`.
pub fn area_mode_legacy(code: u8, contrast_detect_af: bool) -> AfAreaMode {
    if contrast_detect_af {
        match code {
            0 => AfAreaMode::ContrastDetect,
            1 => AfAreaMode::ContrastDetectNormal,
            2 => AfAreaMode::ContrastDetectWide,
            3 => AfAreaMode::ContrastDetectFacePriority,
            4 => AfAreaMode::ContrastDetectSubjectTracking,
            128 => AfAreaMode::Single,
            129 => AfAreaMode::AutoPoints(41),
            130 => AfAreaMode::SubjectTrackingPoints(41),
            131 => AfAreaMode::FacePriorityPoints(41),
            192 => AfAreaMode::Pinpoint,
            193 => AfAreaMode::Single,
            194 => AfAreaMode::Dynamic,
            195 => AfAreaMode::WideS,
            196 => AfAreaMode::WideL,
            197 => AfAreaMode::AutoArea,
            198 => AfAreaMode::AutoPeople,
            199 => AfAreaMode::AutoAnimal,
            200 => AfAreaMode::NormalArea,
            201 => AfAreaMode::WideArea,
            202 => AfAreaMode::FacePriority,
            203 => AfAreaMode::SubjectTracking,
            204 => AfAreaMode::DynamicS,
            205 => AfAreaMode::DynamicM,
            206 => AfAreaMode::DynamicL,
            207 => AfAreaMode::Tracking3D,
            208 => AfAreaMode::WideCustom,
            other => AfAreaMode::Unknown(other),
        }
    } else {
        match code {
            0 => AfAreaMode::Single,
            1 => AfAreaMode::Dynamic,
            2 => AfAreaMode::DynamicClosestSubject,
            3 => AfAreaMode::GroupDynamic,
            4 => AfAreaMode::DynamicPoints(9),
            5 => AfAreaMode::DynamicPoints(21),
            6 => AfAreaMode::DynamicPoints(51),
            7 => AfAreaMode::DynamicPoints3D(51),
            8 => AfAreaMode::AutoArea,
            9 => AfAreaMode::Dynamic3D,
            10 => AfAreaMode::SingleWide,
            11 => AfAreaMode::DynamicWide,
            12 => AfAreaMode::DynamicWide3D,
            13 => AfAreaMode::GroupArea,
            14 => AfAreaMode::DynamicPoints(25),
            15 => AfAreaMode::DynamicPoints(72),
            16 => AfAreaMode::GroupAreaHL,
            17 => AfAreaMode::GroupAreaVL,
            18 => AfAreaMode::DynamicPoints(49),
            128 => AfAreaMode::Single,
            129 => AfAreaMode::AutoPoints(41),
            130 => AfAreaMode::SubjectTrackingPoints(41),
            131 => AfAreaMode::FacePriorityPoints(41),
            192 => AfAreaMode::Pinpoint,
            193 => AfAreaMode::Single,
            195 => AfAreaMode::WideS,
            196 => AfAreaMode::WideL,
            197 => AfAreaMode::AutoArea,
            other => AfAreaMode::Unknown(other),
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct NikonAfRaw {
    pub(crate) contrast_detect: bool,
    pub(crate) phase_detect: u8,
    pub(crate) primary_point: u8,
    pub(crate) used_points: Vec<u8>,
    pub(crate) exact_box: Option<AfBox>,
    pub(crate) contrast_detect_in_focus: u8,
    pub(crate) phase_detect_focus_result: Option<FocusResult>,
}

pub(crate) fn parse_af_info2_v0100(
    af_bytes: &[u8],
    endian: Endian,
) -> Option<(Option<AfAreaMode>, NikonAfRaw)> {
    if af_bytes.len() < 0x1D {
        return None;
    }
    if af_bytes.get(0..4)? != b"0100" {
        return None;
    }

    let contrast_detect = *af_bytes.get(0x04)? != 0;
    let area_code = *af_bytes.get(0x05)?;
    let af_area_mode = Some(area_mode_legacy(area_code, contrast_detect));
    let phase_detect = *af_bytes.get(0x06)?;
    let primary_point = *af_bytes.get(0x07)?;

    let mut used_points = Vec::new();
    if phase_detect == 1 {
        let mask = af_bytes.get(0x08..0x0F)?;
        for (i, &byte) in mask.iter().enumerate() {
            if byte == 0 {
                continue;
            }
            for j in 0..8usize {
                if (byte & (1 << j)) != 0 {
                    used_points.push((i * 8 + j + 1) as u8);
                }
            }
        }
    }

    let af_image_w = u32::from(endian.read_u16(af_bytes.get(0x10..0x12)?)?);
    let af_image_h = u32::from(endian.read_u16(af_bytes.get(0x12..0x14)?)?);
    let x = u32::from(endian.read_u16(af_bytes.get(0x14..0x16)?)?);
    let y = u32::from(endian.read_u16(af_bytes.get(0x16..0x18)?)?);
    let w = u32::from(endian.read_u16(af_bytes.get(0x18..0x1A)?)?);
    let h = u32::from(endian.read_u16(af_bytes.get(0x1A..0x1C)?)?);
    let contrast_detect_in_focus = *af_bytes.get(0x1C)?;

    let exact_box = if contrast_detect && af_image_w > 0 && af_image_h > 0 && w > 0 && h > 0 {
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

    let phase_detect_focus_result = if !contrast_detect && phase_detect == 1 {
        if !used_points.is_empty() {
            Some(FocusResult::Focus)
        } else if primary_point != 0 {
            Some(FocusResult::OutOfFocus)
        } else {
            None
        }
    } else {
        None
    };

    Some((
        af_area_mode,
        NikonAfRaw {
            contrast_detect,
            phase_detect,
            primary_point,
            used_points,
            exact_box,
            contrast_detect_in_focus,
            phase_detect_focus_result,
        },
    ))
}

pub(crate) fn parse_af_info2_v0101(
    af_bytes: &[u8],
    endian: Endian,
) -> Option<(Option<AfAreaMode>, NikonAfRaw)> {
    if af_bytes.len() < 0x45 || af_bytes.get(0..4) != Some(b"0101".as_slice()) {
        return None;
    }

    let contrast_detect = *af_bytes.get(0x04)? != 0;
    let area_code = *af_bytes.get(0x05)?;
    let af_area_mode = Some(area_mode_legacy(area_code, contrast_detect));
    let phase_detect = *af_bytes.get(0x06)?;
    let primary_point = *af_bytes.get(0x44)?;

    let mut used_points = Vec::new();
    let mut phase_detect_focus_result = None;
    if phase_detect == 7 {
        let decode_mask = |mask: &[u8]| -> Vec<u8> {
            let mut pts = Vec::new();
            for (i, &byte) in mask.iter().enumerate() {
                if byte == 0 {
                    continue;
                }
                for j in 0..8usize {
                    if (byte & (1 << j)) != 0 {
                        let idx = i * 8 + j + 1;
                        if idx <= 153 {
                            pts.push(idx as u8);
                        }
                    }
                }
            }
            pts
        };
        // Prefer AFPointsInFocus (0x30..0x44), falling back to AFPointsUsed (0x08..0x1C).
        let in_focus_pts = af_bytes
            .get(0x30..0x44)
            .map(&decode_mask)
            .unwrap_or_default();
        let used_mask_pts = af_bytes
            .get(0x08..0x1C)
            .map(&decode_mask)
            .unwrap_or_default();
        let has_selected = af_bytes
            .get(0x1C..0x30)
            .is_some_and(|m| m.iter().any(|&b| b != 0));
        if !in_focus_pts.is_empty() {
            used_points = in_focus_pts;
            if !contrast_detect {
                phase_detect_focus_result = Some(FocusResult::Focus);
            }
        } else {
            used_points = used_mask_pts;
            if !contrast_detect && (!used_points.is_empty() || has_selected || primary_point != 0) {
                phase_detect_focus_result = Some(FocusResult::OutOfFocus);
            }
        }
    }

    let (exact_box, contrast_detect_in_focus) = if contrast_detect && af_bytes.len() >= 0x53 {
        let af_image_w = u32::from(endian.read_u16(af_bytes.get(0x46..0x48)?)?);
        let af_image_h = u32::from(endian.read_u16(af_bytes.get(0x48..0x4A)?)?);
        let x = u32::from(endian.read_u16(af_bytes.get(0x4A..0x4C)?)?);
        let y = u32::from(endian.read_u16(af_bytes.get(0x4C..0x4E)?)?);
        let w = u32::from(endian.read_u16(af_bytes.get(0x4E..0x50)?)?);
        let h = u32::from(endian.read_u16(af_bytes.get(0x50..0x52)?)?);
        let in_focus = *af_bytes.get(0x52)?;
        let bx = if af_image_w > 0 && af_image_h > 0 && w > 0 && h > 0 {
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
        (bx, in_focus)
    } else {
        (None, 0)
    };

    Some((
        af_area_mode,
        NikonAfRaw {
            contrast_detect,
            phase_detect,
            primary_point,
            used_points,
            exact_box,
            contrast_detect_in_focus,
            phase_detect_focus_result,
        },
    ))
}

pub(crate) fn parse_af_info2_v0400(
    af_bytes: &[u8],
    endian: Endian,
) -> Option<(Option<AfAreaMode>, Option<AfBox>, FocusResult)> {
    if af_bytes.len() < 0x4B {
        return None;
    }
    if !matches!(af_bytes.get(0..4), Some(b"0400" | b"0401" | b"0402" | b"0403")) {
        return None;
    }

    let area_code = *af_bytes.get(0x05)?;
    let af_area_mode = Some(area_mode_v0400(area_code));
    let coords_available = *af_bytes.get(0x07)? != 0;

    let af_image_w = u32::from(endian.read_u16(af_bytes.get(0x3E..0x40)?)?);
    let af_image_h = u32::from(endian.read_u16(af_bytes.get(0x40..0x42)?)?);
    let x = u32::from(endian.read_u16(af_bytes.get(0x42..0x44)?)?);
    let y = u32::from(endian.read_u16(af_bytes.get(0x44..0x46)?)?);
    let w = u32::from(endian.read_u16(af_bytes.get(0x46..0x48)?)?);
    let h = u32::from(endian.read_u16(af_bytes.get(0x48..0x4A)?)?);

    let af_box = if coords_available && w > 0 && h > 0 && af_image_w > 0 && af_image_h > 0 {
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
    #[allow(deprecated)]
    fn test_af_area_mode_codes_and_labels() {
        let cases = [
            (192, AfAreaMode::Pinpoint, "Pinpoint AF"),
            (193, AfAreaMode::Single, "Single-point AF"),
            (195, AfAreaMode::WideS, "Wide-area AF (S)"),
            (196, AfAreaMode::WideL, "Wide-area AF (L)"),
            (197, AfAreaMode::AutoArea, "Auto-area AF"),
            (204, AfAreaMode::DynamicS, "Dynamic-area AF (S)"),
            (205, AfAreaMode::DynamicM, "Dynamic-area AF (M)"),
            (206, AfAreaMode::DynamicL, "Dynamic-area AF (L)"),
            (207, AfAreaMode::Tracking3D, "3D-tracking"),
            (208, AfAreaMode::WideCustom, "Wide-area AF (C1/C2)"),
            (0, AfAreaMode::Unknown(0), "Unknown"),
            (1, AfAreaMode::Unknown(1), "Unknown"),
            (2, AfAreaMode::Unknown(2), "Unknown"),
            (3, AfAreaMode::Unknown(3), "Unknown"),
            (194, AfAreaMode::Unknown(194), "Unknown"),
            (199, AfAreaMode::Unknown(199), "Unknown"),
            (200, AfAreaMode::Unknown(200), "Unknown"),
            (201, AfAreaMode::Unknown(201), "Unknown"),
            (250, AfAreaMode::Unknown(250), "Unknown"),
        ];
        for (code, expected, label) in cases {
            let mode = area_mode_v0400(code);
            assert_eq!(mode, expected);
            assert_eq!(mode.display_label(), label);
            assert_eq!(AfAreaMode::from_code(code), expected);
        }
    }

    #[test]
    fn test_af_area_mode_legacy_contrast_detect_off() {
        let cases = [
            (0, AfAreaMode::Single, "Single-point AF"),
            (1, AfAreaMode::Dynamic, "Dynamic Area"),
            (
                2,
                AfAreaMode::DynamicClosestSubject,
                "Dynamic Area (closest subject)",
            ),
            (3, AfAreaMode::GroupDynamic, "Group Dynamic"),
            (4, AfAreaMode::DynamicPoints(9), "Dynamic Area (9 points)"),
            (5, AfAreaMode::DynamicPoints(21), "Dynamic Area (21 points)"),
            (6, AfAreaMode::DynamicPoints(51), "Dynamic Area (51 points)"),
            (
                7,
                AfAreaMode::DynamicPoints3D(51),
                "Dynamic Area (51 points, 3D-tracking)",
            ),
            (8, AfAreaMode::AutoArea, "Auto-area AF"),
            (9, AfAreaMode::Dynamic3D, "Dynamic Area (3D-tracking)"),
            (10, AfAreaMode::SingleWide, "Single Area (wide)"),
            (11, AfAreaMode::DynamicWide, "Dynamic Area (wide)"),
            (
                12,
                AfAreaMode::DynamicWide3D,
                "Dynamic Area (wide, 3D-tracking)",
            ),
            (13, AfAreaMode::GroupArea, "Group Area"),
            (14, AfAreaMode::DynamicPoints(25), "Dynamic Area (25 points)"),
            (15, AfAreaMode::DynamicPoints(72), "Dynamic Area (72 points)"),
            (16, AfAreaMode::GroupAreaHL, "Group Area (HL)"),
            (17, AfAreaMode::GroupAreaVL, "Group Area (VL)"),
            (18, AfAreaMode::DynamicPoints(49), "Dynamic Area (49 points)"),
            (128, AfAreaMode::Single, "Single-point AF"),
            (129, AfAreaMode::AutoPoints(41), "Auto (41 points)"),
            (
                130,
                AfAreaMode::SubjectTrackingPoints(41),
                "Subject Tracking (41 points)",
            ),
            (
                131,
                AfAreaMode::FacePriorityPoints(41),
                "Face Priority (41 points)",
            ),
            (192, AfAreaMode::Pinpoint, "Pinpoint AF"),
            (193, AfAreaMode::Single, "Single-point AF"),
            (194, AfAreaMode::Unknown(194), "Unknown"),
            (195, AfAreaMode::WideS, "Wide-area AF (S)"),
            (196, AfAreaMode::WideL, "Wide-area AF (L)"),
            (197, AfAreaMode::AutoArea, "Auto-area AF"),
            (204, AfAreaMode::Unknown(204), "Unknown"),
            (250, AfAreaMode::Unknown(250), "Unknown"),
        ];
        for (code, expected, label) in cases {
            let mode = area_mode_legacy(code, false);
            assert_eq!(mode, expected);
            assert_eq!(mode.display_label(), label);
        }
    }

    #[test]
    fn test_af_area_mode_legacy_contrast_detect_on() {
        let cases = [
            (0, AfAreaMode::ContrastDetect, "Contrast-detect"),
            (
                1,
                AfAreaMode::ContrastDetectNormal,
                "Contrast-detect (normal area)",
            ),
            (
                2,
                AfAreaMode::ContrastDetectWide,
                "Contrast-detect (wide area)",
            ),
            (
                3,
                AfAreaMode::ContrastDetectFacePriority,
                "Contrast-detect (face priority)",
            ),
            (
                4,
                AfAreaMode::ContrastDetectSubjectTracking,
                "Contrast-detect (subject tracking)",
            ),
            (6, AfAreaMode::Unknown(6), "Unknown"),
            (128, AfAreaMode::Single, "Single-point AF"),
            (129, AfAreaMode::AutoPoints(41), "Auto (41 points)"),
            (
                130,
                AfAreaMode::SubjectTrackingPoints(41),
                "Subject Tracking (41 points)",
            ),
            (
                131,
                AfAreaMode::FacePriorityPoints(41),
                "Face Priority (41 points)",
            ),
            (192, AfAreaMode::Pinpoint, "Pinpoint AF"),
            (193, AfAreaMode::Single, "Single-point AF"),
            (194, AfAreaMode::Dynamic, "Dynamic Area"),
            (195, AfAreaMode::WideS, "Wide-area AF (S)"),
            (196, AfAreaMode::WideL, "Wide-area AF (L)"),
            (197, AfAreaMode::AutoArea, "Auto-area AF"),
            (198, AfAreaMode::AutoPeople, "Auto (People)"),
            (199, AfAreaMode::AutoAnimal, "Auto (Animal)"),
            (200, AfAreaMode::NormalArea, "Normal-area AF"),
            (201, AfAreaMode::WideArea, "Wide-area AF"),
            (202, AfAreaMode::FacePriority, "Face-priority AF"),
            (203, AfAreaMode::SubjectTracking, "Subject-tracking AF"),
            (204, AfAreaMode::DynamicS, "Dynamic-area AF (S)"),
            (205, AfAreaMode::DynamicM, "Dynamic-area AF (M)"),
            (206, AfAreaMode::DynamicL, "Dynamic-area AF (L)"),
            (207, AfAreaMode::Tracking3D, "3D-tracking"),
            (208, AfAreaMode::WideCustom, "Wide-area AF (C1/C2)"),
            (250, AfAreaMode::Unknown(250), "Unknown"),
        ];
        for (code, expected, label) in cases {
            let mode = area_mode_legacy(code, true);
            assert_eq!(mode, expected);
            assert_eq!(mode.display_label(), label);
        }
    }

    #[test]
    fn test_af_area_mode_display_tuple_counts() {
        assert_eq!(
            AfAreaMode::DynamicPoints(153).to_string(),
            "Dynamic Area (153 points)"
        );
        assert_eq!(
            AfAreaMode::DynamicPoints3D(11).to_string(),
            "Dynamic Area (11 points, 3D-tracking)"
        );
        assert_eq!(AfAreaMode::AutoPoints(41).to_string(), "Auto (41 points)");
        assert_eq!(
            AfAreaMode::SubjectTrackingPoints(41).to_string(),
            "Subject Tracking (41 points)"
        );
        assert_eq!(
            AfAreaMode::FacePriorityPoints(41).to_string(),
            "Face Priority (41 points)"
        );
        assert_eq!(AfAreaMode::Unknown(250).to_string(), "Unknown (250)");
    }

    #[test]
    fn test_parse_af_info2_v0100_blobs() {
        let dsc_3485: [u8; 30] = [
            0x30, 0x31, 0x30, 0x30, 0x00, 0x06, 0x01, 0x01, 0x01, 0x00, 0x00, 0x00, 0x00, 0x00,
            0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00,
            0x00, 0x00,
        ];
        let (mode, raw) = parse_af_info2_v0100(&dsc_3485, Endian::Big).expect("DSC_3485");
        assert_eq!(mode, Some(AfAreaMode::DynamicPoints(51)));
        assert!(!raw.contrast_detect);
        assert_eq!(raw.phase_detect, 1);
        assert_eq!(raw.primary_point, 1);
        assert_eq!(raw.used_points, vec![1]);
        assert_eq!(raw.exact_box, None);

        let dsc_3504: [u8; 30] = [
            0x30, 0x31, 0x30, 0x30, 0x00, 0x06, 0x01, 0x01, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00,
            0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00,
            0x00, 0x00,
        ];
        let (mode2, raw2) = parse_af_info2_v0100(&dsc_3504, Endian::Big).expect("DSC_3504");
        assert_eq!(mode2, Some(AfAreaMode::DynamicPoints(51)));
        assert_eq!(raw2.primary_point, 1);
        assert!(raw2.used_points.is_empty());

        let mut v0101 = dsc_3485;
        v0101[3] = b'1';
        assert_eq!(parse_af_info2_v0100(&v0101, Endian::Big), None);
        assert_eq!(parse_af_info2_v0100(&dsc_3485[..28], Endian::Big), None);
    }

    #[test]
    fn test_af_area_mode_short_label() {
        assert_eq!(
            AfAreaMode::DynamicPoints(51).short_label(),
            "Dynamic Area"
        );
        assert_eq!(
            AfAreaMode::DynamicPoints3D(51).short_label(),
            "Dynamic Area (3D-tracking)"
        );
        assert_eq!(AfAreaMode::AutoPoints(41).short_label(), "Auto");
        assert_eq!(
            AfAreaMode::SubjectTrackingPoints(41).short_label(),
            "Subject Tracking"
        );
        assert_eq!(
            AfAreaMode::FacePriorityPoints(41).short_label(),
            "Face Priority"
        );
        let z8_dynamic_s = area_mode_v0400(204);
        assert_eq!(z8_dynamic_s, AfAreaMode::DynamicS);
        assert_eq!(z8_dynamic_s.short_label(), z8_dynamic_s.display_label());
    }

    #[test]
    fn test_parse_af_info2_v0400_coords_available_and_versions() {
        for ver in [b"0400", b"0401", b"0402", b"0403"] {
            let mut buf = vec![0u8; 0x4B];
            buf[0..4].copy_from_slice(ver);
            buf[0x05] = 193; // Single
            buf[0x07] = 1; // AFCoordinatesAvailable = 1
            buf[0x3E..0x40].copy_from_slice(&8256u16.to_le_bytes());
            buf[0x40..0x42].copy_from_slice(&5504u16.to_le_bytes());
            buf[0x42..0x44].copy_from_slice(&4000u16.to_le_bytes());
            buf[0x44..0x46].copy_from_slice(&2700u16.to_le_bytes());
            buf[0x46..0x48].copy_from_slice(&300u16.to_le_bytes());
            buf[0x48..0x4A].copy_from_slice(&300u16.to_le_bytes());
            buf[0x4A] = 1;

            let (mode, box_some, res) =
                parse_af_info2_v0400(&buf, Endian::Little).expect("valid v040x");
            assert_eq!(mode, Some(AfAreaMode::Single));
            assert!(box_some.is_some(), "expected box for {:?}", ver);
            assert_eq!(res, FocusResult::Focus);

            // AFCoordinatesAvailable == 0 must suppress dummy box even if w/h are non-zero
            buf[0x07] = 0;
            let (mode_off, box_none, _) =
                parse_af_info2_v0400(&buf, Endian::Little).expect("valid v040x unavailable");
            assert_eq!(mode_off, Some(AfAreaMode::Single));
            assert_eq!(box_none, None);
        }
    }

    #[test]
    fn test_parse_af_info2_v0100_and_v0101_focus_and_oof() {
        // v0100 51-pt: used_points non-empty => Focus; empty with primary_point => OOF
        let mut v100 = vec![0u8; 30];
        v100[0..4].copy_from_slice(b"0100");
        v100[0x06] = 1; // PhaseDetectAF = 51-pt
        v100[0x07] = 1; // PrimaryAFPoint = C6
        v100[0x08] = 0x01;
        let (_, raw_focus) = parse_af_info2_v0100(&v100, Endian::Little).expect("v0100 focus");
        assert_eq!(raw_focus.phase_detect_focus_result, Some(FocusResult::Focus));

        v100[0x08] = 0x00; // no used points => OOF
        let (_, raw_oof) = parse_af_info2_v0100(&v100, Endian::Little).expect("v0100 oof");
        assert_eq!(raw_oof.phase_detect_focus_result, Some(FocusResult::OutOfFocus));

        // v0101 153-pt (D850): AFPointsInFocus non-empty => Focus; empty with selected/primary => OOF
        let mut v101 = vec![0u8; 84];
        v101[0..4].copy_from_slice(b"0101");
        v101[0x06] = 7; // PhaseDetectAF = 153-pt
        v101[0x08] = 0x01; // AFPointsUsed = E9
        v101[0x1C] = 0x01; // AFPointsSelected = E9
        v101[0x30] = 0x01; // AFPointsInFocus = E9
        v101[0x44] = 1; // PrimaryAFPoint = E9
        let (_, raw101_focus) = parse_af_info2_v0101(&v101, Endian::Little).expect("v0101 focus");
        assert_eq!(raw101_focus.phase_detect_focus_result, Some(FocusResult::Focus));

        v101[0x30] = 0x00; // AFPointsInFocus empty => OOF
        let (_, raw101_oof) = parse_af_info2_v0101(&v101, Endian::Little).expect("v0101 oof");
        assert_eq!(raw101_oof.phase_detect_focus_result, Some(FocusResult::OutOfFocus));
    }
}
