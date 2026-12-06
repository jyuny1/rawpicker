//! High-speed pure-Rust Lossless JPEG (ITU-T T.81 SOF3) decoding core shared by
//! Canon CR2 and Sony Lossless Tiled ARW fast paths.
//!
//! Architecture:
//! - Zero-allocation LJPEG header parser (`SOI` -> `DHT`/`SOF3`/`SOS`, skipping APPn/COM,
//!   rejecting non-zero `DRI` or unsupported markers for seamless `rawler` fallback).
//! - 64-bit SWAR `0xFF` byte-stuffing bit reader (`FastJpegBitReader`) refilling 4–8 bytes
//!   at a time on the fast path and matching `rawler::pumps::BitPumpJPEG` on `0xFF 0x00`,
//!   `0xFF 0xFF` fill bytes, markers, and EOF zero-padding.
//! - L1D-compact 12-bit fused Huffman + extra-bits LUT (`[u16; 4096]` = `8 KiB` per table,
//!   so 2 tables fit in 16 KiB and 4 tables fit in 32 KiB L1D) built directly from canonical
//!   DHT `(bits, huffval)` in microseconds with zero heap allocation.
//! - Specialized `predictor == 1` inner loops (2-component, 4-component, and generic 1..=4)
//!   keeping `prev_row_start` and `cur` in registers without reading back from the output
//!   buffer, plus fused CR2 vertical-slice direct write and Sony ARW 4-comp RGGB tile direct
//!   unpack.

use crate::decode::DecodeCancel;

/// Number of top bits indexed by the fused Huffman + extra-bits lookup table.
/// `2^12 = 4096` entries × 2 bytes = `8 KiB` per table (4 tables = `32 KiB` L1D-resident).
pub const FAST_BITS: u32 = 12;
pub const FAST_LUT_SIZE: usize = 1 << FAST_BITS;

/// Error returned by [`FastLjpegDecoder`] parsing or decoding.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum FastLjpegError {
    /// Caller's generation changed mid-decode; caller must abort without falling back.
    Cancelled,
    /// Valid but unsupported LJPEG feature (e.g., subsampling, DRI != 0); caller should fallback.
    Unsupported(String),
    /// Malformed header or bitstream; caller should fallback.
    Malformed(String),
}

impl std::fmt::Display for FastLjpegError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::Cancelled => write!(f, "LJPEG decode cancelled"),
            Self::Unsupported(msg) => write!(f, "LJPEG unsupported: {msg}"),
            Self::Malformed(msg) => write!(f, "LJPEG malformed: {msg}"),
        }
    }
}

/// Per-component descriptor parsed from `SOF3` and `SOS`.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct LjpegComponent {
    pub id: u8,
    pub super_h: u8,
    pub super_v: u8,
    pub dc_tbl_num: usize,
}

/// Parsed Lossless JPEG frame and scan header.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct LjpegHeader {
    pub precision: u8,
    pub width: usize,
    pub height: usize,
    pub components: usize,
    pub comp_info: [LjpegComponent; 4],
    pub predictor: u8,
    pub point_transform: u8,
    pub data_offset: usize,
}

impl LjpegHeader {
    /// Total number of scalar samples in this LJPEG frame (`width * components * height`).
    #[inline]
    pub fn total_samples(&self) -> Option<usize> {
        self.width
            .checked_mul(self.components)?
            .checked_mul(self.height)
    }

    /// Initial prediction value for the top-left pixel (`1 << (precision - point_transform - 1)`).
    #[inline]
    pub fn base_prediction(&self) -> i32 {
        1i32 << ((self.precision - self.point_transform - 1) as u32)
    }
}

/// Branchless ITU-T T.81 sign-extension of `extra` (`len` bits, `len in 1..=15`).
///
/// Matches `rawler::decompressors::ljpeg::huffman::HuffTable::huff_diff` with `shift == 0`:
/// if MSB (`bit len - 1`) is 0, subtract `(1 << len) - 1`; otherwise keep `extra`.
#[inline(always)]
pub fn extend_diff(extra: u32, len: u32) -> i32 {
    debug_assert!((1..=15).contains(&len));
    let neg_mask = !(((extra as i32) << (32 - len)) >> 31);
    (extra as i32) + (neg_mask & (1 - (1i32 << len)))
}

/// 64-bit MSB-aligned SWAR bit reader with JPEG `0xFF 0x00` byte-unstuffing.
///
/// Invariant:
/// - Top `bits` bits of `buf` hold valid unread bitstream data (`bits <= 64`).
/// - Bottom `64 - bits` bits of `buf` are always `0`.
pub struct FastJpegBitReader<'a> {
    data: &'a [u8],
    pos: usize,
    buf: u64,
    bits: u32,
    finished: bool,
}

impl<'a> FastJpegBitReader<'a> {
    #[inline(always)]
    pub fn new(data: &'a [u8]) -> Self {
        Self {
            data,
            pos: 0,
            buf: 0,
            bits: 0,
            finished: false,
        }
    }

    /// Refills `buf` up to 56–64 valid bits using 8-byte SWAR `0xFF` detection on the fast path.
    #[inline(always)]
    pub fn refill(&mut self) {
        if self.bits > 56 {
            return;
        }
        if !self.finished && self.pos + 8 <= self.data.len() {
            let b = &self.data[self.pos..self.pos + 8];
            let word = u64::from_be_bytes([b[0], b[1], b[2], b[3], b[4], b[5], b[6], b[7]]);
            // SWAR zero-byte test on `!word`: any 0xFF byte becomes 0x00, setting its 0x80 bit.
            let v = !word;
            let has_ff = v.wrapping_sub(0x0101_0101_0101_0101) & !v & 0x8080_8080_8080_8080;
            if has_ff == 0 {
                // `self.bits <= 56` => `added` in `{8, 16, 24, 32, 40, 48, 56, 64}`.
                let added = (64 - self.bits) & !7;
                let mask = !0u64 << (64 - added);
                self.buf |= (word & mask) >> self.bits;
                self.pos += (added >> 3) as usize;
                self.bits += added;
                return;
            }
        }
        self.refill_slow();
    }

    /// Byte-by-byte slow refill handling `0xFF 0x00` stuffing, `0xFF 0xFF` fill bytes before
    /// markers, `0xFF <marker>` termination, and EOF zero-padding (matching `rawler::BitPumpJPEG`).
    #[cold]
    #[inline(never)]
    fn refill_slow(&mut self) {
        while self.bits <= 56 {
            if self.finished {
                // Bottom `64 - self.bits` bits of `self.buf` are already zero by invariant.
                self.bits = 64;
                return;
            }
            if self.pos >= self.data.len() {
                self.finished = true;
                self.bits = 64;
                return;
            }
            let byte = self.data[self.pos];
            if byte != 0xFF {
                self.buf |= (byte as u64) << (56 - self.bits);
                self.pos += 1;
                self.bits += 8;
            } else {
                // Check next byte without panicking at EOF.
                let next_pos = self.pos + 1;
                if next_pos < self.data.len() && self.data[next_pos] == 0x00 {
                    // Byte-stuffed literal 0xFF (consume 2 bytes, emit 1 byte = 0xFF).
                    self.buf |= 0xFFu64 << (56 - self.bits);
                    self.pos += 2;
                    self.bits += 8;
                } else {
                    // Either `0xFF <marker>`, `0xFF 0xFF ... <marker>`, or EOF after `0xFF`.
                    // Matches `rawler::pumps::BitPumpJPEG`: stop reading and zero-pad.
                    self.finished = true;
                    self.bits = 64;
                    return;
                }
            }
        }
    }

    #[inline(always)]
    pub fn ensure_bits(&mut self, n: u32) {
        if self.bits < n {
            self.refill();
        }
    }

    #[inline(always)]
    pub fn peek_bits(&mut self, n: u32) -> u32 {
        debug_assert!((1..=32).contains(&n));
        if self.bits < n {
            self.refill();
        }
        (self.buf >> (64 - n)) as u32
    }

    #[inline(always)]
    pub fn consume(&mut self, n: u32) {
        debug_assert!(n <= self.bits && n < 64);
        self.buf <<= n;
        self.bits -= n;
    }

