//! Standard EXIF IFD parsing.

use crate::color::ColorSpace;
use crate::meta::frame::af_box_to_norm;
use crate::meta::model::{AfPrecision, AfRegion, AfRegionRole};
use crate::meta::nikon::af_grids::{grid_for_model, point51_label, point51_rect};
use crate::meta::nikon::afinfo2::NikonAfRaw;
use crate::meta::nikon::{parse_nikon_makernote, FocusMode, FocusResult, NikonExifSummary};
use crate::meta::tiff::{TiffReader, TAG_EXIF_IFD, TAG_ORIENTATION};

pub(crate) const TAG_MAKE: u16 = 0x010F;
pub(crate) const TAG_MODEL: u16 = 0x0110;
pub(crate) const TAG_EXPOSURE_TIME: u16 = 0x829A;
pub(crate) const TAG_F_NUMBER: u16 = 0x829D;
pub(crate) const TAG_ISO: u16 = 0x8827;
pub(crate) const TAG_FOCAL_LENGTH: u16 = 0x920A;
pub(crate) const TAG_MAKER_NOTE: u16 = 0x927C;
pub(crate) const TAG_COLOR_SPACE: u16 = 0xA001;
pub(crate) const TAG_LENS_MODEL: u16 = 0xA434;

/// Parses Nikon NEF TIFF/EXIF/MakerNote metadata without decoding raw sensor data.
pub fn parse_nikon_metadata(nef_bytes: &[u8]) -> Result<NikonExifSummary, String> {
    let reader = TiffReader::parse(nef_bytes)?;
    let (ifd0_entries, _) = reader.read_ifd(reader.ifd0_offset)?;

    let mut summary = NikonExifSummary {
        camera_make: None,
        camera_model: None,
        focus_mode: FocusMode::Unknown(String::new()),
        af_area_mode: None,
        af_box: None,
        af_regions: Vec::new(),
        focus_result: FocusResult::Unknown(0xFF),
        orientation: 1,
        f_number: None,
        exposure_time: None,
        iso: None,
        focal_length_mm: None,
        lens_model: None,
        color_space: ColorSpace::Srgb,
        picture_control_name: None,
        picture_control_base: None,
    };

    let mut exif_ifd_offset: Option<u32> = None;

    for entry in &ifd0_entries {
        match entry.tag {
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

    let mut af_raw: Option<NikonAfRaw> = None;

    if let Some(exif_off) = exif_ifd_offset {
        let (exif_entries, _) = reader.read_ifd(exif_off)?;
        let mut mn_color_space: Option<ColorSpace> = None;
        let mut exif_color_space: Option<ColorSpace> = None;

        for entry in &exif_entries {
            match entry.tag {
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
                TAG_MAKER_NOTE => {
                    if let Some(mn_bytes) = reader.entry_bytes(entry) {
                        let (cs, raw) = parse_nikon_makernote(mn_bytes, &mut summary);
                        mn_color_space = cs;
                        if raw.is_some() {
                            af_raw = raw;
                        }
                    }
                }
                _ => {}
            }
        }

        summary.color_space = mn_color_space.or(exif_color_space).unwrap_or(ColorSpace::Srgb);
    }

    if let Some(raw) = af_raw {
        summary.focus_result = if raw.contrast_detect {
            match raw.contrast_detect_in_focus {
                0 => FocusResult::OutOfFocus,
                1 => FocusResult::Focus,
                other => FocusResult::Unknown(other),
            }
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
            }
        }
    }

    Ok(summary)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::meta::nikon::{AfAreaMode, AfBox};
    use crate::meta::preview::extract_largest_jpeg;
    use crate::meta::test_util::{
        build_af_info2_v0400, build_synthetic_nef, build_synthetic_nef_with_model,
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
        assert_eq!(meta_3485.focus_result, FocusResult::NotRecorded);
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
        assert_eq!(meta_3504.focus_result, FocusResult::NotRecorded);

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
        assert_eq!(meta_d3000.focus_result, FocusResult::NotRecorded);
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
