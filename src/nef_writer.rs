//! Pure-Rust Nikon NEF reader/re-encoder for the Nikon Z8 / Z9
//! black-level `-1` LSB notch fix.
//!
//! Ported from `pimlu/nef-compactor` (MIT license):
//! - Nikon lossless Huffman codec (`NIKON_TREE`, `HuffTable`, `BitReader`,
//!   `BitWriter`, `decode`, `encode`)
//! - NEF TIFF / SubIFD / MakerNote (`NefMeta1` / `NefMeta2`) parser
//!
//! Supported single-strip EOF raw layouts:
//! - Nikon Lossless Compressed (`34713`, `split_row == 0`, Huffman tables `2`
//!   or `5`, non-JPEG-XS/HE) — re-encoded as Nikon Lossless Compressed.
//! - Nikon High Efficiency / High Efficiency* (`34713`, JPEG-XS/TicoRAW,
//!   14-bit, `NEFCompression` `13`/`14`) — decoded via `crate::decode::nikon_he`
//!   and exported as uncompressed 14-bit NEF (`Compression = 1`,
//!   `NEFCompression = 2`, 16-bit unpacked words).
//! - Uncompressed 14-bit unpacked NEF (`Compression = 1`, `bps == 14`,
//!   `StripByteCounts == width * height * 2`, non-packed) — re-exported as
//!   uncompressed 14-bit NEF.
//!
//! Every re-encoded strip is bit-exact verified in memory before writing.

use std::fs::{self, File};
use std::io::{BufReader, Read, Write};
use std::path::{Path, PathBuf};
use std::time::Instant;

use sha2::{Digest, Sha256};

use crate::black_level_fix::{self, BlackLevelFixResult};

/// Summary of an exported fixed NEF operation.
#[derive(Debug, Clone)]
pub struct NefExportReport {
    pub written: bool,
    pub out_path: PathBuf,
    pub fix_result: BlackLevelFixResult,
    pub orig_strip_bytes: usize,
    pub new_strip_bytes: usize,
    pub out_file_bytes: usize,
    pub elapsed_ms: f64,
}

// ─── Nikon Lossless Huffman Codec ────────────────────────────────────────────

/// Predefined Nikon Huffman trees (`0..=2` 12-bit, `3..=5` 14-bit).
/// Within each bit depth: `[lossy, lossy-after-split, lossless]`.
pub(crate) const NIKON_TREE: [[[u8; 16]; 2]; 6] = [
    [
        // 0: 12-bit lossy
        [0, 1, 5, 1, 1, 1, 1, 1, 1, 2, 0, 0, 0, 0, 0, 0],
        [5, 4, 3, 6, 2, 7, 1, 0, 8, 9, 11, 10, 12, 0, 0, 0],
    ],
    [
        // 1: 12-bit lossy after split
        [0, 1, 5, 1, 1, 1, 1, 1, 1, 2, 0, 0, 0, 0, 0, 0],
        [0x39, 0x5a, 0x38, 0x27, 0x16, 5, 4, 3, 2, 1, 0, 11, 12, 12, 0, 0],
    ],
    [
        // 2: 12-bit lossless
        [0, 1, 4, 2, 3, 1, 2, 0, 0, 0, 0, 0, 0, 0, 0, 0],
        [5, 4, 6, 3, 7, 2, 8, 1, 9, 0, 10, 11, 12, 0, 0, 0],
    ],
    [
        // 3: 14-bit lossy
        [0, 1, 4, 3, 1, 1, 1, 1, 1, 2, 0, 0, 0, 0, 0, 0],
        [5, 6, 4, 7, 8, 3, 9, 2, 1, 0, 10, 11, 12, 13, 14, 0],
    ],
    [
        // 4: 14-bit lossy after split
        [0, 1, 5, 1, 1, 1, 1, 1, 1, 1, 2, 0, 0, 0, 0, 0],
        [8, 0x5c, 0x4b, 0x3a, 0x29, 7, 6, 5, 4, 3, 2, 1, 0, 13, 14, 0],
    ],
    [
        // 5: 14-bit lossless
        [0, 1, 4, 2, 2, 3, 1, 2, 0, 0, 0, 0, 0, 0, 0, 0],
        [7, 6, 8, 5, 9, 4, 10, 3, 11, 12, 2, 0, 1, 13, 14, 0],
    ],
];

struct HuffEntry {
    symbol: u8,
    code: u16,
    code_len: u8,
}

struct HuffTable {
    entries: Vec<HuffEntry>,
    decode_table: Vec<(u8, u8)>, // (code_len, symbol) indexed by prefix bits
    max_bits: u8,
}

impl HuffTable {
    fn build(table_index: usize) -> Result<Self, String> {
        let tree = NIKON_TREE
            .get(table_index)
            .ok_or_else(|| format!("Huffman: invalid table index {table_index}"))?;
        let code_lengths = &tree[0];
        let symbols = &tree[1];

        let mut entries = Vec::new();
        let mut code: u32 = 0;
        let mut sym_idx: usize = 0;
        let mut max_bits: u8 = 0;

        for bit_len in 1u8..=16 {
            let count = *code_lengths
                .get((bit_len - 1) as usize)
                .ok_or_else(|| "Huffman: code_lengths index out of bounds".to_string())?;
            for _ in 0..count {
                let &symbol = symbols
                    .get(sym_idx)
                    .ok_or_else(|| "Huffman: symbol index out of bounds".to_string())?;
                let code_u16 = u16::try_from(code)
                    .map_err(|_| "Huffman: code exceeds 16 bits".to_string())?;
                entries.push(HuffEntry {
                    symbol,
                    code: code_u16,
                    code_len: bit_len,
                });
                sym_idx = sym_idx
                    .checked_add(1)
                    .ok_or_else(|| "Huffman: sym_idx overflow".to_string())?;
                code = code
                    .checked_add(1)
                    .ok_or_else(|| "Huffman: code overflow".to_string())?;
                max_bits = bit_len;
            }
            if bit_len < 16 {
                code = code
                    .checked_shl(1)
                    .ok_or_else(|| "Huffman: code shift overflow".to_string())?;
            }
        }

        if max_bits == 0 || max_bits > 16 {
            return Err(format!("Huffman: invalid max_bits {max_bits}"));
        }

        let table_size = 1usize
            .checked_shl(max_bits as u32)
            .ok_or_else(|| "Huffman: decode table size overflow".to_string())?;
        let mut decode_table = vec![(0u8, 0u8); table_size];

        for entry in &entries {
            let shift = (max_bits - entry.code_len) as u32;
            let prefix = (entry.code as usize)
                .checked_shl(shift)
                .ok_or_else(|| "Huffman: prefix shift overflow".to_string())?;
            let fill_count = 1usize
                .checked_shl(shift)
                .ok_or_else(|| "Huffman: fill_count overflow".to_string())?;
            for j in 0..fill_count {
                let slot = decode_table
                    .get_mut(prefix | j)
                    .ok_or_else(|| "Huffman: decode_table fill out of bounds".to_string())?;
                *slot = (entry.code_len, entry.symbol);
            }
        }

        Ok(HuffTable {
            entries,
            decode_table,
            max_bits,
        })
    }

    fn find_entry_for_len(&self, len: u8) -> Option<&HuffEntry> {
        self.entries.iter().find(|e| (e.symbol & 0x0F) == len)
    }
}

struct BitReader<'a> {
    data: &'a [u8],
    byte_pos: usize,
    bit_buf: u64,
    bits_left: u32,
}

impl<'a> BitReader<'a> {
    fn new(data: &'a [u8]) -> Self {
        let mut r = BitReader {
            data,
            byte_pos: 0,
            bit_buf: 0,
            bits_left: 0,
        };
        r.fill();
        r
    }

    fn fill(&mut self) {
        while self.bits_left <= 56 {
            let Some(&byte) = self.data.get(self.byte_pos) else {
                break;
            };
            self.bit_buf |= (byte as u64) << (56 - self.bits_left);
            self.byte_pos = self.byte_pos.saturating_add(1);
            self.bits_left += 8;
        }
    }

    fn peek_bits(&mut self, n: u32) -> Result<u32, String> {
        if n == 0 {
            return Ok(0);
        }
        if n > 32 {
            return Err(format!("BitReader: invalid peek width {n}"));
        }
        self.fill();
        Ok((self.bit_buf >> (64 - n)) as u32)
    }

    fn consume_bits(&mut self, n: u32) -> Result<(), String> {
        self.fill();
        if self.bits_left < n {
            return Err("Nikon lossless bitstream truncated at EOF".to_string());
        }
        if n >= 64 {
            self.bit_buf = 0;
        } else if n > 0 {
            self.bit_buf <<= n;
        }
        self.bits_left -= n;
        Ok(())
    }

    fn get_bits(&mut self, n: u32) -> Result<u32, String> {
        let val = self.peek_bits(n)?;
        self.consume_bits(n)?;
        Ok(val)
    }

    fn total_bits_consumed(&self) -> usize {
        self.byte_pos
            .saturating_mul(8)
            .saturating_sub(self.bits_left as usize)
    }
}

struct BitWriter {
    data: Vec<u8>,
    bit_buf: u64,
    bits_pending: u32,
}

impl BitWriter {
    fn new() -> Self {
        BitWriter {
            data: Vec::new(),
            bit_buf: 0,
            bits_pending: 0,
        }
    }

    fn write_bits(&mut self, value: u32, num_bits: u8) -> Result<(), String> {
        if num_bits == 0 {
            return Ok(());
        }
        if num_bits > 32 {
            return Err(format!("BitWriter: invalid bit width {num_bits}"));
        }
        let masked = if num_bits < 32 {
            (value as u64) & ((1u64 << num_bits) - 1)
        } else {
            value as u64
        };
        self.bit_buf = (self.bit_buf << num_bits) | masked;
        self.bits_pending += num_bits as u32;
        while self.bits_pending >= 8 {
            self.bits_pending -= 8;
            self.data.push((self.bit_buf >> self.bits_pending) as u8);
        }
        Ok(())
    }

    fn finish(mut self) -> Vec<u8> {
        if self.bits_pending > 0 && self.bits_pending < 8 {
            let pad = 8 - self.bits_pending;
            let pad_mask = (1u64 << pad) - 1;
            self.data.push(((self.bit_buf << pad) | pad_mask) as u8);
        }
        self.data
    }
}

fn huff_decode_diff(bits: &mut BitReader<'_>, ht: &HuffTable) -> Result<i32, String> {
    let code = bits.peek_bits(ht.max_bits as u32)?;
    let &(code_len, symbol) = ht
        .decode_table
        .get(code as usize)
        .ok_or_else(|| "Huffman: decode table index out of bounds".to_string())?;
    if code_len == 0 {
        return Err("Huffman: invalid code".into());
    }
    bits.consume_bits(code_len as u32)?;

    let len = (symbol & 0x0F) as u32;
    let shl = (symbol >> 4) as u32;
    if len == 0 {
        return Ok(0);
    }
    if len > 16 || shl > len {
        return Err(format!("Huffman: invalid symbol 0x{symbol:02X}"));
    }

    let extra = bits.get_bits(len - shl)?;
    let shifted_extra = (extra << 1)
        .checked_add(1)
        .and_then(|v| v.checked_shl(shl))
        .ok_or_else(|| "Huffman: diff_raw overflow".to_string())?;
    let diff_raw = shifted_extra >> 1;
    let mut diff = diff_raw as i32;
    if (diff_raw & (1u32 << (len - 1))) == 0 {
        let adjust = (1i32 << len) - if shl == 0 { 1 } else { 0 };
        diff = diff
            .checked_sub(adjust)
            .ok_or_else(|| "Huffman: diff underflow".to_string())?;
    }
    Ok(diff)
}

fn encode_diff(writer: &mut BitWriter, ht: &HuffTable, diff: i32) -> Result<(), String> {
    if diff == 0 {
        let entry = ht
            .find_entry_for_len(0)
            .ok_or_else(|| "Huffman: table has no zero symbol".to_string())?;
        return writer.write_bits(entry.code as u32, entry.code_len);
    }

    let abs_diff = diff.unsigned_abs();
    let len = 32 - abs_diff.leading_zeros();
    if len > 16 {
        return Err(format!("Huffman: diff {diff} exceeds 16-bit magnitude"));
    }
    let entry = ht.find_entry_for_len(len as u8).ok_or_else(|| {
        format!("Huffman: diff {diff} needs {len}-bit category absent from this table")
    })?;
    let shl = (entry.symbol >> 4) as u32;
    if shl > len {
        return Err(format!("Huffman: invalid shift {shl} for len {len}"));
    }

    let diff_raw = if diff < 0 {
        let adjust = (1i32 << len) - if shl == 0 { 1 } else { 0 };
        let sum = diff
            .checked_add(adjust)
            .ok_or_else(|| "Huffman: encode diff_raw overflow".to_string())?;
        u32::try_from(sum).map_err(|_| "Huffman: negative encode diff_raw".to_string())?
    } else {
        diff as u32
    };

    let extra = if shl == 0 {
        diff_raw
    } else {
        let shifted = diff_raw >> (shl - 1);
        shifted
            .checked_sub(1)
            .ok_or_else(|| "Huffman: encode extra underflow".to_string())?
            >> 1
    };

    writer.write_bits(entry.code as u32, entry.code_len)?;
    writer.write_bits(extra, (len - shl) as u8)?;
    Ok(())
}

pub mod nikon_lossless {
    use super::*;

    pub struct DecodeResult {
        pub pixels: Vec<u16>,
        pub bits_consumed: usize,
    }

