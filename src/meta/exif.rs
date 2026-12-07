//! Standard EXIF IFD parsing.

use crate::color::ColorSpace;
use crate::meta::canon::parse_canon_makernote;
use crate::meta::frame::af_box_to_norm;
use crate::meta::model::{AfPrecision, AfRegion, AfRegionRole};
use crate::meta::nikon::af_grids::{grid_for_model, point51_label, point51_rect};
use crate::meta::nikon::afinfo2::NikonAfRaw;
use crate::meta::nikon::{parse_nikon_makernote, FocusResult, NikonExifSummary};
use crate::meta::olympus::parse_olympus_makernote;
use crate::meta::quirks::{vendor_from_make, Vendor};
use crate::meta::sony::parse_sony_makernote;
use crate::meta::tiff::{IfdEntry, TiffReader, TAG_EXIF_IFD, TAG_ORIENTATION};

pub(crate) const TAG_IMAGE_WIDTH: u16 = 0x0100;
pub(crate) const TAG_IMAGE_LENGTH: u16 = 0x0101;
pub(crate) const TAG_MAKE: u16 = 0x010F;
pub(crate) const TAG_MODEL: u16 = 0x0110;
pub(crate) const TAG_DATE_TIME: u16 = 0x0132;
pub(crate) const TAG_EXPOSURE_TIME: u16 = 0x829A;
pub(crate) const TAG_F_NUMBER: u16 = 0x829D;
pub(crate) const TAG_ISO: u16 = 0x8827;
pub(crate) const TAG_DATE_TIME_ORIGINAL: u16 = 0x9003;
pub(crate) const TAG_CREATE_DATE: u16 = 0x9004;
pub(crate) const TAG_FOCAL_LENGTH: u16 = 0x920A;
pub(crate) const TAG_MAKER_NOTE: u16 = 0x927C;
pub(crate) const TAG_COLOR_SPACE: u16 = 0xA001;
pub(crate) const TAG_EXIF_IMAGE_WIDTH: u16 = 0xA002;
pub(crate) const TAG_EXIF_IMAGE_HEIGHT: u16 = 0xA003;
pub(crate) const TAG_FOCAL_PLANE_X_RES: u16 = 0xA20E;
pub(crate) const TAG_FOCAL_PLANE_RES_UNIT: u16 = 0xA210;
pub(crate) const TAG_FOCAL_LENGTH_35MM: u16 = 0xA405;
pub(crate) const TAG_LENS_MODEL: u16 = 0xA434;

/// Extracts `"YYYY-MM-DD"` from an EXIF ASCII date/time string (`"YYYY:MM:DD HH:MM:SS"` or `"YYYY:MM:DD"`),
/// preserving the camera local date without timezone conversion.
pub fn parse_exif_date(raw: &str) -> Option<String> {
    let trimmed = raw.trim();
    let date_part = match trimmed.split_once(|c: char| c.is_ascii_whitespace()) {
        Some((date, _rest)) => date,
        None => trimmed,
    };
    let bytes = date_part.as_bytes();
    if bytes.len() != 10 || bytes.get(4) != Some(&b':') || bytes.get(7) != Some(&b':') {
        return None;
    }
    let year_str = date_part.get(0..4)?;
    let month_str = date_part.get(5..7)?;
    let day_str = date_part.get(8..10)?;
    if !year_str.bytes().all(|b| b.is_ascii_digit())
        || !month_str.bytes().all(|b| b.is_ascii_digit())
        || !day_str.bytes().all(|b| b.is_ascii_digit())
    {
        return None;
    }
    let year: u16 = year_str.parse().ok()?;
    let month: u8 = month_str.parse().ok()?;
    let day: u8 = day_str.parse().ok()?;
    if !(1900..=2100).contains(&year) || !(1..=12).contains(&month) || !(1..=31).contains(&day) {
        return None;
    }
    Some(format!("{year:04}-{month:02}-{day:02}"))
}

#[derive(Default)]
pub(crate) struct ExifDateCandidates {
    raw_date_time_original: Option<String>,
    raw_create_date: Option<String>,
    raw_date_time: Option<String>,
}

