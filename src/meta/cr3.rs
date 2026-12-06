//! Canon `.CR3` ISOBMFF container metadata and preview extractor.

use crate::color::ColorSpace;
use crate::meta::canon::parse_canon_makernote;
use crate::meta::exif::{
    apply_exif_ifd_entries, apply_ifd0_entries, finalize_capture_dates, ExifDateCandidates,
};
use crate::meta::nikon::{FocusResult, NikonExifSummary};
use crate::meta::quirks::Vendor;
use crate::meta::tiff::TiffReader;

pub(crate) const CANON_META_UUID: [u8; 16] = [
    0x85, 0xC0, 0xB6, 0x87, 0x82, 0x0F, 0x11, 0xE0, 0x81, 0x11, 0xF4, 0xCE, 0x46, 0x2B, 0x6A, 0x48,
];

pub(crate) const CANON_PRVW_UUID: [u8; 16] = [
    0xEA, 0xF4, 0x2B, 0x5E, 0x1C, 0x98, 0x4B, 0x88, 0xB9, 0xFB, 0xB7, 0xDC, 0x40, 0x6E, 0x4D, 0x16,
];

const MAX_ISOBMFF_BOXES: usize = 256;

#[derive(Debug, Default)]
pub(crate) struct Cr3Parts<'a> {
    pub cmt1: Option<&'a [u8]>,
    pub cmt2: Option<&'a [u8]>,
    pub cmt3: Option<&'a [u8]>,
    pub(crate) cmt4: Option<&'a [u8]>,
    pub thmb: Option<(usize, usize)>,
    pub prvw: Option<(usize, usize)>,
}

#[derive(Debug, Clone, Copy)]
struct IsoBox {
    box_type: [u8; 4],
    payload_start: usize,
    declared_end: usize,
}

/// Returns `true` if `bytes` begins with a Canon CR3 ISOBMFF `ftyp` (`crx `) header.
pub(crate) fn is_cr3(bytes: &[u8]) -> bool {
    if bytes.len() < 12 || &bytes[4..8] != b"ftyp" {
        return false;
    }
    if &bytes[8..12] == b"crx " {
        return true;
    }
    let Some(size_bytes) = bytes.get(0..4).and_then(|s| <[u8; 4]>::try_from(s).ok()) else {
        return false;
    };
    let box_size = u32::from_be_bytes(size_bytes) as usize;
    let end = box_size.min(bytes.len()).min(64);
    let mut off = 16usize;
    while off + 4 <= end {
        if &bytes[off..off + 4] == b"crx " {
            return true;
        }
        off += 4;
    }
    false
}

fn read_box_at(bytes: &[u8], pos: usize, container_end: usize) -> Option<IsoBox> {
    if pos + 8 > bytes.len() || pos + 8 > container_end {
        return None;
    }
    let size32 = u32::from_be_bytes(bytes[pos..pos + 4].try_into().ok()?) as usize;
    let box_type: [u8; 4] = bytes[pos + 4..pos + 8].try_into().ok()?;
    let (header_len, declared_end) = if size32 == 1 {
        if pos + 16 > bytes.len() || pos + 16 > container_end {
            return None;
        }
        let size64 = u64::from_be_bytes(bytes[pos + 8..pos + 16].try_into().ok()?);
        let total = usize::try_from(size64).ok()?;
        if total < 16 {
            return None;
        }
        (16usize, pos.checked_add(total)?)
    } else if size32 == 0 {
        (8usize, container_end)
    } else {
        if size32 < 8 {
            return None;
        }
        (8usize, pos.checked_add(size32)?)
    };

    let payload_start = pos.checked_add(header_len)?;
    if payload_start > declared_end {
        return None;
    }
    Some(IsoBox {
        box_type,
        payload_start,
        declared_end,
    })
}

fn iter_boxes(bytes: &[u8], start: usize, end: usize) -> Vec<IsoBox> {
    let mut out = Vec::new();
    let mut pos = start;
    let limit = end.min(bytes.len());
    while pos < limit && out.len() < MAX_ISOBMFF_BOXES {
        let Some(b) = read_box_at(bytes, pos, end) else {
            break;
        };
        if b.declared_end <= pos {
            break;
        }
        out.push(b);
        if b.declared_end >= end || b.declared_end >= bytes.len() {
            break;
        }
        pos = b.declared_end;
    }
    out
}