    #[inline(always)]
    pub fn get_bits(&mut self, n: u32) -> u32 {
        if n == 0 {
            return 0;
        }
        let v = self.peek_bits(n);
        self.consume(n);
        v
    }
}

/// Decodes the SSSS magnitude extension bits after the Huffman code itself has been consumed.
/// Matches `rawler::decompressors::ljpeg::huffman::HuffTable::huff_diff` (`dng_bug == false`):
/// - `diff_len == 0`  -> `0`
/// - `diff_len == 16` -> `-32768` (no extra bits consumed)
/// - `1..=15`         -> read `diff_len` bits and sign-extend.
#[inline(always)]
fn decode_extra_bits(reader: &mut FastJpegBitReader<'_>, diff_len: u32) -> i32 {
    if diff_len == 0 {
        return 0;
    }
    if diff_len == 16 {
        return -32768;
    }
    if reader.bits < 16 {
        reader.refill();
    }
    let extra = (reader.buf >> (64 - diff_len)) as u32;
    reader.buf <<= diff_len;
    reader.bits -= diff_len;
    extend_diff(extra, diff_len)
}

/// Compact L1D-resident 12-bit fused Huffman + extra-bits table (`8 KiB` LUT + canonical fallback).
///
/// `lut[peek12]` `u16` entry layout:
/// - **Bit 15 = `1` (Fast Fused Hit)**: `code_len + diff_len <= 12` and `diff_len <= 10`:
///   - bits `11..15` (4 bits): `total_bits = code_len + diff_len` (`1..=12`)
///   - bits `0..11` (11 bits): `(diff + 1024) as u16` (`1..=2047`, `diff ∈ [-1023, +1023]`)
/// - **Bit 15 = `0`, Bit 14 = `1` (Medium Hit)**: `code_len <= 12` (e.g. `code_len + diff_len > 12`,
///   `diff_len == 11`, or `diff_len == 16`):
///   - bits `5..9` (4 bits): `code_len` (`1..=12`)
///   - bits `0..5` (5 bits): `diff_len` (`0..=16`)
/// - **`0u16` (Canonical Slow Path)**: `code_len ∈ 13..=16` (or unused prefix).
pub struct FastHuffTable {
    lut: [u16; FAST_LUT_SIZE],
    maxcode: [i32; 17],
    valoffset: [i32; 17],
    huffval: [u8; 256],
    num_symbols: usize,
    initialized: bool,
}

impl FastHuffTable {
    /// Creates an empty, uninitialized table (zero heap allocation).
    pub fn empty() -> Self {
        Self {
            lut: [0u16; FAST_LUT_SIZE],
            maxcode: [-1i32; 17],
            valoffset: [0i32; 17],
            huffval: [0u8; 256],
            num_symbols: 0,
            initialized: false,
        }
    }

    /// Re-initializes this table in place directly from canonical DHT `(bits[1..=16], huffval)`.
    pub fn init_from_dht(
        &mut self,
        bits: &[u8; 17],
        huffval: &[u8; 256],
        num_symbols: usize,
    ) -> Result<(), FastLjpegError> {
        if num_symbols > 256 {
            return Err(FastLjpegError::Malformed(format!(
                "DHT symbol count {num_symbols} exceeds 256"
            )));
        }
        self.lut.fill(0);
        self.maxcode.fill(-1);
        self.valoffset.fill(0);
        self.huffval[..num_symbols].copy_from_slice(&huffval[..num_symbols]);
        self.num_symbols = num_symbols;
        self.initialized = false;

        let mut code: u32 = 0;
        let mut sym_idx: usize = 0;

        for bit_len in 1u32..=16 {
            let count = bits[bit_len as usize] as usize;
            if count > 0 {
                self.valoffset[bit_len as usize] = (sym_idx as i32) - (code as i32);
                self.maxcode[bit_len as usize] = (code as i32) + (count as i32) - 1;
            } else {
                self.maxcode[bit_len as usize] = -1;
            }

            for _ in 0..count {
                if sym_idx >= num_symbols {
                    return Err(FastLjpegError::Malformed(
                        "DHT symbol count mismatch".to_string(),
                    ));
                }
                if code >= (1u32 << bit_len) {
                    return Err(FastLjpegError::Malformed(
                        "invalid canonical Huffman code overflow".to_string(),
                    ));
                }

                let diff_len = self.huffval[sym_idx] as u32;
                if diff_len > 16 {
                    return Err(FastLjpegError::Unsupported(format!(
                        "unsupported LJPEG SSSS category {diff_len}"
                    )));
                }

                if bit_len <= FAST_BITS {
                    if diff_len <= 10 && bit_len + diff_len <= FAST_BITS {
                        let total_bits = bit_len + diff_len;
                        let shift = FAST_BITS - total_bits;
                        let fill = 1usize << shift;
                        if diff_len == 0 {
                            let entry = 0x8000u16 | ((total_bits as u16) << 11) | 1024u16;
                            let prefix = (code as usize) << shift;
                            self.lut[prefix..prefix + fill].fill(entry);
                        } else {
                            let num_extra = 1u32 << diff_len;
                            for extra in 0..num_extra {
                                let diff = extend_diff(extra, diff_len);
                                debug_assert!((-1023..=1023).contains(&diff));
                                let entry = 0x8000u16
                                    | ((total_bits as u16) << 11)
                                    | ((diff + 1024) as u16);
                                let combined =
                                    ((code as usize) << diff_len) | (extra as usize);
                                let prefix = combined << shift;
                                self.lut[prefix..prefix + fill].fill(entry);
                            }
                        }
                    } else {
                        let shift = FAST_BITS - bit_len;
                        let fill = 1usize << shift;
                        let entry =
                            0x4000u16 | ((bit_len as u16) << 5) | (diff_len as u16);
                        let prefix = (code as usize) << shift;
                        self.lut[prefix..prefix + fill].fill(entry);
                    }
                }

                code += 1;
                sym_idx += 1;
            }
            code <<= 1;
        }

        if sym_idx != num_symbols {
            return Err(FastLjpegError::Malformed(
                "DHT symbol count does not match bits sum".to_string(),
            ));
        }

        self.initialized = true;
        Ok(())
    }

    /// Constructs a new `FastHuffTable` from canonical DHT arrays.
    pub fn from_dht(
        bits: &[u8; 17],
        huffval: &[u8; 256],
        num_symbols: usize,
    ) -> Result<Self, FastLjpegError> {
        let mut tbl = Self::empty();
        tbl.init_from_dht(bits, huffval, num_symbols)?;
        Ok(tbl)
    }

    #[inline(always)]
    pub fn decode_diff(&self, reader: &mut FastJpegBitReader<'_>) -> Result<i32, FastLjpegError> {
        if reader.bits < 16 {
            reader.refill();
        }
        let entry = self.lut[(reader.buf >> (64 - FAST_BITS)) as usize];
        if (entry as i16) < 0 {
            let total = ((entry >> 11) & 0x0F) as u32;
            reader.buf <<= total;
            reader.bits -= total;
            return Ok(((entry & 0x07FF) as i32) - 1024);
        }
        if entry != 0 {
            let code_len = ((entry >> 5) & 0x0F) as u32;
            let diff_len = (entry & 0x1F) as u32;
            reader.buf <<= code_len;
            reader.bits -= code_len;
            return Ok(decode_extra_bits(reader, diff_len));
        }
        self.decode_diff_canonical_slow(reader)
    }

    #[cold]
    #[inline(never)]
    fn decode_diff_canonical_slow(
        &self,
        reader: &mut FastJpegBitReader<'_>,
    ) -> Result<i32, FastLjpegError> {
        if reader.bits < 32 {
            reader.refill();
        }
        let peek16 = (reader.buf >> 48) as i32;
        let mut len = FAST_BITS + 1;
        while len <= 16 {
            let code = peek16 >> (16 - len);
            if code <= self.maxcode[len as usize] {
                let idx = code + self.valoffset[len as usize];
                if idx >= 0 && (idx as usize) < self.num_symbols {
                    let diff_len = self.huffval[idx as usize] as u32;
                    reader.buf <<= len;
                    reader.bits -= len;
                    return Ok(decode_extra_bits(reader, diff_len));
                }
                break;
            }
            len += 1;
        }
        Err(FastLjpegError::Malformed(
            "invalid LJPEG canonical Huffman code".to_string(),
        ))
    }
}

