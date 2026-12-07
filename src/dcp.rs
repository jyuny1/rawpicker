//! Pure-Rust TIFF-based DNG Camera Profile (`.dcp`) parser, DNG spec dual-illuminant
//! color math, tone-curve LUT baking, and DCP library lookup.

use std::collections::HashMap;
use std::fs;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Mutex, OnceLock};

use crate::color::ColorSpace;
use crate::dcp_library::{is_dcp_file_name, DcpLibraryIndex, INDEX_FILENAME};
use crate::meta::quirks::{vendor_from_make, Vendor};

const MAX_IFD_ENTRIES: usize = 512;
const MAX_LOOK_TABLE_FLOATS: usize = 4_194_304;
const MAX_TONE_CURVE_FLOATS: usize = 65_536;
const TONE_CURVE_LUT_LEN: usize = 1024;

const TIFF_MAGIC_STANDARD: u16 = 0x002A;
const TIFF_MAGIC_DCP: u16 = 0x4352;

const TAG_UNIQUE_CAMERA_MODEL: u16 = 0xC614;
const TAG_COLOR_MATRIX_1: u16 = 0xC621;
const TAG_COLOR_MATRIX_2: u16 = 0xC622;
const TAG_CALIBRATION_ILLUMINANT_1: u16 = 0xC65A;
const TAG_CALIBRATION_ILLUMINANT_2: u16 = 0xC65B;
const TAG_PROFILE_NAME: u16 = 0xC6F8;
const TAG_PROFILE_TONE_CURVE: u16 = 0xC6FC;
const TAG_FORWARD_MATRIX_1: u16 = 0xC714;
const TAG_FORWARD_MATRIX_2: u16 = 0xC715;
const TAG_PROFILE_LOOK_TABLE_DIMS: u16 = 0xC725;
const TAG_PROFILE_LOOK_TABLE_DATA: u16 = 0xC726;
const TAG_PROFILE_LOOK_TABLE_ENCODING: u16 = 0xC7A4;
const TAG_BASELINE_EXPOSURE_OFFSET: u16 = 0xC7A5;

const D50_XYZ: [f32; 3] = [0.96422, 1.00000, 0.82521];

const XYZ_D50_TO_PROPHOTO: [[f32; 3]; 3] = [
    [1.3459433, -0.2556075, -0.0511118],
    [-0.5445989, 1.5081673, 0.0205351],
    [0.0, 0.0, 1.2118128],
];

const PROPHOTO_TO_XYZ_D50: [[f32; 3]; 3] = [
    [0.7976749, 0.1351917, 0.0313534],
    [0.2880402, 0.7118741, 0.0000857],
    [0.0, 0.0, 0.8252100],
];

const BRADFORD_D50_TO_D65: [[f32; 3]; 3] = [
    [0.9555766, -0.0230393, 0.0631636],
    [-0.0282895, 1.0099416, 0.0210077],
    [0.0122982, -0.0204830, 1.3299098],
];

const BRADFORD: [[f32; 3]; 3] = [
    [0.8951, 0.2664, -0.1614],
    [-0.7502, 1.7135, 0.0367],
    [0.0389, -0.0685, 1.0296],
];

const BRADFORD_INV: [[f32; 3]; 3] = [
    [0.9869929, -0.1470543, 0.1599627],
    [0.4323053, 0.5183603, 0.0492912],
    [-0.0085287, 0.0400428, 0.9684867],
];

const IDENTITY_MAT3: [[f32; 3]; 3] = [[1.0, 0.0, 0.0], [0.0, 1.0, 0.0], [0.0, 0.0, 1.0]];

#[derive(Debug, Clone, PartialEq)]
pub struct DcpProfile {
    pub profile_name: String,
    pub color_matrix_1: [[f32; 3]; 3],
    pub color_matrix_2: Option<[[f32; 3]; 3]>,
    pub forward_matrix_1: Option<[[f32; 3]; 3]>,
    pub forward_matrix_2: Option<[[f32; 3]; 3]>,
    pub illuminant_1: u16,
    pub illuminant_2: Option<u16>,
    pub baseline_exposure_offset: f32,
    pub look_table_dims: [u32; 3],
    pub look_table_data: Vec<f32>,
    pub look_table_encoding: u32,
    pub tone_curve_lut: Vec<f32>,
    pub has_tone_curve: bool,
}

#[derive(Debug, Clone, Copy)]
pub struct DcpResolvedMatrices {
    pub cam_to_prophoto: [[f32; 3]; 3],
    pub prophoto_to_dst: [[f32; 3]; 3],
    pub illuminant_weight: f32,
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

    fn read_i32(self, bytes: &[u8]) -> Option<i32> {
        let b: [u8; 4] = bytes.get(0..4)?.try_into().ok()?;
        Some(match self {
            Self::Little => i32::from_le_bytes(b),
            Self::Big => i32::from_be_bytes(b),
        })
    }

    fn read_u64(self, bytes: &[u8]) -> Option<u64> {
        let b: [u8; 8] = bytes.get(0..8)?.try_into().ok()?;
        Some(match self {
            Self::Little => u64::from_le_bytes(b),
            Self::Big => u64::from_be_bytes(b),
        })
    }
}

struct DcpReader<'a> {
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

impl<'a> DcpReader<'a> {
    fn parse(data: &'a [u8]) -> Result<Self, String> {
        let header = data
            .get(0..8)
            .ok_or_else(|| "DCP buffer too short for 8-byte TIFF header".to_string())?;
        let endian = match header.get(0..2) {
            Some(b"II") => Endian::Little,
            Some(b"MM") => Endian::Big,
            _ => return Err("Invalid DCP byte-order marker".to_string()),
        };
        let magic = endian
            .read_u16(header.get(2..4).unwrap_or(&[]))
            .ok_or_else(|| "Failed to read DCP magic".to_string())?;
        if magic != TIFF_MAGIC_DCP && magic != TIFF_MAGIC_STANDARD {
            return Err(format!("Invalid DCP TIFF magic: 0x{magic:04X}"));
        }
        let ifd0_offset = endian
            .read_u32(header.get(4..8).unwrap_or(&[]))
            .ok_or_else(|| "Failed to read DCP IFD0 offset".to_string())?;
        Ok(Self {
            data,
            endian,
            ifd0_offset,
        })
    }

    fn read_ifd0(&self) -> Result<Vec<IfdEntry<'a>>, String> {
        let base = self.ifd0_offset as usize;
        let count_end = base
            .checked_add(2)
            .ok_or_else(|| "IFD0 offset overflow".to_string())?;
        let count_bytes = self
            .data
            .get(base..count_end)
            .ok_or_else(|| format!("IFD0 offset {} out of bounds", self.ifd0_offset))?;
        let count =
            self.endian
                .read_u16(count_bytes)
                .ok_or_else(|| "Failed to read IFD0 entry count".to_string())? as usize;
        if count > MAX_IFD_ENTRIES {
            return Err(format!(
                "IFD0 entry count {count} exceeds limit {MAX_IFD_ENTRIES}"
            ));
        }

        let entries_start = count_end;
        let entries_len = count
            .checked_mul(12)
            .ok_or_else(|| "IFD0 entries byte size overflow".to_string())?;
        let entries_end = entries_start
            .checked_add(entries_len)
            .ok_or_else(|| "IFD0 entries end overflow".to_string())?;
        if entries_end > self.data.len() {
            return Err(format!(
                "IFD0 at {} with {count} entries extends past buffer end",
                self.ifd0_offset
            ));
        }