fn find_jpeg_soi(bytes: &[u8], start: usize, scan_end: usize) -> Option<usize> {
    let end = scan_end.min(bytes.len());
    if start + 3 > end {
        return None;
    }
    (start..=end - 3).find(|&i| bytes[i] == 0xFF && bytes[i + 1] == 0xD8 && bytes[i + 2] == 0xFF)
}

fn parse_thmb_span(bytes: &[u8], payload_start: usize, box_end: usize) -> Option<(usize, usize)> {
    let bounded_end = box_end.min(bytes.len());
    if payload_start >= bounded_end {
        return None;
    }
    let default_start = payload_start.saturating_add(16);
    let soi = if bytes.get(default_start..default_start + 2) == Some([0xFF, 0xD8].as_slice()) {
        default_start
    } else {
        find_jpeg_soi(bytes, payload_start, payload_start.saturating_add(48).min(bounded_end))?
    };
    let len = bounded_end.checked_sub(soi)?;
    (len > 0).then_some((soi, len))
}

fn parse_prvw_span(bytes: &[u8], payload_start: usize, uuid_box_end: usize) -> Option<(usize, usize)> {
    // Expect 16-byte UUID at payload_start..payload_start+16, followed by 8 bytes (e.g. [0, 1]),
    // then PRVW box header + 16-byte PRVW metadata (size, flags, w, h, 1, jpeg_len) before JPEG.
    let after_uuid = payload_start.checked_add(16)?;
    let search_end = after_uuid.saturating_add(36).min(bytes.len()).min(uuid_box_end);
    if after_uuid + 4 > search_end {
        return None;
    }
    let prvw_tag_pos = (after_uuid..=search_end - 4).find(|&i| &bytes[i..i + 4] == b"PRVW")?;
    let prvw_atom_end = prvw_tag_pos
        .checked_sub(4)
        .and_then(|sz_pos| bytes.get(sz_pos..sz_pos + 4))
        .and_then(|s| <[u8; 4]>::try_from(s).ok())
        .map(u32::from_be_bytes)
        .and_then(|sz| prvw_tag_pos.checked_sub(4)?.checked_add(sz as usize))
        .unwrap_or(uuid_box_end);

    let meta_start = prvw_tag_pos.checked_add(4)?;
    let header_len_guess = meta_start.saturating_add(16);
    let soi_search_end = meta_start.saturating_add(32).min(bytes.len()).min(prvw_atom_end);

    if let Some(jpg_start) = find_jpeg_soi(bytes, meta_start, soi_search_end) {
        let len_from_field = jpg_start
            .checked_sub(4)
            .and_then(|p| bytes.get(p..p + 4))
            .and_then(|s| <[u8; 4]>::try_from(s).ok())
            .map(|b| u32::from_be_bytes(b) as usize)
            .filter(|&l| l > 0);
        let len = len_from_field.or_else(|| prvw_atom_end.checked_sub(jpg_start))?;
        return (len > 0).then_some((jpg_start, len));
    }

    // Fallback when PRVW header is available in prefix read but JPEG SOI sits beyond prefix
    if meta_start + 16 <= bytes.len() {
        let len = bytes
            .get(meta_start + 12..meta_start + 16)
            .and_then(|s| <[u8; 4]>::try_from(s).ok())
            .map(|b| u32::from_be_bytes(b) as usize)
            .filter(|&l| l > 0)
            .or_else(|| prvw_atom_end.checked_sub(header_len_guess))?;
        return (len > 0).then_some((header_len_guess, len));
    }
    None
}

