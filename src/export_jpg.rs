//! JPEG export pipeline: optional long-edge resize, optional screen sharpen,
//! baseline JPEG encoding (`jpeg-encoder`), EXIF APP1 rebuild/injection,
//! ICC v2 APP2 injection, and atomic file writing.

use std::fs::{self, File};
use std::io::Write;
use std::path::{Path, PathBuf};
use std::sync::OnceLock;

use crate::color::ColorSpace;
use crate::meta::cr3::{extract_cr3_parts, is_cr3};
use crate::meta::tiff::{Endian, IfdEntry, TiffReader, TAG_EXIF_IFD, TAG_ORIENTATION};

/// Long-edge resize target for exported JPEG files.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum ResizeLongEdge {
    #[default]
    Original,
    Px3840,
    Px2560,
    Px2048,
    Px1920,
    Custom(u32),
}

impl ResizeLongEdge {
    /// Target long edge in pixels, or `None` for the original size.
    pub fn pixels(self) -> Option<u32> {
        match self {
            ResizeLongEdge::Original => None,
            ResizeLongEdge::Px3840 => Some(3840),
            ResizeLongEdge::Px2560 => Some(2560),
            ResizeLongEdge::Px2048 => Some(2048),
            ResizeLongEdge::Px1920 => Some(1920),
            ResizeLongEdge::Custom(n) => Some(n),
        }
    }

    /// Human-readable label for UI display.
    pub fn label(self) -> String {
        match self.pixels() {
            None => "Original".to_string(),
            Some(n) => format!("{n} px"),
        }
    }
}

/// Options for [`encode_rgba_to_jpeg`].
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ExportJpgOptions {
    pub quality: u8,
    pub long_edge: ResizeLongEdge,
    pub color_space: ColorSpace,
    pub include_exif: bool,
    pub apply_tone: bool,
    pub sharpen_for_screen: bool,
}

impl Default for ExportJpgOptions {
    fn default() -> Self {
        Self {
            quality: 95,
            long_edge: ResizeLongEdge::Original,
            color_space: ColorSpace::Srgb,
            include_exif: true,
            apply_tone: true,
            sharpen_for_screen: false,
        }
    }
}

const EXIF_HEADER: &[u8; 6] = b"Exif\0\0";
const ICC_APP2_HEADER: &[u8; 12] = b"ICC_PROFILE\0";
const MAX_ICC_CHUNK_SIZE: usize = 65_519;
const MAX_EXIF_ENTRY_BYTES: usize = 4096;
const MAX_EXIF_APP1_PAYLOAD: usize = u16::MAX as usize - 2;

const TAG_GPS_IFD: u16 = 0x8825;
const TAG_EXIF_VERSION: u16 = 0x9000;
const TAG_COLOR_SPACE: u16 = 0xA001;
const TAG_PIXEL_X_DIM: u16 = 0xA002;
const TAG_PIXEL_Y_DIM: u16 = 0xA003;
const TAG_INTEROP_IFD: u16 = 0xA005;
const TAG_INTEROP_INDEX: u16 = 0x0001;
const TAG_INTEROP_VERSION: u16 = 0x0002;

/// Return the payload of the first EXIF APP1 segment of a JPEG stream.
///
/// The payload excludes the 2-byte marker and the 2-byte length. Parsing
/// stops at SOS or EOI. Malformed or truncated input yields `None`.
pub fn extract_exif_app1_from_jpeg(jpeg_bytes: &[u8]) -> Option<Vec<u8>> {
    if jpeg_bytes.len() < 4 || jpeg_bytes[0] != 0xFF || jpeg_bytes[1] != 0xD8 {
        return None;
    }
    let mut pos = 2usize;
    loop {
        // Find the next marker prefix, skipping any 0xFF fill bytes.
        if *jpeg_bytes.get(pos)? != 0xFF {
            return None;
        }
        while *jpeg_bytes.get(pos)? == 0xFF {
            pos += 1;
        }
        let marker = *jpeg_bytes.get(pos)?;
        pos += 1;
        match marker {
            0xDA | 0xD9 => return None,
            // Standalone markers without a length field (TEM, RSTn, SOI).
            0x00 | 0x01 | 0xD0..=0xD8 => continue,
            _ => {}
        }
        let len_hi = *jpeg_bytes.get(pos)?;
        let len_lo = *jpeg_bytes.get(pos + 1)?;
        let seg_len = ((len_hi as usize) << 8) | len_lo as usize;
        if seg_len < 2 {
            return None;
        }
        let payload_start = pos + 2;
        let payload_end = pos.checked_add(seg_len)?;
        let payload = jpeg_bytes.get(payload_start..payload_end)?;
        if marker == 0xE1 && payload.starts_with(EXIF_HEADER) {
            return Some(payload.to_vec());
        }
        pos = payload_end;
    }
}

/// Insert an APP1 segment with `app1_payload` directly after the SOI marker.
pub fn inject_exif_app1_into_jpeg(
    jpeg_bytes: &[u8],
    app1_payload: &[u8],
) -> Result<Vec<u8>, String> {
    if jpeg_bytes.len() < 2 || jpeg_bytes[0] != 0xFF || jpeg_bytes[1] != 0xD8 {
        return Err("JPEG: missing SOI marker".to_string());
    }
    if app1_payload.len() + 2 > u16::MAX as usize {
        return Err(format!(
            "EXIF APP1 payload too large: {} bytes (max {})",
            app1_payload.len(),
            u16::MAX as usize - 2
        ));
    }
    let seg_len = (app1_payload.len() + 2) as u16;
    let mut out = Vec::with_capacity(jpeg_bytes.len() + app1_payload.len() + 4);
    out.extend_from_slice(&jpeg_bytes[..2]);
    out.extend_from_slice(&[0xFF, 0xE1, (seg_len >> 8) as u8, (seg_len & 0xFF) as u8]);
    out.extend_from_slice(app1_payload);
    out.extend_from_slice(&jpeg_bytes[2..]);
    Ok(out)
}

/// Reset the IFD0 `Orientation` tag (`0x0112`, SHORT, count 1) inside an EXIF APP1
/// payload (starting with `Exif\0\0`) to `1` (normal / upright) in place.
///
/// Returns `true` if the tag was located and updated, or `false` if the payload is
/// malformed, truncated, or lacks a standard `Orientation` entry. Never panics.
pub fn normalize_exif_app1_orientation(app1_payload: &mut [u8]) -> bool {
    if app1_payload.len() < 14 || !app1_payload.starts_with(EXIF_HEADER) {
        return false;
    }
    let tiff = &mut app1_payload[EXIF_HEADER.len()..];
    let le = match &tiff[0..2] {
        b"II" => true,
        b"MM" => false,
        _ => return false,
    };

    let read_u16 = |buf: &[u8], off: usize| -> Option<u16> {
        let end = off.checked_add(2)?;
        let b = buf.get(off..end)?;
        Some(if le {
            u16::from_le_bytes([b[0], b[1]])
        } else {
            u16::from_be_bytes([b[0], b[1]])
        })
    };
    let read_u32 = |buf: &[u8], off: usize| -> Option<u32> {
        let end = off.checked_add(4)?;
        let b = buf.get(off..end)?;
        Some(if le {
            u32::from_le_bytes([b[0], b[1], b[2], b[3]])
        } else {
            u32::from_be_bytes([b[0], b[1], b[2], b[3]])
        })
    };

    if read_u16(tiff, 2) != Some(42) {
        return false;
    }
    let Some(ifd0_off) = read_u32(tiff, 4).map(|v| v as usize) else {
        return false;
    };
    let Some(entry_count) = read_u16(tiff, ifd0_off).map(|v| v as usize) else {
        return false;
    };
    let Some(entries_start) = ifd0_off.checked_add(2) else {
        return false;
    };

    for i in 0..entry_count {
        let Some(entry_off) = i.checked_mul(12).and_then(|o| entries_start.checked_add(o)) else {
            return false;
        };
        let Some(entry_end) = entry_off.checked_add(12) else {
            return false;
        };
        if entry_end > tiff.len() {
            return false;
        }
        let Some(tag) = read_u16(tiff, entry_off) else {
            return false;
        };
        if tag == 0x0112 {
            let field_type = read_u16(tiff, entry_off + 2);
            let count = read_u32(tiff, entry_off + 4);
            if field_type == Some(3) && count == Some(1) {
                let one = if le {
                    1u16.to_le_bytes()
                } else {
                    1u16.to_be_bytes()
                };
                tiff[entry_off + 8] = one[0];
                tiff[entry_off + 9] = one[1];
                return true;
            }
            return false;
        }
    }
    false
}

#[derive(Debug, Clone)]
struct OwnedIfdEntry {
    tag: u16,
    field_type: u16,
    count: u32,
    data: Vec<u8>,
}

fn is_allowed_ifd0_tag(tag: u16) -> bool {
    matches!(
        tag,
        0x010E // ImageDescription
            | 0x010F // Make
            | 0x0110 // Model
            | 0x0112 // Orientation
            | 0x011A // XResolution
            | 0x011B // YResolution
            | 0x0128 // ResolutionUnit
            | 0x0131 // Software
            | 0x0132 // DateTime
            | 0x013B // Artist
            | 0x013E // WhitePoint
            | 0x013F // PrimaryChromaticities
            | 0x0211 // YCbCrCoefficients
            | 0x0213 // YCbCrPositioning
            | 0x0214 // ReferenceBlackWhite
            | 0x8298 // Copyright
    )
}

fn is_allowed_exif_tag(tag: u16) -> bool {
    !matches!(
        tag,
        0x927C // MakerNote
            | 0xA001 // ColorSpace (overwritten)
            | 0xA002 // PixelXDimension (overwritten)
            | 0xA003 // PixelYDimension (overwritten)
            | 0xA005 // InteroperabilityIFD (rebuilt)
            | 0xA302 // CFAPattern
    )
}

fn is_allowed_gps_tag(tag: u16) -> bool {
    tag <= 0x001F
}

fn extract_entry_le(reader: &TiffReader<'_>, entry: &IfdEntry<'_>) -> Option<OwnedIfdEntry> {
    if entry.count == 0 {
        return None;
    }
    let elem_size = match entry.field_type {
        1 | 2 | 6 | 7 => 1usize,
        3 | 8 => 2usize,
        4 | 9 | 11 => 4usize,
        5 | 10 | 12 => 8usize,
        _ => return None,
    };
    let total = (entry.count as usize).checked_mul(elem_size)?;
    if total == 0 || total > MAX_EXIF_ENTRY_BYTES {
        return None;
    }
    let raw = reader.entry_bytes(entry)?;
    if raw.len() != total {
        return None;
    }

    let data = if reader.endian == Endian::Little || matches!(entry.field_type, 1 | 2 | 6 | 7) {
        raw.to_vec()
    } else {
        let mut out = Vec::with_capacity(total);
        match entry.field_type {
            3 | 8 => {
                for chunk in raw.chunks_exact(2) {
                    out.push(chunk[1]);
                    out.push(chunk[0]);
                }
            }
            // RATIONAL (5) and SRATIONAL (10) are pairs of 32-bit integers, so
            // reversing each 4-byte chunk converts numerator and denominator independently.
            4 | 9 | 11 | 5 | 10 => {
                for chunk in raw.chunks_exact(4) {
                    out.push(chunk[3]);
                    out.push(chunk[2]);
                    out.push(chunk[1]);
                    out.push(chunk[0]);
                }
            }
            12 => {
                for chunk in raw.chunks_exact(8) {
                    for &b in chunk.iter().rev() {
                        out.push(b);
                    }
                }
            }
            _ => return None,
        }
        out
    };

    Some(OwnedIfdEntry {
        tag: entry.tag,
        field_type: entry.field_type,
        count: entry.count,
        data,
    })
}