    /// Decode a Nikon lossless compressed raw strip to pixel values.
    pub fn decode(
        compressed: &[u8],
        width: usize,
        height: usize,
        _bits_per_sample: u32,
        huff_select: usize,
        initial_predictors: [[i32; 2]; 2],
        split_row: usize,
    ) -> Result<DecodeResult, String> {
        if width == 0 || height == 0 || width % 2 != 0 {
            return Err(format!("invalid dimensions {width}x{height}"));
        }
        let total = width
            .checked_mul(height)
            .ok_or_else(|| format!("dimensions overflow: {width}x{height}"))?;

        let mut bits = BitReader::new(compressed);
        let mut ht = HuffTable::build(huff_select)?;

        let mut p_up = initial_predictors;
        let mut out = Vec::with_capacity(total);

        for row in 0..height {
            if split_row > 0 && row == split_row {
                let next_idx = huff_select
                    .checked_add(1)
                    .ok_or_else(|| "huff_select overflow".to_string())?;
                ht = HuffTable::build(next_idx)?;
            }

            let mut pred = p_up[row & 1];
            for col in 0..width {
                let diff = huff_decode_diff(&mut bits, &ht)?;
                pred[col & 1] = pred[col & 1].wrapping_add(diff);
                if col < 2 {
                    p_up[row & 1][col & 1] = pred[col & 1];
                }
                out.push(pred[col & 1] as u16);
            }
        }

        Ok(DecodeResult {
            pixels: out,
            bits_consumed: bits.total_bits_consumed(),
        })
    }

    /// Encode pixel values back into a Nikon lossless compressed bitstream.
    pub fn encode(
        pixels: &[u16],
        width: usize,
        height: usize,
        _bits_per_sample: u32,
        huff_select: usize,
        initial_predictors: [[i32; 2]; 2],
        split_row: usize,
    ) -> Result<Vec<u8>, String> {
        if width == 0 || height == 0 || width % 2 != 0 {
            return Err(format!("invalid dimensions {width}x{height}"));
        }
        let total = width
            .checked_mul(height)
            .ok_or_else(|| format!("dimensions overflow: {width}x{height}"))?;
        if pixels.len() != total {
            return Err(format!(
                "pixel count mismatch: {} vs {}x{}",
                pixels.len(),
                width,
                height
            ));
        }

        let mut writer = BitWriter::new();
        let mut ht = HuffTable::build(huff_select)?;
        let mut p_up = initial_predictors.map(|row| [row[0] as u16, row[1] as u16]);

        for (row, row_pixels) in pixels.chunks_exact(width).enumerate() {
            if split_row > 0 && row == split_row {
                let next_idx = huff_select
                    .checked_add(1)
                    .ok_or_else(|| "huff_select overflow".to_string())?;
                ht = HuffTable::build(next_idx)?;
            }

            let mut pred = p_up[row & 1];
            for (col, &pixel) in row_pixels.iter().enumerate() {
                let diff = pixel.wrapping_sub(pred[col & 1]) as i16 as i32;
                encode_diff(&mut writer, &ht, diff)?;
                pred[col & 1] = pixel;
                if col < 2 {
                    p_up[row & 1][col & 1] = pixel;
                }
            }
        }

        Ok(writer.finish())
    }
}

// ─── NEF TIFF / SubIFD / MakerNote Parser ────────────────────────────────────

const TYPE_SHORT: u16 = 3;
const TYPE_LONG: u16 = 4;

const TAG_IMAGE_WIDTH: u16 = 0x0100;
const TAG_IMAGE_LENGTH: u16 = 0x0101;
const TAG_BITS_PER_SAMPLE: u16 = 0x0102;
const TAG_COMPRESSION: u16 = 0x0103;
const TAG_STRIP_OFFSETS: u16 = 0x0111;
const TAG_ROWS_PER_STRIP: u16 = 0x0116;
const TAG_STRIP_BYTE_COUNTS: u16 = 0x0117;
const TAG_SUB_IFDS: u16 = 0x014A;
const TAG_EXIF_IFD: u16 = 0x8769;
const TAG_MAKERNOTE: u16 = 0x927C;

const COMPRESSION_UNCOMPRESSED: u32 = 1;
const COMPRESSION_NIKON_LOSSLESS: u32 = 34713;
const JPEG_XS_SOC_CAP: [u8; 4] = [0xFF, 0x10, 0xFF, 0x50];

const MAKERNOTE_HEADER: &[u8; 6] = b"Nikon\0";
const MAKERNOTE_HEADER_SIZE: usize = 10;

const TAG_MAKERNOTE_0X51: u16 = 0x0051;
const TAG_NEF_COMPRESSION: u16 = 0x0093;
const TAG_NEFMETA2: u16 = 0x0096;
const TAG_NEFMETA1: u16 = 0x008C;

const NEF_COMPRESSION_UNCOMPRESSED: u16 = 2;
const NEF_COMPRESSION_PACKED_14BIT: u16 = 10;
const NEF_COMPRESSION_HE: u16 = 13;
const NEF_COMPRESSION_HE_STAR: u16 = 14;

const NEFMETA_VER_LOSSLESS: u8 = 0x46;
const NEFMETA_VER_LOSSY_CURVE: u8 = 0x44;
const NEFMETA_V0_SKIP_2110: u8 = 0x49;
const NEFMETA_V1_SKIP_2110: u8 = 0x58;
const NEFMETA_V1_CURVE_NORMAL: u8 = 0x20;
const NEFMETA_V1_CURVE_QUARTERED: u8 = 0x40;
const NEFMETA_SPLIT_ROW_OFFSET: usize = 562;
const NEFMETA_ENCRYPTED_BLOCK_SIZE: usize = 2110;

const HUFF_TABLE_LOSSLESS_12: usize = 2;
const HUFF_TABLE_14BIT_OFFSET: usize = 3;

#[derive(Debug, Clone, Copy)]
struct TiffView {
    little_endian: bool,
    base: usize,
}

#[derive(Debug, Clone)]
struct RawEntry {
    tag: u16,
    field_type: u16,
    count: u32,
    value_bytes: [u8; 4],
    value_offset: usize,
}

impl RawEntry {
    fn byte_size(&self) -> Result<usize, String> {
        let elem_size: usize = match self.field_type {
            TYPE_SHORT => 2,
            TYPE_LONG => 4,
            5 => 8, // RATIONAL
            _ => 1, // BYTE, ASCII, UNDEFINED
        };
        (self.count as usize)
            .checked_mul(elem_size)
            .ok_or_else(|| "TIFF: entry byte_size overflow".to_string())
    }
}

impl TiffView {
    fn parse_header(data: &[u8], header_start: usize) -> Result<(Self, u32), String> {
        let header_end = header_start
            .checked_add(8)
            .ok_or_else(|| "TIFF: header offset overflow".to_string())?;
        let buf = data
            .get(header_start..header_end)
            .ok_or_else(|| format!("TIFF: truncated header at {header_start}"))?;

        let little_endian = match &buf[0..2] {
            b"II" => true,
            b"MM" => false,
            other => return Err(format!("TIFF: bad endian mark {other:02X?}")),
        };
        let view = TiffView {
            little_endian,
            base: header_start,
        };
        let magic = view.decode_u16([buf[2], buf[3]]);
        if magic != 0x002A {
            return Err(format!("TIFF: bad magic 0x{magic:04X}"));
        }
        let first_ifd = view.decode_u32([buf[4], buf[5], buf[6], buf[7]]);
        Ok((view, first_ifd))
    }

    fn decode_u16(&self, b: [u8; 2]) -> u16 {
        if self.little_endian {
            u16::from_le_bytes(b)
        } else {
            u16::from_be_bytes(b)
        }
    }

    fn decode_u32(&self, b: [u8; 4]) -> u32 {
        if self.little_endian {
            u32::from_le_bytes(b)
        } else {
            u32::from_be_bytes(b)
        }
    }

    fn decode_u16_slice(&self, slice: &[u8]) -> Result<u16, String> {
        let b = slice
            .get(0..2)
            .ok_or_else(|| "TIFF: u16 slice truncated".to_string())?;
        Ok(self.decode_u16([b[0], b[1]]))
    }

    fn decode_u32_slice(&self, slice: &[u8]) -> Result<u32, String> {
        let b = slice
            .get(0..4)
            .ok_or_else(|| "TIFF: u32 slice truncated".to_string())?;
        Ok(self.decode_u32([b[0], b[1], b[2], b[3]]))
    }

    fn abs_from_ifd_offset(&self, ifd_offset: u32) -> Result<usize, String> {
        self.base
            .checked_add(ifd_offset as usize)
            .ok_or_else(|| "TIFF: IFD offset overflow".to_string())
    }

    fn read_ifd(&self, data: &[u8], ifd_offset: u32) -> Result<Vec<RawEntry>, String> {
        let abs = self.abs_from_ifd_offset(ifd_offset)?;
        let count_end = abs
            .checked_add(2)
            .ok_or_else(|| "TIFF: IFD count offset overflow".to_string())?;
        let count_slice = data
            .get(abs..count_end)
            .ok_or_else(|| format!("TIFF: IFD count truncated at {abs}"))?;
        let count = self.decode_u16_slice(count_slice)? as usize;
        if count > 1024 {
            return Err(format!("TIFF: implausible IFD entry count {count}"));
        }

        let entries_bytes_len = count
            .checked_mul(12)
            .ok_or_else(|| "TIFF: IFD entry table overflow".to_string())?;
        let entries_end = count_end
            .checked_add(entries_bytes_len)
            .ok_or_else(|| "TIFF: IFD entries end overflow".to_string())?;
        let entries_buf = data
            .get(count_end..entries_end)
            .ok_or_else(|| format!("TIFF: IFD entries truncated at {abs}"))?;

        let mut entries = Vec::with_capacity(count);
        for (i, chunk) in entries_buf.chunks_exact(12).enumerate() {
            let entry_offset = i
                .checked_mul(12)
                .and_then(|o| count_end.checked_add(o))
                .ok_or_else(|| "TIFF: entry offset overflow".to_string())?;
            let value_offset = entry_offset
                .checked_add(8)
                .ok_or_else(|| "TIFF: value offset overflow".to_string())?;
            entries.push(RawEntry {
                tag: self.decode_u16([chunk[0], chunk[1]]),
                field_type: self.decode_u16([chunk[2], chunk[3]]),
                count: self.decode_u32([chunk[4], chunk[5], chunk[6], chunk[7]]),
                value_bytes: [chunk[8], chunk[9], chunk[10], chunk[11]],
                value_offset,
            });
        }
        Ok(entries)
    }