/// Reusable Lossless JPEG decoder holding parsed header, entropy slice, and 4 L1D-compact tables.
pub struct FastLjpegDecoder<'a> {
    pub header: LjpegHeader,
    bitstream: &'a [u8],
    tables: [FastHuffTable; 4],
}

impl<'a> FastLjpegDecoder<'a> {
    /// Creates an empty decoder shell suitable for reuse via [`Self::parse_into`] (e.g. per
    /// Rayon worker thread on Sony ARW tiles).
    pub fn empty() -> Self {
        Self {
            header: LjpegHeader::default(),
            bitstream: &[],
            tables: [
                FastHuffTable::empty(),
                FastHuffTable::empty(),
                FastHuffTable::empty(),
                FastHuffTable::empty(),
            ],
        }
    }

    /// Parses an LJPEG stream header and initializes Huffman LUTs with zero heap allocation.
    pub fn parse(src: &'a [u8]) -> Result<Self, FastLjpegError> {
        let mut dec = Self::empty();
        dec.parse_into(src)?;
        Ok(dec)
    }

    /// Parses an LJPEG stream into `self`, reusing the internal table storage in place.
    pub fn parse_into(&mut self, src: &'a [u8]) -> Result<(), FastLjpegError> {
        if src.len() < 4 || src[0] != 0xFF || src[1] != 0xD8 {
            return Err(FastLjpegError::Malformed(
                "stream does not start with JPEG SOI (0xFFD8)".to_string(),
            ));
        }

        let mut pos = 2usize;
        let mut header = LjpegHeader::default();
        let mut have_sof = false;
        let mut dht_init = [false; 4];

        loop {
            // Find next marker: expect 0xFF fill bytes followed by marker code != 0x00, != 0xFF.
            if pos >= src.len() {
                return Err(FastLjpegError::Malformed(
                    "unexpected EOF while scanning JPEG markers".to_string(),
                ));
            }
            if src[pos] != 0xFF {
                return Err(FastLjpegError::Malformed(format!(
                    "expected 0xFF marker prefix at offset {pos}, got 0x{:02X}",
                    src[pos]
                )));
            }
            while pos < src.len() && src[pos] == 0xFF {
                pos += 1;
            }
            if pos >= src.len() {
                return Err(FastLjpegError::Malformed(
                    "unexpected EOF after 0xFF marker fill".to_string(),
                ));
            }
            let marker = src[pos];
            pos += 1;

            if marker == 0x00 {
                return Err(FastLjpegError::Malformed(
                    "unexpected stuffed 0xFF00 byte in JPEG header".to_string(),
                ));
            }

            match marker {
                // SOF3: Lossless Huffman
                0xC3 => {
                    if have_sof {
                        return Err(FastLjpegError::Unsupported(
                            "duplicate SOF3 marker".to_string(),
                        ));
                    }
                    let seg = read_segment(src, &mut pos)?;
                    if seg.len() < 6 {
                        return Err(FastLjpegError::Malformed(
                            "SOF3 segment too short".to_string(),
                        ));
                    }
                    let precision = seg[0];
                    let height = u16::from_be_bytes([seg[1], seg[2]]) as usize;
                    let width = u16::from_be_bytes([seg[3], seg[4]]) as usize;
                    let cps = seg[5] as usize;

                    if !(2..=16).contains(&precision) {
                        return Err(FastLjpegError::Unsupported(format!(
                            "unsupported LJPEG precision {precision}"
                        )));
                    }
                    if width == 0 || height == 0 {
                        return Err(FastLjpegError::Malformed(format!(
                            "invalid LJPEG dimensions {width}x{height}"
                        )));
                    }
                    if !(1..=4).contains(&cps) {
                        return Err(FastLjpegError::Unsupported(format!(
                            "unsupported LJPEG component count {cps}"
                        )));
                    }
                    if seg.len() != 6 + cps * 3 {
                        return Err(FastLjpegError::Malformed(
                            "SOF3 segment length mismatch".to_string(),
                        ));
                    }

                    let mut comp_info = [LjpegComponent::default(); 4];
                    for i in 0..cps {
                        let base = 6 + i * 3;
                        let id = seg[base];
                        let subs = seg[base + 1];
                        let super_h = subs >> 4;
                        let super_v = subs & 0x0F;
                        if super_h != 1 || super_v != 1 {
                            return Err(FastLjpegError::Unsupported(format!(
                                "subsampled LJPEG (super_h={super_h}, super_v={super_v})"
                            )));
                        }
                        comp_info[i] = LjpegComponent {
                            id,
                            super_h,
                            super_v,
                            dc_tbl_num: 0,
                        };
                    }

                    header.precision = precision;
                    header.width = width;
                    header.height = height;
                    header.components = cps;
                    header.comp_info = comp_info;
                    have_sof = true;
                }
                // DHT: Define Huffman Table(s)
                0xC4 => {
                    let seg = read_segment(src, &mut pos)?;
                    let mut p = 0usize;
                    while p < seg.len() {
                        if p + 17 > seg.len() {
                            return Err(FastLjpegError::Malformed(
                                "truncated DHT header".to_string(),
                            ));
                        }
                        let b = seg[p];
                        let tc = b >> 4;
                        let th = (b & 0x0F) as usize;
                        if tc != 0 {
                            return Err(FastLjpegError::Unsupported(format!(
                                "unsupported DHT table class {tc}"
                            )));
                        }
                        if th > 3 {
                            return Err(FastLjpegError::Unsupported(format!(
                                "unsupported DHT table id {th}"
                            )));
                        }
                        let mut bits = [0u8; 17];
                        let mut acc = 0usize;
                        for i in 0..16 {
                            let c = seg[p + 1 + i];
                            bits[i + 1] = c;
                            acc += c as usize;
                        }
                        if acc > 256 || p + 17 + acc > seg.len() {
                            return Err(FastLjpegError::Malformed(
                                "invalid DHT symbol length".to_string(),
                            ));
                        }
                        let mut huffval = [0u8; 256];
                        huffval[..acc].copy_from_slice(&seg[p + 17..p + 17 + acc]);
                        self.tables[th].init_from_dht(&bits, &huffval, acc)?;
                        dht_init[th] = true;
                        p += 17 + acc;
                    }
                }
                // SOS: Start of Scan
                0xDA => {
                    if !have_sof {
                        return Err(FastLjpegError::Malformed(
                            "encountered SOS before SOF3".to_string(),
                        ));
                    }
                    let seg = read_segment(src, &mut pos)?;
                    let expected_len = 4 + header.components * 2;
                    if seg.len() != expected_len {
                        return Err(FastLjpegError::Malformed(
                            "SOS segment length mismatch".to_string(),
                        ));
                    }
                    let soscps = seg[0] as usize;
                    if soscps != header.components {
                        return Err(FastLjpegError::Malformed(
                            "SOS component count mismatch".to_string(),
                        ));
                    }
                    let mut bound_mask = 0u8;
                    for i in 0..soscps {
                        let comp_id = seg[1 + i * 2];
                        let td = (seg[2 + i * 2] >> 4) as usize;
                        if td > 3 {
                            return Err(FastLjpegError::Malformed(format!(
                                "invalid SOS DC table selector {td}"
                            )));
                        }
                        let Some(slot) = header.comp_info[..header.components]
                            .iter()
                            .position(|c| c.id == comp_id)
                        else {
                            return Err(FastLjpegError::Malformed(format!(
                                "SOS references unknown component id {comp_id}"
                            )));
                        };
                        if (bound_mask & (1u8 << slot)) != 0 {
                            return Err(FastLjpegError::Malformed(format!(
                                "duplicate SOS component selector {comp_id}"
                            )));
                        }
                        bound_mask |= 1u8 << slot;
                        header.comp_info[slot].dc_tbl_num = td;
                    }

                    let pred = seg[1 + soscps * 2];
                    let _se = seg[2 + soscps * 2];
                    let pt = seg[3 + soscps * 2] & 0x0F;

                    if !(1..=7).contains(&pred) {
                        return Err(FastLjpegError::Unsupported(format!(
                            "unsupported LJPEG predictor {pred}"
                        )));
                    }
                    if pt >= header.precision {
                        return Err(FastLjpegError::Malformed(format!(
                            "point_transform ({pt}) >= precision ({})",
                            header.precision
                        )));
                    }
                    for i in 0..header.components {
                        let td = header.comp_info[i].dc_tbl_num;
                        if !dht_init[td] || !self.tables[td].initialized {
                            return Err(FastLjpegError::Malformed(format!(
                                "missing DHT table {td} for component {i}"
                            )));
                        }
                    }

                    header.predictor = pred;
                    header.point_transform = pt;
                    header.data_offset = pos;
                    self.header = header;
                    self.bitstream = &src[pos..];
                    return Ok(());
                }
                // DRI: Define Restart Interval (only 0 is supported)
                0xDD => {
                    let seg = read_segment(src, &mut pos)?;
                    if seg.len() != 2 {
                        return Err(FastLjpegError::Malformed(
                            "invalid DRI segment length".to_string(),
                        ));
                    }
                    let ri = u16::from_be_bytes([seg[0], seg[1]]);
                    if ri != 0 {
                        return Err(FastLjpegError::Unsupported(format!(
                            "non-zero restart interval DRI={ri}"
                        )));
                    }
                }
                // Skippable metadata / comment segments (APP0..=APP15, COM)
                0xE0..=0xEF | 0xFE => {
                    let _ = read_segment(src, &mut pos)?;
                }
                // EOI / DQT / non-lossless SOF / other unsupported markers
                0xD9 => {
                    return Err(FastLjpegError::Malformed(
                        "reached EOI before SOS".to_string(),
                    ));
                }
                0xDB => {
                    return Err(FastLjpegError::Unsupported(
                        "found DQT marker (not lossless JPEG)".to_string(),
                    ));
                }
                other => {
                    return Err(FastLjpegError::Unsupported(format!(
                        "unsupported JPEG marker 0xFF{other:02X}"
                    )));
                }
            }
        }
    }

