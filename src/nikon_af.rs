//! Pure-Rust Nikon Z8 NEF metadata, AFInfo2 MakerNote, and embedded JPEG extractor.

use std::fmt;
use std::fs::File;
use std::io::{Read, Seek, SeekFrom};
use std::path::Path;

use crate::color::ColorSpace;

const MAX_IFDS: usize = 16;
const MAX_IFD_ENTRIES: usize = 512;
const MAX_SUBIFDS: usize = 32;
const THUMB_HEADER_READ_BYTES: usize = 384 * 1024;
const MIN_PREFERRED_THUMB_BYTES: usize = 8_192;
const MAX_THUMB_JPEG_BYTES: usize = 16 * 1024 * 1024;

const TAG_ORIENTATION: u16 = 0x0112;
const TAG_SUB_IFDS: u16 = 0x014A;
const TAG_JPEG_INTERCHANGE_FORMAT: u16 = 0x0201;
const TAG_JPEG_INTERCHANGE_FORMAT_LENGTH: u16 = 0x0202;
const TAG_EXIF_IFD: u16 = 0x8769;

const TAG_EXPOSURE_TIME: u16 = 0x829A;
const TAG_F_NUMBER: u16 = 0x829D;
const TAG_ISO: u16 = 0x8827;
const TAG_FOCAL_LENGTH: u16 = 0x920A;
const TAG_MAKER_NOTE: u16 = 0x927C;
const TAG_COLOR_SPACE: u16 = 0xA001;
const TAG_LENS_MODEL: u16 = 0xA434;

const TAG_MN_FOCUS_MODE: u16 = 0x0007;
const TAG_MN_COLOR_SPACE: u16 = 0x001E;
const TAG_MN_PICTURE_CONTROL_DATA: u16 = 0x0023;
const TAG_MN_AF_INFO_2: u16 = 0x00B7;

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum FocusMode {
    AfS,
    AfC,
    Manual,
    Unknown(String),
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum AfAreaMode {
    Single,
    Pinpoint,
    DynamicS,
    DynamicM,
    DynamicL,
    WideS,
    WideL,
    WideCustom,
    AutoArea,
    Tracking3D,
    Unknown(u8),
}

impl AfAreaMode {
    pub fn from_code(code: u8) -> Self {
        match code {
            0 | 193 => Self::Single,
            194 => Self::Pinpoint,
            1 | 199 => Self::DynamicS,
            200 => Self::DynamicM,
            201 => Self::DynamicL,
            195 => Self::WideS,
            196 => Self::WideL,
            208 => Self::WideCustom,
            2 | 197 => Self::AutoArea,
            3 | 207 => Self::Tracking3D,
            other => Self::Unknown(other),
        }
    }

    pub fn display_label(&self) -> &'static str {
        match self {
            Self::Single => "Single-point AF",
            Self::Pinpoint => "Pinpoint AF",
            Self::DynamicS => "Dynamic-area AF (S)",
            Self::DynamicM => "Dynamic-area AF (M)",
            Self::DynamicL => "Dynamic-area AF (L)",
            Self::WideS => "Wide-area AF (S)",
            Self::WideL => "Wide-area AF (L)",
            Self::WideCustom => "Wide-area AF (C1/C2)",
            Self::AutoArea => "Auto-area AF",
            Self::Tracking3D => "3D-tracking",
            Self::Unknown(_) => "Unknown",
        }
    }
}

impl fmt::Display for AfAreaMode {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Unknown(code) => write!(f, "Unknown ({code})"),
            _ => f.write_str(self.display_label()),
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum FocusResult {
    Focus,
    OutOfFocus,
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
    pub focus_mode: FocusMode,
    pub af_area_mode: Option<AfAreaMode>,
    pub af_box: Option<AfBox>,
    pub focus_result: FocusResult,
    pub orientation: u16,
    pub f_number: Option<f64>,
    pub exposure_time: Option<(u32, u32)>,
    pub iso: Option<u32>,
    pub focal_length_mm: Option<f64>,
    pub lens_model: Option<String>,
    pub color_space: ColorSpace,
    pub picture_control_name: Option<String>,
    pub picture_control_base: Option<String>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Endian {
    Little,
    Big,
}

impl Endian {
    fn read_u16(self, bytes: &[u8]) -> Option<u16> {
        let b: [u8; 2] = bytes.get(0..2)?.try_into().ok()?;
        Some(match self {
            Self::Little => u16::from_le_bytes(b),
            Self::Big => u16::from_be_bytes(b),
        })
    }

    fn read_u32(self, bytes: &[u8]) -> Option<u32> {
        let b: [u8; 4] = bytes.get(0..4)?.try_into().ok()?;
        Some(match self {
            Self::Little => u32::from_le_bytes(b),
            Self::Big => u32::from_be_bytes(b),
        })
    }
}

struct TiffReader<'a> {
    data: &'a [u8],
    endian: Endian,
    ifd0_offset: u32,
}

struct IfdEntry<'a> {
    tag: u16,
    field_type: u16,
    count: u32,
    value_or_offset: &'a [u8],
}

