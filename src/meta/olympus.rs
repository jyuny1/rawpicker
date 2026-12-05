//! Olympus / OM Digital Solutions MakerNote parser.

use crate::color::ColorSpace;
use crate::meta::frame::af_box_to_norm;
use crate::meta::model::{AfPrecision, AfRegion, AfRegionRole, NormRect};
use crate::meta::nikon::afinfo2::AfAreaMode;
use crate::meta::nikon::{AfBox, FocusMode, NikonExifSummary};
use crate::meta::tiff::{Endian, TiffReader};

const TAG_OLY_THUMBNAIL_IMAGE: u16 = 0x0100;
const TAG_OLY_EQUIPMENT_IFD: u16 = 0x2010;
const TAG_OLY_CAMERA_SETTINGS_IFD: u16 = 0x2020;
const TAG_OLY_FOCUS_INFO_IFD: u16 = 0x2050;

// EquipmentIFD tags
const TAG_EQ_FOCAL_PLANE_DIAGONAL: u16 = 0x0103;
const TAG_EQ_LENS_MODEL: u16 = 0x0203;
const TAG_EQ_MAX_APERTURE_MIN_FOCAL: u16 = 0x0205;
const TAG_EQ_MAX_APERTURE: u16 = 0x020A;

// CameraSettingsIFD tags
const TAG_CS_PREVIEW_IMAGE_VALID: u16 = 0x0100;
const TAG_CS_PREVIEW_IMAGE_START: u16 = 0x0101;
const TAG_CS_PREVIEW_IMAGE_LENGTH: u16 = 0x0102;
const TAG_CS_FOCUS_MODE: u16 = 0x0301;
const TAG_CS_FOCUS_PROCESS: u16 = 0x0302;
const TAG_CS_AF_POINT_SELECTED: u16 = 0x0305;
const TAG_CS_AI_SUBJECT_TRACKING: u16 = 0x0309;
const TAG_CS_AF_TARGET_INFO: u16 = 0x030A;
const TAG_CS_SUBJECT_DETECT_INFO: u16 = 0x030B;
const TAG_CS_COLOR_SPACE: u16 = 0x0507;
const TAG_CS_PICTURE_MODE: u16 = 0x0520;

// FocusInfoIFD tags
const TAG_FI_FOCUS_DISTANCE: u16 = 0x0305;

fn detect_olympus_subreader(mn_bytes: &[u8], fallback_endian: Endian) -> Option<(TiffReader<'_>, u32)> {
    // OM SYSTEM OM-1/OM-5: "OM SYSTEM\0\0\0" + "II"/"MM" + 0x0004 (16 bytes), IFD starts at 16
    if mn_bytes.len() >= 18 && mn_bytes.starts_with(b"OM SYSTEM\0\0\0") {
        let endian = match mn_bytes.get(12..14) {
            Some(b"II") => Endian::Little,
            Some(b"MM") => Endian::Big,
            _ => fallback_endian,
        };
        return Some((
            TiffReader {
                data: mn_bytes,
                endian,
                ifd0_offset: 16,
            },
            16,
        ));
    }

    // Olympus Type-3: "OLYMPUS\0" + "II"/"MM" + 0x0003 (12 bytes), IFD starts at 12
    if mn_bytes.len() >= 14 && mn_bytes.starts_with(b"OLYMPUS\0") {
        let endian = match mn_bytes.get(8..10) {
            Some(b"II") => Endian::Little,
            Some(b"MM") => Endian::Big,
            _ => fallback_endian,
        };
        return Some((
            TiffReader {
                data: mn_bytes,
                endian,
                ifd0_offset: 12,
            },
            12,
        ));
    }

    None
}