    /// Decodes the entire LJPEG frame linearly into `out` (`width * components * height` samples).
    pub fn decode_into(
        &self,
        out: &mut [u16],
        cancel: Option<DecodeCancel<'_>>,
    ) -> Result<(), FastLjpegError> {
        let total = self.header.total_samples().ok_or_else(|| {
            FastLjpegError::Malformed("LJPEG dimensions overflow".to_string())
        })?;
        if out.len() != total {
            return Err(FastLjpegError::Malformed(format!(
                "output slice len {} != LJPEG samples {total}",
                out.len()
            )));
        }
        if cancel.is_some_and(DecodeCancel::is_cancelled) {
            return Err(FastLjpegError::Cancelled);
        }

        if self.header.predictor == 1 {
            match self.header.components {
                2 => self.decode_pred1_linear_2comp(out, cancel),
                4 => self.decode_pred1_linear_4comp(out, cancel),
                _ => self.decode_pred1_linear_generic(out, cancel),
            }
        } else {
            self.decode_pred_generic(out, cancel)
        }
    }

    fn decode_pred1_linear_2comp(
        &self,
        out: &mut [u16],
        cancel: Option<DecodeCancel<'_>>,
    ) -> Result<(), FastLjpegError> {
        let w = self.header.width;
        let row_samples = w * 2;
        let bpred = self.header.base_prediction();
        let t0 = &self.tables[self.header.comp_info[0].dc_tbl_num];
        let t1 = &self.tables[self.header.comp_info[1].dc_tbl_num];
        let mut reader = FastJpegBitReader::new(self.bitstream);

        let mut prev_row0 = bpred;
        let mut prev_row1 = bpred;

        for (row, row_slice) in out.chunks_exact_mut(row_samples).enumerate() {
            if (row & 127) == 0 && cancel.is_some_and(DecodeCancel::is_cancelled) {
                return Err(FastLjpegError::Cancelled);
            }

            // Column 0 predicts from previous row's column 0 (or `bpred` on row 0).
            let v0 = prev_row0.wrapping_add(t0.decode_diff(&mut reader)?) as u16;
            let v1 = prev_row1.wrapping_add(t1.decode_diff(&mut reader)?) as u16;
            row_slice[0] = v0;
            row_slice[1] = v1;
            prev_row0 = v0 as i32;
            prev_row1 = v1 as i32;

            let mut cur0 = prev_row0;
            let mut cur1 = prev_row1;

            for pair in row_slice[2..].chunks_exact_mut(2) {
                let p0 = cur0.wrapping_add(t0.decode_diff(&mut reader)?) as u16;
                let p1 = cur1.wrapping_add(t1.decode_diff(&mut reader)?) as u16;
                pair[0] = p0;
                pair[1] = p1;
                cur0 = p0 as i32;
                cur1 = p1 as i32;
            }
        }

        Ok(())
    }

    fn decode_pred1_linear_4comp(
        &self,
        out: &mut [u16],
        cancel: Option<DecodeCancel<'_>>,
    ) -> Result<(), FastLjpegError> {
        let w = self.header.width;
        let row_samples = w * 4;
        let bpred = self.header.base_prediction();
        let t0 = &self.tables[self.header.comp_info[0].dc_tbl_num];
        let t1 = &self.tables[self.header.comp_info[1].dc_tbl_num];
        let t2 = &self.tables[self.header.comp_info[2].dc_tbl_num];
        let t3 = &self.tables[self.header.comp_info[3].dc_tbl_num];
        let mut reader = FastJpegBitReader::new(self.bitstream);

        let mut prev0 = bpred;
        let mut prev1 = bpred;
        let mut prev2 = bpred;
        let mut prev3 = bpred;

        for (row, row_slice) in out.chunks_exact_mut(row_samples).enumerate() {
            if (row & 127) == 0 && cancel.is_some_and(DecodeCancel::is_cancelled) {
                return Err(FastLjpegError::Cancelled);
            }

            let v0 = prev0.wrapping_add(t0.decode_diff(&mut reader)?) as u16;
            let v1 = prev1.wrapping_add(t1.decode_diff(&mut reader)?) as u16;
            let v2 = prev2.wrapping_add(t2.decode_diff(&mut reader)?) as u16;
            let v3 = prev3.wrapping_add(t3.decode_diff(&mut reader)?) as u16;
            row_slice[0] = v0;
            row_slice[1] = v1;
            row_slice[2] = v2;
            row_slice[3] = v3;
            prev0 = v0 as i32;
            prev1 = v1 as i32;
            prev2 = v2 as i32;
            prev3 = v3 as i32;

            let mut cur0 = prev0;
            let mut cur1 = prev1;
            let mut cur2 = prev2;
            let mut cur3 = prev3;

            for quad in row_slice[4..].chunks_exact_mut(4) {
                let p0 = cur0.wrapping_add(t0.decode_diff(&mut reader)?) as u16;
                let p1 = cur1.wrapping_add(t1.decode_diff(&mut reader)?) as u16;
                let p2 = cur2.wrapping_add(t2.decode_diff(&mut reader)?) as u16;
                let p3 = cur3.wrapping_add(t3.decode_diff(&mut reader)?) as u16;
                quad[0] = p0;
                quad[1] = p1;
                quad[2] = p2;
                quad[3] = p3;
                cur0 = p0 as i32;
                cur1 = p1 as i32;
                cur2 = p2 as i32;
                cur3 = p3 as i32;
            }
        }

        Ok(())
    }

    fn decode_pred1_linear_generic(
        &self,
        out: &mut [u16],
        cancel: Option<DecodeCancel<'_>>,
    ) -> Result<(), FastLjpegError> {
        let ncomp = self.header.components;
        let row_samples = self.header.width * ncomp;
        let bpred = self.header.base_prediction();
        let mut reader = FastJpegBitReader::new(self.bitstream);

        let mut prev_row = [bpred; 4];

        for (row, row_slice) in out.chunks_exact_mut(row_samples).enumerate() {
            if (row & 127) == 0 && cancel.is_some_and(DecodeCancel::is_cancelled) {
                return Err(FastLjpegError::Cancelled);
            }

            let mut cur = [0i32; 4];
            for c in 0..ncomp {
                let tbl = &self.tables[self.header.comp_info[c].dc_tbl_num];
                let v = prev_row[c].wrapping_add(tbl.decode_diff(&mut reader)?) as u16;
                row_slice[c] = v;
                prev_row[c] = v as i32;
                cur[c] = v as i32;
            }

            for chunk in row_slice[ncomp..].chunks_exact_mut(ncomp) {
                for c in 0..ncomp {
                    let tbl = &self.tables[self.header.comp_info[c].dc_tbl_num];
                    let v = cur[c].wrapping_add(tbl.decode_diff(&mut reader)?) as u16;
                    chunk[c] = v;
                    cur[c] = v as i32;
                }
            }
        }

        Ok(())
    }

