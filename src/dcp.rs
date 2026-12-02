//! Pure-Rust TIFF-based DNG Camera Profile (`.dcp`) parser, DNG spec dual-illuminant
//! color math, tone-curve LUT baking, and Nikon Z 8 profile auto-discovery.

use std::fs;
use std::path::{Path, PathBuf};

use crate::color::ColorSpace;

const MAX_IFD_ENTRIES: usize = 512;
const MAX_LOOK_TABLE_FLOATS: usize = 4_194_304;
const MAX_TONE_CURVE_FLOATS: usize = 65_536;
const TONE_CURVE_LUT_LEN: usize = 1024;

const TIFF_MAGIC_STANDARD: u16 = 0x002A;
const TIFF_MAGIC_DCP: u16 = 0x4352;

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
        let count = self
            .endian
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

    let (tone_curve_lut, has_tone_curve) = match tone_curve_raw.as_deref().and_then(bake_tone_curve_lut) {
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
    let bytes = fs::read(path).map_err(|e| format!("Failed to read DCP '{}': {e}", path.display()))?;
    parse_dcp(&bytes)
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

fn picture_control_look_name(picture_control_base: Option<&str>) -> &'static str {
    let Some(raw) = picture_control_base else {
        return "Standard";
    };
    match raw.trim().to_ascii_uppercase().as_str() {
        "STANDARD" => "Standard",
        "NEUTRAL" => "Neutral",
        "VIVID" => "Vivid",
        "LANDSCAPE" => "Landscape",
        "PORTRAIT" => "Portrait",
        "FLAT" => "Flat",
        "MONOCHROME" => "Monochrome",
        "RICH TONE PORTRAIT" => "Rich Tone Portrait",
        _ => "Standard",
    }
}

#[cfg_attr(not(test), allow(dead_code))]
fn nikon_z8_dcp_filename(picture_control_base: Option<&str>) -> String {
    format!(
        "NIKON Z 8 Camera {}.dcp",
        picture_control_look_name(picture_control_base)
    )
}

fn strip_nikon_prefix(model: &str) -> &str {
    let trimmed = model.trim();
    if trimmed
        .get(..6)
        .is_some_and(|p| p.eq_ignore_ascii_case("nikon "))
    {
        trimmed[6..].trim_start()
    } else {
        trimmed
    }
}

fn camera_profile_folder_name(make: &str, model: &str) -> Option<String> {
    let raw_model = model.trim();
    if raw_model.is_empty() {
        return None;
    }
    let make_trimmed = make.trim();
    if make_trimmed.is_empty() || make_trimmed.to_ascii_lowercase().contains("nikon") {
        let stripped = strip_nikon_prefix(raw_model);
        if stripped.is_empty() {
            return None;
        }
        Some(format!("Nikon {stripped}"))
    } else {
        Some(raw_model.to_string())
    }
}

fn camera_dcp_candidates(
    make: &str,
    model: &str,
    picture_control_base: Option<&str>,
) -> Option<(String, Vec<String>)> {
    let folder = camera_profile_folder_name(make, model)?;
    let raw_model = model.trim();

    let mut model_spellings: Vec<&str> = Vec::with_capacity(2);
    model_spellings.push(raw_model);
    if folder != raw_model {
        model_spellings.push(&folder);
    }

    let look = picture_control_look_name(picture_control_base);
    let mut filenames = Vec::new();
    for m in &model_spellings {
        filenames.push(format!("{m} Camera {look} v4.dcp"));
    }
    for m in &model_spellings {
        filenames.push(format!("{m} Camera {look}.dcp"));
    }
    if look != "Standard" {
        for m in &model_spellings {
            filenames.push(format!("{m} Camera Standard v4.dcp"));
        }
        for m in &model_spellings {
            filenames.push(format!("{m} Camera Standard.dcp"));
        }
    }

    Some((folder, filenames))
}