fn collect_filtered_entries(
    reader: &TiffReader<'_>,
    entries: &[IfdEntry<'_>],
    allow: fn(u16) -> bool,
) -> Vec<OwnedIfdEntry> {
    let mut out = Vec::new();
    for entry in entries {
        if allow(entry.tag) {
            if let Some(owned) = extract_entry_le(reader, entry) {
                out.push(owned);
            }
        }
    }
    out
}

fn upsert_entry(entries: &mut Vec<OwnedIfdEntry>, entry: OwnedIfdEntry) {
    entries.retain(|e| e.tag != entry.tag);
    entries.push(entry);
}

fn finalize_ifd_entries(entries: &mut Vec<OwnedIfdEntry>) {
    entries.sort_by_key(|e| e.tag);
    entries.dedup_by_key(|e| e.tag);
}

fn ifd_byte_len(entries: &[OwnedIfdEntry]) -> Option<usize> {
    if entries.len() > u16::MAX as usize {
        return None;
    }
    let dir_len = entries.len().checked_mul(12)?.checked_add(6)?; // 2 count + 12*n + 4 next_ifd
    let mut data_len = 0usize;
    for e in entries {
        if e.data.len() > 4 {
            let padded = e.data.len().checked_add(e.data.len() & 1)?;
            data_len = data_len.checked_add(padded)?;
        }
    }
    dir_len.checked_add(data_len)
}

fn write_ifd(buf: &mut Vec<u8>, tiff_base: usize, entries: &[OwnedIfdEntry]) {
    let count = entries.len() as u16;
    buf.extend_from_slice(&count.to_le_bytes());

    let mut data_cursor = (buf.len() - tiff_base) + entries.len() * 12 + 4;
    let mut extra_data = Vec::new();

    for e in entries {
        buf.extend_from_slice(&e.tag.to_le_bytes());
        buf.extend_from_slice(&e.field_type.to_le_bytes());
        buf.extend_from_slice(&e.count.to_le_bytes());
        if e.data.len() <= 4 {
            let mut inline = [0u8; 4];
            inline[..e.data.len()].copy_from_slice(&e.data);
            buf.extend_from_slice(&inline);
        } else {
            buf.extend_from_slice(&(data_cursor as u32).to_le_bytes());
            extra_data.extend_from_slice(&e.data);
            if e.data.len() & 1 == 1 {
                extra_data.push(0);
            }
            data_cursor += e.data.len() + (e.data.len() & 1);
        }
    }

    buf.extend_from_slice(&0u32.to_le_bytes()); // next_ifd = 0
    buf.extend_from_slice(&extra_data);
}

/// Rebuild a clean, standard little-endian EXIF APP1 payload (`Exif\0\0` + TIFF)
/// directly from a RAW file buffer (TIFF-based NEF/ARW/CR2/ORF or ISOBMFF CR3).
///
/// Strips RAW internal layout/offset/thumbnail/MakerNote/XMP/DNG tags, normalizes
/// `Orientation` to `1`, writes output `PixelXDimension`/`PixelYDimension`, sets
/// `ColorSpace` and DCF `InteroperabilityIFD` (`R98` for sRGB, `R03` for Adobe RGB,
/// omitted for Display P3), and preserves GPS IFD entries when present.
///
/// Returns `None` if neither IFD0 nor ExifIFD yields any valid entries or if the
/// rebuilt payload would exceed the JPEG APP1 64 KiB limit.
pub fn build_exif_app1_from_raw(
    raw_bytes: &[u8],
    out_width: u32,
    out_height: u32,
    color_space: ColorSpace,
) -> Option<Vec<u8>> {
    let mut ifd0_entries = Vec::new();
    let mut exif_entries = Vec::new();
    let mut gps_entries = Vec::new();

    if is_cr3(raw_bytes) {
        let parts = extract_cr3_parts(raw_bytes)?;
        if let Some(cmt1) = parts.cmt1 {
            if let Ok(reader) = TiffReader::parse(cmt1) {
                if let Ok((entries, _)) = reader.read_ifd(reader.ifd0_offset) {
                    ifd0_entries = collect_filtered_entries(&reader, &entries, is_allowed_ifd0_tag);
                }
            }
        }
        if let Some(cmt2) = parts.cmt2 {
            if let Ok(reader) = TiffReader::parse(cmt2) {
                if let Ok((entries, _)) = reader.read_ifd(reader.ifd0_offset) {
                    exif_entries = collect_filtered_entries(&reader, &entries, is_allowed_exif_tag);
                }
            }
        }
        if let Some(cmt4) = parts.cmt4 {
            if let Ok(reader) = TiffReader::parse(cmt4) {
                if let Ok((entries, _)) = reader.read_ifd(reader.ifd0_offset) {
                    gps_entries = collect_filtered_entries(&reader, &entries, is_allowed_gps_tag);
                }
            }
        }
    } else {
        let reader = TiffReader::parse(raw_bytes).ok()?;
        let (raw_ifd0, _) = reader.read_ifd(reader.ifd0_offset).ok()?;
        let mut exif_ifd_off: Option<u32> = None;
        let mut gps_ifd_off: Option<u32> = None;
        for entry in &raw_ifd0 {
            if entry.tag == TAG_EXIF_IFD {
                exif_ifd_off = reader.entry_u32(entry);
            } else if entry.tag == TAG_GPS_IFD {
                gps_ifd_off = reader.entry_u32(entry);
            }
        }
        ifd0_entries = collect_filtered_entries(&reader, &raw_ifd0, is_allowed_ifd0_tag);
        if let Some(off) = exif_ifd_off {
            if let Ok((raw_exif, _)) = reader.read_ifd(off) {
                exif_entries = collect_filtered_entries(&reader, &raw_exif, is_allowed_exif_tag);
            }
        }
        if let Some(off) = gps_ifd_off {
            if let Ok((raw_gps, _)) = reader.read_ifd(off) {
                gps_entries = collect_filtered_entries(&reader, &raw_gps, is_allowed_gps_tag);
            }
        }
    }

    if ifd0_entries.is_empty() && exif_entries.is_empty() {
        return None;
    }

    // Explicit output overrides for IFD0 and ExifIFD.
    upsert_entry(
        &mut ifd0_entries,
        OwnedIfdEntry {
            tag: TAG_ORIENTATION,
            field_type: 3,
            count: 1,
            data: 1u16.to_le_bytes().to_vec(),
        },
    );

    if !exif_entries.iter().any(|e| e.tag == TAG_EXIF_VERSION) {
        exif_entries.push(OwnedIfdEntry {
            tag: TAG_EXIF_VERSION,
            field_type: 7,
            count: 4,
            data: b"0232".to_vec(),
        });
    }

    let exif_color_space_val: u16 = match color_space {
        ColorSpace::Srgb => 1,
        ColorSpace::AdobeRgb | ColorSpace::DisplayP3 => 65_535,
    };
    upsert_entry(
        &mut exif_entries,
        OwnedIfdEntry {
            tag: TAG_COLOR_SPACE,
            field_type: 3,
            count: 1,
            data: exif_color_space_val.to_le_bytes().to_vec(),
        },
    );
    upsert_entry(
        &mut exif_entries,
        OwnedIfdEntry {
            tag: TAG_PIXEL_X_DIM,
            field_type: 4,
            count: 1,
            data: out_width.to_le_bytes().to_vec(),
        },
    );
    upsert_entry(
        &mut exif_entries,
        OwnedIfdEntry {
            tag: TAG_PIXEL_Y_DIM,
            field_type: 4,
            count: 1,
            data: out_height.to_le_bytes().to_vec(),
        },
    );

    let mut interop_entries = match color_space {
        ColorSpace::Srgb => vec![
            OwnedIfdEntry {
                tag: TAG_INTEROP_INDEX,
                field_type: 2,
                count: 4,
                data: b"R98\0".to_vec(),
            },
            OwnedIfdEntry {
                tag: TAG_INTEROP_VERSION,
                field_type: 7,
                count: 4,
                data: b"0100".to_vec(),
            },
        ],
        ColorSpace::AdobeRgb => vec![
            OwnedIfdEntry {
                tag: TAG_INTEROP_INDEX,
                field_type: 2,
                count: 4,
                data: b"R03\0".to_vec(),
            },
            OwnedIfdEntry {
                tag: TAG_INTEROP_VERSION,
                field_type: 7,
                count: 4,
                data: b"0100".to_vec(),
            },
        ],
        ColorSpace::DisplayP3 => Vec::new(),
    };

    // Reserve inline 4-byte LONG pointer slots before calculating IFD offsets.
    upsert_entry(
        &mut ifd0_entries,
        OwnedIfdEntry {
            tag: TAG_EXIF_IFD,
            field_type: 4,
            count: 1,
            data: 0u32.to_le_bytes().to_vec(),
        },
    );
    if !gps_entries.is_empty() {
        upsert_entry(
            &mut ifd0_entries,
            OwnedIfdEntry {
                tag: TAG_GPS_IFD,
                field_type: 4,
                count: 1,
                data: 0u32.to_le_bytes().to_vec(),
            },
        );
    }
    if !interop_entries.is_empty() {
        upsert_entry(
            &mut exif_entries,
            OwnedIfdEntry {
                tag: TAG_INTEROP_IFD,
                field_type: 4,
                count: 1,
                data: 0u32.to_le_bytes().to_vec(),
            },
        );
    }

    finalize_ifd_entries(&mut ifd0_entries);
    finalize_ifd_entries(&mut exif_entries);
    finalize_ifd_entries(&mut interop_entries);
    finalize_ifd_entries(&mut gps_entries);

    let ifd0_off = 8usize;
    let exif_off = ifd0_off.checked_add(ifd_byte_len(&ifd0_entries)?)?;
    let after_exif = exif_off.checked_add(ifd_byte_len(&exif_entries)?)?;
    let interop_off = if !interop_entries.is_empty() {
        Some(after_exif)
    } else {
        None
    };
    let after_interop = if !interop_entries.is_empty() {
        after_exif.checked_add(ifd_byte_len(&interop_entries)?)?
    } else {
        after_exif
    };
    let gps_off = if !gps_entries.is_empty() {
        Some(after_interop)
    } else {
        None
    };
    let total_tiff_len = if !gps_entries.is_empty() {
        after_interop.checked_add(ifd_byte_len(&gps_entries)?)?
    } else {
        after_interop
    };

    let total_payload_len = EXIF_HEADER.len().checked_add(total_tiff_len)?;
    if total_payload_len > MAX_EXIF_APP1_PAYLOAD {
        return None;
    }

    if let Some(e) = ifd0_entries.iter_mut().find(|e| e.tag == TAG_EXIF_IFD) {
        e.data = (exif_off as u32).to_le_bytes().to_vec();
    }
    if let Some(off) = gps_off {
        if let Some(e) = ifd0_entries.iter_mut().find(|e| e.tag == TAG_GPS_IFD) {
            e.data = (off as u32).to_le_bytes().to_vec();
        }
    }
    if let Some(off) = interop_off {
        if let Some(e) = exif_entries.iter_mut().find(|e| e.tag == TAG_INTEROP_IFD) {
            e.data = (off as u32).to_le_bytes().to_vec();
        }
    }

    let mut out = Vec::with_capacity(total_payload_len);
    out.extend_from_slice(EXIF_HEADER);
    let tiff_base = out.len();
    out.extend_from_slice(b"II\x2A\x00\x08\x00\x00\x00");
    write_ifd(&mut out, tiff_base, &ifd0_entries);
    write_ifd(&mut out, tiff_base, &exif_entries);
    if !interop_entries.is_empty() {
        write_ifd(&mut out, tiff_base, &interop_entries);
    }
    if !gps_entries.is_empty() {
        write_ifd(&mut out, tiff_base, &gps_entries);
    }
    debug_assert_eq!(out.len(), total_payload_len);
    Some(out)
}

#[inline]
fn f64_to_s15fixed16(v: f64) -> i32 {
    (v * 65_536.0).round() as i32
}

fn build_icc_xyz_tag(xyz: [f64; 3]) -> Vec<u8> {
    let mut buf = Vec::with_capacity(20);
    buf.extend_from_slice(b"XYZ ");
    buf.extend_from_slice(&0u32.to_be_bytes());
    for v in xyz {
        buf.extend_from_slice(&f64_to_s15fixed16(v).to_be_bytes());
    }
    buf
}

fn build_icc_sf32_tag(values: &[f64; 9]) -> Vec<u8> {
    let mut buf = Vec::with_capacity(44);
    buf.extend_from_slice(b"sf32");
    buf.extend_from_slice(&0u32.to_be_bytes());
    for &v in values {
        buf.extend_from_slice(&f64_to_s15fixed16(v).to_be_bytes());
    }
    buf
}

fn build_icc_desc_tag(description: &str) -> Vec<u8> {
    let ascii = description.as_bytes();
    let ascii_count = (ascii.len() + 1) as u32;
    let mut buf = Vec::with_capacity(91 + ascii.len());
    buf.extend_from_slice(b"desc");
    buf.extend_from_slice(&0u32.to_be_bytes());
    buf.extend_from_slice(&ascii_count.to_be_bytes());
    buf.extend_from_slice(ascii);
    buf.push(0);
    buf.extend_from_slice(&0u32.to_be_bytes()); // unicode language code
    buf.extend_from_slice(&0u32.to_be_bytes()); // unicode count
    buf.extend_from_slice(&0u16.to_be_bytes()); // scriptcode code
    buf.push(0); // scriptcode count
    buf.extend_from_slice(&[0u8; 67]); // scriptcode buffer
    buf
}

fn build_icc_text_tag(text: &str) -> Vec<u8> {
    let bytes = text.as_bytes();
    let mut buf = Vec::with_capacity(9 + bytes.len());
    buf.extend_from_slice(b"text");
    buf.extend_from_slice(&0u32.to_be_bytes());
    buf.extend_from_slice(bytes);
    buf.push(0);
    buf
}

fn build_icc_srgb_curv_tag() -> Vec<u8> {
    const N: usize = 1024;
    let mut buf = Vec::with_capacity(12 + N * 2);
    buf.extend_from_slice(b"curv");
    buf.extend_from_slice(&0u32.to_be_bytes());
    buf.extend_from_slice(&(N as u32).to_be_bytes());
    for i in 0..N {
        let x = i as f64 / (N - 1) as f64;
        let y = if x <= 0.04045 {
            x / 12.92
        } else {
            ((x + 0.055) / 1.055).powf(2.4)
        };
        let u = (y.clamp(0.0, 1.0) * 65_535.0).round() as u16;
        buf.extend_from_slice(&u.to_be_bytes());
    }
    buf
}

fn build_icc_gamma_curv_tag(gamma_u8fixed8: u16) -> Vec<u8> {
    let mut buf = Vec::with_capacity(14);
    buf.extend_from_slice(b"curv");
    buf.extend_from_slice(&0u32.to_be_bytes());
    buf.extend_from_slice(&1u32.to_be_bytes());
    buf.extend_from_slice(&gamma_u8fixed8.to_be_bytes());
    buf
}

fn build_icc_v2_rgb_profile(
    description: &str,
    r_xyz: [f64; 3],
    g_xyz: [f64; 3],
    b_xyz: [f64; 3],
    trc_tag: Vec<u8>,
) -> Vec<u8> {
    const D65_WTPT: [f64; 3] = [0.950455, 1.000000, 1.089058];
    const BRADFORD_D65_TO_D50: [f64; 9] = [
        1.0478112, 0.0228866, -0.0501270,
        0.0295424, 0.9904844, -0.0170491,
        -0.0092345, 0.0150436, 0.7521316,
    ];

    let desc_data = build_icc_desc_tag(description);
    let cprt_data = build_icc_text_tag("Public Domain (rawpicker)");
    let wtpt_data = build_icc_xyz_tag(D65_WTPT);
    let chad_data = build_icc_sf32_tag(&BRADFORD_D65_TO_D50);
    let r_xyz_data = build_icc_xyz_tag(r_xyz);
    let g_xyz_data = build_icc_xyz_tag(g_xyz);
    let b_xyz_data = build_icc_xyz_tag(b_xyz);

    // 128-byte header + 4-byte tag count + 10 * 12-byte tag table = 252 bytes (4-byte aligned).
    const TAG_COUNT: usize = 10;
    const DATA_START: usize = 128 + 4 + TAG_COUNT * 12;

    let mut data_block = Vec::new();
    let mut append_tag = |bytes: &[u8]| -> (u32, u32) {
        let offset = (DATA_START + data_block.len()) as u32;
        let size = bytes.len() as u32;
        data_block.extend_from_slice(bytes);
        while data_block.len() % 4 != 0 {
            data_block.push(0);
        }
        (offset, size)
    };

    let (trc_off, trc_len) = append_tag(&trc_tag);
    let (bxyz_off, bxyz_len) = append_tag(&b_xyz_data);
    let (chad_off, chad_len) = append_tag(&chad_data);
    let (cprt_off, cprt_len) = append_tag(&cprt_data);
    let (desc_off, desc_len) = append_tag(&desc_data);
    let (gxyz_off, gxyz_len) = append_tag(&g_xyz_data);
    let (rxyz_off, rxyz_len) = append_tag(&r_xyz_data);
    let (wtpt_off, wtpt_len) = append_tag(&wtpt_data);

    // Tag table sorted strictly ascending by 4-byte signature.
    let tags: [([u8; 4], u32, u32); TAG_COUNT] = [
        (*b"bTRC", trc_off, trc_len),
        (*b"bXYZ", bxyz_off, bxyz_len),
        (*b"chad", chad_off, chad_len),
        (*b"cprt", cprt_off, cprt_len),
        (*b"desc", desc_off, desc_len),
        (*b"gTRC", trc_off, trc_len),
        (*b"gXYZ", gxyz_off, gxyz_len),
        (*b"rTRC", trc_off, trc_len),
        (*b"rXYZ", rxyz_off, rxyz_len),
        (*b"wtpt", wtpt_off, wtpt_len),
    ];

    let total_size = (DATA_START + data_block.len()) as u32;
    let mut profile = Vec::with_capacity(total_size as usize);

    // 128-byte ICC v2.1.0 header
    let mut header = [0u8; 128];
    header[0..4].copy_from_slice(&total_size.to_be_bytes());
    header[8..12].copy_from_slice(&0x0210_0000u32.to_be_bytes()); // ICC v2.1.0
    header[12..16].copy_from_slice(b"mntr"); // Display device class
    header[16..20].copy_from_slice(b"RGB "); // Data color space
    header[20..24].copy_from_slice(b"XYZ "); // PCS
    // Creation date/time: 2025-01-01 00:00:00 UTC
    header[24..26].copy_from_slice(&2025u16.to_be_bytes());
    header[26..28].copy_from_slice(&1u16.to_be_bytes());
    header[28..30].copy_from_slice(&1u16.to_be_bytes());
    header[36..40].copy_from_slice(b"acsp"); // Profile signature
    // PCS illuminant: D50 (0.9642, 1.0, 0.8249)
    header[68..72].copy_from_slice(&0x0000_F6D6u32.to_be_bytes());
    header[72..76].copy_from_slice(&0x0001_0000u32.to_be_bytes());
    header[76..80].copy_from_slice(&0x0000_D32Du32.to_be_bytes());
    header[80..84].copy_from_slice(b"rwpk"); // Profile creator

    profile.extend_from_slice(&header);
    profile.extend_from_slice(&(TAG_COUNT as u32).to_be_bytes());
    for (sig, off, len) in tags {
        profile.extend_from_slice(&sig);
        profile.extend_from_slice(&off.to_be_bytes());
        profile.extend_from_slice(&len.to_be_bytes());
    }
    profile.extend_from_slice(&data_block);
    debug_assert_eq!(profile.len(), total_size as usize);
    profile
}

/// Return a cached standard ICC v2.1.0 RGB matrix-shaper profile for `color_space`.
pub fn icc_profile_for_color_space(color_space: ColorSpace) -> &'static [u8] {
    static SRGB_ICC: OnceLock<Vec<u8>> = OnceLock::new();
    static ADOBE_RGB_ICC: OnceLock<Vec<u8>> = OnceLock::new();
    static DISPLAY_P3_ICC: OnceLock<Vec<u8>> = OnceLock::new();

    match color_space {
        ColorSpace::Srgb => SRGB_ICC.get_or_init(|| {
            build_icc_v2_rgb_profile(
                "sRGB IEC61966-2.1",
                [0.43606567, 0.22248840, 0.01391602],
                [0.38514709, 0.71687317, 0.09707642],
                [0.14306641, 0.06060791, 0.71409607],
                build_icc_srgb_curv_tag(),
            )
        }),
        ColorSpace::AdobeRgb => ADOBE_RGB_ICC.get_or_init(|| {
            build_icc_v2_rgb_profile(
                "Adobe RGB (1998)",
                [0.60974121, 0.31111145, 0.01947021],
                [0.20527649, 0.62567139, 0.06086731],
                [0.14918518, 0.06321716, 0.74456787],
                build_icc_gamma_curv_tag(0x0233),
            )
        }),
        ColorSpace::DisplayP3 => DISPLAY_P3_ICC.get_or_init(|| {
            build_icc_v2_rgb_profile(
                "Display P3",
                [0.51512146, 0.24119568, -0.00105286],
                [0.29197693, 0.69224548, 0.04188537],
                [0.15710449, 0.06657410, 0.78407288],
                build_icc_srgb_curv_tag(),
            )
        }),
    }
}