    /// General predictor `1..=7` decoder matching `rawler::decompressors::ljpeg::decompressors::decode_ljpeg`.
    fn decode_pred_generic(
        &self,
        out: &mut [u16],
        cancel: Option<DecodeCancel<'_>>,
    ) -> Result<(), FastLjpegError> {
        let ncomp = self.header.components;
        let w = self.header.width;
        let h = self.header.height;
        let row_samples = w * ncomp;
        let pred = self.header.predictor;
        let bpred = self.header.base_prediction();
        let mut reader = FastJpegBitReader::new(self.bitstream);

        // Row 0, col 0
        for c in 0..ncomp {
            let tbl = &self.tables[self.header.comp_info[c].dc_tbl_num];
            out[c] = bpred.wrapping_add(tbl.decode_diff(&mut reader)?) as u16;
        }
        // Row 0, col 1..w (always uses left neighbor `a`)
        for col in 1..w {
            let base = col * ncomp;
            for c in 0..ncomp {
                let tbl = &self.tables[self.header.comp_info[c].dc_tbl_num];
                let a = out[base - ncomp + c] as i32;
                out[base + c] = a.wrapping_add(tbl.decode_diff(&mut reader)?) as u16;
            }
        }

        for row in 1..h {
            if (row & 127) == 0 && cancel.is_some_and(DecodeCancel::is_cancelled) {
                return Err(FastLjpegError::Cancelled);
            }
            let cur_row = row * row_samples;
            let prev_row = (row - 1) * row_samples;

            // Col 0 predicts from `(row - 1, col 0)`
            for c in 0..ncomp {
                let tbl = &self.tables[self.header.comp_info[c].dc_tbl_num];
                let p = out[prev_row + c] as i32;
                out[cur_row + c] = p.wrapping_add(tbl.decode_diff(&mut reader)?) as u16;
            }

            // Col 1..w
            for col in 1..w {
                let off = col * ncomp;
                for c in 0..ncomp {
                    let tbl = &self.tables[self.header.comp_info[c].dc_tbl_num];
                    let a = out[cur_row + off - ncomp + c] as i32;
                    let b = out[prev_row + off + c] as i32;
                    let pc = out[prev_row + off - ncomp + c] as i32;
                    let p = match pred {
                        1 => a,
                        2 => b,
                        3 => pc,
                        4 => a.wrapping_add(b).wrapping_sub(pc),
                        5 => a.wrapping_add(b.wrapping_sub(pc) >> 1),
                        6 => b.wrapping_add(a.wrapping_sub(pc) >> 1),
                        7 => a.wrapping_add(b) >> 1,
                        _ => {
                            return Err(FastLjpegError::Unsupported(format!(
                                "unsupported predictor {pred}"
                            )));
                        }
                    };
                    out[cur_row + off + c] = p.wrapping_add(tbl.decode_diff(&mut reader)?) as u16;
                }
            }
        }

        Ok(())
    }

    /// Fused `predictor == 1` LJPEG decode directly into Canon CR2 vertical slices without
    /// allocating an intermediate 60 MB buffer.
    ///
    /// Matches `rawler::decoders::cr2` (`super_h == 1, super_v == 1, cpp == 1`) bit-for-bit.
    pub fn decode_cr2_sliced(
        &self,
        out: &mut [u16],
        img_width: usize,
        img_height: usize,
        slice_widths: &[usize],
        cancel: Option<DecodeCancel<'_>>,
    ) -> Result<(), FastLjpegError> {
        if self.header.predictor != 1 {
            return Err(FastLjpegError::Unsupported(format!(
                "CR2 fused sliced decode requires predictor == 1, got {}",
                self.header.predictor
            )));
        }
        if slice_widths.is_empty() || slice_widths.iter().any(|&w| w == 0) {
            return Err(FastLjpegError::Malformed(
                "CR2 slice_widths must be non-empty and positive".to_string(),
            ));
        }
        let sum_w = slice_widths
            .iter()
            .try_fold(0usize, |acc, &w| acc.checked_add(w));
        if sum_w != Some(img_width) {
            return Err(FastLjpegError::Malformed(format!(
                "CR2 slice widths sum {:?} != image width {img_width}",
                sum_w
            )));
        }
        let total = img_width.checked_mul(img_height).ok_or_else(|| {
            FastLjpegError::Malformed("CR2 output dimensions overflow".to_string())
        })?;
        if self.header.total_samples() != Some(total) || out.len() != total {
            return Err(FastLjpegError::Malformed(
                "CR2 LJPEG sample count does not match output dimensions".to_string(),
            ));
        }
        if cancel.is_some_and(DecodeCancel::is_cancelled) {
            return Err(FastLjpegError::Cancelled);
        }

        let mut cursor = Cr2SliceCursor::new(out, img_width, img_height, slice_widths);
        match self.header.components {
            2 => self.decode_pred1_sliced_2comp(&mut cursor, cancel),
            4 => self.decode_pred1_sliced_4comp(&mut cursor, cancel),
            _ => self.decode_pred1_sliced_generic(&mut cursor, cancel),
        }
    }

    fn decode_pred1_sliced_2comp(
        &self,
        cursor: &mut Cr2SliceCursor<'_>,
        cancel: Option<DecodeCancel<'_>>,
    ) -> Result<(), FastLjpegError> {
        let w = self.header.width;
        let h = self.header.height;
        let bpred = self.header.base_prediction();
        let t0 = &self.tables[self.header.comp_info[0].dc_tbl_num];
        let t1 = &self.tables[self.header.comp_info[1].dc_tbl_num];
        let mut reader = FastJpegBitReader::new(self.bitstream);

        let mut prev_row0 = bpred;
        let mut prev_row1 = bpred;

        for row in 0..h {
            if (row & 127) == 0 && cancel.is_some_and(DecodeCancel::is_cancelled) {
                return Err(FastLjpegError::Cancelled);
            }

            let v0 = prev_row0.wrapping_add(t0.decode_diff(&mut reader)?) as u16;
            let v1 = prev_row1.wrapping_add(t1.decode_diff(&mut reader)?) as u16;
            cursor.write_2(v0, v1);
            prev_row0 = v0 as i32;
            prev_row1 = v1 as i32;

            let mut cur0 = prev_row0;
            let mut cur1 = prev_row1;

            for _ in 1..w {
                let p0 = cur0.wrapping_add(t0.decode_diff(&mut reader)?) as u16;
                let p1 = cur1.wrapping_add(t1.decode_diff(&mut reader)?) as u16;
                cursor.write_2(p0, p1);
                cur0 = p0 as i32;
                cur1 = p1 as i32;
            }
        }

        Ok(())
    }

