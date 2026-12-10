//! Nikon Type-3 MakerNote parser and metadata summary types.

pub mod af_grids;
pub mod afinfo2;

pub use af_grids::{
    grid_for_model, point153_label, point153_rect, point51_label, point51_rect, AfGridId,
};
pub use afinfo2::{area_mode_legacy, area_mode_v0400, AfAreaMode};

use crate::color::ColorSpace;
use crate::meta::frame::af_box_to_norm;
use crate::meta::model::{AfPrecision, AfRegion, AfRegionRole};
use crate::meta::quirks::Vendor;
use crate::meta::tiff::TiffReader;
use afinfo2::{parse_af_info2_v0100, parse_af_info2_v0101, parse_af_info2_v0400, NikonAfRaw};

pub(crate) const TAG_MN_FOCUS_MODE: u16 = 0x0007;
pub(crate) const TAG_MN_SERIAL_NUMBER: u16 = 0x001D;
pub(crate) const TAG_MN_COLOR_SPACE: u16 = 0x001E;
pub(crate) const TAG_MN_PICTURE_CONTROL_DATA: u16 = 0x0023;
pub(crate) const TAG_MN_CROP_AREA: u16 = 0x0045;
pub(crate) const TAG_MN_LENS: u16 = 0x0084;
pub(crate) const TAG_MN_LENS_DATA: u16 = 0x0098;
pub(crate) const TAG_MN_SENSOR_PIXEL_SIZE: u16 = 0x009A;
pub(crate) const TAG_MN_SHUTTER_COUNT: u16 = 0x00A7;
pub(crate) const TAG_MN_AF_INFO_2: u16 = 0x00B7;

const NIKON_XLAT: [[u8; 256]; 2] = [
    [
        0xc1, 0xbf, 0x6d, 0x0d, 0x59, 0xc5, 0x13, 0x9d, 0x83, 0x61, 0x6b, 0x4f, 0xc7, 0x7f, 0x3d, 0x3d,
        0x53, 0x59, 0xe3, 0xc7, 0xe9, 0x2f, 0x95, 0xa7, 0x95, 0x1f, 0xdf, 0x7f, 0x2b, 0x29, 0xc7, 0x0d,
        0xdf, 0x07, 0xef, 0x71, 0x89, 0x3d, 0x13, 0x3d, 0x3b, 0x13, 0xfb, 0x0d, 0x89, 0xc1, 0x65, 0x1f,
        0xb3, 0x0d, 0x6b, 0x29, 0xe3, 0xfb, 0xef, 0xa3, 0x6b, 0x47, 0x7f, 0x95, 0x35, 0xa7, 0x47, 0x4f,
        0xc7, 0xf1, 0x59, 0x95, 0x35, 0x11, 0x29, 0x61, 0xf1, 0x3d, 0xb3, 0x2b, 0x0d, 0x43, 0x89, 0xc1,
        0x9d, 0x9d, 0x89, 0x65, 0xf1, 0xe9, 0xdf, 0xbf, 0x3d, 0x7f, 0x53, 0x97, 0xe5, 0xe9, 0x95, 0x17,
        0x1d, 0x3d, 0x8b, 0xfb, 0xc7, 0xe3, 0x67, 0xa7, 0x07, 0xf1, 0x71, 0xa7, 0x53, 0xb5, 0x29, 0x89,
        0xe5, 0x2b, 0xa7, 0x17, 0x29, 0xe9, 0x4f, 0xc5, 0x65, 0x6d, 0x6b, 0xef, 0x0d, 0x89, 0x49, 0x2f,
        0xb3, 0x43, 0x53, 0x65, 0x1d, 0x49, 0xa3, 0x13, 0x89, 0x59, 0xef, 0x6b, 0xef, 0x65, 0x1d, 0x0b,
        0x59, 0x13, 0xe3, 0x4f, 0x9d, 0xb3, 0x29, 0x43, 0x2b, 0x07, 0x1d, 0x95, 0x59, 0x59, 0x47, 0xfb,
        0xe5, 0xe9, 0x61, 0x47, 0x2f, 0x35, 0x7f, 0x17, 0x7f, 0xef, 0x7f, 0x95, 0x95, 0x71, 0xd3, 0xa3,
        0x0b, 0x71, 0xa3, 0xad, 0x0b, 0x3b, 0xb5, 0xfb, 0xa3, 0xbf, 0x4f, 0x83, 0x1d, 0xad, 0xe9, 0x2f,
        0x71, 0x65, 0xa3, 0xe5, 0x07, 0x35, 0x3d, 0x0d, 0xb5, 0xe9, 0xe5, 0x47, 0x3b, 0x9d, 0xef, 0x35,
        0xa3, 0xbf, 0xb3, 0xdf, 0x53, 0xd3, 0x97, 0x53, 0x49, 0x71, 0x07, 0x35, 0x61, 0x71, 0x2f, 0x43,
        0x2f, 0x11, 0xdf, 0x17, 0x97, 0xfb, 0x95, 0x3b, 0x7f, 0x6b, 0xd3, 0x25, 0xbf, 0xad, 0xc7, 0xc5,
        0xc5, 0xb5, 0x8b, 0xef, 0x2f, 0xd3, 0x07, 0x6b, 0x25, 0x49, 0x95, 0x25, 0x49, 0x6d, 0x71, 0xc7,
    ],
    [
        0xa7, 0xbc, 0xc9, 0xad, 0x91, 0xdf, 0x85, 0xe5, 0xd4, 0x78, 0xd5, 0x17, 0x46, 0x7c, 0x29, 0x4c,
        0x4d, 0x03, 0xe9, 0x25, 0x68, 0x11, 0x86, 0xb3, 0xbd, 0xf7, 0x6f, 0x61, 0x22, 0xa2, 0x26, 0x34,
        0x2a, 0xbe, 0x1e, 0x46, 0x14, 0x68, 0x9d, 0x44, 0x18, 0xc2, 0x40, 0xf4, 0x7e, 0x5f, 0x1b, 0xad,
        0x0b, 0x94, 0xb6, 0x67, 0xb4, 0x0b, 0xe1, 0xea, 0x95, 0x9c, 0x66, 0xdc, 0xe7, 0x5d, 0x6c, 0x05,
        0xda, 0xd5, 0xdf, 0x7a, 0xef, 0xf6, 0xdb, 0x1f, 0x82, 0x4c, 0xc0, 0x68, 0x47, 0xa1, 0xbd, 0xee,
        0x39, 0x50, 0x56, 0x4a, 0xdd, 0xdf, 0xa5, 0xf8, 0xc6, 0xda, 0xca, 0x90, 0xca, 0x01, 0x42, 0x9d,
        0x8b, 0x0c, 0x73, 0x43, 0x75, 0x05, 0x94, 0xde, 0x24, 0xb3, 0x80, 0x34, 0xe5, 0x2c, 0xdc, 0x9b,
        0x3f, 0xca, 0x33, 0x45, 0xd0, 0xdb, 0x5f, 0xf5, 0x52, 0xc3, 0x21, 0xda, 0xe2, 0x22, 0x72, 0x6b,
        0x3e, 0xd0, 0x5b, 0xa8, 0x87, 0x8c, 0x06, 0x5d, 0x0f, 0xdd, 0x09, 0x19, 0x93, 0xd0, 0xb9, 0xfc,
        0x8b, 0x0f, 0x84, 0x60, 0x33, 0x1c, 0x9b, 0x45, 0xf1, 0xf0, 0xa3, 0x94, 0x3a, 0x12, 0x77, 0x33,
        0x4d, 0x44, 0x78, 0x28, 0x3c, 0x9e, 0xfd, 0x65, 0x57, 0x16, 0x94, 0x6b, 0xfb, 0x59, 0xd0, 0xc8,
        0x22, 0x36, 0xdb, 0xd2, 0x63, 0x98, 0x43, 0xa1, 0x04, 0x87, 0x86, 0xf7, 0xa6, 0x26, 0xbb, 0xd6,
        0x59, 0x4d, 0xbf, 0x6a, 0x2e, 0xaa, 0x2b, 0xef, 0xe6, 0x78, 0xb6, 0x4e, 0xe0, 0x2f, 0xdc, 0x7c,
        0xbe, 0x57, 0x19, 0x32, 0x7e, 0x2a, 0xd0, 0xb8, 0xba, 0x29, 0x00, 0x3c, 0x52, 0x7d, 0xa8, 0x49,
        0x3b, 0x2d, 0xeb, 0x25, 0x49, 0xfa, 0xa3, 0xaa, 0x39, 0xa7, 0xc5, 0xa7, 0x50, 0x11, 0x36, 0xfb,
        0xc6, 0x67, 0x4a, 0xf5, 0xa5, 0x12, 0x65, 0x7e, 0xb0, 0xdf, 0xaf, 0x4e, 0xb3, 0x61, 0x7f, 0x2f,
    ],
];

