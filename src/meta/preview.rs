//! Embedded JPEG preview and thumbnail extraction.

use std::fs::File;
use std::io::{Read, Seek, SeekFrom};
use std::path::Path;

use crate::color::ColorSpace;
use crate::meta::exif::{TAG_COLOR_SPACE, TAG_MAKER_NOTE};
use crate::meta::nikon::parse_nikon_makernote_color_space;
use crate::meta::tiff::{
    TiffReader, MAX_IFDS, MAX_SUBIFDS, TAG_EXIF_IFD, TAG_JPEG_INTERCHANGE_FORMAT,
    TAG_JPEG_INTERCHANGE_FORMAT_LENGTH, TAG_ORIENTATION, TAG_SUB_IFDS,
};

const THUMB_HEADER_READ_BYTES: usize = 384 * 1024;
const MIN_PREFERRED_THUMB_BYTES: usize = 8_192;
const MAX_THUMB_JPEG_BYTES: usize = 16 * 1024 * 1024;

/// Extracts the largest valid embedded JPEG slice (zero-copy) across IFD0, SubIFDs, and NextIFD chains.
pub fn extract_largest_jpeg(nef_bytes: &[u8]) -> Option<&[u8]> {
    let reader = TiffReader::parse(nef_bytes).ok()?;

    let mut queue: Vec<u32> = Vec::with_capacity(MAX_IFDS);
    let mut visited: Vec<u32> = Vec::with_capacity(MAX_IFDS);
    queue.push(reader.ifd0_offset);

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

        for entry in &entries {
            match entry.tag {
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
                let start = off as usize;
                if let Some(end) = start.checked_add(len as usize) {
                    if let Some(slice) = nef_bytes.get(start..end) {
                        if slice.len() >= 2 && slice.get(0..2) == Some([0xFF, 0xD8].as_slice()) {
                            let is_larger = match best {
                                Some(prev) => slice.len() > prev.len(),
                                None => true,
                            };
                            if is_larger {
                                best = Some(slice);
                            }
                        }
                    }
                }
            }
        }

        if next_ifd != 0 && !visited.contains(&next_ifd) {
            queue.push(next_ifd);
        }
    }

    best
}

/// Selects the smallest candidate with `length >= 8_192`, falling back to the largest candidate.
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

        if next_ifd != 0 && !visited.contains(&next_ifd) {
            queue.push(next_ifd);
        }
    }

    if candidates.is_empty() {
        return None;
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
                        if let Some(mn_bytes) = reader.entry_bytes(entry) {
                            mn_color_space = parse_nikon_makernote_color_space(mn_bytes);
                        }
                    }
                    _ => {}
                }
            }
        }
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
}