    fn find_entry<'b>(&self, entries: &'b [RawEntry], tag: u16) -> Option<&'b RawEntry> {
        entries.iter().find(|e| e.tag == tag)
    }

    fn entry_scalar(&self, e: &RawEntry) -> Option<u32> {
        if e.count != 1 {
            return None;
        }
        match e.field_type {
            TYPE_SHORT => Some(self.decode_u16([e.value_bytes[0], e.value_bytes[1]]) as u32),
            TYPE_LONG => Some(self.decode_u32(e.value_bytes)),
            _ => None,
        }
    }

    fn entry_u32_array(&self, data: &[u8], e: &RawEntry) -> Result<Vec<u32>, String> {
        let elem_size = match e.field_type {
            TYPE_SHORT => 2usize,
            TYPE_LONG => 4usize,
            other => return Err(format!("TIFF: expected SHORT/LONG array, got type {other}")),
        };
        let n = e.count as usize;
        if n == 0 {
            return Ok(Vec::new());
        }
        let total = n
            .checked_mul(elem_size)
            .ok_or_else(|| "TIFF: array byte size overflow".to_string())?;
        let slice = if total <= 4 {
            e.value_bytes
                .get(..total)
                .ok_or_else(|| "TIFF: inline array slice error".to_string())?
        } else {
            let abs = self.abs_from_ifd_offset(self.decode_u32(e.value_bytes))?;
            let end = abs
                .checked_add(total)
                .ok_or_else(|| "TIFF: out-of-line array overflow".to_string())?;
            data.get(abs..end)
                .ok_or_else(|| format!("TIFF: array truncated at {abs}"))?
        };

        let mut out = Vec::with_capacity(n);
        for chunk in slice.chunks_exact(elem_size) {
            out.push(match e.field_type {
                TYPE_SHORT => self.decode_u16_slice(chunk)? as u32,
                _ => self.decode_u32_slice(chunk)?,
            });
        }
        Ok(out)
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
struct CompressionPatch {
    pos: usize,
    field_type: u16,
}

#[derive(Debug, Clone, PartialEq, Eq)]
enum NefRawFormat {
    NikonLossless {
        huff_select: usize,
        initial_predictors: [[i32; 2]; 2],
        split_row: usize,
    },
    NikonHe {
        compression_patch: CompressionPatch,
        mn_0x51_comp_pos: Option<usize>,
        mn_0x93_comp: Option<(usize, bool)>,
    },
    Uncompressed14,
}

#[derive(Debug, Clone)]
struct ParsedNefInfo {
    raw_strip_offset: usize,
    raw_strip_length: usize,
    strip_byte_counts_pos: usize,
    little_endian: bool,
    width: usize,
    height: usize,
    bps: u32,
    format: NefRawFormat,
}

struct RawCandidate {
    area: u64,
    width: usize,
    height: usize,
    bps: u32,
    compression: u32,
    compression_patch: Option<CompressionPatch>,
    raw_strip_offset: usize,
    raw_strip_length: usize,
    strip_byte_counts_pos: Option<usize>,
    is_single_strip_long_count: bool,
    is_jpeg_xs: bool,
}

fn open_nikon_makernote(
    main: &TiffView,
    data: &[u8],
    makernote_entry: &RawEntry,
) -> Result<(TiffView, Vec<RawEntry>), String> {
    let mn_size = makernote_entry.byte_size()?;
    if mn_size < MAKERNOTE_HEADER_SIZE {
        return Err("NEF: MakerNote too small".into());
    }
    let makernote_rel = main.decode_u32(makernote_entry.value_bytes);
    let makernote_abs = main.abs_from_ifd_offset(makernote_rel)?;
    let hdr_end = makernote_abs
        .checked_add(MAKERNOTE_HEADER_SIZE)
        .ok_or_else(|| "NEF: MakerNote header overflow".to_string())?;
    let header = data
        .get(makernote_abs..hdr_end)
        .ok_or_else(|| "NEF: MakerNote header truncated".to_string())?;
    if &header[..6] != MAKERNOTE_HEADER {
        return Err("NEF: not a Nikon MakerNote".into());
    }

    let (embedded, nikon_ifd_offset) = TiffView::parse_header(data, hdr_end)?;
    let nikon_ifd = embedded.read_ifd(data, nikon_ifd_offset)?;
    Ok((embedded, nikon_ifd))
}

fn parse_nikon_meta(
    meta: &[u8],
    embedded: &TiffView,
    bps: u32,
) -> Result<(usize, [[i32; 2]; 2], usize), String> {
    if meta.len() < 10 {
        return Err("NefMeta too short".into());
    }

    let v0 = meta[0];
    let v1 = meta[1];

    let mut pos = 2usize;
    if (v0 == NEFMETA_V0_SKIP_2110 || v1 == NEFMETA_V1_SKIP_2110)
        && pos
            .checked_add(NEFMETA_ENCRYPTED_BLOCK_SIZE)
            .and_then(|p| p.checked_add(8))
            .is_some_and(|end| end <= meta.len())
    {
        pos += NEFMETA_ENCRYPTED_BLOCK_SIZE;
    }

    if bps != 12 && bps != 14 {
        return Err(format!("unsupported BitsPerSample {bps}; expected 12 or 14"));
    }

    let mut huff_select: usize = 0;
    if v0 == NEFMETA_VER_LOSSLESS {
        huff_select = HUFF_TABLE_LOSSLESS_12;
    }
    if bps == 14 {
        huff_select += HUFF_TABLE_14BIT_OFFSET;
    }

    let pred_end = pos
        .checked_add(8)
        .ok_or_else(|| "NefMeta: predictor offset overflow".to_string())?;
    if pred_end > meta.len() {
        return Err("NefMeta: predictor data truncated".into());
    }

    // Read order matches rawspeed / nef-compactor: pUp[0][0], pUp[1][0], pUp[0][1], pUp[1][1]
    let val0 = embedded.decode_u16_slice(&meta[pos..pos + 2])? as i32;
    let val1 = embedded.decode_u16_slice(&meta[pos + 2..pos + 4])? as i32;
    let val2 = embedded.decode_u16_slice(&meta[pos + 4..pos + 6])? as i32;
    let val3 = embedded.decode_u16_slice(&meta[pos + 6..pos + 8])? as i32;
    pos = pred_end;

    let mut split_row = 0usize;
    if let Some(csize_end) = pos.checked_add(2) {
        if csize_end <= meta.len() {
            let csize = embedded.decode_u16_slice(&meta[pos..csize_end])? as usize;
            if v0 == NEFMETA_VER_LOSSY_CURVE
                && (v1 == NEFMETA_V1_CURVE_NORMAL || v1 == NEFMETA_V1_CURVE_QUARTERED)
                && csize > 1
            {
                if let Some(sr_slice) = meta.get(NEFMETA_SPLIT_ROW_OFFSET..NEFMETA_SPLIT_ROW_OFFSET + 2) {
                    split_row = embedded.decode_u16_slice(sr_slice)? as usize;
                }
            }
        }
    }

    Ok((huff_select, [[val0, val2], [val1, val3]], split_row))
}

fn parse_nef_lossless_info(orig_nef_bytes: &[u8]) -> Result<ParsedNefInfo, String> {
    let (main, ifd0_offset) = TiffView::parse_header(orig_nef_bytes, 0)?;
    let ifd0 = main.read_ifd(orig_nef_bytes, ifd0_offset)?;

    let subifds_entry = main
        .find_entry(&ifd0, TAG_SUB_IFDS)
        .ok_or_else(|| "NEF: no SubIFDs found".to_string())?;
    let subifd_offsets = main.entry_u32_array(orig_nef_bytes, subifds_entry)?;

    let mut best_raw: Option<RawCandidate> = None;

    for offset in subifd_offsets {
        let Ok(entries) = main.read_ifd(orig_nef_bytes, offset) else {
            continue;
        };

        let compression_entry = main.find_entry(&entries, TAG_COMPRESSION);
        let compression = compression_entry
            .and_then(|e| main.entry_scalar(e))
            .unwrap_or(1);
        let compression_patch = compression_entry.and_then(|e| {
            if e.count == 1 && (e.field_type == TYPE_SHORT || e.field_type == TYPE_LONG) {
                Some(CompressionPatch {
                    pos: e.value_offset,
                    field_type: e.field_type,
                })
            } else {
                None
            }
        });

        if compression != COMPRESSION_NIKON_LOSSLESS && compression != COMPRESSION_UNCOMPRESSED {
            continue;
        }

        let width = main
            .find_entry(&entries, TAG_IMAGE_WIDTH)
            .and_then(|e| main.entry_scalar(e))
            .unwrap_or(0) as usize;
        let height = main
            .find_entry(&entries, TAG_IMAGE_LENGTH)
            .and_then(|e| main.entry_scalar(e))
            .unwrap_or(0) as usize;

        let offsets = main
            .find_entry(&entries, TAG_STRIP_OFFSETS)
            .map(|e| main.entry_u32_array(orig_nef_bytes, e))
            .transpose()?
            .unwrap_or_default();
        let counts_entry = main.find_entry(&entries, TAG_STRIP_BYTE_COUNTS);
        let counts = counts_entry
            .map(|e| main.entry_u32_array(orig_nef_bytes, e))
            .transpose()?
            .unwrap_or_default();

        let strip_offset = offsets.iter().copied().min().unwrap_or(0) as usize;
        let mut strip_end = 0usize;
        for (&o, &c) in offsets.iter().zip(&counts) {
            let end = (o as usize)
                .checked_add(c as usize)
                .ok_or_else(|| "NEF: strip end overflow".to_string())?;
            if end > strip_end {
                strip_end = end;
            }
        }
        let strip_length = strip_end.saturating_sub(strip_offset);
        if strip_length == 0 {
            continue;
        }

        let bps = main
            .find_entry(&entries, TAG_BITS_PER_SAMPLE)
            .and_then(|e| main.entry_scalar(e))
            .unwrap_or(14);

        let area = (width as u64).saturating_mul(height as u64);
        let is_bigger = best_raw.as_ref().is_none_or(|r| area > r.area);
        if !is_bigger {
            continue;
        }

        let is_jpeg_xs = strip_offset
            .checked_add(4)
            .and_then(|end| orig_nef_bytes.get(strip_offset..end))
            .is_some_and(|hdr| hdr == JPEG_XS_SOC_CAP);

        let (strip_byte_counts_pos, is_single_strip_long_count) = match counts_entry {
            Some(ce) if ce.count == 1 && ce.field_type == TYPE_LONG && offsets.len() == 1 => {
                (Some(ce.value_offset), true)
            }
            _ => (None, false),
        };

        best_raw = Some(RawCandidate {
            area,
            width,
            height,
            bps,
            compression,
            compression_patch,
            raw_strip_offset: strip_offset,
            raw_strip_length: strip_length,
            strip_byte_counts_pos,
            is_single_strip_long_count,
            is_jpeg_xs,
        });
    }

    let raw = best_raw.ok_or_else(|| "NEF: no raw data strip found".to_string())?;
    let strip_byte_counts_pos = if raw.is_single_strip_long_count {
        raw.strip_byte_counts_pos
            .ok_or_else(|| "NEF: missing StripByteCounts position".to_string())?
    } else {
        return Err(
            "NEF: raw SubIFD must use single-strip StripByteCounts (count == 1, type == LONG)"
                .into(),
        );
    };

    // Parse MakerNote (required for Nikon Lossless / HE; optional for Uncompressed 14-bit).
    let makernote = main
        .find_entry(&ifd0, TAG_EXIF_IFD)
        .and_then(|e| main.entry_scalar(e))
        .and_then(|off| main.read_ifd(orig_nef_bytes, off).ok())
        .and_then(|exif_ifd| {
            main.find_entry(&exif_ifd, TAG_MAKERNOTE)
                .and_then(|mn| open_nikon_makernote(&main, orig_nef_bytes, mn).ok())
        });

    let mut mn_0x51_comp: Option<(usize, u16)> = None;
    let mut mn_0x93_comp: Option<(usize, u16, bool)> = None;
    if let Some((ref embedded, ref nikon_ifd)) = makernote {
        if let Some(e51) = embedded.find_entry(nikon_ifd, TAG_MAKERNOTE_0X51) {
            if let Ok(sz) = e51.byte_size() {
                if sz >= 12 {
                    if let Ok(abs_off) =
                        embedded.abs_from_ifd_offset(embedded.decode_u32(e51.value_bytes))
                    {
                        if let Some(comp_pos) = abs_off.checked_add(10) {
                            if let Some(comp_end) = comp_pos.checked_add(2) {
                                if let Some(b) = orig_nef_bytes.get(comp_pos..comp_end) {
                                    mn_0x51_comp =
                                        Some((comp_pos, u16::from_le_bytes([b[0], b[1]])));
                                }
                            }
                        }
                    }
                }
            }
        }
        if let Some(e93) = embedded.find_entry(nikon_ifd, TAG_NEF_COMPRESSION) {
            if e93.count == 1 && e93.field_type == TYPE_SHORT {
                let val = embedded.decode_u16([e93.value_bytes[0], e93.value_bytes[1]]);
                mn_0x93_comp = Some((e93.value_offset, val, embedded.little_endian));
            }
        }
    }

    let nef_compression = mn_0x51_comp
        .map(|(_, v)| v)
        .or_else(|| mn_0x93_comp.map(|(_, v, _)| v));

    let format = if raw.compression == COMPRESSION_UNCOMPRESSED {
        if raw.bps != 14 {
            return Err(format!(
                "Unsupported NEF compression 1 BitsPerSample {} (expected 14)",
                raw.bps
            ));
        }
        if nef_compression == Some(NEF_COMPRESSION_PACKED_14BIT) {
            return Err(
                "Unsupported NEF compression 1 format: 14-bit packed uncompressed NEF is not supported"
                    .into(),
            );
        }
        let expected_bytes = raw
            .width
            .checked_mul(raw.height)
            .and_then(|px| px.checked_mul(2))
            .ok_or_else(|| "NEF: uncompressed strip size overflow".to_string())?;
        if raw.raw_strip_length != expected_bytes {
            return Err(format!(
                "Unsupported NEF compression 1 strip length {} (expected {} for {}x{} 14-bit unpacked)",
                raw.raw_strip_length, expected_bytes, raw.width, raw.height
            ));
        }
        NefRawFormat::Uncompressed14
    } else if raw.compression != COMPRESSION_NIKON_LOSSLESS {
        return Err(format!(
            "Unsupported NEF compression {} (expected Nikon Lossless 34713 or Uncompressed 1)",
            raw.compression
        ));
    } else if raw.is_jpeg_xs
        || matches!(
            nef_compression,
            Some(NEF_COMPRESSION_HE | NEF_COMPRESSION_HE_STAR)
        )
    {
        if !raw.is_jpeg_xs {
            return Err(
                "Unsupported NEF format: Nikon HE/HE* metadata without JPEG-XS bitstream".into(),
            );
        }
        if raw.bps != 14 {
            return Err(format!(
                "Unsupported Nikon HE/HE* BitsPerSample {} (expected 14)",
                raw.bps
            ));
        }
        let compression_patch = raw.compression_patch.ok_or_else(|| {
            "Unsafe NEF layout: SubIFD Compression tag cannot be patched in place".to_string()
        })?;
        let mn_0x51_comp_pos = mn_0x51_comp.map(|(pos, _)| pos);
        let mn_0x93_patch = mn_0x93_comp.map(|(pos, _, le)| (pos, le));
        if mn_0x51_comp_pos.is_none() && mn_0x93_patch.is_none() {
            return Err(
                "Unsafe NEF layout: Nikon HE/HE* MakerNote compression tag (0x0051/0x0093) not found"
                    .into(),
            );
        }
        NefRawFormat::NikonHe {
            compression_patch,
            mn_0x51_comp_pos,
            mn_0x93_comp: mn_0x93_patch,
        }
    } else {
        // Standard Nikon Lossless Compressed: require MakerNote -> NefMeta2 / NefMeta1.
        let (embedded, nikon_ifd) = makernote.ok_or_else(|| "NEF: no Nikon MakerNote".to_string())?;
        let meta_entry = embedded
            .find_entry(&nikon_ifd, TAG_NEFMETA2)
            .or_else(|| embedded.find_entry(&nikon_ifd, TAG_NEFMETA1))
            .ok_or_else(|| "NEF: no NefMeta tag".to_string())?;

        let meta_byte_size = meta_entry.byte_size()?;
        if meta_byte_size <= 4 {
            return Err("NEF: NefMeta too small".into());
        }
        let meta_offset =
            embedded.abs_from_ifd_offset(embedded.decode_u32(meta_entry.value_bytes))?;
        let meta_end = meta_offset
            .checked_add(meta_byte_size)
            .ok_or_else(|| "NEF: NefMeta end overflow".to_string())?;
        let meta_bytes = orig_nef_bytes
            .get(meta_offset..meta_end)
            .ok_or_else(|| "NEF: NefMeta data truncated".to_string())?;

        let (huff_select, initial_predictors, split_row) =
            parse_nikon_meta(meta_bytes, &embedded, raw.bps)?;

        NefRawFormat::NikonLossless {
            huff_select,
            initial_predictors,
            split_row,
        }
    };

    Ok(ParsedNefInfo {
        raw_strip_offset: raw.raw_strip_offset,
        raw_strip_length: raw.raw_strip_length,
        strip_byte_counts_pos,
        little_endian: main.little_endian,
        width: raw.width,
        height: raw.height,
        bps: raw.bps,
        format,
    })
}

/// Decoding mode for [`NefFastDecodeInfo`].
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) enum NefFastMode {
    /// True lossless Nikon Compressed (`v0 == 0x46`), no linearization curve / dithering.
    Lossless,
    /// Nikon Lossy Compressed (`v0 == 0x44`, `v1 ∈ {0x20, 0x40}`) with interpolated
    /// linearization curve (`len == 1 << real_bps`) and optional `split_row` Huffman switch.
    LossyCurve {
        real_bps: u32,
        split_row: usize,
        curve: Vec<u16>,
    },
}