fn decrypt_nikon_data(data: &[u8], start: usize, serial: u32, count: u32) -> Vec<u8> {
    let mut out = data.to_vec();
    if start >= out.len() {
        return out;
    }
    let key = ((count ^ (count >> 8) ^ (count >> 16) ^ (count >> 24)) & 0xFF) as usize;
    let ci = NIKON_XLAT[0][(serial & 0xFF) as usize];
    let mut cj = NIKON_XLAT[1][key];
    let mut ck: u8 = 0x60;
    for b in &mut out[start..] {
        cj = cj.wrapping_add(ci.wrapping_mul(ck));
        ck = ck.wrapping_add(1);
        *b ^= cj;
    }
    out
}

fn decode_nikon_distance_u8(raw_u8: u8) -> Option<f32> {
    if raw_u8 == 0 || raw_u8 == 0xFF {
        return None;
    }
    let meters = 0.01 * 10.0_f64.powf(f64::from(raw_u8) / 40.0);
    (meters.is_finite() && meters > 0.0 && meters < 1000.0).then_some(meters as f32)
}

/// Maps the 7-byte Nikon F-mount LensData signature
/// `[LensIDNumber, LensFStops, MinFocalLength, MaxFocalLength, MaxApertureAtMinFocal, MaxApertureAtMaxFocal, MCUVersion]`
/// to a canonical lens name when ExifIFD `LensModel` (0xA434) is absent (e.g. Nikon DSLRs).
fn lookup_nikon_f_mount_lens(sig7: [u8; 7]) -> Option<&'static str> {
    match sig7 {
        // Nikon F-mount Micro / Macro lenses
        [0x8A, 0x54, 0x6A, 0x6A, 0x24, 0x24, 0x8C] => Some("AF-S VR Micro-Nikkor 105mm f/2.8G IF-ED"),
        [0x9C, 0x54, 0x56, 0x56, 0x24, 0x24, 0x9E] => Some("AF-S Micro Nikkor 60mm f/2.8G ED"),
        [0x31, 0x54, 0x56, 0x56, 0x24, 0x24, 0x25] => Some("AF Micro-Nikkor 60mm f/2.8D"),
        [0x1E, 0x54, 0x56, 0x56, 0x24, 0x24, 0x13] => Some("AF Micro-Nikkor 60mm f/2.8"),
        [0x32, 0x54, 0x6A, 0x6A, 0x24, 0x24, 0x35] => Some("AF Micro-Nikkor 105mm f/2.8D"),
        [0x1F, 0x54, 0x6A, 0x6A, 0x24, 0x24, 0x14] => Some("AF Micro-Nikkor 105mm f/2.8"),
        [0xA7, 0x4B, 0x62, 0x62, 0x2C, 0x2C, 0xA9] => Some("AF-S DX Micro Nikkor 85mm f/3.5G ED VR"),
        [0xB1, 0x48, 0x48, 0x48, 0x24, 0x24, 0xB3] => Some("AF-S DX Micro Nikkor 40mm f/2.8G"),
        [0x2D, 0x48, 0x80, 0x80, 0x30, 0x30, 0x21] => Some("AF Micro-Nikkor 200mm f/4D IF-ED"),
        [0x06, 0x54, 0x53, 0x53, 0x24, 0x24, 0x06] => Some("AF Micro-Nikkor 55mm f/2.8"),
        // Nikon F-mount Fisheye & Wide lenses
        [0xA7, 0x40, 0x11, 0x26, 0x2C, 0x34, 0xD2] => Some("AF-S Fisheye Nikkor 8-15mm f/3.5-4.5E ED"),
        [0x34, 0x48, 0x29, 0x29, 0x24, 0x24, 0x32] => Some("AF Fisheye Nikkor 16mm f/2.8D"),
        [0x80, 0x48, 0x1A, 0x1A, 0x24, 0x24, 0x85] => Some("AF DX Fisheye-Nikkor 10.5mm f/2.8G ED"),
        [0x92, 0x48, 0x24, 0x37, 0x24, 0x24, 0x94] => Some("AF-S Zoom-Nikkor 14-24mm f/2.8G ED"),
        [0xA3, 0x3C, 0x29, 0x44, 0x30, 0x30, 0xA5] => Some("AF-S Nikkor 16-35mm f/4G ED VR"),
        // Common 3rd-party F-mount Macro & Fisheye lenses
        [0x00, 0x40, 0x18, 0x2B, 0x2C, 0x34, 0x00] => Some("Tokina AT-X 107 AF DX Fisheye (AF 10-17mm f/3.5-4.5)"),
        [0x26, 0x48, 0x27, 0x27, 0x24, 0x24, 0x1C] | [0xEA, 0x48, 0x27, 0x27, 0x24, 0x24, 0x1C] => {
            Some("Sigma 15mm F2.8 EX Diagonal Fisheye")
        }
        [0x97, 0x48, 0x6A, 0x6A, 0x24, 0x24, 0x4B] => Some("Sigma Macro 105mm F2.8 EX DG OS HSM"),
        [0xE5, 0x54, 0x6A, 0x6A, 0x24, 0x24, 0x35] => Some("Sigma Macro 105mm F2.8 EX DG"),
        [0xFE, 0x54, 0x64, 0x64, 0x24, 0x24, 0xDF] | [0xE4, 0x54, 0x64, 0x64, 0x24, 0x24, 0xDF] => {
            Some("Tamron SP 90mm f/2.8 Di VC USD Macro 1:1")
        }
        [0xF8, 0x55, 0x64, 0x64, 0x24, 0x24, 0x84] | [0xF8, 0x54, 0x64, 0x64, 0x24, 0x24, 0xDF] => {
            Some("Tamron SP AF 90mm f/2.8 Di Macro 1:1")
        }
        _ => None,
    }
}

fn lookup_f_mount_lens_at(buf: &[u8], offset: usize) -> Option<&'static str> {
    let slice = buf.get(offset..offset + 7)?;
    let sig7: [u8; 7] = slice.try_into().ok()?;
    lookup_nikon_f_mount_lens(sig7)
}

fn format_compact_num(v: f64) -> String {
    if (v - v.round()).abs() < 0.05 {
        format!("{:.0}", v.round())
    } else {
        format!("{v:.1}")
    }
}

/// Formats Nikon MakerNote `Lens` (0x0084) `[min_fl, max_fl, min_f, max_f]` rationals
/// as a fallback lens label when neither ExifIFD `LensModel` nor F-mount LensData lookup matches.
fn format_nikon_lens_spec_tag(vals: &[(u32, u32)]) -> Option<String> {
    if vals.len() < 4 || vals.iter().take(4).any(|&(_, d)| d == 0) {
        return None;
    }
    let min_fl = f64::from(vals[0].0) / f64::from(vals[0].1);
    let max_fl = f64::from(vals[1].0) / f64::from(vals[1].1);
    let min_f = f64::from(vals[2].0) / f64::from(vals[2].1);
    let max_f = f64::from(vals[3].0) / f64::from(vals[3].1);
    if ![min_fl, max_fl, min_f, max_f].into_iter().all(|v| v.is_finite() && v > 0.0) {
        return None;
    }
    let fl_str = if (max_fl - min_fl).abs() < 0.1 {
        format!("{}mm", format_compact_num(min_fl))
    } else {
        format!("{}-{}mm", format_compact_num(min_fl), format_compact_num(max_fl))
    };
    let f_str = if (max_f - min_f).abs() < 0.05 {
        format!("f/{}", format_compact_num(min_f))
    } else {
        format!("f/{}-{}", format_compact_num(min_f), format_compact_num(max_f))
    };
    Some(format!("{fl_str} {f_str}"))
}