/// Inject an ICC profile into a JPEG stream as one or more standard APP2
/// (`0xFF 0xE2` + `ICC_PROFILE\0` + `seq_no` + `num_markers`) segments directly
/// after the SOI marker.
pub fn inject_icc_profile_into_jpeg(
    jpeg_bytes: &[u8],
    icc_profile: &[u8],
) -> Result<Vec<u8>, String> {
    if jpeg_bytes.len() < 2 || jpeg_bytes[0] != 0xFF || jpeg_bytes[1] != 0xD8 {
        return Err("JPEG: missing SOI marker".to_string());
    }
    if icc_profile.is_empty() {
        return Err("ICC profile cannot be empty".to_string());
    }
    let chunk_count = icc_profile.len().div_ceil(MAX_ICC_CHUNK_SIZE);
    if chunk_count > u8::MAX as usize {
        return Err(format!(
            "ICC profile too large: requires {chunk_count} APP2 segments (max 255)"
        ));
    }
    let num_markers = chunk_count as u8;
    let overhead = chunk_count * (2 + 2 + ICC_APP2_HEADER.len() + 2);
    let mut out = Vec::with_capacity(jpeg_bytes.len() + icc_profile.len() + overhead);
    out.extend_from_slice(&jpeg_bytes[..2]);
    for (idx, chunk) in icc_profile.chunks(MAX_ICC_CHUNK_SIZE).enumerate() {
        let seg_len = (2 + ICC_APP2_HEADER.len() + 2 + chunk.len()) as u16;
        out.extend_from_slice(&[0xFF, 0xE2, (seg_len >> 8) as u8, (seg_len & 0xFF) as u8]);
        out.extend_from_slice(ICC_APP2_HEADER);
        out.push((idx + 1) as u8);
        out.push(num_markers);
        out.extend_from_slice(chunk);
    }
    out.extend_from_slice(&jpeg_bytes[2..]);
    Ok(out)
}

/// Extract and reassemble an ICC profile from APP2 `ICC_PROFILE\0` segments in
/// a JPEG stream. Returns `None` if no complete ICC profile is present or the
/// stream is malformed.
pub fn extract_icc_profile_from_jpeg(jpeg_bytes: &[u8]) -> Option<Vec<u8>> {
    if jpeg_bytes.len() < 4 || jpeg_bytes[0] != 0xFF || jpeg_bytes[1] != 0xD8 {
        return None;
    }
    let mut expected_total: Option<usize> = None;
    let mut chunks: Vec<Option<&[u8]>> = Vec::new();
    let mut pos = 2usize;

    loop {
        if pos >= jpeg_bytes.len() {
            break;
        }
        if *jpeg_bytes.get(pos)? != 0xFF {
            return None;
        }
        while *jpeg_bytes.get(pos)? == 0xFF {
            pos += 1;
        }
        let marker = *jpeg_bytes.get(pos)?;
        pos += 1;
        match marker {
            0xDA | 0xD9 => break,
            0x00 | 0x01 | 0xD0..=0xD8 => continue,
            _ => {}
        }
        let len_hi = *jpeg_bytes.get(pos)?;
        let len_lo = *jpeg_bytes.get(pos + 1)?;
        let seg_len = ((len_hi as usize) << 8) | len_lo as usize;
        if seg_len < 2 {
            return None;
        }
        let payload_start = pos + 2;
        let payload_end = pos.checked_add(seg_len)?;
        let payload = jpeg_bytes.get(payload_start..payload_end)?;
        if marker == 0xE2
            && payload.len() >= ICC_APP2_HEADER.len() + 2
            && payload.starts_with(ICC_APP2_HEADER)
        {
            let seq_no = payload[ICC_APP2_HEADER.len()] as usize;
            let num_markers = payload[ICC_APP2_HEADER.len() + 1] as usize;
            if seq_no == 0 || num_markers == 0 || seq_no > num_markers {
                return None;
            }
            match expected_total {
                None => {
                    expected_total = Some(num_markers);
                    chunks.resize(num_markers, None);
                }
                Some(prev) if prev != num_markers => return None,
                Some(_) => {}
            }
            chunks[seq_no - 1] = Some(&payload[ICC_APP2_HEADER.len() + 2..]);
        }
        pos = payload_end;
    }

    let total = expected_total?;
    let mut total_len = 0usize;
    for slot in &chunks[..total] {
        let part = (*slot)?;
        total_len = total_len.checked_add(part.len())?;
    }
    let mut out = Vec::with_capacity(total_len);
    for slot in &chunks[..total] {
        out.extend_from_slice((*slot)?);
    }
    (!out.is_empty()).then_some(out)
}