fn custom_profile_dirs() -> Vec<PathBuf> {
    let mut custom_dirs: Vec<PathBuf> = Vec::with_capacity(4);
    if let Ok(exe_path) = std::env::current_exe() {
        if let Some(parent) = exe_path.parent() {
            custom_dirs.push(parent.join("profiles"));
        }
    }
    custom_dirs.push(PathBuf::from("profiles"));
    custom_dirs.push(PathBuf::from(r"E:\rawpicker\profiles"));
    custom_dirs.push(PathBuf::from("/mnt/e/rawpicker/profiles"));
    custom_dirs
}

fn adobe_camera_profile_dirs(folder: &str) -> [PathBuf; 2] {
    [
        PathBuf::from(r"C:\ProgramData\Adobe\CameraRaw\CameraProfiles\Camera").join(folder),
        PathBuf::from("/mnt/c/ProgramData/Adobe/CameraRaw/CameraProfiles/Camera").join(folder),
    ]
}

fn adobe_standard_profile_dirs() -> [PathBuf; 2] {
    [
        PathBuf::from(r"C:\ProgramData\Adobe\CameraRaw\CameraProfiles\Adobe Standard"),
        PathBuf::from("/mnt/c/ProgramData/Adobe/CameraRaw/CameraProfiles/Adobe Standard"),
    ]
}

fn is_dcp_file_name(name: &str) -> bool {
    Path::new(name)
        .extension()
        .and_then(|ext| ext.to_str())
        .is_some_and(|ext| ext.eq_ignore_ascii_case("dcp"))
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

fn collect_camera_dcps_in_dirs(
    camera_dirs: &[PathBuf],
    adobe_std_dirs: &[PathBuf],
    adobe_std_name: Option<&str>,
    custom_dirs: &[PathBuf],
) -> Vec<PathBuf> {
    let mut found = Vec::new();
    for dir in camera_dirs {
        collect_dcps_from_dir(dir, &mut found);
    }
    if let Some(std_name) = adobe_std_name {
        for dir in adobe_std_dirs {
            if let Some(p) = find_file_case_insensitive(dir, std_name) {
                found.push(p);
            }
        }
    }
    for dir in custom_dirs {
        collect_dcps_from_dir(dir, &mut found);
    }
    dedup_and_sort_dcp_paths(found)
}

/// Lists all `.dcp` profiles available for the given camera `make` and `model`,
/// de-duplicated and sorted by file name.
pub fn list_camera_dcps(make: &str, model: &str) -> Vec<PathBuf> {
    if model.trim().is_empty() {
        return Vec::new();
    }
    let custom_dirs = custom_profile_dirs();
    if let Some(folder) = camera_profile_folder_name(make, model) {
        let camera_dirs = adobe_camera_profile_dirs(&folder);
        let adobe_std_dirs = adobe_standard_profile_dirs();
        let adobe_std_name = format!("{folder} Adobe Standard.dcp");
        collect_camera_dcps_in_dirs(
            &camera_dirs,
            &adobe_std_dirs,
            Some(&adobe_std_name),
            &custom_dirs,
        )
    } else {
        collect_camera_dcps_in_dirs(&[], &[], None, &custom_dirs)
    }
}

fn find_file_case_insensitive(dir: &Path, target_name: &str) -> Option<PathBuf> {
    let exact = dir.join(target_name);
    if exact.is_file() {
        return Some(exact);
    }
    let entries = fs::read_dir(dir).ok()?;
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
            .is_some_and(|n| n.eq_ignore_ascii_case(target_name))
        {
            return Some(path);
        }
    }
    None
}