        let mut entries = Vec::with_capacity(count);
        for i in 0..count {
            let off = entries_start
                .checked_add(i * 12)
                .ok_or_else(|| "IFD0 entry offset overflow".to_string())?;
            let end = off
                .checked_add(12)
                .ok_or_else(|| "IFD0 entry end overflow".to_string())?;
            let raw = self
                .data
                .get(off..end)
                .ok_or_else(|| "IFD0 entry out of bounds".to_string())?;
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
        Ok(entries)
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

    fn entry_ascii(&self, entry: &IfdEntry<'a>) -> Option<String> {
        if entry.field_type != 1 && entry.field_type != 2 {
            return None;
        }
        let bytes = self.entry_bytes(entry)?;
        let before_nul = match bytes.iter().position(|&b| b == 0) {
            Some(idx) => bytes.get(0..idx)?,
            None => bytes,
        };
        Some(String::from_utf8_lossy(before_nul).trim().to_string())
    }

    fn entry_u16(&self, entry: &IfdEntry<'a>) -> Option<u16> {
        if entry.count == 0 {
            return None;
        }
        let bytes = self.entry_bytes(entry)?;
        match entry.field_type {
            3 => self.endian.read_u16(bytes.get(0..2)?),
            4 => u16::try_from(self.endian.read_u32(bytes.get(0..4)?)?).ok(),
            _ => None,
        }
    }

    fn entry_u32(&self, entry: &IfdEntry<'a>) -> Option<u32> {
        if entry.count == 0 {
            return None;
        }
        let bytes = self.entry_bytes(entry)?;
        match entry.field_type {
            3 => self.endian.read_u16(bytes.get(0..2)?).map(u32::from),
            4 => self.endian.read_u32(bytes.get(0..4)?),
            _ => None,
        }
    }

    fn entry_u32_list(&self, entry: &IfdEntry<'a>, max_items: usize) -> Option<Vec<u32>> {
        if entry.field_type != 4 && entry.field_type != 3 {
            return None;
        }
        let bytes = self.entry_bytes(entry)?;
        let n = (entry.count as usize).min(max_items);
        let elem_size = if entry.field_type == 3 { 2 } else { 4 };
        let mut out = Vec::with_capacity(n);
        for i in 0..n {
            let start = i.checked_mul(elem_size)?;
            let end = start.checked_add(elem_size)?;
            let val = if entry.field_type == 3 {
                u32::from(self.endian.read_u16(bytes.get(start..end)?)?)
            } else {
                self.endian.read_u32(bytes.get(start..end)?)?
            };
            out.push(val);
        }
        Some(out)
    }

    fn entry_f32_list(&self, entry: &IfdEntry<'a>, max_items: usize) -> Option<Vec<f32>> {
        let bytes = self.entry_bytes(entry)?;
        let elem_size = Self::type_size(entry.field_type)?;
        let n = (entry.count as usize).min(max_items);
        let mut out = Vec::with_capacity(n);
        for i in 0..n {
            let start = i.checked_mul(elem_size)?;
            let end = start.checked_add(elem_size)?;
            let slice = bytes.get(start..end)?;
            let val = match entry.field_type {
                5 => {
                    let num = self.endian.read_u32(slice.get(0..4)?)?;
                    let den = self.endian.read_u32(slice.get(4..8)?)?;
                    if den == 0 {
                        return None;
                    }
                    (num as f64 / den as f64) as f32
                }
                10 => {
                    let num = self.endian.read_i32(slice.get(0..4)?)?;
                    let den = self.endian.read_i32(slice.get(4..8)?)?;
                    if den == 0 {
                        return None;
                    }
                    (num as f64 / den as f64) as f32
                }
                11 => f32::from_bits(self.endian.read_u32(slice)?),
                12 => f64::from_bits(self.endian.read_u64(slice)?) as f32,
                _ => return None,
            };
            if !val.is_finite() {
                return None;
            }
            out.push(val);
        }
        Some(out)
    }

    fn entry_mat3(&self, entry: &IfdEntry<'a>) -> Option<[[f32; 3]; 3]> {
        if entry.count < 9 {
            return None;
        }
        let vals = self.entry_f32_list(entry, 9)?;
        if vals.len() < 9 {
            return None;
        }
        Some([
            [vals[0], vals[1], vals[2]],
            [vals[3], vals[4], vals[5]],
            [vals[6], vals[7], vals[8]],
        ])
    }

    fn entry_f32(&self, entry: &IfdEntry<'a>) -> Option<f32> {
        if entry.count == 0 {
            return None;
        }
        let vals = self.entry_f32_list(entry, 1)?;
        vals.first().copied()
    }
}

fn identity_tone_curve_lut() -> Vec<f32> {
    (0..TONE_CURVE_LUT_LEN)
        .map(|i| i as f32 / (TONE_CURVE_LUT_LEN - 1) as f32)
        .collect()
}

fn bake_tone_curve_lut(raw: &[f32]) -> Option<Vec<f32>> {
    if raw.len() < 4 || raw.len() % 2 != 0 {
        return None;
    }

    let mut points: Vec<(f32, f32)> = Vec::with_capacity(raw.len() / 2);
    for pair in raw.chunks_exact(2) {
        let x = pair[0];
        let y = pair[1];
        if !x.is_finite() || !y.is_finite() {
            return None;
        }
        points.push((x, y));
    }

    points.sort_by(|a, b| a.0.total_cmp(&b.0));

    let mut unique: Vec<(f32, f32)> = Vec::with_capacity(points.len());
    for (x, y) in points {
        if let Some(last) = unique.last_mut() {
            if (x - last.0).abs() <= 1e-7 {
                *last = (x, y);
                continue;
            }
        }
        unique.push((x, y));
    }

    let n = unique.len();
    if n < 2 {
        return None;
    }

    let mut deltas = Vec::with_capacity(n - 1);
    for k in 0..(n - 1) {
        let dx = unique[k + 1].0 - unique[k].0;
        if dx <= 0.0 {
            return None;
        }
        deltas.push((unique[k + 1].1 - unique[k].1) / dx);
    }

    let mut tangents = vec![0.0f32; n];
    tangents[0] = deltas[0];
    tangents[n - 1] = deltas[n - 2];
    for k in 1..(n - 1) {
        let d0 = deltas[k - 1];
        let d1 = deltas[k];
        if d0 * d1 <= 0.0 {
            tangents[k] = 0.0;
        } else {
            tangents[k] = 0.5 * (d0 + d1);
        }
    }

    // Fritsch-Carlson monotonicity constraint
    for k in 0..(n - 1) {
        let d = deltas[k];
        if d.abs() < 1e-12 {
            tangents[k] = 0.0;
            tangents[k + 1] = 0.0;
        } else {
            let alpha = tangents[k] / d;
            let beta = tangents[k + 1] / d;
            let r2 = alpha * alpha + beta * beta;
            if r2 > 9.0 {
                let tau = 3.0 / r2.sqrt();
                tangents[k] = tau * alpha * d;
                tangents[k + 1] = tau * beta * d;
            }
        }
    }

    let mut lut = Vec::with_capacity(TONE_CURVE_LUT_LEN);
    let mut seg = 0usize;
    for i in 0..TONE_CURVE_LUT_LEN {
        let x = i as f32 / (TONE_CURVE_LUT_LEN - 1) as f32;
        if x <= unique[0].0 {
            lut.push(unique[0].1.clamp(0.0, 1.0));
            continue;
        }
        if x >= unique[n - 1].0 {
            lut.push(unique[n - 1].1.clamp(0.0, 1.0));
            continue;
        }
        while seg + 1 < n - 1 && x > unique[seg + 1].0 {
            seg += 1;
        }
        let x0 = unique[seg].0;
        let x1 = unique[seg + 1].0;
        let y0 = unique[seg].1;
        let y1 = unique[seg + 1].1;
        let h = x1 - x0;
        let t = ((x - x0) / h).clamp(0.0, 1.0);
        let one_minus_t = 1.0 - t;
        let h00 = (1.0 + 2.0 * t) * one_minus_t * one_minus_t;
        let h10 = t * one_minus_t * one_minus_t;
        let h01 = t * t * (3.0 - 2.0 * t);
        let h11 = t * t * (t - 1.0);
        let y = h00 * y0 + h10 * h * tangents[seg] + h01 * y1 + h11 * h * tangents[seg + 1];
        lut.push(if y.is_finite() {
            y.clamp(0.0, 1.0)
        } else {
            y0.clamp(0.0, 1.0)
        });
    }

    Some(lut)
}

/// Parses an Adobe `.dcp` (DNG Camera Profile) buffer into a `DcpProfile`.
pub fn parse_dcp(bytes: &[u8]) -> Result<DcpProfile, String> {
    let reader = DcpReader::parse(bytes)?;
    let entries = reader.read_ifd0()?;

    let mut profile_name = String::new();
    let mut color_matrix_1: Option<[[f32; 3]; 3]> = None;
    let mut color_matrix_2: Option<[[f32; 3]; 3]> = None;
    let mut forward_matrix_1: Option<[[f32; 3]; 3]> = None;
    let mut forward_matrix_2: Option<[[f32; 3]; 3]> = None;
    let mut illuminant_1: u16 = 17;
    let mut illuminant_2: Option<u16> = None;
    let mut baseline_exposure_offset: f32 = 0.0;
    let mut look_table_dims: [u32; 3] = [0, 0, 0];
    let mut look_table_data: Vec<f32> = Vec::new();
    let mut look_table_encoding: u32 = 0;
    let mut tone_curve_raw: Option<Vec<f32>> = None;

    for entry in &entries {
        match entry.tag {
            TAG_PROFILE_NAME => {
                if let Some(name) = reader.entry_ascii(entry) {
                    profile_name = name;
                }
            }
            TAG_COLOR_MATRIX_1 => {
                color_matrix_1 = reader.entry_mat3(entry);
            }
            TAG_COLOR_MATRIX_2 => {
                color_matrix_2 = reader.entry_mat3(entry);
            }
            TAG_FORWARD_MATRIX_1 => {
                forward_matrix_1 = reader.entry_mat3(entry);
            }
            TAG_FORWARD_MATRIX_2 => {
                forward_matrix_2 = reader.entry_mat3(entry);
            }
            TAG_CALIBRATION_ILLUMINANT_1 => {
                if let Some(v) = reader.entry_u16(entry) {
                    illuminant_1 = v;
                }
            }
            TAG_CALIBRATION_ILLUMINANT_2 => {
                illuminant_2 = reader.entry_u16(entry);
            }
            TAG_BASELINE_EXPOSURE_OFFSET => {
                if let Some(v) = reader.entry_f32(entry) {
                    baseline_exposure_offset = v;
                }
            }
            TAG_PROFILE_LOOK_TABLE_DIMS => {
                if entry.count == 3 {
                    if let Some(dims) = reader.entry_u32_list(entry, 3) {
                        if dims.len() == 3 {
                            look_table_dims = [dims[0], dims[1], dims[2]];
                        }
                    }
                } else {
                    look_table_dims = [0, 0, 0];
                }
            }
            TAG_PROFILE_LOOK_TABLE_DATA => {
                if (entry.count as usize) > MAX_LOOK_TABLE_FLOATS {
                    look_table_data.clear();
                } else if let Some(data) = reader.entry_f32_list(entry, MAX_LOOK_TABLE_FLOATS) {
                    look_table_data = data;
                } else {
                    look_table_data.clear();
                }
            }
            TAG_PROFILE_LOOK_TABLE_ENCODING => {
                if let Some(enc) = reader.entry_u32(entry) {
                    look_table_encoding = enc;
                }
            }
            TAG_PROFILE_TONE_CURVE => {
                tone_curve_raw = reader.entry_f32_list(entry, MAX_TONE_CURVE_FLOATS);
            }
            _ => {}
        }
    }

    let color_matrix_1 =
        color_matrix_1.ok_or_else(|| "DCP missing required ColorMatrix1 (0xC621)".to_string())?;

    let expected_look_floats = (look_table_dims[0] as usize)
        .checked_mul(look_table_dims[1] as usize)
        .and_then(|v| v.checked_mul(look_table_dims[2] as usize))
        .and_then(|v| v.checked_mul(3));
    if !matches!(
        expected_look_floats,
        Some(expected) if expected > 0 && look_table_data.len() == expected
    ) {
        look_table_dims = [0, 0, 0];
        look_table_data.clear();
    }

    let (tone_curve_lut, has_tone_curve) =
        match tone_curve_raw.as_deref().and_then(bake_tone_curve_lut) {
            Some(lut) => (lut, true),
            None => (identity_tone_curve_lut(), false),
        };

    Ok(DcpProfile {
        profile_name,
        color_matrix_1,
        color_matrix_2,
        forward_matrix_1,
        forward_matrix_2,
        illuminant_1,
        illuminant_2,
        baseline_exposure_offset,
        look_table_dims,
        look_table_data,
        look_table_encoding,
        tone_curve_lut,
        has_tone_curve,
    })
}

/// Reads and parses a `.dcp` file from disk.
pub fn load_dcp_file(path: &Path) -> Result<DcpProfile, String> {
    let bytes =
        fs::read(path).map_err(|e| format!("Failed to read DCP '{}': {e}", path.display()))?;
    parse_dcp(&bytes)
}

/// Reads tag `UniqueCameraModel` (`0xC614`) from a `.dcp` buffer, returning `None`
/// if missing, malformed, or blank.
pub fn read_unique_camera_model(bytes: &[u8]) -> Option<String> {
    let reader = DcpReader::parse(bytes).ok()?;
    let entries = reader.read_ifd0().ok()?;
    for entry in &entries {
        if entry.tag == TAG_UNIQUE_CAMERA_MODEL {
            let model = reader.entry_ascii(entry)?;
            let trimmed = model.trim();
            if !trimmed.is_empty() {
                return Some(trimmed.to_string());
            }
        }
    }
    None
}

fn illuminant_to_cct(code: u16) -> f32 {
    match code {
        17 => 2856.0, // Standard light A
        18 => 4874.0, // Standard light B
        19 => 6774.0, // Standard light C
        20 => 5503.0, // D55
        21 => 6504.0, // D65
        22 => 7504.0, // D75
        23 => 5003.0, // D50
        1 | 4 | 9 => 5500.0,
        2 | 14 => 4200.0,
        3 => 2850.0,
        10 => 6500.0,
        11 => 7500.0,
        12 => 6430.0,
        13 => 5000.0,
        15 => 3450.0,
        24 => 3200.0,
        _ => 5500.0,
    }
}

fn lerp_mat3(a: [[f32; 3]; 3], b: [[f32; 3]; 3], t: f32) -> [[f32; 3]; 3] {
    let one_minus_t = 1.0 - t;
    let mut out = [[0.0f32; 3]; 3];
    for i in 0..3 {
        for j in 0..3 {
            out[i][j] = one_minus_t * a[i][j] + t * b[i][j];
        }
    }
    out
}

fn mat3_mul(a: [[f32; 3]; 3], b: [[f32; 3]; 3]) -> [[f32; 3]; 3] {
    let mut out = [[0.0f32; 3]; 3];
    for i in 0..3 {
        for j in 0..3 {
            out[i][j] = a[i][0] * b[0][j] + a[i][1] * b[1][j] + a[i][2] * b[2][j];
        }
    }
    out
}

fn mat3_mul_vec(m: [[f32; 3]; 3], v: [f32; 3]) -> [f32; 3] {
    [
        m[0][0] * v[0] + m[0][1] * v[1] + m[0][2] * v[2],
        m[1][0] * v[0] + m[1][1] * v[1] + m[1][2] * v[2],
        m[2][0] * v[0] + m[2][1] * v[1] + m[2][2] * v[2],
    ]
}

fn invert_mat3(m: [[f32; 3]; 3]) -> Option<[[f32; 3]; 3]> {
    let m00 = m[0][0] as f64;
    let m01 = m[0][1] as f64;
    let m02 = m[0][2] as f64;
    let m10 = m[1][0] as f64;
    let m11 = m[1][1] as f64;
    let m12 = m[1][2] as f64;
    let m20 = m[2][0] as f64;
    let m21 = m[2][1] as f64;
    let m22 = m[2][2] as f64;

    let c00 = m11 * m22 - m12 * m21;
    let c01 = -(m10 * m22 - m12 * m20);
    let c02 = m10 * m21 - m11 * m20;

    let det = m00 * c00 + m01 * c01 + m02 * c02;
    if !det.is_finite() || det.abs() < 1e-7 {
        return None;
    }
    let inv_det = 1.0 / det;

    let c10 = -(m01 * m22 - m02 * m21);
    let c11 = m00 * m22 - m02 * m20;
    let c12 = -(m00 * m21 - m01 * m20);

    let c20 = m01 * m12 - m02 * m11;
    let c21 = -(m00 * m12 - m02 * m10);
    let c22 = m00 * m11 - m01 * m10;

    let out = [
        [
            (c00 * inv_det) as f32,
            (c10 * inv_det) as f32,
            (c20 * inv_det) as f32,
        ],
        [
            (c01 * inv_det) as f32,
            (c11 * inv_det) as f32,
            (c21 * inv_det) as f32,
        ],
        [
            (c02 * inv_det) as f32,
            (c12 * inv_det) as f32,
            (c22 * inv_det) as f32,
        ],
    ];
    for row in out {
        for v in row {
            if !v.is_finite() {
                return None;
            }
        }
    }
    Some(out)
}

fn normalize_rows_to_target(m: [[f32; 3]; 3], targets: [f32; 3]) -> Option<[[f32; 3]; 3]> {
    let mut out = [[0.0f32; 3]; 3];
    for i in 0..3 {
        let sum = m[i][0] + m[i][1] + m[i][2];
        if !sum.is_finite() || sum.abs() <= 1e-6 {
            return None;
        }
        let scale = targets[i] / sum;
        for j in 0..3 {
            let v = m[i][j] * scale;
            if !v.is_finite() {
                return None;
            }
            out[i][j] = v;
        }
    }
    Some(out)
}

fn normalize_rows_unit(m: [[f32; 3]; 3]) -> [[f32; 3]; 3] {
    normalize_rows_to_target(m, [1.0, 1.0, 1.0]).unwrap_or(IDENTITY_MAT3)
}

fn scale_cols(m: [[f32; 3]; 3], s: [f32; 3]) -> [[f32; 3]; 3] {
    let mut out = [[0.0f32; 3]; 3];
    for i in 0..3 {
        for j in 0..3 {
            out[i][j] = m[i][j] * s[j];
        }
    }
    out
}

fn scale_rows(m: [[f32; 3]; 3], s: [f32; 3]) -> [[f32; 3]; 3] {
    let mut out = [[0.0f32; 3]; 3];
    for i in 0..3 {
        for j in 0..3 {
            out[i][j] = m[i][j] * s[i];
        }
    }
    out
}

fn bradford_adapt(src_white: [f32; 3], dst_white: [f32; 3]) -> [[f32; 3]; 3] {
    let cone_src = mat3_mul_vec(BRADFORD, src_white);
    let cone_dst = mat3_mul_vec(BRADFORD, dst_white);
    let mut scale = [1.0f32; 3];
    for i in 0..3 {
        if cone_src[i].abs() <= 1e-6 || !cone_src[i].is_finite() || !cone_dst[i].is_finite() {
            return IDENTITY_MAT3;
        }
        scale[i] = cone_dst[i] / cone_src[i];
    }
    mat3_mul(BRADFORD_INV, scale_rows(BRADFORD, scale))
}

impl DcpProfile {
    /// Resolves dual-illuminant DNG matrices (`cam_to_prophoto` and `prophoto_to_dst`)
    /// for the given camera white-balance multipliers and destination display `ColorSpace`.
    pub fn compute_dcp_matrices(
        &self,
        wb_coeffs: [f32; 4],
        dst: ColorSpace,
    ) -> DcpResolvedMatrices {
        let wb_g_raw = if wb_coeffs[1].is_finite() && wb_coeffs[1] > 1e-6 {
            wb_coeffs[1]
        } else {
            1.0
        };
        let wb_r = if wb_coeffs[0].is_finite() && wb_coeffs[0] > 1e-6 {
            wb_coeffs[0] / wb_g_raw
        } else {
            1.0
        };
        let wb_g = 1.0f32;
        let wb_b = if wb_coeffs[2].is_finite() && wb_coeffs[2] > 1e-6 {
            wb_coeffs[2] / wb_g_raw
        } else {
            1.0
        };
        let cam_n = [1.0 / wb_r, 1.0 / wb_g, 1.0 / wb_b];

        // DNG Spec Section 6: 6-iteration McCamy CCT interpolation weight `g`
        let g = if let Some(cm2) = self.color_matrix_2 {
            let t1 = illuminant_to_cct(self.illuminant_1);
            let t2 = illuminant_to_cct(self.illuminant_2.unwrap_or(21));
            let inv_t1 = 1.0 / t1;
            let inv_t2 = 1.0 / t2;
            let denom_inv_t = inv_t2 - inv_t1;
            if denom_inv_t.abs() < 1e-9 {
                0.0
            } else {
                let mut weight = 0.5f32;
                for _ in 0..6 {
                    let cm = lerp_mat3(self.color_matrix_1, cm2, weight);
                    let Some(inv_cm) = invert_mat3(cm) else {
                        break;
                    };
                    let xyz = mat3_mul_vec(inv_cm, cam_n);
                    let sum = xyz[0] + xyz[1] + xyz[2];
                    if !sum.is_finite() || sum <= 1e-9 {
                        break;
                    }
                    let x = xyz[0] / sum;
                    let y = xyz[1] / sum;
                    let dy = 0.1858 - y;
                    if dy.abs() < 1e-6 {
                        break;
                    }
                    let n = (x - 0.3320) / dy;
                    let cct = 449.0 * n * n * n + 3525.0 * n * n + 6823.3 * n + 5520.33;
                    if !cct.is_finite() || cct <= 100.0 {
                        break;
                    }
                    weight = ((1.0 / cct - inv_t1) / denom_inv_t).clamp(0.0, 1.0);
                }
                weight
            }
        } else {
            0.0
        };

        let forward_cam_to_prophoto = self.forward_matrix_1.and_then(|fm1| {
            let fm = match self.forward_matrix_2 {
                Some(fm2) if self.color_matrix_2.is_some() => lerp_mat3(fm1, fm2, g),
                _ => fm1,
            };
            let _ = invert_mat3(fm)?;
            let fm_norm = normalize_rows_to_target(fm, D50_XYZ)?;
            let raw_prophoto = mat3_mul(XYZ_D50_TO_PROPHOTO, fm_norm);
            Some(normalize_rows_unit(raw_prophoto))
        });

        let cam_to_prophoto = if let Some(m) = forward_cam_to_prophoto {
            m
        } else {
            let cm = match self.color_matrix_2 {
                Some(cm2) => lerp_mat3(self.color_matrix_1, cm2, g),
                None => self.color_matrix_1,
            };
            if let Some(inv_cm) = invert_mat3(cm) {
                let xyz_white = mat3_mul_vec(inv_cm, cam_n);
                let src_white = if xyz_white[1].is_finite() && xyz_white[1].abs() > 1e-6 {
                    [
                        xyz_white[0] / xyz_white[1],
                        1.0,
                        xyz_white[2] / xyz_white[1],
                    ]
                } else {
                    D50_XYZ
                };
                let adapt = bradford_adapt(src_white, D50_XYZ);
                let cam_wb_to_xyz = mat3_mul(adapt, scale_cols(inv_cm, cam_n));
                let raw_prophoto = mat3_mul(XYZ_D50_TO_PROPHOTO, cam_wb_to_xyz);
                normalize_rows_unit(raw_prophoto)
            } else {
                IDENTITY_MAT3
            }
        };

        let prophoto_to_xyz_d65 = mat3_mul(BRADFORD_D50_TO_D65, PROPHOTO_TO_XYZ_D50);
        let xyz_d65_to_dst = crate::color::xyz_d65_to_rgb_matrix(dst);
        let raw_prophoto_to_dst = mat3_mul(xyz_d65_to_dst, prophoto_to_xyz_d65);
        let prophoto_to_dst = normalize_rows_unit(raw_prophoto_to_dst);

        DcpResolvedMatrices {
            cam_to_prophoto,
            prophoto_to_dst,
            illuminant_weight: g,
        }
    }
}

fn resolve_dcp_library_root_from(
    env_profiles: Option<&std::ffi::OsStr>,
    portable_exe_dir: Option<&Path>,
    user_data_base: Option<PathBuf>,
) -> PathBuf {
    if let Some(val) = env_profiles {
        if let Some(s) = val.to_str() {
            let trimmed = s.trim();
            if !trimmed.is_empty() {
                return PathBuf::from(trimmed);
            }
        } else if !val.is_empty() {
            return PathBuf::from(val);
        }
    }
    if let Some(exe_dir) = portable_exe_dir {
        let portable_profiles = exe_dir.join("profiles");
        if portable_profiles.join(INDEX_FILENAME).is_file() {
            return portable_profiles;
        }
    }
    user_data_base
        .map(|base| base.join("rawpicker").join("profiles"))
        .unwrap_or_else(|| PathBuf::from("profiles"))
}

/// Resolves the root directory of rawpicker's own DCP profile library.
///
/// Priority order:
/// 1. `RAWPICKER_PROFILES` env var (if set and non-empty trimmed).
/// 2. On non-macOS targets, `<exe_dir>/profiles` only when `<exe_dir>/profiles/index.tsv` exists.
/// 3. Standard per-user OS data dir (`data_base_dir()/rawpicker/profiles`), or fallback `profiles`.
pub fn dcp_library_root() -> PathBuf {
    let env_profiles = std::env::var_os("RAWPICKER_PROFILES");
    #[cfg(not(target_os = "macos"))]
    let exe_path = std::env::current_exe().ok();
    #[cfg(not(target_os = "macos"))]
    let portable_exe_dir = exe_path.as_deref().and_then(Path::parent);
    #[cfg(target_os = "macos")]
    let portable_exe_dir: Option<&Path> = None;

    resolve_dcp_library_root_from(
        env_profiles.as_deref(),
        portable_exe_dir,
        crate::triage::data_base_dir(),
    )
}

static INDEX_GENERATION: AtomicU64 = AtomicU64::new(1);

fn library_index_cache() -> &'static Mutex<HashMap<PathBuf, Option<DcpLibraryIndex>>> {
    static CACHE: OnceLock<Mutex<HashMap<PathBuf, Option<DcpLibraryIndex>>>> = OnceLock::new();
    CACHE.get_or_init(|| Mutex::new(HashMap::new()))
}