/// Compute target `(width, height)` after applying `long_edge` without upscaling.
///
/// Preserves aspect ratio using half-up rounding and ensures each output axis is
/// at least 1 px for non-zero inputs.
pub fn compute_export_dimensions(
    width: usize,
    height: usize,
    long_edge: ResizeLongEdge,
) -> (usize, usize) {
    if width == 0 || height == 0 {
        return (width, height);
    }
    let Some(max_long_edge) = long_edge.pixels() else {
        return (width, height);
    };
    let max_edge = max_long_edge as usize;
    if max_edge == 0 || width.max(height) <= max_edge {
        return (width, height);
    }
    if width >= height {
        let h = ((height as u128 * max_edge as u128 + width as u128 / 2) / width as u128) as usize;
        (max_edge, h.max(1))
    } else {
        let w = ((width as u128 * max_edge as u128 + height as u128 / 2) / height as u128) as usize;
        (w.max(1), max_edge)
    }
}

fn checked_rgba_len(width: usize, height: usize) -> Result<usize, String> {
    if width == 0 || height == 0 {
        return Err(format!("Invalid image dimensions {width}x{height}"));
    }
    width
        .checked_mul(height)
        .and_then(|n| n.checked_mul(4))
        .ok_or_else(|| format!("Image dimensions {width}x{height} overflow"))
}

/// Per-destination-element source weights for an area (box) filter.
/// Each entry is `(first_source_index, weights)`.
fn box_axis_weights(src: usize, dst: usize) -> Vec<(usize, Vec<f32>)> {
    let scale = src as f64 / dst as f64;
    (0..dst)
        .map(|d| {
            let s0 = d as f64 * scale;
            let s1 = ((d + 1) as f64 * scale).min(src as f64);
            let first = (s0.floor() as usize).min(src - 1);
            let last = (s1.ceil() as usize).clamp(first + 1, src);
            let mut weights: Vec<f32> = (first..last)
                .map(|i| {
                    let lo = (i as f64).max(s0);
                    let hi = ((i + 1) as f64).min(s1);
                    (hi - lo).max(0.0) as f32
                })
                .collect();
            let sum: f32 = weights.iter().sum();
            if sum > 0.0 {
                for w in &mut weights {
                    *w /= sum;
                }
            } else if let Some(w) = weights.first_mut() {
                *w = 1.0;
            }
            (first, weights)
        })
        .collect()
}

/// Downscale an RGBA8 image so that its long edge is at most `max_long_edge`.
///
/// Returns a copy with the original size when no downscale is needed or when
/// `max_long_edge == 0`. The aspect ratio is preserved (minimum 1 px per
/// axis). Uses area-weighted box filtering.
pub fn resize_rgba_long_edge(
    rgba: &[u8],
    width: usize,
    height: usize,
    max_long_edge: u32,
) -> Result<(Vec<u8>, usize, usize), String> {
    let expected = checked_rgba_len(width, height)?;
    if rgba.len() != expected {
        return Err(format!(
            "RGBA buffer length {} does not match {width}x{height}x4 = {expected}",
            rgba.len()
        ));
    }
    let (new_w, new_h) =
        compute_export_dimensions(width, height, ResizeLongEdge::Custom(max_long_edge));
    if new_w == width && new_h == height {
        return Ok((rgba.to_vec(), width, height));
    }

    let xw = box_axis_weights(width, new_w);
    let yw = box_axis_weights(height, new_h);

    let mut out = vec![0u8; new_w * new_h * 4];
    let mut hrow = vec![0f32; new_w * 4];
    let mut acc = vec![0f32; new_w * 4];

    for (dy, (first_row, row_weights)) in yw.iter().enumerate() {
        acc.iter_mut().for_each(|v| *v = 0.0);
        for (k, &wy) in row_weights.iter().enumerate() {
            let sy = first_row + k;
            let src_row = &rgba[sy * width * 4..(sy + 1) * width * 4];
            // Horizontal resample of one source row.
            for (dx, (first_col, col_weights)) in xw.iter().enumerate() {
                let mut sum = [0f32; 4];
                for (j, &wx) in col_weights.iter().enumerate() {
                    let base = (first_col + j) * 4;
                    for c in 0..4 {
                        sum[c] += src_row[base + c] as f32 * wx;
                    }
                }
                hrow[dx * 4..dx * 4 + 4].copy_from_slice(&sum);
            }
            for (a, h) in acc.iter_mut().zip(hrow.iter()) {
                *a += h * wy;
            }
        }
        let dst_row = &mut out[dy * new_w * 4..(dy + 1) * new_w * 4];
        for (d, a) in dst_row.iter_mut().zip(acc.iter()) {
            *d = a.round().clamp(0.0, 255.0) as u8;
        }
    }

    Ok((out, new_w, new_h))
}

/// Gentle 3x3 unsharp mask for screen viewing, applied in place to RGB8 data.
///
/// Uses a `[1 2 1]` binomial blur, `amount = 0.45` and an edge threshold of
/// `2.0` (differences below the threshold are left untouched). Border pixels
/// are not modified. Images smaller than 3x3 or with a short buffer are left
/// unchanged.
pub fn apply_screen_sharpen_rgb(rgb: &mut [u8], width: usize, height: usize) {
    const AMOUNT: f32 = 0.45;
    const THRESHOLD: f32 = 2.0;
    if width < 3 || height < 3 {
        return;
    }
    let Some(total) = width.checked_mul(height).and_then(|n| n.checked_mul(3)) else {
        return;
    };
    if rgb.len() < total {
        return;
    }
    let src = rgb[..total].to_vec();
    const K: [[f32; 3]; 3] = [[1.0, 2.0, 1.0], [2.0, 4.0, 2.0], [1.0, 2.0, 1.0]];
    for y in 1..height - 1 {
        for x in 1..width - 1 {
            for c in 0..3 {
                let mut blur = 0f32;
                for (ky, krow) in K.iter().enumerate() {
                    for (kx, &kw) in krow.iter().enumerate() {
                        let sx = x + kx - 1;
                        let sy = y + ky - 1;
                        blur += src[(sy * width + sx) * 3 + c] as f32 * kw;
                    }
                }
                blur /= 16.0;
                let idx = (y * width + x) * 3 + c;
                let orig = src[idx] as f32;
                let diff = orig - blur;
                if diff.abs() >= THRESHOLD {
                    rgb[idx] = (orig + AMOUNT * diff).round().clamp(0.0, 255.0) as u8;
                }
            }
        }
    }
}

/// Encode an RGBA8 image to JPEG bytes according to `options`.
///
/// Alpha is dropped. `exif_app1` (payload including the `Exif\0\0` header) is
/// injected only when `options.include_exif` is true.
pub fn encode_rgba_to_jpeg(
    rgba: &[u8],
    width: usize,
    height: usize,
    options: &ExportJpgOptions,
    exif_app1: Option<&[u8]>,
) -> Result<Vec<u8>, String> {
    let expected = checked_rgba_len(width, height)?;
    if width > u16::MAX as usize || height > u16::MAX as usize {
        return Err(format!(
            "Image {width}x{height} exceeds JPEG maximum dimension {}",
            u16::MAX
        ));
    }
    if rgba.len() != expected {
        return Err(format!(
            "RGBA buffer length {} does not match {width}x{height}x4 = {expected}",
            rgba.len()
        ));
    }

    let resized;
    let (src, out_w, out_h): (&[u8], usize, usize) = match options.long_edge.pixels() {
        Some(px) if px > 0 && width.max(height) > px as usize => {
            resized = resize_rgba_long_edge(rgba, width, height, px)?;
            (&resized.0, resized.1, resized.2)
        }
        _ => (rgba, width, height),
    };

    let mut rgb = Vec::with_capacity(out_w * out_h * 3);
    for px in src.chunks_exact(4) {
        rgb.extend_from_slice(&px[..3]);
    }
    if options.sharpen_for_screen {
        apply_screen_sharpen_rgb(&mut rgb, out_w, out_h);
    }

    let mut out = Vec::new();
    jpeg_encoder::Encoder::new(&mut out, options.quality.clamp(1, 100))
        .encode(&rgb, out_w as u16, out_h as u16, jpeg_encoder::ColorType::Rgb)
        .map_err(|e| format!("JPEG encode error: {e}"))?;

    // Inject APP2 ICC profile first, then EXIF APP1 right after SOI so the
    // resulting stream order is SOI -> APP1 (EXIF) -> APP2 (ICC) -> image.
    out = inject_icc_profile_into_jpeg(&out, icc_profile_for_color_space(options.color_space))?;
    if options.include_exif {
        if let Some(payload) = exif_app1 {
            out = inject_exif_app1_into_jpeg(&out, payload)?;
        }
    }
    Ok(out)
}

/// Encode a pre-oriented, pre-resized, and optionally pre-sharpened RGBA8 buffer
/// directly to JPEG bytes using `jpeg_encoder::ColorType::Rgba` (zero RGBA->RGB copy).
///
/// Alpha is dropped by the encoder. Always embeds the matching ICC v2 profile in
/// APP2, and injects `exif_app1` (payload including the `Exif\0\0` header) in APP1
/// when `include_exif` is true.
pub fn encode_pregraded_rgba_to_jpeg(
    rgba: &[u8],
    width: usize,
    height: usize,
    quality: u8,
    color_space: ColorSpace,
    include_exif: bool,
    exif_app1: Option<&[u8]>,
) -> Result<Vec<u8>, String> {
    let expected = checked_rgba_len(width, height)?;
    if width > u16::MAX as usize || height > u16::MAX as usize {
        return Err(format!(
            "Image {width}x{height} exceeds JPEG maximum dimension {}",
            u16::MAX
        ));
    }
    if rgba.len() != expected {
        return Err(format!(
            "RGBA buffer length {} does not match {width}x{height}x4 = {expected}",
            rgba.len()
        ));
    }

    let mut out = Vec::new();
    jpeg_encoder::Encoder::new(&mut out, quality.clamp(1, 100))
        .encode(
            rgba,
            width as u16,
            height as u16,
            jpeg_encoder::ColorType::Rgba,
        )
        .map_err(|e| format!("JPEG encode error: {e}"))?;

    out = inject_icc_profile_into_jpeg(&out, icc_profile_for_color_space(color_space))?;
    if include_exif {
        if let Some(payload) = exif_app1 {
            out = inject_exif_app1_into_jpeg(&out, payload)?;
        }
    }
    Ok(out)
}