pub(crate) fn apply_ifd0_entries(
    reader: &TiffReader<'_>,
    entries: &[IfdEntry<'_>],
    summary: &mut NikonExifSummary,
    dates: &mut ExifDateCandidates,
) -> Option<u32> {
    let mut exif_ifd_offset: Option<u32> = None;
    let mut ifd0_w: Option<u32> = None;
    let mut ifd0_h: Option<u32> = None;

    for entry in entries {
        match entry.tag {
            TAG_IMAGE_WIDTH => {
                ifd0_w = reader.entry_u32(entry);
            }
            TAG_IMAGE_LENGTH => {
                ifd0_h = reader.entry_u32(entry);
            }
            TAG_MAKE => {
                if let Some(make) = reader.entry_ascii(entry) {
                    if !make.is_empty() {
                        summary.camera_make = Some(make);
                    }
                }
            }
            TAG_MODEL => {
                if let Some(model) = reader.entry_ascii(entry) {
                    if !model.is_empty() {
                        summary.camera_model = Some(model);
                    }
                }
            }
            TAG_DATE_TIME => {
                if let Some(dt) = reader.entry_ascii(entry) {
                    if !dt.is_empty() {
                        dates.raw_date_time = Some(dt);
                    }
                }
            }
            TAG_ORIENTATION => {
                if let Some(orient) = reader.entry_u16(entry) {
                    summary.orientation = orient;
                }
            }
            TAG_EXIF_IFD => {
                exif_ifd_offset = reader.entry_u32(entry);
            }
            _ => {}
        }
    }

    if let (Some(w), Some(h)) = (ifd0_w, ifd0_h) {
        if w > 0 && h > 0 {
            summary.image_dims_exif = Some((w, h));
        }
    }

    summary.vendor = vendor_from_make(summary.camera_make.as_deref().unwrap_or(""));
    exif_ifd_offset
}

pub(crate) fn apply_exif_ifd_entries<'a>(
    reader: &TiffReader<'a>,
    entries: &'a [IfdEntry<'a>],
    summary: &mut NikonExifSummary,
    dates: &mut ExifDateCandidates,
) -> (Option<ColorSpace>, Option<&'a IfdEntry<'a>>) {
    let mut exif_color_space: Option<ColorSpace> = None;
    let mut maker_note_entry: Option<&IfdEntry<'a>> = None;
    let mut exif_w: Option<u32> = None;
    let mut exif_h: Option<u32> = None;
    let mut fp_x_res: Option<f64> = None;
    let mut fp_res_unit: Option<u16> = None;

    for entry in entries {
        match entry.tag {
            TAG_DATE_TIME_ORIGINAL => {
                if let Some(dt) = reader.entry_ascii(entry) {
                    if !dt.is_empty() {
                        dates.raw_date_time_original = Some(dt);
                    }
                }
            }
            TAG_CREATE_DATE => {
                if let Some(dt) = reader.entry_ascii(entry) {
                    if !dt.is_empty() {
                        dates.raw_create_date = Some(dt);
                    }
                }
            }
            TAG_EXPOSURE_TIME => {
                if let Some((num, den)) = reader.entry_rational(entry) {
                    if den != 0 {
                        summary.exposure_time = Some((num, den));
                    }
                }
            }
            TAG_F_NUMBER => {
                if let Some((num, den)) = reader.entry_rational(entry) {
                    if den != 0 {
                        summary.f_number = Some(f64::from(num) / f64::from(den));
                    }
                }
            }
            TAG_ISO => {
                summary.iso = reader.entry_u32(entry);
            }
            TAG_FOCAL_LENGTH => {
                if let Some((num, den)) = reader.entry_rational(entry) {
                    if den != 0 {
                        summary.focal_length_mm = Some(f64::from(num) / f64::from(den));
                    }
                }
            }
            TAG_FOCAL_LENGTH_35MM => {
                if let Some(val) = reader.entry_u32(entry) {
                    if val > 0 {
                        summary.focal_length_35mm = Some(val as f32);
                    }
                }
            }
            TAG_LENS_MODEL => {
                if let Some(model) = reader.entry_ascii(entry) {
                    if !model.is_empty() {
                        summary.lens_model = Some(model);
                    }
                }
            }
            TAG_COLOR_SPACE => {
                if let Some(val) = reader.entry_u16(entry) {
                    exif_color_space = Some(if val == 2 {
                        ColorSpace::AdobeRgb
                    } else {
                        ColorSpace::Srgb
                    });
                }
            }
            TAG_EXIF_IMAGE_WIDTH => {
                exif_w = reader.entry_u32(entry);
            }
            TAG_EXIF_IMAGE_HEIGHT => {
                exif_h = reader.entry_u32(entry);
            }
            TAG_FOCAL_PLANE_X_RES => {
                if let Some((num, den)) = reader.entry_rational(entry) {
                    if den > 0 && num > 0 {
                        fp_x_res = Some(f64::from(num) / f64::from(den));
                    }
                }
            }
            TAG_FOCAL_PLANE_RES_UNIT => {
                fp_res_unit = reader.entry_u16(entry);
            }
            TAG_MAKER_NOTE => {
                maker_note_entry = Some(entry);
            }
            _ => {}
        }
    }

    if let (Some(w), Some(h)) = (exif_w, exif_h) {
        if w > 0 && h > 0 {
            summary.image_dims_exif = Some((w, h));
        }
    }
    if let Some(res) = fp_x_res {
        let mm_per_unit = match fp_res_unit {
            Some(2) => Some(25.4),
            Some(3) => Some(10.0),
            Some(4) => Some(1.0),
            _ => None,
        };
        if let Some(div) = mm_per_unit {
            let ppmm = res / div;
            if ppmm.is_finite() && ppmm > 10.0 && ppmm < 2000.0 {
                summary.focal_plane_x_res_ppmm = Some(ppmm);
            }
        }
    }

    (exif_color_space, maker_note_entry)
}