    fn decode_pred1_sliced_4comp(
        &self,
        cursor: &mut Cr2SliceCursor<'_>,
        cancel: Option<DecodeCancel<'_>>,
    ) -> Result<(), FastLjpegError> {
        let w = self.header.width;
        let h = self.header.height;
        let bpred = self.header.base_prediction();
        let t0 = &self.tables[self.header.comp_info[0].dc_tbl_num];
        let t1 = &self.tables[self.header.comp_info[1].dc_tbl_num];
        let t2 = &self.tables[self.header.comp_info[2].dc_tbl_num];
        let t3 = &self.tables[self.header.comp_info[3].dc_tbl_num];
        let mut reader = FastJpegBitReader::new(self.bitstream);

        let mut prev0 = bpred;
        let mut prev1 = bpred;
        let mut prev2 = bpred;
        let mut prev3 = bpred;

        for row in 0..h {
            if (row & 127) == 0 && cancel.is_some_and(DecodeCancel::is_cancelled) {
                return Err(FastLjpegError::Cancelled);
            }

            let v0 = prev0.wrapping_add(t0.decode_diff(&mut reader)?) as u16;
            let v1 = prev1.wrapping_add(t1.decode_diff(&mut reader)?) as u16;
            let v2 = prev2.wrapping_add(t2.decode_diff(&mut reader)?) as u16;
            let v3 = prev3.wrapping_add(t3.decode_diff(&mut reader)?) as u16;
            cursor.write_4(v0, v1, v2, v3);
            prev0 = v0 as i32;
            prev1 = v1 as i32;
            prev2 = v2 as i32;
            prev3 = v3 as i32;

            let mut cur0 = prev0;
            let mut cur1 = prev1;
            let mut cur2 = prev2;
            let mut cur3 = prev3;

            for _ in 1..w {
                let p0 = cur0.wrapping_add(t0.decode_diff(&mut reader)?) as u16;
                let p1 = cur1.wrapping_add(t1.decode_diff(&mut reader)?) as u16;
                let p2 = cur2.wrapping_add(t2.decode_diff(&mut reader)?) as u16;
                let p3 = cur3.wrapping_add(t3.decode_diff(&mut reader)?) as u16;
                cursor.write_4(p0, p1, p2, p3);
                cur0 = p0 as i32;
                cur1 = p1 as i32;
                cur2 = p2 as i32;
                cur3 = p3 as i32;
            }
        }

        Ok(())
    }

    fn decode_pred1_sliced_generic(
        &self,
        cursor: &mut Cr2SliceCursor<'_>,
        cancel: Option<DecodeCancel<'_>>,
    ) -> Result<(), FastLjpegError> {
        let ncomp = self.header.components;
        let w = self.header.width;
        let h = self.header.height;
        let bpred = self.header.base_prediction();
        let mut reader = FastJpegBitReader::new(self.bitstream);

        let mut prev_row = [bpred; 4];

        for row in 0..h {
            if (row & 127) == 0 && cancel.is_some_and(DecodeCancel::is_cancelled) {
                return Err(FastLjpegError::Cancelled);
            }

            let mut cur = [0i32; 4];
            for c in 0..ncomp {
                let tbl = &self.tables[self.header.comp_info[c].dc_tbl_num];
                let v = prev_row[c].wrapping_add(tbl.decode_diff(&mut reader)?) as u16;
                cursor.write_1(v);
                prev_row[c] = v as i32;
                cur[c] = v as i32;
            }

            for _ in 1..w {
                for c in 0..ncomp {
                    let tbl = &self.tables[self.header.comp_info[c].dc_tbl_num];
                    let v = cur[c].wrapping_add(tbl.decode_diff(&mut reader)?) as u16;
                    cursor.write_1(v);
                    cur[c] = v as i32;
                }
            }
        }

        Ok(())
    }

    /// Decodes a Sony Lossless Tiled ARW 4-component (`w × h`, `predictor == 1`) tile and unpacks
    /// each 4-component tuple `(c0, c1, c2, c3)` directly into two Bayer output rows (`2*h` rows
    /// of `2*w` pixels each) with zero intermediate pixel buffer allocation.
    pub fn decode_arw_tile_rggb_rows(
        &self,
        tile_rows: &mut [&mut [u16]],
        cancel: Option<DecodeCancel<'_>>,
    ) -> Result<(), FastLjpegError> {
        if self.header.predictor != 1 || self.header.components != 4 {
            return Err(FastLjpegError::Unsupported(format!(
                "ARW RGGB tile decode requires predictor==1 and 4 components (got pred={}, comps={})",
                self.header.predictor, self.header.components
            )));
        }
        let w = self.header.width;
        let h = self.header.height;
        let expected_rows = h.checked_mul(2).ok_or_else(|| {
            FastLjpegError::Malformed("ARW tile height overflow".to_string())
        })?;
        let expected_cols = w.checked_mul(2).ok_or_else(|| {
            FastLjpegError::Malformed("ARW tile width overflow".to_string())
        })?;
        if tile_rows.len() != expected_rows {
            return Err(FastLjpegError::Malformed(format!(
                "ARW tile row count {} != expected {expected_rows}",
                tile_rows.len()
            )));
        }
        for row in tile_rows.iter() {
            if row.len() != expected_cols {
                return Err(FastLjpegError::Malformed(format!(
                    "ARW tile row width {} != expected {expected_cols}",
                    row.len()
                )));
            }
        }

        let bpred = self.header.base_prediction();
        let t0 = &self.tables[self.header.comp_info[0].dc_tbl_num];
        let t1 = &self.tables[self.header.comp_info[1].dc_tbl_num];
        let t2 = &self.tables[self.header.comp_info[2].dc_tbl_num];
        let t3 = &self.tables[self.header.comp_info[3].dc_tbl_num];
        let mut reader = FastJpegBitReader::new(self.bitstream);

        let mut prev0 = bpred;
        let mut prev1 = bpred;
        let mut prev2 = bpred;
        let mut prev3 = bpred;

        for (r, pair) in tile_rows.chunks_exact_mut(2).enumerate() {
            if (r & 63) == 0 && cancel.is_some_and(DecodeCancel::is_cancelled) {
                return Err(FastLjpegError::Cancelled);
            }
            let (first_half, second_half) = pair.split_at_mut(1);
            let row0: &mut [u16] = first_half[0];
            let row1: &mut [u16] = second_half[0];

            // Column 0
            let v0 = prev0.wrapping_add(t0.decode_diff(&mut reader)?) as u16;
            let v1 = prev1.wrapping_add(t1.decode_diff(&mut reader)?) as u16;
            let v2 = prev2.wrapping_add(t2.decode_diff(&mut reader)?) as u16;
            let v3 = prev3.wrapping_add(t3.decode_diff(&mut reader)?) as u16;
            row0[0] = v0;
            row0[1] = v1;
            row1[0] = v2;
            row1[1] = v3;
            prev0 = v0 as i32;
            prev1 = v1 as i32;
            prev2 = v2 as i32;
            prev3 = v3 as i32;

            let mut cur0 = prev0;
            let mut cur1 = prev1;
            let mut cur2 = prev2;
            let mut cur3 = prev3;

            for (p01, p23) in row0[2..]
                .chunks_exact_mut(2)
                .zip(row1[2..].chunks_exact_mut(2))
            {
                let d0 = cur0.wrapping_add(t0.decode_diff(&mut reader)?) as u16;
                let d1 = cur1.wrapping_add(t1.decode_diff(&mut reader)?) as u16;
                let d2 = cur2.wrapping_add(t2.decode_diff(&mut reader)?) as u16;
                let d3 = cur3.wrapping_add(t3.decode_diff(&mut reader)?) as u16;
                p01[0] = d0;
                p01[1] = d1;
                p23[0] = d2;
                p23[1] = d3;
                cur0 = d0 as i32;
                cur1 = d1 as i32;
                cur2 = d2 as i32;
                cur3 = d3 as i32;
            }
        }

        Ok(())
    }
}

/// Reads a big-endian 2-byte length-prefixed JPEG marker payload (excluding the 2 length bytes).
fn read_segment<'a>(src: &'a [u8], pos: &mut usize) -> Result<&'a [u8], FastLjpegError> {
    if *pos + 2 > src.len() {
        return Err(FastLjpegError::Malformed(
            "truncated JPEG marker segment length".to_string(),
        ));
    }
    let len = u16::from_be_bytes([src[*pos], src[*pos + 1]]) as usize;
    if len < 2 {
        return Err(FastLjpegError::Malformed(format!(
            "invalid JPEG segment length {len} < 2"
        )));
    }
    let payload_len = len - 2;
    let start = *pos + 2;
    let end = start.checked_add(payload_len).ok_or_else(|| {
        FastLjpegError::Malformed("JPEG segment length overflow".to_string())
    })?;
    if end > src.len() {
        return Err(FastLjpegError::Malformed(
            "JPEG marker segment extends past EOF".to_string(),
        ));
    }
    *pos = end;
    Ok(&src[start..end])
}

/// Cursor mapping sequential LJPEG samples directly into Canon CR2 vertical slices.
struct Cr2SliceCursor<'a> {
    out: &'a mut [u16],
    img_width: usize,
    img_height: usize,
    slice_widths: &'a [usize],
    slice_idx: usize,
    slice_x0: usize,
    slice_w: usize,
    slice_row: usize,
    slice_col: usize,
    row_base: usize,
}