/// Returns the monotonic library-index generation counter (starts at `1`).
pub fn library_index_generation() -> u64 {
    INDEX_GENERATION.load(Ordering::Acquire)
}

/// Clears the cached `index.tsv` map and increments `INDEX_GENERATION`, returning
/// the new generation value.
pub fn invalidate_library_index_cache() -> u64 {
    let mut guard = library_index_cache()
        .lock()
        .unwrap_or_else(|e| e.into_inner());
    guard.clear();
    drop(guard);
    INDEX_GENERATION
        .fetch_add(1, Ordering::AcqRel)
        .wrapping_add(1)
}

fn cached_library_index(root: &Path) -> Option<DcpLibraryIndex> {
    let mut guard = library_index_cache()
        .lock()
        .unwrap_or_else(|e| e.into_inner());
    if let Some(cached) = guard.get(root) {
        return cached.clone();
    }
    let loaded = DcpLibraryIndex::load_from_root(root);
    guard.insert(root.to_path_buf(), loaded.clone());
    loaded
}

/// Returns `true` if `root` contains a readable `index.tsv`.
pub fn library_available(root: &Path) -> bool {
    cached_library_index(root).is_some()
}

/// Returns `(unique_vendor_count, model_count)` from the cached library index, if present.
pub fn library_stats(root: &Path) -> Option<(usize, usize)> {
    cached_library_index(root).map(|idx| idx.stats())
}