/// Extracts TIFF EXIF boxes (`CMT1`/`CMT2`/`CMT3`/`CMT4`) and preview/thumbnail spans (`PRVW`/`THMB`) from a CR3 buffer.
pub(crate) fn extract_cr3_parts<'a>(bytes: &'a [u8]) -> Option<Cr3Parts<'a>> {
    if !is_cr3(bytes) {
        return None;
    }
    let mut parts = Cr3Parts::default();
    for top in iter_boxes(bytes, 0, bytes.len()) {
        if &top.box_type == b"moov" {
            let moov_end = top.declared_end.min(bytes.len());
            for child in iter_boxes(bytes, top.payload_start, moov_end) {
                if &child.box_type == b"uuid" {
                    let uuid_slice = bytes.get(child.payload_start..child.payload_start + 16);
                    if uuid_slice == Some(CANON_META_UUID.as_slice()) {
                        let meta_end = child.declared_end.min(moov_end);
                        for meta_box in iter_boxes(bytes, child.payload_start + 16, meta_end) {
                            let end = meta_box.declared_end.min(meta_end);
                            let Some(slice) = bytes.get(meta_box.payload_start..end) else {
                                continue;
                            };
                            match &meta_box.box_type {
                                b"CMT1" => parts.cmt1 = Some(slice),
                                b"CMT2" => parts.cmt2 = Some(slice),
                                b"CMT3" => parts.cmt3 = Some(slice),
                                b"CMT4" => parts.cmt4 = Some(slice),
                                b"THMB" => {
                                    parts.thmb =
                                        parse_thmb_span(bytes, meta_box.payload_start, meta_box.declared_end);
                                }
                                _ => {}
                            }
                        }
                    }
                }
            }
        } else if &top.box_type == b"uuid" {
            if bytes.get(top.payload_start..top.payload_start + 16) == Some(CANON_PRVW_UUID.as_slice())
            {
                parts.prvw = parse_prvw_span(bytes, top.payload_start, top.declared_end);
            }
        }
    }
    Some(parts)
}