pub(crate) fn collect_olympus_jpeg_candidates(
    mn_offset: usize,
    mn_bytes: &[u8],
    fallback_endian: Endian,
) -> Vec<(usize, usize)> {
    let mut candidates = Vec::new();
    let Some((sub_reader, ifd_start)) = detect_olympus_subreader(mn_bytes, fallback_endian) else {
        return candidates;
    };
    let Ok((top_entries, _)) = sub_reader.read_ifd(ifd_start) else {
        return candidates;
    };

    let mut cs_off: Option<u32> = None;
    for entry in &top_entries {
        match entry.tag {
            TAG_OLY_THUMBNAIL_IMAGE => {
                if let Some(elem_size) = TiffReader::type_size(entry.field_type) {
                    if let Some(total) = (entry.count as usize).checked_mul(elem_size) {
                        if total > 4 {
                            if let Some(rel_off) = sub_reader.endian.read_u32(entry.value_or_offset) {
                                if let Some(abs_off) = mn_offset.checked_add(rel_off as usize) {
                                    candidates.push((abs_off, total));
                                }
                            }
                        }
                    }
                }
            }
            TAG_OLY_CAMERA_SETTINGS_IFD => {
                cs_off = sub_reader.entry_u32(entry);
            }
            _ => {}
        }
    }

    if let Some(off) = cs_off {
        if let Ok((cs_entries, _)) = sub_reader.read_ifd(off) {
            let mut preview_valid: Option<u32> = None;
            let mut preview_start: Option<u32> = None;
            let mut preview_len: Option<u32> = None;

            for entry in &cs_entries {
                match entry.tag {
                    TAG_CS_PREVIEW_IMAGE_VALID => preview_valid = sub_reader.entry_u32(entry),
                    TAG_CS_PREVIEW_IMAGE_START => preview_start = sub_reader.entry_u32(entry),
                    TAG_CS_PREVIEW_IMAGE_LENGTH => preview_len = sub_reader.entry_u32(entry),
                    _ => {}
                }
            }

            if preview_valid != Some(0) {
                if let (Some(start), Some(len)) = (preview_start, preview_len) {
                    if len > 0 {
                        if let Some(abs_off) = mn_offset.checked_add(start as usize) {
                            candidates.push((abs_off, len as usize));
                        }
                    }
                }
            }
        }
    }

    candidates
}

pub(crate) fn parse_olympus_makernote(
    outer: &TiffReader<'_>,
    mn_offset: usize,
    mn_bytes: &[u8],
    summary: &mut NikonExifSummary,
) -> Option<ColorSpace> {
    if let Some((sub_reader, ifd_start)) = detect_olympus_subreader(mn_bytes, outer.endian) {
        let Ok((top_entries, _)) = sub_reader.read_ifd(ifd_start) else {
            return None;
        };

        let mut eq_off: Option<u32> = None;
        let mut cs_off: Option<u32> = None;
        let mut fi_off: Option<u32> = None;

        for entry in &top_entries {
            match entry.tag {
                TAG_OLY_EQUIPMENT_IFD => eq_off = sub_reader.entry_u32(entry),
                TAG_OLY_CAMERA_SETTINGS_IFD => cs_off = sub_reader.entry_u32(entry),
                TAG_OLY_FOCUS_INFO_IFD => fi_off = sub_reader.entry_u32(entry),
                _ => {}
            }
        }

        if let Some(off) = eq_off {
            parse_equipment_ifd(&sub_reader, off, summary);
        }
        let color_space = cs_off.and_then(|off| parse_camera_settings_ifd(&sub_reader, off, summary));
        if let Some(off) = fi_off {
            parse_focus_info_ifd(&sub_reader, off, summary);
        }
        return color_space;
    }

    // Legacy Olympus Type-1/2 ("OLYMP\0" + 2 bytes, IFD uses outer TIFF offsets)
    if mn_bytes.len() >= 10 && mn_bytes.starts_with(b"OLYMP\0") {
        if let Some(ifd_off) = u32::try_from(mn_offset.saturating_add(8)).ok() {
            if let Ok((top_entries, _)) = outer.read_ifd(ifd_off) {
                for entry in &top_entries {
                    match entry.tag {
                        TAG_OLY_EQUIPMENT_IFD => {
                            if let Some(off) = outer.entry_u32(entry) {
                                parse_equipment_ifd(outer, off, summary);
                            }
                        }
                        TAG_OLY_FOCUS_INFO_IFD => {
                            if let Some(off) = outer.entry_u32(entry) {
                                parse_focus_info_ifd(outer, off, summary);
                            }
                        }
                        _ => {}
                    }
                }
            }
        }
    }

    None
}