/// Auto-discovers a matching `.dcp` camera profile for the given `make` and `model`.
///
/// First checks custom profile directories for `<picture_control_name>.dcp`
/// (case-insensitive) when `picture_control_name` is provided, then searches
/// Adobe CameraRaw's `Camera\<folder>` and custom directories for matching
/// camera profile looks (`v4` preferred, then `Standard` fallback), and finally
/// falls back to `Adobe Standard\<folder> Adobe Standard.dcp`.
pub fn find_camera_dcp(
    make: &str,
    model: &str,
    picture_control_name: Option<&str>,
    picture_control_base: Option<&str>,
) -> Option<PathBuf> {
    let model_trimmed = model.trim();
    if model_trimmed.is_empty() {
        return None;
    }

    let custom_dirs = custom_profile_dirs();

    if let Some(name_raw) = picture_control_name {
        let trimmed = name_raw.trim();
        if !trimmed.is_empty() {
            let custom_target = if trimmed.as_bytes().len() >= 4
                && trimmed.as_bytes()[trimmed.len() - 4..].eq_ignore_ascii_case(b".dcp")
            {
                trimmed.to_string()
            } else {
                format!("{trimmed}.dcp")
            };
            for dir in &custom_dirs {
                if let Some(found) = find_file_case_insensitive(dir, &custom_target) {
                    return Some(found);
                }
            }
        }
    }

    let (folder, candidates) = camera_dcp_candidates(make, model, picture_control_base)?;

    let mut dirs: Vec<PathBuf> = Vec::with_capacity(2 + custom_dirs.len());
    dirs.extend(adobe_camera_profile_dirs(&folder));
    dirs.extend(custom_dirs);

    for candidate in &candidates {
        for dir in &dirs {
            if let Some(found) = find_file_case_insensitive(dir, candidate) {
                return Some(found);
            }
        }
    }

    let adobe_std_name = format!("{folder} Adobe Standard.dcp");
    for dir in &adobe_standard_profile_dirs() {
        if let Some(found) = find_file_case_insensitive(dir, &adobe_std_name) {
            return Some(found);
        }
    }

    None
}

