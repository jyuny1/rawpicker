//! Embedded JPEG preview and thumbnail extraction.

use std::fs::File;
use std::io::{Read, Seek, SeekFrom};
use std::path::Path;

use crate::color::ColorSpace;
use crate::meta::cr3::{extract_cr3_parts, is_cr3, parse_cr3_metadata};
use crate::meta::exif::{TAG_COLOR_SPACE, TAG_MAKER_NOTE};
use crate::meta::nikon::parse_nikon_makernote_color_space;
use crate::meta::olympus::collect_olympus_jpeg_candidates;
use crate::meta::tiff::{
    TiffReader, MAX_IFDS, MAX_SUBIFDS, TAG_COMPRESSION, TAG_EXIF_IFD, TAG_JPEG_INTERCHANGE_FORMAT,
    TAG_JPEG_INTERCHANGE_FORMAT_LENGTH, TAG_ORIENTATION, TAG_STRIP_BYTE_COUNTS, TAG_STRIP_OFFSETS,
    TAG_SUB_IFDS,
};

const THUMB_HEADER_READ_BYTES: usize = 384 * 1024;
const MIN_PREFERRED_THUMB_BYTES: usize = 6_000;
const MAX_THUMB_JPEG_BYTES: usize = 16 * 1024 * 1024;

fn consider_jpeg_candidate<'a>(
    bytes: &'a [u8],
    start: usize,
    len: usize,
    best: &mut Option<&'a [u8]>,
) {
    if len == 0 {
        return;
    }
    let Some(end) = start.checked_add(len) else {
        return;
    };
    let Some(slice) = bytes.get(start..end) else {
        return;
    };
    if slice.len() >= 2 && slice.get(0..2) == Some([0xFF, 0xD8].as_slice()) {
        let is_larger = match *best {
            Some(prev) => slice.len() > prev.len(),
            None => true,
        };
        if is_larger {
            *best = Some(slice);
        }
    }
}

/// Extracts the largest valid embedded JPEG slice (zero-copy) across IFD0, SubIFDs, and NextIFD chains.
pub fn extract_largest_jpeg(nef_bytes: &[u8]) -> Option<&[u8]> {
    if is_cr3(nef_bytes) {
        let parts = extract_cr3_parts(nef_bytes)?;
        let mut best: Option<&[u8]> = None;
        if let Some((start, len)) = parts.prvw {
            consider_jpeg_candidate(nef_bytes, start, len, &mut best);
        }
        if let Some((start, len)) = parts.thmb {
            consider_jpeg_candidate(nef_bytes, start, len, &mut best);
        }
        return best;
    }

    let reader = TiffReader::parse(nef_bytes).ok()?;

    let mut queue: Vec<u32> = Vec::with_capacity(MAX_IFDS);
    let mut visited: Vec<u32> = Vec::with_capacity(MAX_IFDS);
    queue.push(reader.ifd0_offset);

    let mut exif_ifd_offset: Option<u32> = None;
    let mut best: Option<&[u8]> = None;

    while let Some(ifd_offset) = queue.pop() {
        if ifd_offset == 0 || visited.contains(&ifd_offset) {
            continue;
        }
        if visited.len() >= MAX_IFDS {
            break;
        }
        visited.push(ifd_offset);

        let (entries, next_ifd) = match reader.read_ifd(ifd_offset) {
            Ok(res) => res,
            Err(_) => continue,
        };

        let mut jpeg_offset: Option<u32> = None;
        let mut jpeg_len: Option<u32> = None;
        let mut compression: Option<u16> = None;
        let mut strip_offset: Option<u32> = None;
        let mut strip_len: Option<u32> = None;

        for entry in &entries {
            match entry.tag {
                TAG_EXIF_IFD if ifd_offset == reader.ifd0_offset => {
                    exif_ifd_offset = reader.entry_u32(entry);
                }
                TAG_COMPRESSION => {
                    compression = reader.entry_u16(entry);
                }
                TAG_STRIP_OFFSETS if entry.count == 1 => {
                    strip_offset = reader.entry_u32(entry);
                }
                TAG_STRIP_BYTE_COUNTS if entry.count == 1 => {
                    strip_len = reader.entry_u32(entry);
                }
                TAG_JPEG_INTERCHANGE_FORMAT => {
                    jpeg_offset = reader.entry_u32(entry);
                }
                TAG_JPEG_INTERCHANGE_FORMAT_LENGTH => {
                    jpeg_len = reader.entry_u32(entry);
                }
                TAG_SUB_IFDS => {
                    if let Some(sub_offsets) = reader.entry_u32_list(entry, MAX_SUBIFDS) {
                        for sub_off in sub_offsets {
                            if sub_off != 0 && !visited.contains(&sub_off) {
                                queue.push(sub_off);
                            }
                        }
                    }
                }
                _ => {}
            }
        }

        if let (Some(off), Some(len)) = (jpeg_offset, jpeg_len) {
            consider_jpeg_candidate(nef_bytes, off as usize, len as usize, &mut best);
        }
        if ifd_offset == reader.ifd0_offset && compression == Some(6) {
            if let (Some(off), Some(len)) = (strip_offset, strip_len) {
                consider_jpeg_candidate(nef_bytes, off as usize, len as usize, &mut best);
            }
        }

        if next_ifd != 0 && !visited.contains(&next_ifd) {
            queue.push(next_ifd);
        }
    }

    if let Some(exif_off) = exif_ifd_offset {
        if let Ok((exif_entries, _)) = reader.read_ifd(exif_off) {
            for entry in &exif_entries {
                if entry.tag == TAG_MAKER_NOTE {
                    if let Some((mn_off, mn_bytes)) = reader.entry_offset_and_available_bytes(entry)
                    {
                        for (start, len) in
                            collect_olympus_jpeg_candidates(mn_off, mn_bytes, reader.endian)
                        {
                            consider_jpeg_candidate(nef_bytes, start, len, &mut best);
                        }
                    }
                }
            }
        }
    }

    best
}