/// Write JPEG bytes to `out_path` atomically (temp file in the same
/// directory, then rename). Parent directories are created when needed.
pub fn write_exported_jpeg(out_path: &Path, jpeg_bytes: &[u8]) -> Result<(), String> {
    let file_name = out_path
        .file_name()
        .ok_or_else(|| format!("Invalid output path '{}'", out_path.display()))?;
    let parent = match out_path.parent() {
        Some(p) if !p.as_os_str().is_empty() => p,
        _ => Path::new("."),
    };
    fs::create_dir_all(parent)
        .map_err(|e| format!("Failed to create '{}': {e}", parent.display()))?;

    let mut tmp_name = std::ffi::OsString::from(".");
    tmp_name.push(file_name);
    tmp_name.push(format!(".tmp{}", std::process::id()));
    let tmp_path: PathBuf = parent.join(tmp_name);

    let write_result = (|| -> Result<(), String> {
        let mut file = File::create(&tmp_path)
            .map_err(|e| format!("Failed to create '{}': {e}", tmp_path.display()))?;
        file.write_all(jpeg_bytes)
            .map_err(|e| format!("Failed to write '{}': {e}", tmp_path.display()))?;
        file.flush()
            .map_err(|e| format!("Failed to flush '{}': {e}", tmp_path.display()))?;
        Ok(())
    })()
    .and_then(|()| {
        fs::rename(&tmp_path, out_path).map_err(|e| {
            format!(
                "Failed to rename '{}' to '{}': {e}",
                tmp_path.display(),
                out_path.display()
            )
        })
    });

    if write_result.is_err() {
        // Best-effort cleanup of the temp file; the original error is returned.
        fs::remove_file(&tmp_path).ok();
    }
    write_result
}

#[cfg(test)]
mod tests {
    use super::*;
    use zune_jpeg::zune_core::bytestream::ZCursor;
    use zune_jpeg::JpegDecoder;

    fn gradient_rgba(w: usize, h: usize) -> Vec<u8> {
        let mut v = Vec::with_capacity(w * h * 4);
        for y in 0..h {
            for x in 0..w {
                v.push((x * 255 / w.max(1)) as u8);
                v.push((y * 255 / h.max(1)) as u8);
                v.push(128);
                v.push(255);
            }
        }
        v
    }

    fn decode(bytes: &[u8]) -> (usize, usize, Vec<u8>) {
        let mut d = JpegDecoder::new(ZCursor::new(bytes));
        let px = d.decode().unwrap();
        let (w, h) = d.dimensions().unwrap();
        (w, h, px)
    }

    #[test]
    fn resize_enum_pixels_and_labels() {
        assert_eq!(ResizeLongEdge::default(), ResizeLongEdge::Original);
        assert_eq!(ResizeLongEdge::Original.pixels(), None);
        assert_eq!(ResizeLongEdge::Px3840.pixels(), Some(3840));
        assert_eq!(ResizeLongEdge::Px2560.pixels(), Some(2560));
        assert_eq!(ResizeLongEdge::Px2048.pixels(), Some(2048));
        assert_eq!(ResizeLongEdge::Px1920.pixels(), Some(1920));
        assert_eq!(ResizeLongEdge::Custom(1234).pixels(), Some(1234));
        assert_eq!(ResizeLongEdge::Original.label(), "Original");
        assert_eq!(ResizeLongEdge::Px1920.label(), "1920 px");
        assert_eq!(ResizeLongEdge::Custom(777).label(), "777 px");
    }

    #[test]
    fn default_options() {
        let o = ExportJpgOptions::default();
        assert_eq!(o.quality, 95);
        assert_eq!(o.long_edge, ResizeLongEdge::Original);
        assert_eq!(o.color_space, ColorSpace::Srgb);
        assert!(o.include_exif);
        assert!(o.apply_tone);
        assert!(!o.sharpen_for_screen);
    }

    #[test]
    fn encode_decode_roundtrip_solid_color() {
        let (w, h) = (32usize, 24usize);
        let mut rgba = Vec::new();
        for _ in 0..w * h {
            rgba.extend_from_slice(&[200, 100, 50, 255]);
        }
        let jpg = encode_rgba_to_jpeg(&rgba, w, h, &ExportJpgOptions::default(), None).unwrap();
        assert_eq!(&jpg[..2], &[0xFF, 0xD8]);
        let (dw, dh, px) = decode(&jpg);
        assert_eq!((dw, dh), (w, h));
        assert_eq!(px.len(), w * h * 3);
        let mid = (h / 2 * w + w / 2) * 3;
        assert!((px[mid] as i32 - 200).abs() <= 6);
        assert!((px[mid + 1] as i32 - 100).abs() <= 6);
        assert!((px[mid + 2] as i32 - 50).abs() <= 6);
    }

    #[test]
    fn encode_with_resize_and_sharpen() {
        let (w, h) = (200usize, 100usize);
        let rgba = gradient_rgba(w, h);
        let opts = ExportJpgOptions {
            long_edge: ResizeLongEdge::Custom(50),
            sharpen_for_screen: true,
            quality: 80,
            ..ExportJpgOptions::default()
        };
        let jpg = encode_rgba_to_jpeg(&rgba, w, h, &opts, None).unwrap();
        let (dw, dh, _) = decode(&jpg);
        assert_eq!((dw, dh), (50, 25));
    }

    #[test]
    fn quality_is_clamped() {
        let rgba = gradient_rgba(16, 16);
        for q in [0u8, 200u8] {
            let opts = ExportJpgOptions {
                quality: q,
                ..ExportJpgOptions::default()
            };
            let jpg = encode_rgba_to_jpeg(&rgba, 16, 16, &opts, None).unwrap();
            assert_eq!(decode(&jpg).0, 16);
        }
    }

    #[test]
    fn resize_preserves_aspect_and_no_upscale() {
        let rgba = gradient_rgba(300, 200);
        let (out, w, h) = resize_rgba_long_edge(&rgba, 300, 200, 150).unwrap();
        assert_eq!((w, h), (150, 100));
        assert_eq!(out.len(), w * h * 4);

        let (out, w, h) = resize_rgba_long_edge(&rgba, 300, 200, 300).unwrap();
        assert_eq!((w, h), (300, 200));
        assert_eq!(out, rgba);

        let (out, w, h) = resize_rgba_long_edge(&rgba, 300, 200, 1000).unwrap();
        assert_eq!((w, h), (300, 200));
        assert_eq!(out, rgba);

        let (out, w, h) = resize_rgba_long_edge(&rgba, 300, 200, 0).unwrap();
        assert_eq!((w, h), (300, 200));
        assert_eq!(out, rgba);

        // Portrait orientation.
        let rgba = gradient_rgba(200, 300);
        let (_, w, h) = resize_rgba_long_edge(&rgba, 200, 300, 150).unwrap();
        assert_eq!((w, h), (100, 150));

        // Extreme aspect ratio keeps at least 1 px.
        let rgba = gradient_rgba(1000, 2);
        let (out, w, h) = resize_rgba_long_edge(&rgba, 1000, 2, 10).unwrap();
        assert_eq!((w, h), (10, 1));
        assert_eq!(out.len(), 10 * 4);
    }

    #[test]
    fn resize_box_filter_averages() {
        // 4x2 image, left half black, right half white => 2x1 keeps halves.
        let mut rgba = Vec::new();
        for _y in 0..2 {
            for x in 0..4 {
                let v = if x < 2 { 0 } else { 255 };
                rgba.extend_from_slice(&[v, v, v, 255]);
            }
        }
        let (out, w, h) = resize_rgba_long_edge(&rgba, 4, 2, 2).unwrap();
        assert_eq!((w, h), (2, 1));
        assert_eq!(&out[..4], &[0, 0, 0, 255]);
        assert_eq!(&out[4..8], &[255, 255, 255, 255]);

        // Checkerboard averages to mid-gray at 2x downscale.
        let mut rgba = Vec::new();
        for y in 0..2 {
            for x in 0..2 {
                let v = if (x + y) % 2 == 0 { 0 } else { 254 };
                rgba.extend_from_slice(&[v, v, v, 255]);
            }
        }
        // 2x2 -> max edge 1 => 1x1
        let (out, w, h) = resize_rgba_long_edge(&rgba, 2, 2, 1).unwrap();
        assert_eq!((w, h), (1, 1));
        assert_eq!(&out[..3], &[127, 127, 127]);
    }

    #[test]
    fn resize_non_integer_ratio_is_stable_for_constant_image() {
        let mut rgba = Vec::new();
        for _ in 0..(97 * 61) {
            rgba.extend_from_slice(&[10, 20, 30, 255]);
        }
        let (out, w, h) = resize_rgba_long_edge(&rgba, 97, 61, 40).unwrap();
        assert_eq!((w, h), (40, 25));
        for px in out.chunks_exact(4) {
            assert_eq!(px, &[10, 20, 30, 255]);
        }
    }

    #[test]
    fn resize_rejects_invalid_input() {
        assert!(resize_rgba_long_edge(&[0; 16], 0, 4, 2).is_err());
        assert!(resize_rgba_long_edge(&[0; 16], 4, 0, 2).is_err());
        assert!(resize_rgba_long_edge(&[0; 15], 2, 2, 1).is_err());
        assert!(resize_rgba_long_edge(&[0; 17], 2, 2, 1).is_err());
    }

    #[test]
    fn sharpen_small_images_do_not_panic_and_are_unchanged() {
        for (w, h) in [(0usize, 0usize), (1, 1), (2, 5), (5, 2), (2, 2)] {
            let mut rgb = vec![17u8; w * h * 3];
            let before = rgb.clone();
            apply_screen_sharpen_rgb(&mut rgb, w, h);
            assert_eq!(rgb, before);
        }
        // Short buffer must not panic.
        let mut rgb = vec![0u8; 5];
        apply_screen_sharpen_rgb(&mut rgb, 10, 10);
        assert_eq!(rgb, vec![0u8; 5]);
    }

    #[test]
    fn sharpen_flat_unchanged_and_edge_enhanced() {
        let (w, h) = (6usize, 5usize);
        let mut flat = vec![100u8; w * h * 3];
        let flat_before = flat.clone();
        apply_screen_sharpen_rgb(&mut flat, w, h);
        assert_eq!(flat, flat_before);

        // Vertical step edge: left 50, right 150.
        let mut rgb = Vec::new();
        for _y in 0..h {
            for x in 0..w {
                let v = if x < 3 { 50 } else { 150 };
                rgb.extend_from_slice(&[v, v, v]);
            }
        }
        let before = rgb.clone();
        apply_screen_sharpen_rgb(&mut rgb, w, h);
        let idx = |x: usize, y: usize| (y * w + x) * 3;
        // Dark side of edge gets darker, bright side brighter.
        assert!(rgb[idx(2, 2)] < before[idx(2, 2)]);
        assert!(rgb[idx(3, 2)] > before[idx(3, 2)]);
        // Border pixels untouched.
        assert_eq!(rgb[idx(0, 0)], before[idx(0, 0)]);
        assert_eq!(rgb[idx(3, 0)], before[idx(3, 0)]);
        assert_eq!(rgb[idx(w - 1, h - 1)], before[idx(w - 1, h - 1)]);
        // Interior pixels away from the edge unchanged.
        assert_eq!(rgb[idx(1, 2)], before[idx(1, 2)]);
        assert_eq!(rgb[idx(4, 2)], before[idx(4, 2)]);
    }

    #[test]
    fn sharpen_below_threshold_is_ignored() {
        let (w, h) = (5usize, 5usize);
        let mut rgb = vec![100u8; w * h * 3];
        // Center differs from the blur by well under 2.0 (1 * 12/16 = 0.75).
        let c = (2 * w + 2) * 3;
        rgb[c] = 101;
        let before = rgb.clone();
        apply_screen_sharpen_rgb(&mut rgb, w, h);
        assert_eq!(rgb, before);
    }

    #[test]
    fn exif_extract_inject_roundtrip() {
        let rgba = gradient_rgba(24, 16);
        let plain =
            encode_rgba_to_jpeg(&rgba, 24, 16, &ExportJpgOptions::default(), None).unwrap();
        assert!(extract_exif_app1_from_jpeg(&plain).is_none());

        let mut payload = b"Exif\0\0".to_vec();
        payload.extend_from_slice(b"II*\0\x08\0\0\0\0\0\0\0");
        let injected = inject_exif_app1_into_jpeg(&plain, &payload).unwrap();
        assert_eq!(&injected[..2], &[0xFF, 0xD8]);
        assert_eq!(&injected[2..4], &[0xFF, 0xE1]);
        let len = ((injected[4] as usize) << 8) | injected[5] as usize;
        assert_eq!(len, payload.len() + 2);
        assert_eq!(injected.len(), plain.len() + payload.len() + 4);
        assert_eq!(&injected[6 + payload.len()..], &plain[2..]);
        assert_eq!(
            extract_exif_app1_from_jpeg(&injected).as_deref(),
            Some(payload.as_slice())
        );
        // Still decodable.
        let (w, h, _) = decode(&injected);
        assert_eq!((w, h), (24, 16));
    }