/// Resolves the library `<root>/<Vendor>/<Model>` directory for `(make, model)`
/// using the cached `index.tsv`.
pub fn library_model_dir(root: &Path, make: &str, model: &str) -> Option<PathBuf> {
    if model.trim().is_empty() {
        return None;
    }
    let index = cached_library_index(root)?;
    index.resolve_model_dir(root, make, model)
}

fn nikon_picture_control_suffixes(picture_control_base: Option<&str>) -> &'static [&'static str] {
    let Some(raw) = picture_control_base else {
        return &[" camera standard.dcp"];
    };
    match raw.trim().to_ascii_uppercase().as_str() {
        "STANDARD" => &[" camera standard.dcp"],
        "NEUTRAL" => &[" camera neutral.dcp"],
        "VIVID" => &[" camera vivid.dcp"],
        "LANDSCAPE" => &[" camera landscape.dcp"],
        "PORTRAIT" => &[" camera portrait.dcp"],
        "FLAT" => &[" camera flat.dcp"],
        "MONOCHROME" => &[" camera monochrome.dcp"],
        "DEEP TONE MONOCHROME" => {
            &[" camera deep tone monochrome.dcp", " camera monochrome.dcp"]
        }
        "FLAT MONOCHROME" => &[" camera flat monochrome.dcp", " camera monochrome.dcp"],
        "RICH TONE PORTRAIT" => &[" camera rich tone portrait.dcp"],
        _ => &[" camera standard.dcp"],
    }
}

fn sony_creative_style_suffixes(creative_style: Option<&str>) -> &'static [&'static str] {
    let Some(raw) = creative_style else {
        return &[" camera st.dcp", " camera standard.dcp"];
    };
    match raw.trim().to_ascii_uppercase().as_str() {
        "STANDARD" | "ST" => &[" camera st.dcp", " camera standard.dcp"],
        "NEUTRAL" | "NT" => &[" camera nt.dcp", " camera neutral.dcp"],
        "VIVID" | "VV" => &[" camera vv.dcp", " camera vivid.dcp"],
        "VIVID2" | "VV2" => &[" camera vv2.dcp", " camera vivid 2.dcp"],
        "FL" => &[" camera fl.dcp"],
        "IN" => &[" camera in.dcp"],
        "SH" => &[" camera sh.dcp"],
        "PT" | "PORTRAIT" => &[" camera pt.dcp", " camera portrait.dcp"],
        "BW" | "B&W" | "MONOCHROME" => &[" camera bw.dcp", " camera monochrome.dcp"],
        "LANDSCAPE" => &[" camera landscape.dcp"],
        "DEEP" => &[" camera deep.dcp"],
        "LIGHT" => &[" camera light.dcp"],
        "CLEAR" => &[" camera clear.dcp"],
        _ => &[" camera st.dcp", " camera standard.dcp"],
    }
}

fn canon_picture_style_suffixes(picture_style: Option<&str>) -> &'static [&'static str] {
    let Some(raw) = picture_style else {
        return &[" camera standard.dcp"];
    };
    match raw.trim().to_ascii_uppercase().as_str() {
        "STANDARD" => &[" camera standard.dcp"],
        "PORTRAIT" => &[" camera portrait.dcp"],
        "LANDSCAPE" => &[" camera landscape.dcp"],
        "NEUTRAL" => &[" camera neutral.dcp"],
        "FAITHFUL" => &[" camera faithful.dcp"],
        "MONOCHROME" => &[" camera monochrome.dcp"],
        "FINE DETAIL" => &[" camera fine detail.dcp"],
        _ => &[" camera standard.dcp"],
    }
}

fn olympus_picture_mode_suffixes(picture_mode: Option<&str>) -> &'static [&'static str] {
    let Some(raw) = picture_mode else {
        return &[" camera natural.dcp"];
    };
    match raw.trim().to_ascii_uppercase().as_str() {
        "NATURAL" => &[" camera natural.dcp"],
        "VIVID" => &[" camera vivid.dcp"],
        "MUTED" => &[" camera muted.dcp"],
        "PORTRAIT" | "E-PORTRAIT" => &[" camera portrait.dcp"],
        "I-ENHANCE" => &[" camera i-enhance.dcp"],
        "MONOTONE"
        | "MONOCHROME PROFILE 1"
        | "MONOCHROME PROFILE 2"
        | "MONOCHROME PROFILE 3" => &[" camera monotone.dcp", " camera monochrome.dcp"],
        "FLAT" => &[" camera flat.dcp"],
        _ => &[" camera natural.dcp"],
    }
}

fn push_dcp_suffix_variants(out: &mut Vec<String>, suffix_lower: &str) {
    if let Some(stem) = suffix_lower.strip_suffix(".dcp") {
        let v4 = format!("{stem} v4.dcp");
        if !out.contains(&v4) {
            out.push(v4);
        }
    }
    let plain = suffix_lower.to_string();
    if !out.contains(&plain) {
        out.push(plain);
    }
}

fn collect_dcps_from_dir(dir: &Path, out: &mut Vec<PathBuf>) {
    let Ok(entries) = fs::read_dir(dir) else {
        return;
    };
    for entry_res in entries {
        let Ok(entry) = entry_res else {
            continue;
        };
        let path = entry.path();
        if !path.is_file() {
            continue;
        }
        if path
            .file_name()
            .and_then(|n| n.to_str())
            .is_some_and(is_dcp_file_name)
        {
            out.push(path);
        }
    }
}

fn dedup_and_sort_dcp_paths(paths: Vec<PathBuf>) -> Vec<PathBuf> {
    let mut seen_names: Vec<String> = Vec::new();
    let mut deduped: Vec<PathBuf> = Vec::new();
    for path in paths {
        let Some(name) = path.file_name().and_then(|n| n.to_str()) else {
            continue;
        };
        if !is_dcp_file_name(name) {
            continue;
        }
        let lower = name.to_ascii_lowercase();
        if seen_names.iter().any(|existing| existing == &lower) {
            continue;
        }
        seen_names.push(lower);
        deduped.push(path);
    }

    deduped.sort_by(|a, b| {
        let an = a.file_name().and_then(|n| n.to_str()).unwrap_or("");
        let bn = b.file_name().and_then(|n| n.to_str()).unwrap_or("");
        an.to_ascii_lowercase()
            .cmp(&bn.to_ascii_lowercase())
            .then_with(|| an.cmp(bn))
            .then_with(|| a.cmp(b))
    });
    deduped
}

/// Lists all `.dcp` profiles inside the model's directory in `root`,
/// de-duplicated and sorted by file name.
pub fn list_camera_dcps_in_root(root: &Path, make: &str, model: &str) -> Vec<PathBuf> {
    if model.trim().is_empty() {
        return Vec::new();
    }
    let Some(model_dir) = library_model_dir(root, make, model) else {
        return Vec::new();
    };
    let mut found = Vec::new();
    collect_dcps_from_dir(&model_dir, &mut found);
    dedup_and_sort_dcp_paths(found)
}

/// Lists all `.dcp` profiles available in rawpicker's DCP library for `(make, model)`.
pub fn list_camera_dcps(make: &str, model: &str) -> Vec<PathBuf> {
    list_camera_dcps_in_root(&dcp_library_root(), make, model)
}

fn is_safe_plain_filename(name: &str) -> bool {
    if name.is_empty()
        || name == "."
        || name == ".."
        || name.starts_with('.')
        || name.contains('/')
        || name.contains('\\')
        || name.contains(':')
        || name.contains('\0')
    {
        return false;
    }
    let mut comps = Path::new(name).components();
    matches!(comps.next(), Some(std::path::Component::Normal(_))) && comps.next().is_none()
}

fn find_file_case_insensitive(dir: &Path, target_name: &str) -> Option<PathBuf> {
    if !is_safe_plain_filename(target_name) {
        return None;
    }
    let mut ci_match: Option<PathBuf> = None;
    let entries = fs::read_dir(dir).ok()?;
    for entry_res in entries {
        let Ok(entry) = entry_res else {
            continue;
        };
        let path = entry.path();
        if path.parent() != Some(dir) || !path.is_file() {
            continue;
        }
        let Some(name) = path.file_name().and_then(|n| n.to_str()) else {
            continue;
        };
        if name == target_name {
            return Some(path);
        }
        if ci_match.is_none() && name.eq_ignore_ascii_case(target_name) {
            ci_match = Some(path);
        }
    }
    ci_match
}

fn find_dcp_by_suffix_case_insensitive(files: &[PathBuf], suffix_lower: &str) -> Option<PathBuf> {
    files.iter().find_map(|path| {
        let name = path.file_name()?.to_str()?;
        name.to_ascii_lowercase()
            .ends_with(suffix_lower)
            .then(|| path.clone())
    })
}