fn parse_equipment_ifd(reader: &TiffReader<'_>, offset: u32, summary: &mut NikonExifSummary) {
    let Ok((entries, _)) = reader.read_ifd(offset) else {
        return;
    };
    let mut max_ap_min_focal: Option<u16> = None;
    let mut max_ap: Option<u16> = None;

    for entry in &entries {
        match entry.tag {
            TAG_EQ_FOCAL_PLANE_DIAGONAL => {
                if let Some((num, den)) = reader.entry_rational(entry) {
                    if den > 0 && num > 0 {
                        let diag = (num as f64 / den as f64) as f32;
                        if (4.0..=80.0).contains(&diag) {
                            summary.focal_plane_diagonal_mm = Some(diag);
                        }
                    }
                }
            }
            TAG_EQ_LENS_MODEL => {
                if summary.lens_model.is_none() {
                    if let Some(model) = reader.entry_ascii(entry) {
                        if !model.is_empty() {
                            summary.lens_model = Some(model);
                        }
                    }
                }
            }
            TAG_EQ_MAX_APERTURE_MIN_FOCAL => {
                max_ap_min_focal = reader.entry_u16(entry);
            }
            TAG_EQ_MAX_APERTURE => {
                max_ap = reader.entry_u16(entry);
            }
            _ => {}
        }
    }

    if let (Some(base), Some(cur)) = (max_ap_min_focal, max_ap) {
        if base > 0 && cur > base {
            let ratio = 2.0_f64.powf(f64::from(cur - base) / 512.0);
            if ratio.is_finite() && (1.01..=4.0).contains(&ratio) {
                summary.olympus_effective_aperture_ratio = Some(ratio);
            }
        }
    }
}

fn olympus_picture_mode_name(code: u16) -> Option<&'static str> {
    match code {
        1 => Some("Vivid"),
        2 => Some("Natural"),
        3 => Some("Muted"),
        4 => Some("Portrait"),
        5 => Some("i-Enhance"),
        6 => Some("e-Portrait"),
        7 => Some("Color Creator"),
        9 => Some("Color Profile 1"),
        10 => Some("Color Profile 2"),
        11 => Some("Color Profile 3"),
        12 => Some("Monochrome Profile 1"),
        13 => Some("Monochrome Profile 2"),
        14 => Some("Monochrome Profile 3"),
        256 => Some("Monotone"),
        512 => Some("Sepia"),
        _ => None,
    }
}

fn read_first_uint(reader: &TiffReader<'_>, entry: &crate::meta::tiff::IfdEntry<'_>) -> Option<u32> {
    reader
        .entry_u16_list(entry, 4)
        .and_then(|v| v.first().copied())
        .map(u32::from)
        .or_else(|| reader.entry_u32(entry))
}