impl<'a> TiffReader<'a> {
    fn parse(data: &'a [u8]) -> Result<Self, String> {
        let header = data
            .get(0..8)
            .ok_or_else(|| "TIFF buffer too short for 8-byte header".to_string())?;
        let endian = match header.get(0..2) {
            Some(b"II") => Endian::Little,
            Some(b"MM") => Endian::Big,
            _ => return Err("Invalid TIFF byte-order marker".to_string()),
        };
        let magic = endian
            .read_u16(header.get(2..4).unwrap_or(&[]))
            .ok_or_else(|| "Failed to read TIFF magic".to_string())?;
        if magic != 0x002A {
            return Err(format!("Invalid TIFF magic: 0x{magic:04X}"));
        }
        let ifd0_offset = endian
            .read_u32(header.get(4..8).unwrap_or(&[]))
            .ok_or_else(|| "Failed to read IFD0 offset".to_string())?;

        Ok(Self {
            data,
            endian,
            ifd0_offset,
        })
    }

    fn read_ifd(&self, offset: u32) -> Result<(Vec<IfdEntry<'a>>, u32), String> {
        let base = offset as usize;
        let count_bytes = self
            .data
            .get(base..base.saturating_add(2))
            .ok_or_else(|| format!("IFD offset {offset} out of bounds"))?;
        let count = self
            .endian
            .read_u16(count_bytes)
            .ok_or_else(|| "Failed to read IFD entry count".to_string())? as usize;
        if count > MAX_IFD_ENTRIES {
            return Err(format!(
                "IFD entry count {count} exceeds limit {MAX_IFD_ENTRIES}"
            ));
        }

        let entries_start = base
            .checked_add(2)
            .ok_or_else(|| "IFD offset overflow".to_string())?;
        let entries_bytes_len = count
            .checked_mul(12)
            .ok_or_else(|| "IFD entries size overflow".to_string())?;
        let entries_end = entries_start
            .checked_add(entries_bytes_len)
            .ok_or_else(|| "IFD entries end overflow".to_string())?;
        let next_end = entries_end
            .checked_add(4)
            .ok_or_else(|| "IFD next pointer overflow".to_string())?;

        if next_end > self.data.len() {
            return Err(format!(
                "IFD at {offset} with {count} entries extends past buffer end"
            ));
        }

        let mut entries = Vec::with_capacity(count);
        for i in 0..count {
            let entry_off = entries_start + i * 12;
            let raw = self
                .data
                .get(entry_off..entry_off + 12)
                .ok_or_else(|| "IFD entry out of bounds".to_string())?;
            let tag = self
                .endian
                .read_u16(raw.get(0..2).unwrap_or(&[]))
                .ok_or_else(|| "Failed to read IFD tag".to_string())?;
            let field_type = self
                .endian
                .read_u16(raw.get(2..4).unwrap_or(&[]))
                .ok_or_else(|| "Failed to read IFD field type".to_string())?;
            let val_count = self
                .endian
                .read_u32(raw.get(4..8).unwrap_or(&[]))
                .ok_or_else(|| "Failed to read IFD value count".to_string())?;
            let value_or_offset = raw
                .get(8..12)
                .ok_or_else(|| "Failed to read IFD value/offset".to_string())?;

            entries.push(IfdEntry {
                tag,
                field_type,
                count: val_count,
                value_or_offset,
            });
        }

        let next_ifd = self
            .endian
            .read_u32(self.data.get(entries_end..next_end).unwrap_or(&[]))
            .ok_or_else(|| "Failed to read next IFD offset".to_string())?;

        Ok((entries, next_ifd))
    }

    fn type_size(field_type: u16) -> Option<usize> {
        match field_type {
            1 | 2 | 6 | 7 => Some(1),
            3 | 8 => Some(2),
            4 | 9 | 11 | 13 => Some(4),
            5 | 10 | 12 => Some(8),
            _ => None,
        }
    }