/// Auto-discovers a matching `.dcp` profile inside `root` for `(make, model)`.
///
/// Searches only the resolved `<root>/<Vendor>/<Model>` directory:
/// 1. Custom `<picture_control_name>.dcp` inside that model dir (if provided)
/// 2. `* Camera <Look> v4.dcp`, then `* Camera <Look>.dcp`
/// 3. `* Camera Standard v4.dcp`, then `* Camera Standard.dcp`
/// 4. `* Adobe Standard.dcp`
pub fn find_camera_dcp_in_root(
    root: &Path,
    make: &str,
    model: &str,
    picture_control_name: Option<&str>,
    picture_control_base: Option<&str>,
) -> Option<PathBuf> {
    if model.trim().is_empty() {
        return None;
    }
    let model_dir = library_model_dir(root, make, model)?;

    if let Some(name_raw) = picture_control_name {
        let trimmed = name_raw.trim();
        if !trimmed.is_empty() && is_safe_plain_filename(trimmed) {
            let custom_target = if trimmed.as_bytes().len() >= 4
                && trimmed.as_bytes()[trimmed.len() - 4..].eq_ignore_ascii_case(b".dcp")
            {
                trimmed.to_string()
            } else {
                format!("{trimmed}.dcp")
            };
            if is_safe_plain_filename(&custom_target) {
                if let Some(found) = find_file_case_insensitive(&model_dir, &custom_target) {
                    return Some(found);
                }
            }
        }
    }

    let mut files = Vec::new();
    collect_dcps_from_dir(&model_dir, &mut files);
    let files = dedup_and_sort_dcp_paths(files);
    if files.is_empty() {
        return None;
    }

    let mut suffixes = Vec::with_capacity(8);
    match vendor_from_make(make) {
        Vendor::Sony => {
            for &cand in sony_creative_style_suffixes(picture_control_base) {
                push_dcp_suffix_variants(&mut suffixes, cand);
            }
            push_dcp_suffix_variants(&mut suffixes, " camera standard.dcp");
            push_dcp_suffix_variants(&mut suffixes, " camera st.dcp");
            suffixes.push(" adobe standard.dcp".to_string());
        }
        Vendor::Canon => {
            for &cand in canon_picture_style_suffixes(picture_control_base) {
                push_dcp_suffix_variants(&mut suffixes, cand);
            }
            push_dcp_suffix_variants(&mut suffixes, " camera standard.dcp");
            suffixes.push(" adobe standard.dcp".to_string());
        }
        Vendor::Olympus => {
            for &cand in olympus_picture_mode_suffixes(picture_control_base) {
                push_dcp_suffix_variants(&mut suffixes, cand);
            }
            push_dcp_suffix_variants(&mut suffixes, " camera natural.dcp");
            push_dcp_suffix_variants(&mut suffixes, " camera standard.dcp");
            suffixes.push(" adobe standard.dcp".to_string());
        }
        Vendor::Nikon | Vendor::Other => {
            for &cand in nikon_picture_control_suffixes(picture_control_base) {
                push_dcp_suffix_variants(&mut suffixes, cand);
            }
            push_dcp_suffix_variants(&mut suffixes, " camera standard.dcp");
            suffixes.push(" adobe standard.dcp".to_string());
        }
    }

    for suffix in &suffixes {
        if let Some(found) = find_dcp_by_suffix_case_insensitive(&files, suffix) {
            return Some(found);
        }
    }

    None
}

/// Auto-discovers a matching `.dcp` profile in rawpicker's DCP library for `(make, model)`.
pub fn find_camera_dcp(
    make: &str,
    model: &str,
    picture_control_name: Option<&str>,
    picture_control_base: Option<&str>,
) -> Option<PathBuf> {
    find_camera_dcp_in_root(
        &dcp_library_root(),
        make,
        model,
        picture_control_name,
        picture_control_base,
    )
}

#[cfg(test)]
mod tests {
    use super::*;

    struct RawIfdEntry {
        tag: u16,
        field_type: u16,
        count: u32,
        data: Vec<u8>,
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

    fn i32_bytes(v: i32, le: bool) -> Vec<u8> {
        if le {
            v.to_le_bytes().to_vec()
        } else {
            v.to_be_bytes().to_vec()
        }
    }

    fn srational_bytes(num: i32, den: i32, le: bool) -> Vec<u8> {
        let mut out = i32_bytes(num, le);
        out.extend_from_slice(&i32_bytes(den, le));
        out
    }

    fn srational_mat3_bytes(m: [[f32; 3]; 3], scale: i32, le: bool) -> Vec<u8> {
        let mut out = Vec::with_capacity(9 * 8);
        for row in m {
            for v in row {
                let num = (v * scale as f32).round() as i32;
                out.extend_from_slice(&srational_bytes(num, scale, le));
            }
        }
        out
    }

    fn f32_slice_bytes(vals: &[f32], le: bool) -> Vec<u8> {
        let mut out = Vec::with_capacity(vals.len() * 4);
        for &v in vals {
            out.extend_from_slice(&u32_bytes(v.to_bits(), le));
        }
        out
    }

    fn u32_slice_bytes(vals: &[u32], le: bool) -> Vec<u8> {
        let mut out = Vec::with_capacity(vals.len() * 4);
        for &v in vals {
            out.extend_from_slice(&u32_bytes(v, le));
        }
        out
    }

    fn build_synthetic_dcp(magic: u16, le: bool, entries: &[RawIfdEntry]) -> Vec<u8> {
        let mut buf = Vec::new();
        buf.extend_from_slice(if le { b"II" } else { b"MM" });
        buf.extend_from_slice(&u16_bytes(magic, le));
        buf.extend_from_slice(&u32_bytes(8, le));

        let count_u16 = entries.len() as u16;
        buf.extend_from_slice(&u16_bytes(count_u16, le));

        let table_len = entries.len() * 12 + 4;
        let mut data_cursor = buf.len() + table_len;
        let mut extra = Vec::new();

        for e in entries {
            buf.extend_from_slice(&u16_bytes(e.tag, le));
            buf.extend_from_slice(&u16_bytes(e.field_type, le));
            buf.extend_from_slice(&u32_bytes(e.count, le));
            if e.data.len() <= 4 {
                let mut padded = [0u8; 4];
                padded[..e.data.len()].copy_from_slice(&e.data);
                buf.extend_from_slice(&padded);
            } else {
                buf.extend_from_slice(&u32_bytes(data_cursor as u32, le));
                extra.extend_from_slice(&e.data);
                data_cursor += e.data.len();
            }
        }

        buf.extend_from_slice(&u32_bytes(0, le));
        buf.extend_from_slice(&extra);
        buf
    }

    fn row_sums(m: &[[f32; 3]; 3]) -> [f32; 3] {
        [
            m[0][0] + m[0][1] + m[0][2],
            m[1][0] + m[1][1] + m[1][2],
            m[2][0] + m[2][1] + m[2][2],
        ]
    }

    #[test]
    fn test_parse_synthetic_dcp_and_neutral_preservation() {
        // Representative StdA & D65 ColorMatrix + ForwardMatrix values
        let cm1 = [
            [0.95, -0.30, -0.05],
            [-0.45, 1.30, 0.15],
            [-0.08, 0.18, 0.72],
        ];
        let cm2 = [
            [0.84, -0.25, -0.08],
            [-0.42, 1.25, 0.17],
            [-0.06, 0.16, 0.68],
        ];
        let fm1 = [
            [0.72, 0.18, 0.06422],
            [0.24, 0.72, 0.04],
            [0.02, 0.08, 0.72521],
        ];
        let fm2 = [
            [0.68, 0.21, 0.07422],
            [0.22, 0.74, 0.04],
            [0.01, 0.07, 0.74521],
        ];

        let look_data: Vec<f32> = (0..24).map(|i| i as f32 * 0.1).collect();
        let tone_curve = [0.0f32, 0.0, 0.25, 0.18, 0.5, 0.5, 0.75, 0.82, 1.0, 1.0];
        let name = b"Nikon Z 8 Camera Standard\0";

        let dcp_bytes = build_synthetic_dcp(
            TIFF_MAGIC_DCP,
            true,
            &[
                RawIfdEntry {
                    tag: TAG_COLOR_MATRIX_1,
                    field_type: 10,
                    count: 9,
                    data: srational_mat3_bytes(cm1, 10_000, true),
                },
                RawIfdEntry {
                    tag: TAG_COLOR_MATRIX_2,
                    field_type: 10,
                    count: 9,
                    data: srational_mat3_bytes(cm2, 10_000, true),
                },
                RawIfdEntry {
                    tag: TAG_CALIBRATION_ILLUMINANT_1,
                    field_type: 3,
                    count: 1,
                    data: u16_bytes(17, true),
                },
                RawIfdEntry {
                    tag: TAG_CALIBRATION_ILLUMINANT_2,
                    field_type: 3,
                    count: 1,
                    data: u16_bytes(21, true),
                },
                RawIfdEntry {
                    tag: TAG_PROFILE_NAME,
                    field_type: 2,
                    count: name.len() as u32,
                    data: name.to_vec(),
                },
                RawIfdEntry {
                    tag: TAG_PROFILE_TONE_CURVE,
                    field_type: 11,
                    count: tone_curve.len() as u32,
                    data: f32_slice_bytes(&tone_curve, true),
                },
                RawIfdEntry {
                    tag: TAG_FORWARD_MATRIX_1,
                    field_type: 10,
                    count: 9,
                    data: srational_mat3_bytes(fm1, 100_000, true),
                },
                RawIfdEntry {
                    tag: TAG_FORWARD_MATRIX_2,
                    field_type: 10,
                    count: 9,
                    data: srational_mat3_bytes(fm2, 100_000, true),
                },
                RawIfdEntry {
                    tag: TAG_PROFILE_LOOK_TABLE_DIMS,
                    field_type: 4,
                    count: 3,
                    data: u32_slice_bytes(&[2, 2, 2], true),
                },
                RawIfdEntry {
                    tag: TAG_PROFILE_LOOK_TABLE_DATA,
                    field_type: 11,
                    count: look_data.len() as u32,
                    data: f32_slice_bytes(&look_data, true),
                },
                RawIfdEntry {
                    tag: TAG_PROFILE_LOOK_TABLE_ENCODING,
                    field_type: 4,
                    count: 1,
                    data: u32_bytes(1, true),
                },
                RawIfdEntry {
                    tag: TAG_BASELINE_EXPOSURE_OFFSET,
                    field_type: 10,
                    count: 1,
                    data: srational_bytes(-2, 10, true),
                },
            ],
        );

        let profile = parse_dcp(&dcp_bytes).expect("synthetic DCP should parse");
        assert_eq!(profile.profile_name, "Nikon Z 8 Camera Standard");
        assert_eq!(profile.illuminant_1, 17);
        assert_eq!(profile.illuminant_2, Some(21));
        assert!((profile.baseline_exposure_offset - (-0.2)).abs() <= 1e-6);
        assert!(profile.color_matrix_2.is_some());
        assert!(profile.forward_matrix_1.is_some());
        assert!(profile.forward_matrix_2.is_some());
        assert_eq!(profile.look_table_dims, [2, 2, 2]);
        assert_eq!(profile.look_table_data.len(), 24);
        assert_eq!(profile.look_table_encoding, 1);
        assert!(profile.has_tone_curve);
        assert_eq!(profile.tone_curve_lut.len(), 1024);
        assert!((profile.tone_curve_lut[0] - 0.0).abs() <= 1e-5);
        assert!((profile.tone_curve_lut[1023] - 1.0).abs() <= 1e-5);
        assert!((profile.tone_curve_lut[512] - 0.5).abs() <= 2e-3);

        let wb = [2.05, 1.0, 1.48, 1.0];
        for dst in [
            ColorSpace::Srgb,
            ColorSpace::DisplayP3,
            ColorSpace::AdobeRgb,
        ] {
            let resolved = profile.compute_dcp_matrices(wb, dst);
            assert!((0.0..=1.0).contains(&resolved.illuminant_weight));
            for s in row_sums(&resolved.cam_to_prophoto) {
                assert!(
                    (s - 1.0).abs() <= 1e-5,
                    "cam_to_prophoto row sum {s} != 1.0 for {dst:?}"
                );
            }
            for s in row_sums(&resolved.prophoto_to_dst) {
                assert!(
                    (s - 1.0).abs() <= 1e-5,
                    "prophoto_to_dst row sum {s} != 1.0 for {dst:?}"
                );
            }

            let neutral = [1.0f32, 1.0, 1.0];
            let pro = mat3_mul_vec(resolved.cam_to_prophoto, neutral);
            let out = mat3_mul_vec(resolved.prophoto_to_dst, pro);
            for ch in out {
                assert!(
                    (ch - 1.0).abs() <= 1e-5,
                    "neutral (1,1,1) -> {out:?} failed for {dst:?}"
                );
            }
        }
    }