/// Read-only metadata extracted from a qualifying Nikon Compressed (`34713`)
/// NEF (single/multi-strip lossless or lossy curve `v0 == 0x44`) for the fast
/// pure-Rust decoder (`crate::decode::fast_nef`).
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct NefFastDecodeInfo {
    pub raw_strip_offset: usize,
    pub raw_strip_length: usize,
    pub first_strip_length: usize,
    pub width: usize,
    pub height: usize,
    pub bps: u32,
    pub huff_select: usize,
    pub initial_predictors: [[i32; 2]; 2],
    pub mode: NefFastMode,
}

/// Fast, zero-copy read-only inspection of TIFF / SubIFD / Nikon MakerNote (`NefMeta2`)
/// headers to determine whether `data` qualifies for the pure-Rust Nikon NEF fast decoder
/// (contiguous single- or multi-strip lossless `v0 == 0x46`, or lossy curve `v0 == 0x44`
/// with `v1 ∈ {0x20, 0x40}`). Returns `None` cleanly on any non-Nikon, encrypted,
/// non-contiguous multi-strip, JPEG-XS (HE/HE*), or malformed input so callers can fall
/// back seamlessly to `rawler`.
pub(crate) fn parse_nef_fast_decode_info(data: &[u8]) -> Option<NefFastDecodeInfo> {
    let (main, ifd0_offset) = TiffView::parse_header(data, 0).ok()?;
    let ifd0 = main.read_ifd(data, ifd0_offset).ok()?;

    let subifds_entry = main.find_entry(&ifd0, TAG_SUB_IFDS)?;
    let subifd_offsets = main.entry_u32_array(data, subifds_entry).ok()?;

    struct FastRawCandidate {
        area: u64,
        width: usize,
        height: usize,
        bps: u32,
        compression: u32,
        raw_strip_offset: usize,
        raw_strip_length: usize,
        first_strip_length: usize,
        strip_count: usize,
        strips_contiguous: bool,
        counts_is_long: bool,
        rows_per_strip: Option<usize>,
        is_jpeg_xs: bool,
    }

    let mut best_raw: Option<FastRawCandidate> = None;

    for offset in subifd_offsets {
        let Ok(entries) = main.read_ifd(data, offset) else {
            continue;
        };

        let compression = main
            .find_entry(&entries, TAG_COMPRESSION)
            .and_then(|e| main.entry_scalar(e))
            .unwrap_or(1);

        if compression != COMPRESSION_NIKON_LOSSLESS && compression != 1 {
            continue;
        }

        let width = main
            .find_entry(&entries, TAG_IMAGE_WIDTH)
            .and_then(|e| main.entry_scalar(e))
            .unwrap_or(0) as usize;
        let height = main
            .find_entry(&entries, TAG_IMAGE_LENGTH)
            .and_then(|e| main.entry_scalar(e))
            .unwrap_or(0) as usize;
        if width == 0 || height == 0 {
            continue;
        }

        let offsets = main
            .find_entry(&entries, TAG_STRIP_OFFSETS)
            .map(|e| main.entry_u32_array(data, e))
            .transpose()
            .ok()?
            .unwrap_or_default();
        let counts_entry = main.find_entry(&entries, TAG_STRIP_BYTE_COUNTS);
        let counts_is_long = counts_entry.is_some_and(|e| e.field_type == TYPE_LONG);
        let counts = counts_entry
            .map(|e| main.entry_u32_array(data, e))
            .transpose()
            .ok()?
            .unwrap_or_default();

        if offsets.is_empty() || offsets.len() != counts.len() {
            continue;
        }

        // Verify strict contiguity: `offsets[i] + counts[i] == offsets[i + 1]` for all strips,
        // matching `rawler`'s contiguous multi-strip read (`nef.rs:213-227`).
        let strip_offset = offsets[0] as usize;
        let first_strip_length = counts[0] as usize;
        let mut running_end = strip_offset;
        let mut strips_contiguous = true;
        for (&o, &c) in offsets.iter().zip(&counts) {
            if (o as usize) != running_end {
                strips_contiguous = false;
                break;
            }
            match running_end.checked_add(c as usize) {
                Some(next) => running_end = next,
                None => {
                    strips_contiguous = false;
                    break;
                }
            }
        }
        let strip_length = if strips_contiguous {
            running_end.saturating_sub(strip_offset)
        } else {
            let mut total = 0usize;
            for &c in &counts {
                total = total.checked_add(c as usize)?;
            }
            total
        };
        if strip_length == 0 {
            continue;
        }

        let bps = main
            .find_entry(&entries, TAG_BITS_PER_SAMPLE)
            .and_then(|e| main.entry_scalar(e))
            .unwrap_or(0);

        let area = (width as u64).checked_mul(height as u64)?;
        if best_raw.as_ref().is_some_and(|r| area <= r.area) {
            continue;
        }

        let rows_per_strip = main
            .find_entry(&entries, TAG_ROWS_PER_STRIP)
            .and_then(|e| main.entry_scalar(e))
            .map(|v| v as usize);

        let is_jpeg_xs = strip_offset
            .checked_add(4)
            .and_then(|end| data.get(strip_offset..end))
            .is_some_and(|hdr| hdr == JPEG_XS_SOC_CAP);

        best_raw = Some(FastRawCandidate {
            area,
            width,
            height,
            bps,
            compression,
            raw_strip_offset: strip_offset,
            raw_strip_length: strip_length,
            first_strip_length,
            strip_count: offsets.len(),
            strips_contiguous,
            counts_is_long,
            rows_per_strip,
            is_jpeg_xs,
        });
    }

    let raw = best_raw?;
    if raw.compression != COMPRESSION_NIKON_LOSSLESS
        || raw.is_jpeg_xs
        || !raw.strips_contiguous
        || (raw.bps != 12 && raw.bps != 14)
        || raw.width == 0
        || raw.height == 0
        || raw.width % 2 != 0
    {
        return None;
    }

    // Align with `rawler` `nef.rs:217-227`:
    // - When `rows_per_strip != height`, `rawler` sums LONG `StripByteCounts`.
    // - When `rows_per_strip == height` (or tag absent), `rawler` only reads `counts[0]`,
    //   so multi-strip requires `rows_per_strip` to be present and `!= height` with LONG counts.
    let rps_matches_height = raw.rows_per_strip.unwrap_or(raw.height) == raw.height;
    if raw.strip_count > 1 {
        if rps_matches_height || !raw.counts_is_long {
            return None;
        }
    } else if !rps_matches_height && !raw.counts_is_long {
        return None;
    }

    let strip_end = raw.raw_strip_offset.checked_add(raw.raw_strip_length)?;
    if strip_end > data.len() {
        return None;
    }

    let exif_entry = main.find_entry(&ifd0, TAG_EXIF_IFD)?;
    let exif_offset = main.entry_scalar(exif_entry)?;
    let exif_ifd = main.read_ifd(data, exif_offset).ok()?;

    let makernote_entry = main.find_entry(&exif_ifd, TAG_MAKERNOTE)?;
    let (embedded, nikon_ifd) = open_nikon_makernote(&main, data, makernote_entry).ok()?;

    // Match rawler's endianness invariant between outer TIFF and MakerNote TIFF.
    if main.little_endian != embedded.little_endian {
        return None;
    }

    let meta_entry = embedded
        .find_entry(&nikon_ifd, TAG_NEFMETA2)
        .or_else(|| embedded.find_entry(&nikon_ifd, TAG_NEFMETA1))?;

    let meta_byte_size = meta_entry.byte_size().ok()?;
    if meta_byte_size < 10 {
        return None;
    }
    let meta_offset = embedded
        .abs_from_ifd_offset(embedded.decode_u32(meta_entry.value_bytes))
        .ok()?;
    let meta_end = meta_offset.checked_add(meta_byte_size)?;
    let meta_bytes = data.get(meta_offset..meta_end)?;

    let v0 = meta_bytes[0];
    let v1 = meta_bytes[1];
    // Reject encrypted NefMeta (`v0 == 0x49 (73)` or `v1 == 0x58 (88)`).
    if v0 == NEFMETA_V0_SKIP_2110 || v1 == NEFMETA_V1_SKIP_2110 {
        return None;
    }

    // Read initial predictors at `meta_bytes[2..10]` (matches `rawler` `nef.rs:626-627`).
    let val0 = embedded.decode_u16_slice(&meta_bytes[2..4]).ok()? as i32;
    let val1 = embedded.decode_u16_slice(&meta_bytes[4..6]).ok()? as i32;
    let val2 = embedded.decode_u16_slice(&meta_bytes[6..8]).ok()? as i32;
    let val3 = embedded.decode_u16_slice(&meta_bytes[8..10]).ok()? as i32;
    let initial_predictors = [[val0, val2], [val1, val3]];

    if v0 == NEFMETA_VER_LOSSLESS {
        let huff_select = if raw.bps == 14 {
            HUFF_TABLE_LOSSLESS_12 + HUFF_TABLE_14BIT_OFFSET
        } else {
            HUFF_TABLE_LOSSLESS_12
        };
        return Some(NefFastDecodeInfo {
            raw_strip_offset: raw.raw_strip_offset,
            raw_strip_length: raw.raw_strip_length,
            first_strip_length: raw.first_strip_length,
            width: raw.width,
            height: raw.height,
            bps: raw.bps,
            huff_select,
            initial_predictors,
            mode: NefFastMode::Lossless,
        });
    }

    // Nikon Lossy Compressed (`v0 == 0x44 (68)` with `v1 ∈ {0x20 (32), 0x40 (64)}`),
    // matching `rawler-0.8.0/src/decoders/nef.rs:638-664`.
    if v0 == NEFMETA_VER_LOSSY_CURVE
        && (v1 == NEFMETA_V1_CURVE_NORMAL || v1 == NEFMETA_V1_CURVE_QUARTERED)
    {
        let huff_select = if raw.bps == 14 {
            HUFF_TABLE_14BIT_OFFSET
        } else {
            0
        };
        let real_bps = if v1 == NEFMETA_V1_CURVE_QUARTERED {
            raw.bps.checked_sub(2)?
        } else {
            raw.bps
        };
        if !(8..=14).contains(&real_bps) {
            return None;
        }
        let max = 1usize << real_bps;

        // `csize` at offset 10..12, `split` at offset 562..564.
        if meta_bytes.len() < NEFMETA_SPLIT_ROW_OFFSET + 2 {
            return None;
        }
        let csize = embedded.decode_u16_slice(&meta_bytes[10..12]).ok()? as usize;
        if csize <= 1 {
            return None;
        }
        let step = max / (csize - 1);
        if step == 0 || (csize - 1).checked_mul(step) != Some(max) {
            return None;
        }
        let ctrl_bytes = csize.checked_mul(2)?;
        let ctrl_end = 12usize.checked_add(ctrl_bytes)?;
        if ctrl_end > meta_bytes.len() {
            return None;
        }

        // Allocate `max + 1` so `points[(csize - 1) * step] = points[max]` is in-bounds
        // for linear interpolation of the final segment `max - step .. max`.
        let mut points = vec![0u16; max + 1];
        for i in 0..csize {
            let off = 12 + i * 2;
            points[i * step] = embedded.decode_u16_slice(&meta_bytes[off..off + 2]).ok()?;
        }
        for i in 0..max {
            let b_scale = i % step;
            let a_pos = i - b_scale;
            let b_pos = a_pos + step;
            let a_scale = step - b_scale;
            points[i] = ((a_scale * points[a_pos] as usize + b_scale * points[b_pos] as usize)
                / step) as u16;
        }
        points.truncate(max);

        let split_row = embedded
            .decode_u16_slice(&meta_bytes[NEFMETA_SPLIT_ROW_OFFSET..NEFMETA_SPLIT_ROW_OFFSET + 2])
            .ok()? as usize;

        return Some(NefFastDecodeInfo {
            raw_strip_offset: raw.raw_strip_offset,
            raw_strip_length: raw.raw_strip_length,
            first_strip_length: raw.first_strip_length,
            width: raw.width,
            height: raw.height,
            bps: raw.bps,
            huff_select,
            initial_predictors,
            mode: NefFastMode::LossyCurve {
                real_bps,
                split_row,
                curve: points,
            },
        });
    }

    None
}

// ─── Public Export & Verification API ────────────────────────────────────────

/// Raw sensor dimensions and bit depth of a validated Nikon Lossless NEF.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct NefRawSpec {
    pub width: usize,
    pub height: usize,
    pub bps: u32,
}