/// Auto-discovers the matching Nikon Z 8 `.dcp` camera profile.
pub fn find_nikon_z8_dcp(
    picture_control_name: Option<&str>,
    picture_control_base: Option<&str>,
) -> Option<PathBuf> {
    find_camera_dcp(
        "NIKON CORPORATION",
        "NIKON Z 8",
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
    fn test_nikon_z8_dcp_filename_mapping() {
        assert_eq!(
            nikon_z8_dcp_filename(Some("standard")),
            "NIKON Z 8 Camera Standard.dcp"
        );
        assert_eq!(
            nikon_z8_dcp_filename(Some("NEUTRAL")),
            "NIKON Z 8 Camera Neutral.dcp"
        );
        assert_eq!(
            nikon_z8_dcp_filename(Some("Vivid")),
            "NIKON Z 8 Camera Vivid.dcp"
        );
        assert_eq!(
            nikon_z8_dcp_filename(Some("LANDSCAPE")),
            "NIKON Z 8 Camera Landscape.dcp"
        );
        assert_eq!(
            nikon_z8_dcp_filename(Some("PORTRAIT")),
            "NIKON Z 8 Camera Portrait.dcp"
        );
        assert_eq!(
            nikon_z8_dcp_filename(Some("FLAT")),
            "NIKON Z 8 Camera Flat.dcp"
        );
        assert_eq!(
            nikon_z8_dcp_filename(Some("MONOCHROME")),
            "NIKON Z 8 Camera Monochrome.dcp"
        );
        assert_eq!(
            nikon_z8_dcp_filename(Some("Rich Tone Portrait")),
            "NIKON Z 8 Camera Rich Tone Portrait.dcp"
        );
        assert_eq!(
            nikon_z8_dcp_filename(Some("CUSTOM_UNKNOWN")),
            "NIKON Z 8 Camera Standard.dcp"
        );
        assert_eq!(
            nikon_z8_dcp_filename(None),
            "NIKON Z 8 Camera Standard.dcp"
        );
    }

    #[test]
    fn test_camera_dcp_candidates_d300s_and_z8() {
        let (d300s_folder, d300s_names) =
            camera_dcp_candidates("NIKON CORPORATION", "NIKON D300S", Some("NEUTRAL"))
                .expect("expected candidates for D300S");
        assert_eq!(d300s_folder, "Nikon D300S");
        assert_eq!(
            d300s_names,
            vec![
                "NIKON D300S Camera Neutral v4.dcp",
                "Nikon D300S Camera Neutral v4.dcp",
                "NIKON D300S Camera Neutral.dcp",
                "Nikon D300S Camera Neutral.dcp",
                "NIKON D300S Camera Standard v4.dcp",
                "Nikon D300S Camera Standard v4.dcp",
                "NIKON D300S Camera Standard.dcp",
                "Nikon D300S Camera Standard.dcp",
            ]
        );

        let (z8_folder, z8_names) =
            camera_dcp_candidates("NIKON CORPORATION", "NIKON Z 8", Some("Standard"))
                .expect("expected candidates for Z 8");
        assert_eq!(z8_folder, "Nikon Z 8");
        assert_eq!(
            z8_names,
            vec![
                "NIKON Z 8 Camera Standard v4.dcp",
                "Nikon Z 8 Camera Standard v4.dcp",
                "NIKON Z 8 Camera Standard.dcp",
                "Nikon Z 8 Camera Standard.dcp",
            ]
        );

        assert!(camera_dcp_candidates("NIKON CORPORATION", "   ", None).is_none());
    }

    #[test]
    fn test_strip_nikon_prefix_utf8_safe_and_blank_model() {
        assert_eq!(strip_nikon_prefix("abcdeé"), "abcdeé");
        assert_eq!(strip_nikon_prefix("NIKON Z 8"), "Z 8");
        assert_eq!(strip_nikon_prefix("  nikon   D300S "), "D300S");
        assert!(find_camera_dcp("NIKON CORPORATION", "", Some("Standard"), Some("Standard")).is_none());
        assert!(
            find_camera_dcp("NIKON CORPORATION", "   \t ", Some("Standard"), Some("Standard"))
                .is_none()
        );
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
    fn test_collect_camera_dcps_in_temp_dirs() {
        struct TempDirGuard(PathBuf);
        impl Drop for TempDirGuard {
            fn drop(&mut self) {
                let _ = fs::remove_dir_all(&self.0);
            }
        }

        let unique = format!(
            "rawpicker_dcp_test_{}_{}",
            std::process::id(),
            std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .map(|d| d.as_nanos())
                .unwrap_or(0)
        );
        let root = std::env::temp_dir().join(unique);
        let _guard = TempDirGuard(root.clone());

        let cam_dir = root.join("Camera").join("Nikon D300S");
        let std_dir = root.join("Adobe Standard");
        let custom_dir = root.join("custom");
        fs::create_dir_all(&cam_dir).unwrap();
        fs::create_dir_all(&std_dir).unwrap();
        fs::create_dir_all(&custom_dir).unwrap();

        fs::write(cam_dir.join("Nikon D300S Camera Neutral v4.dcp"), b"").unwrap();
        fs::write(cam_dir.join("Nikon D300S Camera Standard.DCP"), b"").unwrap();
        fs::write(cam_dir.join("ignore.txt"), b"").unwrap();
        fs::create_dir_all(cam_dir.join("subdir.dcp")).unwrap();

        fs::write(std_dir.join("Nikon D300S Adobe Standard.dcp"), b"").unwrap();
        fs::write(std_dir.join("Other Camera Adobe Standard.dcp"), b"").unwrap();

        fs::write(custom_dir.join("Custom Look.dcp"), b"").unwrap();
        fs::write(custom_dir.join("nikon d300s camera standard.dcp"), b"").unwrap();

        let listed = collect_camera_dcps_in_dirs(
            &[cam_dir],
            &[std_dir],
            Some("Nikon D300S Adobe Standard.dcp"),
            &[custom_dir],
        );
        let names: Vec<&str> = listed
            .iter()
            .filter_map(|p| p.file_name().and_then(|n| n.to_str()))
            .collect();
        assert_eq!(
            names,
            vec![
                "Custom Look.dcp",
                "Nikon D300S Adobe Standard.dcp",
                "Nikon D300S Camera Neutral v4.dcp",
                "Nikon D300S Camera Standard.DCP",
            ]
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
        let zero_row_sum_fm = [
            [1.0, -1.0, 0.0],
            [0.24, 0.72, 0.04],
            [0.02, 0.08, 0.72521],
        ];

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
        let parsed_oversized = parse_dcp(&oversized_dcp).expect("oversized look table DCP should parse");
        assert_eq!(parsed_oversized.look_table_dims, [0, 0, 0]);
        assert!(parsed_oversized.look_table_data.is_empty());
    }
}