    #[test]
    fn test_color_matrix_fallback_big_endian_and_malformed() {
        let cm1 = [
            [0.90, -0.25, -0.05],
            [-0.40, 1.25, 0.15],
            [-0.05, 0.15, 0.70],
        ];
        let dcp_be = build_synthetic_dcp(
            TIFF_MAGIC_STANDARD,
            false,
            &[RawIfdEntry {
                tag: TAG_COLOR_MATRIX_1,
                field_type: 10,
                count: 9,
                data: srational_mat3_bytes(cm1, 1000, false),
            }],
        );
        let profile = parse_dcp(&dcp_be).expect("BE standard-magic DCP should parse");
        assert!(!profile.has_tone_curve);
        assert_eq!(profile.tone_curve_lut.len(), 1024);
        assert_eq!(profile.illuminant_1, 17);
        assert_eq!(profile.illuminant_2, None);

        let wb = [1.9, 1.0, 1.5, 1.0];
        for dst in [
            ColorSpace::Srgb,
            ColorSpace::DisplayP3,
            ColorSpace::AdobeRgb,
        ] {
            let resolved = profile.compute_dcp_matrices(wb, dst);
            assert_eq!(resolved.illuminant_weight, 0.0);
            for s in row_sums(&resolved.cam_to_prophoto) {
                assert!((s - 1.0).abs() <= 1e-5);
            }
            for s in row_sums(&resolved.prophoto_to_dst) {
                assert!((s - 1.0).abs() <= 1e-5);
            }
        }

        // Malformed inputs must fail cleanly without panicking
        assert!(parse_dcp(&[]).is_err());
        assert!(parse_dcp(b"II\x52\x43\xFF\x00\x00\x00").is_err());
        assert!(parse_dcp(b"XX\x52\x43\x08\x00\x00\x00").is_err());
        assert!(parse_dcp(b"II\x99\x99\x08\x00\x00\x00").is_err());
    }

    #[test]
    fn test_picture_control_look_name_mapping() {
        assert_eq!(
            nikon_picture_control_suffixes(Some("standard")),
            &[" camera standard.dcp"]
        );
        assert_eq!(
            nikon_picture_control_suffixes(Some("NEUTRAL")),
            &[" camera neutral.dcp"]
        );
        assert_eq!(
            nikon_picture_control_suffixes(Some("Vivid")),
            &[" camera vivid.dcp"]
        );
        assert_eq!(
            nikon_picture_control_suffixes(Some("LANDSCAPE")),
            &[" camera landscape.dcp"]
        );
        assert_eq!(
            nikon_picture_control_suffixes(Some("PORTRAIT")),
            &[" camera portrait.dcp"]
        );
        assert_eq!(
            nikon_picture_control_suffixes(Some("FLAT")),
            &[" camera flat.dcp"]
        );
        assert_eq!(
            nikon_picture_control_suffixes(Some("MONOCHROME")),
            &[" camera monochrome.dcp"]
        );
        assert_eq!(
            nikon_picture_control_suffixes(Some("Deep Tone Monochrome")),
            &[" camera deep tone monochrome.dcp", " camera monochrome.dcp"]
        );
        assert_eq!(
            nikon_picture_control_suffixes(Some("Flat Monochrome")),
            &[" camera flat monochrome.dcp", " camera monochrome.dcp"]
        );
        assert_eq!(
            nikon_picture_control_suffixes(Some("Rich Tone Portrait")),
            &[" camera rich tone portrait.dcp"]
        );
        assert_eq!(
            nikon_picture_control_suffixes(Some("CUSTOM_UNKNOWN")),
            &[" camera standard.dcp"]
        );
        assert_eq!(
            nikon_picture_control_suffixes(None),
            &[" camera standard.dcp"]
        );
    }

    #[test]
    fn test_read_unique_camera_model_synthetic() {
        let cm1 = [[1.0, 0.0, 0.0], [0.0, 1.0, 0.0], [0.0, 0.0, 1.0]];
        let dcp_le = build_synthetic_dcp(
            TIFF_MAGIC_DCP,
            true,
            &[
                RawIfdEntry {
                    tag: TAG_UNIQUE_CAMERA_MODEL,
                    field_type: 2,
                    count: 12,
                    data: b"Nikon D300S\0".to_vec(),
                },
                RawIfdEntry {
                    tag: TAG_COLOR_MATRIX_1,
                    field_type: 10,
                    count: 9,
                    data: srational_mat3_bytes(cm1, 1000, true),
                },
            ],
        );
        assert_eq!(
            read_unique_camera_model(&dcp_le),
            Some("Nikon D300S".to_string())
        );

        let dcp_be = build_synthetic_dcp(
            TIFF_MAGIC_STANDARD,
            false,
            &[RawIfdEntry {
                tag: TAG_UNIQUE_CAMERA_MODEL,
                field_type: 2,
                count: 10,
                data: b"NIKON Z 8\0".to_vec(),
            }],
        );
        assert_eq!(
            read_unique_camera_model(&dcp_be),
            Some("NIKON Z 8".to_string())
        );

        let dcp_missing = build_synthetic_dcp(
            TIFF_MAGIC_DCP,
            true,
            &[RawIfdEntry {
                tag: TAG_COLOR_MATRIX_1,
                field_type: 10,
                count: 9,
                data: srational_mat3_bytes(cm1, 1000, true),
            }],
        );
        assert_eq!(read_unique_camera_model(&dcp_missing), None);
        assert_eq!(read_unique_camera_model(&[]), None);
    }

    #[test]
    fn test_strip_nikon_prefix_utf8_safe_and_blank_model() {
        assert_eq!(crate::dcp_library::strip_nikon_prefix("abcdeé"), "abcdeé");
        assert_eq!(crate::dcp_library::strip_nikon_prefix("NIKON Z 8"), "Z 8");
        assert_eq!(
            crate::dcp_library::strip_nikon_prefix("  nikon   D300S "),
            "D300S"
        );
        let root = Path::new("/nonexistent_rawpicker_dcp_root");
        assert!(!library_available(root));
        assert!(find_camera_dcp_in_root(
            root,
            "NIKON CORPORATION",
            "",
            Some("Standard"),
            Some("Standard")
        )
        .is_none());
        assert!(find_camera_dcp_in_root(
            root,
            "NIKON CORPORATION",
            "   \t ",
            Some("Standard"),
            Some("Standard")
        )
        .is_none());
    }

    #[test]
    fn test_dedup_and_sort_dcp_paths_pure() {
        let inputs = vec![
            PathBuf::from("/a/Nikon D300S Camera Vivid.DCP"),
            PathBuf::from("/b/readme.txt"),
            PathBuf::from("/a/Nikon D300S Camera Neutral.dcp"),
            PathBuf::from("/c/nikon d300s camera neutral.dcp"),
            PathBuf::from("/a/Nikon D300S Adobe Standard.dcp"),
        ];
        let out = dedup_and_sort_dcp_paths(inputs);
        let names: Vec<&str> = out
            .iter()
            .filter_map(|p| p.file_name().and_then(|n| n.to_str()))
            .collect();
        assert_eq!(
            names,
            vec![
                "Nikon D300S Adobe Standard.dcp",
                "Nikon D300S Camera Neutral.dcp",
                "Nikon D300S Camera Vivid.DCP",
            ]
        );
    }