/// Selects the smallest candidate with `length >= 6_000`, falling back to the largest candidate.
pub fn select_thumbnail_jpeg_candidate(candidates: &[(usize, usize)]) -> Option<(usize, usize)> {
    let preferred = candidates
        .iter()
        .copied()
        .filter(|&(_, len)| len >= MIN_PREFERRED_THUMB_BYTES)
        .min_by_key(|&(_, len)| len);
    if preferred.is_some() {
        return preferred;
    }
    candidates
        .iter()
        .copied()
        .filter(|&(_, len)| len > 0)
        .max_by_key(|&(_, len)| len)
}

fn collect_thumbnail_candidates(
    tiff_bytes: &[u8],
) -> Option<(u16, ColorSpace, Vec<(usize, usize)>)> {
    if is_cr3(tiff_bytes) {
        let parts = extract_cr3_parts(tiff_bytes)?;
        let mut candidates = Vec::new();
        if let Some((start, len)) = parts.prvw {
            if len > 0 {
                candidates.push((start, len));
            }
        }
        if let Some((start, len)) = parts.thmb {
            if len > 0 {
                candidates.push((start, len));
            }
        }
        if candidates.is_empty() {
            return None;
        }
        let meta = parse_cr3_metadata(tiff_bytes).ok();
        let orientation = meta.as_ref().map_or(1, |m| m.orientation);
        let color_space = meta.as_ref().map_or(ColorSpace::Srgb, |m| m.color_space);
        return Some((orientation, color_space, candidates));
    }

    let reader = TiffReader::parse(tiff_bytes).ok()?;
    let mut orientation: u16 = 1;
    let mut exif_ifd_offset: Option<u32> = None;
    let mut candidates: Vec<(usize, usize)> = Vec::new();

    let mut queue: Vec<u32> = Vec::with_capacity(MAX_IFDS);
    let mut visited: Vec<u32> = Vec::with_capacity(MAX_IFDS);
    queue.push(reader.ifd0_offset);

    while let Some(ifd_offset) = queue.pop() {
        if ifd_offset == 0 || visited.contains(&ifd_offset) {
            continue;
        }
        if visited.len() >= MAX_IFDS {
            break;
        }
        visited.push(ifd_offset);

        let (entries, next_ifd) = match reader.read_ifd(ifd_offset) {
            Ok(res) => res,
            Err(_) => continue,
        };

        let mut jpeg_offset: Option<u32> = None;
        let mut jpeg_len: Option<u32> = None;
        let mut compression: Option<u16> = None;
        let mut strip_offset: Option<u32> = None;
        let mut strip_len: Option<u32> = None;

        for entry in &entries {
            match entry.tag {
                TAG_ORIENTATION if ifd_offset == reader.ifd0_offset => {
                    if let Some(orient) = reader.entry_u16(entry) {
                        orientation = orient;
                    }
                }
                TAG_EXIF_IFD if ifd_offset == reader.ifd0_offset => {
                    exif_ifd_offset = reader.entry_u32(entry);
                }
                TAG_COMPRESSION => {
                    compression = reader.entry_u16(entry);
                }
                TAG_STRIP_OFFSETS if entry.count == 1 => {
                    strip_offset = reader.entry_u32(entry);
                }
                TAG_STRIP_BYTE_COUNTS if entry.count == 1 => {
                    strip_len = reader.entry_u32(entry);
                }
                TAG_JPEG_INTERCHANGE_FORMAT => {
                    jpeg_offset = reader.entry_u32(entry);
                }
                TAG_JPEG_INTERCHANGE_FORMAT_LENGTH => {
                    jpeg_len = reader.entry_u32(entry);
                }
                TAG_SUB_IFDS => {
                    if let Some(sub_offsets) = reader.entry_u32_list(entry, MAX_SUBIFDS) {
                        for sub_off in sub_offsets {
                            if sub_off != 0 && !visited.contains(&sub_off) {
                                queue.push(sub_off);
                            }
                        }
                    }
                }
                _ => {}
            }
        }

        if let (Some(off), Some(len)) = (jpeg_offset, jpeg_len) {
            if len > 0 {
                candidates.push((off as usize, len as usize));
            }
        }
        if ifd_offset == reader.ifd0_offset && compression == Some(6) {
            if let (Some(off), Some(len)) = (strip_offset, strip_len) {
                if len > 0 {
                    candidates.push((off as usize, len as usize));
                }
            }
        }

        if next_ifd != 0 && !visited.contains(&next_ifd) {
            queue.push(next_ifd);
        }
    }

    let mut mn_color_space: Option<ColorSpace> = None;
    let mut exif_color_space: Option<ColorSpace> = None;
    if let Some(exif_off) = exif_ifd_offset {
        if let Ok((exif_entries, _)) = reader.read_ifd(exif_off) {
            for entry in &exif_entries {
                match entry.tag {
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
                        if let Some((mn_off, mn_bytes)) =
                            reader.entry_offset_and_available_bytes(entry)
                        {
                            mn_color_space = parse_nikon_makernote_color_space(mn_bytes);
                            candidates.extend(collect_olympus_jpeg_candidates(
                                mn_off,
                                mn_bytes,
                                reader.endian,
                            ));
                        }
                    }
                    _ => {}
                }
            }
        }
    }

    if candidates.is_empty() {
        return None;
    }

    let color_space = mn_color_space.or(exif_color_space).unwrap_or(ColorSpace::Srgb);
    Some((orientation, color_space, candidates))
}