    fn entry_bytes(&self, entry: &IfdEntry<'a>) -> Option<&'a [u8]> {
        let elem_size = Self::type_size(entry.field_type)?;
        let total = (entry.count as usize).checked_mul(elem_size)?;
        if total <= 4 {
            entry.value_or_offset.get(0..total)
        } else {
            let offset = self.endian.read_u32(entry.value_or_offset)? as usize;
            let end = offset.checked_add(total)?;
            self.data.get(offset..end)
        }
    }

    fn entry_u16(&self, entry: &IfdEntry<'a>) -> Option<u16> {
        if entry.field_type != 3 || entry.count == 0 {
            return None;
        }
        let bytes = self.entry_bytes(entry)?;
        self.endian.read_u16(bytes.get(0..2)?)
    }

    fn entry_u32(&self, entry: &IfdEntry<'a>) -> Option<u32> {
        if entry.count == 0 {
            return None;
        }
        let bytes = self.entry_bytes(entry)?;
        match entry.field_type {
            3 => self.endian.read_u16(bytes.get(0..2)?).map(u32::from),
            4 | 13 => self.endian.read_u32(bytes.get(0..4)?),
            _ => None,
        }
    }

    fn entry_u32_list(&self, entry: &IfdEntry<'a>, max_items: usize) -> Option<Vec<u32>> {
        if entry.field_type != 4 && entry.field_type != 13 {
            return None;
        }
        let bytes = self.entry_bytes(entry)?;
        let n = (entry.count as usize).min(max_items);
        let mut out = Vec::with_capacity(n);
        for i in 0..n {
            let start = i.checked_mul(4)?;
            let end = start.checked_add(4)?;
            let val = self.endian.read_u32(bytes.get(start..end)?)?;
            out.push(val);
        }
        Some(out)
    }

    fn entry_rational(&self, entry: &IfdEntry<'a>) -> Option<(u32, u32)> {
        if entry.field_type != 5 || entry.count == 0 {
            return None;
        }
        let bytes = self.entry_bytes(entry)?;
        let num = self.endian.read_u32(bytes.get(0..4)?)?;
        let den = self.endian.read_u32(bytes.get(4..8)?)?;
        Some((num, den))
    }

    fn entry_ascii(&self, entry: &IfdEntry<'a>) -> Option<String> {
        if entry.field_type != 2 {
            return None;
        }
        let bytes = self.entry_bytes(entry)?;
        let before_nul = match bytes.iter().position(|&b| b == 0) {
            Some(idx) => bytes.get(0..idx)?,
            None => bytes,
        };
        let s = String::from_utf8_lossy(before_nul).trim().to_string();
        Some(s)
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

fn parse_af_info2_v0400(
    af_bytes: &[u8],
    endian: Endian,
) -> Option<(Option<AfAreaMode>, Option<AfBox>, FocusResult)> {
    if af_bytes.len() < 0x4B {
        return None;
    }
    if af_bytes.get(0..4)? != b"0400" {
        return None;
    }

    let area_code = *af_bytes.get(0x05)?;
    let af_area_mode = Some(AfAreaMode::from_code(area_code));

    let af_image_w = u32::from(endian.read_u16(af_bytes.get(0x3E..0x40)?)?);
    let af_image_h = u32::from(endian.read_u16(af_bytes.get(0x40..0x42)?)?);
    let x = u32::from(endian.read_u16(af_bytes.get(0x42..0x44)?)?);
    let y = u32::from(endian.read_u16(af_bytes.get(0x44..0x46)?)?);
    let w = u32::from(endian.read_u16(af_bytes.get(0x46..0x48)?)?);
    let h = u32::from(endian.read_u16(af_bytes.get(0x48..0x4A)?)?);

    let af_box = if w > 0 && h > 0 && af_image_w > 0 && af_image_h > 0 {
        Some(AfBox {
            x,
            y,
            w,
            h,
            af_image_w,
            af_image_h,
        })
    } else {
        None
    };

    let focus_result = match *af_bytes.get(0x4A)? {
        0 => FocusResult::OutOfFocus,
        1 => FocusResult::Focus,
        other => FocusResult::Unknown(other),
    };

    Some((af_area_mode, af_box, focus_result))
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

fn parse_nikon_makernote(maker_bytes: &[u8], summary: &mut NikonExifSummary) -> Option<ColorSpace> {
    // Nikon Type-3 MakerNote:
    // 6 bytes "Nikon\0" + 2-byte version + 2-byte zero pad + embedded TIFF header.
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

    let mut mn_color_space = None;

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
                    if let Some((area_mode, af_box, focus_res)) =
                        parse_af_info2_v0400(af_bytes, mn_reader.endian)
                    {
                        summary.af_area_mode = area_mode;
                        summary.af_box = af_box;
                        summary.focus_result = focus_res;
                    }
                }
            }
            _ => {}
        }
    }