    #[test]
    fn test_library_lookup_and_find_in_temp_dir() {
        struct TempDirGuard(PathBuf);
        impl Drop for TempDirGuard {
            fn drop(&mut self) {
                let _ = fs::remove_dir_all(&self.0);
            }
        }

        let unique = format!(
            "rawpicker_dcp_lib_lookup_{}_{}",
            std::process::id(),
            std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .map(|d| d.as_nanos())
                .unwrap_or(0)
        );
        let root = std::env::temp_dir().join(unique);
        let _guard = TempDirGuard(root.clone());

        let d300s_dir = root.join("Nikon").join("D300S");
        let z8_dir = root.join("Nikon").join("Z 8");
        fs::create_dir_all(&d300s_dir).unwrap();
        fs::create_dir_all(&z8_dir).unwrap();

        fs::write(d300s_dir.join("Nikon D300S Camera Neutral v4.dcp"), b"").unwrap();
        fs::write(d300s_dir.join("Nikon D300S Camera Standard.dcp"), b"").unwrap();
        fs::write(d300s_dir.join("Nikon D300S Adobe Standard.dcp"), b"").unwrap();
        fs::write(d300s_dir.join("My Custom PC.dcp"), b"").unwrap();
        fs::write(d300s_dir.join("ignore.txt"), b"").unwrap();

        fs::write(z8_dir.join("NIKON Z 8 Camera Standard.dcp"), b"").unwrap();

        fs::write(
            root.join("index.tsv"),
            "# UniqueCameraModel\tVendor/Model\nNIKON Z 8\tNikon/Z 8\nNikon D300S\tNikon/D300S\n",
        )
        .unwrap();

        assert!(library_available(&root));
        assert_eq!(
            library_model_dir(&root, "NIKON CORPORATION", "NIKON D300S"),
            Some(d300s_dir.clone())
        );

        let listed = list_camera_dcps_in_root(&root, "NIKON CORPORATION", "NIKON D300S");
        let names: Vec<&str> = listed
            .iter()
            .filter_map(|p| p.file_name().and_then(|n| n.to_str()))
            .collect();
        assert_eq!(
            names,
            vec![
                "My Custom PC.dcp",
                "Nikon D300S Adobe Standard.dcp",
                "Nikon D300S Camera Neutral v4.dcp",
                "Nikon D300S Camera Standard.dcp",
            ]
        );

        assert_eq!(
            find_camera_dcp_in_root(
                &root,
                "NIKON CORPORATION",
                "NIKON D300S",
                None,
                Some("NEUTRAL")
            ),
            Some(d300s_dir.join("Nikon D300S Camera Neutral v4.dcp"))
        );
        assert_eq!(
            find_camera_dcp_in_root(
                &root,
                "NIKON CORPORATION",
                "NIKON D300S",
                Some("my custom pc"),
                Some("NEUTRAL")
            ),
            Some(d300s_dir.join("My Custom PC.dcp"))
        );
        assert_eq!(
            find_camera_dcp_in_root(
                &root,
                "NIKON CORPORATION",
                "NIKON D300S",
                None,
                Some("VIVID")
            ),
            Some(d300s_dir.join("Nikon D300S Camera Standard.dcp"))
        );
        assert_eq!(
            find_camera_dcp_in_root(
                &root,
                "NIKON CORPORATION",
                "NIKON Z 8",
                None,
                Some("STANDARD")
            ),
            Some(z8_dir.join("NIKON Z 8 Camera Standard.dcp"))
        );
        assert_eq!(
            find_camera_dcp_in_root(&root, "NIKON CORPORATION", "   ", None, None),
            None
        );

        // Untrusted picture_control_name path traversal / path injection must be rejected
        let escaped = root.join("x.dcp");
        fs::write(&escaped, b"").unwrap();
        for bad_pc in [
            "../../x",
            "/tmp/x.dcp",
            "..\\x",
            "C:\\x.dcp",
            ".hidden",
            "a:b",
            "a\0b",
        ] {
            assert_ne!(
                find_camera_dcp_in_root(
                    &root,
                    "NIKON CORPORATION",
                    "NIKON D300S",
                    Some(bad_pc),
                    Some("NEUTRAL"),
                ),
                Some(escaped.clone()),
                "unsafe picture_control_name '{bad_pc}' must not escape model_dir"
            );
            assert_eq!(
                find_file_case_insensitive(&d300s_dir, bad_pc),
                None,
                "find_file_case_insensitive must reject '{bad_pc}'"
            );
        }
    }

    #[test]
    fn test_sony_creative_style_dual_candidate_matching() {
        struct TempDirGuard(PathBuf);
        impl Drop for TempDirGuard {
            fn drop(&mut self) {
                let _ = fs::remove_dir_all(&self.0);
            }
        }

        let unique = format!(
            "rawpicker_dcp_sony_lookup_{}_{}",
            std::process::id(),
            std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .map(|d| d.as_nanos())
                .unwrap_or(0)
        );
        let root = std::env::temp_dir().join(unique);
        let _guard = TempDirGuard(root.clone());

        let a7rv_dir = root.join("Sony").join("ILCE-7RM5");
        let a7s3_dir = root.join("Sony").join("ILCE-7SM3");
        fs::create_dir_all(&a7rv_dir).unwrap();
        fs::create_dir_all(&a7s3_dir).unwrap();

        fs::write(a7rv_dir.join("Sony ILCE-7RM5 Camera NT.dcp"), b"").unwrap();
        fs::write(a7rv_dir.join("Sony ILCE-7RM5 Camera Neutral.dcp"), b"").unwrap();
        fs::write(a7rv_dir.join("Sony ILCE-7RM5 Camera FL v4.dcp"), b"").unwrap();
        fs::write(a7rv_dir.join("Sony ILCE-7RM5 Camera ST.dcp"), b"").unwrap();
        fs::write(a7rv_dir.join("Sony ILCE-7RM5 Adobe Standard.dcp"), b"").unwrap();

        fs::write(a7s3_dir.join("Sony ILCE-7SM3 Camera Neutral.dcp"), b"").unwrap();
        fs::write(a7s3_dir.join("Sony ILCE-7SM3 Camera Standard.dcp"), b"").unwrap();

        fs::write(
            root.join("index.tsv"),
            "# UniqueCameraModel\tVendor/Model\nSony ILCE-7RM5\tSony/ILCE-7RM5\nSony ILCE-7SM3\tSony/ILCE-7SM3\n",
        )
        .unwrap();

        // Abbreviation ("Camera NT.dcp") preferred over long name ("Camera Neutral.dcp") when both exist
        assert_eq!(
            find_camera_dcp_in_root(&root, "SONY", "ILCE-7RM5", None, Some("Neutral")),
            Some(a7rv_dir.join("Sony ILCE-7RM5 Camera NT.dcp"))
        );
        // Long name fallback when abbreviation does not exist
        assert_eq!(
            find_camera_dcp_in_root(&root, "SONY", "ILCE-7SM3", None, Some("Neutral")),
            Some(a7s3_dir.join("Sony ILCE-7SM3 Camera Neutral.dcp"))
        );
        // v4 preferred for FL
        assert_eq!(
            find_camera_dcp_in_root(&root, "SONY", "ILCE-7RM5", None, Some("FL")),
            Some(a7rv_dir.join("Sony ILCE-7RM5 Camera FL v4.dcp"))
        );
        // Unknown CreativeStyle falls back to Camera ST / Camera Standard
        assert_eq!(
            find_camera_dcp_in_root(&root, "SONY", "ILCE-7RM5", None, Some("CustomLook")),
            Some(a7rv_dir.join("Sony ILCE-7RM5 Camera ST.dcp"))
        );
        assert_eq!(
            find_camera_dcp_in_root(&root, "SONY", "ILCE-7SM3", None, Some("FL")),
            Some(a7s3_dir.join("Sony ILCE-7SM3 Camera Standard.dcp"))
        );
    }

    #[test]
    fn test_canon_olympus_and_nikon_monochrome_dcp_matching() {
        struct TempDirGuard(PathBuf);
        impl Drop for TempDirGuard {
            fn drop(&mut self) {
                let _ = fs::remove_dir_all(&self.0);
            }
        }

        let unique = format!(
            "rawpicker_dcp_multi_vendor_{}_{}",
            std::process::id(),
            std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .map(|d| d.as_nanos())
                .unwrap_or(0)
        );
        let root = std::env::temp_dir().join(unique);
        let _guard = TempDirGuard(root.clone());

        let r5_dir = root.join("Canon").join("EOS R5");
        let om1_dir = root.join("OM Digital Solutions").join("OM-1");
        let z8_dir = root.join("Nikon").join("Z 8");
        let d850_dir = root.join("Nikon").join("D850");
        fs::create_dir_all(&r5_dir).unwrap();
        fs::create_dir_all(&om1_dir).unwrap();
        fs::create_dir_all(&z8_dir).unwrap();
        fs::create_dir_all(&d850_dir).unwrap();

        // Canon EOS R5: Faithful + Standard + Adobe Standard (no Fine Detail)
        fs::write(r5_dir.join("Canon EOS R5 Camera Faithful.dcp"), b"").unwrap();
        fs::write(r5_dir.join("Canon EOS R5 Camera Standard v4.dcp"), b"").unwrap();
        fs::write(r5_dir.join("Canon EOS R5 Camera Standard.dcp"), b"").unwrap();
        fs::write(r5_dir.join("Canon EOS R5 Adobe Standard.dcp"), b"").unwrap();

        // OM-1: Natural + Muted + Monotone + Adobe Standard (no i-Enhance, no Camera Standard)
        fs::write(
            om1_dir.join("OM Digital Solutions OM-1 Camera Natural.dcp"),
            b"",
        )
        .unwrap();
        fs::write(
            om1_dir.join("OM Digital Solutions OM-1 Camera Muted.dcp"),
            b"",
        )
        .unwrap();
        fs::write(
            om1_dir.join("OM Digital Solutions OM-1 Camera Monotone.dcp"),
            b"",
        )
        .unwrap();
        fs::write(
            om1_dir.join("OM Digital Solutions OM-1 Adobe Standard.dcp"),
            b"",
        )
        .unwrap();

        // Nikon Z 8: Deep Tone Monochrome + Monochrome + Standard
        fs::write(z8_dir.join("NIKON Z 8 Camera Deep Tone Monochrome.dcp"), b"").unwrap();
        fs::write(z8_dir.join("NIKON Z 8 Camera Monochrome.dcp"), b"").unwrap();
        fs::write(z8_dir.join("NIKON Z 8 Camera Standard.dcp"), b"").unwrap();

        // Nikon D850: Monochrome + Standard (no Deep Tone Monochrome / Flat Monochrome)
        fs::write(d850_dir.join("Nikon D850 Camera Monochrome.dcp"), b"").unwrap();
        fs::write(d850_dir.join("Nikon D850 Camera Standard.dcp"), b"").unwrap();

        fs::write(
            root.join("index.tsv"),
            "# UniqueCameraModel\tVendor/Model\n\
             Canon EOS R5\tCanon/EOS R5\n\
             OM Digital Solutions OM-1\tOM Digital Solutions/OM-1\n\
             NIKON Z 8\tNikon/Z 8\n\
             Nikon D850\tNikon/D850\n",
        )
        .unwrap();

        // Canon: Faithful matches directly
        assert_eq!(
            find_camera_dcp_in_root(&root, "Canon", "Canon EOS R5", None, Some("Faithful")),
            Some(r5_dir.join("Canon EOS R5 Camera Faithful.dcp"))
        );
        // Canon: Fine Detail absent -> falls back to Camera Standard v4 (not Adobe Standard)
        assert_eq!(
            find_camera_dcp_in_root(&root, "Canon", "Canon EOS R5", None, Some("Fine Detail")),
            Some(r5_dir.join("Canon EOS R5 Camera Standard v4.dcp"))
        );
        // Canon: User Def. 1 -> Camera Standard v4
        assert_eq!(
            find_camera_dcp_in_root(&root, "Canon", "Canon EOS R5", None, Some("User Def. 1")),
            Some(r5_dir.join("Canon EOS R5 Camera Standard v4.dcp"))
        );

        // Olympus / OM System: Natural, Muted, Monotone, and Monochrome Profile 1
        assert_eq!(
            find_camera_dcp_in_root(&root, "OM Digital Solutions", "OM-1", None, Some("Natural")),
            Some(om1_dir.join("OM Digital Solutions OM-1 Camera Natural.dcp"))
        );
        assert_eq!(
            find_camera_dcp_in_root(&root, "OM System", "OM-1", None, Some("Muted")),
            Some(om1_dir.join("OM Digital Solutions OM-1 Camera Muted.dcp"))
        );
        assert_eq!(
            find_camera_dcp_in_root(&root, "OM System", "OM-1", None, Some("Monotone")),
            Some(om1_dir.join("OM Digital Solutions OM-1 Camera Monotone.dcp"))
        );
        assert_eq!(
            find_camera_dcp_in_root(
                &root,
                "OM Digital Solutions",
                "OM-1",
                None,
                Some("Monochrome Profile 1")
            ),
            Some(om1_dir.join("OM Digital Solutions OM-1 Camera Monotone.dcp"))
        );
        // Olympus / OM System: i-Enhance absent -> falls back to Camera Natural (not Adobe Standard)
        assert_eq!(
            find_camera_dcp_in_root(&root, "OM System", "OM-1", None, Some("i-Enhance")),
            Some(om1_dir.join("OM Digital Solutions OM-1 Camera Natural.dcp"))
        );

        // Nikon: Deep Tone Monochrome matches directly when present
        assert_eq!(
            find_camera_dcp_in_root(
                &root,
                "NIKON CORPORATION",
                "NIKON Z 8",
                None,
                Some("Deep Tone Monochrome")
            ),
            Some(z8_dir.join("NIKON Z 8 Camera Deep Tone Monochrome.dcp"))
        );
        // Nikon: Deep Tone Monochrome / Flat Monochrome fall back to Camera Monochrome before Camera Standard
        assert_eq!(
            find_camera_dcp_in_root(
                &root,
                "NIKON CORPORATION",
                "NIKON D850",
                None,
                Some("Deep Tone Monochrome")
            ),
            Some(d850_dir.join("Nikon D850 Camera Monochrome.dcp"))
        );
        assert_eq!(
            find_camera_dcp_in_root(
                &root,
                "NIKON CORPORATION",
                "NIKON D850",
                None,
                Some("Flat Monochrome")
            ),
            Some(d850_dir.join("Nikon D850 Camera Monochrome.dcp"))
        );
    }