impl<'a> Cr2SliceCursor<'a> {
    fn new(
        out: &'a mut [u16],
        img_width: usize,
        img_height: usize,
        slice_widths: &'a [usize],
    ) -> Self {
        Self {
            out,
            img_width,
            img_height,
            slice_widths,
            slice_idx: 0,
            slice_x0: 0,
            slice_w: slice_widths[0],
            slice_row: 0,
            slice_col: 0,
            row_base: 0,
        }
    }

    #[cold]
    #[inline(never)]
    fn advance_row(&mut self) {
        self.slice_col = 0;
        self.slice_row += 1;
        if self.slice_row == self.img_height {
            self.slice_row = 0;
            self.slice_x0 += self.slice_w;
            self.slice_idx += 1;
            if self.slice_idx < self.slice_widths.len() {
                self.slice_w = self.slice_widths[self.slice_idx];
            } else {
                self.slice_w = 0;
            }
        }
        self.row_base = self.slice_row * self.img_width + self.slice_x0;
    }

    #[inline(always)]
    fn write_1(&mut self, v: u16) {
        let idx = self.row_base + self.slice_col;
        self.out[idx] = v;
        self.slice_col += 1;
        if self.slice_col == self.slice_w {
            self.advance_row();
        }
    }

    #[inline(always)]
    fn write_2(&mut self, v0: u16, v1: u16) {
        if self.slice_col + 2 <= self.slice_w {
            let idx = self.row_base + self.slice_col;
            self.out[idx] = v0;
            self.out[idx + 1] = v1;
            self.slice_col += 2;
            if self.slice_col == self.slice_w {
                self.advance_row();
            }
        } else {
            self.write_1(v0);
            self.write_1(v1);
        }
    }

    #[inline(always)]
    fn write_4(&mut self, v0: u16, v1: u16, v2: u16, v3: u16) {
        if self.slice_col + 4 <= self.slice_w {
            let idx = self.row_base + self.slice_col;
            self.out[idx] = v0;
            self.out[idx + 1] = v1;
            self.out[idx + 2] = v2;
            self.out[idx + 3] = v3;
            self.slice_col += 4;
            if self.slice_col == self.slice_w {
                self.advance_row();
            }
        } else {
            self.write_1(v0);
            self.write_1(v1);
            self.write_1(v2);
            self.write_1(v3);
        }
    }
}

#[cfg(test)]
pub(crate) mod test_util {
    /// Minimal Lossless JPEG (SOF3) encoder for unit tests, supporting arbitrary precision
    /// (`10..=16`), `ncomp in 1..=4`, `predictor in 1..=7`, custom canonical Huffman DHTs
    /// (including codes longer than 12 bits and `SSSS == 16` for `-32768`), and proper
    /// `0xFF 0x00` byte stuffing.
    pub fn encode_ljpeg_with_dht(
        samples: &[u16],
        width: usize,
        height: usize,
        ncomp: usize,
        precision: u8,
        predictor: u8,
        bits: &[u8; 17],
        huffval: &[u8],
    ) -> Vec<u8> {
        assert_eq!(samples.len(), width * ncomp * height);
        assert!((1..=4).contains(&ncomp));
        assert!((1..=7).contains(&predictor));

        // Build symbol -> (code, len) table from canonical DHT.
        let mut sym_code = [(0u32, 0u32); 17];
        let mut code: u32 = 0;
        let mut idx = 0usize;
        for bit_len in 1u32..=16 {
            for _ in 0..bits[bit_len as usize] {
                let s = huffval[idx] as usize;
                sym_code[s] = (code, bit_len);
                code += 1;
                idx += 1;
            }
            code <<= 1;
        }

        let mut out = Vec::with_capacity(samples.len() * 2 + 256);
        // SOI
        out.extend_from_slice(&[0xFF, 0xD8]);

        // DHT (table 0, DC class 0)
        let dht_len = (2 + 1 + 16 + huffval.len()) as u16;
        out.extend_from_slice(&[0xFF, 0xC4]);
        out.extend_from_slice(&dht_len.to_be_bytes());
        out.push(0x00); // tc=0, th=0
        out.extend_from_slice(&bits[1..=16]);
        out.extend_from_slice(huffval);

        // SOF3
        let sof_len = (8 + ncomp * 3) as u16;
        out.extend_from_slice(&[0xFF, 0xC3]);
        out.extend_from_slice(&sof_len.to_be_bytes());
        out.push(precision);
        out.extend_from_slice(&(height as u16).to_be_bytes());
        out.extend_from_slice(&(width as u16).to_be_bytes());
        out.push(ncomp as u8);
        for c in 0..ncomp {
            out.push((c + 1) as u8); // component id 1..=ncomp
            out.push(0x11); // super_h=1, super_v=1
            out.push(0x00);
        }

        // SOS
        let sos_len = (6 + ncomp * 2) as u16;
        out.extend_from_slice(&[0xFF, 0xDA]);
        out.extend_from_slice(&sos_len.to_be_bytes());
        out.push(ncomp as u8);
        for c in 0..ncomp {
            out.push((c + 1) as u8);
            out.push(0x00); // dc_tbl_num = 0
        }
        out.push(predictor);
        out.push(0x00); // Se
        out.push(0x00); // Ah/Al (point_transform = 0)

        // Entropy-coded bitstream with 0xFF 0x00 byte stuffing.
        let mut bitbuf: u64 = 0;
        let mut bitcnt: u32 = 0;
        let mut emit_bits = |val: u32, len: u32, dst: &mut Vec<u8>| {
            if len == 0 {
                return;
            }
            bitbuf = (bitbuf << len) | (val as u64 & ((1u64 << len) - 1));
            bitcnt += len;
            while bitcnt >= 8 {
                bitcnt -= 8;
                let byte = ((bitbuf >> bitcnt) & 0xFF) as u8;
                dst.push(byte);
                if byte == 0xFF {
                    dst.push(0x00);
                }
            }
        };

        let bpred = 1i32 << ((precision - 1) as u32);
        let row_samples = width * ncomp;

        for row in 0..height {
            for col in 0..width {
                for c in 0..ncomp {
                    let cur_val = samples[row * row_samples + col * ncomp + c];
                    let pred_val: i32 = if row == 0 && col == 0 {
                        bpred
                    } else if col == 0 {
                        samples[(row - 1) * row_samples + c] as i32
                    } else if row == 0 {
                        samples[col * ncomp - ncomp + c] as i32
                    } else {
                        let a = samples[row * row_samples + col * ncomp - ncomp + c] as i32;
                        let b = samples[(row - 1) * row_samples + col * ncomp + c] as i32;
                        let pc =
                            samples[(row - 1) * row_samples + col * ncomp - ncomp + c] as i32;
                        match predictor {
                            1 => a,
                            2 => b,
                            3 => pc,
                            4 => a + b - pc,
                            5 => a + ((b - pc) >> 1),
                            6 => b + ((a - pc) >> 1),
                            7 => (a + b) >> 1,
                            _ => unreachable!(),
                        }
                    };

                    // Modulo-65536 signed 16-bit difference in -32768..=32767.
                    let diff = (cur_val.wrapping_sub(pred_val as u16)) as i16 as i32;
                    if diff == 0 {
                        let (hc, hl) = sym_code[0];
                        emit_bits(hc, hl, &mut out);
                    } else if diff == -32768 {
                        let (hc, hl) = sym_code[16];
                        assert!(hl > 0, "DHT missing category 16 for -32768");
                        emit_bits(hc, hl, &mut out);
                    } else {
                        let abs_d = diff.unsigned_abs();
                        let ssss = 32 - abs_d.leading_zeros();
                        let (hc, hl) = sym_code[ssss as usize];
                        assert!(hl > 0, "DHT missing category {ssss}");
                        emit_bits(hc, hl, &mut out);
                        let extra = if diff > 0 {
                            diff as u32
                        } else {
                            (diff + ((1i32 << ssss) - 1)) as u32
                        };
                        emit_bits(extra, ssss, &mut out);
                    }
                }
            }
        }

        drop(emit_bits);

        // Pad remaining bits with 1s (forces 0xFF 0x00 stuffing when needed) and append EOI.
        if bitcnt > 0 {
            let pad = 8 - bitcnt;
            let byte = (((bitbuf << pad) | ((1u64 << pad) - 1)) & 0xFF) as u8;
            out.push(byte);
            if byte == 0xFF {
                out.push(0x00);
            }
        }
        out.extend_from_slice(&[0xFF, 0xD9]);
        out
    }