    #[test]
    fn encode_injects_exif_only_when_enabled() {
        let rgba = gradient_rgba(16, 16);
        let mut payload = b"Exif\0\0".to_vec();
        payload.extend_from_slice(&[1, 2, 3, 4]);

        let on = ExportJpgOptions::default();
        let jpg = encode_rgba_to_jpeg(&rgba, 16, 16, &on, Some(&payload)).unwrap();
        assert_eq!(extract_exif_app1_from_jpeg(&jpg), Some(payload.clone()));
        assert_eq!(decode(&jpg).0, 16);

        let off = ExportJpgOptions {
            include_exif: false,
            ..ExportJpgOptions::default()
        };
        let jpg = encode_rgba_to_jpeg(&rgba, 16, 16, &off, Some(&payload)).unwrap();
        assert!(extract_exif_app1_from_jpeg(&jpg).is_none());
    }

    #[test]
    fn extract_skips_non_exif_app1_and_other_segments() {
        let mut jpg = vec![0xFF, 0xD8];
        // APP0 JFIF-ish segment.
        jpg.extend_from_slice(&[0xFF, 0xE0, 0x00, 0x06, b'J', b'F', b'I', b'F']);
        // APP1 XMP-like segment (not Exif).
        jpg.extend_from_slice(&[0xFF, 0xE1, 0x00, 0x08, b'h', b't', b't', b'p', b':', b'/']);
        // Fill byte before the Exif APP1.
        jpg.push(0xFF);
        jpg.extend_from_slice(&[0xFF, 0xE1, 0x00, 0x0A, b'E', b'x', b'i', b'f', 0, 0, 9, 9]);
        jpg.extend_from_slice(&[0xFF, 0xD9]);
        assert_eq!(
            extract_exif_app1_from_jpeg(&jpg),
            Some(vec![b'E', b'x', b'i', b'f', 0, 0, 9, 9])
        );
    }

    #[test]
    fn extract_stops_at_sos_and_eoi() {
        let exif_seg = [0xFF, 0xE1, 0x00, 0x08, b'E', b'x', b'i', b'f', 0, 0];
        let mut after_sos = vec![0xFF, 0xD8, 0xFF, 0xDA, 0x00, 0x02];
        after_sos.extend_from_slice(&exif_seg);
        assert!(extract_exif_app1_from_jpeg(&after_sos).is_none());

        let mut after_eoi = vec![0xFF, 0xD8, 0xFF, 0xD9];
        after_eoi.extend_from_slice(&exif_seg);
        assert!(extract_exif_app1_from_jpeg(&after_eoi).is_none());
    }

    #[test]
    fn extract_handles_malformed_input_without_panic() {
        assert!(extract_exif_app1_from_jpeg(&[]).is_none());
        assert!(extract_exif_app1_from_jpeg(&[0xFF]).is_none());
        assert!(extract_exif_app1_from_jpeg(&[0x00, 0x00, 0x00, 0x00]).is_none());
        // Truncated segment (length claims more than available).
        assert!(extract_exif_app1_from_jpeg(&[0xFF, 0xD8, 0xFF, 0xE1, 0x01, 0x00, b'E']).is_none());
        // Length < 2.
        assert!(extract_exif_app1_from_jpeg(&[0xFF, 0xD8, 0xFF, 0xE1, 0x00, 0x01, 0, 0]).is_none());
        // Missing marker prefix.
        assert!(extract_exif_app1_from_jpeg(&[0xFF, 0xD8, 0x12, 0x34, 0x56]).is_none());
        // Only SOI.
        assert!(extract_exif_app1_from_jpeg(&[0xFF, 0xD8]).is_none());
        // Trailing 0xFF fill bytes only.
        assert!(extract_exif_app1_from_jpeg(&[0xFF, 0xD8, 0xFF, 0xFF, 0xFF]).is_none());
    }

    #[test]
    fn inject_rejects_invalid_input() {
        assert!(inject_exif_app1_into_jpeg(&[], b"Exif\0\0").is_err());
        assert!(inject_exif_app1_into_jpeg(&[0xFF], b"Exif\0\0").is_err());
        assert!(inject_exif_app1_into_jpeg(&[0x00, 0xD8, 0xFF, 0xD9], b"Exif\0\0").is_err());

        let jpg = [0xFF, 0xD8, 0xFF, 0xD9];
        let too_big = vec![0u8; u16::MAX as usize - 1];
        assert!(inject_exif_app1_into_jpeg(&jpg, &too_big).is_err());
        let max_ok = vec![0u8; u16::MAX as usize - 2];
        let out = inject_exif_app1_into_jpeg(&jpg, &max_ok).unwrap();
        assert_eq!(out[4], 0xFF);
        assert_eq!(out[5], 0xFF);
    }

    #[test]
    fn encode_rejects_invalid_input() {
        let opts = ExportJpgOptions::default();
        assert!(encode_rgba_to_jpeg(&[], 0, 0, &opts, None).is_err());
        assert!(encode_rgba_to_jpeg(&[0; 16], 0, 4, &opts, None).is_err());
        assert!(encode_rgba_to_jpeg(&[0; 16], 4, 0, &opts, None).is_err());
        assert!(encode_rgba_to_jpeg(&[0; 15], 2, 2, &opts, None).is_err());
        let err = encode_rgba_to_jpeg(&[0; 4], 65_536, 1, &opts, None).unwrap_err();
        assert!(err.contains("exceeds"), "unexpected error: {err}");
        let err = encode_rgba_to_jpeg(&[0; 4], 1, 65_536, &opts, None).unwrap_err();
        assert!(err.contains("exceeds"), "unexpected error: {err}");
        // Oversized EXIF payload surfaces as an error.
        let rgba = gradient_rgba(8, 8);
        let big = vec![0u8; u16::MAX as usize];
        assert!(encode_rgba_to_jpeg(&rgba, 8, 8, &opts, Some(&big)).is_err());
    }

    #[test]
    fn write_exported_jpeg_creates_parents_and_replaces_atomically() {
        let dir = std::env::temp_dir().join(format!(
            "rawpicker_export_jpg_{}_{}",
            std::process::id(),
            std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .map(|d| d.as_nanos())
                .unwrap_or(0)
        ));
        let out = dir.join("a").join("b").join("img.jpg");
        write_exported_jpeg(&out, b"first").unwrap();
        assert_eq!(fs::read(&out).unwrap(), b"first");
        write_exported_jpeg(&out, b"second").unwrap();
        assert_eq!(fs::read(&out).unwrap(), b"second");
        // No temp files left behind.
        let leftovers: Vec<_> = fs::read_dir(out.parent().unwrap())
            .unwrap()
            .filter_map(|e| e.ok())
            .filter(|e| e.file_name() != "img.jpg")
            .collect();
        assert!(leftovers.is_empty());
        // Path without a file name is rejected.
        assert!(write_exported_jpeg(Path::new("/"), b"x").is_err());
        fs::remove_dir_all(&dir).ok();
    }

    fn build_exif_app1_with_entries(le: bool, entries: &[(u16, u16, u32, [u8; 4])]) -> Vec<u8> {
        let mut payload = b"Exif\0\0".to_vec();
        let push_u16 = |buf: &mut Vec<u8>, v: u16| {
            if le {
                buf.extend_from_slice(&v.to_le_bytes());
            } else {
                buf.extend_from_slice(&v.to_be_bytes());
            }
        };
        let push_u32 = |buf: &mut Vec<u8>, v: u32| {
            if le {
                buf.extend_from_slice(&v.to_le_bytes());
            } else {
                buf.extend_from_slice(&v.to_be_bytes());
            }
        };
        payload.extend_from_slice(if le { b"II" } else { b"MM" });
        push_u16(&mut payload, 42);
        push_u32(&mut payload, 8);
        push_u16(&mut payload, entries.len() as u16);
        for &(tag, ftype, count, val) in entries {
            push_u16(&mut payload, tag);
            push_u16(&mut payload, ftype);
            push_u32(&mut payload, count);
            payload.extend_from_slice(&val);
        }
        push_u32(&mut payload, 0);
        payload
    }

    #[test]
    fn compute_export_dimensions_matches_resize_rules() {
        assert_eq!(
            compute_export_dimensions(8256, 5504, ResizeLongEdge::Original),
            (8256, 5504)
        );
        assert_eq!(
            compute_export_dimensions(8256, 5504, ResizeLongEdge::Px2048),
            (2048, 1365)
        );
        assert_eq!(
            compute_export_dimensions(5504, 8256, ResizeLongEdge::Px2048),
            (1365, 2048)
        );
        assert_eq!(
            compute_export_dimensions(1000, 800, ResizeLongEdge::Px2048),
            (1000, 800)
        );
        assert_eq!(
            compute_export_dimensions(1000, 800, ResizeLongEdge::Custom(0)),
            (1000, 800)
        );
        assert_eq!(
            compute_export_dimensions(1000, 2, ResizeLongEdge::Custom(10)),
            (10, 1)
        );
        assert_eq!(
            compute_export_dimensions(0, 100, ResizeLongEdge::Px1920),
            (0, 100)
        );
    }

    #[test]
    fn normalize_exif_app1_orientation_handles_le_be_and_edge_cases() {
        // Little-endian with Orientation = 6 after another tag
        let mut le_app1 = build_exif_app1_with_entries(
            true,
            &[
                (0x010F, 2, 6, [0, 0, 0, 0]),
                (0x0112, 3, 1, [6, 0, 0, 0]),
                (0x011A, 5, 1, [0, 0, 0, 0]),
            ],
        );
        assert!(normalize_exif_app1_orientation(&mut le_app1));
        // Entry 1 starts at 6 (Exif\0\0) + 8 (TIFF hdr) + 2 (count) + 12 (entry 0) = 28; value at +8 = 36
        assert_eq!(&le_app1[36..38], &1u16.to_le_bytes());

        // Big-endian with Orientation = 8
        let mut be_app1 = build_exif_app1_with_entries(false, &[(0x0112, 3, 1, [0, 8, 0, 0])]);
        assert!(normalize_exif_app1_orientation(&mut be_app1));
        assert_eq!(&be_app1[24..26], &1u16.to_be_bytes());

        // Missing Orientation tag returns false without modifying payload
        let mut no_orient = build_exif_app1_with_entries(true, &[(0x010F, 2, 6, [0, 0, 0, 0])]);
        let before = no_orient.clone();
        assert!(!normalize_exif_app1_orientation(&mut no_orient));
        assert_eq!(no_orient, before);

        // Wrong field_type or count returns false
        let mut wrong_type = build_exif_app1_with_entries(true, &[(0x0112, 4, 1, [6, 0, 0, 0])]);
        assert!(!normalize_exif_app1_orientation(&mut wrong_type));
        let mut wrong_count = build_exif_app1_with_entries(true, &[(0x0112, 3, 2, [6, 0, 0, 0])]);
        assert!(!normalize_exif_app1_orientation(&mut wrong_count));

        // Truncated or malformed inputs never panic and return false
        for len in 0..le_app1.len().min(30) {
            let mut trunc = le_app1[..len].to_vec();
            assert!(!normalize_exif_app1_orientation(&mut trunc));
        }
        let mut bad_hdr = b"NotExfII*\0\x08\0\0\0\0\0".to_vec();
        assert!(!normalize_exif_app1_orientation(&mut bad_hdr));
        let mut bad_endian = b"Exif\0\0XX*\0\x08\0\0\0\0\0".to_vec();
        assert!(!normalize_exif_app1_orientation(&mut bad_endian));
        let mut bad_magic = b"Exif\0\0II\x29\0\x08\0\0\0\0\0".to_vec();
        assert!(!normalize_exif_app1_orientation(&mut bad_magic));
    }