/// Parses Canon `.CR3` EXIF & MakerNote metadata from `CMT1`/`CMT2`/`CMT3`.
pub(crate) fn parse_cr3_metadata(bytes: &[u8]) -> Result<NikonExifSummary, String> {
    let parts = extract_cr3_parts(bytes).ok_or_else(|| "Not a valid CR3 file".to_string())?;
    if parts.cmt1.is_none() && parts.cmt2.is_none() {
        return Err("CR3 metadata missing CMT1/CMT2 EXIF boxes".to_string());
    }

    let mut summary = NikonExifSummary::default();
    let mut dates = ExifDateCandidates::default();

    if let Some(cmt1) = parts.cmt1 {
        let reader = TiffReader::parse(cmt1)?;
        let (entries, _) = reader.read_ifd(reader.ifd0_offset)?;
        let _ = apply_ifd0_entries(&reader, &entries, &mut summary, &mut dates);
    }

    if let Some(cmt2) = parts.cmt2 {
        let reader = TiffReader::parse(cmt2)?;
        let (entries, _) = reader.read_ifd(reader.ifd0_offset)?;
        let (exif_color_space, _) =
            apply_exif_ifd_entries(&reader, &entries, &mut summary, &mut dates);
        summary.color_space = exif_color_space.unwrap_or(ColorSpace::Srgb);
    }

    if summary.vendor == Vendor::Other {
        summary.vendor = Vendor::Canon;
    }
    summary.focus_result = FocusResult::NotRecorded;

    if let Some(cmt3) = parts.cmt3 {
        if let Ok(reader) = TiffReader::parse(cmt3) {
            parse_canon_makernote(&reader, reader.ifd0_offset, &mut summary);
        }
    }

    finalize_capture_dates(&mut summary, dates);
    Ok(summary)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::meta::exif::{
        parse_nikon_metadata, TAG_EXPOSURE_TIME, TAG_FOCAL_LENGTH, TAG_F_NUMBER, TAG_ISO,
        TAG_LENS_MODEL, TAG_MAKE, TAG_MODEL,
    };
    use crate::meta::nikon::FocusMode;
    use crate::meta::preview::{extract_largest_jpeg, extract_thumbnail_and_metadata_from_file};
    use crate::meta::test_util::{build_ifd, u16_bytes, RawIfdEntry};
    use crate::meta::tiff::TAG_ORIENTATION;

    fn make_box(box_type: &[u8; 4], payload: &[u8]) -> Vec<u8> {
        let total = (8 + payload.len()) as u32;
        let mut out = Vec::with_capacity(8 + payload.len());
        out.extend_from_slice(&total.to_be_bytes());
        out.extend_from_slice(box_type);
        out.extend_from_slice(payload);
        out
    }

    fn build_synthetic_cr3(
        thmb_jpeg: &[u8],
        prvw_jpeg: &[u8],
        padding_after_prvw_header: usize,
    ) -> Vec<u8> {
        // CMT1 (IFD0)
        let mut cmt1 = b"II\x2A\x00\x08\x00\x00\x00".to_vec();
        let make = b"Canon\0".to_vec();
        let model = b"Canon EOS R5\0".to_vec();
        let _ = build_ifd(
            &mut cmt1,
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
                    tag: TAG_ORIENTATION,
                    field_type: 3,
                    count: 1,
                    inline_or_data: u16_bytes(1, true),
                },
            ],
            0,
            true,
            0,
        );

        // CMT2 (ExifIFD)
        let mut cmt2 = b"II\x2A\x00\x08\x00\x00\x00".to_vec();
        let exp = [1u32.to_le_bytes(), 500u32.to_le_bytes()].concat();
        let fnum = [28u32.to_le_bytes(), 10u32.to_le_bytes()].concat();
        let fl = [100u32.to_le_bytes(), 1u32.to_le_bytes()].concat();
        let lens = b"RF100mm F2.8 L MACRO IS USM\0".to_vec();
        let _ = build_ifd(
            &mut cmt2,
            &[
                RawIfdEntry {
                    tag: TAG_EXPOSURE_TIME,
                    field_type: 5,
                    count: 1,
                    inline_or_data: exp,
                },
                RawIfdEntry {
                    tag: TAG_F_NUMBER,
                    field_type: 5,
                    count: 1,
                    inline_or_data: fnum,
                },
                RawIfdEntry {
                    tag: TAG_ISO,
                    field_type: 3,
                    count: 1,
                    inline_or_data: u16_bytes(400, true),
                },
                RawIfdEntry {
                    tag: TAG_FOCAL_LENGTH,
                    field_type: 5,
                    count: 1,
                    inline_or_data: fl,
                },
                RawIfdEntry {
                    tag: TAG_LENS_MODEL,
                    field_type: 2,
                    count: lens.len() as u32,
                    inline_or_data: lens,
                },
            ],
            0,
            true,
            0,
        );

        // CMT3 (MakerNoteCanon)
        let mut cmt3 = b"II\x2A\x00\x08\x00\x00\x00".to_vec();
        let mut cam_settings = Vec::new();
        for idx in 0..10u16 {
            let val = match idx {
                0 => 20u16,
                7 => 1u16, // AI Servo => AfC
                _ => 0u16,
            };
            cam_settings.extend_from_slice(&val.to_le_bytes());
        }
        let mut shot_info = Vec::new();
        for idx in 0..22u16 {
            let val = match idx {
                19 => 40u16, // 0.40 m
                20 => 36u16, // 0.36 m => avg 0.38 m
                _ => 0u16,
            };
            shot_info.extend_from_slice(&val.to_le_bytes());
        }
        let mut proc_info = Vec::new();
        for idx in 0..12u16 {
            let val = match idx {
                10 => 0x88u16, // Fine Detail
                _ => 0u16,
            };
            proc_info.extend_from_slice(&val.to_le_bytes());
        }
        let _ = build_ifd(
            &mut cmt3,
            &[
                RawIfdEntry {
                    tag: 0x0001,
                    field_type: 3,
                    count: 10,
                    inline_or_data: cam_settings,
                },
                RawIfdEntry {
                    tag: 0x0004,
                    field_type: 3,
                    count: 22,
                    inline_or_data: shot_info,
                },
                RawIfdEntry {
                    tag: 0x00A0,
                    field_type: 3,
                    count: 12,
                    inline_or_data: proc_info,
                },
            ],
            0,
            true,
            0,
        );

        // THMB child box: 16-byte header + JPEG
        let mut thmb_payload = vec![0u8; 16];
        thmb_payload.extend_from_slice(thmb_jpeg);
        let thmb_box = make_box(b"THMB", &thmb_payload);

        let mut meta_uuid_payload = Vec::new();
        meta_uuid_payload.extend_from_slice(&CANON_META_UUID);
        meta_uuid_payload.extend_from_slice(&make_box(b"CMT1", &cmt1));
        meta_uuid_payload.extend_from_slice(&make_box(b"CMT2", &cmt2));
        meta_uuid_payload.extend_from_slice(&make_box(b"CMT3", &cmt3));
        meta_uuid_payload.extend_from_slice(&thmb_box);
        let meta_uuid_box = make_box(b"uuid", &meta_uuid_payload);
        let moov_box = make_box(b"moov", &meta_uuid_box);

        // ftyp box
        let ftyp_box = make_box(b"ftyp", b"crx \x00\x00\x00\x01crx isom");

        let mut cr3 = Vec::new();
        cr3.extend_from_slice(&ftyp_box);
        cr3.extend_from_slice(&moov_box);

        if padding_after_prvw_header > 0 {
            // Place free box so PRVW starts past 384 KB? No, keep PRVW header inside 384 KB and push PRVW atom payload past 384 KB?
            // Wait: if a `free` box is < 384 KB and PRVW JPEG itself is after 384 KB, or padding sits inside `free`?
            // Put `free` of size 370 KB so PRVW header starts inside 384 KB while PRVW JPEG sits past 384 KB!
            let free_payload = vec![0u8; padding_after_prvw_header];
            cr3.extend_from_slice(&make_box(b"free", &free_payload));
        }

        // Top-level PRVW UUID box
        let mut prvw_inner = Vec::new();
        prvw_inner.extend_from_slice(&0u32.to_be_bytes());
        prvw_inner.extend_from_slice(&1u16.to_be_bytes());
        prvw_inner.extend_from_slice(&1620u16.to_be_bytes());
        prvw_inner.extend_from_slice(&1080u16.to_be_bytes());
        prvw_inner.extend_from_slice(&1u16.to_be_bytes());
        prvw_inner.extend_from_slice(&(prvw_jpeg.len() as u32).to_be_bytes());
        prvw_inner.extend_from_slice(prvw_jpeg);
        let prvw_atom = make_box(b"PRVW", &prvw_inner);

        let mut prvw_uuid_payload = Vec::new();
        prvw_uuid_payload.extend_from_slice(&CANON_PRVW_UUID);
        prvw_uuid_payload.extend_from_slice(&0u32.to_be_bytes());
        prvw_uuid_payload.extend_from_slice(&1u32.to_be_bytes());
        prvw_uuid_payload.extend_from_slice(&prvw_atom);
        cr3.extend_from_slice(&make_box(b"uuid", &prvw_uuid_payload));

        cr3
    }

    #[test]
    fn test_cr3_metadata_and_previews_including_past_384kb() {
        let mut thmb_jpeg = vec![0xFF, 0xD8, 0xFF, 0xE0];
        thmb_jpeg.resize(8 * 1024, 0x33);
        let mut prvw_jpeg = vec![0xFF, 0xD8, 0xFF, 0xE1];
        prvw_jpeg.resize(64 * 1024, 0x44);

        let cr3 = build_synthetic_cr3(&thmb_jpeg, &prvw_jpeg, 0);
        assert!(is_cr3(&cr3));
        let meta = parse_nikon_metadata(&cr3).expect("parse synthetic CR3");
        assert_eq!(meta.vendor, Vendor::Canon);
        assert_eq!(meta.camera_model.as_deref(), Some("Canon EOS R5"));
        assert_eq!(
            meta.lens_model.as_deref(),
            Some("RF100mm F2.8 L MACRO IS USM")
        );
        assert_eq!(meta.focus_mode, FocusMode::AfC);
        assert!((meta.focus_distance_m.unwrap() - 0.38).abs() < 1e-4);
        assert_eq!(meta.picture_style.as_deref(), Some("Fine Detail"));
        assert_eq!(extract_largest_jpeg(&cr3), Some(prvw_jpeg.as_slice()));

        // Place free padding before PRVW so PRVW lies past 384 KB; thumbnail still fast-loads THMB.
        let cr3_large = build_synthetic_cr3(&thmb_jpeg, &prvw_jpeg, 375 * 1024);
        let unique = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .map(|d| d.as_nanos())
            .unwrap_or(0);
        let tmp_path = std::env::temp_dir().join(format!("rawpicker_cr3_test_{unique}.cr3"));
        std::fs::write(&tmp_path, &cr3_large).expect("write temp cr3");
        let twm = extract_thumbnail_and_metadata_from_file(&tmp_path)
            .expect("cr3 thumb + meta past 384KB");
        let _ = std::fs::remove_file(&tmp_path);

        assert_eq!(twm.jpeg_bytes, thmb_jpeg);
        assert_eq!(extract_largest_jpeg(&cr3_large), Some(prvw_jpeg.as_slice()));
        let exif = twm.exif.expect("cr3 exif");
        assert_eq!(exif.vendor, Vendor::Canon);
        assert_eq!(exif.picture_style.as_deref(), Some("Fine Detail"));
    }
}