fn validate_nef_lossless_info(nef_bytes: &[u8]) -> Result<(ParsedNefInfo, usize), String> {
    let info = parse_nef_lossless_info(nef_bytes)?;

    // Safety check 1: Format-specific validation.
    match &info.format {
        NefRawFormat::NikonLossless {
            huff_select,
            split_row,
            ..
        } => {
            if info.bps != 12 && info.bps != 14 {
                return Err(format!(
                    "unsupported BitsPerSample {}; expected 12 or 14",
                    info.bps
                ));
            }
            let expected_huff_select = if info.bps == 14 { 5 } else { 2 };
            if *split_row != 0 || *huff_select != expected_huff_select {
                return Err(format!(
                    "Unsupported NEF Huffman configuration (huff_select={}, bps={}, split_row={}; lossless 12/14-bit only)",
                    huff_select, info.bps, split_row
                ));
            }
        }
        NefRawFormat::NikonHe {
            compression_patch,
            mn_0x51_comp_pos,
            mn_0x93_comp,
        } => {
            let comp_end = compression_patch
                .pos
                .checked_add(4)
                .ok_or_else(|| "NEF: Compression patch offset overflow".to_string())?;
            if comp_end > info.raw_strip_offset {
                return Err(
                    "Unsafe NEF layout: SubIFD Compression lies inside or after raw strip".into(),
                );
            }
            if let Some(pos) = mn_0x51_comp_pos {
                let end = pos
                    .checked_add(2)
                    .ok_or_else(|| "NEF: MakerNote 0x0051 offset overflow".to_string())?;
                if end > info.raw_strip_offset {
                    return Err(
                        "Unsafe NEF layout: MakerNote 0x0051 lies inside or after raw strip".into(),
                    );
                }
            }
            if let Some((pos, _)) = mn_0x93_comp {
                let end = pos
                    .checked_add(4)
                    .ok_or_else(|| "NEF: MakerNote 0x0093 offset overflow".to_string())?;
                if end > info.raw_strip_offset {
                    return Err(
                        "Unsafe NEF layout: MakerNote 0x0093 lies inside or after raw strip".into(),
                    );
                }
            }
        }
        NefRawFormat::Uncompressed14 => {}
    }

    // Safety check 2: Raw strip must terminate exactly at EOF so patching StripByteCounts
    // cannot shift or invalidate any downstream TIFF/EXIF/MakerNote/JPEG offset.
    if info.raw_strip_offset.checked_add(info.raw_strip_length) != Some(nef_bytes.len()) {
        return Err(format!(
            "Unsafe NEF layout: raw strip [{}..{}] does not end at EOF ({})",
            info.raw_strip_offset,
            info.raw_strip_offset.saturating_add(info.raw_strip_length),
            nef_bytes.len()
        ));
    }

    let sbc_end = info
        .strip_byte_counts_pos
        .checked_add(4)
        .ok_or_else(|| "NEF: StripByteCounts offset overflow".to_string())?;
    if sbc_end > info.raw_strip_offset {
        return Err("Unsafe NEF layout: StripByteCounts lies inside or after raw strip".into());
    }

    Ok((info, sbc_end))
}

fn encode_uncompressed_14(pixels: &[u16], little_endian: bool) -> Result<Vec<u8>, String> {
    let out_len = pixels
        .len()
        .checked_mul(2)
        .ok_or_else(|| "NEF: uncompressed strip byte length overflow".to_string())?;
    let mut out = Vec::with_capacity(out_len);
    for &px in pixels {
        if px > 0x3FFF {
            return Err(format!(
                "Uncompressed 14-bit NEF pixel value {px} exceeds 14-bit range (0..=16383)"
            ));
        }
        let bytes = if little_endian {
            px.to_le_bytes()
        } else {
            px.to_be_bytes()
        };
        out.extend_from_slice(&bytes);
    }
    Ok(out)
}

fn decode_uncompressed_14(
    strip: &[u8],
    width: usize,
    height: usize,
    little_endian: bool,
) -> Result<Vec<u16>, String> {
    let expected_pixels = width
        .checked_mul(height)
        .ok_or_else(|| format!("NEF dimensions overflow: {width}x{height}"))?;
    let expected_bytes = expected_pixels
        .checked_mul(2)
        .ok_or_else(|| "NEF: uncompressed strip byte length overflow".to_string())?;
    if strip.len() != expected_bytes {
        return Err(format!(
            "Uncompressed 14-bit NEF strip length mismatch: {} vs {}",
            strip.len(),
            expected_bytes
        ));
    }
    let mut pixels = Vec::with_capacity(expected_pixels);
    for chunk in strip.as_chunks::<2>().0 {
        let raw = if little_endian {
            u16::from_le_bytes(*chunk)
        } else {
            u16::from_be_bytes(*chunk)
        };
        pixels.push(raw & 0x3FFF);
    }
    Ok(pixels)
}

fn encode_and_patch_nef(
    template_nef_bytes: &[u8],
    info: &ParsedNefInfo,
    sbc_end: usize,
    new_pixels: &[u16],
) -> Result<(Vec<u8>, usize), String> {
    let expected_len = info
        .width
        .checked_mul(info.height)
        .ok_or_else(|| format!("NEF dimensions overflow: {}x{}", info.width, info.height))?;
    if new_pixels.len() != expected_len {
        return Err(format!(
            "pixel count mismatch: {} vs {}x{}",
            new_pixels.len(),
            info.width,
            info.height
        ));
    }

    let new_strip = match &info.format {
        NefRawFormat::NikonLossless {
            huff_select,
            initial_predictors,
            split_row,
        } => {
            let strip = nikon_lossless::encode(
                new_pixels,
                info.width,
                info.height,
                info.bps,
                *huff_select,
                *initial_predictors,
                *split_row,
            )?;
            // Mandatory in-memory bit-exact verification.
            let verify = nikon_lossless::decode(
                &strip,
                info.width,
                info.height,
                info.bps,
                *huff_select,
                *initial_predictors,
                *split_row,
            )?;
            if verify.pixels != new_pixels {
                return Err("re-encoded NEF failed bit-exact verification".into());
            }
            strip
        }
        NefRawFormat::NikonHe { .. } | NefRawFormat::Uncompressed14 => {
            let strip = encode_uncompressed_14(new_pixels, info.little_endian)?;
            // Mandatory in-memory bit-exact verification.
            let verify =
                decode_uncompressed_14(&strip, info.width, info.height, info.little_endian)?;
            if verify != new_pixels {
                return Err("re-encoded uncompressed NEF failed bit-exact verification".into());
            }
            strip
        }
    };

    let new_strip_len_u32 = u32::try_from(new_strip.len())
        .map_err(|_| "Re-encoded NEF raw strip exceeds 4 GiB u32 StripByteCounts limit")?;

    let prefix = template_nef_bytes
        .get(..info.raw_strip_offset)
        .ok_or_else(|| "NEF: prefix slice out of bounds".to_string())?;
    let total_out_len = prefix
        .len()
        .checked_add(new_strip.len())
        .ok_or_else(|| "NEF: output length overflow".to_string())?;

    let mut out = Vec::with_capacity(total_out_len);
    out.extend_from_slice(prefix);
    out.extend_from_slice(&new_strip);

    let count_bytes = if info.little_endian {
        new_strip_len_u32.to_le_bytes()
    } else {
        new_strip_len_u32.to_be_bytes()
    };
    let sbc_slot = out
        .get_mut(info.strip_byte_counts_pos..sbc_end)
        .ok_or_else(|| "NEF: StripByteCounts patch slice out of bounds".to_string())?;
    sbc_slot.copy_from_slice(&count_bytes);

    if let NefRawFormat::NikonHe {
        compression_patch,
        mn_0x51_comp_pos,
        mn_0x93_comp,
    } = &info.format
    {
        let comp_slot = out
            .get_mut(compression_patch.pos..compression_patch.pos + 4)
            .ok_or_else(|| "NEF: SubIFD Compression patch slice out of bounds".to_string())?;
        if compression_patch.field_type == TYPE_SHORT {
            let v = if info.little_endian {
                (COMPRESSION_UNCOMPRESSED as u16).to_le_bytes()
            } else {
                (COMPRESSION_UNCOMPRESSED as u16).to_be_bytes()
            };
            comp_slot[0] = v[0];
            comp_slot[1] = v[1];
            comp_slot[2] = 0;
            comp_slot[3] = 0;
        } else {
            let v = if info.little_endian {
                COMPRESSION_UNCOMPRESSED.to_le_bytes()
            } else {
                COMPRESSION_UNCOMPRESSED.to_be_bytes()
            };
            comp_slot.copy_from_slice(&v);
        }

        if let Some(pos) = mn_0x51_comp_pos {
            let slot = out
                .get_mut(*pos..*pos + 2)
                .ok_or_else(|| "NEF: MakerNote 0x0051 patch slice out of bounds".to_string())?;
            slot.copy_from_slice(&NEF_COMPRESSION_UNCOMPRESSED.to_le_bytes());
        }
        if let Some((pos, mn_le)) = mn_0x93_comp {
            let slot = out
                .get_mut(*pos..*pos + 4)
                .ok_or_else(|| "NEF: MakerNote 0x0093 patch slice out of bounds".to_string())?;
            let v = if *mn_le {
                NEF_COMPRESSION_UNCOMPRESSED.to_le_bytes()
            } else {
                NEF_COMPRESSION_UNCOMPRESSED.to_be_bytes()
            };
            slot[0] = v[0];
            slot[1] = v[1];
            slot[2] = 0;
            slot[3] = 0;
        }
    }

    Ok((out, new_strip.len()))
}

/// Inspect a supported NEF (Nikon Lossless, Nikon HE/HE*, or Uncompressed 14-bit)
/// and return its raw dimensions and bit depth, enforcing all safety checks
/// (single-strip EOF raw layout and patchable header metadata).
pub fn inspect_nef_raw_spec(nef_bytes: &[u8]) -> Result<NefRawSpec, String> {
    let (info, _) = validate_nef_lossless_info(nef_bytes)?;
    Ok(NefRawSpec {
        width: info.width,
        height: info.height,
        bps: info.bps,
    })
}

/// Replace the raw Bayer pixels of a supported template NEF, encode (Nikon
/// Lossless for lossless templates; uncompressed 14-bit for HE/HE* and
/// uncompressed templates), bit-exact verify via re-decode, and patch the
/// SubIFD/MakerNote header fields in place.
pub fn replace_nef_raw_pixels(
    template_nef_bytes: &[u8],
    new_pixels: &[u16],
) -> Result<Vec<u8>, String> {
    let (info, sbc_end) = validate_nef_lossless_info(template_nef_bytes)?;
    let (out, _) = encode_and_patch_nef(template_nef_bytes, &info, sbc_end, new_pixels)?;
    Ok(out)
}

/// Decode a supported NEF (Nikon Lossless, Nikon HE/HE*, or Uncompressed 14-bit),
/// run the Z8/Z9 black-level `-1` LSB fix, re-encode (lossless for lossless
/// inputs; uncompressed 14-bit for HE/HE* and uncompressed inputs), bit-exact
/// verify in memory, and return the patched NEF bytes.
///
/// Returns `Ok((None, fix_result, orig_strip_bytes, orig_strip_bytes))` when
/// `!fix_result.applied && !force_export_if_clean`.
pub fn build_fixed_nef_bytes(
    orig_nef_bytes: &[u8],
    black_level: u16,
    force_export_if_clean: bool,
) -> Result<(Option<Vec<u8>>, BlackLevelFixResult, usize, usize), String> {
    let (info, sbc_end) = validate_nef_lossless_info(orig_nef_bytes)?;

    let orig_strip = orig_nef_bytes
        .get(info.raw_strip_offset..orig_nef_bytes.len())
        .ok_or_else(|| "NEF: raw strip slice out of bounds".to_string())?;

    let mut pixels = match &info.format {
        NefRawFormat::NikonLossless {
            huff_select,
            initial_predictors,
            split_row,
        } => {
            nikon_lossless::decode(
                orig_strip,
                info.width,
                info.height,
                info.bps,
                *huff_select,
                *initial_predictors,
                *split_row,
            )?
            .pixels
        }
        NefRawFormat::NikonHe { .. } => crate::decode::nikon_he::decode_nikon_he_strip(
            orig_strip,
            info.width,
            info.height,
            None,
        )
        .map_err(|e| format!("Nikon HE/HE* decode failed: {e:?}"))?,
        NefRawFormat::Uncompressed14 => {
            decode_uncompressed_14(orig_strip, info.width, info.height, info.little_endian)?
        }
    };

    let fix_result =
        black_level_fix::fix_black_level_in_place(&mut pixels, info.width, info.height, black_level);

    if !fix_result.applied && !force_export_if_clean {
        return Ok((
            None,
            fix_result,
            info.raw_strip_length,
            info.raw_strip_length,
        ));
    }

    let (out, new_strip_len) = encode_and_patch_nef(orig_nef_bytes, &info, sbc_end, &pixels)?;

    Ok((Some(out), fix_result, info.raw_strip_length, new_strip_len))
}

fn paths_refer_to_same_file(src_path: &Path, out_path: &Path) -> bool {
    if src_path == out_path {
        return true;
    }
    let Ok(src_canon) = fs::canonicalize(src_path) else {
        return false;
    };
    if let Ok(out_canon) = fs::canonicalize(out_path) {
        return src_canon == out_canon;
    }
    if let Some(file_name) = out_path.file_name() {
        let out_parent = match out_path.parent() {
            Some(p) if !p.as_os_str().is_empty() => p,
            _ => Path::new("."),
        };
        if let Ok(parent_canon) = fs::canonicalize(out_parent) {
            if parent_canon.join(file_name) == src_canon {
                return true;
            }
        }
    }
    false
}

/// Export a fixed copy of `src_path` to `out_path`.
/// Refuses to overwrite `src_path` (checked both directly and via canonical paths).
pub fn export_fixed_nef_file(
    src_path: &Path,
    out_path: &Path,
    black_level: u16,
    force_export_if_clean: bool,
) -> Result<NefExportReport, String> {
    export_fixed_nef_file_inner(src_path, out_path, black_level, force_export_if_clean, false)
        .map(|(report, _)| report)
}