    /// Standard complete canonical DHT covering all 17 SSSS categories (`0..=16`),
    /// with code lengths spanning 2..=15 (exercising Fast Hit, Medium Hit, and >12-bit Slow Path).
    pub fn complete_17_symbol_dht() -> ([u8; 17], Vec<u8>) {
        // Canonical code lengths for 17 symbols (Kraft sum = 1):
        // len 2: 1 symbol  (1/4)
        // len 3: 3 symbols (3/8)
        // len 4: 4 symbols (4/16 = 1/4)
        // len 5: 2 symbols (2/32 = 1/16)
        // len 6: 1 symbol  (1/64)
        // len 7: 1 symbol  (1/128)
        // len 8: 1 symbol  (1/256)
        // len 9: 1 symbol  (1/512)
        // len 13: 1 symbol (1/8192) -> tests >12-bit slow path!
        // len 14: 1 symbol (1/16384) -> tests >12-bit slow path!
        // Wait: Kraft sum must be <= 1; canonical trees don't need exact 1, just <= 1.
        // Here 1/4 + 3/8 + 1/4 + 1/16 + 1/64 + 1/128 + 1/256 + 1/512 + 1/8192 + 1/16384 + 1/32768 < 1.
        let mut bits = [0u8; 17];
        bits[2] = 1; // cat 0
        bits[3] = 3; // cat 1, 2, 3
        bits[4] = 4; // cat 4, 5, 6, 7
        bits[5] = 2; // cat 8, 9
        bits[6] = 1; // cat 10
        bits[7] = 1; // cat 11
        bits[8] = 1; // cat 12
        bits[9] = 1; // cat 13
        bits[13] = 1; // cat 14 (slow path > 12 bits)
        bits[14] = 1; // cat 15 (slow path > 12 bits)
        bits[15] = 1; // cat 16 (-32768, slow path > 12 bits)
        let huffval: Vec<u8> = (0u8..=16).collect();
        (bits, huffval)
    }

    /// Encodes samples with the default 17-symbol canonical DHT.
    pub fn encode_ljpeg(
        samples: &[u16],
        width: usize,
        height: usize,
        ncomp: usize,
        precision: u8,
        predictor: u8,
    ) -> Vec<u8> {
        let (bits, huffval) = complete_17_symbol_dht();
        encode_ljpeg_with_dht(
            samples, width, height, ncomp, precision, predictor, &bits, &huffval,
        )
    }
}

#[cfg(test)]
mod tests {
    use super::test_util::*;
    use super::*;
    use rawler::decompressors::ljpeg::LjpegDecompressor;
    use rawler::pumps::{BitPump, BitPumpJPEG};

    #[test]
    fn fast_jpeg_bit_reader_matches_rawler_on_stuffing_and_markers() {
        // Mix normal bytes, repeated 0xFF 0x00 stuffing, 8-byte runs without 0xFF (SWAR path),
        // and trailing 0xFF 0xD9 EOI marker.
        let mut stream = Vec::new();
        stream.extend_from_slice(&[0x12, 0x34, 0x56, 0x78, 0x9A, 0xBC, 0xDE, 0x01]);
        stream.extend_from_slice(&[0xFF, 0x00, 0xAB, 0xFF, 0x00, 0xFF, 0x00, 0xCD]);
        stream.extend_from_slice(&[0x01, 0x02, 0x03, 0x04, 0x05, 0x06, 0x07, 0x08, 0x09]);
        stream.extend_from_slice(&[0xFE, 0xFF, 0x00, 0x55, 0xFF, 0xD9, 0x99, 0x88]);

        let mut fast = FastJpegBitReader::new(&stream);
        let mut ref_pump = BitPumpJPEG::new(&stream);

        let widths = [1u32, 3, 7, 12, 15, 5, 11, 2, 16, 9, 4, 13, 8, 6, 10, 14];
        for step in 0..40 {
            let n = widths[step % widths.len()];
            let got = fast.get_bits(n);
            let want = ref_pump.get_bits(n);
            assert_eq!(got, want, "mismatch at step {step} (n={n})");
        }
    }

    #[test]
    fn fast_ljpeg_matches_rawler_all_categories_long_codes_and_predictors() {
        assert_eq!(std::mem::size_of::<[u16; FAST_LUT_SIZE]>(), 8_192);

        for &ncomp in &[1usize, 2, 4] {
            let width = 37usize;
            let height = 29usize;
            let total = width * ncomp * height;
            let mut samples = vec![0u16; total];
            // Craft values hitting diff==0, small diffs (fast hit), ±1023..±16383 (medium hit),
            // 14/15-bit diffs (slow path > 12-bit code), and -32768 wrap-around (category 16).
            let mut acc = 8192u16;
            let stress_diffs: [i32; 22] = [
                0, 1, -1, 7, -7, 255, -255, 1023, -1023, 1024, -1024, 4095, -4095, 8191, -8191,
                16383, -16383, 24575, -24575, 32767, -32767, -32768,
            ];
            for i in 0..total {
                let d = if i < stress_diffs.len() {
                    stress_diffs[i]
                } else if i % 11 == 0 {
                    // Produce 0xFF byte runs in bitstream
                    0x0FFF
                } else {
                    (((i * 131 + 17) % 600) as i32) - 300
                };
                acc = acc.wrapping_add(d as u16);
                samples[i] = acc;
            }

            for &pred in &[1u8, 2, 3, 4, 5, 6, 7] {
                let encoded = encode_ljpeg(&samples, width, height, ncomp, 16, pred);
                let dec = FastLjpegDecoder::parse(&encoded).expect("fast parse");
                let mut fast_out = vec![0u16; total];
                dec.decode_into(&mut fast_out, None).expect("fast decode");

                let ref_dec = LjpegDecompressor::new(&encoded).expect("rawler parse");
                let mut ref_out = vec![0u16; total];
                ref_dec
                    .decode(&mut ref_out, 0, width * ncomp, width * ncomp, height, false)
                    .expect("rawler decode");

                assert_eq!(
                    fast_out, ref_out,
                    "fast_ljpeg mismatch vs rawler (ncomp={ncomp}, pred={pred})"
                );
                assert_eq!(
                    fast_out, samples,
                    "roundtrip mismatch vs original (ncomp={ncomp}, pred={pred})"
                );
            }
        }
    }

    #[test]
    fn fast_ljpeg_rejects_unsupported_dri_subsampling_and_missing_dht() {
        // Non-zero DRI
        let dri_stream = [
            0xFF, 0xD8, // SOI
            0xFF, 0xDD, 0x00, 0x04, 0x00, 0x10, // DRI = 16
            0xFF, 0xD9,
        ];
        assert!(matches!(
            FastLjpegDecoder::parse(&dri_stream),
            Err(FastLjpegError::Unsupported(_))
        ));

        // Subsampled SOF3 (super_h = 2, super_v = 1)
        let sub_stream = [
            0xFF, 0xD8, // SOI
            0xFF, 0xC3, 0x00, 0x0B, // SOF3 len=11 (1 comp)
            14, 0x00, 0x04, 0x00, 0x04, 1, // prec=14, 4x4, 1 comp
            1, 0x21, 0x00, // super_h=2, super_v=1
            0xFF, 0xD9,
        ];
        assert!(matches!(
            FastLjpegDecoder::parse(&sub_stream),
            Err(FastLjpegError::Unsupported(_))
        ));

        // Missing DHT before SOS
        let no_dht = [
            0xFF, 0xD8, // SOI
            0xFF, 0xC3, 0x00, 0x0B, 14, 0x00, 0x02, 0x00, 0x02, 1, 1, 0x11, 0x00, // SOF3
            0xFF, 0xDA, 0x00, 0x08, 1, 1, 0x00, 1, 0, 0, // SOS referencing table 0
            0xFF, 0xD9,
        ];
        assert!(matches!(
            FastLjpegDecoder::parse(&no_dht),
            Err(FastLjpegError::Malformed(_))
        ));
    }
}
