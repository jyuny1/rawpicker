//! Nikon Type-3 MakerNote parser and metadata summary types.

pub mod af_grids;
pub mod afinfo2;

pub use af_grids::{grid_for_model, point51_label, point51_rect, AfGridId};
pub use afinfo2::{area_mode_legacy, area_mode_v0400, AfAreaMode};

use crate::color::ColorSpace;
use crate::meta::frame::af_box_to_norm;
use crate::meta::model::{AfPrecision, AfRegion, AfRegionRole};
use crate::meta::quirks::Vendor;
use crate::meta::tiff::TiffReader;
use afinfo2::{parse_af_info2_v0100, parse_af_info2_v0400, NikonAfRaw};

pub(crate) const TAG_MN_FOCUS_MODE: u16 = 0x0007;
pub(crate) const TAG_MN_COLOR_SPACE: u16 = 0x001E;
pub(crate) const TAG_MN_PICTURE_CONTROL_DATA: u16 = 0x0023;
pub(crate) const TAG_MN_AF_INFO_2: u16 = 0x00B7;

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum FocusMode {
    AfS,
    AfC,
    Manual,
    Unknown(String),
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum FocusResult {
    Focus,
    OutOfFocus,
    NotRecorded,
    Unknown(u8),
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct AfBox {
    pub x: u32,
    pub y: u32,
    pub w: u32,
    pub h: u32,
    pub af_image_w: u32,
    pub af_image_h: u32,
}

#[derive(Debug, Clone, PartialEq)]
pub struct NikonExifSummary {
    pub vendor: Vendor,
    pub camera_make: Option<String>,
    pub camera_model: Option<String>,
    pub focus_mode: FocusMode,
    pub af_area_mode: Option<AfAreaMode>,
    pub af_box: Option<AfBox>,
    pub af_regions: Vec<AfRegion>,
    pub focus_result: FocusResult,
    pub orientation: u16,
    pub f_number: Option<f64>,
    pub exposure_time: Option<(u32, u32)>,
    pub iso: Option<u32>,
    pub focal_length_mm: Option<f64>,
    pub focal_length_35mm: Option<f32>,
    pub lens_model: Option<String>,
    pub color_space: ColorSpace,
    pub picture_control_name: Option<String>,
    pub picture_control_base: Option<String>,
    pub creative_style: Option<String>,
    pub af_tracking: Option<&'static str>,
    pub focus_frame_dims: Option<(u32, u32)>,
    pub sony_focus_position2: Option<u8>,
    pub sony_f_number_2: Option<f32>,
    pub focus_distance_m: Option<f32>,
    pub capture_date: Option<String>,
    pub capture_datetime_raw: Option<String>,
}

impl Default for NikonExifSummary {
    fn default() -> Self {
        Self {
            vendor: Vendor::Other,
            camera_make: None,
            camera_model: None,
            focus_mode: FocusMode::Unknown(String::new()),
            af_area_mode: None,
            af_box: None,
            af_regions: Vec::new(),
            focus_result: FocusResult::NotRecorded,
            orientation: 1,
            f_number: None,
            exposure_time: None,
            iso: None,
            focal_length_mm: None,
            focal_length_35mm: None,
            lens_model: None,
            color_space: ColorSpace::Srgb,
            picture_control_name: None,
            picture_control_base: None,
            creative_style: None,
            af_tracking: None,
            focus_frame_dims: None,
            sony_focus_position2: None,
            sony_f_number_2: None,
            focus_distance_m: None,
            capture_date: None,
            capture_datetime_raw: None,
        }
    }
}

fn parse_focus_mode_str(raw: &str) -> FocusMode {
    let trimmed = raw.trim();
    if trimmed.eq_ignore_ascii_case("AF-S") {
        FocusMode::AfS
    } else if trimmed.eq_ignore_ascii_case("AF-C") {
        FocusMode::AfC
    } else if trimmed.eq_ignore_ascii_case("MANUAL") {
        FocusMode::Manual
    } else {
        FocusMode::Unknown(trimmed.to_string())
    }
}

fn parse_picture_control_field(slice: &[u8]) -> Option<String> {
    let before_nul = match slice.iter().position(|&b| b == 0) {
        Some(idx) => slice.get(0..idx)?,
        None => slice,
    };
    let trimmed = String::from_utf8_lossy(before_nul).trim().to_string();
    if trimmed.is_empty() {
        None
    } else {
        Some(trimmed)
    }
}

pub(crate) fn parse_nikon_makernote(
    maker_bytes: &[u8],
    summary: &mut NikonExifSummary,
) -> (Option<ColorSpace>, Option<NikonAfRaw>) {
    // Nikon Type-3 MakerNote:
    // 6 bytes "Nikon\0" + 2-byte version + 2-byte zero pad + embedded TIFF header.
    if maker_bytes.len() < 18 {
        return (None, None);
    }
    if maker_bytes.get(0..6) != Some(b"Nikon\0".as_slice()) {
        return (None, None);
    }
    if maker_bytes.get(8..10) != Some([0u8, 0u8].as_slice()) {
        return (None, None);
    }
    let Some(tiff_slice) = maker_bytes.get(10..) else {
        return (None, None);
    };
    let Ok(mn_reader) = TiffReader::parse(tiff_slice) else {
        return (None, None);
    };
    let Ok((entries, _)) = mn_reader.read_ifd(mn_reader.ifd0_offset) else {
        return (None, None);
    };

    let mut mn_color_space = None;
    let mut af_raw = None;

    for entry in &entries {
        match entry.tag {
            TAG_MN_FOCUS_MODE => {
                if let Some(s) = mn_reader.entry_ascii(entry) {
                    summary.focus_mode = parse_focus_mode_str(&s);
                }
            }
            TAG_MN_COLOR_SPACE => {
                if let Some(val) = mn_reader.entry_u16(entry) {
                    match val {
                        2 => mn_color_space = Some(ColorSpace::AdobeRgb),
                        1 => mn_color_space = Some(ColorSpace::Srgb),
                        _ => {}
                    }
                }
            }
            TAG_MN_PICTURE_CONTROL_DATA => {
                if let Some(pc_bytes) = mn_reader.entry_bytes(entry) {
                    if pc_bytes.len() >= 0x30 {
                        if let Some(name_slice) = pc_bytes.get(0x08..0x1C) {
                            summary.picture_control_name = parse_picture_control_field(name_slice);
                        }
                        if let Some(base_slice) = pc_bytes.get(0x1C..0x30) {
                            summary.picture_control_base = parse_picture_control_field(base_slice);
                        }
                    }
                }
            }
            TAG_MN_AF_INFO_2 => {
                if let Some(af_bytes) = mn_reader.entry_bytes(entry) {
                    match af_bytes.get(0..4) {
                        Some(b"0400") => {
                            if let Some((area_mode, af_box, focus_res)) =
                                parse_af_info2_v0400(af_bytes, mn_reader.endian)
                            {
                                summary.af_area_mode = area_mode;
                                summary.af_box = af_box;
                                summary.focus_result = focus_res;
                                summary.af_regions.clear();
                                if let Some(ab) = af_box {
                                    if let Some(rect) = af_box_to_norm(&ab) {
                                        summary.af_regions.push(AfRegion {
                                            rect,
                                            role: AfRegionRole::Selected,
                                            precision: AfPrecision::Exact,
                                            label: None,
                                        });
                                    }
                                }
                            }
                        }
                        Some(b"0100") => {
                            if let Some((area_mode, raw)) =
                                parse_af_info2_v0100(af_bytes, mn_reader.endian)
                            {
                                summary.af_area_mode = area_mode;
                                af_raw = Some(raw);
                            }
                        }
                        _ => {}
                    }
                }
            }
            _ => {}
        }
    }

    (mn_color_space, af_raw)
}

pub(crate) fn parse_nikon_makernote_color_space(maker_bytes: &[u8]) -> Option<ColorSpace> {
    if maker_bytes.len() < 18 {
        return None;
    }
    if maker_bytes.get(0..6) != Some(b"Nikon\0".as_slice()) {
        return None;
    }
    if maker_bytes.get(8..10) != Some([0u8, 0u8].as_slice()) {
        return None;
    }
    let tiff_slice = maker_bytes.get(10..)?;
    let mn_reader = TiffReader::parse(tiff_slice).ok()?;
    let (entries, _) = mn_reader.read_ifd(mn_reader.ifd0_offset).ok()?;

    for entry in &entries {
        if entry.tag == TAG_MN_COLOR_SPACE {
            if let Some(val) = mn_reader.entry_u16(entry) {
                match val {
                    2 => return Some(ColorSpace::AdobeRgb),
                    1 => return Some(ColorSpace::Srgb),
                    _ => {}
                }
            }
        }
    }
    None
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::meta::exif::{parse_nikon_metadata, TAG_COLOR_SPACE, TAG_MAKER_NOTE};
    use crate::meta::preview::extract_thumbnail_jpeg_from_bytes;
    use crate::meta::test_util::{build_ifd, u16_bytes, u32_bytes, RawIfdEntry};
    use crate::meta::tiff::{
        TAG_EXIF_IFD, TAG_JPEG_INTERCHANGE_FORMAT, TAG_JPEG_INTERCHANGE_FORMAT_LENGTH,
        TAG_SUB_IFDS,
    };

    #[test]
    fn test_nikon_color_space_parsing() {
        let build_with_cs = |mn_cs: Option<u16>, exif_cs: Option<u16>| -> Vec<u8> {
            let mut nef = Vec::new();
            nef.extend_from_slice(b"II");
            nef.extend_from_slice(&u16_bytes(0x002A, true));
            let ifd0_ptr = nef.len();
            nef.extend_from_slice(&[0u8; 4]);

            let thumb = vec![0xFF, 0xD8, 0xFF, 0xE0, 0x00, 0x10, 0xFF, 0xD9];
            let thumb_off = nef.len() as u32;
            nef.extend_from_slice(&thumb);

            let sub_off = build_ifd(
                &mut nef,
                &[
                    RawIfdEntry {
                        tag: TAG_JPEG_INTERCHANGE_FORMAT,
                        field_type: 4,
                        count: 1,
                        inline_or_data: u32_bytes(thumb_off, true),
                    },
                    RawIfdEntry {
                        tag: TAG_JPEG_INTERCHANGE_FORMAT_LENGTH,
                        field_type: 4,
                        count: 1,
                        inline_or_data: u32_bytes(thumb.len() as u32, true),
                    },
                ],
                0,
                true,
                0,
            );

            let mut exif_entries = Vec::new();
            if let Some(v) = exif_cs {
                exif_entries.push(RawIfdEntry {
                    tag: TAG_COLOR_SPACE,
                    field_type: 3,
                    count: 1,
                    inline_or_data: u16_bytes(v, true),
                });
            }
            if let Some(v) = mn_cs {
                let mut mn = Vec::new();
                mn.extend_from_slice(b"Nikon\0");
                mn.extend_from_slice(&[0x02, 0x10, 0x00, 0x00]);
                let offset_base = mn.len();
                mn.extend_from_slice(b"II");
                mn.extend_from_slice(&u16_bytes(0x002A, true));
                mn.extend_from_slice(&u32_bytes(8, true));
                build_ifd(
                    &mut mn,
                    &[RawIfdEntry {
                        tag: TAG_MN_COLOR_SPACE,
                        field_type: 3,
                        count: 1,
                        inline_or_data: u16_bytes(v, true),
                    }],
                    0,
                    true,
                    offset_base,
                );
                exif_entries.push(RawIfdEntry {
                    tag: TAG_MAKER_NOTE,
                    field_type: 7,
                    count: mn.len() as u32,
                    inline_or_data: mn,
                });
            }

            let exif_off = build_ifd(&mut nef, &exif_entries, 0, true, 0);
            let ifd0_off = build_ifd(
                &mut nef,
                &[
                    RawIfdEntry {
                        tag: TAG_SUB_IFDS,
                        field_type: 4,
                        count: 1,
                        inline_or_data: u32_bytes(sub_off, true),
                    },
                    RawIfdEntry {
                        tag: TAG_EXIF_IFD,
                        field_type: 4,
                        count: 1,
                        inline_or_data: u32_bytes(exif_off, true),
                    },
                ],
                0,
                true,
                0,
            );
            nef[ifd0_ptr..ifd0_ptr + 4].copy_from_slice(&u32_bytes(ifd0_off, true));
            nef
        };

        // MakerNote tag 0x001E = 2 -> AdobeRGB (even if ExifIFD 0xA001 = 0xFFFF Uncalibrated)
        let nef_adobe = build_with_cs(Some(2), Some(0xFFFF));
        let meta_adobe = parse_nikon_metadata(&nef_adobe).expect("adobe metadata");
        assert_eq!(meta_adobe.color_space, ColorSpace::AdobeRgb);
        let (_, _, thumb_cs_adobe) =
            extract_thumbnail_jpeg_from_bytes(&nef_adobe).expect("adobe thumb");
        assert_eq!(thumb_cs_adobe, ColorSpace::AdobeRgb);

        // MakerNote tag 0x001E = 1 -> sRGB
        let nef_srgb = build_with_cs(Some(1), Some(2));
        let meta_srgb = parse_nikon_metadata(&nef_srgb).expect("srgb metadata");
        assert_eq!(meta_srgb.color_space, ColorSpace::Srgb);
        let (_, _, thumb_cs_srgb) =
            extract_thumbnail_jpeg_from_bytes(&nef_srgb).expect("srgb thumb");
        assert_eq!(thumb_cs_srgb, ColorSpace::Srgb);

        // Fallback to ExifIFD 0xA001 = 2 -> AdobeRGB when MakerNote 0x001E absent
        let nef_fallback = build_with_cs(None, Some(2));
        let meta_fallback = parse_nikon_metadata(&nef_fallback).expect("fallback metadata");
        assert_eq!(meta_fallback.color_space, ColorSpace::AdobeRgb);
        let (_, _, thumb_cs_fallback) =
            extract_thumbnail_jpeg_from_bytes(&nef_fallback).expect("fallback thumb");
        assert_eq!(thumb_cs_fallback, ColorSpace::AdobeRgb);
    }

    #[test]
    fn test_picture_control_data_parsing() {
        let mut pc_data = vec![0u8; 0x30];
        pc_data[0..4].copy_from_slice(b"0300");
        pc_data[0x08..0x08 + 3].copy_from_slice(b"LJY");
        pc_data[0x1C..0x1C + 10].copy_from_slice(b"STANDARD  ");

        let mut mn = Vec::new();
        mn.extend_from_slice(b"Nikon\0");
        mn.extend_from_slice(&[0x02, 0x10, 0x00, 0x00]);
        let offset_base = mn.len();
        mn.extend_from_slice(b"II");
        mn.extend_from_slice(&u16_bytes(0x002A, true));
        mn.extend_from_slice(&u32_bytes(8, true));
        build_ifd(
            &mut mn,
            &[RawIfdEntry {
                tag: TAG_MN_PICTURE_CONTROL_DATA,
                field_type: 7,
                count: pc_data.len() as u32,
                inline_or_data: pc_data,
            }],
            0,
            true,
            offset_base,
        );

        let mut nef = Vec::new();
        nef.extend_from_slice(b"II");
        nef.extend_from_slice(&u16_bytes(0x002A, true));
        let ifd0_ptr = nef.len();
        nef.extend_from_slice(&[0u8; 4]);
        let exif_off = build_ifd(
            &mut nef,
            &[RawIfdEntry {
                tag: TAG_MAKER_NOTE,
                field_type: 7,
                count: mn.len() as u32,
                inline_or_data: mn,
            }],
            0,
            true,
            0,
        );
        let ifd0_off = build_ifd(
            &mut nef,
            &[RawIfdEntry {
                tag: TAG_EXIF_IFD,
                field_type: 4,
                count: 1,
                inline_or_data: u32_bytes(exif_off, true),
            }],
            0,
            true,
            0,
        );
        nef[ifd0_ptr..ifd0_ptr + 4].copy_from_slice(&u32_bytes(ifd0_off, true));

        let meta = parse_nikon_metadata(&nef).expect("valid NEF with PictureControlData");
        assert_eq!(meta.picture_control_name.as_deref(), Some("LJY"));
        assert_eq!(meta.picture_control_base.as_deref(), Some("STANDARD"));

        // Too-short PictureControlData (< 0x30) should leave both fields as None
        let short_pc = vec![0u8; 0x20];
        let mut mn_short = Vec::new();
        mn_short.extend_from_slice(b"Nikon\0");
        mn_short.extend_from_slice(&[0x02, 0x10, 0x00, 0x00]);
        let short_base = mn_short.len();
        mn_short.extend_from_slice(b"II");
        mn_short.extend_from_slice(&u16_bytes(0x002A, true));
        mn_short.extend_from_slice(&u32_bytes(8, true));
        build_ifd(
            &mut mn_short,
            &[RawIfdEntry {
                tag: TAG_MN_PICTURE_CONTROL_DATA,
                field_type: 7,
                count: short_pc.len() as u32,
                inline_or_data: short_pc,
            }],
            0,
            true,
            short_base,
        );
        let mut summary = NikonExifSummary::default();
        parse_nikon_makernote(&mn_short, &mut summary);
        assert_eq!(summary.picture_control_name, None);
        assert_eq!(summary.picture_control_base, None);
    }
}