/// Extracts a thumbnail JPEG slice, EXIF orientation, and ColorSpace from an in-memory TIFF/NEF buffer.
pub fn extract_thumbnail_jpeg_from_bytes(bytes: &[u8]) -> Option<(&[u8], u16, ColorSpace)> {
    let (orientation, color_space, candidates) = collect_thumbnail_candidates(bytes)?;
    let valid_candidates: Vec<(usize, usize)> = candidates
        .into_iter()
        .filter(|&(off, len)| {
            if len == 0 || len > MAX_THUMB_JPEG_BYTES {
                return false;
            }
            let Some(end) = off.checked_add(len) else {
                return false;
            };
            let Some(slice) = bytes.get(off..end) else {
                return false;
            };
            slice.len() >= 2 && slice.get(0..2) == Some([0xFF, 0xD8].as_slice())
        })
        .collect();
    let (off, len) = select_thumbnail_jpeg_candidate(&valid_candidates)?;
    let end = off.checked_add(len)?;
    let slice = bytes.get(off..end)?;
    Some((slice, orientation, color_space))
}

fn read_header_prefix(file: &mut File, max_bytes: usize) -> std::io::Result<Vec<u8>> {
    let initial_cap = file
        .metadata()
        .map(|m| (m.len() as usize).min(max_bytes))
        .unwrap_or(max_bytes);
    let mut buf = Vec::with_capacity(initial_cap);
    let mut chunk = [0u8; 32 * 1024];
    while buf.len() < max_bytes {
        let to_read = (max_bytes - buf.len()).min(chunk.len());
        match file.read(&mut chunk[..to_read]) {
            Ok(0) => break,
            Ok(n) => buf.extend_from_slice(&chunk[..n]),
            Err(e) if e.kind() == std::io::ErrorKind::Interrupted => continue,
            Err(e) => return Err(e),
        }
    }
    Ok(buf)
}

/// Thumbnail JPEG bytes together with orientation, color space, and optional EXIF summary.
#[derive(Debug, Clone, PartialEq)]
pub struct ThumbnailWithMeta {
    pub jpeg_bytes: Vec<u8>,
    pub orientation: u16,
    pub color_space: ColorSpace,
    pub exif: Option<crate::meta::NikonExifSummary>,
}