    #[test]
    fn test_singular_forward_matrix_falls_back_to_color_matrix() {
        let cm1 = [
            [0.95, -0.30, -0.05],
            [-0.45, 1.30, 0.15],
            [-0.08, 0.18, 0.72],
        ];
        let cm2 = [
            [0.84, -0.25, -0.08],
            [-0.42, 1.25, 0.17],
            [-0.06, 0.16, 0.68],
        ];
        let singular_fm = [
            [0.50, 0.30, 0.16422],
            [0.50, 0.30, 0.16422],
            [0.02, 0.08, 0.72521],
        ];
        let zero_row_sum_fm = [[1.0, -1.0, 0.0], [0.24, 0.72, 0.04], [0.02, 0.08, 0.72521]];

        let base = DcpProfile {
            profile_name: "Test".to_string(),
            color_matrix_1: cm1,
            color_matrix_2: Some(cm2),
            forward_matrix_1: None,
            forward_matrix_2: None,
            illuminant_1: 17,
            illuminant_2: Some(21),
            baseline_exposure_offset: 0.0,
            look_table_dims: [0, 0, 0],
            look_table_data: Vec::new(),
            look_table_encoding: 0,
            tone_curve_lut: identity_tone_curve_lut(),
            has_tone_curve: false,
        };

        let mut with_singular_fm = base.clone();
        with_singular_fm.forward_matrix_1 = Some(singular_fm);

        let mut with_zero_row_fm = base.clone();
        with_zero_row_fm.forward_matrix_1 = Some(zero_row_sum_fm);

        let wb = [2.05, 1.0, 1.48, 1.0];
        let expected = base.compute_dcp_matrices(wb, ColorSpace::Srgb);
        let singular_resolved = with_singular_fm.compute_dcp_matrices(wb, ColorSpace::Srgb);
        let zero_row_resolved = with_zero_row_fm.compute_dcp_matrices(wb, ColorSpace::Srgb);

        assert_ne!(expected.cam_to_prophoto, IDENTITY_MAT3);
        assert_eq!(singular_resolved.cam_to_prophoto, expected.cam_to_prophoto);
        assert_eq!(zero_row_resolved.cam_to_prophoto, expected.cam_to_prophoto);
        for s in row_sums(&singular_resolved.cam_to_prophoto) {
            assert!((s - 1.0).abs() <= 1e-5);
        }
    }

    #[test]
    fn test_look_table_validation_and_byte_profile_name() {
        let cm1 = [
            [0.90, -0.25, -0.05],
            [-0.40, 1.25, 0.15],
            [-0.05, 0.15, 0.70],
        ];

        // 1) BYTE (field_type = 1) UTF-8 ProfileName + mismatched look table
        let utf8_name = "Nikon Z 8 — Standard\0".as_bytes();
        let short_look_data: Vec<f32> = vec![0.1; 12];
        let mismatched_dcp = build_synthetic_dcp(
            TIFF_MAGIC_DCP,
            true,
            &[
                RawIfdEntry {
                    tag: TAG_COLOR_MATRIX_1,
                    field_type: 10,
                    count: 9,
                    data: srational_mat3_bytes(cm1, 1000, true),
                },
                RawIfdEntry {
                    tag: TAG_PROFILE_NAME,
                    field_type: 1,
                    count: utf8_name.len() as u32,
                    data: utf8_name.to_vec(),
                },
                RawIfdEntry {
                    tag: TAG_PROFILE_LOOK_TABLE_DIMS,
                    field_type: 4,
                    count: 3,
                    data: u32_slice_bytes(&[2, 2, 2], true),
                },
                RawIfdEntry {
                    tag: TAG_PROFILE_LOOK_TABLE_DATA,
                    field_type: 11,
                    count: short_look_data.len() as u32,
                    data: f32_slice_bytes(&short_look_data, true),
                },
            ],
        );
        let parsed = parse_dcp(&mismatched_dcp).expect("mismatched look table DCP should parse");
        assert_eq!(parsed.profile_name, "Nikon Z 8 — Standard");
        assert_eq!(parsed.look_table_dims, [0, 0, 0]);
        assert!(parsed.look_table_data.is_empty());

        // 2) Oversized look table count (> MAX_LOOK_TABLE_FLOATS) must clear both
        let oversized_dcp = build_synthetic_dcp(
            TIFF_MAGIC_DCP,
            true,
            &[
                RawIfdEntry {
                    tag: TAG_COLOR_MATRIX_1,
                    field_type: 10,
                    count: 9,
                    data: srational_mat3_bytes(cm1, 1000, true),
                },
                RawIfdEntry {
                    tag: TAG_PROFILE_LOOK_TABLE_DIMS,
                    field_type: 4,
                    count: 3,
                    data: u32_slice_bytes(&[256, 256, 64], true),
                },
                RawIfdEntry {
                    tag: TAG_PROFILE_LOOK_TABLE_DATA,
                    field_type: 11,
                    count: (MAX_LOOK_TABLE_FLOATS as u32) + 1,
                    data: f32_slice_bytes(&[0.0; 4], true),
                },
            ],
        );
        let parsed_oversized =
            parse_dcp(&oversized_dcp).expect("oversized look table DCP should parse");
        assert_eq!(parsed_oversized.look_table_dims, [0, 0, 0]);
        assert!(parsed_oversized.look_table_data.is_empty());
    }

    #[test]
    fn test_dcp_library_root_priority_and_env_override() {
        use std::ffi::OsString;

        struct TempDirGuard(PathBuf);
        impl Drop for TempDirGuard {
            fn drop(&mut self) {
                let _ = fs::remove_dir_all(&self.0);
            }
        }
        struct EnvGuard {
            key: &'static str,
            prev: Option<OsString>,
        }
        impl Drop for EnvGuard {
            fn drop(&mut self) {
                if let Some(ref val) = self.prev {
                    std::env::set_var(self.key, val);
                } else {
                    std::env::remove_var(self.key);
                }
            }
        }

        let unique = format!(
            "rawpicker_dcp_root_prio_{}_{}",
            std::process::id(),
            std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .map(|d| d.as_nanos())
                .unwrap_or(0)
        );
        let root = std::env::temp_dir().join(unique);
        let _guard = TempDirGuard(root.clone());

        let exe_dir = root.join("exe_dir");
        let portable_dir = exe_dir.join("profiles");
        let user_base = root.join("user_data");
        fs::create_dir_all(&portable_dir).unwrap();

        // 1) Env var wins over portable and user data dir
        let env_val = OsString::from(format!("  {}  ", root.join("custom_env").display()));
        assert_eq!(
            resolve_dcp_library_root_from(
                Some(env_val.as_os_str()),
                Some(&exe_dir),
                Some(user_base.clone()),
            ),
            root.join("custom_env")
        );

        // 2) Portable dir is NOT used if index.tsv does not exist as a file
        let empty_env = OsString::from("   ");
        assert_eq!(
            resolve_dcp_library_root_from(
                Some(empty_env.as_os_str()),
                Some(&exe_dir),
                Some(user_base.clone()),
            ),
            user_base.join("rawpicker").join("profiles")
        );

        // 3) Portable dir IS used once <exe_dir>/profiles/index.tsv is a file
        fs::write(portable_dir.join(INDEX_FILENAME), "# header\n").unwrap();
        assert_eq!(
            resolve_dcp_library_root_from(None, Some(&exe_dir), Some(user_base.clone())),
            portable_dir
        );

        // 4) Fallback to "profiles" when user data base is None and no portable dir
        assert_eq!(
            resolve_dcp_library_root_from(None, None, None),
            PathBuf::from("profiles")
        );

        // 5) Actual dcp_library_root() honors RAWPICKER_PROFILES
        static ENV_LOCK: Mutex<()> = Mutex::new(());
        let _lock = ENV_LOCK.lock().unwrap_or_else(|e| e.into_inner());
        let _restore = EnvGuard {
            key: "RAWPICKER_PROFILES",
            prev: std::env::var_os("RAWPICKER_PROFILES"),
        };
        let override_path = root.join("env_override_profiles");
        std::env::set_var("RAWPICKER_PROFILES", &override_path);
        assert_eq!(dcp_library_root(), override_path);
    }

    #[test]
    fn test_cache_invalidation_and_generation_bump() {
        struct TempDirGuard(PathBuf);
        impl Drop for TempDirGuard {
            fn drop(&mut self) {
                let _ = fs::remove_dir_all(&self.0);
            }
        }

        let unique = format!(
            "rawpicker_dcp_cache_inv_{}_{}",
            std::process::id(),
            std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .map(|d| d.as_nanos())
                .unwrap_or(0)
        );
        let root = std::env::temp_dir().join(unique);
        let _guard = TempDirGuard(root.clone());
        fs::create_dir_all(&root).unwrap();

        // Cache negative result when index.tsv is absent
        assert!(!library_available(&root));
        assert_eq!(library_stats(&root), None);

        // Write index.tsv on disk — cached value remains None until invalidated
        fs::write(
            root.join(INDEX_FILENAME),
            "# UniqueCameraModel\tVendor/Model\nNIKON Z 8\tNikon/Z 8\nSony ILCE-7M4\tSony/ILCE-7M4\n",
        )
        .unwrap();
        assert!(!library_available(&root));

        let gen_before = library_index_generation();
        let gen_after = invalidate_library_index_cache();
        assert!(gen_after > gen_before);
        assert_eq!(library_index_generation(), gen_after);

        assert!(library_available(&root));
        assert_eq!(library_stats(&root), Some((2, 2)));
    }
}
