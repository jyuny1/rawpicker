//! Canon MakerNote parser (CameraSettings & CanonAFInfo2/AFInfo3).

use crate::meta::model::{AfPrecision, AfRegion, AfRegionRole, NormRect};
use crate::meta::nikon::afinfo2::AfAreaMode;
use crate::meta::nikon::{AfBox, FocusMode, NikonExifSummary};
use crate::meta::tiff::TiffReader;

const TAG_CANON_CAMERA_SETTINGS: u16 = 0x0001;
const TAG_CANON_SHOT_INFO: u16 = 0x0004;
const TAG_CANON_AF_INFO_2: u16 = 0x0026;
const TAG_CANON_AF_INFO_3: u16 = 0x003C;
const TAG_CANON_LENS_MODEL: u16 = 0x0095;
const TAG_CANON_PROCESSING_INFO: u16 = 0x00A0;

fn canon_picture_style_name(code: u16) -> Option<&'static str> {
    match code {
        0x01 | 0x81 => Some("Standard"),
        0x02 | 0x82 => Some("Portrait"),
        0x03 => Some("High Saturation"),
        0x04 => Some("Adobe RGB"),
        0x05 => Some("Low Saturation"),
        0x21 => Some("User Def. 1"),
        0x22 => Some("User Def. 2"),
        0x23 => Some("User Def. 3"),
        0x41 => Some("PC 1"),
        0x42 => Some("PC 2"),
        0x43 => Some("PC 3"),
        0x83 => Some("Landscape"),
        0x84 => Some("Neutral"),
        0x85 => Some("Faithful"),
        0x86 => Some("Monochrome"),
        0x87 => Some("Auto"),
        0x88 => Some("Fine Detail"),
        _ => None,
    }
}

pub(crate) fn parse_canon_makernote(
    reader: &TiffReader<'_>,
    mn_offset: u32,
    summary: &mut NikonExifSummary,
) {
    let Ok((entries, _)) = reader.read_ifd(mn_offset) else {
        return;
    };

    for entry in &entries {
        match entry.tag {
            TAG_CANON_CAMERA_SETTINGS => {
                if let Some(cs) = reader.entry_u16_list(entry, 64) {
                    // Index 7: FocusMode (0=One-shot, 1=AI Servo, 2=AI Focus, 3=Manual, 4=Single, 5=Continuous, 6/16=MF)
                    if let Some(&fm) = cs.get(7) {
                        summary.focus_mode = match fm {
                            0 | 4 => FocusMode::AfS,
                            1 | 2 | 5 => FocusMode::AfC,
                            3 | 6 | 16 => FocusMode::Manual,
                            other => FocusMode::Unknown(format!("Mode {other}")),
                        };
                    }
                }
            }
            TAG_CANON_SHOT_INFO => {
                if let Some(si) = reader.entry_u16_list(entry, 32) {
                    // Index 19: FocusDistanceUpper (cm), Index 20: FocusDistanceLower (cm)
                    if let Some(&upper) = si.get(19) {
                        if upper > 0 && upper < 65535 {
                            let lower = si.get(20).copied().unwrap_or(0);
                            let cm = if lower > 0 && lower < 65535 {
                                (f64::from(upper) + f64::from(lower)) * 0.5
                            } else {
                                f64::from(upper)
                            };
                            let meters = cm / 100.0;
                            if meters.is_finite() && meters > 0.0 && meters < 655.0 {
                                summary.focus_distance_m = Some(meters as f32);
                            }
                        }
                    }
                }
            }
            TAG_CANON_AF_INFO_2 | TAG_CANON_AF_INFO_3 => {
                if let Some(bytes) = reader.entry_bytes(entry) {
                    parse_canon_af_info(bytes, reader.endian, summary);
                }
            }
            TAG_CANON_LENS_MODEL => {
                if summary.lens_model.is_none() {
                    if let Some(model) = reader.entry_ascii(entry) {
                        if !model.is_empty() {
                            summary.lens_model = Some(model);
                        }
                    }
                }
            }
            TAG_CANON_PROCESSING_INFO => {
                if let Some(proc_info) = reader.entry_u16_list(entry, 16) {
                    if let Some(name) = proc_info.get(10).copied().and_then(canon_picture_style_name)
                    {
                        summary.picture_style = Some(name.to_string());
                    }
                }
            }
            _ => {}
        }
    }

    if summary.focus_mode == FocusMode::Manual {
        summary.af_regions.clear();
        summary.af_box = None;
    }
}