fn extract_thumbnail_from_open_file(
    file: &mut File,
    header_buf: &[u8],
) -> Option<(Vec<u8>, u16, ColorSpace)> {
    let (orientation, color_space, candidates) = collect_thumbnail_candidates(header_buf)?;
    let (offset, length) = select_thumbnail_jpeg_candidate(&candidates)?;
    if length == 0 || length > MAX_THUMB_JPEG_BYTES {
        return None;
    }

    if let Some(end) = offset.checked_add(length) {
        if end <= header_buf.len() {
            let slice = header_buf.get(offset..end)?;
            if slice.len() >= 2 && slice.get(0..2) == Some([0xFF, 0xD8].as_slice()) {
                return Some((slice.to_vec(), orientation, color_space));
            }
            return None;
        }
    }

    file.seek(SeekFrom::Start(offset as u64)).ok()?;
    let mut buf = vec![0u8; length];
    file.read_exact(&mut buf).ok()?;
    if buf.len() >= 2 && buf.get(0..2) == Some([0xFF, 0xD8].as_slice()) {
        Some((buf, orientation, color_space))
    } else {
        None
    }
}

/// Fast header-only thumbnail JPEG extractor reading at most 384 KB unless a seek is required.
pub fn extract_thumbnail_jpeg_from_file(path: &Path) -> Option<(Vec<u8>, u16, ColorSpace)> {
    let mut file = File::open(path).ok()?;
    let header_buf = read_header_prefix(&mut file, THUMB_HEADER_READ_BYTES).ok()?;
    extract_thumbnail_from_open_file(&mut file, &header_buf)
}

