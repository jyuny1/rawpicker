//! Sony MakerNote AF and optical metadata parser.

use crate::meta::frame::af_box_to_norm;
use crate::meta::model::{AfPrecision, AfRegion, AfRegionRole, NormRect};
use crate::meta::nikon::afinfo2::AfAreaMode;
use crate::meta::nikon::{AfBox, FocusMode, NikonExifSummary};
use crate::meta::tiff::{IfdEntry, TiffReader};

pub(crate) const TAG_SONY_FOCUS_MODE: u16 = 0x201B;
pub(crate) const TAG_SONY_AF_AREA_MODE_SETTING: u16 = 0x201C;
pub(crate) const TAG_SONY_AF_TRACKING: u16 = 0x2021;
pub(crate) const TAG_SONY_FOCUS_LOCATION: u16 = 0x2027;
pub(crate) const TAG_SONY_TAG_202A: u16 = 0x202A;
pub(crate) const TAG_SONY_FOCUS_FRAME_SIZE: u16 = 0x2037;
pub(crate) const TAG_SONY_TAG_9402: u16 = 0x9402;
pub(crate) const TAG_SONY_TAG_9416: u16 = 0x9416;
pub(crate) const TAG_SONY_CREATIVE_STYLE: u16 = 0xB020;

const fn build_decipher_lut() -> [u8; 256] {
    let mut inv = [0u8; 256];
    let mut b: usize = 0;
    while b < 249 {
        let c = (b * b * b) % 249;
        inv[c] = b as u8;
        b += 1;
    }
    let mut b2: usize = 249;
    while b2 < 256 {
        inv[b2] = b2 as u8;
        b2 += 1;
    }
    inv
}

/// Exact inverse lookup table for Sony's byte cipher `c = (b^3) % 249`.
pub const SONY_DECIPHER_LUT: [u8; 256] = build_decipher_lut();

#[inline]
pub fn decipher_byte(c: u8) -> u8 {
    SONY_DECIPHER_LUT[c as usize]
}

fn read_uint(reader: &TiffReader<'_>, entry: &IfdEntry<'_>) -> Option<u16> {
    if entry.count == 0 {
        return None;
    }
    let bytes = reader.entry_bytes(entry)?;
    match entry.field_type {
        1 | 6 => bytes.first().copied().map(u16::from),
        3 | 8 => reader.endian.read_u16(bytes.get(0..2)?),
        4 | 9 => reader
            .endian
            .read_u32(bytes.get(0..4)?)
            .and_then(|v| u16::try_from(v).ok()),
        _ => None,
    }
}

fn sony_focus_mode(code: u16) -> FocusMode {
    match code {
        0 => FocusMode::Manual,
        2 => FocusMode::AfS,
        3 => FocusMode::AfC,
        4 => FocusMode::Unknown("AF-A".to_string()),
        6 => FocusMode::Unknown("DMF".to_string()),
        7 => FocusMode::Unknown("AF-D".to_string()),
        _ => FocusMode::Unknown(String::new()),
    }
}

fn sony_area_mode(code: u16) -> Option<AfAreaMode> {
    match code {
        0 => Some(AfAreaMode::Sony("Wide")),
        1 => Some(AfAreaMode::Sony("Center")),
        3 => Some(AfAreaMode::Sony("Flexible Spot")),
        4 => Some(AfAreaMode::Sony("Flexible Spot (LA-EA4)")),
        11 => Some(AfAreaMode::Sony("Zone")),
        12 => Some(AfAreaMode::Sony("Expanded Flexible Spot")),
        13 => Some(AfAreaMode::Sony("Custom AF Area")),
        14 => Some(AfAreaMode::Sony("Tracking: Zone")),
        15 => Some(AfAreaMode::Sony("Tracking: Center")),
        16 => Some(AfAreaMode::Sony("Tracking: Spot S/M/L")),
        17 => Some(AfAreaMode::Sony("Tracking: Expanded Spot")),
        _ => None,
    }
}

fn sony_af_tracking(code: u16) -> Option<&'static str> {
    match code {
        1 => Some("Face/Eye"),
        2 => Some("Lock-On AF"),
        _ => None,
    }
}

fn is_sony_apsc_model(model: Option<&str>) -> bool {
    let Some(raw) = model else {
        return false;
    };
    let upper = raw.trim().to_ascii_uppercase();
    ["ILCE-6", "ILCE-5", "NEX-", "ZV-E10", "ILME-FX30", "A6", "SLT-A"]
        .iter()
        .any(|p| upper.contains(p))
}

fn parse_ascii_trimmed(bytes: &[u8]) -> Option<String> {
    let before_nul = match bytes.iter().position(|&b| b == 0) {
        Some(idx) => bytes.get(0..idx)?,
        None => bytes,
    };
    let s = String::from_utf8_lossy(before_nul).trim().to_string();
    if s.is_empty() {
        None
    } else {
        Some(s)
    }
}