fn parse_camera_settings_ifd(
    reader: &TiffReader<'_>,
    offset: u32,
    summary: &mut NikonExifSummary,
) -> Option<ColorSpace> {
    let Ok((entries, _)) = reader.read_ifd(offset) else {
        return None;
    };

    let mut af_point_selected_entry = None;
    let mut color_space: Option<ColorSpace> = None;
    let mut af_used = true;
    let mut face_detect_on = false;
    let mut subject_detect_on = false;
    let mut target_info_vals: Option<Vec<u16>> = None;
    let mut subject_detect_vals: Option<Vec<u16>> = None;

    for entry in &entries {
        match entry.tag {
            TAG_CS_FOCUS_MODE => {
                if let Some(vals) = reader.entry_u16_list(entry, 4) {
                    if let Some(&mode) = vals.first() {
                        summary.focus_mode = match mode {
                            0 | 3 => FocusMode::AfS,
                            1 => FocusMode::AfC,
                            2 | 10 => FocusMode::Manual,
                            4 => {
                                summary.af_tracking = Some("C-AF+TR");
                                FocusMode::AfC
                            }
                            other => FocusMode::Unknown(format!("Mode {other}")),
                        };
                    }
                    if let Some(&mask) = vals.get(1) {
                        if (mask & 0x0020) != 0 {
                            face_detect_on = true;
                        }
                    }
                }
            }
            TAG_CS_FOCUS_PROCESS => {
                if read_first_uint(reader, entry) == Some(0) {
                    af_used = false;
                }
            }
            TAG_CS_AI_SUBJECT_TRACKING => {
                if read_first_uint(reader, entry).is_some_and(|v| v != 0) {
                    subject_detect_on = true;
                }
            }
            TAG_CS_AF_TARGET_INFO => {
                target_info_vals = reader.entry_u16_list(entry, 16);
            }
            TAG_CS_SUBJECT_DETECT_INFO => {
                subject_detect_vals = reader.entry_u16_list(entry, 16);
            }
            TAG_CS_AF_POINT_SELECTED => {
                af_point_selected_entry = Some(entry);
            }
            TAG_CS_COLOR_SPACE => {
                if let Some(val) = reader.entry_u16(entry) {
                    color_space = match val {
                        0 => Some(ColorSpace::Srgb),
                        1 => Some(ColorSpace::AdobeRgb),
                        _ => None,
                    };
                }
            }
            TAG_CS_PICTURE_MODE => {
                if let Some(vals) = reader.entry_u16_list(entry, 4) {
                    if let Some(name) = vals.first().copied().and_then(olympus_picture_mode_name) {
                        summary.picture_mode = Some(name.to_string());
                    }
                }
            }
            _ => {}
        }
    }

    if subject_detect_on && summary.af_tracking.is_none() {
        summary.af_tracking = Some("Subject Detect");
    }

    if summary.focus_mode == FocusMode::Manual || !af_used {
        summary.af_regions.clear();
        summary.af_box = None;
        return color_space;
    }

    summary.af_regions.clear();
    summary.af_box = None;
    let mut subject_detect_faces: Vec<AfRegion> = Vec::new();
    if let Some(vals) = subject_detect_vals.as_deref() {
        if vals.len() >= 10 {
            let fw = u32::from(vals[0]);
            let fh = u32::from(vals[1]);
            if fw > 0 && fh > 0 {
                let push_face = |x: u16, y: u16, w: u16, h: u16, label: &str, out: &mut Vec<AfRegion>| {
                    let xu = u32::from(x);
                    let yu = u32::from(y);
                    let wu = u32::from(w);
                    let hu = u32::from(h);
                    if wu > 0 && hu > 0 && xu + wu <= fw && yu + hu <= fh {
                        let rect = NormRect {
                            x0: xu as f32 / fw as f32,
                            y0: yu as f32 / fh as f32,
                            x1: (xu + wu) as f32 / fw as f32,
                            y1: (yu + hu) as f32 / fh as f32,
                        };
                        out.push(AfRegion {
                            rect,
                            role: AfRegionRole::Face,
                            precision: AfPrecision::Exact,
                            label: Some(label.to_string()),
                        });
                    }
                };
                push_face(vals[2], vals[3], vals[4], vals[5], "Subject", &mut subject_detect_faces);
                push_face(
                    vals[6],
                    vals[7],
                    vals[8],
                    vals[9],
                    "Subject Detail",
                    &mut subject_detect_faces,
                );
            }
        }
    }
    let has_subject_detect_faces = !subject_detect_faces.is_empty();

    if let Some(vals) = target_info_vals.as_deref() {
        if vals.len() >= 10 {
            let fw = u32::from(vals[0]);
            let fh = u32::from(vals[1]);
            let fx = u32::from(vals[2]);
            let fy = u32::from(vals[3]);
            let f_w = u32::from(vals[4]);
            let f_h = u32::from(vals[5]);
            if fw > 0 && fh > 0 && f_w > 0 && f_h > 0 {
                summary.focus_frame_dims = Some((fw, fh));
                let cx = fx + f_w / 2;
                let cy = fy + f_h / 2;
                let ab = AfBox {
                    x: cx,
                    y: cy,
                    w: f_w,
                    h: f_h,
                    af_image_w: fw,
                    af_image_h: fh,
                };
                summary.af_box = Some(ab);

                let sx = u32::from(vals[6]);
                let sy = u32::from(vals[7]);
                let s_w = u32::from(vals[8]);
                let s_h = u32::from(vals[9]);
                let has_distinct_target =
                    s_w > 0 && s_h > 0 && (sx, sy, s_w, s_h) != (fx, fy, f_w, f_h);
                if has_distinct_target {
                    let s_ab = AfBox {
                        x: sx + s_w / 2,
                        y: sy + s_h / 2,
                        w: s_w,
                        h: s_h,
                        af_image_w: fw,
                        af_image_h: fh,
                    };
                    if let Some(s_rect) = af_box_to_norm(&s_ab) {
                        if subject_detect_on || face_detect_on {
                            if !has_subject_detect_faces {
                                summary.af_regions.push(AfRegion {
                                    rect: s_rect,
                                    role: AfRegionRole::Face,
                                    precision: AfPrecision::Exact,
                                    label: Some("Subject".to_string()),
                                });
                            }
                        } else {
                            summary.af_regions.push(AfRegion {
                                rect: s_rect,
                                role: AfRegionRole::Selected,
                                precision: AfPrecision::Exact,
                                label: Some("Target Area".to_string()),
                            });
                        }
                    }
                }

                if let Some(rect) = af_box_to_norm(&ab) {
                    summary.af_regions.push(AfRegion {
                        rect,
                        role: AfRegionRole::Primary,
                        precision: AfPrecision::Exact,
                        label: None,
                    });
                }
                if summary.af_area_mode.is_none() {
                    summary.af_area_mode = Some(
                        if has_distinct_target && !(subject_detect_on || face_detect_on) {
                            AfAreaMode::WideArea
                        } else {
                            AfAreaMode::Single
                        },
                    );
                }
            }
        }
    }

    summary.af_regions.extend(subject_detect_faces);

    if summary.af_regions.is_empty() {
        if let Some(entry) = af_point_selected_entry {
            if let Some(rats) = reader.entry_rational_list(entry, 5) {
                if rats.len() >= 3 {
                    let (nx, dx) = rats[1];
                    let (ny, dy) = rats[2];
                    if dx > 0 && dy > 0 {
                        let cx = (nx as f32 / dx as f32).clamp(0.0, 1.0);
                        let cy = (ny as f32 / dy as f32).clamp(0.0, 1.0);
                        let rect = NormRect::from_center_size(cx, cy, 0.04, 0.05);
                        summary.af_regions.push(AfRegion {
                            rect,
                            role: AfRegionRole::Primary,
                            precision: AfPrecision::GridApprox,
                            label: None,
                        });
                    }
                }
            }
        }
    }

    color_space
}