/// Compute the SHA-256 digest of a file using a streaming buffered reader.
pub fn sha256_file(path: &Path) -> Result<[u8; 32], String> {
    let file = File::open(path)
        .map_err(|e| format!("Failed to open '{}' for hashing: {e}", path.display()))?;
    let mut reader = BufReader::with_capacity(1 << 20, file);
    let mut hasher = Sha256::new();
    let mut buf = vec![0u8; 1 << 16];
    loop {
        let n = reader
            .read(&mut buf)
            .map_err(|e| format!("Failed to read '{}' for hashing: {e}", path.display()))?;
        if n == 0 {
            break;
        }
        hasher.update(&buf[..n]);
    }
    Ok(hasher.finalize().into())
}

/// Read `path` back from disk and check that its SHA-256 equals `expected`.
pub fn verify_written_nef_sha256(path: &Path, expected: &[u8; 32]) -> Result<(), String> {
    let actual = sha256_file(path)?;
    if &actual != expected {
        return Err(format!(
            "SHA-256 mismatch for '{}': expected {}, read back {}",
            path.display(),
            hex_lower(expected),
            hex_lower(&actual)
        ));
    }
    Ok(())
}

fn hex_lower(bytes: &[u8]) -> String {
    let mut s = String::with_capacity(bytes.len() * 2);
    for b in bytes {
        s.push_str(&format!("{b:02x}"));
    }
    s
}

/// Like [`export_fixed_nef_file`], optionally verifying the written file.
///
/// The fourth argument is forwarded unchanged to `export_fixed_nef_file` as
/// `force_export_if_clean`. The output file is always created or truncated.
///
/// When `verify_checksum` is true and a file was written, the SHA-256 of the
/// in-memory output bytes is compared with the SHA-256 read back from disk.
/// A mismatch returns `Err`. On success the digest is returned in `Some`.
pub fn export_fixed_nef_file_verified(
    src_path: &Path,
    out_path: &Path,
    black_level: u16,
    overwrite: bool,
    verify_checksum: bool,
) -> Result<(NefExportReport, Option<[u8; 32]>), String> {
    let (report, expected) =
        export_fixed_nef_file_inner(src_path, out_path, black_level, overwrite, verify_checksum)?;
    if let Some(expected) = expected.as_ref() {
        verify_written_nef_sha256(out_path, expected)?;
    }
    Ok((report, expected))
}

