//! Standard EXIF IFD parsing.

use crate::color::ColorSpace;
use crate::meta::nikon::{parse_nikon_makernote, FocusMode, FocusResult, NikonExifSummary};
use crate::meta::tiff::{TiffReader, TAG_EXIF_IFD, TAG_ORIENTATION};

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
        focus_mode: FocusMode::Unknown(String::new()),
        af_area_mode: None,
        af_box: None,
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
                        mn_color_space = parse_nikon_makernote(mn_bytes, &mut summary);
                    }
                }
                _ => {}
            }
        }

        summary.color_space = mn_color_space.or(exif_color_space).unwrap_or(ColorSpace::Srgb);
    }

    Ok(summary)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::meta::nikon::{AfAreaMode, AfBox};
    use crate::meta::preview::extract_largest_jpeg;
    use crate::meta::test_util::{build_af_info2_v0400, build_synthetic_nef};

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
        assert_eq!(meta.focus_result, FocusResult::OutOfFocus);
        assert_eq!(extract_largest_jpeg(&nef), Some(full_jpeg.as_slice()));
    }
}