fn parse_focus_info_ifd(reader: &TiffReader<'_>, offset: u32, summary: &mut NikonExifSummary) {
    let Ok((entries, _)) = reader.read_ifd(offset) else {
        return;
    };
    for entry in &entries {
        if entry.tag == TAG_FI_FOCUS_DISTANCE {
            let meters = if entry.field_type == 5 {
                reader.entry_rational(entry).and_then(|(num, _den)| {
                    if num > 0 && num != u32::MAX {
                        // ExifTool Olympus.pm: numerator is consistently in mm regardless of den (1 on E-1, 10 on E-300/OM-1).
                        Some(f64::from(num) / 1000.0)
                    } else {
                        None
                    }
                })
            } else if entry.field_type == 3 {
                reader.entry_u16(entry).map(|v| f64::from(v) / 1000.0)
            } else {
                None
            };
            if let Some(m) = meters {
                if m.is_finite() && m > 0.0 && m < 1000.0 {
                    summary.focus_distance_m = Some(m as f32);
                }
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::meta::test_util::{build_ifd, u16_bytes, u32_bytes, RawIfdEntry};

    #[test]
    fn olympus_parses_lens_model_color_space_and_picture_mode() {
        let mut mn = b"OM SYSTEM\0\0\0II\x04\x00".to_vec();
        let top_ifd_off = 16usize;
        let lens = b"M.ZUIKO DIGITAL ED 90mm F3.5 Macro IS PRO\0".to_vec();

        // Reserve top IFD space (2 entries = 2 + 24 + 4 = 30 bytes)
        mn.resize(top_ifd_off + 30, 0);

        let eq_off = build_ifd(
            &mut mn,
            &[RawIfdEntry {
                tag: TAG_EQ_LENS_MODEL,
                field_type: 2,
                count: lens.len() as u32,
                inline_or_data: lens,
            }],
            0,
            true,
            0,
        );
        let cs_off = build_ifd(
            &mut mn,
            &[
                RawIfdEntry {
                    tag: TAG_CS_COLOR_SPACE,
                    field_type: 3,
                    count: 1,
                    inline_or_data: u16_bytes(1, true), // AdobeRGB
                },
                RawIfdEntry {
                    tag: TAG_CS_PICTURE_MODE,
                    field_type: 3,
                    count: 1,
                    inline_or_data: u16_bytes(2, true), // Natural
                },
            ],
            0,
            true,
            0,
        );

        let mut top_buf = Vec::new();
        let _ = build_ifd(
            &mut top_buf,
            &[
                RawIfdEntry {
                    tag: TAG_OLY_EQUIPMENT_IFD,
                    field_type: 13,
                    count: 1,
                    inline_or_data: u32_bytes(eq_off, true),
                },
                RawIfdEntry {
                    tag: TAG_OLY_CAMERA_SETTINGS_IFD,
                    field_type: 13,
                    count: 1,
                    inline_or_data: u32_bytes(cs_off, true),
                },
            ],
            0,
            true,
            0,
        );
        mn[top_ifd_off..top_ifd_off + 30].copy_from_slice(&top_buf[..30]);

        let outer = TiffReader {
            data: &mn,
            endian: Endian::Little,
            ifd0_offset: 0,
        };
        let mut summary = NikonExifSummary::default();
        let cs = parse_olympus_makernote(&outer, 0, &mn, &mut summary);
        assert_eq!(cs, Some(ColorSpace::AdobeRgb));
        assert_eq!(
            summary.lens_model.as_deref(),
            Some("M.ZUIKO DIGITAL ED 90mm F3.5 Macro IS PRO")
        );
        assert_eq!(summary.picture_mode.as_deref(), Some("Natural"));
    }

    #[test]
    fn olympus_af_target_info_parses_selected_target_and_primary_focus_area() {
        let mut mn = b"OM SYSTEM\0\0\0II\x04\x00".to_vec();
        let top_ifd_off = 16usize;
        mn.resize(top_ifd_off + 18, 0);

        let target_vals: [u16; 10] = [
            640, 480, // frame_w, frame_h
            300, 220, 40, 40, // focus area
            200, 140, 240, 200, // selected target area
        ];
        let mut target_bytes = Vec::with_capacity(20);
        for v in target_vals {
            target_bytes.extend_from_slice(&v.to_le_bytes());
        }
        let cs_off = build_ifd(
            &mut mn,
            &[RawIfdEntry {
                tag: TAG_CS_AF_TARGET_INFO,
                field_type: 3,
                count: 10,
                inline_or_data: target_bytes,
            }],
            0,
            true,
            0,
        );
        let mut top_buf = Vec::new();
        let _ = build_ifd(
            &mut top_buf,
            &[RawIfdEntry {
                tag: TAG_OLY_CAMERA_SETTINGS_IFD,
                field_type: 13,
                count: 1,
                inline_or_data: u32_bytes(cs_off, true),
            }],
            0,
            true,
            0,
        );
        mn[top_ifd_off..top_ifd_off + 18].copy_from_slice(&top_buf[..18]);

        let outer = TiffReader {
            data: &mn,
            endian: Endian::Little,
            ifd0_offset: 0,
        };
        let mut summary = NikonExifSummary::default();
        parse_olympus_makernote(&outer, 0, &mn, &mut summary);
        assert_eq!(summary.af_regions.len(), 2);
        assert_eq!(summary.af_regions[0].role, AfRegionRole::Selected);
        assert_eq!(summary.af_regions[1].role, AfRegionRole::Primary);
        assert_eq!(summary.af_area_mode, Some(AfAreaMode::WideArea));
    }

    #[test]
    fn olympus_af_not_used_and_subject_detect_info_and_hides_selected_target() {
        let build_mn_with_cs = |cs_entries: Vec<RawIfdEntry>| -> Vec<u8> {
            let mut mn = b"OM SYSTEM\0\0\0II\x04\x00".to_vec();
            let top_ifd_off = 16usize;
            mn.resize(top_ifd_off + 18, 0);
            let cs_off = build_ifd(&mut mn, &cs_entries, 0, true, 0);
            let mut top_buf = Vec::new();
            let _ = build_ifd(
                &mut top_buf,
                &[RawIfdEntry {
                    tag: TAG_OLY_CAMERA_SETTINGS_IFD,
                    field_type: 13,
                    count: 1,
                    inline_or_data: u32_bytes(cs_off, true),
                }],
                0,
                true,
                0,
            );
            mn[top_ifd_off..top_ifd_off + 18].copy_from_slice(&top_buf[..18]);
            mn
        };
        let to_u16_bytes = |vals: &[u16]| -> Vec<u8> {
            let mut b = Vec::with_capacity(vals.len() * 2);
            for v in vals {
                b.extend_from_slice(&v.to_le_bytes());
            }
            b
        };

        let target_bytes = to_u16_bytes(&[640, 480, 300, 220, 40, 40, 200, 140, 240, 200]);

        // 1. AF Not Used (0x0302 = 0, including multi-element SHORT array) clears af_regions and af_box
        let mn_unused = build_mn_with_cs(vec![
            RawIfdEntry {
                tag: TAG_CS_FOCUS_MODE,
                field_type: 3,
                count: 2,
                inline_or_data: to_u16_bytes(&[0, 0]), // S-AF
            },
            RawIfdEntry {
                tag: TAG_CS_FOCUS_PROCESS,
                field_type: 3,
                count: 2,
                inline_or_data: to_u16_bytes(&[0, 1]), // AF Not Used in multi-element SHORT[2]
            },
            RawIfdEntry {
                tag: TAG_CS_AF_TARGET_INFO,
                field_type: 3,
                count: 10,
                inline_or_data: target_bytes.clone(),
            },
        ]);
        let outer_unused = TiffReader {
            data: &mn_unused,
            endian: Endian::Little,
            ifd0_offset: 0,
        };
        let mut s_unused = NikonExifSummary::default();
        parse_olympus_makernote(&outer_unused, 0, &mn_unused, &mut s_unused);
        assert!(s_unused.af_regions.is_empty());
        assert_eq!(s_unused.af_box, None);

        // 2. SubjectDetectInfo (0x030B) + AISubjectTracking (0x0309) ON hides Selected Target Area
        let subject_bytes = to_u16_bytes(&[
            640, 480, // fw, fh
            100, 80, 120, 160, // subject
            140, 100, 30, 30, // subject detail (e.g. eye)
            1,  // status
        ]);
        let mn_subj = build_mn_with_cs(vec![
            RawIfdEntry {
                tag: TAG_CS_FOCUS_MODE,
                field_type: 3,
                count: 2,
                inline_or_data: to_u16_bytes(&[4, 0x0020]), // C-AF+TR + Face Detect bit
            },
            RawIfdEntry {
                tag: TAG_CS_AI_SUBJECT_TRACKING,
                field_type: 3,
                count: 1,
                inline_or_data: u16_bytes(1, true),
            },
            RawIfdEntry {
                tag: TAG_CS_AF_TARGET_INFO,
                field_type: 3,
                count: 10,
                inline_or_data: target_bytes.clone(),
            },
            RawIfdEntry {
                tag: TAG_CS_SUBJECT_DETECT_INFO,
                field_type: 3,
                count: 11,
                inline_or_data: subject_bytes,
            },
        ]);
        let outer_subj = TiffReader {
            data: &mn_subj,
            endian: Endian::Little,
            ifd0_offset: 0,
        };
        let mut s_subj = NikonExifSummary::default();
        parse_olympus_makernote(&outer_subj, 0, &mn_subj, &mut s_subj);
        assert_eq!(s_subj.af_tracking, Some("C-AF+TR")); // must not overwrite C-AF+TR
        assert_eq!(s_subj.af_area_mode, Some(AfAreaMode::Single));
        assert!(
            !s_subj
                .af_regions
                .iter()
                .any(|r| r.role == AfRegionRole::Selected),
            "Selected Target Area must be hidden when Subject Detect is ON"
        );
        assert_eq!(
            s_subj
                .af_regions
                .iter()
                .filter(|r| r.role == AfRegionRole::Primary)
                .count(),
            1
        );
        assert_eq!(
            s_subj
                .af_regions
                .iter()
                .filter(|r| r.role == AfRegionRole::Face)
                .count(),
            2
        );

        // 3. Subject ON without 0x030B falls back to AFSelectedArea as Face (never Selected)
        let mn_no_030b = build_mn_with_cs(vec![
            RawIfdEntry {
                tag: TAG_CS_FOCUS_MODE,
                field_type: 3,
                count: 2,
                inline_or_data: to_u16_bytes(&[1, 0]),
            },
            RawIfdEntry {
                tag: TAG_CS_AI_SUBJECT_TRACKING,
                field_type: 3,
                count: 1,
                inline_or_data: u16_bytes(1, true),
            },
            RawIfdEntry {
                tag: TAG_CS_AF_TARGET_INFO,
                field_type: 3,
                count: 10,
                inline_or_data: target_bytes,
            },
        ]);
        let outer_no_030b = TiffReader {
            data: &mn_no_030b,
            endian: Endian::Little,
            ifd0_offset: 0,
        };
        let mut s_no_030b = NikonExifSummary::default();
        parse_olympus_makernote(&outer_no_030b, 0, &mn_no_030b, &mut s_no_030b);
        assert_eq!(s_no_030b.af_tracking, Some("Subject Detect"));
        assert!(!s_no_030b
            .af_regions
            .iter()
            .any(|r| r.role == AfRegionRole::Selected));
        assert_eq!(
            s_no_030b
                .af_regions
                .iter()
                .filter(|r| r.role == AfRegionRole::Face)
                .count(),
            1
        );
    }
}