/// Decoded subset of the Nikon `LensData` (0x0098) MakerNote block.
#[derive(Debug, Clone, Copy, PartialEq, Default)]
struct NikonLensData {
    focus_distance_m: Option<f32>,
    is_infinity: bool,
    f_mount_lens: Option<&'static str>,
    /// Effective maximum aperture (f-number) at the current focus position (Z-mount 0x36).
    effective_max_aperture: Option<f32>,
    /// `LensPositionAbsolute` (Z-mount 0x5A, i32 LE).
    lens_position_abs: Option<i32>,
    /// `FocusStepsFromInfinity` (Z-mount 0x58).
    focus_steps_from_inf: Option<u8>,
    /// `FocusDistanceRangeWidth` (Z-mount 0x4C).
    focus_distance_range_width: Option<u8>,
    /// `LensDriveEnd` (Z-mount 0x56).
    lens_drive_end: Option<u8>,
}

impl NikonLensData {
    fn with_lens(
        focus_distance_m: Option<f32>,
        is_infinity: bool,
        f_mount_lens: Option<&'static str>,
    ) -> Self {
        Self {
            focus_distance_m,
            is_infinity,
            f_mount_lens,
            ..Self::default()
        }
    }
}

/// Decodes the Z-mount effective max aperture (`LensData0800` 0x36, u16 LE):
/// `2^(raw / 384 - 1)`.
fn decode_nikon_effective_max_aperture(raw: u16) -> Option<f32> {
    if raw == 0 || raw == 0xFFFF {
        return None;
    }
    let f = 2.0_f64.powf(f64::from(raw) / 384.0 - 1.0);
    (f.is_finite() && (0.5..=64.0).contains(&f)).then_some(f as f32)
}

/// Computes the nominal maximum aperture at `focal_length_mm` from the MakerNote `Lens`
/// (0x0084) rationals `[min_fl, max_fl, min_f, max_f]`.
fn nominal_max_aperture_from_lens_spec(
    vals: &[(u32, u32)],
    focal_length_mm: Option<f64>,
) -> Option<f32> {
    if vals.len() < 4 || vals.iter().take(4).any(|&(_, d)| d == 0) {
        return None;
    }
    let min_fl = f64::from(vals[0].0) / f64::from(vals[0].1);
    let max_fl = f64::from(vals[1].0) / f64::from(vals[1].1);
    let min_f = f64::from(vals[2].0) / f64::from(vals[2].1);
    let max_f = f64::from(vals[3].0) / f64::from(vals[3].1);
    if ![min_fl, max_fl, min_f, max_f]
        .into_iter()
        .all(|v| v.is_finite() && v > 0.0)
    {
        return None;
    }
    let is_prime = (max_fl - min_fl).abs() < 1e-9 || (max_f - min_f).abs() < 1e-9;
    let nominal = if is_prime {
        min_f
    } else {
        match focal_length_mm {
            Some(fl) if fl.is_finite() && max_fl > min_fl => {
                let t = ((fl - min_fl) / (max_fl - min_fl)).clamp(0.0, 1.0);
                min_f + t * (max_f - min_f)
            }
            _ => min_f,
        }
    };
    (nominal.is_finite() && (0.5..=64.0).contains(&nominal)).then_some(nominal as f32)
}

fn parse_nikon_lens_data(
    ld: &[u8],
    serial: Option<u32>,
    count: Option<u32>,
    is_manual_focus: bool,
) -> NikonLensData {
    let none = NikonLensData::default();
    let Some(ver) = ld.get(0..4) else {
        return none;
    };
    match ver {
        b"0100" | b"0101" => {
            let f_lens = lookup_f_mount_lens_at(ld, 0x0B);
            let Some(&raw_u8) = ld.get(0x09) else {
                return NikonLensData::with_lens(None, false, f_lens);
            };
            if raw_u8 == 0 {
                NikonLensData::with_lens(None, true, f_lens)
            } else {
                NikonLensData::with_lens(decode_nikon_distance_u8(raw_u8), false, f_lens)
            }
        }
        b"0201" | b"0202" | b"0203" => {
            let (Some(serial), Some(count)) = (serial, count) else {
                return none;
            };
            let dec = decrypt_nikon_data(ld, 4, serial, count);
            let f_lens = lookup_f_mount_lens_at(&dec, 0x0B);
            let Some(&raw_u8) = dec.get(0x09) else {
                return NikonLensData::with_lens(None, false, f_lens);
            };
            if raw_u8 == 0 {
                NikonLensData::with_lens(None, true, f_lens)
            } else {
                NikonLensData::with_lens(decode_nikon_distance_u8(raw_u8), false, f_lens)
            }
        }
        b"0204" => {
            let (Some(serial), Some(count)) = (serial, count) else {
                return none;
            };
            let dec = decrypt_nikon_data(ld, 4, serial, count);
            let f_lens = lookup_f_mount_lens_at(&dec, 0x0C);
            let Some(&raw_u8) = dec.get(0x0A) else {
                return NikonLensData::with_lens(None, false, f_lens);
            };
            if raw_u8 == 0 {
                NikonLensData::with_lens(None, true, f_lens)
            } else {
                NikonLensData::with_lens(decode_nikon_distance_u8(raw_u8), false, f_lens)
            }
        }
        b"0800" | b"0801" | b"0802" | b"0803" => {
            if ld.len() < 0x15 {
                return none;
            }
            let (Some(serial), Some(count)) = (serial, count) else {
                return none;
            };
            let dec = decrypt_nikon_data(ld, 4, serial, count);
            let lens_id = dec
                .get(0x30..0x32)
                .map(|b| u16::from_le_bytes([b[0], b[1]]))
                .unwrap_or(0);
            let old_all_zero = dec
                .get(0x04..0x15)
                .is_some_and(|s| s.iter().all(|&b| b == 0));
            let mount_is_z = dec.get(0x5F).is_none_or(|&b| (b & 0x01) == 0);

            if dec.len() >= 0x50 && lens_id != 0 && old_all_zero && mount_is_z {
                let mut out = NikonLensData {
                    effective_max_aperture: dec.get(0x36..0x38).and_then(|b| {
                        decode_nikon_effective_max_aperture(u16::from_le_bytes([b[0], b[1]]))
                    }),
                    lens_position_abs: dec
                        .get(0x5A..0x5E)
                        .map(|b| i32::from_le_bytes([b[0], b[1], b[2], b[3]])),
                    focus_steps_from_inf: dec.get(0x58).copied(),
                    ..NikonLensData::default()
                };
                if !is_manual_focus {
                    out.focus_distance_range_width = dec.get(0x4C).copied();
                    out.lens_drive_end = dec.get(0x56).copied();
                }
                // Align with ExifTool LensData0800 (0x4e): FocusStepsFromInfinity (0x58 == 0)
                // marks infinity; FocusDistanceRangeWidth (0x4C) can be 0 at finite far
                // distances (e.g. NIKKOR Z 24-50mm at 7.37 m with 0x58 == 2).
                if dec.get(0x58) == Some(&0) || (!is_manual_focus && dec.get(0x56) == Some(&2)) {
                    out.is_infinity = true;
                    return out;
                }
                let raw_u16 = u16::from_le_bytes([dec[0x4E], dec[0x4F]]);
                if raw_u16 == 0 || raw_u16 == 0xFFFF {
                    return out;
                }
                let val = f64::from(raw_u16) / 256.0;
                let meters = 2.0_f64.powf((val - 80.0) / 12.0);
                if meters.is_finite() && meters > 0.0 && meters < 1000.0 {
                    out.focus_distance_m = Some(meters as f32);
                }
                return out;
            }

            // FTZ-adapted F-mount lenses populate 0x04..0x15 (and auxiliary F-mount data in
            // 0x15..0x2F), while leaving the Z-mount NewLensData header block (0x30..0x40) zeroed.
            let new_all_zero = dec
                .get(0x30..0x40)
                .is_some_and(|s| s.iter().all(|&b| b == 0));
            let mount_is_f = dec.get(0x5F).is_none_or(|&b| (b & 0x01) == 1);
            if lens_id == 0 && !old_all_zero && new_all_zero && mount_is_f {
                let f_lens = lookup_f_mount_lens_at(&dec, 0x0D);
                let raw_u8 = dec[0x0B];
                if raw_u8 == 0 {
                    return NikonLensData::with_lens(None, true, f_lens);
                }
                return NikonLensData::with_lens(decode_nikon_distance_u8(raw_u8), false, f_lens);
            }
            none
        }
        _ => none,
    }
}