/// Extracts the thumbnail JPEG and Nikon EXIF metadata from a single 384 KB header read.
///
/// Only seeks past the 384 KB header buffer if the selected thumbnail JPEG lies beyond it.
pub fn extract_thumbnail_and_metadata_from_file(path: &Path) -> Option<ThumbnailWithMeta> {
    let mut file = File::open(path).ok()?;
    let header_buf = read_header_prefix(&mut file, THUMB_HEADER_READ_BYTES).ok()?;
    let (jpeg_bytes, orientation, color_space) =
        extract_thumbnail_from_open_file(&mut file, &header_buf)?;
    let exif = crate::meta::parse_nikon_metadata(&header_buf).ok();
    Some(ThumbnailWithMeta {
        jpeg_bytes,
        orientation,
        color_space,
        exif,
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::meta::test_util::{
        build_af_info2_v0400, build_ifd, build_synthetic_nef, u16_bytes, u32_bytes, RawIfdEntry,
    };

    #[test]
    fn test_select_thumbnail_prefers_preview_over_jpg_from_raw_and_orientation() {
        let candidates = vec![
            (1_000, 4_096),          // tiny 4 KB icon (< 8192)
            (101_000, 134 * 1024),   // 134 KB PreviewImage
            (500_000, 1_950 * 1024), // 1.95 MB JpgFromRaw
        ];
        assert_eq!(
            select_thumbnail_jpeg_candidate(&candidates),
            Some((101_000, 134 * 1024))
        );

        // Fallback to largest when all candidates are < 8192
        let small_only = vec![(100, 1_024), (2_000, 4_096)];
        assert_eq!(
            select_thumbnail_jpeg_candidate(&small_only),
            Some((2_000, 4_096))
        );
        assert_eq!(select_thumbnail_jpeg_candidate(&[(100, 0)]), None);

        // Build synthetic NEF with 134 KB PreviewImage, 1.95 MB JpgFromRaw, and orientation 6
        let af_info2 = build_af_info2_v0400(true, 207, 8256, 5504, 4142, 2763, 418, 418, 1);
        let mut preview_jpeg = vec![0xFF, 0xD8, 0xFF, 0xE0];
        preview_jpeg.resize(134 * 1024, 0x5A);
        let mut full_jpeg = vec![0xFF, 0xD8, 0xFF, 0xE1];
        full_jpeg.resize(1_950 * 1024, 0xAA);

        let nef = build_synthetic_nef(
            true,
            true,
            b"AF-C  ",
            &af_info2,
            &preview_jpeg,
            &full_jpeg,
        );
        // Verify extract_thumbnail_jpeg_from_bytes picks preview_jpeg over full_jpeg.
        let (thumb, orient, cs) =
            extract_thumbnail_jpeg_from_bytes(&nef).expect("thumbnail extracted");
        assert_eq!(thumb.len(), 134 * 1024);
        assert_eq!(thumb, preview_jpeg.as_slice());
        assert_eq!(orient, 1);
        assert_eq!(cs, ColorSpace::Srgb);

        // Also test orientation = 6 explicitly
        let mut tiff = Vec::new();
        tiff.extend_from_slice(b"II");
        tiff.extend_from_slice(&u16_bytes(0x002A, true));
        let ifd0_ptr = tiff.len();
        tiff.extend_from_slice(&[0u8; 4]);
        let p_off = tiff.len() as u32;
        tiff.extend_from_slice(&preview_jpeg);
        let f_off = tiff.len() as u32;
        tiff.extend_from_slice(&full_jpeg);

        let s1 = build_ifd(
            &mut tiff,
            &[
                RawIfdEntry {
                    tag: TAG_JPEG_INTERCHANGE_FORMAT,
                    field_type: 4,
                    count: 1,
                    inline_or_data: u32_bytes(p_off, true),
                },
                RawIfdEntry {
                    tag: TAG_JPEG_INTERCHANGE_FORMAT_LENGTH,
                    field_type: 4,
                    count: 1,
                    inline_or_data: u32_bytes(preview_jpeg.len() as u32, true),
                },
            ],
            0,
            true,
            0,
        );
        let s2 = build_ifd(
            &mut tiff,
            &[
                RawIfdEntry {
                    tag: TAG_JPEG_INTERCHANGE_FORMAT,
                    field_type: 4,
                    count: 1,
                    inline_or_data: u32_bytes(f_off, true),
                },
                RawIfdEntry {
                    tag: TAG_JPEG_INTERCHANGE_FORMAT_LENGTH,
                    field_type: 4,
                    count: 1,
                    inline_or_data: u32_bytes(full_jpeg.len() as u32, true),
                },
            ],
            0,
            true,
            0,
        );
        let mut sub_ptrs = u32_bytes(s1, true);
        sub_ptrs.extend_from_slice(&u32_bytes(s2, true));
        let ifd0_off = build_ifd(
            &mut tiff,
            &[
                RawIfdEntry {
                    tag: TAG_ORIENTATION,
                    field_type: 3,
                    count: 1,
                    inline_or_data: u16_bytes(6, true),
                },
                RawIfdEntry {
                    tag: TAG_SUB_IFDS,
                    field_type: 4,
                    count: 2,
                    inline_or_data: sub_ptrs,
                },
            ],
            0,
            true,
            0,
        );
        tiff[ifd0_ptr..ifd0_ptr + 4].copy_from_slice(&u32_bytes(ifd0_off, true));

        let (thumb6, orient6, cs6) =
            extract_thumbnail_jpeg_from_bytes(&tiff).expect("oriented thumbnail extracted");
        assert_eq!(thumb6.len(), 134 * 1024);
        assert_eq!(orient6, 6);
        assert_eq!(cs6, ColorSpace::Srgb);
    }

    #[test]
    fn test_extract_thumbnail_and_metadata_from_file() {
        let af_info2 = build_af_info2_v0400(true, 207, 8256, 5504, 4142, 2763, 418, 418, 1);
        let mut preview_jpeg = vec![0xFF, 0xD8, 0xFF, 0xE0];
        preview_jpeg.resize(24 * 1024, 0x5A);
        let mut full_jpeg = vec![0xFF, 0xD8, 0xFF, 0xE1];
        full_jpeg.resize(64 * 1024, 0xAA);

        let nef = build_synthetic_nef(
            true,
            true,
            b"AF-C  ",
            &af_info2,
            &preview_jpeg,
            &full_jpeg,
        );
        let unique = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .map(|d| d.as_nanos())
            .unwrap_or(0);
        let tmp_path = std::env::temp_dir().join(format!("rawpicker_meta_thumb_{unique}.nef"));
        std::fs::write(&tmp_path, &nef).expect("write temp nef");

        let result =
            extract_thumbnail_and_metadata_from_file(&tmp_path).expect("thumb + meta extracted");
        let _ = std::fs::remove_file(&tmp_path);

        assert_eq!(result.jpeg_bytes, preview_jpeg);
        assert_eq!(result.orientation, 1);
        assert_eq!(result.color_space, ColorSpace::Srgb);
        let exif = result.exif.expect("exif parsed from header buffer");
        assert_eq!(exif.iso, Some(640));
        assert_eq!(exif.focal_length_mm, Some(400.0));
    }

    fn build_synthetic_olympus_orf(
        thumb_jpeg: &[u8],
        preview_jpeg: &[u8],
        preview_valid: bool,
        padding_before_preview: usize,
    ) -> Vec<u8> {
        use crate::meta::exif::{TAG_MAKE, TAG_MODEL};

        let mut orf = Vec::new();
        orf.extend_from_slice(b"II");
        orf.extend_from_slice(&u16_bytes(0x002A, true));
        let ifd0_ptr = orf.len();
        orf.extend_from_slice(&[0u8; 4]);

        // Place ExifIFD first with placeholder MakerNote entry (4th entry, idx 3)
        let exif_ifd_off = build_ifd(
            &mut orf,
            &[
                RawIfdEntry {
                    tag: TAG_COLOR_SPACE,
                    field_type: 3,
                    count: 1,
                    inline_or_data: u16_bytes(1, true),
                },
                RawIfdEntry {
                    tag: TAG_MAKER_NOTE,
                    field_type: 7,
                    count: 8,
                    inline_or_data: vec![0u8; 8],
                },
            ],
            0,
            true,
            0,
        ) as usize;
        let mn_entry_off = exif_ifd_off + 2 + 12; // 2nd entry in ExifIFD

        let ifd0_off = build_ifd(
            &mut orf,
            &[
                RawIfdEntry {
                    tag: TAG_MAKE,
                    field_type: 2,
                    count: b"OM Digital Solutions\0".len() as u32,
                    inline_or_data: b"OM Digital Solutions\0".to_vec(),
                },
                RawIfdEntry {
                    tag: TAG_MODEL,
                    field_type: 2,
                    count: b"OM-1\0".len() as u32,
                    inline_or_data: b"OM-1\0".to_vec(),
                },
                RawIfdEntry {
                    tag: TAG_ORIENTATION,
                    field_type: 3,
                    count: 1,
                    inline_or_data: u16_bytes(1, true),
                },
                RawIfdEntry {
                    tag: TAG_EXIF_IFD,
                    field_type: 4,
                    count: 1,
                    inline_or_data: u32_bytes(exif_ifd_off as u32, true),
                },
            ],
            0,
            true,
            0,
        );
        orf[ifd0_ptr..ifd0_ptr + 4].copy_from_slice(&u32_bytes(ifd0_off, true));

        // Build Olympus OM SYSTEM MakerNote ("OM SYSTEM\0\0\0II\x04\x00" = 16 bytes, IFD at +16)
        let mn_start = orf.len();
        orf.extend_from_slice(b"OM SYSTEM\0\0\0II\x04\x00");
        let top_ifd_start = orf.len();
        // Top MakerNote IFD has 2 entries (2 + 2*12 + 4 = 30 bytes) + thumb_jpeg payload.
        let cs_ifd_rel = (top_ifd_start - mn_start) + 2 + 2 * 12 + 4 + thumb_jpeg.len();
        let _ = build_ifd(
            &mut orf,
            &[
                RawIfdEntry {
                    tag: 0x0100, // ThumbnailImage
                    field_type: 7,
                    count: thumb_jpeg.len() as u32,
                    inline_or_data: thumb_jpeg.to_vec(),
                },
                RawIfdEntry {
                    tag: 0x2020, // CameraSettingsIFD
                    field_type: 13,
                    count: 1,
                    inline_or_data: u32_bytes(cs_ifd_rel as u32, true),
                },
            ],
            0,
            true,
            mn_start,
        );
        assert_eq!(orf.len() - mn_start, cs_ifd_rel);

        let cs_ifd_abs = orf.len();
        let _ = build_ifd(
            &mut orf,
            &[
                RawIfdEntry {
                    tag: 0x0100, // PreviewImageValid
                    field_type: 4,
                    count: 1,
                    inline_or_data: u32_bytes(u32::from(preview_valid), true),
                },
                RawIfdEntry {
                    tag: 0x0101, // PreviewImageStart (patched below)
                    field_type: 4,
                    count: 1,
                    inline_or_data: u32_bytes(0, true),
                },
                RawIfdEntry {
                    tag: 0x0102, // PreviewImageLength
                    field_type: 4,
                    count: 1,
                    inline_or_data: u32_bytes(preview_jpeg.len() as u32, true),
                },
                RawIfdEntry {
                    tag: 0x0301, // FocusMode = 0 (AF-S)
                    field_type: 3,
                    count: 1,
                    inline_or_data: u16_bytes(0, true),
                },
            ],
            0,
            true,
            mn_start,
        );

        // Optionally pad past 384 KB header prefix before writing PreviewImage
        if padding_before_preview > 0 {
            orf.resize(orf.len() + padding_before_preview, 0);
        }
        let preview_abs = orf.len();
        orf.extend_from_slice(preview_jpeg);

        // Patch CameraSettingsIFD 2nd entry (PreviewImageStart) value
        let preview_start_val_off = cs_ifd_abs + 2 + 12 + 8;
        let preview_rel = (preview_abs - mn_start) as u32;
        orf[preview_start_val_off..preview_start_val_off + 4]
            .copy_from_slice(&u32_bytes(preview_rel, true));

        // Patch ExifIFD MakerNote count (full span including preview) & offset
        let mn_span = (orf.len() - mn_start) as u32;
        orf[mn_entry_off + 4..mn_entry_off + 8].copy_from_slice(&u32_bytes(mn_span, true));
        orf[mn_entry_off + 8..mn_entry_off + 12]
            .copy_from_slice(&u32_bytes(mn_start as u32, true));

        orf
    }

    #[test]
    fn test_olympus_orf_preview_and_thumbnail() {
        use crate::meta::FocusMode;
        use crate::meta::Vendor;

        let mut thumb_jpeg = vec![0xFF, 0xD8, 0xFF, 0xE0];
        thumb_jpeg.resize(4 * 1024, 0x11);
        let mut preview_jpeg = vec![0xFF, 0xD8, 0xFF, 0xE1];
        preview_jpeg.resize(32 * 1024, 0x22);

        // 1 & 2. In-memory buffer: prefers PreviewImage (>= 8 KB) over ThumbnailImage
        let orf_small = build_synthetic_olympus_orf(&thumb_jpeg, &preview_jpeg, true, 0);
        assert_eq!(extract_largest_jpeg(&orf_small), Some(preview_jpeg.as_slice()));
        let (thumb, orient, cs) =
            extract_thumbnail_jpeg_from_bytes(&orf_small).expect("olympus thumb from bytes");
        assert_eq!(thumb, preview_jpeg.as_slice());
        assert_eq!(orient, 1);
        assert_eq!(cs, ColorSpace::Srgb);

        // 3. File where MakerNote declared count > 384 KB and PreviewImage lies past 384 KB
        let orf_large =
            build_synthetic_olympus_orf(&thumb_jpeg, &preview_jpeg, true, 400 * 1024);
        assert!(orf_large.len() > THUMB_HEADER_READ_BYTES);
        let unique = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .map(|d| d.as_nanos())
            .unwrap_or(0);
        let tmp_path = std::env::temp_dir().join(format!("rawpicker_oly_thumb_{unique}.orf"));
        std::fs::write(&tmp_path, &orf_large).expect("write temp orf");
        let twm = extract_thumbnail_and_metadata_from_file(&tmp_path)
            .expect("olympus thumb + meta past 384KB");
        let _ = std::fs::remove_file(&tmp_path);

        assert_eq!(twm.jpeg_bytes, preview_jpeg);
        assert_eq!(twm.orientation, 1);
        assert_eq!(twm.color_space, ColorSpace::Srgb);
        let exif = twm.exif.expect("olympus exif from header prefix");
        assert_eq!(exif.vendor, Vendor::Olympus);
        assert_eq!(exif.focus_mode, FocusMode::AfS);

        // 4. PreviewImageValid == 0 skips PreviewImage and falls back to ThumbnailImage
        let orf_invalid = build_synthetic_olympus_orf(&thumb_jpeg, &preview_jpeg, false, 0);
        assert_eq!(extract_largest_jpeg(&orf_invalid), Some(thumb_jpeg.as_slice()));
        let (fallback_thumb, _, _) =
            extract_thumbnail_jpeg_from_bytes(&orf_invalid).expect("fallback to ThumbnailImage");
        assert_eq!(fallback_thumb, thumb_jpeg.as_slice());
    }

    #[test]
    #[ignore = "requires /mnt/e/rawpicker/sample_raw local files"]
    fn verify_olympus_orf_preview_and_thumbnail() {
        use crate::meta::Vendor;
        use zune_jpeg::zune_core::bytestream::ZCursor;
        use zune_jpeg::JpegDecoder;

        let path = Path::new("/mnt/e/rawpicker/sample_raw/PB090191.ORF");
        if !path.exists() {
            return;
        }
        let bytes = std::fs::read(path).expect("read PB090191.ORF");
        let largest = extract_largest_jpeg(&bytes).expect("extract_largest_jpeg on PB090191.ORF");
        assert_eq!(largest.len(), 1_048_568);
        let mut dec = JpegDecoder::new(ZCursor::new(largest));
        dec.decode().expect("decode PB090191.ORF PreviewImage JPEG");
        assert_eq!(dec.dimensions(), Some((3200, 2400)));

        let twm = extract_thumbnail_and_metadata_from_file(path)
            .expect("extract_thumbnail_and_metadata_from_file on PB090191.ORF");
        assert_eq!(twm.jpeg_bytes.len(), 6_744);
        let mut thumb_dec = JpegDecoder::new(ZCursor::new(&twm.jpeg_bytes));
        thumb_dec
            .decode()
            .expect("decode PB090191.ORF ThumbnailImage JPEG");
        let exif = twm.exif.expect("exif on PB090191.ORF");
        assert_eq!(exif.vendor, Vendor::Olympus);
        assert_eq!(exif.camera_model.as_deref(), Some("OM-1"));
        assert!(exif.focus_distance_m.is_some());
    }

    #[test]
    fn test_cr2_largest_preview_and_fast_thumbnail() {
        let mut cr2_preview = vec![0xFF, 0xD8, 0xFF, 0xE0];
        cr2_preview.resize(32 * 1024, 0x77);
        let mut ifd1_thumb = vec![0xFF, 0xD8, 0xFF, 0xE1];
        ifd1_thumb.resize(14 * 1024, 0x88);

        let mut cr2 = b"II\x2A\x00\x00\x00\x00\x00".to_vec();
        let p_off = cr2.len() as u32;
        cr2.extend_from_slice(&cr2_preview);
        let t_off = cr2.len() as u32;
        cr2.extend_from_slice(&ifd1_thumb);

        let ifd1_off = build_ifd(
            &mut cr2,
            &[
                RawIfdEntry {
                    tag: TAG_JPEG_INTERCHANGE_FORMAT,
                    field_type: 4,
                    count: 1,
                    inline_or_data: u32_bytes(t_off, true),
                },
                RawIfdEntry {
                    tag: TAG_JPEG_INTERCHANGE_FORMAT_LENGTH,
                    field_type: 4,
                    count: 1,
                    inline_or_data: u32_bytes(ifd1_thumb.len() as u32, true),
                },
            ],
            0,
            true,
            0,
        );
        let ifd0_off = build_ifd(
            &mut cr2,
            &[
                RawIfdEntry {
                    tag: TAG_COMPRESSION,
                    field_type: 3,
                    count: 1,
                    inline_or_data: u16_bytes(6, true),
                },
                RawIfdEntry {
                    tag: TAG_STRIP_OFFSETS,
                    field_type: 4,
                    count: 1,
                    inline_or_data: u32_bytes(p_off, true),
                },
                RawIfdEntry {
                    tag: TAG_STRIP_BYTE_COUNTS,
                    field_type: 4,
                    count: 1,
                    inline_or_data: u32_bytes(cr2_preview.len() as u32, true),
                },
            ],
            ifd1_off,
            true,
            0,
        );
        cr2[4..8].copy_from_slice(&u32_bytes(ifd0_off, true));

        assert_eq!(extract_largest_jpeg(&cr2), Some(cr2_preview.as_slice()));
        let (thumb, _, _) =
            extract_thumbnail_jpeg_from_bytes(&cr2).expect("cr2 fast thumbnail extracted");
        assert_eq!(thumb, ifd1_thumb.as_slice());
    }

    #[test]
    #[ignore = "requires /mnt/e/rawpicker/sample_raw local files"]
    fn verify_canon_cr2_preview_and_thumbnail() {
        use crate::meta::Vendor;
        use zune_jpeg::zune_core::bytestream::ZCursor;
        use zune_jpeg::JpegDecoder;

        let path = Path::new("/mnt/e/rawpicker/sample_raw/5F1A6868.CR2");
        if !path.exists() {
            return;
        }
        let bytes = std::fs::read(path).expect("read 5F1A6868.CR2");
        let largest = extract_largest_jpeg(&bytes).expect("extract_largest_jpeg on 5F1A6868.CR2");
        assert_eq!(largest.len(), 3_513_923);

        let twm = extract_thumbnail_and_metadata_from_file(path)
            .expect("extract_thumbnail_and_metadata_from_file on 5F1A6868.CR2");
        assert_eq!(twm.jpeg_bytes.len(), 14_308);
        let mut thumb_dec = JpegDecoder::new(ZCursor::new(&twm.jpeg_bytes));
        thumb_dec
            .decode()
            .expect("decode 5F1A6868.CR2 Thumbnail JPEG");
        let exif = twm.exif.expect("exif on 5F1A6868.CR2");
        assert_eq!(exif.vendor, Vendor::Canon);
    }
}