fn parse_canon_af_info(
    bytes: &[u8],
    endian: crate::meta::tiff::Endian,
    summary: &mut NikonExifSummary,
) {
    let word_count = bytes.len() / 2;
    if word_count < 12 {
        return;
    }
    let read_u16 = |idx: usize| -> Option<u16> {
        let start = idx * 2;
        endian.read_u16(bytes.get(start..start + 2)?)
    };
    let read_i16 = |idx: usize| -> Option<i16> { read_u16(idx).map(|v| v as i16) };

    let Some(area_mode_raw) = read_u16(1) else {
        return;
    };
    let Some(num_af_points_raw) = read_u16(2) else {
        return;
    };
    let Some(valid_af_points_raw) = read_u16(3) else {
        return;
    };
    let n = num_af_points_raw as usize;
    if n == 0 || n > 512 {
        return;
    }
    let valid = (valid_af_points_raw as usize).min(n);

    let af_w = read_u16(6)
        .filter(|&v| v > 0)
        .or_else(|| read_u16(4).filter(|&v| v > 0))
        .unwrap_or(0);
    let af_h = read_u16(7)
        .filter(|&v| v > 0)
        .or_else(|| read_u16(5).filter(|&v| v > 0))
        .unwrap_or(0);
    if af_w == 0 || af_h == 0 {
        return;
    }

    let mask_words = n.div_ceil(16);
    let required_words = 8 + 4 * n + mask_words * 2;
    if word_count < required_words {
        return;
    }

    let in_focus_base = 8 + 4 * n;
    let selected_base = in_focus_base + mask_words;

    summary.focus_frame_dims = Some((u32::from(af_w), u32::from(af_h)));
    summary.af_area_mode = Some(match area_mode_raw {
        0 => AfAreaMode::Single,
        1 => AfAreaMode::Canon("Expand AF (Surround)"),
        2 => AfAreaMode::Canon("Single-point"),
        4 => AfAreaMode::Canon("Auto-Area"),
        5 => AfAreaMode::Canon("Face Detect"),
        6 => AfAreaMode::Canon("Face+Tracking"),
        7 => AfAreaMode::Canon("Zone AF"),
        8 => AfAreaMode::Canon("Expand AF (4pt)"),
        9 => AfAreaMode::Canon("Spot AF"),
        10 => AfAreaMode::Canon("Expand AF (8pt)"),
        11 => AfAreaMode::Canon("Flexizone Multi (49pt)"),
        12 => AfAreaMode::Canon("Flexizone Multi (9pt)"),
        13 => AfAreaMode::Canon("Flexizone Single"),
        14 => AfAreaMode::Canon("Large Zone AF"),
        16 => AfAreaMode::Canon("Large Zone (V)"),
        17 => AfAreaMode::Canon("Large Zone (H)"),
        19 | 20 | 21 => AfAreaMode::Canon("Flexible Zone"),
        22 => AfAreaMode::Canon("Whole Area AF"),
        _ => AfAreaMode::Single,
    });

    summary.af_regions.clear();
    summary.af_box = None;
    if area_mode_raw == 0 || summary.focus_mode == FocusMode::Manual {
        return;
    }
    if area_mode_raw == 5 && summary.af_tracking.is_none() {
        summary.af_tracking = Some("Face Detect");
    } else if area_mode_raw == 6 && summary.af_tracking.is_none() {
        summary.af_tracking = Some("Face+Tracking");
    }

    let mut first_box: Option<AfBox> = None;
    let mut first_primary_box: Option<AfBox> = None;

    for i in 0..valid {
        let Some(w_raw) = read_i16(8 + i) else {
            continue;
        };
        let Some(h_raw) = read_i16(8 + n + i) else {
            continue;
        };
        let Some(x_raw) = read_i16(8 + 2 * n + i) else {
            continue;
        };
        let Some(y_raw) = read_i16(8 + 3 * n + i) else {
            continue;
        };
        let w = w_raw.unsigned_abs();
        let h = h_raw.unsigned_abs();
        if w == 0 || h == 0 {
            continue;
        }

        let in_focus_word = read_u16(in_focus_base + i / 16).unwrap_or(0);
        let selected_word = read_u16(selected_base + i / 16).unwrap_or(0);
        let bit = 1u16 << (i % 16);
        let is_in_focus = (in_focus_word & bit) != 0;
        let is_selected = (selected_word & bit) != 0;
        if !is_in_focus && !is_selected {
            continue;
        }

        let cx = f32::from(af_w) * 0.5 + f32::from(x_raw);
        let cy = f32::from(af_h) * 0.5 - f32::from(y_raw);
        let wf = f32::from(w);
        let hf = f32::from(h);
        let rect = NormRect::from_center_size(
            cx / f32::from(af_w),
            cy / f32::from(af_h),
            wf / f32::from(af_w),
            hf / f32::from(af_h),
        );

        let cx_u = cx.round().clamp(0.0, f32::from(af_w)) as u32;
        let cy_u = cy.round().clamp(0.0, f32::from(af_h)) as u32;
        let ab = AfBox {
            x: cx_u,
            y: cy_u,
            w: u32::from(w),
            h: u32::from(h),
            af_image_w: u32::from(af_w),
            af_image_h: u32::from(af_h),
        };
        if first_box.is_none() {
            first_box = Some(ab);
        }
        if is_in_focus && first_primary_box.is_none() {
            first_primary_box = Some(ab);
        }

        summary.af_regions.push(AfRegion {
            rect,
            role: if is_in_focus {
                AfRegionRole::Primary
            } else {
                AfRegionRole::Selected
            },
            precision: AfPrecision::Exact,
            label: None,
        });
    }

    summary.af_box = first_primary_box.or(first_box);
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::meta::test_util::{build_ifd, RawIfdEntry};

    #[test]
    fn canon_shot_info_parses_focus_distance_upper_lower() {
        let mut tiff = b"II\x2A\x00\x00\x00\x00\x00".to_vec();
        let mut shot_info_bytes = Vec::new();
        for idx in 0..22u16 {
            let val = match idx {
                19 => 32u16, // FocusDistanceUpper = 0.32 m
                20 => 28u16, // FocusDistanceLower = 0.28 m
                _ => 0u16,
            };
            shot_info_bytes.extend_from_slice(&val.to_le_bytes());
        }
        let mn_off = build_ifd(
            &mut tiff,
            &[RawIfdEntry {
                tag: TAG_CANON_SHOT_INFO,
                field_type: 3,
                count: 22,
                inline_or_data: shot_info_bytes,
            }],
            0,
            true,
            0,
        );
        tiff[4..8].copy_from_slice(&mn_off.to_le_bytes());
        let reader = TiffReader::parse(&tiff).expect("valid tiff");
        let mut summary = NikonExifSummary::default();
        parse_canon_makernote(&reader, mn_off, &mut summary);
        let dist = summary.focus_distance_m.expect("focus_distance_m");
        assert!((dist - 0.30).abs() < 1e-5, "dist={dist}");
    }

    #[test]
    fn canon_makernote_parses_lens_model_and_picture_style() {
        let mut tiff = b"II\x2A\x00\x00\x00\x00\x00".to_vec();
        let mut proc_info = Vec::new();
        for idx in 0..14u16 {
            let val = match idx {
                0 => 28u16,
                10 => 0x84u16, // Neutral
                _ => 0u16,
            };
            proc_info.extend_from_slice(&val.to_le_bytes());
        }
        let lens = b"EF100mm f/2.8L Macro IS USM\0".to_vec();
        let mn_off = build_ifd(
            &mut tiff,
            &[
                RawIfdEntry {
                    tag: TAG_CANON_LENS_MODEL,
                    field_type: 2,
                    count: lens.len() as u32,
                    inline_or_data: lens,
                },
                RawIfdEntry {
                    tag: TAG_CANON_PROCESSING_INFO,
                    field_type: 3,
                    count: 14,
                    inline_or_data: proc_info,
                },
            ],
            0,
            true,
            0,
        );
        tiff[4..8].copy_from_slice(&mn_off.to_le_bytes());
        let reader = TiffReader::parse(&tiff).expect("valid tiff");
        let mut summary = NikonExifSummary::default();
        parse_canon_makernote(&reader, mn_off, &mut summary);
        assert_eq!(
            summary.lens_model.as_deref(),
            Some("EF100mm f/2.8L Macro IS USM")
        );
        assert_eq!(summary.picture_style.as_deref(), Some("Neutral"));
    }

    #[test]
    fn canon_af_info_parses_area_modes_and_selected_vs_in_focus_points() {
        let mut words: Vec<u16> = vec![
            0,  // AFInfo bytes/header
            7,  // area_mode_raw = Zone AF
            2,  // NumAFPoints
            2,  // ValidAFPoints
            0, 0, // ImageWidth/Height (fallback)
            6000, 4000, // AFImageWidth/Height
            // Widths (n=2)
            300, 300,
            // Heights (n=2)
            200, 200,
            // X positions (n=2)
            0, 500,
            // Y positions (n=2)
            0, (-300i16) as u16,
            // InFocus bitmask: point 0 in focus
            0b01,
            // Selected bitmask: points 0 and 1 selected
            0b11,
        ];
        let to_bytes = |w: &[u16]| -> Vec<u8> {
            let mut out = Vec::with_capacity(w.len() * 2);
            for item in w {
                out.extend_from_slice(&item.to_le_bytes());
            }
            out
        };

        let mut summary = NikonExifSummary::default();
        parse_canon_af_info(
            &to_bytes(&words),
            crate::meta::tiff::Endian::Little,
            &mut summary,
        );
        assert_eq!(summary.af_area_mode, Some(AfAreaMode::Canon("Zone AF")));
        assert_eq!(summary.af_tracking, None);
        assert_eq!(summary.af_regions.len(), 2);
        assert_eq!(summary.af_regions[0].role, AfRegionRole::Primary);
        assert_eq!(summary.af_regions[1].role, AfRegionRole::Selected);

        // Mode 6 sets Face+Tracking
        words[1] = 6;
        let mut trk_summary = NikonExifSummary::default();
        parse_canon_af_info(
            &to_bytes(&words),
            crate::meta::tiff::Endian::Little,
            &mut trk_summary,
        );
        assert_eq!(
            trk_summary.af_area_mode,
            Some(AfAreaMode::Canon("Face+Tracking"))
        );
        assert_eq!(trk_summary.af_tracking, Some("Face+Tracking"));

        // Mode 8 => Expand AF (4pt), Mode 9 => Spot AF, Mode 5 => Face Detect
        for (code, expected_mode, expected_trk) in [
            (8u16, AfAreaMode::Canon("Expand AF (4pt)"), None),
            (9u16, AfAreaMode::Canon("Spot AF"), None),
            (5u16, AfAreaMode::Canon("Face Detect"), Some("Face Detect")),
        ] {
            words[1] = code;
            let mut s = NikonExifSummary::default();
            parse_canon_af_info(&to_bytes(&words), crate::meta::tiff::Endian::Little, &mut s);
            assert_eq!(s.af_area_mode, Some(expected_mode));
            assert_eq!(s.af_tracking, expected_trk);
        }

        // Mode 0 => returns early without populating regions or af_box
        words[1] = 0;
        let mut off_summary = NikonExifSummary::default();
        parse_canon_af_info(
            &to_bytes(&words),
            crate::meta::tiff::Endian::Little,
            &mut off_summary,
        );
        assert_eq!(off_summary.af_area_mode, Some(AfAreaMode::Single));
        assert!(off_summary.af_regions.is_empty());
        assert_eq!(off_summary.af_box, None);

        // Manual focus guard (both before AFInfo and when CameraSettings appears after AFInfo)
        words[1] = 7;
        let af_bytes = to_bytes(&words);
        let mut tiff = b"II\x2A\x00\x00\x00\x00\x00".to_vec();
        let mut cs_words = vec![0u16; 8];
        cs_words[7] = 3; // Manual
        let cs_bytes = to_bytes(&cs_words);
        let mn_off = build_ifd(
            &mut tiff,
            &[
                RawIfdEntry {
                    tag: TAG_CANON_AF_INFO_3,
                    field_type: 3,
                    count: words.len() as u32,
                    inline_or_data: af_bytes,
                },
                RawIfdEntry {
                    tag: TAG_CANON_CAMERA_SETTINGS,
                    field_type: 3,
                    count: cs_words.len() as u32,
                    inline_or_data: cs_bytes,
                },
            ],
            0,
            true,
            0,
        );
        tiff[4..8].copy_from_slice(&mn_off.to_le_bytes());
        let reader = TiffReader::parse(&tiff).expect("valid tiff");
        let mut mf_summary = NikonExifSummary::default();
        parse_canon_makernote(&reader, mn_off, &mut mf_summary);
        assert_eq!(mf_summary.focus_mode, FocusMode::Manual);
        assert!(mf_summary.af_regions.is_empty());
        assert_eq!(mf_summary.af_box, None);
    }
}