/// Parses Sony MakerNote IFD at `maker_value_offset` using the main `TiffReader`.
///
/// Sony MakerNote (`0x927C`) is a plain IFD with no internal TIFF header; its offsets are
/// absolute file offsets within `reader.data`.
pub(crate) fn parse_sony_makernote(
    reader: &TiffReader<'_>,
    maker_value_offset: u32,
    summary: &mut NikonExifSummary,
) {
    let Ok((entries, _)) = reader.read_ifd(maker_value_offset) else {
        return;
    };

    let mut focus_location: Option<[u16; 4]> = None;
    let mut focus_frame_size: Option<[u16; 3]> = None;
    let mut pdaf_202a: Option<&[u8]> = None;

    for entry in &entries {
        match entry.tag {
            TAG_SONY_FOCUS_MODE => {
                if let Some(code) = read_uint(reader, entry) {
                    summary.focus_mode = sony_focus_mode(code);
                }
            }
            TAG_SONY_AF_AREA_MODE_SETTING => {
                if let Some(code) = read_uint(reader, entry) {
                    summary.af_area_mode = sony_area_mode(code);
                }
            }
            TAG_SONY_AF_TRACKING => {
                if let Some(trk) = read_uint(reader, entry).and_then(sony_af_tracking) {
                    if summary.af_tracking.is_none() {
                        summary.af_tracking = Some(trk);
                    }
                }
            }
            TAG_SONY_FOCUS_LOCATION => {
                if entry.count >= 4 {
                    if let Some(bytes) = reader.entry_bytes(entry) {
                        if bytes.len() >= 8 {
                            if let (Some(w), Some(h), Some(cx), Some(cy)) = (
                                reader.endian.read_u16(&bytes[0..2]),
                                reader.endian.read_u16(&bytes[2..4]),
                                reader.endian.read_u16(&bytes[4..6]),
                                reader.endian.read_u16(&bytes[6..8]),
                            ) {
                                focus_location = Some([w, h, cx, cy]);
                            }
                        }
                    }
                }
            }
            TAG_SONY_FOCUS_FRAME_SIZE => {
                if let Some(bytes) = reader.entry_bytes(entry) {
                    if bytes.len() >= 6 {
                        let w = u16::from_le_bytes([bytes[0], bytes[1]]);
                        let h = u16::from_le_bytes([bytes[2], bytes[3]]);
                        let valid = u16::from_le_bytes([bytes[4], bytes[5]]);
                        focus_frame_size = Some([w, h, valid]);
                    }
                }
            }
            TAG_SONY_TAG_202A => {
                pdaf_202a = reader.entry_bytes(entry);
            }
            TAG_SONY_CREATIVE_STYLE => {
                if let Some(s) = reader.entry_ascii(entry) {
                    if !s.is_empty() {
                        summary.creative_style = Some(s);
                    }
                } else if let Some(bytes) = reader.entry_bytes(entry) {
                    if let Some(s) = parse_ascii_trimmed(bytes) {
                        summary.creative_style = Some(s);
                    }
                }
            }
            TAG_SONY_TAG_9402 => {
                if let Some(bytes) = reader.entry_bytes(entry) {
                    if bytes.len() > 0x17 {
                        let d0 = decipher_byte(bytes[0]);
                        if d0 != 0x05 && d0 != 0xFF {
                            match decipher_byte(bytes[0x17]) {
                                14 => summary.af_tracking = Some("Tracking"),
                                15 => summary.af_tracking = Some("Face Tracking"),
                                20 => summary.af_tracking = Some("Animal Eye"),
                                21 => summary.af_tracking = Some("Human Eye"),
                                22 => summary.af_tracking = Some("Object Tracking"),
                                255 => summary.focus_mode = FocusMode::Manual,
                                _ => {}
                            }
                            if bytes.len() > 0x2D {
                                let fp = decipher_byte(bytes[0x2D]);
                                summary.sony_focus_position2 = Some(fp);
                                if (1..255).contains(&fp) {
                                    let fl35 = summary
                                        .focal_length_35mm
                                        .filter(|&v| v > 0.0)
                                        .or_else(|| {
                                            summary.focal_length_mm.filter(|&fl| fl > 0.0).map(
                                                |fl| {
                                                    let crop = if is_sony_apsc_model(
                                                        summary.camera_model.as_deref(),
                                                    ) {
                                                        1.5
                                                    } else {
                                                        1.0
                                                    };
                                                    (fl * crop) as f32
                                                },
                                            )
                                        });
                                    if let Some(fl35) = fl35 {
                                        if fl35 > 0.0 {
                                            let dist = (((2.0_f64.powf(fp as f64 / 16.0 - 5.0)
                                                + 1.0)
                                                * f64::from(fl35))
                                                / 1000.0)
                                                as f32;
                                            summary.focus_distance_m = Some(dist);
                                        }
                                    }
                                }
                            }
                        }
                    }
                }
            }
            TAG_SONY_TAG_9416 => {
                if let Some(bytes) = reader.entry_bytes(entry) {
                    if bytes.len() >= 0x12 {
                        let d0 = decipher_byte(bytes[0x10]);
                        let d1 = decipher_byte(bytes[0x11]);
                        let v = u16::from_le_bytes([d0, d1]);
                        if v > 0 {
                            let f = 2.0_f64.powf((f64::from(v) / 256.0 - 16.0) / 2.0);
                            if (0.7..=64.0).contains(&f) {
                                summary.sony_f_number_2 = Some(f as f32);
                            }
                        }
                    }
                }
            }
            _ => {}
        }
    }

    if let Some([img_w, img_h, cx, cy]) = focus_location {
        if img_w > 0 && img_h > 0 {
            summary.focus_frame_dims = Some((u32::from(img_w), u32::from(img_h)));
            if summary.focus_mode != FocusMode::Manual {
                match focus_frame_size {
                    Some([box_w, box_h, valid]) => {
                        if valid != 0 && box_w > 0 && box_h > 0 {
                            let ab = AfBox {
                                x: u32::from(cx),
                                y: u32::from(cy),
                                w: u32::from(box_w),
                                h: u32::from(box_h),
                                af_image_w: u32::from(img_w),
                                af_image_h: u32::from(img_h),
                            };
                            summary.af_box = Some(ab);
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
                    None if cx <= img_w && cy <= img_h => {
                        let fw = f32::from(img_w);
                        let fh = f32::from(img_h);
                        let rect = NormRect::from_center_size(
                            f32::from(cx) / fw,
                            f32::from(cy) / fh,
                            0.04,
                            0.04 * (fw / fh),
                        );
                        summary.af_regions.push(AfRegion {
                            rect,
                            role: AfRegionRole::Selected,
                            precision: AfPrecision::GridApprox,
                            label: Some("AF".to_string()),
                        });
                    }
                    None => {}
                }
            }
        }
    }

    if summary.focus_mode != FocusMode::Manual {
        if let Some(bytes) = pdaf_202a {
            parse_tag_202a(bytes, &mut summary.af_regions);
        }
    }
}

fn parse_tag_202a(bytes: &[u8], af_regions: &mut Vec<AfRegion>) {
    if bytes.len() < 6 || bytes[0] != 1 {
        return;
    }
    let count = bytes[1] as usize;
    let area_w = u16::from_le_bytes([bytes[2], bytes[3]]);
    let area_h = u16::from_le_bytes([bytes[4], bytes[5]]);
    if count == 0 || area_w == 0 || area_h == 0 {
        return;
    }
    let map_w = f32::from(area_w);
    // Sony Tag202a reports area_h=428 (3:2 active area) while PDAF y-coordinates are on 480 rows.
    let map_h = if area_w == 640 && area_h == 428 {
        480.0
    } else {
        f32::from(area_h)
    };

    const BOX_W: f32 = 0.039 * 0.5;
    let box_h = BOX_W * (map_w / map_h);

    for i in 0..count {
        let off = 6 + i * 4;
        let Some(pair) = bytes.get(off..off + 4) else {
            break;
        };
        let px = u16::from_le_bytes([pair[0], pair[1]]);
        let py = u16::from_le_bytes([pair[2], pair[3]]);
        let cx = f32::from(px) / map_w;
        let cy = f32::from(py) / map_h;
        if !(0.0..=1.0).contains(&cx) || !(0.0..=1.0).contains(&cy) {
            continue;
        }
        af_regions.push(AfRegion {
            rect: NormRect::from_center_size(cx, cy, BOX_W, box_h),
            role: AfRegionRole::Used,
            precision: AfPrecision::GridApprox,
            label: None,
        });
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::meta::exif::{
        parse_nikon_metadata, TAG_FOCAL_LENGTH_35MM, TAG_MAKE, TAG_MAKER_NOTE, TAG_MODEL,
    };
    use crate::meta::nikon::FocusResult;
    use crate::meta::quirks::Vendor;
    use crate::meta::test_util::{build_ifd, u16_bytes, u32_bytes, RawIfdEntry};
    use crate::meta::tiff::TAG_EXIF_IFD;

    fn cipher_byte(b: u8) -> u8 {
        if (b as usize) < 249 {
            let x = b as usize;
            ((x * x * x) % 249) as u8
        } else {
            b
        }
    }

    fn build_synthetic_arw(mn_entries: Vec<RawIfdEntry>, fl35: Option<u16>) -> Vec<u8> {
        let mut buf = Vec::new();
        buf.extend_from_slice(b"II");
        buf.extend_from_slice(&u16_bytes(0x002A, true));
        let ifd0_ptr = buf.len();
        buf.extend_from_slice(&[0u8; 4]);

        // Place MakerNote IFD first at an absolute offset in the file.
        let mn_off = build_ifd(&mut buf, &mn_entries, 0, true, 0);

        let mut exif_entries = Vec::new();
        if let Some(f35) = fl35 {
            exif_entries.push(RawIfdEntry {
                tag: TAG_FOCAL_LENGTH_35MM,
                field_type: 3,
                count: 1,
                inline_or_data: u16_bytes(f35, true),
            });
        }
        // MakerNote entry points directly to mn_off (absolute offset, no internal TIFF header).
        exif_entries.push(RawIfdEntry {
            tag: TAG_MAKER_NOTE,
            field_type: 7,
            count: 64,
            inline_or_data: u32_bytes(mn_off, true),
        });
        // Wait: build_ifd writes `inline_or_data` as an offset if len > 4, or inline 4 bytes if len <= 4!
        // Since count=64, total=64 > 4, we must place the raw 4-byte offset directly.
        // Instead of relying on build_ifd's data_cursor for MakerNote, patch the 4-byte value/offset after build_ifd.
        let exif_off = build_ifd(&mut buf, &exif_entries, 0, true, 0);
        // Patch MakerNote's 4-byte offset to point to `mn_off`:
        let mn_entry_idx = exif_entries.len() - 1;
        let mn_val_off = exif_off as usize + 2 + mn_entry_idx * 12 + 8;
        buf[mn_val_off..mn_val_off + 4].copy_from_slice(&u32_bytes(mn_off, true));

        let ifd0_off = build_ifd(
            &mut buf,
            &[
                RawIfdEntry {
                    tag: TAG_MAKE,
                    field_type: 2,
                    count: 5,
                    inline_or_data: b"SONY\0".to_vec(),
                },
                RawIfdEntry {
                    tag: TAG_MODEL,
                    field_type: 2,
                    count: 10,
                    inline_or_data: b"ILCE-7RM5\0".to_vec(),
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
        buf[ifd0_ptr..ifd0_ptr + 4].copy_from_slice(&u32_bytes(ifd0_off, true));
        buf
    }

    #[test]
    fn test_sony_cipher_inverse() {
        for b in 0u8..=255 {
            let enc = cipher_byte(b);
            assert_eq!(decipher_byte(enc), b, "roundtrip failed for {b}");
        }
        // 249..=255 are identity
        for b in 249u8..=255 {
            assert_eq!(decipher_byte(b), b);
        }
    }

    #[test]
    fn test_sony_focus_box_and_guards() {
        let focus_loc = [
            9504u16.to_le_bytes(),
            6336u16.to_le_bytes(),
            3861u16.to_le_bytes(),
            3168u16.to_le_bytes(),
        ]
        .concat();
        let frame_size = [
            564u16.to_le_bytes(),
            502u16.to_le_bytes(),
            257u16.to_le_bytes(),
        ]
        .concat();

        let arw = build_synthetic_arw(
            vec![
                RawIfdEntry {
                    tag: TAG_SONY_FOCUS_MODE,
                    field_type: 1,
                    count: 1,
                    inline_or_data: vec![3], // AF-C
                },
                RawIfdEntry {
                    tag: TAG_SONY_AF_AREA_MODE_SETTING,
                    field_type: 1,
                    count: 1,
                    inline_or_data: vec![3], // Flexible Spot
                },
                RawIfdEntry {
                    tag: TAG_SONY_AF_TRACKING,
                    field_type: 1,
                    count: 1,
                    inline_or_data: vec![1], // Face/Eye
                },
                RawIfdEntry {
                    tag: TAG_SONY_FOCUS_LOCATION,
                    field_type: 3,
                    count: 4,
                    inline_or_data: focus_loc.clone(),
                },
                RawIfdEntry {
                    tag: TAG_SONY_FOCUS_FRAME_SIZE,
                    field_type: 7,
                    count: 6,
                    inline_or_data: frame_size.clone(),
                },
                RawIfdEntry {
                    tag: TAG_SONY_CREATIVE_STYLE,
                    field_type: 2,
                    count: 8,
                    inline_or_data: b"Neutral\0".to_vec(),
                },
            ],
            Some(90),
        );

        let meta = parse_nikon_metadata(&arw).expect("valid synthetic ARW");
        assert_eq!(meta.vendor, Vendor::Sony);
        assert_eq!(meta.focus_mode, FocusMode::AfC);
        assert_eq!(meta.af_area_mode, Some(AfAreaMode::Sony("Flexible Spot")));
        assert_eq!(
            meta.af_area_mode.unwrap().label(),
            "Flexible Spot"
        );
        assert_eq!(meta.af_tracking, Some("Face/Eye"));
        assert_eq!(meta.focus_result, FocusResult::NotRecorded);
        assert_eq!(meta.focus_frame_dims, Some((9504, 6336)));
        assert_eq!(
            meta.af_box,
            Some(AfBox {
                x: 3861,
                y: 3168,
                w: 564,
                h: 502,
                af_image_w: 9504,
                af_image_h: 6336,
            })
        );
        assert_eq!(meta.af_regions.len(), 1);
        assert_eq!(meta.af_regions[0].role, AfRegionRole::Selected);
        assert_eq!(meta.af_regions[0].precision, AfPrecision::Exact);
        assert_eq!(meta.creative_style.as_deref(), Some("Neutral"));

        // Guard 1: Manual focus skips af_box and af_regions
        let mf_arw = build_synthetic_arw(
            vec![
                RawIfdEntry {
                    tag: TAG_SONY_FOCUS_MODE,
                    field_type: 1,
                    count: 1,
                    inline_or_data: vec![0], // Manual
                },
                RawIfdEntry {
                    tag: TAG_SONY_FOCUS_LOCATION,
                    field_type: 3,
                    count: 4,
                    inline_or_data: focus_loc.clone(),
                },
                RawIfdEntry {
                    tag: TAG_SONY_FOCUS_FRAME_SIZE,
                    field_type: 7,
                    count: 6,
                    inline_or_data: frame_size,
                },
            ],
            Some(90),
        );
        let mf_meta = parse_nikon_metadata(&mf_arw).expect("valid MF synthetic ARW");
        assert_eq!(mf_meta.focus_mode, FocusMode::Manual);
        assert_eq!(mf_meta.af_box, None);
        assert!(mf_meta.af_regions.is_empty());

        // Guard 2: FocusFrameSize[2] == 0 (invalid) skips af_box
        let invalid_frame = [
            564u16.to_le_bytes(),
            502u16.to_le_bytes(),
            0u16.to_le_bytes(),
        ]
        .concat();
        let inv_arw = build_synthetic_arw(
            vec![
                RawIfdEntry {
                    tag: TAG_SONY_FOCUS_MODE,
                    field_type: 1,
                    count: 1,
                    inline_or_data: vec![3],
                },
                RawIfdEntry {
                    tag: TAG_SONY_FOCUS_LOCATION,
                    field_type: 3,
                    count: 4,
                    inline_or_data: focus_loc,
                },
                RawIfdEntry {
                    tag: TAG_SONY_FOCUS_FRAME_SIZE,
                    field_type: 7,
                    count: 6,
                    inline_or_data: invalid_frame,
                },
            ],
            Some(90),
        );
        let inv_meta = parse_nikon_metadata(&inv_arw).expect("valid invalid-frame ARW");
        assert_eq!(inv_meta.af_box, None);
        assert!(inv_meta.af_regions.is_empty());
    }

    #[test]
    fn test_sony_tag_202a_480_row_pdaf_mapping() {
        let mut tag_202a = Vec::new();
        tag_202a.push(1); // version/flag
        tag_202a.push(2); // count = 2
        tag_202a.extend_from_slice(&640u16.to_le_bytes()); // area_w
        tag_202a.extend_from_slice(&428u16.to_le_bytes()); // area_h
        // Point 0: (252, 240) -> center y should be 240/480 = 0.5, NOT 240/428
        tag_202a.extend_from_slice(&252u16.to_le_bytes());
        tag_202a.extend_from_slice(&240u16.to_le_bytes());
        // Point 1: (320, 120) -> cx = 0.5, cy = 0.25
        tag_202a.extend_from_slice(&320u16.to_le_bytes());
        tag_202a.extend_from_slice(&120u16.to_le_bytes());

        let arw = build_synthetic_arw(
            vec![
                RawIfdEntry {
                    tag: TAG_SONY_FOCUS_MODE,
                    field_type: 1,
                    count: 1,
                    inline_or_data: vec![3],
                },
                RawIfdEntry {
                    tag: TAG_SONY_TAG_202A,
                    field_type: 7,
                    count: tag_202a.len() as u32,
                    inline_or_data: tag_202a.clone(),
                },
            ],
            None,
        );
        let meta = parse_nikon_metadata(&arw).expect("valid 202a ARW");
        assert_eq!(meta.af_regions.len(), 2);
        assert_eq!(meta.af_regions[0].role, AfRegionRole::Used);
        assert_eq!(meta.af_regions[0].precision, AfPrecision::GridApprox);
        let (cx0, cy0) = meta.af_regions[0].rect.center();
        assert!((cx0 - 252.0 / 640.0).abs() < 1e-5);
        assert!((cy0 - 0.5).abs() < 1e-5, "expected 0.5 on 480 rows, got {cy0}");

        let (cx1, cy1) = meta.af_regions[1].rect.center();
        assert!((cx1 - 0.5).abs() < 1e-5);
        assert!((cy1 - 0.25).abs() < 1e-5);

        // Manual focus skips 202a points
        let mf_arw = build_synthetic_arw(
            vec![
                RawIfdEntry {
                    tag: TAG_SONY_FOCUS_MODE,
                    field_type: 1,
                    count: 1,
                    inline_or_data: vec![0],
                },
                RawIfdEntry {
                    tag: TAG_SONY_TAG_202A,
                    field_type: 7,
                    count: tag_202a.len() as u32,
                    inline_or_data: tag_202a,
                },
            ],
            None,
        );
        let mf_meta = parse_nikon_metadata(&mf_arw).expect("valid MF 202a ARW");
        assert!(mf_meta.af_regions.is_empty());
    }

    #[test]
    fn test_sony_cipher_optical_tags() {
        let mut tag_9402 = vec![0u8; 0x30];
        tag_9402[0] = cipher_byte(0x26);
        tag_9402[0x2D] = cipher_byte(109);

        // Encode f=5.1593 -> v=5308 = 0x14BC (LE: 0xBC, 0x14)
        let mut tag_9416 = vec![0u8; 0x12];
        tag_9416[0x10] = cipher_byte(0xBC);
        tag_9416[0x11] = cipher_byte(0x14);

        let arw = build_synthetic_arw(
            vec![
                RawIfdEntry {
                    tag: TAG_SONY_TAG_9402,
                    field_type: 7,
                    count: tag_9402.len() as u32,
                    inline_or_data: tag_9402,
                },
                RawIfdEntry {
                    tag: TAG_SONY_TAG_9416,
                    field_type: 7,
                    count: tag_9416.len() as u32,
                    inline_or_data: tag_9416,
                },
            ],
            Some(90),
        );

        let meta = parse_nikon_metadata(&arw).expect("valid cipher ARW");
        assert_eq!(meta.focal_length_35mm, Some(90.0));
        assert_eq!(meta.sony_focus_position2, Some(109));
        let dist = meta.focus_distance_m.expect("focus_distance_m");
        assert!((dist - 0.406).abs() < 0.01, "unexpected dist {dist}");
        let f2 = meta.sony_f_number_2.expect("sony_f_number_2");
        assert!((f2 - 5.16).abs() < 0.02, "unexpected f2 {f2}");

        // Guard: byte 0 == 0x05 skips 0x9402
        let mut tag_9402_skip = vec![0u8; 0x30];
        tag_9402_skip[0] = cipher_byte(0x05);
        tag_9402_skip[0x2D] = cipher_byte(109);
        let skip_arw = build_synthetic_arw(
            vec![RawIfdEntry {
                tag: TAG_SONY_TAG_9402,
                field_type: 7,
                count: tag_9402_skip.len() as u32,
                inline_or_data: tag_9402_skip,
            }],
            Some(90),
        );
        let skip_meta = parse_nikon_metadata(&skip_arw).expect("valid skip ARW");
        assert_eq!(skip_meta.sony_focus_position2, None);
        assert_eq!(skip_meta.focus_distance_m, None);
    }

    #[test]
    #[ignore]
    fn test_real_arw_dsc09047_7rm5() {
        let bytes = std::fs::read("/mnt/e/rawpicker/sample_raw/DSC09047.ARW")
            .expect("read DSC09047.ARW");
        let meta = parse_nikon_metadata(&bytes).expect("parse DSC09047.ARW");
        assert_eq!(meta.vendor, Vendor::Sony);
        assert_eq!(meta.camera_model.as_deref(), Some("ILCE-7RM5"));
        assert_eq!(meta.focus_mode, FocusMode::AfC);
        assert_eq!(meta.af_area_mode, Some(AfAreaMode::Sony("Flexible Spot")));
        assert_eq!(meta.creative_style.as_deref(), Some("Neutral"));
        assert_eq!(meta.focus_frame_dims, Some((9504, 6336)));
        assert_eq!(meta.sony_focus_position2, Some(109));
        let f2 = meta.sony_f_number_2.expect("sony_f_number_2");
        assert!((f2 - 5.16).abs() < 0.02);
        assert!(meta.af_box.is_some());
        assert!(!meta.af_regions.is_empty());
    }

    #[test]
    #[ignore]
    fn test_real_arw_dsc01381_7sm3() {
        let bytes = std::fs::read("/mnt/e/rawpicker/sample_raw/DSC01381.ARW")
            .expect("read DSC01381.ARW");
        let meta = parse_nikon_metadata(&bytes).expect("parse DSC01381.ARW");
        assert_eq!(meta.vendor, Vendor::Sony);
        assert_eq!(meta.camera_model.as_deref(), Some("ILCE-7SM3"));
        assert_eq!(meta.focus_mode, FocusMode::AfC);
        assert_eq!(meta.af_area_mode, Some(AfAreaMode::Sony("Wide")));
        assert_eq!(meta.creative_style.as_deref(), Some("FL"));
        assert_eq!(meta.focus_frame_dims, Some((4240, 2832)));
        assert_eq!(meta.sony_focus_position2, Some(106));
        let f2 = meta.sony_f_number_2.expect("sony_f_number_2");
        assert!((f2 - 4.33).abs() < 0.02);
        assert!(meta.af_box.is_some());
        assert!(!meta.af_regions.is_empty());
    }

    #[test]
    fn sony_tag_9402_focus_distance_falls_back_without_35mm_tag() {
        use crate::meta::exif::TAG_FOCAL_LENGTH;
        use crate::meta::test_util::build_ifd;

        let mut buf = b"II\x2A\x00\x00\x00\x00\x00".to_vec();
        let make = b"SONY\0".to_vec();
        let model = b"ILCE-6700\0".to_vec();
        let fl_rat = [90u32.to_le_bytes(), 1u32.to_le_bytes()].concat();
        let mut tag_9402 = vec![cipher_byte(0); 0x30];
        tag_9402[0] = cipher_byte(0x01);
        tag_9402[0x2D] = cipher_byte(109);

        let mn_off = build_ifd(
            &mut buf,
            &[RawIfdEntry {
                tag: TAG_SONY_TAG_9402,
                field_type: 7,
                count: tag_9402.len() as u32,
                inline_or_data: tag_9402,
            }],
            0,
            true,
            0,
        );
        let exif_off = build_ifd(
            &mut buf,
            &[
                RawIfdEntry {
                    tag: TAG_FOCAL_LENGTH,
                    field_type: 5,
                    count: 1,
                    inline_or_data: fl_rat,
                },
                RawIfdEntry {
                    tag: TAG_MAKER_NOTE,
                    field_type: 7,
                    count: 64,
                    inline_or_data: u32_bytes(mn_off, true),
                },
            ],
            0,
            true,
            0,
        );
        // Patch MakerNote value_or_offset to mn_off directly (count > 4 -> offset)
        let mn_entry_val_off = (exif_off as usize) + 2 + 12 + 8;
        buf[mn_entry_val_off..mn_entry_val_off + 4].copy_from_slice(&mn_off.to_le_bytes());

        let ifd0_off = build_ifd(
            &mut buf,
            &[
                RawIfdEntry {
                    tag: TAG_MAKE,
                    field_type: 2,
                    count: make.len() as u32,
                    inline_or_data: make,
                },
                RawIfdEntry {
                    tag: TAG_MODEL,
                    field_type: 2,
                    count: model.len() as u32,
                    inline_or_data: model,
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
        buf[4..8].copy_from_slice(&ifd0_off.to_le_bytes());

        let meta = parse_nikon_metadata(&buf).expect("valid ARW fallback");
        assert_eq!(meta.focal_length_35mm, None);
        let dist = meta.focus_distance_m.expect("focus_distance_m fallback");
        // (2^(109/16 - 5) + 1) * (90 * 1.5) / 1000 ≈ 0.606 m
        assert!((dist - 0.606).abs() < 0.02, "dist={dist}");
    }

    #[test]
    fn sony_area_mode_4_and_13_and_9402_byte_17_and_2027_fallback_and_202a_size() {
        // 1. 0x201C codes 4 and 13
        assert_eq!(
            sony_area_mode(4),
            Some(AfAreaMode::Sony("Flexible Spot (LA-EA4)"))
        );
        assert_eq!(sony_area_mode(13), Some(AfAreaMode::Sony("Custom AF Area")));

        // 2. 0x9402[0x17] = 21 (Human Eye) + 0x2027 without 0x2037 fallback + 0x202A size
        let focus_loc = [
            6000u16.to_le_bytes(),
            4000u16.to_le_bytes(),
            3000u16.to_le_bytes(),
            2000u16.to_le_bytes(),
        ]
        .concat();
        let mut tag_9402 = vec![cipher_byte(0); 0x30];
        tag_9402[0] = cipher_byte(0x26);
        tag_9402[0x17] = cipher_byte(21); // Human Eye

        let mut tag_202a = vec![1u8, 1u8];
        tag_202a.extend_from_slice(&640u16.to_le_bytes());
        tag_202a.extend_from_slice(&428u16.to_le_bytes());
        tag_202a.extend_from_slice(&160u16.to_le_bytes());
        tag_202a.extend_from_slice(&120u16.to_le_bytes());

        let arw = build_synthetic_arw(
            vec![
                RawIfdEntry {
                    tag: TAG_SONY_FOCUS_MODE,
                    field_type: 1,
                    count: 1,
                    inline_or_data: vec![3], // AF-C
                },
                RawIfdEntry {
                    tag: TAG_SONY_AF_AREA_MODE_SETTING,
                    field_type: 1,
                    count: 1,
                    inline_or_data: vec![13], // Custom AF Area
                },
                RawIfdEntry {
                    tag: TAG_SONY_AF_TRACKING,
                    field_type: 1,
                    count: 1,
                    inline_or_data: vec![1], // generic Face/Eye must be refined by 0x9402[0x17]=21
                },
                RawIfdEntry {
                    tag: TAG_SONY_FOCUS_LOCATION,
                    field_type: 3,
                    count: 4,
                    inline_or_data: focus_loc.clone(),
                },
                RawIfdEntry {
                    tag: TAG_SONY_TAG_202A,
                    field_type: 7,
                    count: tag_202a.len() as u32,
                    inline_or_data: tag_202a,
                },
                RawIfdEntry {
                    tag: TAG_SONY_TAG_9402,
                    field_type: 7,
                    count: tag_9402.len() as u32,
                    inline_or_data: tag_9402,
                },
            ],
            None,
        );
        let meta = parse_nikon_metadata(&arw).expect("valid ARW");
        assert_eq!(meta.af_area_mode, Some(AfAreaMode::Sony("Custom AF Area")));
        assert_eq!(meta.af_tracking, Some("Human Eye"));
        assert_eq!(meta.af_box, None);
        assert_eq!(meta.af_regions.len(), 2);

        // When 0x9402[0x17] is 0 (no fine-grained match), 0x2021=1 ("Face/Eye") is preserved
        // and 0x2021=0 must not erase a fine-grained 0x9402[0x17] label even if 0x2021 comes after 0x9402
        let mut tag_9402_animal = vec![cipher_byte(0); 0x30];
        tag_9402_animal[0] = cipher_byte(0x26);
        tag_9402_animal[0x17] = cipher_byte(20); // Animal Eye
        let arw_order = build_synthetic_arw(
            vec![
                RawIfdEntry {
                    tag: TAG_SONY_TAG_9402,
                    field_type: 7,
                    count: tag_9402_animal.len() as u32,
                    inline_or_data: tag_9402_animal,
                },
                RawIfdEntry {
                    tag: TAG_SONY_AF_TRACKING,
                    field_type: 1,
                    count: 1,
                    inline_or_data: vec![0], // 0 must not overwrite Animal Eye
                },
            ],
            None,
        );
        let meta_order = parse_nikon_metadata(&arw_order).expect("valid ARW order");
        assert_eq!(meta_order.af_tracking, Some("Animal Eye"));

        // 0x2027 fallback region
        let fb = &meta.af_regions[0];
        assert_eq!(fb.role, AfRegionRole::Selected);
        assert_eq!(fb.precision, AfPrecision::GridApprox);
        assert_eq!(fb.label.as_deref(), Some("AF"));
        assert!(((fb.rect.x1 - fb.rect.x0) - 0.04).abs() < 1e-5);
        assert!(((fb.rect.y1 - fb.rect.y0) - 0.06).abs() < 1e-5);

        // 0x202A region width == 0.0195, height == 0.0195 * (640/480) = 0.026
        let pdaf = &meta.af_regions[1];
        assert_eq!(pdaf.role, AfRegionRole::Used);
        assert!(((pdaf.rect.x1 - pdaf.rect.x0) - 0.0195).abs() < 1e-5);
        assert!(((pdaf.rect.y1 - pdaf.rect.y0) - (0.0195 * (640.0 / 480.0))).abs() < 1e-5);

        // 3. 0x9402[0x17] == 255 overrides focus_mode to Manual and suppresses 0x2027 fallback
        let mut tag_9402_mf = vec![cipher_byte(0); 0x30];
        tag_9402_mf[0] = cipher_byte(0x26);
        tag_9402_mf[0x17] = cipher_byte(255); // Manual
        let mf_arw = build_synthetic_arw(
            vec![
                RawIfdEntry {
                    tag: TAG_SONY_FOCUS_MODE,
                    field_type: 1,
                    count: 1,
                    inline_or_data: vec![3], // AF-C initially
                },
                RawIfdEntry {
                    tag: TAG_SONY_FOCUS_LOCATION,
                    field_type: 3,
                    count: 4,
                    inline_or_data: focus_loc,
                },
                RawIfdEntry {
                    tag: TAG_SONY_TAG_9402,
                    field_type: 7,
                    count: tag_9402_mf.len() as u32,
                    inline_or_data: tag_9402_mf,
                },
            ],
            None,
        );
        let mf_meta = parse_nikon_metadata(&mf_arw).expect("valid MF 9402 ARW");
        assert_eq!(mf_meta.focus_mode, FocusMode::Manual);
        assert!(mf_meta.af_regions.is_empty());
    }
}