    #[test]
    fn encode_pregraded_rgba_to_jpeg_roundtrip_and_exif() {
        let (w, h) = (32usize, 24usize);
        let mut rgba = Vec::with_capacity(w * h * 4);
        for _ in 0..w * h {
            rgba.extend_from_slice(&[180, 90, 40, 255]);
        }
        let mut app1 = build_exif_app1_with_entries(true, &[(0x0112, 3, 1, [6, 0, 0, 0])]);
        assert!(normalize_exif_app1_orientation(&mut app1));

        let jpg_with_exif = encode_pregraded_rgba_to_jpeg(
            &rgba,
            w,
            h,
            95,
            ColorSpace::DisplayP3,
            true,
            Some(&app1),
        )
        .unwrap();
        assert_eq!(extract_exif_app1_from_jpeg(&jpg_with_exif), Some(app1.clone()));
        assert_eq!(
            extract_icc_profile_from_jpeg(&jpg_with_exif).as_deref(),
            Some(icc_profile_for_color_space(ColorSpace::DisplayP3))
        );
        let (dw, dh, px) = decode(&jpg_with_exif);
        assert_eq!((dw, dh), (w, h));
        let mid = (h / 2 * w + w / 2) * 3;
        assert!((px[mid] as i32 - 180).abs() <= 6);
        assert!((px[mid + 1] as i32 - 90).abs() <= 6);
        assert!((px[mid + 2] as i32 - 40).abs() <= 6);

        let jpg_no_exif = encode_pregraded_rgba_to_jpeg(
            &rgba,
            w,
            h,
            95,
            ColorSpace::AdobeRgb,
            false,
            Some(&app1),
        )
        .unwrap();
        assert!(extract_exif_app1_from_jpeg(&jpg_no_exif).is_none());
        assert_eq!(
            extract_icc_profile_from_jpeg(&jpg_no_exif).as_deref(),
            Some(icc_profile_for_color_space(ColorSpace::AdobeRgb))
        );

        // Rejects invalid dimensions and mismatched buffer lengths
        assert!(encode_pregraded_rgba_to_jpeg(&[], 0, 0, 90, ColorSpace::Srgb, false, None).is_err());
        assert!(
            encode_pregraded_rgba_to_jpeg(&[0; 15], 2, 2, 90, ColorSpace::Srgb, false, None)
                .is_err()
        );
        assert!(
            encode_pregraded_rgba_to_jpeg(&[0; 4], 65_536, 1, 90, ColorSpace::Srgb, false, None)
                .is_err()
        );
    }

    fn read_be_u32(buf: &[u8], off: usize) -> u32 {
        u32::from_be_bytes([buf[off], buf[off + 1], buf[off + 2], buf[off + 3]])
    }

    fn read_be_i32(buf: &[u8], off: usize) -> i32 {
        i32::from_be_bytes([buf[off], buf[off + 1], buf[off + 2], buf[off + 3]])
    }

    #[test]
    fn icc_profiles_have_valid_v2_headers_tags_and_d50_primaries() {
        let cases = [
            (ColorSpace::Srgb, "sRGB IEC61966-2.1"),
            (ColorSpace::AdobeRgb, "Adobe RGB (1998)"),
            (ColorSpace::DisplayP3, "Display P3"),
        ];

        for (cs, expected_desc) in cases {
            let icc = icc_profile_for_color_space(cs);
            assert!(icc.len() >= 132);
            assert_eq!(icc.len() % 4, 0);
            assert_eq!(read_be_u32(icc, 0) as usize, icc.len());
            assert_eq!(read_be_u32(icc, 8), 0x0210_0000);
            assert_eq!(&icc[12..16], b"mntr");
            assert_eq!(&icc[16..20], b"RGB ");
            assert_eq!(&icc[20..24], b"XYZ ");
            assert_eq!(&icc[36..40], b"acsp");
            // D50 PCS illuminant
            assert_eq!(read_be_u32(icc, 68), 0x0000_F6D6);
            assert_eq!(read_be_u32(icc, 72), 0x0001_0000);
            assert_eq!(read_be_u32(icc, 76), 0x0000_D32D);

            let tag_count = read_be_u32(icc, 128) as usize;
            assert_eq!(tag_count, 10);

            let mut prev_sig: Option<[u8; 4]> = None;
            let mut r_xyz = None;
            let mut g_xyz = None;
            let mut b_xyz = None;
            let mut desc_found = false;

            for i in 0..tag_count {
                let base = 132 + i * 12;
                let sig: [u8; 4] = icc[base..base + 4].try_into().unwrap();
                if let Some(prev) = prev_sig {
                    assert!(sig > prev, "ICC tags not strictly ascending: {prev:?} >= {sig:?}");
                }
                prev_sig = Some(sig);

                let off = read_be_u32(icc, base + 4) as usize;
                let len = read_be_u32(icc, base + 8) as usize;
                assert_eq!(off % 4, 0, "ICC tag {sig:?} offset {off} not 4-byte aligned");
                assert!(off + len <= icc.len(), "ICC tag {sig:?} out of bounds");

                let tag_bytes = &icc[off..off + len];
                match &sig {
                    b"rXYZ" | b"gXYZ" | b"bXYZ" => {
                        assert_eq!(&tag_bytes[0..4], b"XYZ ");
                        let xyz = [
                            read_be_i32(tag_bytes, 8) as f64 / 65_536.0,
                            read_be_i32(tag_bytes, 12) as f64 / 65_536.0,
                            read_be_i32(tag_bytes, 16) as f64 / 65_536.0,
                        ];
                        if &sig == b"rXYZ" {
                            r_xyz = Some(xyz);
                        } else if &sig == b"gXYZ" {
                            g_xyz = Some(xyz);
                        } else {
                            b_xyz = Some(xyz);
                        }
                    }
                    b"desc" => {
                        assert_eq!(&tag_bytes[0..4], b"desc");
                        let ascii_len = read_be_u32(tag_bytes, 8) as usize;
                        assert_eq!(&tag_bytes[12..12 + ascii_len - 1], expected_desc.as_bytes());
                        assert_eq!(tag_bytes[12 + ascii_len - 1], 0);
                        desc_found = true;
                    }
                    _ => {}
                }
            }

            assert!(desc_found);
            let r = r_xyz.unwrap();
            let g = g_xyz.unwrap();
            let b = b_xyz.unwrap();
            let sum_x = r[0] + g[0] + b[0];
            let sum_y = r[1] + g[1] + b[1];
            let sum_z = r[2] + g[2] + b[2];
            assert!((sum_x - 0.9642).abs() < 0.001, "{cs:?} sum_x={sum_x}");
            assert!((sum_y - 1.0000).abs() < 0.001, "{cs:?} sum_y={sum_y}");
            assert!((sum_z - 0.8249).abs() < 0.001, "{cs:?} sum_z={sum_z}");
        }
    }

    #[test]
    fn icc_profile_jpeg_inject_extract_roundtrip_and_multichunk() {
        let rgba = gradient_rgba(24, 16);
        for cs in [ColorSpace::Srgb, ColorSpace::AdobeRgb, ColorSpace::DisplayP3] {
            let opts = ExportJpgOptions {
                color_space: cs,
                ..ExportJpgOptions::default()
            };
            let jpg = encode_rgba_to_jpeg(&rgba, 24, 16, &opts, None).unwrap();
            let extracted = extract_icc_profile_from_jpeg(&jpg).expect("ICC profile present");
            assert_eq!(extracted.as_slice(), icc_profile_for_color_space(cs));
            let (dw, dh, _) = decode(&jpg);
            assert_eq!((dw, dh), (24, 16));
        }

        // Multi-chunk APP2 roundtrip (> 65519 bytes split across 2 segments).
        let big_icc: Vec<u8> = (0..(MAX_ICC_CHUNK_SIZE + 512))
            .map(|i| (i % 251) as u8)
            .collect();
        let minimal_jpg = [0xFF, 0xD8, 0xFF, 0xD9];
        let injected = inject_icc_profile_into_jpeg(&minimal_jpg, &big_icc).unwrap();
        assert_eq!(extract_icc_profile_from_jpeg(&injected), Some(big_icc));

        // Invalid inputs rejected / return None safely.
        assert!(inject_icc_profile_into_jpeg(&[], b"abc").is_err());
        assert!(inject_icc_profile_into_jpeg(&minimal_jpg, &[]).is_err());
        assert!(extract_icc_profile_from_jpeg(&[]).is_none());
        assert!(extract_icc_profile_from_jpeg(&[0xFF, 0xD8, 0xFF, 0xD9]).is_none());
    }

    fn inspect_rebuilt_exif_app1(app1: &[u8]) -> (u16, u16, u32, u32, Option<String>, bool) {
        assert!(app1.starts_with(EXIF_HEADER));
        assert!(app1.len() <= MAX_EXIF_APP1_PAYLOAD);
        let tiff = &app1[EXIF_HEADER.len()..];
        assert_eq!(&tiff[0..4], b"II\x2A\x00");

        let reader = TiffReader::parse(tiff).expect("parse rebuilt TIFF");
        let (ifd0, next0) = reader.read_ifd(reader.ifd0_offset).expect("read IFD0");
        assert_eq!(next0, 0);

        let mut orient = 0u16;
        let mut exif_off = None;
        let mut gps_off = None;
        let mut prev_tag = None;
        for e in &ifd0 {
            if let Some(p) = prev_tag {
                assert!(e.tag > p, "IFD0 tags not strictly ascending");
            }
            prev_tag = Some(e.tag);
            match e.tag {
                TAG_ORIENTATION => orient = reader.entry_u16(e).unwrap(),
                TAG_EXIF_IFD => exif_off = reader.entry_u32(e),
                TAG_GPS_IFD => gps_off = reader.entry_u32(e),
                _ => {}
            }
        }

        let (exif_ifd, next_ex) = reader.read_ifd(exif_off.expect("ExifIFD pointer")).unwrap();
        assert_eq!(next_ex, 0);
        let mut cs_val = 0u16;
        let mut px_w = 0u32;
        let mut px_h = 0u32;
        let mut interop_off = None;
        let mut prev_ex_tag = None;
        for e in &exif_ifd {
            if let Some(p) = prev_ex_tag {
                assert!(e.tag > p, "ExifIFD tags not strictly ascending");
            }
            prev_ex_tag = Some(e.tag);
            assert_ne!(e.tag, 0x927C, "MakerNote must be stripped");
            match e.tag {
                TAG_COLOR_SPACE => cs_val = reader.entry_u16(e).unwrap(),
                TAG_PIXEL_X_DIM => px_w = reader.entry_u32(e).unwrap(),
                TAG_PIXEL_Y_DIM => px_h = reader.entry_u32(e).unwrap(),
                TAG_INTEROP_IFD => interop_off = reader.entry_u32(e),
                _ => {}
            }
        }

        let interop_index = interop_off.and_then(|off| {
            let (entries, _) = reader.read_ifd(off).ok()?;
            entries
                .iter()
                .find(|e| e.tag == TAG_INTEROP_INDEX)
                .and_then(|e| reader.entry_ascii(e))
        });

        let has_gps = gps_off
            .and_then(|off| reader.read_ifd(off).ok())
            .is_some_and(|(entries, _)| !entries.is_empty());

        (orient, cs_val, px_w, px_h, interop_index, has_gps)
    }