pub(crate) fn finalize_capture_dates(summary: &mut NikonExifSummary, dates: ExifDateCandidates) {
    let date_candidates = [
        dates.raw_date_time_original,
        dates.raw_create_date,
        dates.raw_date_time,
    ];
    let mut chosen_raw: Option<String> = None;
    let mut chosen_date: Option<String> = None;
    for raw in date_candidates.iter().flatten() {
        if let Some(parsed) = parse_exif_date(raw) {
            chosen_raw = Some(raw.clone());
            chosen_date = Some(parsed);
            break;
        }
    }
    if chosen_raw.is_none() {
        chosen_raw = date_candidates.into_iter().flatten().next();
    }
    summary.capture_date = chosen_date;
    summary.capture_datetime_raw = chosen_raw;
}

/// Parses Nikon NEF / Sony ARW / Canon CR2/CR3 / Olympus ORF TIFF/EXIF/MakerNote metadata without decoding raw sensor data.
pub fn parse_nikon_metadata(nef_bytes: &[u8]) -> Result<NikonExifSummary, String> {
    if crate::meta::cr3::is_cr3(nef_bytes) {
        return crate::meta::cr3::parse_cr3_metadata(nef_bytes);
    }

    let reader = TiffReader::parse(nef_bytes)?;
    let (ifd0_entries, _) = reader.read_ifd(reader.ifd0_offset)?;

    let mut summary = NikonExifSummary::default();
    let mut dates = ExifDateCandidates::default();
    let exif_ifd_offset = apply_ifd0_entries(&reader, &ifd0_entries, &mut summary, &mut dates);

    let mut af_raw: Option<NikonAfRaw> = None;

    if let Some(exif_off) = exif_ifd_offset {
        let (exif_entries, _) = reader.read_ifd(exif_off)?;
        let (exif_color_space, maker_note_entry) =
            apply_exif_ifd_entries(&reader, &exif_entries, &mut summary, &mut dates);
        let mut mn_color_space: Option<ColorSpace> = None;

        if summary.vendor == Vendor::Other {
            if let Some(entry) = maker_note_entry {
                if reader
                    .entry_bytes(entry)
                    .is_some_and(|mn_bytes| mn_bytes.starts_with(b"Nikon\0"))
                {
                    summary.vendor = Vendor::Nikon;
                }
            }
        }

        match summary.vendor {
            Vendor::Nikon => {
                if let Some(entry) = maker_note_entry {
                    if let Some(mn_bytes) = reader.entry_bytes(entry) {
                        let (cs, raw) = parse_nikon_makernote(mn_bytes, &mut summary);
                        mn_color_space = cs;
                        if raw.is_some() {
                            af_raw = raw;
                        }
                    }
                }
            }
            Vendor::Sony => {
                summary.focus_result = FocusResult::NotRecorded;
                if let Some(entry) = maker_note_entry {
                    let total_bytes = TiffReader::type_size(entry.field_type)
                        .and_then(|s| (entry.count as usize).checked_mul(s));
                    if total_bytes.is_some_and(|t| t > 4) {
                        if let Some(maker_value_offset) =
                            reader.endian.read_u32(entry.value_or_offset)
                        {
                            parse_sony_makernote(&reader, maker_value_offset, &mut summary);
                        }
                    }
                }
            }
            Vendor::Canon => {
                summary.focus_result = FocusResult::NotRecorded;
                if let Some(entry) = maker_note_entry {
                    let total_bytes = TiffReader::type_size(entry.field_type)
                        .and_then(|s| (entry.count as usize).checked_mul(s));
                    if total_bytes.is_some_and(|t| t > 4) {
                        if let Some(mn_off) = reader.endian.read_u32(entry.value_or_offset) {
                            parse_canon_makernote(&reader, mn_off, &mut summary);
                        }
                    }
                }
            }
            Vendor::Olympus => {
                summary.focus_result = FocusResult::NotRecorded;
                if let Some(entry) = maker_note_entry {
                    if let Some((mn_off, mn_bytes)) = reader.entry_offset_and_available_bytes(entry)
                    {
                        mn_color_space =
                            parse_olympus_makernote(&reader, mn_off, mn_bytes, &mut summary);
                    }
                }
            }
            Vendor::Other => {
                summary.focus_result = FocusResult::NotRecorded;
            }
        }

        summary.color_space = mn_color_space.or(exif_color_space).unwrap_or(ColorSpace::Srgb);
    }

    finalize_capture_dates(&mut summary, dates);

    if let Some(raw) = af_raw {
        summary.focus_result = if raw.contrast_detect {
            match raw.contrast_detect_in_focus {
                0 => FocusResult::OutOfFocus,
                1 => FocusResult::Focus,
                other => FocusResult::Unknown(other),
            }
        } else if let Some(res) = raw.phase_detect_focus_result {
            res
        } else {
            FocusResult::NotRecorded
        };

        summary.af_regions.clear();
        if let Some(ab) = raw.exact_box {
            summary.af_box = Some(ab);
            if let Some(rect) = af_box_to_norm(&ab) {
                summary.af_regions.push(AfRegion {
                    rect,
                    role: AfRegionRole::Selected,
                    precision: AfPrecision::Exact,
                    label: None,
                });
            }
        } else {
            summary.af_box = None;
            if raw.phase_detect == 1 {
                if let Some(grid) = summary.camera_model.as_deref().and_then(grid_for_model) {
                    let mut primary_label: Option<&'static str> = None;
                    if raw.primary_point != 0 {
                        if let Some(label) = point51_label(raw.primary_point) {
                            if let Some(rect) = point51_rect(grid, label) {
                                summary.af_regions.push(AfRegion {
                                    rect,
                                    role: AfRegionRole::Primary,
                                    precision: AfPrecision::GridApprox,
                                    label: Some(label.to_string()),
                                });
                                primary_label = Some(label);
                            }
                        }
                    }
                    for pt in raw.used_points {
                        if let Some(label) = point51_label(pt) {
                            if primary_label == Some(label) {
                                continue;
                            }
                            if let Some(rect) = point51_rect(grid, label) {
                                summary.af_regions.push(AfRegion {
                                    rect,
                                    role: AfRegionRole::Used,
                                    precision: AfPrecision::GridApprox,
                                    label: Some(label.to_string()),
                                });
                            }
                        }
                    }
                }
            } else if raw.phase_detect == 7 {
                if let Some(grid) = summary.camera_model.as_deref().and_then(grid_for_model) {
                    let mut primary_label: Option<String> = None;
                    if raw.primary_point != 0 {
                        if let Some(label) = crate::meta::nikon::point153_label(raw.primary_point) {
                            if let Some(rect) = crate::meta::nikon::point153_rect(grid, &label) {
                                summary.af_regions.push(AfRegion {
                                    rect,
                                    role: AfRegionRole::Primary,
                                    precision: AfPrecision::GridApprox,
                                    label: Some(label.clone()),
                                });
                                primary_label = Some(label);
                            }
                        }
                    }
                    for pt in raw.used_points {
                        if let Some(label) = crate::meta::nikon::point153_label(pt) {
                            if primary_label.as_deref() == Some(label.as_str()) {
                                continue;
                            }
                            if let Some(rect) = crate::meta::nikon::point153_rect(grid, &label) {
                                summary.af_regions.push(AfRegion {
                                    rect,
                                    role: AfRegionRole::Used,
                                    precision: AfPrecision::GridApprox,
                                    label: Some(label),
                                });
                            }
                        }
                    }
                }
            }
        }
    }

    Ok(summary)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::meta::nikon::{AfAreaMode, AfBox, FocusMode};
    use crate::meta::preview::extract_largest_jpeg;
    use crate::meta::test_util::{
        build_af_info2_v0400, build_ifd, build_synthetic_nef, build_synthetic_nef_with_model,
        u16_bytes, u32_bytes, RawIfdEntry,
    };

    #[test]
    fn test_synthetic_dbj1934_metadata_and_largest_jpeg() {
        let af_info2 = build_af_info2_v0400(true, 207, 8256, 5504, 4142, 2763, 418, 418, 1);
        let thumb_jpeg = vec![0xFF, 0xD8, 0xFF, 0xE0, 0x00, 0x10, 0xFF, 0xD9];
        let mut full_jpeg = vec![0xFF, 0xD8, 0xFF, 0xE1, 0x00, 0x20];
        full_jpeg.resize(256, 0xAA);
        full_jpeg.extend_from_slice(&[0xFF, 0xD9]);

        let nef = build_synthetic_nef(
            true,
            true,
            b"AF-C  ",
            &af_info2,
            &thumb_jpeg,
            &full_jpeg,
        );

        let meta = parse_nikon_metadata(&nef).expect("valid synthetic NEF");
        assert_eq!(meta.focus_mode, FocusMode::AfC);
        assert_eq!(meta.af_area_mode, Some(AfAreaMode::Tracking3D));
        assert_eq!(
            meta.af_box,
            Some(AfBox {
                x: 4142,
                y: 2763,
                w: 418,
                h: 418,
                af_image_w: 8256,
                af_image_h: 5504,
            })
        );
        assert_eq!(meta.focus_result, FocusResult::Focus);
        assert_eq!(meta.af_regions.len(), 1);
        assert_eq!(meta.af_regions[0].role, AfRegionRole::Selected);
        assert_eq!(meta.af_regions[0].precision, AfPrecision::Exact);
        assert_eq!(meta.af_regions[0].label, None);
        assert_eq!(meta.orientation, 1);
        assert_eq!(meta.f_number, Some(4.5));
        assert_eq!(meta.exposure_time, Some((1, 2000)));
        assert_eq!(meta.iso, Some(640));
        assert_eq!(meta.focal_length_mm, Some(400.0));
        assert_eq!(
            meta.lens_model.as_deref(),
            Some("NIKKOR Z 400mm f/4.5 VR S")
        );

        let extracted = extract_largest_jpeg(&nef).expect("largest jpeg found");
        assert_eq!(extracted, full_jpeg.as_slice());
    }

    #[test]
    fn test_manual_focus_big_endian_and_zero_box() {
        let af_info2 = build_af_info2_v0400(false, 192, 8256, 5504, 100, 200, 0, 0, 0);
        let thumb_jpeg = vec![0xFF, 0xD8, 0x11, 0x22];
        let full_jpeg = vec![0xFF, 0xD8, 0x33, 0x44, 0x55, 0xFF, 0xD9];

        let nef = build_synthetic_nef(
            true,
            false,
            b"manual\0",
            &af_info2,
            &thumb_jpeg,
            &full_jpeg,
        );

        let meta = parse_nikon_metadata(&nef).expect("valid BE makernote");
        assert_eq!(meta.focus_mode, FocusMode::Manual);
        assert_eq!(meta.af_area_mode, Some(AfAreaMode::Pinpoint));
        assert_eq!(meta.af_box, None);
        assert!(meta.af_regions.is_empty());
        assert_eq!(meta.focus_result, FocusResult::OutOfFocus);
        assert_eq!(extract_largest_jpeg(&nef), Some(full_jpeg.as_slice()));
    }

    #[test]
    fn test_d300s_v0100_synthetic_nef() {
        let thumb_jpeg = vec![0xFF, 0xD8, 0x11, 0x22, 0xFF, 0xD9];
        let full_jpeg = vec![0xFF, 0xD8, 0x33, 0x44, 0x55, 0xFF, 0xD9];

        // DSC_3485: DynamicPoints(51), primary C6 (1), used C6 (1)
        let dsc_3485: [u8; 30] = [
            0x30, 0x31, 0x30, 0x30, 0x00, 0x06, 0x01, 0x01, 0x01, 0x00, 0x00, 0x00, 0x00, 0x00,
            0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00,
            0x00, 0x00,
        ];
        let nef_3485 = build_synthetic_nef_with_model(
            false,
            false,
            b"AF-C  ",
            &dsc_3485,
            &thumb_jpeg,
            &full_jpeg,
            Some(b"NIKON D300S\0"),
        );
        let meta_3485 = parse_nikon_metadata(&nef_3485).expect("valid D300S NEF");
        assert_eq!(meta_3485.camera_model.as_deref(), Some("NIKON D300S"));
        assert_eq!(meta_3485.af_area_mode, Some(AfAreaMode::DynamicPoints(51)));
        assert_eq!(meta_3485.af_box, None);
        assert_eq!(meta_3485.focus_result, FocusResult::Focus);
        assert_eq!(meta_3485.af_regions.len(), 1);
        assert_eq!(meta_3485.af_regions[0].role, AfRegionRole::Primary);
        assert_eq!(meta_3485.af_regions[0].precision, AfPrecision::GridApprox);
        assert_eq!(meta_3485.af_regions[0].label.as_deref(), Some("C6"));

        // DSC_3504: byte 8 = 0x00 -> used [] -> exactly one Primary region
        let mut dsc_3504 = dsc_3485;
        dsc_3504[8] = 0x00;
        let nef_3504 = build_synthetic_nef_with_model(
            false,
            false,
            b"AF-S  ",
            &dsc_3504,
            &thumb_jpeg,
            &full_jpeg,
            Some(b"NIKON D300S\0"),
        );
        let meta_3504 = parse_nikon_metadata(&nef_3504).expect("valid D300S NEF");
        assert_eq!(meta_3504.af_regions.len(), 1);
        assert_eq!(meta_3504.af_regions[0].role, AfRegionRole::Primary);
        assert_eq!(meta_3504.af_regions[0].label.as_deref(), Some("C6"));
        assert_eq!(meta_3504.af_box, None);
        assert_eq!(meta_3504.focus_result, FocusResult::OutOfFocus);

        // Multi-used: byte 8 = 0x03 (C6 + B6) -> Primary C6 and Used B6
        let mut multi = dsc_3485;
        multi[8] = 0x03;
        let nef_multi = build_synthetic_nef_with_model(
            false,
            false,
            b"AF-C  ",
            &multi,
            &thumb_jpeg,
            &full_jpeg,
            Some(b"NIKON D300S\0"),
        );
        let meta_multi = parse_nikon_metadata(&nef_multi).expect("valid D300S multi NEF");
        assert_eq!(meta_multi.af_regions.len(), 2);
        assert_eq!(meta_multi.af_regions[0].role, AfRegionRole::Primary);
        assert_eq!(meta_multi.af_regions[0].label.as_deref(), Some("C6"));
        assert_eq!(meta_multi.af_regions[1].role, AfRegionRole::Used);
        assert_eq!(meta_multi.af_regions[1].label.as_deref(), Some("B6"));
        assert_eq!(meta_multi.af_regions[1].precision, AfPrecision::GridApprox);

        // D3000 must not match 51-point grid
        let nef_d3000 = build_synthetic_nef_with_model(
            false,
            false,
            b"AF-S  ",
            &dsc_3485,
            &thumb_jpeg,
            &full_jpeg,
            Some(b"NIKON D3000\0"),
        );
        let meta_d3000 = parse_nikon_metadata(&nef_d3000).expect("valid D3000 NEF");
        assert_eq!(meta_d3000.camera_model.as_deref(), Some("NIKON D3000"));
        assert!(meta_d3000.af_regions.is_empty());
        assert_eq!(meta_d3000.af_box, None);
        assert_eq!(meta_d3000.focus_result, FocusResult::Focus);
    }

    #[test]
    fn test_v0100_contrast_detect_without_box() {
        let thumb_jpeg = vec![0xFF, 0xD8, 0x11, 0x22, 0xFF, 0xD9];
        let full_jpeg = vec![0xFF, 0xD8, 0x33, 0x44, 0x55, 0xFF, 0xD9];

        let mut cd_no_box = [0u8; 30];
        cd_no_box[0..4].copy_from_slice(b"0100");
        cd_no_box[0x04] = 1; // ContrastDetectAF = 1
        cd_no_box[0x05] = 1; // Contrast-detect (normal area)
        cd_no_box[0x06] = 0; // PhaseDetectAF = 0
        cd_no_box[0x1C] = 1; // ContrastDetectAFInFocus = 1

        let nef = build_synthetic_nef_with_model(
            false,
            false,
            b"AF-S  ",
            &cd_no_box,
            &thumb_jpeg,
            &full_jpeg,
            Some(b"NIKON D300S\0"),
        );
        let meta = parse_nikon_metadata(&nef).expect("valid contrast-detect v0100 NEF");
        assert_eq!(meta.focus_result, FocusResult::Focus);
        assert_eq!(meta.af_box, None);
        assert!(meta.af_regions.is_empty());
    }

    #[test]
    fn test_parse_exif_date() {
        assert_eq!(
            parse_exif_date("2024:05:18 14:32:09"),
            Some("2024-05-18".to_string())
        );
        assert_eq!(
            parse_exif_date(" 2024:12:31 "),
            Some("2024-12-31".to_string())
        );
        assert_eq!(parse_exif_date("1900:01:01 00:00:00"), Some("1900-01-01".to_string()));
        assert_eq!(parse_exif_date("2100:12:31 23:59:59"), Some("2100-12-31".to_string()));

        assert_eq!(parse_exif_date("0000:00:00 00:00:00"), None);
        assert_eq!(parse_exif_date("    :  :     :  :  "), None);
        assert_eq!(parse_exif_date("1899:12:31 23:59:59"), None);
        assert_eq!(parse_exif_date("2101:01:01 00:00:00"), None);
        assert_eq!(parse_exif_date("2024:00:10 12:00:00"), None);
        assert_eq!(parse_exif_date("2024:13:10 12:00:00"), None);
        assert_eq!(parse_exif_date("2024:05:00 12:00:00"), None);
        assert_eq!(parse_exif_date("2024:05:32 12:00:00"), None);
        assert_eq!(parse_exif_date("2024-05-18 12:00:00"), None);
        assert_eq!(parse_exif_date("2024:05:180"), None);
        assert_eq!(parse_exif_date(""), None);
    }

    #[test]
    fn test_exif_capture_date_priority_and_fallback() {
        let ascii_entry = |tag: u16, val: &[u8]| RawIfdEntry {
            tag,
            field_type: 2,
            count: val.len() as u32,
            inline_or_data: val.to_vec(),
        };
        let build_with_dates =
            |ifd0_dt: Option<&[u8]>, orig_dt: Option<&[u8]>, create_dt: Option<&[u8]>| -> Vec<u8> {
                let mut nef = Vec::new();
                nef.extend_from_slice(b"II");
                nef.extend_from_slice(&u16_bytes(0x002A, true));
                let ifd0_ptr = nef.len();
                nef.extend_from_slice(&[0u8; 4]);

                let mut exif_entries = Vec::new();
                if let Some(v) = orig_dt {
                    exif_entries.push(ascii_entry(TAG_DATE_TIME_ORIGINAL, v));
                }
                if let Some(v) = create_dt {
                    exif_entries.push(ascii_entry(TAG_CREATE_DATE, v));
                }
                let exif_off = build_ifd(&mut nef, &exif_entries, 0, true, 0);

                let mut ifd0_entries = Vec::new();
                if let Some(v) = ifd0_dt {
                    ifd0_entries.push(ascii_entry(TAG_DATE_TIME, v));
                }
                ifd0_entries.push(RawIfdEntry {
                    tag: TAG_EXIF_IFD,
                    field_type: 4,
                    count: 1,
                    inline_or_data: u32_bytes(exif_off, true),
                });
                let ifd0_off = build_ifd(&mut nef, &ifd0_entries, 0, true, 0);
                nef[ifd0_ptr..ifd0_ptr + 4].copy_from_slice(&u32_bytes(ifd0_off, true));
                nef
            };

        // 1. DateTimeOriginal takes highest priority
        let nef_all = build_with_dates(
            Some(b"2024:01:03 10:00:00\0"),
            Some(b"2024:01:01 08:00:00\0"),
            Some(b"2024:01:02 09:00:00\0"),
        );
        let meta_all = parse_nikon_metadata(&nef_all).expect("valid NEF with all 3 date tags");
        assert_eq!(meta_all.capture_date.as_deref(), Some("2024-01-01"));
        assert_eq!(
            meta_all.capture_datetime_raw.as_deref(),
            Some("2024:01:01 08:00:00")
        );

        // 2. Falls back to CreateDate when DateTimeOriginal is absent
        let nef_create = build_with_dates(
            Some(b"2024:01:03 10:00:00\0"),
            None,
            Some(b"2024:01:02 09:00:00\0"),
        );
        let meta_create = parse_nikon_metadata(&nef_create).expect("valid NEF with CreateDate");
        assert_eq!(meta_create.capture_date.as_deref(), Some("2024-01-02"));
        assert_eq!(
            meta_create.capture_datetime_raw.as_deref(),
            Some("2024:01:02 09:00:00")
        );

        // 3. Falls back to IFD0 DateTime when EXIF IFD date tags are absent
        let nef_ifd0 = build_with_dates(Some(b"2024:01:03 10:00:00\0"), None, None);
        let meta_ifd0 = parse_nikon_metadata(&nef_ifd0).expect("valid NEF with DateTime");
        assert_eq!(meta_ifd0.capture_date.as_deref(), Some("2024-01-03"));
        assert_eq!(
            meta_ifd0.capture_datetime_raw.as_deref(),
            Some("2024:01:03 10:00:00")
        );

        // 4. Invalid DateTimeOriginal falls back to valid CreateDate
        let nef_invalid_orig = build_with_dates(
            Some(b"2024:01:03 10:00:00\0"),
            Some(b"0000:00:00 00:00:00\0"),
            Some(b"2024:01:02 09:00:00\0"),
        );
        let meta_invalid_orig =
            parse_nikon_metadata(&nef_invalid_orig).expect("valid NEF with invalid DateTimeOriginal");
        assert_eq!(
            meta_invalid_orig.capture_date.as_deref(),
            Some("2024-01-02")
        );
        assert_eq!(
            meta_invalid_orig.capture_datetime_raw.as_deref(),
            Some("2024:01:02 09:00:00")
        );
    }

    #[test]
    fn test_nikon_makernote_signature_resolves_vendor_without_make() {
        let af_info2 = build_af_info2_v0400(true, 207, 8256, 5504, 4142, 2763, 418, 418, 1);
        let thumb_jpeg = vec![0xFF, 0xD8, 0xFF, 0xE0, 0x00, 0x10, 0xFF, 0xD9];
        let full_jpeg = vec![0xFF, 0xD8, 0xFF, 0xE1, 0x00, 0x20, 0xFF, 0xD9];

        let nef = build_synthetic_nef(
            true,
            true,
            b"AF-C  ",
            &af_info2,
            &thumb_jpeg,
            &full_jpeg,
        );

        let meta = parse_nikon_metadata(&nef).expect("valid synthetic NEF");
        assert_eq!(meta.camera_make, None);
        assert_eq!(meta.vendor, Vendor::Nikon);
    }

    #[test]
    #[ignore]
    fn test_samples_dir_no_panic() {
        let Ok(dir) = std::env::var("RAWPICKER_SAMPLES") else {
            return;
        };
        let Ok(entries) = std::fs::read_dir(&dir) else {
            return;
        };
        for entry in entries.flatten() {
            let path = entry.path();
            if path
                .extension()
                .and_then(|e| e.to_str())
                .is_some_and(|e| e.eq_ignore_ascii_case("nef"))
            {
                let bytes = std::fs::read(&path).expect("read sample NEF");
                let _ = parse_nikon_metadata(&bytes);
            }
        }
    }
}