    mn_color_space
}

fn parse_nikon_makernote_color_space(maker_bytes: &[u8]) -> Option<ColorSpace> {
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

/// Fast header-only thumbnail JPEG extractor reading at most 384 KB unless a seek is required.
pub fn extract_thumbnail_jpeg_from_file(path: &Path) -> Option<(Vec<u8>, u16, ColorSpace)> {
    let mut file = File::open(path).ok()?;
    let header_buf = read_header_prefix(&mut file, THUMB_HEADER_READ_BYTES).ok()?;
    let (orientation, color_space, candidates) = collect_thumbnail_candidates(&header_buf)?;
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

#[cfg(test)]
mod tests {
    use super::*;

    struct RawIfdEntry {
        tag: u16,
        field_type: u16,
        count: u32,
        inline_or_data: Vec<u8>,
    }

    fn build_ifd(
        buf: &mut Vec<u8>,
        entries: &[RawIfdEntry],
        next_ifd: u32,
        le: bool,
        offset_base: usize,
    ) -> u32 {
        let ifd_start = buf.len();
        let count_u16 = entries.len() as u16;
        buf.extend_from_slice(&if le {
            count_u16.to_le_bytes()
        } else {
            count_u16.to_be_bytes()
        });

        let table_len = entries.len() * 12 + 4;
        let mut data_cursor = ifd_start + 2 + table_len;
        let mut extra_data = Vec::new();

        for e in entries {
            buf.extend_from_slice(&if le {
                e.tag.to_le_bytes()
            } else {
                e.tag.to_be_bytes()
            });
            buf.extend_from_slice(&if le {
                e.field_type.to_le_bytes()
            } else {
                e.field_type.to_be_bytes()
            });
            buf.extend_from_slice(&if le {
                e.count.to_le_bytes()
            } else {
                e.count.to_be_bytes()
            });

            if e.inline_or_data.len() <= 4 {
                let mut padded = [0u8; 4];
                padded[..e.inline_or_data.len()].copy_from_slice(&e.inline_or_data);
                buf.extend_from_slice(&padded);
            } else {
                let rel_off = (data_cursor - offset_base) as u32;
                buf.extend_from_slice(&if le {
                    rel_off.to_le_bytes()
                } else {
                    rel_off.to_be_bytes()
                });
                extra_data.extend_from_slice(&e.inline_or_data);
                data_cursor += e.inline_or_data.len();
            }
        }

        buf.extend_from_slice(&if le {
            next_ifd.to_le_bytes()
        } else {
            next_ifd.to_be_bytes()
        });
        buf.extend_from_slice(&extra_data);

        (ifd_start - offset_base) as u32
    }

    fn u16_bytes(v: u16, le: bool) -> Vec<u8> {
        if le {
            v.to_le_bytes().to_vec()
        } else {
            v.to_be_bytes().to_vec()
        }
    }

    fn u32_bytes(v: u32, le: bool) -> Vec<u8> {
        if le {
            v.to_le_bytes().to_vec()
        } else {
            v.to_be_bytes().to_vec()
        }
    }

    fn rational_bytes(num: u32, den: u32, le: bool) -> Vec<u8> {
        let mut out = u32_bytes(num, le);
        out.extend_from_slice(&u32_bytes(den, le));
        out
    }

    fn build_af_info2_v0400(
        le: bool,
        area_mode: u8,
        img_w: u16,
        img_h: u16,
        x: u16,
        y: u16,
        w: u16,
        h: u16,
        focus_result: u8,
    ) -> Vec<u8> {
        let mut buf = vec![0u8; 0x4B];
        buf[0..4].copy_from_slice(b"0400");
        buf[0x05] = area_mode;
        buf[0x3E..0x40].copy_from_slice(&u16_bytes(img_w, le));
        buf[0x40..0x42].copy_from_slice(&u16_bytes(img_h, le));
        buf[0x42..0x44].copy_from_slice(&u16_bytes(x, le));
        buf[0x44..0x46].copy_from_slice(&u16_bytes(y, le));
        buf[0x46..0x48].copy_from_slice(&u16_bytes(w, le));
        buf[0x48..0x4A].copy_from_slice(&u16_bytes(h, le));
        buf[0x4A] = focus_result;
        buf
    }

    fn build_makernote(le: bool, focus_mode: &[u8], af_info2: &[u8]) -> Vec<u8> {
        let mut mn = Vec::new();
        mn.extend_from_slice(b"Nikon\0");
        mn.extend_from_slice(&[0x02, 0x10, 0x00, 0x00]);
        let offset_base = mn.len();
        mn.extend_from_slice(if le { b"II" } else { b"MM" });
        mn.extend_from_slice(&u16_bytes(0x002A, le));
        mn.extend_from_slice(&u32_bytes(8, le));

        let entries = vec![
            RawIfdEntry {
                tag: TAG_MN_FOCUS_MODE,
                field_type: 2,
                count: focus_mode.len() as u32,
                inline_or_data: focus_mode.to_vec(),
            },
            RawIfdEntry {
                tag: TAG_MN_AF_INFO_2,
                field_type: 7,
                count: af_info2.len() as u32,
                inline_or_data: af_info2.to_vec(),
            },
        ];
        build_ifd(&mut mn, &entries, 0, le, offset_base);
        mn
    }

    fn build_synthetic_nef(
        le: bool,
        mn_le: bool,
        focus_mode: &[u8],
        af_info2: &[u8],
        thumb_jpeg: &[u8],
        full_jpeg: &[u8],
    ) -> Vec<u8> {
        let mut nef = Vec::new();
        nef.extend_from_slice(if le { b"II" } else { b"MM" });
        nef.extend_from_slice(&u16_bytes(0x002A, le));
        let ifd0_off_pos = nef.len();
        nef.extend_from_slice(&[0u8; 4]);

        let thumb_off = nef.len() as u32;
        nef.extend_from_slice(thumb_jpeg);

        let full_off = nef.len() as u32;
        nef.extend_from_slice(full_jpeg);

        let subifd1_off = build_ifd(
            &mut nef,
            &[
                RawIfdEntry {
                    tag: TAG_JPEG_INTERCHANGE_FORMAT,
                    field_type: 4,
                    count: 1,
                    inline_or_data: u32_bytes(thumb_off, le),
                },
                RawIfdEntry {
                    tag: TAG_JPEG_INTERCHANGE_FORMAT_LENGTH,
                    field_type: 4,
                    count: 1,
                    inline_or_data: u32_bytes(thumb_jpeg.len() as u32, le),
                },
            ],
            0,
            le,
            0,
        );

        let subifd2_off = build_ifd(
            &mut nef,
            &[
                RawIfdEntry {
                    tag: TAG_JPEG_INTERCHANGE_FORMAT,
                    field_type: 4,
                    count: 1,
                    inline_or_data: u32_bytes(full_off, le),
                },
                RawIfdEntry {
                    tag: TAG_JPEG_INTERCHANGE_FORMAT_LENGTH,
                    field_type: 4,
                    count: 1,
                    inline_or_data: u32_bytes(full_jpeg.len() as u32, le),
                },
            ],
            0,
            le,
            0,
        );

        let mn = build_makernote(mn_le, focus_mode, af_info2);
        let lens = b"NIKKOR Z 400mm f/4.5 VR S\0";

        let exif_ifd_off = build_ifd(
            &mut nef,
            &[
                RawIfdEntry {
                    tag: TAG_EXPOSURE_TIME,
                    field_type: 5,
                    count: 1,
                    inline_or_data: rational_bytes(1, 2000, le),
                },
                RawIfdEntry {
                    tag: TAG_F_NUMBER,
                    field_type: 5,
                    count: 1,
                    inline_or_data: rational_bytes(45, 10, le),
                },
                RawIfdEntry {
                    tag: TAG_ISO,
                    field_type: 3,
                    count: 1,
                    inline_or_data: u16_bytes(640, le),
                },
                RawIfdEntry {
                    tag: TAG_FOCAL_LENGTH,
                    field_type: 5,
                    count: 1,
                    inline_or_data: rational_bytes(4000, 10, le),
                },
                RawIfdEntry {
                    tag: TAG_MAKER_NOTE,
                    field_type: 7,
                    count: mn.len() as u32,
                    inline_or_data: mn,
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

        let mut subifd_ptrs = u32_bytes(subifd1_off, le);
        subifd_ptrs.extend_from_slice(&u32_bytes(subifd2_off, le));

        let ifd0_off = build_ifd(
            &mut nef,
            &[
                RawIfdEntry {
                    tag: TAG_ORIENTATION,
                    field_type: 3,
                    count: 1,
                    inline_or_data: u16_bytes(1, le),
                },
                RawIfdEntry {
                    tag: TAG_SUB_IFDS,
                    field_type: 4,
                    count: 2,
                    inline_or_data: subifd_ptrs,
                },
                RawIfdEntry {
                    tag: TAG_EXIF_IFD,
                    field_type: 4,
                    count: 1,
                    inline_or_data: u32_bytes(exif_ifd_off, le),
                },
            ],
            0,
            le,
            0,
        );

        nef[ifd0_off_pos..ifd0_off_pos + 4].copy_from_slice(&u32_bytes(ifd0_off, le));
        nef
    }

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
        let af_info2 = build_af_info2_v0400(false, 194, 8256, 5504, 100, 200, 0, 0, 0);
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

    #[test]
    fn test_af_area_mode_codes_and_labels() {
        let cases = [
            (0, AfAreaMode::Single, "Single-point AF"),
            (193, AfAreaMode::Single, "Single-point AF"),
            (194, AfAreaMode::Pinpoint, "Pinpoint AF"),
            (1, AfAreaMode::DynamicS, "Dynamic-area AF (S)"),
            (199, AfAreaMode::DynamicS, "Dynamic-area AF (S)"),
            (200, AfAreaMode::DynamicM, "Dynamic-area AF (M)"),
            (201, AfAreaMode::DynamicL, "Dynamic-area AF (L)"),
            (195, AfAreaMode::WideS, "Wide-area AF (S)"),
            (196, AfAreaMode::WideL, "Wide-area AF (L)"),
            (208, AfAreaMode::WideCustom, "Wide-area AF (C1/C2)"),
            (2, AfAreaMode::AutoArea, "Auto-area AF"),
            (197, AfAreaMode::AutoArea, "Auto-area AF"),
            (3, AfAreaMode::Tracking3D, "3D-tracking"),
            (207, AfAreaMode::Tracking3D, "3D-tracking"),
            (250, AfAreaMode::Unknown(250), "Unknown"),
        ];
        for (code, expected, label) in cases {
            let mode = AfAreaMode::from_code(code);
            assert_eq!(mode, expected);
            assert_eq!(mode.display_label(), label);
        }
    }

    #[test]
    fn test_malformed_and_truncated_buffers() {
        assert!(parse_nikon_metadata(&[]).is_err());
        assert_eq!(extract_largest_jpeg(&[]), None);

        assert!(parse_nikon_metadata(b"II\x2A").is_err());
        assert_eq!(extract_largest_jpeg(b"II\x2A"), None);

        assert!(parse_nikon_metadata(b"XX\x2A\x00\x08\x00\x00\x00").is_err());
        assert_eq!(extract_largest_jpeg(b"XX\x2A\x00\x08\x00\x00\x00"), None);

        // Valid TIFF header, IFD0 offset out of bounds
        assert!(parse_nikon_metadata(b"II\x2A\x00\xFF\x00\x00\x00").is_err());
        assert_eq!(extract_largest_jpeg(b"II\x2A\x00\xFF\x00\x00\x00"), None);

        // Truncated IFD0 claiming 10 entries
        let mut trunc_ifd = b"II\x2A\x00\x08\x00\x00\x00".to_vec();
        trunc_ifd.extend_from_slice(&10u16.to_le_bytes());
        assert!(parse_nikon_metadata(&trunc_ifd).is_err());
        assert_eq!(extract_largest_jpeg(&trunc_ifd), None);

        // Self-referential NextIFD cycle must terminate cleanly
        let mut cycle = b"II\x2A\x00\x08\x00\x00\x00".to_vec();
        build_ifd(&mut cycle, &[], 8, true, 0);
        assert!(parse_nikon_metadata(&cycle).is_ok());
        assert_eq!(extract_largest_jpeg(&cycle), None);
    }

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
        parse_nikon_makernote(&mn_short, &mut summary);
        assert_eq!(summary.picture_control_name, None);
        assert_eq!(summary.picture_control_base, None);
    }
}