#[cfg(test)]
fn parse_nikon_lens_data_focus_distance(
    ld: &[u8],
    serial: Option<u32>,
    count: Option<u32>,
    is_manual_focus: bool,
) -> (Option<f32>, bool) {
    let data = parse_nikon_lens_data(ld, serial, count, is_manual_focus);
    (data.focus_distance_m, data.is_infinity)
}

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
    pub picture_style: Option<String>,
    pub picture_mode: Option<String>,
    pub af_tracking: Option<&'static str>,
    pub focus_frame_dims: Option<(u32, u32)>,
    pub sony_focus_position2: Option<u8>,
    pub sony_f_number_2: Option<f32>,
    pub focus_distance_m: Option<f32>,
    pub is_infinity: bool,
    pub focal_plane_diagonal_mm: Option<f32>,
    pub focal_plane_x_res_ppmm: Option<f64>,
    pub sensor_pixel_pitch_um: Option<f64>,
    pub olympus_effective_aperture_ratio: Option<f64>,
    pub nikon_effective_max_aperture: Option<f32>,
    pub nikon_nominal_max_aperture: Option<f32>,
    pub nikon_lens_position_abs: Option<i32>,
    pub nikon_focus_steps_from_inf: Option<u8>,
    pub nikon_focus_distance_range_width: Option<u8>,
    pub nikon_lens_drive_end: Option<u8>,
    pub image_dims_exif: Option<(u32, u32)>,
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
            picture_style: None,
            picture_mode: None,
            af_tracking: None,
            focus_frame_dims: None,
            sony_focus_position2: None,
            sony_f_number_2: None,
            focus_distance_m: None,
            is_infinity: false,
            focal_plane_diagonal_mm: None,
            focal_plane_x_res_ppmm: None,
            sensor_pixel_pitch_um: None,
            olympus_effective_aperture_ratio: None,
            nikon_effective_max_aperture: None,
            nikon_nominal_max_aperture: None,
            nikon_lens_position_abs: None,
            nikon_focus_steps_from_inf: None,
            nikon_focus_distance_range_width: None,
            nikon_lens_drive_end: None,
            image_dims_exif: None,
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
    let mut serial_key: Option<u32> = None;
    let mut shutter_count: Option<u32> = None;
    let mut lens_data_bytes: Option<&[u8]> = None;
    let mut lens_spec_fallback: Option<String> = None;
    let mut lens_spec_vals: Option<Vec<(u32, u32)>> = None;

    for entry in &entries {
        match entry.tag {
            TAG_MN_FOCUS_MODE => {
                if let Some(s) = mn_reader.entry_ascii(entry) {
                    summary.focus_mode = parse_focus_mode_str(&s);
                }
            }
            TAG_MN_SERIAL_NUMBER => {
                if let Some(s) = mn_reader.entry_ascii(entry) {
                    let trimmed = s.trim();
                    if let Ok(n) = trimmed.parse::<u32>() {
                        serial_key = Some(n);
                    }
                }
            }
            TAG_MN_CROP_AREA => {
                if let Some(vals) = mn_reader.entry_u16_list(entry, 4) {
                    if vals.len() >= 4 {
                        let w = u32::from(vals[2]);
                        let h = u32::from(vals[3]);
                        if w > 0
                            && h > 0
                            && summary
                                .image_dims_exif
                                .is_none_or(|(ew, eh)| ew <= 640 || eh <= 640 || w > ew)
                        {
                            summary.image_dims_exif = Some((w, h));
                        }
                    }
                }
            }
            TAG_MN_SENSOR_PIXEL_SIZE => {
                if let Some(vals) = mn_reader.entry_rational_list(entry, 2) {
                    if let Some(&(num, den)) = vals.first() {
                        if den > 0 && num > 0 {
                            let pitch = f64::from(num) / f64::from(den);
                            if pitch.is_finite() && (1.0..=20.0).contains(&pitch) {
                                summary.sensor_pixel_pitch_um = Some(pitch);
                            }
                        }
                    }
                }
            }
            TAG_MN_LENS => {
                if let Some(vals) = mn_reader.entry_rational_list(entry, 4) {
                    lens_spec_fallback = format_nikon_lens_spec_tag(&vals);
                    lens_spec_vals = Some(vals);
                }
            }
            TAG_MN_SHUTTER_COUNT => {
                shutter_count = mn_reader.entry_u32(entry);
            }
            TAG_MN_LENS_DATA => {
                lens_data_bytes = mn_reader.entry_bytes(entry);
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
                        Some(b"0400") | Some(b"0401") | Some(b"0402") | Some(b"0403") => {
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
                        Some(b"0101") => {
                            if let Some((area_mode, raw)) =
                                parse_af_info2_v0101(af_bytes, mn_reader.endian)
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

    if summary.focus_mode == FocusMode::Manual {
        summary.af_box = None;
        summary.af_regions.clear();
        if let Some(ref mut raw) = af_raw {
            raw.exact_box = None;
            raw.phase_detect = 0;
            raw.phase_detect_focus_result = None;
        }
    }

    let mut f_mount_lens: Option<&'static str> = None;
    if let Some(ld) = lens_data_bytes {
        let is_manual = summary.focus_mode == FocusMode::Manual;
        let data = parse_nikon_lens_data(ld, serial_key, shutter_count, is_manual);
        summary.is_infinity = data.is_infinity;
        if let Some(d) = data.focus_distance_m {
            summary.focus_distance_m = Some(d);
        }
        summary.nikon_effective_max_aperture = data.effective_max_aperture;
        summary.nikon_lens_position_abs = data.lens_position_abs;
        summary.nikon_focus_steps_from_inf = data.focus_steps_from_inf;
        summary.nikon_focus_distance_range_width = data.focus_distance_range_width;
        summary.nikon_lens_drive_end = data.lens_drive_end;
        f_mount_lens = data.f_mount_lens;
    }
    if let Some(vals) = lens_spec_vals.as_deref() {
        summary.nikon_nominal_max_aperture =
            nominal_max_aperture_from_lens_spec(vals, summary.focal_length_mm);
    }
    if summary.lens_model.is_none() {
        if let Some(name) = f_mount_lens {
            summary.lens_model = Some(name.to_owned());
        } else if let Some(spec) = lens_spec_fallback {
            summary.lens_model = Some(spec);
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

    #[test]
    fn nikon_v0401_v0402_and_manual_guard() {
        let mut af_bytes = vec![0u8; 0x4B];
        af_bytes[0..4].copy_from_slice(b"0402");
        af_bytes[0x05] = 193; // Single
        af_bytes[0x07] = 1; // AFCoordinatesAvailable
        af_bytes[0x3E..0x40].copy_from_slice(&8256u16.to_le_bytes());
        af_bytes[0x40..0x42].copy_from_slice(&5504u16.to_le_bytes());
        af_bytes[0x42..0x44].copy_from_slice(&4000u16.to_le_bytes());
        af_bytes[0x44..0x46].copy_from_slice(&2700u16.to_le_bytes());
        af_bytes[0x46..0x48].copy_from_slice(&300u16.to_le_bytes());
        af_bytes[0x48..0x4A].copy_from_slice(&300u16.to_le_bytes());
        af_bytes[0x4A] = 1;

        let build_mn = |focus_mode: &[u8], af_info: &[u8]| -> Vec<u8> {
            let mut mn = Vec::new();
            mn.extend_from_slice(b"Nikon\0");
            mn.extend_from_slice(&[0x02, 0x10, 0x00, 0x00]);
            let offset_base = mn.len();
            mn.extend_from_slice(b"II");
            mn.extend_from_slice(&u16_bytes(0x002A, true));
            mn.extend_from_slice(&u32_bytes(8, true));
            build_ifd(
                &mut mn,
                &[
                    RawIfdEntry {
                        tag: TAG_MN_FOCUS_MODE,
                        field_type: 2,
                        count: focus_mode.len() as u32,
                        inline_or_data: focus_mode.to_vec(),
                    },
                    RawIfdEntry {
                        tag: TAG_MN_AF_INFO_2,
                        field_type: 7,
                        count: af_info.len() as u32,
                        inline_or_data: af_info.to_vec(),
                    },
                ],
                0,
                true,
                offset_base,
            );
            mn
        };

        let mut af_s = NikonExifSummary::default();
        parse_nikon_makernote(&build_mn(b"AF-S  ", &af_bytes), &mut af_s);
        assert_eq!(af_s.af_area_mode, Some(AfAreaMode::Single));
        assert!(af_s.af_box.is_some());
        assert_eq!(af_s.af_regions.len(), 1);

        let mut mf = NikonExifSummary::default();
        parse_nikon_makernote(&build_mn(b"Manual", &af_bytes), &mut mf);
        assert_eq!(mf.focus_mode, FocusMode::Manual);
        assert_eq!(mf.af_area_mode, Some(AfAreaMode::Single));
        assert_eq!(mf.af_box, None);
        assert!(mf.af_regions.is_empty());
    }

    #[test]
    fn nikon_v0100_manual_guard_clears_points_and_box_but_keeps_focus_result() {
        use crate::meta::test_util::build_synthetic_nef_with_model;

        let thumb_jpeg = vec![0xFF, 0xD8, 0x11, 0x22, 0xFF, 0xD9];
        let full_jpeg = vec![0xFF, 0xD8, 0x33, 0x44, 0x55, 0xFF, 0xD9];

        // 1. Phase-detect v0100 with Manual focus must yield no af_box and no af_regions
        let dsc_3485: [u8; 30] = [
            0x30, 0x31, 0x30, 0x30, 0x00, 0x06, 0x01, 0x01, 0x01, 0x00, 0x00, 0x00, 0x00, 0x00,
            0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00,
            0x00, 0x00,
        ];
        let nef_pd = build_synthetic_nef_with_model(
            false,
            false,
            b"MANUAL",
            &dsc_3485,
            &thumb_jpeg,
            &full_jpeg,
            Some(b"NIKON D300S\0"),
        );
        let meta_pd = parse_nikon_metadata(&nef_pd).expect("valid D300S Manual NEF");
        assert_eq!(meta_pd.focus_mode, FocusMode::Manual);
        assert_eq!(meta_pd.af_box, None);
        assert!(meta_pd.af_regions.is_empty());

        // 2. Contrast-detect v0100 with exact_box in Manual focus clears af_box/af_regions, preserves focus_result
        let mut cd_box = [0u8; 30];
        cd_box[0..4].copy_from_slice(b"0100");
        cd_box[0x04] = 1; // ContrastDetectAF = 1
        cd_box[0x05] = 1; // Contrast-detect (normal area)
        cd_box[0x06] = 0;
        cd_box[0x10..0x12].copy_from_slice(&4288u16.to_be_bytes());
        cd_box[0x12..0x14].copy_from_slice(&2848u16.to_be_bytes());
        cd_box[0x14..0x16].copy_from_slice(&2144u16.to_be_bytes());
        cd_box[0x16..0x18].copy_from_slice(&1424u16.to_be_bytes());
        cd_box[0x18..0x1A].copy_from_slice(&200u16.to_be_bytes());
        cd_box[0x1A..0x1C].copy_from_slice(&200u16.to_be_bytes());
        cd_box[0x1C] = 1; // ContrastDetectAFInFocus = 1
        let nef_cd = build_synthetic_nef_with_model(
            false,
            false,
            b"MANUAL",
            &cd_box,
            &thumb_jpeg,
            &full_jpeg,
            Some(b"NIKON D300S\0"),
        );
        let meta_cd = parse_nikon_metadata(&nef_cd).expect("valid CD Manual NEF");
        assert_eq!(meta_cd.focus_mode, FocusMode::Manual);
        assert_eq!(meta_cd.focus_result, FocusResult::Focus);
        assert_eq!(meta_cd.af_box, None);
        assert!(meta_cd.af_regions.is_empty());
    }

    #[test]
    fn nikon_decrypt_roundtrip_and_lens_data_0802() {
        let mut plain = vec![0u8; 0x60];
        plain[0..4].copy_from_slice(b"0802");
        plain[0x30..0x32].copy_from_slice(&27u16.to_le_bytes()); // Z MC 50mm f/2.8
        plain[0x35] = 1; // firmware 1.x
        plain[0x4C] = 1; // non-zero AF focus position
        plain[0x58] = 42; // non-zero steps from infinity
        // 0.1944 m => val = 80 + 12 * log2(0.1944) ≈ 51.644 => raw_u16 ≈ 13221
        let raw_dist: u16 = 13221;
        plain[0x4E..0x50].copy_from_slice(&raw_dist.to_le_bytes());

        let serial = 2001234u32;
        let count = 15432u32;
        let enc = decrypt_nikon_data(&plain, 4, serial, count);
        assert_ne!(&enc[4..], &plain[4..]);
        let dec = decrypt_nikon_data(&enc, 4, serial, count);
        assert_eq!(dec, plain);

        let (dist, is_inf) =
            parse_nikon_lens_data_focus_distance(&enc, Some(serial), Some(count), false);
        assert!(!is_inf);
        let dist = dist.expect("dist");
        assert!((dist - 0.1944).abs() < 0.002, "dist={dist}");
    }

    fn z8_mc50_lens_data_plain() -> Vec<u8> {
        // Real Z8 + NIKKOR Z MC 50mm f/2.8 sample (LensData 0802).
        let mut plain = vec![0u8; 0x6C];
        plain[0..4].copy_from_slice(b"0802");
        plain[0x30..0x32].copy_from_slice(&27u16.to_le_bytes());
        plain[0x35] = 1;
        plain[0x36..0x38].copy_from_slice(&0x04d8u16.to_le_bytes());
        plain[0x4C] = 0x02;
        plain[0x4E..0x50].copy_from_slice(&0x33a6u16.to_le_bytes());
        plain[0x56] = 0x00;
        plain[0x58] = 0x25;
        plain[0x5A..0x5E].copy_from_slice(&5235i32.to_le_bytes());
        plain
    }

    #[test]
    fn nikon_lens_data_0802_real_z8_mc50_extended_fields() {
        let serial = 2001234u32;
        let count = 15432u32;
        let plain = z8_mc50_lens_data_plain();
        let enc = decrypt_nikon_data(&plain, 4, serial, count);

        let ld = parse_nikon_lens_data(&enc, Some(serial), Some(count), false);
        assert!(!ld.is_infinity);
        assert!((ld.focus_distance_m.expect("dist") - 0.1944).abs() < 0.001);
        assert!((ld.effective_max_aperture.expect("eff") - 4.6886).abs() < 0.001);
        assert_eq!(ld.lens_position_abs, Some(5235));
        assert_eq!(ld.focus_steps_from_inf, Some(0x25));
        assert_eq!(ld.focus_distance_range_width, Some(2));
        assert_eq!(ld.lens_drive_end, Some(0));
        assert_eq!(ld.f_mount_lens, None);

        // Manual focus: range width and drive end are not reported.
        let ld_mf = parse_nikon_lens_data(&enc, Some(serial), Some(count), true);
        assert!((ld_mf.focus_distance_m.expect("mf dist") - 0.1944).abs() < 0.001);
        assert!((ld_mf.effective_max_aperture.expect("mf eff") - 4.6886).abs() < 0.001);
        assert_eq!(ld_mf.lens_position_abs, Some(5235));
        assert_eq!(ld_mf.focus_steps_from_inf, Some(0x25));
        assert_eq!(ld_mf.focus_distance_range_width, None);
        assert_eq!(ld_mf.lens_drive_end, None);
    }

    #[test]
    fn nikon_lens_data_0802_infinity_still_extracts_extended_fields() {
        let serial = 2001234u32;
        let count = 15432u32;
        let mut plain = z8_mc50_lens_data_plain();
        plain[0x58] = 0; // FocusStepsFromInfinity == 0 => infinity
        plain[0x36..0x38].copy_from_slice(&0x0180u16.to_le_bytes()); // 2^(1-1) = 1.0
        plain[0x5A..0x5E].copy_from_slice(&(-7i32).to_le_bytes());
        let enc = decrypt_nikon_data(&plain, 4, serial, count);

        let ld = parse_nikon_lens_data(&enc, Some(serial), Some(count), false);
        assert!(ld.is_infinity);
        assert_eq!(ld.focus_distance_m, None);
        assert!((ld.effective_max_aperture.expect("eff") - 1.0).abs() < 1e-4);
        assert_eq!(ld.lens_position_abs, Some(-7));
        assert_eq!(ld.focus_steps_from_inf, Some(0));
        assert_eq!(ld.focus_distance_range_width, Some(2));
        assert_eq!(ld.lens_drive_end, Some(0));

        // LensDriveEnd == 2 also marks infinity in AF mode and is still reported.
        let mut drive_end = z8_mc50_lens_data_plain();
        drive_end[0x56] = 2;
        let enc_de = decrypt_nikon_data(&drive_end, 4, serial, count);
        let ld_de = parse_nikon_lens_data(&enc_de, Some(serial), Some(count), false);
        assert!(ld_de.is_infinity);
        assert_eq!(ld_de.lens_drive_end, Some(2));
        assert_eq!(ld_de.lens_position_abs, Some(5235));
    }

    #[test]
    fn nikon_effective_max_aperture_decoding_bounds() {
        assert_eq!(decode_nikon_effective_max_aperture(0), None);
        assert_eq!(decode_nikon_effective_max_aperture(0xFFFF), None);
        // 2^(0x04d8 / 384 - 1) ≈ 4.6886
        let v = decode_nikon_effective_max_aperture(0x04d8).expect("4.69");
        assert!((v - 4.6886).abs() < 0.001, "v={v}");
        // 2^(1344 / 384 - 1) = 2^2.5 ≈ 5.657
        let v = decode_nikon_effective_max_aperture(1344).expect("5.66");
        assert!((v - 5.657).abs() < 0.01, "v={v}");
        // Out-of-range results are rejected: 2^(60000/384 - 1) is not finite-in-range.
        assert_eq!(decode_nikon_effective_max_aperture(60000), None);
        // 2^(1/384 - 1) ≈ 0.5018 stays in range; 0 < raw tiny gives ~0.5.
        assert!(decode_nikon_effective_max_aperture(1).is_some());
    }

    #[test]
    fn nikon_lens_data_0802_short_buffer_skips_position_abs() {
        let serial = 2001234u32;
        let count = 15432u32;
        let mut plain = z8_mc50_lens_data_plain();
        plain.truncate(0x5A);
        let enc = decrypt_nikon_data(&plain, 4, serial, count);
        let ld = parse_nikon_lens_data(&enc, Some(serial), Some(count), false);
        assert_eq!(ld.lens_position_abs, None);
        assert_eq!(ld.focus_steps_from_inf, Some(0x25));
        assert!(ld.effective_max_aperture.is_some());
    }

    #[test]
    fn nikon_nominal_max_aperture_from_lens_spec() {
        // Prime: 50mm f/2.8
        let prime = [(50, 1), (50, 1), (28, 10), (28, 10)];
        let v = nominal_max_aperture_from_lens_spec(&prime, Some(50.0)).expect("prime");
        assert!((v - 2.8).abs() < 1e-4);
        assert!(nominal_max_aperture_from_lens_spec(&prime, None).is_some());

        // Zoom 24-70 f/2.8-4 style interpolation: 24-50mm f/4-6.3
        let zoom = [(24, 1), (50, 1), (4, 1), (63, 10)];
        let wide = nominal_max_aperture_from_lens_spec(&zoom, Some(24.0)).expect("wide");
        assert!((wide - 4.0).abs() < 1e-4);
        let tele = nominal_max_aperture_from_lens_spec(&zoom, Some(50.0)).expect("tele");
        assert!((tele - 6.3).abs() < 1e-4);
        let mid = nominal_max_aperture_from_lens_spec(&zoom, Some(37.0)).expect("mid");
        assert!((mid - 5.15).abs() < 1e-3, "mid={mid}");
        // Clamped outside the focal range.
        let below = nominal_max_aperture_from_lens_spec(&zoom, Some(10.0)).expect("below");
        assert!((below - 4.0).abs() < 1e-4);
        let above = nominal_max_aperture_from_lens_spec(&zoom, Some(200.0)).expect("above");
        assert!((above - 6.3).abs() < 1e-4);
        // Missing focal length falls back to min_f.
        let none_fl = nominal_max_aperture_from_lens_spec(&zoom, None).expect("none fl");
        assert!((none_fl - 4.0).abs() < 1e-4);
        // Constant aperture zoom (min_f == max_f) is treated as prime aperture.
        let const_zoom = [(24, 1), (70, 1), (28, 10), (28, 10)];
        let c = nominal_max_aperture_from_lens_spec(&const_zoom, Some(50.0)).expect("const");
        assert!((c - 2.8).abs() < 1e-4);

        // Invalid inputs.
        assert_eq!(
            nominal_max_aperture_from_lens_spec(&[(50, 1), (50, 0), (28, 10), (28, 10)], Some(50.0)),
            None
        );
        assert_eq!(nominal_max_aperture_from_lens_spec(&[(50, 1)], Some(50.0)), None);
        assert_eq!(
            nominal_max_aperture_from_lens_spec(&[(50, 1), (50, 1), (0, 1), (0, 1)], Some(50.0)),
            None
        );
        assert_eq!(
            nominal_max_aperture_from_lens_spec(&[(50, 1), (50, 1), (100, 1), (100, 1)], Some(50.0)),
            None
        );
    }

    #[test]
    fn nikon_makernote_populates_z8_optics_fields() {
        let serial = 2001234u32;
        let count = 15432u32;
        let plain = z8_mc50_lens_data_plain();
        let enc_ld = decrypt_nikon_data(&plain, 4, serial, count);

        let mut mn = Vec::new();
        mn.extend_from_slice(b"Nikon\0");
        mn.extend_from_slice(&[0x02, 0x10, 0x00, 0x00]);
        let offset_base = mn.len();
        mn.extend_from_slice(b"II");
        mn.extend_from_slice(&u16_bytes(0x002A, true));
        mn.extend_from_slice(&u32_bytes(8, true));

        let mut lens_bytes = Vec::new();
        for (n, d) in [(50u32, 1u32), (50, 1), (28, 10), (28, 10)] {
            lens_bytes.extend_from_slice(&u32_bytes(n, true));
            lens_bytes.extend_from_slice(&u32_bytes(d, true));
        }
        let mut serial_bytes = serial.to_string().into_bytes();
        serial_bytes.push(0);

        build_ifd(
            &mut mn,
            &[
                RawIfdEntry {
                    tag: TAG_MN_SERIAL_NUMBER,
                    field_type: 2,
                    count: serial_bytes.len() as u32,
                    inline_or_data: serial_bytes,
                },
                RawIfdEntry {
                    tag: TAG_MN_LENS,
                    field_type: 5,
                    count: 4,
                    inline_or_data: lens_bytes,
                },
                RawIfdEntry {
                    tag: TAG_MN_SHUTTER_COUNT,
                    field_type: 4,
                    count: 1,
                    inline_or_data: u32_bytes(count, true),
                },
                RawIfdEntry {
                    tag: TAG_MN_LENS_DATA,
                    field_type: 7,
                    count: enc_ld.len() as u32,
                    inline_or_data: enc_ld,
                },
            ],
            0,
            true,
            offset_base,
        );

        let mut summary = NikonExifSummary {
            focal_length_mm: Some(50.0),
            ..NikonExifSummary::default()
        };
        parse_nikon_makernote(&mn, &mut summary);
        assert!((summary.focus_distance_m.expect("dist") - 0.1944).abs() < 0.001);
        assert!(!summary.is_infinity);
        assert!((summary.nikon_effective_max_aperture.expect("eff") - 4.6886).abs() < 0.001);
        assert!((summary.nikon_nominal_max_aperture.expect("nom") - 2.8).abs() < 1e-4);
        assert_eq!(summary.nikon_lens_position_abs, Some(5235));
        assert_eq!(summary.nikon_focus_steps_from_inf, Some(0x25));
        assert_eq!(summary.nikon_focus_distance_range_width, Some(2));
        assert_eq!(summary.nikon_lens_drive_end, Some(0));
    }

    #[test]
    fn nikon_summary_default_has_no_z8_optics_fields() {
        let s = NikonExifSummary::default();
        assert_eq!(s.nikon_effective_max_aperture, None);
        assert_eq!(s.nikon_nominal_max_aperture, None);
        assert_eq!(s.nikon_lens_position_abs, None);
        assert_eq!(s.nikon_focus_steps_from_inf, None);
        assert_eq!(s.nikon_focus_distance_range_width, None);
        assert_eq!(s.nikon_lens_drive_end, None);
    }

    #[test]
    fn nikon_lens_data_0802_0803_firmware2_infinity_garbage_and_ftz() {
        let serial = 2001234u32;
        let count = 15432u32;
        let raw_dist: u16 = 13221; // ~0.1944 m

        // 1. Z-mount lens with firmware 2.x (dec[0x35] == 2) on 0803 still decodes 0x4E
        let mut fw2 = vec![0u8; 0x60];
        fw2[0..4].copy_from_slice(b"0803");
        fw2[0x30..0x32].copy_from_slice(&28u16.to_le_bytes()); // Z MC 105mm
        fw2[0x35] = 2; // firmware 2.x
        fw2[0x4C] = 5;
        fw2[0x58] = 18;
        fw2[0x4E..0x50].copy_from_slice(&raw_dist.to_le_bytes());
        let enc_fw2 = decrypt_nikon_data(&fw2, 4, serial, count);
        let (dist_fw2, inf_fw2) =
            parse_nikon_lens_data_focus_distance(&enc_fw2, Some(serial), Some(count), false);
        assert!(!inf_fw2);
        assert!((dist_fw2.expect("fw2 dist") - 0.1944).abs() < 0.002);

        // 2. Z-mount infinity (dec[0x58] == 0) returns (None, true)
        let mut inf_plain = fw2.clone();
        inf_plain[0x58] = 0;
        let enc_inf = decrypt_nikon_data(&inf_plain, 4, serial, count);
        assert_eq!(
            parse_nikon_lens_data_focus_distance(&enc_inf, Some(serial), Some(count), false),
            (None, true)
        );

        // 3. Garbage decryption (wrong serial) must NOT fall back to 0x0B
        let (dist_bad, inf_bad) =
            parse_nikon_lens_data_focus_distance(&enc_fw2, Some(serial + 1), Some(count), false);
        assert_eq!((dist_bad, inf_bad), (None, false));

        // 4. FTZ F-mount: lens_id == 0, old_all_zero == false, new_all_zero (0x30..0x40) == true, dec[0x5F] = 1
        let mut ftz = vec![0u8; 0x60];
        ftz[0..4].copy_from_slice(b"0802");
        ftz[0x04] = 0x55; // non-zero old lens block
        ftz[0x0B] = 80; // 0.01 * 10^(80/40) = 1.00 m
        ftz[0x5F] = 0x01; // F-mount via FTZ
        let enc_ftz = decrypt_nikon_data(&ftz, 4, serial, count);
        let (dist_ftz, inf_ftz) =
            parse_nikon_lens_data_focus_distance(&enc_ftz, Some(serial), Some(count), false);
        assert!(!inf_ftz);
        assert!((dist_ftz.expect("ftz dist") - 1.0).abs() < 1e-4);

        // 5. Realistic Z8 + FTZ F-mount (e.g. AF-S 8-15mm f/3.5-4.5E): 0x15..0x2F has non-zero
        // auxiliary F-mount bytes while 0x30..0x40 is all zero and dec[0x5F] has bit 0 set (0x23).
        let mut ftz_real = vec![0u8; 0x6C];
        ftz_real[0..4].copy_from_slice(b"0802");
        ftz_real[0x04..0x15].copy_from_slice(&[
            0x18, 0x35, 0x08, 0x00, 0x9D, 0x11, 0x40, 0x39, 0x26, 0xA7, 0x40, 0x11, 0x26, 0x2C,
            0x34, 0xD2, 0x34,
        ]);
        ftz_real[0x15..0x2C].copy_from_slice(&[
            0x13, 0x62, 0x1D, 0x64, 0x07, 0x00, 0x03, 0x00, 0x00, 0x00, 0x01, 0x00, 0x30, 0x00,
            0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x26,
        ]);
        ftz_real[0x5F] = 0x23;
        let enc_ftz_real = decrypt_nikon_data(&ftz_real, 4, serial, count);
        let (dist_real, inf_real) =
            parse_nikon_lens_data_focus_distance(&enc_ftz_real, Some(serial), Some(count), false);
        assert!(!inf_real);
        // dec[0x0B] = 0x39 = 57 => 0.01 * 10^(57/40) ≈ 0.2661 m
        assert!((dist_real.expect("ftz real dist") - 0.2661).abs() < 0.002);

        // 6. Z-mount finite far distance with FocusDistanceRangeWidth (0x4C) == 0
        // (e.g. Z 8 + NIKKOR Z 24-50mm f/4-6.3 at 7.37 m: 0x4C=0, 0x56=0, 0x58=2, 0x4E=0x7295)
        let mut far_z = vec![0u8; 0x6C];
        far_z[0..4].copy_from_slice(b"0802");
        far_z[0x30..0x32].copy_from_slice(&22u16.to_le_bytes()); // Nikkor Z 24-50mm f/4-6.3
        far_z[0x35] = 1;
        far_z[0x4C] = 0;
        far_z[0x4E..0x50].copy_from_slice(&0x7295u16.to_le_bytes()); // ~7.37 m
        far_z[0x56] = 0;
        far_z[0x58] = 2;
        let enc_far_z = decrypt_nikon_data(&far_z, 4, serial, count);
        let (dist_far_z, inf_far_z) =
            parse_nikon_lens_data_focus_distance(&enc_far_z, Some(serial), Some(count), false);
        assert!(!inf_far_z);
        assert!((dist_far_z.expect("far z dist") - 7.37).abs() < 0.02);

        // 7. LensDriveEnd (0x56 == 2) signals infinity in AF mode, but is ignored in MF mode
        let mut drive_inf = far_z.clone();
        drive_inf[0x56] = 2;
        let enc_drive_inf = decrypt_nikon_data(&drive_inf, 4, serial, count);
        assert_eq!(
            parse_nikon_lens_data_focus_distance(&enc_drive_inf, Some(serial), Some(count), false),
            (None, true)
        );
        let (dist_mf, inf_mf) =
            parse_nikon_lens_data_focus_distance(&enc_drive_inf, Some(serial), Some(count), true);
        assert!(!inf_mf);
        assert!((dist_mf.expect("mf dist") - 7.37).abs() < 0.02);
    }

    #[test]
    fn nikon_crop_area_sensor_pixel_size_and_non_numeric_serial() {
        let mut mn = Vec::new();
        mn.extend_from_slice(b"Nikon\0");
        mn.extend_from_slice(&[0x02, 0x10, 0x00, 0x00]);
        let offset_base = mn.len();
        mn.extend_from_slice(b"II");
        mn.extend_from_slice(&u16_bytes(0x002A, true));
        mn.extend_from_slice(&u32_bytes(8, true));

        let mut crop_bytes = Vec::new();
        for v in [0u16, 0, 8256, 5504] {
            crop_bytes.extend_from_slice(&u16_bytes(v, true));
        }
        let mut pitch_bytes = Vec::new();
        // 4.35 um = 435 / 100
        pitch_bytes.extend_from_slice(&u32_bytes(435, true));
        pitch_bytes.extend_from_slice(&u32_bytes(100, true));
        pitch_bytes.extend_from_slice(&u32_bytes(435, true));
        pitch_bytes.extend_from_slice(&u32_bytes(100, true));

        let mut dummy_ld = vec![0u8; 0x60];
        dummy_ld[0..4].copy_from_slice(b"0802");
        dummy_ld[0x30..0x32].copy_from_slice(&27u16.to_le_bytes());
        dummy_ld[0x4C] = 1;
        dummy_ld[0x58] = 42;
        dummy_ld[0x4E..0x50].copy_from_slice(&13221u16.to_le_bytes());
        let enc_ld = decrypt_nikon_data(&dummy_ld, 4, 0x60, 100);

        build_ifd(
            &mut mn,
            &[
                RawIfdEntry {
                    tag: TAG_MN_SERIAL_NUMBER,
                    field_type: 2,
                    count: 6,
                    inline_or_data: b"NO_SN\0".to_vec(),
                },
                RawIfdEntry {
                    tag: TAG_MN_CROP_AREA,
                    field_type: 3,
                    count: 4,
                    inline_or_data: crop_bytes,
                },
                RawIfdEntry {
                    tag: TAG_MN_SENSOR_PIXEL_SIZE,
                    field_type: 5,
                    count: 2,
                    inline_or_data: pitch_bytes,
                },
                RawIfdEntry {
                    tag: TAG_MN_SHUTTER_COUNT,
                    field_type: 4,
                    count: 1,
                    inline_or_data: u32_bytes(100, true),
                },
                RawIfdEntry {
                    tag: TAG_MN_LENS_DATA,
                    field_type: 7,
                    count: enc_ld.len() as u32,
                    inline_or_data: enc_ld,
                },
            ],
            0,
            true,
            offset_base,
        );

        let mut summary = NikonExifSummary::default();
        parse_nikon_makernote(&mn, &mut summary);
        assert_eq!(summary.image_dims_exif, Some((8256, 5504)));
        assert!((summary.sensor_pixel_pitch_um.expect("pitch") - 4.35).abs() < 1e-6);
        // Non-numeric serial must NOT fall back to 0x60
        assert_eq!(summary.focus_distance_m, None);
        assert!(!summary.is_infinity);
    }

    #[test]
    fn nikon_crop_area_overrides_ifd0_thumbnail_dims_via_parse_nikon_metadata() {
        use crate::meta::exif::{TAG_IMAGE_LENGTH, TAG_IMAGE_WIDTH, TAG_MAKE};

        let mut mn = Vec::new();
        mn.extend_from_slice(b"Nikon\0");
        mn.extend_from_slice(&[0x02, 0x10, 0x00, 0x00]);
        let offset_base = mn.len();
        mn.extend_from_slice(b"II");
        mn.extend_from_slice(&u16_bytes(0x002A, true));
        mn.extend_from_slice(&u32_bytes(8, true));

        let mut crop_bytes = Vec::new();
        for v in [12u16, 8, 8256, 5504] {
            crop_bytes.extend_from_slice(&u16_bytes(v, true));
        }
        build_ifd(
            &mut mn,
            &[RawIfdEntry {
                tag: TAG_MN_CROP_AREA,
                field_type: 3,
                count: 4,
                inline_or_data: crop_bytes,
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

        // ExifIFD has MakerNote only (no 0xA002/0xA003)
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
        // IFD0 has 160x120 thumbnail dimensions + Nikon Make + ExifIFD pointer
        let make = b"NIKON CORPORATION\0";
        let ifd0_off = build_ifd(
            &mut nef,
            &[
                RawIfdEntry {
                    tag: TAG_IMAGE_WIDTH,
                    field_type: 4,
                    count: 1,
                    inline_or_data: u32_bytes(160, true),
                },
                RawIfdEntry {
                    tag: TAG_IMAGE_LENGTH,
                    field_type: 4,
                    count: 1,
                    inline_or_data: u32_bytes(120, true),
                },
                RawIfdEntry {
                    tag: TAG_MAKE,
                    field_type: 2,
                    count: make.len() as u32,
                    inline_or_data: make.to_vec(),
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

        let meta = parse_nikon_metadata(&nef).expect("synthetic NEF with IFD0 160x120");
        assert_eq!(meta.image_dims_exif, Some((8256, 5504)));
    }

    #[test]
    fn nikon_legacy_lens_data_0100_0201_0204() {
        // raw_u8 = 80 => 0.01 * 10^(80/40) = 1.00 m
        let mut ld0100 = vec![0u8; 16];
        ld0100[0..4].copy_from_slice(b"0100");
        ld0100[0x09] = 80;
        let (d100, inf100) = parse_nikon_lens_data_focus_distance(&ld0100, None, None, false);
        assert!(!inf100);
        let d100 = d100.expect("0100");
        assert!((d100 - 1.0).abs() < 1e-4, "d100={d100}");

        let serial = 5012345u32;
        let count = 9876u32;

        let mut plain201 = vec![0u8; 20];
        plain201[0..4].copy_from_slice(b"0201");
        plain201[0x09] = 80;
        let enc201 = decrypt_nikon_data(&plain201, 4, serial, count);
        let (d201, inf201) =
            parse_nikon_lens_data_focus_distance(&enc201, Some(serial), Some(count), false);
        assert!(!inf201);
        let d201 = d201.expect("0201");
        assert!((d201 - 1.0).abs() < 1e-4, "d201={d201}");

        let mut plain204 = vec![0u8; 20];
        plain204[0..4].copy_from_slice(b"0204");
        plain204[0x0A] = 80;
        let enc204 = decrypt_nikon_data(&plain204, 4, serial, count);
        let (d204, inf204) =
            parse_nikon_lens_data_focus_distance(&enc204, Some(serial), Some(count), false);
        assert!(!inf204);
        let d204 = d204.expect("0204");
        assert!((d204 - 1.0).abs() < 1e-4, "d204={d204}");
    }

    #[test]
    fn nikon_f_mount_lens_data_0204_resolves_macro_lenses_and_spec_fallback() {
        let serial = 8218674u32;
        let count = 24967u32;

        // AF-S VR Micro-Nikkor 105mm f/2.8G IF-ED (D850 LensData0204)
        let mut plain_105 = vec![0u8; 33];
        plain_105[0..4].copy_from_slice(b"0204");
        plain_105[0x0A] = 82; // 1.122 m
        plain_105[0x0C..0x13].copy_from_slice(&[0x8A, 0x54, 0x6A, 0x6A, 0x24, 0x24, 0x8C]);
        let enc_105 = decrypt_nikon_data(&plain_105, 4, serial, count);
        let ld_105 = parse_nikon_lens_data(&enc_105, Some(serial), Some(count), false);
        assert!(!ld_105.is_infinity);
        assert!((ld_105.focus_distance_m.expect("105 dist") - 1.122).abs() < 0.01);
        assert_eq!(
            ld_105.f_mount_lens,
            Some("AF-S VR Micro-Nikkor 105mm f/2.8G IF-ED")
        );
        assert_eq!(ld_105.effective_max_aperture, None);
        assert_eq!(ld_105.lens_position_abs, None);

        // AF-S Micro Nikkor 60mm f/2.8G ED (D300S LensData0204)
        let mut plain_60 = vec![0u8; 33];
        plain_60[0..4].copy_from_slice(b"0204");
        plain_60[0x0A] = 57; // ~0.266 m
        plain_60[0x0C..0x13].copy_from_slice(&[0x9C, 0x54, 0x56, 0x56, 0x24, 0x24, 0x9E]);
        let enc_60 = decrypt_nikon_data(&plain_60, 4, serial, count);
        let lens_60 = parse_nikon_lens_data(&enc_60, Some(serial), Some(count), false).f_mount_lens;
        assert_eq!(lens_60, Some("AF-S Micro Nikkor 60mm f/2.8G ED"));

        // TAG_MN_LENS fallback formatting
        assert_eq!(
            format_nikon_lens_spec_tag(&[(105, 1), (105, 1), (28, 10), (28, 10)]).as_deref(),
            Some("105mm f/2.8")
        );
        assert_eq!(
            format_nikon_lens_spec_tag(&[(8, 1), (15, 1), (35, 10), (45, 10)]).as_deref(),
            Some("8-15mm f/3.5-4.5")
        );
    }
}