    fn build_synthetic_tiff_raw(le: bool) -> Vec<u8> {
        use crate::meta::exif::{
            TAG_EXPOSURE_TIME, TAG_FOCAL_LENGTH, TAG_F_NUMBER, TAG_ISO, TAG_LENS_MODEL, TAG_MAKE,
            TAG_MAKER_NOTE, TAG_MODEL,
        };
        use crate::meta::test_util::{build_ifd, rational_bytes, u16_bytes, u32_bytes, RawIfdEntry};

        let mut buf = Vec::new();
        buf.extend_from_slice(if le { b"II" } else { b"MM" });
        buf.extend_from_slice(&u16_bytes(0x002A, le));
        let ifd0_pos = buf.len();
        buf.extend_from_slice(&[0u8; 4]);

        // Huge MakerNote (> 80 KiB) that must be stripped.
        let huge_mn = vec![0xAAu8; 80 * 1024];
        let lens = b"NIKKOR Z 105mm f/2.8 VR S\0";
        let exif_off = build_ifd(
            &mut buf,
            &[
                RawIfdEntry {
                    tag: TAG_EXPOSURE_TIME,
                    field_type: 5,
                    count: 1,
                    inline_or_data: rational_bytes(1, 250, le),
                },
                RawIfdEntry {
                    tag: TAG_F_NUMBER,
                    field_type: 5,
                    count: 1,
                    inline_or_data: rational_bytes(56, 10, le),
                },
                RawIfdEntry {
                    tag: TAG_ISO,
                    field_type: 3,
                    count: 1,
                    inline_or_data: u16_bytes(200, le),
                },
                RawIfdEntry {
                    tag: TAG_FOCAL_LENGTH,
                    field_type: 5,
                    count: 1,
                    inline_or_data: rational_bytes(1050, 10, le),
                },
                RawIfdEntry {
                    tag: TAG_MAKER_NOTE,
                    field_type: 7,
                    count: huge_mn.len() as u32,
                    inline_or_data: huge_mn,
                },
                RawIfdEntry {
                    tag: TAG_LENS_MODEL,
                    field_type: 2,
                    count: lens.len() as u32,
                    inline_or_data: lens.to_vec(),
                },
            ],
            0,
            le,
            0,
        );

        let mut gps_lat = rational_bytes(25, 1, le);
        gps_lat.extend_from_slice(&rational_bytes(2, 1, le));
        gps_lat.extend_from_slice(&rational_bytes(30, 1, le));
        let gps_off = build_ifd(
            &mut buf,
            &[
                RawIfdEntry {
                    tag: 0x0001, // GPSLatitudeRef
                    field_type: 2,
                    count: 2,
                    inline_or_data: b"N\0".to_vec(),
                },
                RawIfdEntry {
                    tag: 0x0002, // GPSLatitude
                    field_type: 5,
                    count: 3,
                    inline_or_data: gps_lat,
                },
            ],
            0,
            le,
            0,
        );

        let make = b"NIKON CORPORATION\0";
        let model = b"NIKON Z 8\0";
        let ifd0_off = build_ifd(
            &mut buf,
            &[
                RawIfdEntry {
                    tag: TAG_MAKE,
                    field_type: 2,
                    count: make.len() as u32,
                    inline_or_data: make.to_vec(),
                },
                RawIfdEntry {
                    tag: TAG_MODEL,
                    field_type: 2,
                    count: model.len() as u32,
                    inline_or_data: model.to_vec(),
                },
                RawIfdEntry {
                    tag: TAG_ORIENTATION,
                    field_type: 3,
                    count: 1,
                    inline_or_data: u16_bytes(6, le),
                },
                RawIfdEntry {
                    tag: TAG_EXIF_IFD,
                    field_type: 4,
                    count: 1,
                    inline_or_data: u32_bytes(exif_off, le),
                },
                RawIfdEntry {
                    tag: TAG_GPS_IFD,
                    field_type: 4,
                    count: 1,
                    inline_or_data: u32_bytes(gps_off, le),
                },
            ],
            0,
            le,
            0,
        );

        buf[ifd0_pos..ifd0_pos + 4].copy_from_slice(&u32_bytes(ifd0_off, le));
        buf
    }

    #[test]
    fn build_exif_app1_from_raw_le_and_be_tiff_and_color_spaces() {
        for le in [true, false] {
            let raw = build_synthetic_tiff_raw(le);

            for (cs, exp_cs_tag, exp_interop) in [
                (ColorSpace::Srgb, 1u16, Some("R98")),
                (ColorSpace::AdobeRgb, 65_535u16, Some("R03")),
                (ColorSpace::DisplayP3, 65_535u16, None),
            ] {
                let app1 =
                    build_exif_app1_from_raw(&raw, 2048, 1365, cs).expect("rebuild EXIF APP1");
                let (orient, cs_val, px_w, px_h, interop, has_gps) =
                    inspect_rebuilt_exif_app1(&app1);
                assert_eq!(orient, 1);
                assert_eq!(cs_val, exp_cs_tag);
                assert_eq!((px_w, px_h), (2048, 1365));
                assert_eq!(interop.as_deref(), exp_interop);
                assert!(has_gps);

                let parsed =
                    crate::meta::parse_nikon_metadata(&app1[EXIF_HEADER.len()..]).unwrap();
                assert_eq!(parsed.camera_make.as_deref(), Some("NIKON CORPORATION"));
                assert_eq!(parsed.camera_model.as_deref(), Some("NIKON Z 8"));
                assert_eq!(
                    parsed.lens_model.as_deref(),
                    Some("NIKKOR Z 105mm f/2.8 VR S")
                );
                assert_eq!(parsed.orientation, 1);
                assert_eq!(parsed.iso, Some(200));
                assert_eq!(parsed.exposure_time, Some((1, 250)));
                assert!((parsed.f_number.unwrap() - 5.6).abs() < 1e-4);
                assert!((parsed.focal_length_mm.unwrap() - 105.0).abs() < 1e-4);
            }
        }
    }

    #[test]
    fn build_exif_app1_from_raw_synthetic_cr3_with_gps() {
        use crate::meta::cr3::CANON_META_UUID;
        use crate::meta::exif::{
            TAG_EXPOSURE_TIME, TAG_F_NUMBER, TAG_ISO, TAG_LENS_MODEL, TAG_MAKE, TAG_MODEL,
        };
        use crate::meta::test_util::{build_ifd, rational_bytes, u16_bytes, RawIfdEntry};

        let make_box = |box_type: &[u8; 4], payload: &[u8]| -> Vec<u8> {
            let total = (8 + payload.len()) as u32;
            let mut out = Vec::with_capacity(8 + payload.len());
            out.extend_from_slice(&total.to_be_bytes());
            out.extend_from_slice(box_type);
            out.extend_from_slice(payload);
            out
        };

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
                    inline_or_data: u16_bytes(8, true),
                },
            ],
            0,
            true,
            0,
        );

        let mut cmt2 = b"II\x2A\x00\x08\x00\x00\x00".to_vec();
        let lens = b"RF100mm F2.8 L MACRO IS USM\0".to_vec();
        let _ = build_ifd(
            &mut cmt2,
            &[
                RawIfdEntry {
                    tag: TAG_EXPOSURE_TIME,
                    field_type: 5,
                    count: 1,
                    inline_or_data: rational_bytes(1, 500, true),
                },
                RawIfdEntry {
                    tag: TAG_F_NUMBER,
                    field_type: 5,
                    count: 1,
                    inline_or_data: rational_bytes(28, 10, true),
                },
                RawIfdEntry {
                    tag: TAG_ISO,
                    field_type: 3,
                    count: 1,
                    inline_or_data: u16_bytes(400, true),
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

        let mut cmt4 = b"II\x2A\x00\x08\x00\x00\x00".to_vec();
        let _ = build_ifd(
            &mut cmt4,
            &[RawIfdEntry {
                tag: 0x0001,
                field_type: 2,
                count: 2,
                inline_or_data: b"N\0".to_vec(),
            }],
            0,
            true,
            0,
        );

        let mut meta_uuid_payload = Vec::new();
        meta_uuid_payload.extend_from_slice(&CANON_META_UUID);
        meta_uuid_payload.extend_from_slice(&make_box(b"CMT1", &cmt1));
        meta_uuid_payload.extend_from_slice(&make_box(b"CMT2", &cmt2));
        meta_uuid_payload.extend_from_slice(&make_box(b"CMT4", &cmt4));
        let moov = make_box(b"moov", &make_box(b"uuid", &meta_uuid_payload));
        let mut cr3 = make_box(b"ftyp", b"crx \x00\x00\x00\x01crx isom");
        cr3.extend_from_slice(&moov);

        let app1 =
            build_exif_app1_from_raw(&cr3, 3840, 2560, ColorSpace::AdobeRgb).expect("CR3 EXIF");
        let (orient, cs_val, px_w, px_h, interop, has_gps) = inspect_rebuilt_exif_app1(&app1);
        assert_eq!(orient, 1);
        assert_eq!(cs_val, 65_535);
        assert_eq!((px_w, px_h), (3840, 2560));
        assert_eq!(interop.as_deref(), Some("R03"));
        assert!(has_gps);

        let parsed = crate::meta::parse_nikon_metadata(&app1[EXIF_HEADER.len()..]).unwrap();
        assert_eq!(parsed.camera_make.as_deref(), Some("Canon"));
        assert_eq!(parsed.camera_model.as_deref(), Some("Canon EOS R5"));
        assert_eq!(
            parsed.lens_model.as_deref(),
            Some("RF100mm F2.8 L MACRO IS USM")
        );
        assert_eq!(parsed.iso, Some(400));
        assert_eq!(parsed.exposure_time, Some((1, 500)));
        assert!((parsed.f_number.unwrap() - 2.8).abs() < 1e-4);
    }

    #[test]
    fn build_exif_app1_from_raw_rejects_empty_and_malformed() {
        assert!(build_exif_app1_from_raw(&[], 100, 100, ColorSpace::Srgb).is_none());
        assert!(build_exif_app1_from_raw(b"not a raw", 100, 100, ColorSpace::Srgb).is_none());
        // Valid TIFF header with empty IFD0 and no ExifIFD
        let empty_tiff = b"II\x2A\x00\x08\x00\x00\x00\x00\x00\x00\x00\x00\x00";
        assert!(build_exif_app1_from_raw(empty_tiff, 100, 100, ColorSpace::Srgb).is_none());
    }

    #[test]
    fn build_exif_app1_from_raw_sample_raw_files() {
        let sample_dir = Path::new("/mnt/e/rawpicker/sample_raw");
        if !sample_dir.is_dir() {
            return;
        }
        let samples = [
            "5F1A6868.CR2",
            "DSC01381.ARW",
            "DSC09047.ARW",
            "PB090191.ORF",
            "_BWD1286.NEF",
        ];
        let rgba = gradient_rgba(32, 24);
        for name in samples {
            let path = sample_dir.join(name);
            if !path.is_file() {
                continue;
            }
            let bytes = fs::read(&path).expect("read sample raw");
            let app1 = build_exif_app1_from_raw(&bytes, 2048, 1365, ColorSpace::DisplayP3)
                .unwrap_or_else(|| panic!("build_exif_app1_from_raw returned None for {name}"));
            let (orient, cs_val, px_w, px_h, interop, _) = inspect_rebuilt_exif_app1(&app1);
            assert_eq!(orient, 1, "{name}: orientation");
            assert_eq!(cs_val, 65_535, "{name}: color space");
            assert_eq!((px_w, px_h), (2048, 1365), "{name}: pixel dims");
            assert_eq!(interop, None, "{name}: Display P3 omits InteropIFD");

            let parsed = crate::meta::parse_nikon_metadata(&app1[EXIF_HEADER.len()..])
                .unwrap_or_else(|e| panic!("re-parse EXIF for {name} failed: {e}"));
            assert!(parsed.camera_make.is_some(), "{name}: missing Make");
            assert!(parsed.camera_model.is_some(), "{name}: missing Model");
            assert!(parsed.lens_model.is_some(), "{name}: missing Lens");
            assert!(parsed.iso.is_some(), "{name}: missing ISO");
            assert!(parsed.f_number.is_some(), "{name}: missing FNumber");
            assert!(parsed.exposure_time.is_some(), "{name}: missing ExposureTime");
            assert!(parsed.focal_length_mm.is_some(), "{name}: missing FocalLength");
            assert_eq!(parsed.orientation, 1, "{name}: parsed orientation");

            let jpg = encode_pregraded_rgba_to_jpeg(
                &rgba,
                32,
                24,
                92,
                ColorSpace::DisplayP3,
                true,
                Some(&app1),
            )
            .unwrap_or_else(|e| panic!("encode JPEG with rebuilt EXIF for {name} failed: {e}"));
            assert_eq!(extract_exif_app1_from_jpeg(&jpg), Some(app1));
            assert_eq!(
                extract_icc_profile_from_jpeg(&jpg).as_deref(),
                Some(icc_profile_for_color_space(ColorSpace::DisplayP3))
            );
            let (dw, dh, _) = decode(&jpg);
            assert_eq!((dw, dh), (32, 24));
        }
    }
}