fn export_fixed_nef_file_inner(
    src_path: &Path,
    out_path: &Path,
    black_level: u16,
    force_export_if_clean: bool,
    hash_output: bool,
) -> Result<(NefExportReport, Option<[u8; 32]>), String> {
    let t0 = Instant::now();

    if paths_refer_to_same_file(src_path, out_path) {
        return Err("Refusing to overwrite original NEF: output path matches source path".into());
    }

    let orig_nef_bytes = fs::read(src_path)
        .map_err(|e| format!("Failed to read '{}': {e}", src_path.display()))?;

    let (maybe_out, fix_result, orig_strip_bytes, new_strip_bytes) =
        build_fixed_nef_bytes(&orig_nef_bytes, black_level, force_export_if_clean)?;

    let mut out_digest: Option<[u8; 32]> = None;
    let (written, out_file_bytes) = if let Some(out_bytes) = maybe_out {
        if hash_output {
            out_digest = Some(Sha256::digest(&out_bytes).into());
        }
        let mut file = File::create(out_path)
            .map_err(|e| format!("Failed to create '{}': {e}", out_path.display()))?;
        file.write_all(&out_bytes)
            .map_err(|e| format!("Failed to write '{}': {e}", out_path.display()))?;
        file.sync_all()
            .map_err(|e| format!("Failed to sync '{}': {e}", out_path.display()))?;
        (true, out_bytes.len())
    } else {
        (false, 0)
    };

    let report = NefExportReport {
        written,
        out_path: out_path.to_path_buf(),
        fix_result,
        orig_strip_bytes,
        new_strip_bytes,
        out_file_bytes,
        elapsed_ms: t0.elapsed().as_secs_f64() * 1000.0,
    };
    Ok((report, out_digest))
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::black_level_fix::BLACK_LEVEL_DEFAULT;

    fn push_ifd_entry(
        buf: &mut Vec<u8>,
        tag: u16,
        field_type: u16,
        count: u32,
        value_or_offset: u32,
    ) {
        buf.extend_from_slice(&tag.to_le_bytes());
        buf.extend_from_slice(&field_type.to_le_bytes());
        buf.extend_from_slice(&count.to_le_bytes());
        buf.extend_from_slice(&value_or_offset.to_le_bytes());
    }

    fn build_synthetic_lossless_nef(
        width: usize,
        height: usize,
        bps: u32,
        compression: u32,
        huff_select: usize,
        initial_predictors: [[i32; 2]; 2],
        pixels: &[u16],
        append_trailing_bytes: usize,
    ) -> (Vec<u8>, usize) {
        let strip = nikon_lossless::encode(
            pixels,
            width,
            height,
            bps,
            huff_select,
            initial_predictors,
            0,
        )
        .unwrap();

        // Layout (little-endian):
        // [0..8]       TIFF header (first_ifd = 8)
        // [8..38]      IFD0: 2 entries (2 + 2*12 + 4 = 30 bytes)
        // [38..116]    SubIFD: 6 entries (2 + 6*12 + 4 = 78 bytes)
        // [116..134]   ExifIFD: 1 entry (2 + 1*12 + 4 = 18 bytes)
        // [134..176]   MakerNote: 10-byte header + 8-byte TIFF hdr + 18-byte Nikon IFD + 10-byte NefMeta = 46 bytes -> ends at 180
        let ifd0_offset: u32 = 8;
        let subifd_offset: u32 = 8 + 2 + 2 * 12 + 4; // 38
        let exif_ifd_offset: u32 = subifd_offset + 2 + 6 * 12 + 4; // 116
        let makernote_offset: u32 = exif_ifd_offset + 2 + 1 * 12 + 4; // 134
        let nikon_ifd_rel: u32 = 8;
        let nefmeta_rel: u32 = 8 + 2 + 12 + 4; // 26
        let nefmeta_size: u32 = 10;
        let makernote_size: u32 = 10 + nefmeta_rel + nefmeta_size; // 46
        let raw_strip_offset: u32 = makernote_offset + makernote_size; // 180

        let mut buf = Vec::with_capacity(raw_strip_offset as usize + strip.len() + append_trailing_bytes);

        // Main TIFF header
        buf.extend_from_slice(b"II");
        buf.extend_from_slice(&0x002Au16.to_le_bytes());
        buf.extend_from_slice(&ifd0_offset.to_le_bytes());
        assert_eq!(buf.len(), ifd0_offset as usize);

        // IFD0 (2 entries)
        buf.extend_from_slice(&2u16.to_le_bytes());
        push_ifd_entry(&mut buf, TAG_SUB_IFDS, TYPE_LONG, 1, subifd_offset);
        push_ifd_entry(&mut buf, TAG_EXIF_IFD, TYPE_LONG, 1, exif_ifd_offset);
        buf.extend_from_slice(&0u32.to_le_bytes());
        assert_eq!(buf.len(), subifd_offset as usize);

        // SubIFD (6 entries)
        buf.extend_from_slice(&6u16.to_le_bytes());
        push_ifd_entry(&mut buf, TAG_IMAGE_WIDTH, TYPE_LONG, 1, width as u32);
        push_ifd_entry(&mut buf, TAG_IMAGE_LENGTH, TYPE_LONG, 1, height as u32);
        push_ifd_entry(&mut buf, TAG_BITS_PER_SAMPLE, TYPE_SHORT, 1, bps);
        push_ifd_entry(&mut buf, TAG_COMPRESSION, TYPE_SHORT, 1, compression);
        push_ifd_entry(&mut buf, TAG_STRIP_OFFSETS, TYPE_LONG, 1, raw_strip_offset);
        let sbc_pos = buf.len() + 8;
        push_ifd_entry(
            &mut buf,
            TAG_STRIP_BYTE_COUNTS,
            TYPE_LONG,
            1,
            strip.len() as u32,
        );
        buf.extend_from_slice(&0u32.to_le_bytes());
        assert_eq!(buf.len(), exif_ifd_offset as usize);

        // ExifIFD (1 entry)
        buf.extend_from_slice(&1u16.to_le_bytes());
        push_ifd_entry(&mut buf, TAG_MAKERNOTE, 7, makernote_size, makernote_offset);
        buf.extend_from_slice(&0u32.to_le_bytes());
        assert_eq!(buf.len(), makernote_offset as usize);

        // Nikon MakerNote header (10 bytes)
        buf.extend_from_slice(b"Nikon\0\x02\x10\0\0");
        // Embedded TIFF header
        buf.extend_from_slice(b"II");
        buf.extend_from_slice(&0x002Au16.to_le_bytes());
        buf.extend_from_slice(&nikon_ifd_rel.to_le_bytes());
        // Nikon IFD (1 entry)
        buf.extend_from_slice(&1u16.to_le_bytes());
        push_ifd_entry(&mut buf, TAG_NEFMETA2, 7, nefmeta_size, nefmeta_rel);
        buf.extend_from_slice(&0u32.to_le_bytes());
        // NefMeta2 (10 bytes): [0x46, 0x00, p00, p10, p01, p11]
        buf.push(NEFMETA_VER_LOSSLESS);
        buf.push(0x00);
        buf.extend_from_slice(&(initial_predictors[0][0] as u16).to_le_bytes());
        buf.extend_from_slice(&(initial_predictors[1][0] as u16).to_le_bytes());
        buf.extend_from_slice(&(initial_predictors[0][1] as u16).to_le_bytes());
        buf.extend_from_slice(&(initial_predictors[1][1] as u16).to_le_bytes());
        assert_eq!(buf.len(), raw_strip_offset as usize);

        buf.extend_from_slice(&strip);
        buf.resize(buf.len() + append_trailing_bytes, 0);

        (buf, sbc_pos)
    }

    #[test]
    fn huffman_14bit_roundtrip_before_and_after_black_level_fix() {
        let width = 64usize;
        let height = 64usize;
        let bps = 14u32;
        let huff_select = 5usize; // 14-bit lossless
        let initial_predictors = [[1008, 1008], [1008, 1008]];

        // Synthetic Bayer frame where quadrant 0 has a -1 LSB notch at 1008
        // (1007s and 1006s with almost no 1008s), while quadrants 1..3 are clean.
        let true_vals = [1005u16, 1006, 1007, 1008, 1008, 1009, 1010];
        let mut pixels = vec![0u16; width * height];
        for row in 0..height {
            for col in 0..width {
                let q = ((row & 1) << 1) | (col & 1);
                let tv = true_vals[(row / 2 * (width / 2) + col / 2) % true_vals.len()];
                pixels[row * width + col] = if q == 0 && tv <= 1008 { tv - 1 } else { tv };
            }
        }

        // Round-trip before fix
        let encoded_before = nikon_lossless::encode(
            &pixels,
            width,
            height,
            bps,
            huff_select,
            initial_predictors,
            0,
        )
        .unwrap();
        let decoded_before = nikon_lossless::decode(
            &encoded_before,
            width,
            height,
            bps,
            huff_select,
            initial_predictors,
            0,
        )
        .unwrap();
        assert_eq!(decoded_before.pixels, pixels);

        // Apply +1 fix in place
        let mut fixed_pixels = pixels.clone();
        let fix_res = black_level_fix::fix_black_level_in_place(
            &mut fixed_pixels,
            width,
            height,
            BLACK_LEVEL_DEFAULT,
        );
        assert!(fix_res.applied);
        assert!(fix_res.pixels_fixed > 0);
        assert_ne!(fixed_pixels, pixels);

        // Round-trip after +1 mutation
        let encoded_after = nikon_lossless::encode(
            &fixed_pixels,
            width,
            height,
            bps,
            huff_select,
            initial_predictors,
            0,
        )
        .unwrap();
        let decoded_after = nikon_lossless::decode(
            &encoded_after,
            width,
            height,
            bps,
            huff_select,
            initial_predictors,
            0,
        )
        .unwrap();
        assert_eq!(decoded_after.pixels, fixed_pixels);
    }

    #[test]
    fn end_to_end_synthetic_lossless_nef_fix_and_redecode() {
        let width = 64usize;
        let height = 64usize;
        let bps = 14u32;
        let huff_select = 5usize;
        let initial_predictors = [[1008, 1008], [1008, 1008]];

        let true_vals = [1005u16, 1006, 1007, 1008, 1008, 1009, 1010];
        let mut orig_pixels = vec![0u16; width * height];
        let mut expected_fixed_pixels = vec![0u16; width * height];
        let mut expected_fixed_count = 0u64;

        for row in 0..height {
            for col in 0..width {
                let q = ((row & 1) << 1) | (col & 1);
                let tv = true_vals[(row / 2 * (width / 2) + col / 2) % true_vals.len()];
                expected_fixed_pixels[row * width + col] = tv;
                if q == 2 {
                    let stored = if tv <= 1008 { tv - 1 } else { tv };
                    orig_pixels[row * width + col] = stored;
                    if stored <= 1007 {
                        expected_fixed_count += 1;
                    }
                } else {
                    orig_pixels[row * width + col] = tv;
                }
            }
        }

        let (nef_bytes, sbc_pos) = build_synthetic_lossless_nef(
            width,
            height,
            bps,
            COMPRESSION_NIKON_LOSSLESS,
            huff_select,
            initial_predictors,
            &orig_pixels,
            0,
        );

        let (maybe_out, fix_res, orig_strip_len, new_strip_len) =
            build_fixed_nef_bytes(&nef_bytes, BLACK_LEVEL_DEFAULT, false).unwrap();

        let out_bytes = maybe_out.expect("expected fixed NEF output");
        assert!(fix_res.applied);
        assert_eq!(fix_res.thresholds, [0, 0, 1007, 0]);
        assert_eq!(fix_res.pixels_fixed, expected_fixed_count);
        assert_eq!(orig_strip_len + 180, nef_bytes.len());
        assert_eq!(new_strip_len + 180, out_bytes.len());

        // Verify StripByteCounts in output NEF was patched accurately
        let patched_sbc = u32::from_le_bytes([
            out_bytes[sbc_pos],
            out_bytes[sbc_pos + 1],
            out_bytes[sbc_pos + 2],
            out_bytes[sbc_pos + 3],
        ]) as usize;
        assert_eq!(patched_sbc, new_strip_len);

        // Re-parse and re-decode the output NEF and verify exact fixed pixels
        let parsed_out = parse_nef_lossless_info(&out_bytes).unwrap();
        assert_eq!(parsed_out.raw_strip_length, new_strip_len);
        assert_eq!(
            parsed_out.raw_strip_offset + parsed_out.raw_strip_length,
            out_bytes.len()
        );
        let NefRawFormat::NikonLossless {
            huff_select: out_huff,
            initial_predictors: out_preds,
            split_row: out_split,
        } = parsed_out.format
        else {
            panic!("expected NikonLossless output, got {:?}", parsed_out.format);
        };
        let redecoded = nikon_lossless::decode(
            &out_bytes[parsed_out.raw_strip_offset..],
            parsed_out.width,
            parsed_out.height,
            parsed_out.bps,
            out_huff,
            out_preds,
            out_split,
        )
        .unwrap();
        assert_eq!(redecoded.pixels, expected_fixed_pixels);
    }

    #[test]
    fn safety_checks_reject_non_eof_and_unsupported_formats() {
        let width = 16usize;
        let height = 16usize;
        let initial_predictors = [[1008, 1008], [1008, 1008]];
        let pixels = vec![1008u16; width * height];

        // Trailing bytes after raw strip => must fail EOF check
        let (non_eof_nef, _) = build_synthetic_lossless_nef(
            width,
            height,
            14,
            COMPRESSION_NIKON_LOSSLESS,
            5,
            initial_predictors,
            &pixels,
            16,
        );
        let err = build_fixed_nef_bytes(&non_eof_nef, BLACK_LEVEL_DEFAULT, true).unwrap_err();
        assert!(err.contains("EOF"), "unexpected error: {err}");

        // Uncompressed (compression = 1) => must fail compression check
        let (uncomp_nef, _) = build_synthetic_lossless_nef(
            width,
            height,
            14,
            1,
            5,
            initial_predictors,
            &pixels,
            0,
        );
        let err = build_fixed_nef_bytes(&uncomp_nef, BLACK_LEVEL_DEFAULT, true).unwrap_err();
        assert!(err.contains("compression"), "unexpected error: {err}");
    }

    #[test]
    fn truncated_compressed_strip_returns_eof_error() {
        let width = 16usize;
        let height = 16usize;
        let bps = 14u32;
        let huff_select = 5usize;
        let initial_predictors = [[1008, 1008], [1008, 1008]];
        let mut pixels = vec![1008u16; width * height];
        for (i, px) in pixels.iter_mut().enumerate() {
            *px = 1000 + (i as u16 % 37) * 7;
        }

        let encoded = nikon_lossless::encode(
            &pixels,
            width,
            height,
            bps,
            huff_select,
            initial_predictors,
            0,
        )
        .unwrap();
        assert!(encoded.len() > 2);

        // Truncating even a single byte from the end must fail cleanly with EOF error.
        let err_last = nikon_lossless::decode(
            &encoded[..encoded.len() - 1],
            width,
            height,
            bps,
            huff_select,
            initial_predictors,
            0,
        )
        .err()
        .expect("expected error on 1-byte truncated strip");
        assert!(
            err_last.contains("truncated at EOF"),
            "unexpected error: {err_last}"
        );

        // Empty strip must also fail cleanly instead of decoding zero-padded symbols.
        let err_empty = nikon_lossless::decode(
            &[],
            width,
            height,
            bps,
            huff_select,
            initial_predictors,
            0,
        )
        .err()
        .expect("expected error on empty strip");
        assert!(
            err_empty.contains("truncated at EOF"),
            "unexpected error: {err_empty}"
        );

        // Half-truncated strip must also fail cleanly.
        let err_half = nikon_lossless::decode(
            &encoded[..encoded.len() / 2],
            width,
            height,
            bps,
            huff_select,
            initial_predictors,
            0,
        )
        .err()
        .expect("expected error on half-truncated strip");
        assert!(
            err_half.contains("truncated at EOF"),
            "unexpected error: {err_half}"
        );
    }

    #[test]
    fn unsupported_bps_rejected_by_parse_and_build() {
        let width = 16usize;
        let height = 16usize;
        let initial_predictors = [[1008, 1008], [1008, 1008]];
        let pixels = vec![1008u16; width * height];

        let (bad_bps_nef, _) = build_synthetic_lossless_nef(
            width,
            height,
            10,
            COMPRESSION_NIKON_LOSSLESS,
            2,
            initial_predictors,
            &pixels,
            0,
        );
        let err = build_fixed_nef_bytes(&bad_bps_nef, BLACK_LEVEL_DEFAULT, true).unwrap_err();
        assert!(
            err.contains("unsupported BitsPerSample 10"),
            "unexpected error: {err}"
        );
    }

    fn unique_tmp_dir(tag: &str) -> PathBuf {
        let dir = std::env::temp_dir().join(format!(
            "rawpicker_nef_writer_{tag}_{}_{}",
            std::process::id(),
            std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .map(|d| d.as_nanos())
                .unwrap_or(0)
        ));
        fs::create_dir_all(&dir).unwrap();
        dir
    }

    #[test]
    fn sha256_file_matches_known_vectors() {
        let dir = unique_tmp_dir("sha_vectors");
        let empty = dir.join("empty.bin");
        fs::write(&empty, b"").unwrap();
        assert_eq!(
            hex_lower(&sha256_file(&empty).unwrap()),
            "e3b0c44298fc1c149afbf4c8996fb92427ae41e4649b934ca495991b7852b855"
        );
        let abc = dir.join("abc.bin");
        fs::write(&abc, b"abc").unwrap();
        assert_eq!(
            hex_lower(&sha256_file(&abc).unwrap()),
            "ba7816bf8f01cfea414140de5dae2223b00361a396177a9cb410ff61f20015ad"
        );
        // Larger than the internal read buffer to exercise streaming.
        let big: Vec<u8> = (0..300_000u32).map(|i| (i % 251) as u8).collect();
        let big_path = dir.join("big.bin");
        fs::write(&big_path, &big).unwrap();
        let expected: [u8; 32] = Sha256::digest(&big).into();
        assert_eq!(sha256_file(&big_path).unwrap(), expected);
        assert!(sha256_file(&dir.join("missing.bin")).is_err());
        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn verify_written_nef_sha256_detects_corruption() {
        let dir = unique_tmp_dir("sha_verify");
        let p = dir.join("f.bin");
        fs::write(&p, b"hello world").unwrap();
        let good: [u8; 32] = Sha256::digest(b"hello world").into();
        verify_written_nef_sha256(&p, &good).unwrap();
        fs::write(&p, b"hello worl").unwrap();
        let err = verify_written_nef_sha256(&p, &good).unwrap_err();
        assert!(err.contains("SHA-256 mismatch"), "unexpected error: {err}");
        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn export_fixed_nef_file_verified_checks_written_bytes() {
        let width = 32usize;
        let height = 32usize;
        let initial_predictors = [[1008, 1008], [1008, 1008]];
        // Values stay far above the black-level notch window, so no fix applies.
        let mut pixels = vec![0u16; width * height];
        for (i, px) in pixels.iter_mut().enumerate() {
            *px = 2000 + (i as u16 % 13);
        }
        let (nef_bytes, _) = build_synthetic_lossless_nef(
            width,
            height,
            14,
            COMPRESSION_NIKON_LOSSLESS,
            5,
            initial_predictors,
            &pixels,
            0,
        );
        let dir = unique_tmp_dir("verified_export");
        let src = dir.join("src.nef");
        fs::write(&src, &nef_bytes).unwrap();

        // Forced export, no verification => no digest.
        let out_a = dir.join("a.nef");
        let (rep_a, digest_a) =
            export_fixed_nef_file_verified(&src, &out_a, BLACK_LEVEL_DEFAULT, true, false).unwrap();
        assert!(rep_a.written);
        assert!(digest_a.is_none());

        // Forced export with verification => digest equals on-disk hash.
        let out_b = dir.join("b.nef");
        let (rep_b, digest_b) =
            export_fixed_nef_file_verified(&src, &out_b, BLACK_LEVEL_DEFAULT, true, true).unwrap();
        assert!(rep_b.written);
        let digest_b = digest_b.expect("digest expected when verifying");
        assert_eq!(digest_b, sha256_file(&out_b).unwrap());
        assert_eq!(fs::read(&out_b).unwrap(), fs::read(&out_a).unwrap());
        assert_eq!(rep_b.out_file_bytes as u64, fs::metadata(&out_b).unwrap().len());
        verify_written_nef_sha256(&out_b, &digest_b).unwrap();

        // Truncating the output must now fail verification.
        let mut truncated = fs::read(&out_b).unwrap();
        truncated.truncate(truncated.len() - 1);
        fs::write(&out_b, &truncated).unwrap();
        assert!(verify_written_nef_sha256(&out_b, &digest_b).is_err());

        // Clean file, not forced => nothing written, no digest.
        let out_c = dir.join("c.nef");
        let (rep_c, digest_c) =
            export_fixed_nef_file_verified(&src, &out_c, BLACK_LEVEL_DEFAULT, false, true).unwrap();
        assert!(!rep_c.written);
        assert!(digest_c.is_none());
        assert!(!out_c.exists());

        // Same-path refusal is preserved.
        assert!(
            export_fixed_nef_file_verified(&src, &src, BLACK_LEVEL_DEFAULT, true, true).is_err()
        );
        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn inspect_and_replace_nef_raw_pixels_roundtrip() {
        let width = 32usize;
        let height = 24usize;
        let bps = 14u32;
        let huff_select = 5usize;
        let initial_predictors = [[1008, 1008], [1008, 1008]];
        let orig_pixels = vec![1008u16; width * height];

        let (template_nef, sbc_pos) = build_synthetic_lossless_nef(
            width,
            height,
            bps,
            COMPRESSION_NIKON_LOSSLESS,
            huff_select,
            initial_predictors,
            &orig_pixels,
            0,
        );

        let spec = inspect_nef_raw_spec(&template_nef).unwrap();
        assert_eq!(
            spec,
            NefRawSpec {
                width,
                height,
                bps
            }
        );

        let wrong_len_err = replace_nef_raw_pixels(&template_nef, &[1008u16; 10]).unwrap_err();
        assert!(
            wrong_len_err.contains("pixel count mismatch"),
            "unexpected error: {wrong_len_err}"
        );

        let mut replacement = vec![0u16; width * height];
        for (i, px) in replacement.iter_mut().enumerate() {
            *px = 1008 + ((i * 53) % 8000) as u16;
        }
        let out_nef = replace_nef_raw_pixels(&template_nef, &replacement).unwrap();
        let parsed = parse_nef_lossless_info(&out_nef).unwrap();
        assert_eq!(
            parsed.raw_strip_offset + parsed.raw_strip_length,
            out_nef.len()
        );
        let patched_sbc = u32::from_le_bytes([
            out_nef[sbc_pos],
            out_nef[sbc_pos + 1],
            out_nef[sbc_pos + 2],
            out_nef[sbc_pos + 3],
        ]) as usize;
        assert_eq!(patched_sbc, parsed.raw_strip_length);

        let NefRawFormat::NikonLossless {
            huff_select: parsed_huff,
            initial_predictors: parsed_preds,
            split_row: parsed_split,
        } = parsed.format
        else {
            panic!("expected NikonLossless output, got {:?}", parsed.format);
        };
        let decoded = nikon_lossless::decode(
            &out_nef[parsed.raw_strip_offset..],
            parsed.width,
            parsed.height,
            parsed.bps,
            parsed_huff,
            parsed_preds,
            parsed_split,
        )
        .unwrap();
        assert_eq!(decoded.pixels, replacement);
    }

    struct SyntheticHeSpec<'a> {
        width: usize,
        height: usize,
        bps: u32,
        nef_compression: u16,
        include_mn_0x51: bool,
        include_mn_0x93: bool,
        strip: &'a [u8],
        append_trailing_bytes: usize,
    }

    fn build_synthetic_he_nef(
        spec: &SyntheticHeSpec<'_>,
    ) -> (Vec<u8>, usize, usize, Option<usize>, Option<usize>) {
        let SyntheticHeSpec {
            width,
            height,
            bps,
            nef_compression,
            include_mn_0x51,
            include_mn_0x93,
            strip,
            append_trailing_bytes,
        } = *spec;
        let ifd0_offset: u32 = 8;
        let subifd_offset: u32 = 8 + 2 + 2 * 12 + 4; // 38
        let exif_ifd_offset: u32 = subifd_offset + 2 + 6 * 12 + 4; // 116
        let makernote_offset: u32 = exif_ifd_offset + 2 + 12 + 4; // 134

        let mn_entry_count: u16 = u16::from(include_mn_0x51) + u16::from(include_mn_0x93);
        let nikon_ifd_rel: u32 = 8;
        let tag51_rel: u32 = 8 + 2 + u32::from(mn_entry_count) * 12 + 4;
        let tag51_size: u32 = if include_mn_0x51 { 24 } else { 0 };
        let makernote_size: u32 = 10 + tag51_rel + tag51_size;
        let raw_strip_offset: u32 = makernote_offset + makernote_size;

        let mut buf =
            Vec::with_capacity(raw_strip_offset as usize + strip.len() + append_trailing_bytes);

        // Main TIFF header (LE)
        buf.extend_from_slice(b"II");
        buf.extend_from_slice(&0x002Au16.to_le_bytes());
        buf.extend_from_slice(&ifd0_offset.to_le_bytes());
        assert_eq!(buf.len(), ifd0_offset as usize);

        // IFD0 (2 entries)
        buf.extend_from_slice(&2u16.to_le_bytes());
        push_ifd_entry(&mut buf, TAG_SUB_IFDS, TYPE_LONG, 1, subifd_offset);
        push_ifd_entry(&mut buf, TAG_EXIF_IFD, TYPE_LONG, 1, exif_ifd_offset);
        buf.extend_from_slice(&0u32.to_le_bytes());
        assert_eq!(buf.len(), subifd_offset as usize);

        // SubIFD (6 entries)
        buf.extend_from_slice(&6u16.to_le_bytes());
        push_ifd_entry(&mut buf, TAG_IMAGE_WIDTH, TYPE_LONG, 1, width as u32);
        push_ifd_entry(&mut buf, TAG_IMAGE_LENGTH, TYPE_LONG, 1, height as u32);
        push_ifd_entry(&mut buf, TAG_BITS_PER_SAMPLE, TYPE_SHORT, 1, bps);
        let comp_pos = buf.len() + 8;
        push_ifd_entry(
            &mut buf,
            TAG_COMPRESSION,
            TYPE_SHORT,
            1,
            COMPRESSION_NIKON_LOSSLESS,
        );
        push_ifd_entry(&mut buf, TAG_STRIP_OFFSETS, TYPE_LONG, 1, raw_strip_offset);
        let sbc_pos = buf.len() + 8;
        push_ifd_entry(
            &mut buf,
            TAG_STRIP_BYTE_COUNTS,
            TYPE_LONG,
            1,
            strip.len() as u32,
        );
        buf.extend_from_slice(&0u32.to_le_bytes());
        assert_eq!(buf.len(), exif_ifd_offset as usize);

        // ExifIFD (1 entry)
        buf.extend_from_slice(&1u16.to_le_bytes());
        push_ifd_entry(&mut buf, TAG_MAKERNOTE, 7, makernote_size, makernote_offset);
        buf.extend_from_slice(&0u32.to_le_bytes());
        assert_eq!(buf.len(), makernote_offset as usize);

        // Nikon MakerNote header (10 bytes) + embedded TIFF header (8 bytes)
        buf.extend_from_slice(b"Nikon\0\x02\x11\0\0");
        buf.extend_from_slice(b"II");
        buf.extend_from_slice(&0x002Au16.to_le_bytes());
        buf.extend_from_slice(&nikon_ifd_rel.to_le_bytes());

        // Nikon IFD
        buf.extend_from_slice(&mn_entry_count.to_le_bytes());
        let mut mn_0x51_pos = None;
        let mut mn_0x93_pos = None;
        if include_mn_0x51 {
            push_ifd_entry(&mut buf, TAG_MAKERNOTE_0X51, 7, tag51_size, tag51_rel);
        }
        if include_mn_0x93 {
            mn_0x93_pos = Some(buf.len() + 8);
            push_ifd_entry(
                &mut buf,
                TAG_NEF_COMPRESSION,
                TYPE_SHORT,
                1,
                u32::from(nef_compression),
            );
        }
        buf.extend_from_slice(&0u32.to_le_bytes());
        if include_mn_0x51 {
            let mut tag51 = [0u8; 24];
            tag51[..8].copy_from_slice(b"01020501");
            tag51[10..12].copy_from_slice(&nef_compression.to_le_bytes());
            mn_0x51_pos = Some(buf.len() + 10);
            buf.extend_from_slice(&tag51);
        }
        assert_eq!(buf.len(), raw_strip_offset as usize);

        buf.extend_from_slice(strip);
        buf.resize(buf.len() + append_trailing_bytes, 0);

        (buf, comp_pos, sbc_pos, mn_0x51_pos, mn_0x93_pos)
    }

    #[test]
    fn nikon_he_template_exports_as_uncompressed_14bit_nef_and_roundtrips() {
        let width = 32usize;
        let height = 24usize;
        let mut fake_he_strip = vec![0u8; 64];
        fake_he_strip[..4].copy_from_slice(&JPEG_XS_SOC_CAP);

        let (he_nef, comp_pos, sbc_pos, mn51_pos, mn93_pos) =
            build_synthetic_he_nef(&SyntheticHeSpec {
                width,
                height,
                bps: 14,
                nef_compression: NEF_COMPRESSION_HE_STAR,
                include_mn_0x51: true,
                include_mn_0x93: true,
                strip: &fake_he_strip,
                append_trailing_bytes: 0,
            });
        let mn51_pos = mn51_pos.unwrap();
        let mn93_pos = mn93_pos.unwrap();

        let spec = inspect_nef_raw_spec(&he_nef).unwrap();
        assert_eq!(
            spec,
            NefRawSpec {
                width,
                height,
                bps: 14
            }
        );

        let mut pixels = vec![0u16; width * height];
        for (i, px) in pixels.iter_mut().enumerate() {
            *px = (1000 + (i * 73) % 15000) as u16;
        }
        let out_nef = replace_nef_raw_pixels(&he_nef, &pixels).unwrap();

        // SubIFD Compression must be patched to 1 (uncompressed).
        let patched_comp = u16::from_le_bytes([out_nef[comp_pos], out_nef[comp_pos + 1]]);
        assert_eq!(patched_comp, COMPRESSION_UNCOMPRESSED as u16);

        // SubIFD StripByteCounts must be patched to width * height * 2.
        let expected_strip_bytes = width * height * 2;
        let patched_sbc = u32::from_le_bytes([
            out_nef[sbc_pos],
            out_nef[sbc_pos + 1],
            out_nef[sbc_pos + 2],
            out_nef[sbc_pos + 3],
        ]) as usize;
        assert_eq!(patched_sbc, expected_strip_bytes);

        // MakerNote 0x0051[10..12] and 0x0093 must both be patched to 2 (Uncompressed).
        let patched_51 = u16::from_le_bytes([out_nef[mn51_pos], out_nef[mn51_pos + 1]]);
        assert_eq!(patched_51, NEF_COMPRESSION_UNCOMPRESSED);
        let patched_93 = u16::from_le_bytes([out_nef[mn93_pos], out_nef[mn93_pos + 1]]);
        assert_eq!(patched_93, NEF_COMPRESSION_UNCOMPRESSED);

        // Re-parsing the exported file must recognize it as Uncompressed14 at EOF
        // and decode back to identical pixels.
        let parsed = parse_nef_lossless_info(&out_nef).unwrap();
        assert_eq!(parsed.format, NefRawFormat::Uncompressed14);
        assert_eq!(
            parsed.raw_strip_offset + parsed.raw_strip_length,
            out_nef.len()
        );
        let decoded = decode_uncompressed_14(
            &out_nef[parsed.raw_strip_offset..],
            parsed.width,
            parsed.height,
            parsed.little_endian,
        )
        .unwrap();
        assert_eq!(decoded, pixels);

        // Running build_fixed_nef_bytes on an Uncompressed14 NEF with a BL notch must fix it.
        let true_vals = [1005u16, 1006, 1007, 1008, 1008, 1009, 1010];
        let mut notched = vec![0u16; width * height];
        let mut expected_fixed = vec![0u16; width * height];
        for row in 0..height {
            for col in 0..width {
                let q = ((row & 1) << 1) | (col & 1);
                let tv = true_vals[(row / 2 * (width / 2) + col / 2) % true_vals.len()];
                expected_fixed[row * width + col] = tv;
                notched[row * width + col] = if q == 0 && tv <= 1008 { tv - 1 } else { tv };
            }
        }
        let notched_uncomp = replace_nef_raw_pixels(&out_nef, &notched).unwrap();
        let (maybe_fixed, fix_res, orig_len, new_len) =
            build_fixed_nef_bytes(&notched_uncomp, BLACK_LEVEL_DEFAULT, false).unwrap();
        assert!(fix_res.applied);
        assert_eq!(orig_len, expected_strip_bytes);
        assert_eq!(new_len, expected_strip_bytes);
        let fixed_bytes = maybe_fixed.expect("expected fixed uncompressed NEF");
        let parsed_fixed = parse_nef_lossless_info(&fixed_bytes).unwrap();
        let redecoded = decode_uncompressed_14(
            &fixed_bytes[parsed_fixed.raw_strip_offset..],
            parsed_fixed.width,
            parsed_fixed.height,
            parsed_fixed.little_endian,
        )
        .unwrap();
        assert_eq!(redecoded, expected_fixed);
    }

    #[test]
    fn nikon_he_error_paths_are_rejected() {
        let mut fake_he_strip = vec![0u8; 64];
        fake_he_strip[..4].copy_from_slice(&JPEG_XS_SOC_CAP);

        // Missing MakerNote 0x0051/0x0093 => rejected.
        let (no_mn_he, _, _, _, _) = build_synthetic_he_nef(&SyntheticHeSpec {
            width: 16,
            height: 16,
            bps: 14,
            nef_compression: NEF_COMPRESSION_HE,
            include_mn_0x51: false,
            include_mn_0x93: false,
            strip: &fake_he_strip,
            append_trailing_bytes: 0,
        });
        let err = inspect_nef_raw_spec(&no_mn_he).unwrap_err();
        assert!(err.contains("0x0051/0x0093"), "unexpected error: {err}");

        // Non-EOF HE file => rejected.
        let (non_eof_he, _, _, _, _) = build_synthetic_he_nef(&SyntheticHeSpec {
            width: 16,
            height: 16,
            bps: 14,
            nef_compression: NEF_COMPRESSION_HE_STAR,
            include_mn_0x51: true,
            include_mn_0x93: false,
            strip: &fake_he_strip,
            append_trailing_bytes: 8,
        });
        let err = inspect_nef_raw_spec(&non_eof_he).unwrap_err();
        assert!(err.contains("EOF"), "unexpected error: {err}");

        // Out-of-range 14-bit pixel (> 16383) => rejected.
        let (valid_he, _, _, _, _) = build_synthetic_he_nef(&SyntheticHeSpec {
            width: 16,
            height: 16,
            bps: 14,
            nef_compression: NEF_COMPRESSION_HE_STAR,
            include_mn_0x51: true,
            include_mn_0x93: false,
            strip: &fake_he_strip,
            append_trailing_bytes: 0,
        });
        let bad_pixels = vec![0x4000u16; 16 * 16];
        let err = replace_nef_raw_pixels(&valid_he, &bad_pixels).unwrap_err();
        assert!(err.contains("14-bit range"), "unexpected error: {err}");
    }

    #[test]
    #[ignore = "requires local Nikon Z8 HE* sample _DSC3494.NEF"]
    fn real_z8_he_star_nef_exports_uncompressed_and_decodes_via_rawler() {
        let path = Path::new(
            "/mnt/e/Lightroom Cloud Originals/Lightroom CC/409aca3478ff4ec7b9e4c113a8da8800/originals/2025/2025-04-03/_DSC3494.NEF",
        );
        let orig_bytes = fs::read(path).expect("read _DSC3494.NEF");

        let (maybe_out, fix_res, orig_strip_bytes, new_strip_bytes) =
            build_fixed_nef_bytes(&orig_bytes, BLACK_LEVEL_DEFAULT, false)
                .expect("build_fixed_nef_bytes on Z8 HE* NEF");
        assert!(fix_res.applied, "expected BL fix to apply on _DSC3494.NEF");
        assert_eq!(fix_res.pixels_fixed, 6351);
        assert_eq!(fix_res.thresholds, [1007, 1007, 0, 0]);
        assert_eq!(orig_strip_bytes, 28_565_504);
        assert_eq!(new_strip_bytes, 8280 * 5520 * 2);

        let out_bytes = maybe_out.expect("expected uncompressed NEF output bytes");

        // Verify rawler decodes the exported uncompressed NEF cleanly and bit-exact!
        let raw_source = rawler::rawsource::RawSource::new_from_slice(&out_bytes);
        let loader = rawler::RawLoader::new();
        let raw_image = loader
            .decode(&raw_source, &rawler::decoders::RawDecodeParams::default(), false)
            .expect("rawler must decode exported uncompressed Z8 NEF");
        assert_eq!(raw_image.width, 8280);
        assert_eq!(raw_image.height, 5520);

        let rawler::RawImageData::Integer(rawler_pixels) = raw_image.data else {
            panic!("expected RawImageData::Integer from rawler");
        };

        // Re-decode the exported strip directly and compare every single pixel with rawler.
        let parsed = parse_nef_lossless_info(&out_bytes).unwrap();
        assert_eq!(parsed.format, NefRawFormat::Uncompressed14);
        let direct_pixels = decode_uncompressed_14(
            &out_bytes[parsed.raw_strip_offset..],
            parsed.width,
            parsed.height,
            parsed.little_endian,
        )
        .unwrap();
        assert_eq!(rawler_pixels, direct_pixels);

        // Re-running BL fix detection on the exported uncompressed NEF must report clean (0 fixed).
        let mut check_pixels = rawler_pixels;
        let recheck = black_level_fix::fix_black_level_in_place(
            &mut check_pixels,
            8280,
            5520,
            BLACK_LEVEL_DEFAULT,
        );
        assert!(!recheck.applied);
        assert_eq!(recheck.pixels_fixed, 0);
    }
}
