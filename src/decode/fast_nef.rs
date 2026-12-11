//! Pure-Rust fast Nikon Compressed (`34713`) NEF decoder supporting:
//! - **Nikon Lossless (`v0 == 0x46`)**, both single-strip and contiguous multi-strip (e.g. D500):
//!   - 14-bit `u16` fused Huffman + extra-bits LUT (`[u16; 16384]` = `32 KiB`, L1D-resident,
//!     `OnceLock`), covering `len = 0..=10` (`diff ∈ [-1023, +1023]`, ~97–99% of Z8/Z9 pixels)
//!     in a single table lookup
//!   - Inline 8-bit `huff8` fallback for `len >= 11` (no `#[cold]` / `#[inline(never)]` call)
//!   - Const-generic fused 4-bin Nikon Z8/Z9 black-level notch histogram counting
//!   - Outputs true lossless `clampbits(pred, bps)` sensor ADU values (matching
//!     `crate::nef_writer::nikon_lossless::decode`, LibRaw, Save_Z8, and Nikon NX Studio),
//!     avoiding `rawler 0.8.0`'s upstream `LookupTable::dither` `-0.75 LSB` shift on
//!     identity (`v0 == 0x46`) curves.
//! - **Nikon Lossy Compressed (`v0 == 0x44`, `v1 ∈ {0x20, 0x40}`)**:
//!   - 14-bit `u32` fused LUT + 11-bit `huff11` fallback (`OnceLock` for tables `0, 1, 3, 4`)
//!     with exact `shiftval` sign-extension and `split_row` mid-frame table switching
//!   - 100% bit-exact `LookupTable::dither` linearization curve matching `rawler 0.8.0`
//! - Local-register 64-bit MSB-first bitstream (`pos`, `buf`, `bits`), zero strip copy
//! - Periodic (every 128 rows) atomic generation cancellation

use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::OnceLock;

use rawler::decoders::{Decoder, RawDecodeParams};
use rawler::rawsource::RawSource;

use crate::black_level_fix::{self, BlackLevelFixResult};
use crate::decode::detect_bayer_layout;
use crate::decode::nikon_he::{self, NikonHeError};
use crate::meta::quirks;
use crate::meta::tiff::TiffReader;
use crate::nef_writer::{self, NefFastMode, NIKON_TREE};

/// Number of top bits indexed by the fused Huffman + extra-bits lookup table.
/// `2^14 = 16384` entries × 2 bytes = `32 KiB` (fits inside Ryzen 32 KiB L1D cache).
const LUT_BITS: u32 = 14;
const LUT_SIZE: usize = 1 << LUT_BITS;

/// Maximum bits required to decode a single lossless Nikon symbol:
/// `max_code_len (8) + max_extra_len (14) = 22`.
const MAX_SYMBOL_BITS: u32 = 22;

/// Lossy Nikon tables (`0, 1, 3, 4`) have max code length up to 11 bits (`NIKON_TREE[4]`)
/// and up to 14 extra bits (`11 + 14 = 25`).
const LOSSY_HUFF_BITS: u32 = 11;
const LOSSY_HUFF_SIZE: usize = 1 << LOSSY_HUFF_BITS;
const MAX_LOSSY_SYMBOL_BITS: u32 = 25;

/// Optional generation-based cancellation token checked before decode and every 128 rows.
#[derive(Clone, Copy)]
pub struct DecodeCancel<'a> {
    pub current_gen: &'a AtomicU64,
    pub expected_gen: u64,
}

impl<'a> DecodeCancel<'a> {
    #[inline(always)]
    pub fn is_cancelled(self) -> bool {
        self.current_gen.load(Ordering::Acquire) != self.expected_gen
    }
}

/// Error returned by [`try_decode_nikon_lossless`].
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum FastNefError {
    /// Caller's generation changed mid-decode; caller must abort without falling back.
    Cancelled,
    /// Unexpected format or bitstream error; caller should fall back seamlessly to `rawler`.
    Fallback(String),
}

/// Successful output from [`try_decode_nikon_lossless`].
pub struct FastNefOutput {
    /// Authoritative metadata obtained from `rawler` (`dummy = true`).
    pub raw_image: rawler::RawImage,
    /// Decoded, unmutated row-major 16-bit Bayer pixels (`width * height`).
    pub pixels: Vec<u16>,
    /// Fused 4-bin black-level notch detection result (populated when requested on supported bodies).
    pub bl_fix: Option<BlackLevelFixResult>,
}

/// Precomputed 14-bit fused `u16` LUT (`32 KiB`) + 8-bit `huff8` fallback (`512 B`).
///
/// `fused` entry encoding (`u16`):
/// - `0u16` => slow path (`code_len + extra_len > 14`, i.e. `extra_len >= 11` on 14-bit)
/// - Nonzero => `((total_bits as u16) << 11) | ((diff + 1024) as u16 & 0x07FF)`
///   where `total_bits ∈ [2, 14]` and `diff ∈ [-1023, +1023]` (`diff + 1024 ∈ [1, 2047]`).
struct FastLosslessLut {
    fused: Box<[u16; LUT_SIZE]>,
    huff8: [(u8, u8); 256],
}

static LUT_12: OnceLock<FastLosslessLut> = OnceLock::new();
static LUT_14: OnceLock<FastLosslessLut> = OnceLock::new();

#[inline(always)]
fn extend_diff(extra: u32, len: u32) -> i32 {
    // Nikon lossless (`shl == 0`) sign extension for `len in 1..=14`:
    // If MSB (`bit len - 1`) is 0, subtract `(1 << len) - 1`; otherwise keep `extra`.
    let neg_mask = !(((extra as i32) << (32 - len)) >> 31);
    (extra as i32) + (neg_mask & (1 - (1i32 << len)))
}

fn build_lossless_lut(table_index: usize) -> FastLosslessLut {
    assert!(
        table_index == 2 || table_index == 5,
        "FastLosslessLut only supports lossless tables 2 (12-bit) and 5 (14-bit)"
    );
    let tree = &NIKON_TREE[table_index];
    let code_lengths = &tree[0];
    let symbols = &tree[1];

    let mut fused = vec![0u16; LUT_SIZE];
    let mut huff8 = [(0u8, 0u8); 256];

    let mut code: u32 = 0;
    let mut sym_idx: usize = 0;

    for bit_len in 1u8..=8 {
        let count = code_lengths[(bit_len - 1) as usize];
        for _ in 0..count {
            let symbol = symbols[sym_idx];
            sym_idx += 1;
            let extra_len = symbol & 0x0F;
            let shl = symbol >> 4;
            debug_assert_eq!(shl, 0, "lossless Nikon table must have shl == 0");
            debug_assert!(extra_len <= 14, "lossless Nikon extra_len must be <= 14");

            // Populate 8-bit Huffman fallback table.
            let huff_shift = 8 - bit_len;
            let huff_prefix = (code as usize) << huff_shift;
            let huff_fill = 1usize << huff_shift;
            for s in 0..huff_fill {
                huff8[huff_prefix | s] = (bit_len, extra_len);
            }

            // Populate 14-bit fused `u16` table whenever `bit_len + extra_len <= 14`.
            let total_bits = bit_len + extra_len;
            if total_bits <= LUT_BITS as u8 {
                assert!(
                    extra_len <= 10 && total_bits <= 14,
                    "u16 fused LUT requires extra_len <= 10 (|diff| <= 1023) and total_bits <= 14"
                );
                let shift = (LUT_BITS as u8 - total_bits) as usize;
                let fill = 1usize << shift;
                if extra_len == 0 {
                    let entry = ((total_bits as u16) << 11) | 1024u16;
                    let prefix = (code as usize) << shift;
                    for s in 0..fill {
                        fused[prefix | s] = entry;
                    }
                } else {
                    let num_extra = 1u32 << extra_len;
                    for extra in 0..num_extra {
                        let diff = extend_diff(extra, extra_len as u32);
                        debug_assert!((-1023..=1023).contains(&diff));
                        let encoded_diff = (diff + 1024) as u16;
                        debug_assert!((1..=2047).contains(&encoded_diff));
                        let entry = ((total_bits as u16) << 11) | encoded_diff;
                        let combined = ((code as usize) << extra_len) | (extra as usize);
                        let prefix = combined << shift;
                        for s in 0..fill {
                            fused[prefix | s] = entry;
                        }
                    }
                }
            }

            code += 1;
        }
        code <<= 1;
    }

    // Both table 2 (max_bits == 7) and table 5 (max_bits == 8) are complete prefix-free trees.
    debug_assert!(
        huff8
            .iter()
            .all(|&(cl, el)| (2..=8).contains(&cl) && el <= 14),
        "lossless Nikon table {table_index} must be complete"
    );

    let boxed: Box<[u16; LUT_SIZE]> = fused
        .into_boxed_slice()
        .try_into()
        .expect("fused LUT length matches LUT_SIZE");

    FastLosslessLut {
        fused: boxed,
        huff8,
    }
}

#[inline]
fn lut_12bit() -> &'static FastLosslessLut {
    LUT_12.get_or_init(|| build_lossless_lut(2))
}

#[inline]
fn lut_14bit() -> &'static FastLosslessLut {
    LUT_14.get_or_init(|| build_lossless_lut(5))
}

#[cold]
#[inline(never)]
fn refill_tail(strip: &[u8], pos: &mut usize, buf: &mut u64, bits: &mut u32) {
    while *bits <= 56 {
        let Some(&byte) = strip.get(*pos) else {
            break;
        };
        *buf |= (byte as u64) << (56 - *bits);
        *pos += 1;
        *bits += 8;
    }
}

/// Safe single-symbol decoder for the final `< 3` bytes of the compressed strip
/// (or truncated inputs), verifying exact remaining bit counts down to the last bit.
#[cold]
#[inline(never)]
fn decode_diff_checked(
    fused: &[u16; LUT_SIZE],
    huff8: &[(u8, u8); 256],
    buf: &mut u64,
    bits: &mut u32,
) -> Result<i32, FastNefError> {
    let entry = fused[(*buf >> (64 - LUT_BITS)) as usize];
    if entry != 0 {
        let total = (entry >> 11) as u32;
        if *bits < total {
            return Err(FastNefError::Fallback(
                "Nikon lossless bitstream truncated at EOF".to_string(),
            ));
        }
        *buf <<= total;
        *bits -= total;
        Ok(((entry & 0x07FF) as i32) - 1024)
    } else {
        let (code_len, extra_len) = huff8[(*buf >> 56) as usize];
        let cl = code_len as u32;
        let el = extra_len as u32;
        if cl == 0 {
            return Err(FastNefError::Fallback(
                "Nikon lossless invalid Huffman code".to_string(),
            ));
        }
        let total = cl + el;
        if *bits < total {
            return Err(FastNefError::Fallback(
                "Nikon lossless bitstream truncated at EOF".to_string(),
            ));
        }
        *buf <<= cl;
        if el == 0 {
            *bits -= cl;
            return Ok(0);
        }
        let extra = (*buf >> (64 - el)) as u32;
        *buf <<= el;
        *bits -= total;
        Ok(extend_diff(extra, el))
    }
}

type FourBinCounts = ([u64; 4], [u64; 4], [u64; 4], [u64; 4]);

#[allow(clippy::too_many_arguments)]
fn decode_rows<const COUNT_BL: bool>(
    strip: &[u8],
    width: usize,
    height: usize,
    bps: u32,
    lut: &FastLosslessLut,
    initial_predictors: [[i32; 2]; 2],
    black_level: u16,
    cancel: Option<DecodeCancel<'_>>,
) -> Result<(Vec<u16>, FourBinCounts), FastNefError> {
    let total = width
        .checked_mul(height)
        .ok_or_else(|| FastNefError::Fallback(format!("NEF dimensions overflow: {width}x{height}")))?;

    let max_val: i32 = (1i32 << bps) - 1;
    let b0 = black_level.saturating_sub(2);
    let b1 = black_level.saturating_sub(1);
    let b2 = black_level;

    let mut lt_b0 = [0u64; 4];
    let mut c_b0 = [0u64; 4];
    let mut c_b1 = [0u64; 4];
    let mut c_b2 = [0u64; 4];

    let mut pixels = vec![0u16; total];
    let fused = &*lut.fused;
    let huff8 = &lut.huff8;

    // Local-register 64-bit MSB-first bitstream state:
    // Invariant: top `bits` bits of `buf` hold valid unread data; bottom `64 - bits` bits are 0.
    // `pos < fast_limit` iff `strip.len() >= 8 && pos + 8 <= strip.len()`.
    let fast_limit = strip.len().saturating_sub(7);
    let mut pos: usize = 0;
    let mut buf: u64 = 0;
    let mut bits: u32 = 0;
    let mut p_up = initial_predictors;

    macro_rules! decode_one {
        () => {{
            if bits < MAX_SYMBOL_BITS {
                if pos < fast_limit {
                    let w = &strip[pos..pos + 8];
                    let raw = u64::from_be_bytes([w[0], w[1], w[2], w[3], w[4], w[5], w[6], w[7]]);
                    // `bits <= 21` => `added` in `40..=64` (multiple of 8); `64 - added` in `0..=24`.
                    let added = (64 - bits) & !7;
                    let mask = !0u64 << (64 - added);
                    buf |= (raw & mask) >> bits;
                    pos += (added >> 3) as usize;
                    bits += added;
                } else {
                    refill_tail(strip, &mut pos, &mut buf, &mut bits);
                }
            }
            if bits >= MAX_SYMBOL_BITS {
                let entry = fused[(buf >> (64 - LUT_BITS)) as usize];
                if entry != 0 {
                    let total_bits = (entry >> 11) as u32;
                    buf <<= total_bits;
                    bits -= total_bits;
                    ((entry & 0x07FF) as i32) - 1024
                } else {
                    let (code_len, extra_len) = huff8[(buf >> 56) as usize];
                    let cl = code_len as u32;
                    let el = extra_len as u32;
                    buf <<= cl;
                    if el == 0 {
                        bits -= cl;
                        0
                    } else {
                        let extra = (buf >> (64 - el)) as u32;
                        buf <<= el;
                        bits -= cl + el;
                        extend_diff(extra, el)
                    }
                }
            } else {
                decode_diff_checked(fused, huff8, &mut buf, &mut bits)?
            }
        }};
    }

    for (row, row_slice) in pixels.chunks_exact_mut(width).enumerate() {
        if (row & 127) == 0 && cancel.is_some_and(DecodeCancel::is_cancelled) {
            return Err(FastNefError::Cancelled);
        }

        let row_parity = row & 1;
        let row_bit = row_parity << 1;

        let mut r_lt0 = 0u64;
        let mut r_c0_0 = 0u64;
        let mut r_c1_0 = 0u64;
        let mut r_c2_0 = 0u64;
        let mut r_lt1 = 0u64;
        let mut r_c0_1 = 0u64;
        let mut r_c1_1 = 0u64;
        let mut r_c2_1 = 0u64;

        // First two columns update the vertical predictors for `row & 1`.
        let d0 = decode_one!();
        let d1 = decode_one!();
        let mut pred0 = p_up[row_parity][0].wrapping_add(d0);
        let mut pred1 = p_up[row_parity][1].wrapping_add(d1);
        p_up[row_parity] = [pred0, pred1];

        let v0 = pred0.clamp(0, max_val) as u16;
        let v1 = pred1.clamp(0, max_val) as u16;
        row_slice[0] = v0;
        row_slice[1] = v1;

        if COUNT_BL {
            if v0 <= b2 {
                if v0 < b0 {
                    r_lt0 += 1;
                } else if v0 == b0 {
                    r_c0_0 += 1;
                } else if v0 == b1 {
                    r_c1_0 += 1;
                } else {
                    r_c2_0 += 1;
                }
            }
            if v1 <= b2 {
                if v1 < b0 {
                    r_lt1 += 1;
                } else if v1 == b0 {
                    r_c0_1 += 1;
                } else if v1 == b1 {
                    r_c1_1 += 1;
                } else {
                    r_c2_1 += 1;
                }
            }
        }

        // Remaining columns: 2-pixel unrolled horizontal predictor loop.
        for pair in row_slice[2..].chunks_exact_mut(2) {
            let d0 = decode_one!();
            let d1 = decode_one!();
            pred0 = pred0.wrapping_add(d0);
            pred1 = pred1.wrapping_add(d1);

            let v0 = pred0.clamp(0, max_val) as u16;
            let v1 = pred1.clamp(0, max_val) as u16;
            pair[0] = v0;
            pair[1] = v1;

            if COUNT_BL {
                if v0 <= b2 {
                    if v0 < b0 {
                        r_lt0 += 1;
                    } else if v0 == b0 {
                        r_c0_0 += 1;
                    } else if v0 == b1 {
                        r_c1_0 += 1;
                    } else {
                        r_c2_0 += 1;
                    }
                }
                if v1 <= b2 {
                    if v1 < b0 {
                        r_lt1 += 1;
                    } else if v1 == b0 {
                        r_c0_1 += 1;
                    } else if v1 == b1 {
                        r_c1_1 += 1;
                    } else {
                        r_c2_1 += 1;
                    }
                }
            }
        }

        if COUNT_BL {
            lt_b0[row_bit] += r_lt0;
            c_b0[row_bit] += r_c0_0;
            c_b1[row_bit] += r_c1_0;
            c_b2[row_bit] += r_c2_0;
            lt_b0[row_bit | 1] += r_lt1;
            c_b0[row_bit | 1] += r_c0_1;
            c_b1[row_bit | 1] += r_c1_1;
            c_b2[row_bit | 1] += r_c2_1;
        }
    }

    Ok((pixels, (lt_b0, c_b0, c_b1, c_b2)))
}

/// Decodes a validated Nikon Lossless (`huff_select` 2 or 5, `split_row == 0`) strip directly
/// into row-major `u16` Bayer pixels, optionally computing the 4-bin Z8/Z9 black-level notch
/// histogram in the same pass.
#[allow(clippy::too_many_arguments)]
pub(crate) fn decode_strip_fast(
    strip: &[u8],
    width: usize,
    height: usize,
    bps: u32,
    huff_select: usize,
    initial_predictors: [[i32; 2]; 2],
    bl_detect_level: Option<u16>,
    cancel: Option<DecodeCancel<'_>>,
) -> Result<(Vec<u16>, Option<BlackLevelFixResult>), FastNefError> {
    if width == 0 || height == 0 || width % 2 != 0 {
        return Err(FastNefError::Fallback(format!(
            "invalid NEF dimensions {width}x{height}"
        )));
    }
    let lut = match (bps, huff_select) {
        (12, 2) => lut_12bit(),
        (14, 5) => lut_14bit(),
        _ => {
            return Err(FastNefError::Fallback(format!(
                "unsupported Nikon lossless configuration bps={bps}, huff_select={huff_select}"
            )));
        }
    };

    if cancel.is_some_and(DecodeCancel::is_cancelled) {
        return Err(FastNefError::Cancelled);
    }

    match bl_detect_level {
        Some(bl) if bl >= 2 => {
            let (pixels, (lt_b0, c_b0, c_b1, c_b2)) = decode_rows::<true>(
                strip,
                width,
                height,
                bps,
                lut,
                initial_predictors,
                bl,
                cancel,
            )?;
            let bl_res = black_level_fix::finalize_black_level_4bin(lt_b0, c_b0, c_b1, c_b2, bl);
            Ok((pixels, Some(bl_res)))
        }
        Some(_) => {
            let (pixels, _) = decode_rows::<false>(
                strip,
                width,
                height,
                bps,
                lut,
                initial_predictors,
                0,
                cancel,
            )?;
            Ok((pixels, Some(BlackLevelFixResult::default())))
        }
        None => {
            let (pixels, _) = decode_rows::<false>(
                strip,
                width,
                height,
                bps,
                lut,
                initial_predictors,
                0,
                cancel,
            )?;
            Ok((pixels, None))
        }
    }
}

/// Precomputed 14-bit fused `u32` LUT + 11-bit `huff11` fallback for Nikon Lossy tables
/// (`0`: 12-bit pre-split, `1`: 12-bit post-split, `3`: 14-bit pre-split, `4`: 14-bit post-split).
///
/// `fused` entry encoding (`u32`):
/// - `0u32` => slow path (`code_len + extra_bits > 14`)
/// - Nonzero => `((total_bits as u32) << 16) | ((diff as i16 as u16) as u32)`
///   where `total_bits ∈ [2, 14]` and `diff ∈ [-16383, +16383]` (always fits in `i16`).
struct FastLossyLut {
    fused: Box<[u32; LUT_SIZE]>,
    huff11: Box<[(u8, u8, u8); LOSSY_HUFF_SIZE]>,
}

static LUT_LOSSY_0: OnceLock<FastLossyLut> = OnceLock::new();
static LUT_LOSSY_1: OnceLock<FastLossyLut> = OnceLock::new();
static LUT_LOSSY_3: OnceLock<FastLossyLut> = OnceLock::new();
static LUT_LOSSY_4: OnceLock<FastLossyLut> = OnceLock::new();

/// Exact Nikon shifted difference sign extension matching
/// `rawler-0.8.0/src/decompressors/ljpeg/huffman.rs:223-230`.
#[inline(always)]
fn extend_diff_shifted(extra: u32, extra_bits: u32, shift: u32) -> i32 {
    let fulllen = extra_bits + shift;
    let mut diff = ((((extra as i32) << 1) + 1) << shift) >> 1;
    if (diff & (1i32 << (fulllen - 1))) == 0 {
        diff -= (1i32 << fulllen) - ((shift == 0) as i32);
    }
    diff
}

fn build_lossy_lut(table_index: usize) -> FastLossyLut {
    assert!(
        matches!(table_index, 0 | 1 | 3 | 4),
        "FastLossyLut only supports lossy tables 0, 1, 3, 4"
    );
    let tree = &NIKON_TREE[table_index];
    let code_lengths = &tree[0];
    let symbols = &tree[1];

    let mut fused = vec![0u32; LUT_SIZE];
    let mut huff11 = vec![(0u8, 0u8, 0u8); LOSSY_HUFF_SIZE];

    let mut code: u32 = 0;
    let mut sym_idx: usize = 0;

    for bit_len in 1u8..=(LOSSY_HUFF_BITS as u8) {
        let count = code_lengths[(bit_len - 1) as usize];
        for _ in 0..count {
            let symbol = symbols[sym_idx];
            sym_idx += 1;
            let fulllen = symbol & 0x0F;
            let shift = symbol >> 4;
            debug_assert!(shift <= fulllen, "Nikon lossy symbol shift > fulllen");
            let extra_bits = fulllen - shift;
            debug_assert!(fulllen <= 14, "Nikon lossy fulllen > 14");

            let huff_shift = (LOSSY_HUFF_BITS as u8) - bit_len;
            let huff_prefix = (code as usize) << huff_shift;
            let huff_fill = 1usize << huff_shift;
            for s in 0..huff_fill {
                huff11[huff_prefix | s] = (bit_len, extra_bits, shift);
            }

            let total_bits = bit_len + extra_bits;
            if total_bits <= LUT_BITS as u8 {
                let lut_shift = (LUT_BITS as u8 - total_bits) as usize;
                let fill = 1usize << lut_shift;
                if extra_bits == 0 {
                    let entry = (total_bits as u32) << 16;
                    let prefix = (code as usize) << lut_shift;
                    for s in 0..fill {
                        fused[prefix | s] = entry;
                    }
                } else {
                    let num_extra = 1u32 << extra_bits;
                    for extra in 0..num_extra {
                        let diff = extend_diff_shifted(extra, extra_bits as u32, shift as u32);
                        debug_assert!((i16::MIN as i32..=i16::MAX as i32).contains(&diff));
                        let entry = ((total_bits as u32) << 16) | ((diff as i16 as u16) as u32);
                        let combined = ((code as usize) << extra_bits) | (extra as usize);
                        let prefix = combined << lut_shift;
                        for s in 0..fill {
                            fused[prefix | s] = entry;
                        }
                    }
                }
            }

            code += 1;
        }
        code <<= 1;
    }

    debug_assert!(
        huff11
            .iter()
            .all(|&(cl, eb, sh)| (2..=11).contains(&cl) && (eb + sh) <= 14),
        "lossy Nikon table {table_index} must be complete"
    );

    let boxed_fused: Box<[u32; LUT_SIZE]> = fused
        .into_boxed_slice()
        .try_into()
        .expect("lossy fused LUT length matches LUT_SIZE");
    let boxed_huff11: Box<[(u8, u8, u8); LOSSY_HUFF_SIZE]> = huff11
        .into_boxed_slice()
        .try_into()
        .expect("lossy huff11 length matches LOSSY_HUFF_SIZE");

    FastLossyLut {
        fused: boxed_fused,
        huff11: boxed_huff11,
    }
}

#[inline]
fn lossy_lut(table_index: usize) -> Option<&'static FastLossyLut> {
    match table_index {
        0 => Some(LUT_LOSSY_0.get_or_init(|| build_lossy_lut(0))),
        1 => Some(LUT_LOSSY_1.get_or_init(|| build_lossy_lut(1))),
        3 => Some(LUT_LOSSY_3.get_or_init(|| build_lossy_lut(3))),
        4 => Some(LUT_LOSSY_4.get_or_init(|| build_lossy_lut(4))),
        _ => None,
    }
}

/// Builds `(base, delta)` pairs matching `rawler-0.8.0/src/bits.rs` `LookupTable::new`.
/// Returns `None` if the curve is empty or non-monotonic (falling back safely to `rawler`).
fn build_dither_lut(curve: &[u16]) -> Option<Vec<(u16, u16)>> {
    if curve.is_empty() {
        return None;
    }
    let mut out = Vec::with_capacity(curve.len());
    for i in 0..curve.len() {
        let center = curve[i];
        let lower = if i > 0 { curve[i - 1] } else { center };
        let upper = if i + 1 < curve.len() {
            curve[i + 1]
        } else {
            center
        };
        let delta = upper.checked_sub(lower)?;
        let base = if center == 0 {
            0
        } else {
            let sub = ((delta as u32 + 2) / 4) as u16;
            center.checked_sub(sub)?
        };
        out.push((base, delta));
    }
    Some(out)
}

#[cold]
#[inline(never)]
fn decode_lossy_diff_checked(
    fused: &[u32; LUT_SIZE],
    huff11: &[(u8, u8, u8); LOSSY_HUFF_SIZE],
    buf: &mut u64,
    bits: &mut u32,
) -> Result<i32, FastNefError> {
    let entry = fused[(*buf >> (64 - LUT_BITS)) as usize];
    if entry != 0 {
        let total = entry >> 16;
        if *bits < total {
            return Err(FastNefError::Fallback(
                "Nikon lossy bitstream truncated at EOF".to_string(),
            ));
        }
        *buf <<= total;
        *bits -= total;
        Ok((entry as i16) as i32)
    } else {
        let (code_len, extra_bits, shift) = huff11[(*buf >> (64 - LOSSY_HUFF_BITS)) as usize];
        let cl = code_len as u32;
        let eb = extra_bits as u32;
        let sh = shift as u32;
        if cl == 0 {
            return Err(FastNefError::Fallback(
                "Nikon lossy invalid Huffman code".to_string(),
            ));
        }
        let total = cl + eb;
        if *bits < total {
            return Err(FastNefError::Fallback(
                "Nikon lossy bitstream truncated at EOF".to_string(),
            ));
        }
        *buf <<= cl;
        if eb == 0 {
            *bits -= cl;
            return Ok(0);
        }
        let extra = (*buf >> (64 - eb)) as u32;
        *buf <<= eb;
        *bits -= total;
        Ok(extend_diff_shifted(extra, eb, sh))
    }
}

/// Decodes a validated Nikon Lossy Compressed (`v0 == 0x44`, `v1 ∈ {0x20, 0x40}`) strip
/// into row-major `u16` Bayer pixels, 100% bit-exact with `rawler 0.8.0`'s `NefDecoder::do_decode`.
#[allow(clippy::too_many_arguments)]
pub(crate) fn decode_lossy_strip_fast(
    strip: &[u8],
    width: usize,
    height: usize,
    real_bps: u32,
    huff_select: usize,
    split_row: usize,
    initial_predictors: [[i32; 2]; 2],
    curve: &[u16],
    cancel: Option<DecodeCancel<'_>>,
) -> Result<Vec<u16>, FastNefError> {
    if width == 0 || height == 0 || width % 2 != 0 {
        return Err(FastNefError::Fallback(format!(
            "invalid NEF dimensions {width}x{height}"
        )));
    }
    let expected_curve_len = 1usize << real_bps;
    if curve.len() != expected_curve_len {
        return Err(FastNefError::Fallback(format!(
            "Nikon lossy curve length {} != {}",
            curve.len(),
            expected_curve_len
        )));
    }
    let pre_lut = lossy_lut(huff_select).ok_or_else(|| {
        FastNefError::Fallback(format!(
            "unsupported Nikon lossy huff_select={huff_select}"
        ))
    })?;
    let post_lut = if split_row > 0 && split_row < height {
        Some(lossy_lut(huff_select + 1).ok_or_else(|| {
            FastNefError::Fallback(format!(
                "unsupported Nikon lossy post-split huff_select={}",
                huff_select + 1
            ))
        })?)
    } else {
        None
    };

    let dither_lut = build_dither_lut(curve)
        .ok_or_else(|| FastNefError::Fallback("Nikon lossy curve invalid for dithering".into()))?;

    if cancel.is_some_and(DecodeCancel::is_cancelled) {
        return Err(FastNefError::Cancelled);
    }

    let total = width
        .checked_mul(height)
        .ok_or_else(|| FastNefError::Fallback(format!("NEF dimensions overflow: {width}x{height}")))?;

    let max_idx: i32 = (1i32 << real_bps) - 1;
    let mut pixels = vec![0u16; total];

    let mut fused: &[u32; LUT_SIZE] = &*pre_lut.fused;
    let mut huff11: &[(u8, u8, u8); LOSSY_HUFF_SIZE] = &*pre_lut.huff11;

    // Seed PRNG identically to `BitPumpMSB::new(src).peek_bits(24)` (with 0-padding at EOF).
    let b0 = strip.first().copied().unwrap_or(0) as u32;
    let b1 = strip.get(1).copied().unwrap_or(0) as u32;
    let b2 = strip.get(2).copied().unwrap_or(0) as u32;
    let mut rand: u32 = (b0 << 16) | (b1 << 8) | b2;

    let fast_limit = strip.len().saturating_sub(7);
    let mut pos: usize = 0;
    let mut buf: u64 = 0;
    let mut bits: u32 = 0;
    let mut p_up = initial_predictors;

    macro_rules! decode_one_lossy {
        () => {{
            if bits < MAX_LOSSY_SYMBOL_BITS {
                if pos < fast_limit {
                    let w = &strip[pos..pos + 8];
                    let raw = u64::from_be_bytes([w[0], w[1], w[2], w[3], w[4], w[5], w[6], w[7]]);
                    // `bits <= 24` => `added` in `40..=64` (multiple of 8); `64 - added` in `0..=24`.
                    let added = (64 - bits) & !7;
                    let mask = !0u64 << (64 - added);
                    buf |= (raw & mask) >> bits;
                    pos += (added >> 3) as usize;
                    bits += added;
                } else {
                    refill_tail(strip, &mut pos, &mut buf, &mut bits);
                }
            }
            if bits >= MAX_LOSSY_SYMBOL_BITS {
                let entry = fused[(buf >> (64 - LUT_BITS)) as usize];
                if entry != 0 {
                    let total_bits = entry >> 16;
                    buf <<= total_bits;
                    bits -= total_bits;
                    (entry as i16) as i32
                } else {
                    let (code_len, extra_bits, shift) =
                        huff11[(buf >> (64 - LOSSY_HUFF_BITS)) as usize];
                    let cl = code_len as u32;
                    let eb = extra_bits as u32;
                    let sh = shift as u32;
                    buf <<= cl;
                    if eb == 0 {
                        bits -= cl;
                        0
                    } else {
                        let extra = (buf >> (64 - eb)) as u32;
                        buf <<= eb;
                        bits -= cl + eb;
                        extend_diff_shifted(extra, eb, sh)
                    }
                }
            } else {
                decode_lossy_diff_checked(fused, huff11, &mut buf, &mut bits)?
            }
        }};
    }

    macro_rules! dither_pixel {
        ($pred:expr) => {{
            let idx = $pred.clamp(0, max_idx) as usize;
            let (base, delta) = dither_lut[idx];
            let px = (base as u32) + (((delta as u32) * (rand & 2047) + 1024) >> 12);
            rand = 15700u32
                .wrapping_mul(rand & 65535)
                .wrapping_add(rand >> 16);
            px as u16
        }};
    }

    for (row, row_slice) in pixels.chunks_exact_mut(width).enumerate() {
        if (row & 127) == 0 && cancel.is_some_and(DecodeCancel::is_cancelled) {
            return Err(FastNefError::Cancelled);
        }
        if let Some(post) = post_lut {
            if row == split_row {
                fused = &*post.fused;
                huff11 = &*post.huff11;
            }
        }

        let row_parity = row & 1;

        let d0 = decode_one_lossy!();
        let d1 = decode_one_lossy!();
        let mut pred0 = p_up[row_parity][0].wrapping_add(d0);
        let mut pred1 = p_up[row_parity][1].wrapping_add(d1);
        p_up[row_parity] = [pred0, pred1];

        row_slice[0] = dither_pixel!(pred0);
        row_slice[1] = dither_pixel!(pred1);

        for pair in row_slice[2..].chunks_exact_mut(2) {
            let d0 = decode_one_lossy!();
            let d1 = decode_one_lossy!();
            pred0 = pred0.wrapping_add(d0);
            pred1 = pred1.wrapping_add(d1);

            pair[0] = dither_pixel!(pred0);
            pair[1] = dither_pixel!(pred1);
        }
    }

    Ok(pixels)
}

/// Guards against Nikon uncompressed-with-row-padding and sNEF layouts that `rawler`
/// dispatches before `compression == 34713` (matches `rawler 0.8.0` `NefDecoder::is_uncompressed`).
fn is_possibly_uncompressed_or_snef(
    width: usize,
    height: usize,
    bps: usize,
    strip_len: usize,
) -> bool {
    let Some(req_pixels) = width.checked_mul(height) else {
        return true;
    };
    if req_pixels.checked_mul(3) == Some(strip_len) {
        return true;
    }
    let Some(req_bits) = req_pixels.checked_mul(bps) else {
        return true;
    };
    let req_bytes = req_bits.div_ceil(8);
    if strip_len == (req_bits / 8) {
        return true;
    }
    if strip_len >= req_bytes {
        let total_padding = strip_len - req_bytes;
        if total_padding % height == 0 && (total_padding / height) < 16 {
            return true;
        }
    }
    false
}

/// Attempts to decode a RAW file using the fast pure-Rust Nikon Compressed (`34713`)
/// decoder (contiguous single/multi-strip lossless `v0 == 0x46` and lossy curve `v0 == 0x44`)
/// with authoritative metadata from `rawler` (`dummy = true`).
///
/// Returns:
/// - `Ok(Some(FastNefOutput))` when the file qualified and decoded cleanly.
/// - `Ok(None)` when the file is not an eligible Nikon Compressed NEF (zero `dummy` overhead on
struct NikonHeMeta {
    make: String,
    model: String,
    width: usize,
    height: usize,
    bps: usize,
    strip_offset: usize,
    strip_bytes: usize,
    wb_coeffs: [f32; 4],
    blacklevel: Option<[u16; 4]>,
    crop_area: Option<(usize, usize, usize, usize)>,
    orientation: u16,
}

/// Parses TIFF/SubIFD/MakerNote metadata for Nikon High Efficiency (13) / High Efficiency* (14) NEFs.
/// Returns `None` if the file is not a Nikon HE / HE* NEF.
fn parse_nikon_he_meta(buf: &[u8]) -> Option<NikonHeMeta> {
    let reader = TiffReader::parse(buf).ok()?;
    let (ifd0, _) = reader.read_ifd(reader.ifd0_offset).ok()?;

    let mut make: Option<String> = None;
    let mut model: Option<String> = None;
    let mut exif_ifd_off: Option<u32> = None;
    let mut sub_ifd_offs: Vec<u32> = Vec::new();
    let mut orientation: u16 = 1;

    for e in &ifd0 {
        match e.tag {
            0x010F => make = reader.entry_ascii(e),
            0x0110 => model = reader.entry_ascii(e),
            0x0112 => orientation = reader.entry_u16(e).unwrap_or(1),
            0x014A => {
                if let Some(list) = reader.entry_u32_list(e, 16) {
                    sub_ifd_offs = list;
                }
            }
            0x8769 => exif_ifd_off = reader.entry_u32(e),
            _ => {}
        }
    }

    let make = make?.trim().to_owned();
    let model = model?.trim().to_owned();
    if !make.to_ascii_uppercase().contains("NIKON") {
        return None;
    }

    let (exif_entries, _) = reader.read_ifd(exif_ifd_off?).ok()?;
    let mn_entry = exif_entries.iter().find(|e| e.tag == 0x927C)?;
    let mn_bytes = reader.entry_bytes(mn_entry)?;
    if mn_bytes.len() < 18 || &mn_bytes[0..6] != b"Nikon\0" {
        return None;
    }
    let mn_reader = TiffReader::parse(&mn_bytes[10..]).ok()?;
    let (mn_entries, _) = mn_reader.read_ifd(mn_reader.ifd0_offset).ok()?;

    let mut nef_compression: Option<u16> = None;
    let mut wb_coeffs = [1.0f32, 1.0, 1.0, f32::NAN];
    let mut blacklevel: Option<[u16; 4]> = None;
    let mut crop_area: Option<(usize, usize, usize, usize)> = None;

    for e in &mn_entries {
        match e.tag {
            0x0051 => {
                if let Some(b) = mn_reader.entry_bytes(e) {
                    if let Some(s) = b.get(10..12) {
                        nef_compression = Some(u16::from_le_bytes([s[0], s[1]]));
                    }
                }
            }
            0x0093 if nef_compression.is_none() => {
                nef_compression = mn_reader.entry_u16(e);
            }
            0x000C => {
                if let Some(rats) = mn_reader.entry_rational_list(e, 4) {
                    if rats.len() >= 2 && rats[0].1 > 0 && rats[1].1 > 0 {
                        let r = rats[0].0 as f32 / rats[0].1 as f32;
                        let b = rats[1].0 as f32 / rats[1].1 as f32;
                        wb_coeffs = [r, 1.0, b, f32::NAN];
                    }
                }
            }
            0x003D => {
                if let Some(vals) = mn_reader.entry_u16_list(e, 4) {
                    if vals.len() == 4 {
                        blacklevel = Some([vals[0], vals[1], vals[2], vals[3]]);
                    }
                }
            }
            0x0045 => {
                if let Some(vals) = mn_reader.entry_u16_list(e, 4) {
                    if vals.len() == 4 && vals[2] > 0 && vals[3] > 0 {
                        crop_area = Some((
                            usize::from(vals[0]),
                            usize::from(vals[1]),
                            usize::from(vals[2]),
                            usize::from(vals[3]),
                        ));
                    }
                }
            }
            _ => {}
        }
    }

    if !matches!(nef_compression, Some(13 | 14)) {
        return None;
    }

    // Locate the full-resolution compressed RAW SubIFD (Compression == 34713, non-zero strip).
    for sub_off in sub_ifd_offs {
        let Ok((entries, _)) = reader.read_ifd(sub_off) else {
            continue;
        };
        let mut width = 0usize;
        let mut height = 0usize;
        let mut bps = 0usize;
        let mut compression = 0u16;
        let mut strip_offset = 0usize;
        let mut strip_bytes = 0usize;
        let mut has_cfa = false;
        let mut subfile_type: Option<u32> = None;

        for e in &entries {
            match e.tag {
                0x00FE => subfile_type = reader.entry_u32(e),
                0x0100 => width = reader.entry_u32(e).unwrap_or(0) as usize,
                0x0101 => height = reader.entry_u32(e).unwrap_or(0) as usize,
                0x0102 => bps = reader.entry_u16(e).unwrap_or(0) as usize,
                0x0103 => compression = reader.entry_u16(e).unwrap_or(0),
                0x0111 => strip_offset = reader.entry_u32(e).unwrap_or(0) as usize,
                0x0117 => strip_bytes = reader.entry_u32(e).unwrap_or(0) as usize,
                0x828E => has_cfa = true,
                _ => {}
            }
        }

        if compression == 34_713
            && (has_cfa || subfile_type == Some(0))
            && width >= 64
            && height >= 8
            && bps == 14
            && strip_offset > 0
            && strip_bytes >= 256
        {
            return Some(NikonHeMeta {
                make,
                model,
                width,
                height,
                bps,
                strip_offset,
                strip_bytes,
                wb_coeffs,
                blacklevel,
                crop_area,
                orientation,
            });
        }
    }

    None
}

fn try_decode_nikon_he(
    rawfile: &RawSource,
    detect_bl_fix: bool,
    cancel: Option<DecodeCancel<'_>>,
) -> Result<Option<FastNefOutput>, FastNefError> {
    let Some(meta) = parse_nikon_he_meta(rawfile.buf()) else {
        return Ok(None);
    };

    if cancel.is_some_and(DecodeCancel::is_cancelled) {
        return Err(FastNefError::Cancelled);
    }

    let strip_end = meta
        .strip_offset
        .checked_add(meta.strip_bytes)
        .ok_or_else(|| FastNefError::Fallback("Nikon HE strip offset overflow".into()))?;
    let strip = rawfile
        .buf()
        .get(meta.strip_offset..strip_end)
        .ok_or_else(|| FastNefError::Fallback("Nikon HE strip out of bounds".into()))?;

    let pixels =
        nikon_he::decode_nikon_he_strip(strip, meta.width, meta.height, cancel).map_err(
            |e| match e {
                NikonHeError::Cancelled => FastNefError::Cancelled,
                NikonHeError::Invalid(msg) => FastNefError::Fallback(msg),
            },
        )?;

    static RAW_LOADER: OnceLock<rawler::RawLoader> = OnceLock::new();
    let loader = RAW_LOADER.get_or_init(rawler::RawLoader::new);
    let cameras = loader.get_cameras();
    let mode_key = format!("{}bit", meta.bps);
    let camera = cameras
        .get(&(meta.make.clone(), meta.model.clone(), mode_key))
        .or_else(|| cameras.get(&(meta.make.clone(), meta.model.clone(), String::new())))
        .cloned()
        .ok_or_else(|| {
            FastNefError::Fallback(format!(
                "Nikon HE camera not in rawler DB: {} {}",
                meta.make, meta.model
            ))
        })?;

    let blacklevel = meta.blacklevel.map(|bl| {
        rawler::rawimage::BlackLevel::new(&bl, camera.cfa.width, camera.cfa.height, 1)
    });
    let photometric = rawler::rawimage::RawPhotometricInterpretation::Cfa(
        rawler::rawimage::CFAConfig::new_from_camera(&camera),
    );
    let dummy_pix = rawler::pixarray::PixU16::new_uninit(meta.width, meta.height);
    let mut raw_image = rawler::RawImage::new(
        camera,
        dummy_pix,
        1,
        meta.wb_coeffs,
        photometric,
        blacklevel,
        None,
        true,
    );
    raw_image.orientation = rawler::Orientation::from_u16(meta.orientation);
    if let Some((x, y, w, h)) = meta.crop_area {
        raw_image.crop_area = Some(rawler::imgop::Rect::new(
            rawler::imgop::Point::new(x, y),
            rawler::imgop::Dim2::new(w, h),
        ));
    }

    crate::decode::recompute_black_level_from_areas(&mut raw_image, &pixels);

    let bl_fix = if detect_bl_fix
        && quirks::quirks_for(&raw_image.camera.clean_make, &raw_image.camera.clean_model)
            .black_level_notch_fix
    {
        let layout = detect_bayer_layout(&raw_image.camera.cfa).map_err(FastNefError::Fallback)?;
        let black_opt = (!raw_image.blacklevel.levels.is_empty())
            .then(|| raw_image.blacklevel.as_bayer_array());
        let bl = black_level_fix::green_black_level_or_default(black_opt, layout.g1, layout.g2);
        Some(black_level_fix::detect_black_level_4bin(
            &pixels,
            meta.width,
            meta.height,
            bl,
        ))
    } else {
        None
    };

    Ok(Some(FastNefOutput {
        raw_image,
        pixels,
        bl_fix,
    }))
}

///   non-Nikon, HE/HE*, encrypted, uncompressed, or non-contiguous multi-strip files); caller
///   should use `rawler`.
/// - `Err(FastNefError::Fallback(_))` on unexpected error; caller should fall back to `rawler`.
/// - `Err(FastNefError::Cancelled)` if cancelled via `cancel`; caller should abort immediately.
pub fn try_decode_nikon_lossless(
    rawfile: &RawSource,
    decoder: &dyn Decoder,
    detect_bl_fix: bool,
    cancel: Option<DecodeCancel<'_>>,
) -> Result<Option<FastNefOutput>, FastNefError> {
    if cancel.is_some_and(DecodeCancel::is_cancelled) {
        return Err(FastNefError::Cancelled);
    }

    // Fast read-only TIFF / SubIFD / MakerNote gate (~10 µs). Non-Nikon and ineligible files
    // bail out here without invoking `decoder.raw_image(..., true)` at all.
    let Some(info) = nef_writer::parse_nef_fast_decode_info(rawfile.buf()) else {
        return try_decode_nikon_he(rawfile, detect_bl_fix, cancel);
    };

    if is_possibly_uncompressed_or_snef(
        info.width,
        info.height,
        info.bps as usize,
        info.raw_strip_length,
    ) || is_possibly_uncompressed_or_snef(
        info.width,
        info.height,
        info.bps as usize,
        info.first_strip_length,
    ) {
        return Ok(None);
    }

    // Obtain authoritative camera/WB/black/white/crop/CFA/color-matrix metadata without decoding.
    let mut raw_image = decoder
        .raw_image(rawfile, &RawDecodeParams::default(), true)
        .map_err(|e| FastNefError::Fallback(format!("rawler dummy metadata failed: {e}")))?;

    if raw_image.cpp != 1
        || raw_image.width == 0
        || raw_image.height == 0
        || raw_image.width % 2 != 0
        || info.width != raw_image.width
        || info.height != raw_image.height
        || raw_image.camera.model == "NIKON D100"
        || raw_image.camera.find_hint("coolpixsplit")
        || raw_image.camera.find_hint("msb32")
        || raw_image.camera.find_hint("unpacked")
    {
        return Ok(None);
    }

    if cancel.is_some_and(DecodeCancel::is_cancelled) {
        return Err(FastNefError::Cancelled);
    }

    let bl_detect_level = if detect_bl_fix
        && quirks::quirks_for(&raw_image.camera.clean_make, &raw_image.camera.clean_model)
            .black_level_notch_fix
    {
        let layout = detect_bayer_layout(&raw_image.camera.cfa).map_err(FastNefError::Fallback)?;
        let black_opt = (!raw_image.blacklevel.levels.is_empty())
            .then(|| raw_image.blacklevel.as_bayer_array());
        Some(black_level_fix::green_black_level_or_default(
            black_opt, layout.g1, layout.g2,
        ))
    } else {
        None
    };

    let strip_end = info
        .raw_strip_offset
        .checked_add(info.raw_strip_length)
        .ok_or_else(|| FastNefError::Fallback("NEF strip offset overflow".to_string()))?;
    let strip = rawfile
        .buf()
        .get(info.raw_strip_offset..strip_end)
        .ok_or_else(|| FastNefError::Fallback("NEF strip out of bounds".to_string()))?;

    let (pixels, bl_fix) = match info.mode {
        NefFastMode::Lossless => decode_strip_fast(
            strip,
            info.width,
            info.height,
            info.bps,
            info.huff_select,
            info.initial_predictors,
            bl_detect_level,
            cancel,
        )?,
        NefFastMode::LossyCurve {
            real_bps,
            split_row,
            curve,
        } => {
            let pixels = decode_lossy_strip_fast(
                strip,
                info.width,
                info.height,
                real_bps,
                info.huff_select,
                split_row,
                info.initial_predictors,
                &curve,
                cancel,
            )?;
            let bl_fix = bl_detect_level.map(|bl| {
                black_level_fix::detect_black_level_4bin(&pixels, info.width, info.height, bl)
            });
            (pixels, bl_fix)
        }
    };

    crate::decode::recompute_black_level_from_areas(&mut raw_image, &pixels);

    Ok(Some(FastNefOutput {
        raw_image,
        pixels,
        bl_fix,
    }))
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::path::Path;
    use std::time::Instant;

    use rawler::RawImageData;

    /// Exact replica of `rawler 0.8.0`'s `LookupTable::dither` on an identity table `[0..1<<bps]`.
    /// Used solely in tests to prove mathematically that `fast_nef`'s Huffman + predictor
    /// output has zero discrepancy from `rawler 0.8.0` (differing only by `rawler`'s upstream
    /// identity-curve dithering bug).
    fn apply_rawler_identity_dither(pixels: &[u16], strip: &[u8], bps: u32) -> Vec<u16> {
        let max_idx = (1u16 << bps) - 1;
        let mut rand = ((strip[0] as u32) << 16) | ((strip[1] as u32) << 8) | (strip[2] as u32);
        let mut out = Vec::with_capacity(pixels.len());
        for &v in pixels {
            let (base, delta) = if v == 0 {
                (0u32, 1u32)
            } else if v == max_idx {
                (max_idx as u32, 1u32)
            } else {
                ((v - 1) as u32, 2u32)
            };
            let px = base + ((delta * (rand & 2047) + 1024) >> 12);
            rand = 15700u32
                .wrapping_mul(rand & 65535)
                .wrapping_add(rand >> 16);
            out.push(px as u16);
        }
        out
    }

    #[test]
    fn fused_lut_matches_reference_huff_table_all_symbols() {
        // Verify exact 32 KiB L1D-resident table size.
        assert_eq!(std::mem::size_of::<[u16; LUT_SIZE]>(), 32_768);

        for &(bps, huff_select, lut) in &[
            (12u32, 2usize, lut_12bit()),
            (14u32, 5usize, lut_14bit()),
        ] {
            for &entry in lut.fused.iter() {
                if entry != 0 {
                    let total = (entry >> 11) as u32;
                    let diff = ((entry & 0x07FF) as i32) - 1024;
                    assert!((2..=14).contains(&total));
                    assert!((-1023..=1023).contains(&diff));
                }
            }
            for &(cl, el) in lut.huff8.iter() {
                assert!((2..=8).contains(&cl));
                assert!(el as u32 <= bps);
            }

            let max_val = (1u16 << bps) - 1;
            let initial_predictors = [[1008, 1008], [1008, 1008]];

            // Exercise every magnitude category: diff == 0, len 1..=10 (fused 14-bit LUT,
            // including ±1023 boundary), len 11..=bps (inline slow path, including ±1024 and
            // ±max_val), plus tiny frames (< 8 bytes) exercising the exact bit-level tail path.
            for &(width, height) in &[(2usize, 2usize), (4, 3), (6, 5), (64, 32)] {
                let mut pixels = vec![0u16; width * height];
                let mut prev = [1008i32, 1008i32];
                let mut stress_diffs: Vec<i32> = vec![0, 1, -1, 2, -2, 3, -3, 7, -7, 15, -15];
                for shift in 4..bps {
                    let lo = 1i32 << (shift - 1);
                    let hi = (1i32 << shift) - 1;
                    stress_diffs.push(lo);
                    stress_diffs.push(-lo);
                    stress_diffs.push(hi);
                    stress_diffs.push(-hi);
                }
                stress_diffs.push(max_val as i32);
                stress_diffs.push(-(max_val as i32));

                let mut step = 0usize;
                for row in 0..height {
                    for col in 0..width {
                        let parity = col & 1;
                        let px = if step < stress_diffs.len() {
                            let d = stress_diffs[step];
                            step += 1;
                            if d == max_val as i32 {
                                max_val
                            } else if d == -(max_val as i32) {
                                0
                            } else {
                                (prev[parity] + d).clamp(0, max_val as i32) as u16
                            }
                        } else if (row + col) % 7 == 0 {
                            1006 + ((row * 3 + col) % 4) as u16
                        } else {
                            ((row * 257 + col * 131 + step * 17) % (max_val as usize + 1)) as u16
                        };
                        prev[parity] = px as i32;
                        pixels[row * width + col] = px;
                    }
                }

                // Exact ±max_val transitions between adjacent same-color columns.
                if width >= 4 && height >= 2 {
                    pixels[0] = 0;
                    pixels[1] = max_val;
                    pixels[2] = max_val; // diff = +max_val (slow path max)
                    pixels[3] = 0; // diff = -max_val (slow path min)
                    pixels[width] = max_val;
                    pixels[width + 1] = 0;
                    pixels[width + 2] = 0;
                    pixels[width + 3] = max_val;
                }

                let encoded = nef_writer::nikon_lossless::encode(
                    &pixels,
                    width,
                    height,
                    bps,
                    huff_select,
                    initial_predictors,
                    0,
                )
                .expect("reference encode");

                let ref_dec = nef_writer::nikon_lossless::decode(
                    &encoded,
                    width,
                    height,
                    bps,
                    huff_select,
                    initial_predictors,
                    0,
                )
                .expect("reference decode");
                assert_eq!(ref_dec.pixels, pixels);

                let (fast_no_bl, bl_none) = decode_strip_fast(
                    &encoded,
                    width,
                    height,
                    bps,
                    huff_select,
                    initial_predictors,
                    None,
                    None,
                )
                .expect("fast decode without BL");
                assert_eq!(fast_no_bl, ref_dec.pixels);
                assert!(bl_none.is_none());

                let bl_level = 1008u16.min(max_val);
                let (fast_with_bl, bl_some) = decode_strip_fast(
                    &encoded,
                    width,
                    height,
                    bps,
                    huff_select,
                    initial_predictors,
                    Some(bl_level),
                    None,
                )
                .expect("fast decode with BL");
                assert_eq!(fast_with_bl, ref_dec.pixels);
                let expected_bl =
                    black_level_fix::detect_black_level_4bin(&pixels, width, height, bl_level);
                assert_eq!(bl_some, Some(expected_bl));

                // Truncated and empty strips must fail cleanly with Fallback (no panic).
                let err_empty = decode_strip_fast(
                    &[],
                    width,
                    height,
                    bps,
                    huff_select,
                    initial_predictors,
                    None,
                    None,
                )
                .unwrap_err();
                assert!(matches!(err_empty, FastNefError::Fallback(_)));

                if encoded.len() > 1 {
                    let err_trunc = decode_strip_fast(
                        &encoded[..encoded.len() - 1],
                        width,
                        height,
                        bps,
                        huff_select,
                        initial_predictors,
                        None,
                        None,
                    )
                    .unwrap_err();
                    assert!(matches!(err_trunc, FastNefError::Fallback(_)));
                }
            }
        }
    }

    #[test]
    fn fast_nef_bit_exact_on_z8_samples() {
        let sample_dir = Path::new("/mnt/e/rawpicker/sample_raw");
        if !sample_dir.is_dir() {
            return;
        }

        for name in ["_BWD1286.NEF", "_UMA1196.NEF", "_UMA2708.NEF"] {
            let path = sample_dir.join(name);
            if !path.is_file() {
                continue;
            }
            let rawfile = crate::decode::open_raw_source(&path).expect("open Z8 NEF");
            let decoder = rawler::get_decoder(&rawfile).expect("get rawler decoder");

            let t_rawler = Instant::now();
            let rawler_img = decoder
                .raw_image(&rawfile, &RawDecodeParams::default(), false)
                .expect("rawler full decode");
            let rawler_ms = t_rawler.elapsed().as_secs_f64() * 1000.0;
            let rawler_pixels = match rawler_img.data {
                RawImageData::Integer(buf) => buf,
                RawImageData::Float(_) => panic!("expected integer RAW pixels"),
            };

            let t_fast_total = Instant::now();
            let fast_out = try_decode_nikon_lossless(&rawfile, decoder.as_ref(), true, None)
                .expect("fast_nef decode error")
                .expect("expected Z8 NEF to hit fast_nef");
            let fast_total_ms = t_fast_total.elapsed().as_secs_f64() * 1000.0;

            assert_eq!(fast_out.raw_image.width, 8280);
            assert_eq!(fast_out.raw_image.height, 5520);
            assert_eq!(fast_out.pixels.len(), 45_705_600);

            // Split timing breakdown: rawler `dummy = true` metadata vs pure-Rust `decode_rows`.
            let info = nef_writer::parse_nef_fast_decode_info(rawfile.buf())
                .expect("parse Z8 NEF info");
            let strip = &rawfile.buf()
                [info.raw_strip_offset..info.raw_strip_offset + info.raw_strip_length];

            let t_meta = Instant::now();
            let _dummy_meta = decoder
                .raw_image(&rawfile, &RawDecodeParams::default(), true)
                .expect("rawler dummy metadata");
            let dummy_meta_ms = t_meta.elapsed().as_secs_f64() * 1000.0;

            let layout = detect_bayer_layout(&fast_out.raw_image.camera.cfa).expect("bayer layout");
            let black_opt = (!fast_out.raw_image.blacklevel.levels.is_empty())
                .then(|| fast_out.raw_image.blacklevel.as_bayer_array());
            let black_level =
                black_level_fix::green_black_level_or_default(black_opt, layout.g1, layout.g2);

            let t_decode = Instant::now();
            let (timed_pixels, timed_bl) = decode_strip_fast(
                strip,
                info.width,
                info.height,
                info.bps,
                info.huff_select,
                info.initial_predictors,
                Some(black_level),
                None,
            )
            .expect("timed decode_strip_fast");
            let decode_rows_ms = t_decode.elapsed().as_secs_f64() * 1000.0;
            assert_eq!(timed_pixels, fast_out.pixels);
            assert_eq!(timed_bl, fast_out.bl_fix);

            // Proof 1: 100% bit-exact vs true lossless reference decoder (nef_writer::nikon_lossless).
            let ref_dec = nef_writer::nikon_lossless::decode(
                strip,
                info.width,
                info.height,
                info.bps,
                info.huff_select,
                info.initial_predictors,
                0,
            )
            .expect("reference lossless decode");
            assert_eq!(
                fast_out.pixels, ref_dec.pixels,
                "{name}: fast_nef pixels diverged from reference lossless decoder"
            );

            // Proof 2: Applying rawler 0.8.0's exact identity-curve LookupTable::dither reproduces
            // rawler's full decode 100% bit-exact (proving zero Huffman/predictor discrepancy).
            let dithered = apply_rawler_identity_dither(&fast_out.pixels, strip, info.bps);
            assert_eq!(
                dithered, rawler_pixels,
                "{name}: dithered fast_nef pixels diverged from rawler full decode"
            );

            // Proof 3: Fused 4-bin BlackLevelFixResult matches standalone detect_black_level_4bin.
            let expected_bl = black_level_fix::detect_black_level_4bin(
                &fast_out.pixels,
                fast_out.raw_image.width,
                fast_out.raw_image.height,
                black_level,
            );
            assert_eq!(
                fast_out.bl_fix,
                Some(expected_bl.clone()),
                "{name}: fused 4-bin BL-Fix diverged from detect_black_level_4bin"
            );

            eprintln!(
                "[fast_nef benchmark] {name}: rawler={rawler_ms:.1} ms, fast_nef_total={fast_total_ms:.1} ms (dummy_meta={dummy_meta_ms:.1} ms + decode_rows={decode_rows_ms:.1} ms), speedup={:.2}x (decode_only={:.2}x), bl_fix_applied={} (fixed={} px)",
                rawler_ms / fast_total_ms.max(0.001),
                rawler_ms / decode_rows_ms.max(0.001),
                expected_bl.applied,
                expected_bl.pixels_fixed,
            );
        }
    }

    #[test]
    fn fast_nef_cancellation_aborts_mid_decode() {
        let width = 64usize;
        let height = 256usize;
        let bps = 14u32;
        let huff_select = 5usize;
        let initial_predictors = [[1008, 1008], [1008, 1008]];
        let pixels: Vec<u16> = (0..(width * height))
            .map(|i| 1008 + ((i * 31) % 2048) as u16)
            .collect();
        let encoded = nef_writer::nikon_lossless::encode(
            &pixels,
            width,
            height,
            bps,
            huff_select,
            initial_predictors,
            0,
        )
        .expect("encode synthetic strip");

        // Matching generation succeeds cleanly.
        let active_gen = AtomicU64::new(7);
        let active = DecodeCancel {
            current_gen: &active_gen,
            expected_gen: 7,
        };
        let (decoded, _) = decode_strip_fast(
            &encoded,
            width,
            height,
            bps,
            huff_select,
            initial_predictors,
            Some(1008),
            Some(active),
        )
        .expect("active decode must succeed");
        assert_eq!(decoded, pixels);

        // Stale generation returns Cancelled immediately without Fallback.
        active_gen.store(8, Ordering::Release);
        let stale = DecodeCancel {
            current_gen: &active_gen,
            expected_gen: 7,
        };
        let err = decode_strip_fast(
            &encoded,
            width,
            height,
            bps,
            huff_select,
            initial_predictors,
            Some(1008),
            Some(stale),
        )
        .unwrap_err();
        assert_eq!(err, FastNefError::Cancelled);

        // Also verify row-checkpoint cancellation path inside `decode_rows` directly.
        let err_rows = decode_rows::<true>(
            &encoded,
            width,
            height,
            bps,
            lut_14bit(),
            initial_predictors,
            1008,
            Some(stale),
        )
        .unwrap_err();
        assert_eq!(err_rows, FastNefError::Cancelled);
    }

    #[test]
    fn fast_nef_falls_back_on_non_lossless_or_non_nef() {
        // Invalid / non-TIFF / JPEG data cleanly returns None without error or panic.
        assert!(nef_writer::parse_nef_fast_decode_info(&[]).is_none());
        assert!(nef_writer::parse_nef_fast_decode_info(b"not a tiff file").is_none());
        assert!(
            nef_writer::parse_nef_fast_decode_info(&[0xFF, 0xD8, 0xFF, 0xE0, 0, 0, 0, 0]).is_none()
        );
        assert!(nef_writer::parse_nef_fast_decode_info(b"II\x2A\x00\x08\x00\x00\x00").is_none());

        // Real non-Nikon RAW files (Canon CR2, Sony ARW, Olympus ORF) must return Ok(None).
        let sample_dir = Path::new("/mnt/e/rawpicker/sample_raw");
        if !sample_dir.is_dir() {
            return;
        }
        for name in [
            "5F1A6868.CR2",
            "DSC01381.ARW",
            "DSC09047.ARW",
            "PB090191.ORF",
        ] {
            let path = sample_dir.join(name);
            if !path.is_file() {
                continue;
            }
            let rawfile = crate::decode::open_raw_source(&path).expect("open non-Nikon sample");
            assert!(
                nef_writer::parse_nef_fast_decode_info(rawfile.buf()).is_none(),
                "{name} must not match Nikon lossless fast gate"
            );
            let decoder = rawler::get_decoder(&rawfile).expect("get rawler decoder");
            let res = try_decode_nikon_lossless(&rawfile, decoder.as_ref(), true, None)
                .expect("non-Nikon sample must not error in fast_nef");
            assert!(
                res.is_none(),
                "{name} must return Ok(None) for seamless rawler fallback"
            );
        }
    }

    fn push_le_ifd_entry(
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

    /// Builds a valid synthetic `NIKON Z 7` NEF file parseable by both `rawler::get_decoder`
    /// and `nef_writer::parse_nef_fast_decode_info`. Supports single-strip, contiguous
    /// multi-strip, and gapped multi-strip layouts.
    fn build_synthetic_z7_nef(
        width: usize,
        height: usize,
        bps: u32,
        rows_per_strip: usize,
        strip_chunks: &[&[u8]],
        gap_between_strips: usize,
        meta_bytes: &[u8],
    ) -> Vec<u8> {
        let make = b"NIKON CORPORATION\0";
        let model = b"NIKON Z 7\0";

        let ifd0_off: u32 = 8;
        let make_off: u32 = ifd0_off + 2 + 4 * 12 + 4; // 62
        let model_off: u32 = make_off + make.len() as u32; // 80
        let subifd_off: u32 = model_off + model.len() as u32; // 90
        let n_strips = strip_chunks.len();
        let after_subifd: u32 = subifd_off + 2 + 9 * 12 + 4; // 204
        let strip_offsets_arr_off = after_subifd;
        let strip_counts_arr_off = if n_strips > 1 {
            strip_offsets_arr_off + (n_strips as u32) * 4
        } else {
            after_subifd
        };
        let exif_ifd_off = if n_strips > 1 {
            strip_counts_arr_off + (n_strips as u32) * 4
        } else {
            after_subifd
        };
        let makernote_off: u32 = exif_ifd_off + 2 + 12 + 4;
        let nikon_ifd_rel: u32 = 8;
        let nefmeta_rel: u32 = 8 + 2 + 12 + 4; // 26
        let makernote_size: u32 = 10 + nefmeta_rel + meta_bytes.len() as u32;
        let raw_start: u32 = makernote_off + makernote_size;

        let mut offsets_u32 = Vec::with_capacity(n_strips);
        let mut counts_u32 = Vec::with_capacity(n_strips);
        let mut cur = raw_start;
        for (idx, ch) in strip_chunks.iter().enumerate() {
            if idx > 0 {
                cur += gap_between_strips as u32;
            }
            offsets_u32.push(cur);
            counts_u32.push(ch.len() as u32);
            cur += ch.len() as u32;
        }

        let mut buf = Vec::with_capacity(cur as usize);

        // TIFF header (LE)
        buf.extend_from_slice(b"II");
        buf.extend_from_slice(&0x002Au16.to_le_bytes());
        buf.extend_from_slice(&ifd0_off.to_le_bytes());
        assert_eq!(buf.len(), ifd0_off as usize);

        // IFD0: Make, Model, SubIFDs, ExifIFD
        buf.extend_from_slice(&4u16.to_le_bytes());
        push_le_ifd_entry(&mut buf, 0x010F, 2, make.len() as u32, make_off);
        push_le_ifd_entry(&mut buf, 0x0110, 2, model.len() as u32, model_off);
        push_le_ifd_entry(&mut buf, 0x014A, 4, 1, subifd_off);
        push_le_ifd_entry(&mut buf, 0x8769, 4, 1, exif_ifd_off);
        buf.extend_from_slice(&0u32.to_le_bytes());
        assert_eq!(buf.len(), make_off as usize);

        buf.extend_from_slice(make);
        assert_eq!(buf.len(), model_off as usize);
        buf.extend_from_slice(model);
        assert_eq!(buf.len(), subifd_off as usize);

        // SubIFD (9 entries in ascending tag order)
        let strip_off_val = if n_strips == 1 {
            offsets_u32[0]
        } else {
            strip_offsets_arr_off
        };
        let strip_cnt_val = if n_strips == 1 {
            counts_u32[0]
        } else {
            strip_counts_arr_off
        };
        buf.extend_from_slice(&9u16.to_le_bytes());
        push_le_ifd_entry(&mut buf, 0x00FE, 4, 1, 0); // NewSubfileType = 0
        push_le_ifd_entry(&mut buf, 0x0100, 4, 1, width as u32);
        push_le_ifd_entry(&mut buf, 0x0101, 4, 1, height as u32);
        push_le_ifd_entry(&mut buf, 0x0102, 3, 1, bps);
        push_le_ifd_entry(&mut buf, 0x0103, 3, 1, 34713); // Nikon Lossless/Lossy Compressed
        push_le_ifd_entry(&mut buf, 0x0111, 4, n_strips as u32, strip_off_val);
        push_le_ifd_entry(&mut buf, 0x0116, 4, 1, rows_per_strip as u32);
        push_le_ifd_entry(&mut buf, 0x0117, 4, n_strips as u32, strip_cnt_val);
        // CFAPattern: RGGB = [0, 1, 1, 2] inline in 4 bytes
        push_le_ifd_entry(
            &mut buf,
            0x828E,
            1,
            4,
            u32::from_le_bytes([0, 1, 1, 2]),
        );
        buf.extend_from_slice(&0u32.to_le_bytes());
        assert_eq!(buf.len(), after_subifd as usize);

        if n_strips > 1 {
            for &o in &offsets_u32 {
                buf.extend_from_slice(&o.to_le_bytes());
            }
            for &c in &counts_u32 {
                buf.extend_from_slice(&c.to_le_bytes());
            }
        }
        assert_eq!(buf.len(), exif_ifd_off as usize);

        // ExifIFD
        buf.extend_from_slice(&1u16.to_le_bytes());
        push_le_ifd_entry(&mut buf, 0x927C, 7, makernote_size, makernote_off);
        buf.extend_from_slice(&0u32.to_le_bytes());
        assert_eq!(buf.len(), makernote_off as usize);

        // Nikon MakerNote
        buf.extend_from_slice(b"Nikon\0\x02\x10\0\0");
        buf.extend_from_slice(b"II");
        buf.extend_from_slice(&0x002Au16.to_le_bytes());
        buf.extend_from_slice(&nikon_ifd_rel.to_le_bytes());
        buf.extend_from_slice(&1u16.to_le_bytes());
        push_le_ifd_entry(&mut buf, 0x0096, 7, meta_bytes.len() as u32, nefmeta_rel);
        buf.extend_from_slice(&0u32.to_le_bytes());
        buf.extend_from_slice(meta_bytes);
        assert_eq!(buf.len(), raw_start as usize);

        for (idx, ch) in strip_chunks.iter().enumerate() {
            if idx > 0 {
                buf.resize(buf.len() + gap_between_strips, 0xAA);
            }
            buf.extend_from_slice(ch);
        }
        buf
    }

    #[test]
    fn multi_strip_lossless_nef_matches_rawler_and_rejects_gaps() {
        let width = 64usize;
        let height = 64usize;
        let bps = 14u32;
        let huff_select = 5usize;
        let initial_predictors = [[1008, 1020], [1004, 1016]];

        let mut pixels = vec![0u16; width * height];
        for r in 0..height {
            for c in 0..width {
                pixels[r * width + c] =
                    (1008 + ((r * 5 + c * 3) % 256) + ((r ^ c) & 15)) as u16;
            }
        }

        let encoded = nef_writer::nikon_lossless::encode(
            &pixels,
            width,
            height,
            bps,
            huff_select,
            initial_predictors,
            0,
        )
        .expect("encode lossless strip");
        // Verify compressed strip stays well below uncompressed threshold.
        assert!(encoded.len() < width * height * (bps as usize) / 8);

        // Split the single contiguous compressed bitstream across 4 contiguous strips.
        let s1 = encoded.len() / 4;
        let s2 = encoded.len() / 2;
        let s3 = (encoded.len() * 3) / 4;
        let chunks: [&[u8]; 4] = [
            &encoded[..s1],
            &encoded[s1..s2],
            &encoded[s2..s3],
            &encoded[s3..],
        ];

        let mut meta = Vec::with_capacity(12);
        meta.push(0x46);
        meta.push(0x00);
        meta.extend_from_slice(&(initial_predictors[0][0] as u16).to_le_bytes());
        meta.extend_from_slice(&(initial_predictors[1][0] as u16).to_le_bytes());
        meta.extend_from_slice(&(initial_predictors[0][1] as u16).to_le_bytes());
        meta.extend_from_slice(&(initial_predictors[1][1] as u16).to_le_bytes());
        // `rawler` unconditionally reads `csize: u16` at offset 10 even for `v0 == 0x46`.
        meta.extend_from_slice(&0u16.to_le_bytes());

        // 1. Contiguous multi-strip NEF must hit fast_nef and decode bit-exact.
        let nef_bytes = build_synthetic_z7_nef(width, height, bps, height / 4, &chunks, 0, &meta);
        let info = nef_writer::parse_nef_fast_decode_info(&nef_bytes)
            .expect("contiguous multi-strip NEF must qualify for fast_nef");
        assert_eq!(info.raw_strip_length, encoded.len());
        assert_eq!(info.mode, NefFastMode::Lossless);

        let rawfile = RawSource::new_from_slice(&nef_bytes);
        let decoder = rawler::get_decoder(&rawfile).expect("rawler get_decoder on synthetic NEF");
        let fast_out = try_decode_nikon_lossless(&rawfile, decoder.as_ref(), false, None)
            .expect("fast_nef multi-strip decode")
            .expect("expected multi-strip NEF to hit fast_nef");
        assert_eq!(fast_out.pixels, pixels);

        let rawler_img = decoder
            .raw_image(&rawfile, &RawDecodeParams::default(), false)
            .expect("rawler multi-strip full decode");
        let rawler_pixels = match rawler_img.data {
            RawImageData::Integer(v) => v,
            RawImageData::Float(_) => panic!("expected integer pixels"),
        };
        let dithered = apply_rawler_identity_dither(&fast_out.pixels, &encoded, bps);
        assert_eq!(dithered, rawler_pixels);

        // 2. Non-contiguous multi-strip (4-byte gap) must cleanly return None.
        let gapped = build_synthetic_z7_nef(width, height, bps, height / 4, &chunks, 4, &meta);
        assert!(
            nef_writer::parse_nef_fast_decode_info(&gapped).is_none(),
            "non-contiguous multi-strip NEF must fall back"
        );

        // 3. nef_writer's strict single-strip export gate must still reject multi-strip NEF.
        assert!(
            nef_writer::build_fixed_nef_bytes(&nef_bytes, 1008, true).is_err(),
            "nef_writer export path must remain single-strip only"
        );
    }

    struct MsbBitWriter {
        bytes: Vec<u8>,
        cur: u8,
        used: u8,
    }

    impl MsbBitWriter {
        fn new() -> Self {
            Self {
                bytes: Vec::new(),
                cur: 0,
                used: 0,
            }
        }

        fn write_bits(&mut self, val: u32, nbits: u8) {
            for i in (0..nbits).rev() {
                let bit = ((val >> i) & 1) as u8;
                self.cur = (self.cur << 1) | bit;
                self.used += 1;
                if self.used == 8 {
                    self.bytes.push(self.cur);
                    self.cur = 0;
                    self.used = 0;
                }
            }
        }

        fn finish(mut self) -> Vec<u8> {
            if self.used > 0 {
                self.cur <<= 8 - self.used;
                self.bytes.push(self.cur);
            }
            self.bytes
        }
    }

    /// Builds canonical `(code, code_len, extra_bits, shift)` entries for `NIKON_TREE[table_idx]`.
    fn lossy_table_codes(table_idx: usize) -> Vec<(u32, u8, u8, u8)> {
        let tree = &NIKON_TREE[table_idx];
        let mut entries = Vec::new();
        let mut code: u32 = 0;
        let mut sym_idx: usize = 0;
        for bit_len in 1u8..=16 {
            let count = tree[0][(bit_len - 1) as usize];
            for _ in 0..count {
                let sym = tree[1][sym_idx];
                sym_idx += 1;
                let fulllen = sym & 0x0F;
                let shift = sym >> 4;
                let extra_bits = fulllen - shift;
                entries.push((code, bit_len, extra_bits, shift));
                code += 1;
            }
            code <<= 1;
        }
        entries
    }

    /// Generates a deterministic valid Nikon Lossy bitstream exercising EVERY symbol in both
    /// pre-split (`huff_select`) and post-split (`huff_select + 1`) tables, including all
    /// `shift > 0` shifted codes and slow-path (`code_len + extra_bits > 14`) codes.
    fn encode_synthetic_lossy_stream(
        width: usize,
        height: usize,
        huff_select: usize,
        split_row: usize,
    ) -> Vec<u8> {
        let pre_codes = lossy_table_codes(huff_select);
        let post_codes = lossy_table_codes(huff_select + 1);
        let mut writer = MsbBitWriter::new();
        let mut seed: u32 = 0x1234_5678;

        for row in 0..height {
            let table = if split_row > 0 && row >= split_row {
                &post_codes
            } else {
                &pre_codes
            };
            for col in 0..width {
                let idx = row * width + col;
                // Sweep every symbol periodically (exercising all fast LUT, slow huff11,
                // and shifted symbols) while keeping average code length compact.
                let sym_pick = if idx % 13 == 0 {
                    (idx / 13) % table.len()
                } else {
                    idx % 6.min(table.len())
                };
                let (code, code_len, extra_bits, _shift) = table[sym_pick];
                writer.write_bits(code, code_len);
                if extra_bits > 0 {
                    seed = seed.wrapping_mul(1664525).wrapping_add(1013904223);
                    let extra = (seed >> (32 - extra_bits)) & ((1u32 << extra_bits) - 1);
                    writer.write_bits(extra, extra_bits);
                }
            }
        }
        writer.finish()
    }

    #[test]
    fn lossy_nef_v0_44_matches_rawler_bit_exact() {
        let width = 64usize;
        let height = 48usize;
        let initial_predictors = [[512, 600], [520, 580]];

        // Test all 4 variants:
        // - (bps=12, v1=0x20, real_bps=12, split=0)
        // - (bps=12, v1=0x20, real_bps=12, split=20) -> exercises NIKON_TREE[1] with shiftval
        // - (bps=14, v1=0x20, real_bps=14, split=20) -> exercises NIKON_TREE[4] with shiftval
        // - (bps=14, v1=0x40, real_bps=12, split=20) -> D780/Z7 quartered real_bps=12 mode
        let cases: [(u32, u8, u32, usize, usize); 4] = [
            (12, 0x20, 12, 0, 65),
            (12, 0x20, 12, 20, 65),
            (14, 0x20, 14, 20, 129),
            (14, 0x40, 12, 20, 65),
        ];

        for (bps, v1, expected_real_bps, split_row, csize) in cases {
            let huff_select = if bps == 14 { 3 } else { 0 };
            let strip = encode_synthetic_lossy_stream(width, height, huff_select, split_row);
            assert!(
                strip.len() < width * height * (bps as usize) / 8,
                "synthetic lossy strip must remain smaller than uncompressed"
            );

            // Build 564-byte NefMeta2 with non-linear monotonic gamma-like curve.
            let mut meta = vec![0u8; 564];
            meta[0] = 0x44; // v0 = 68 (lossy curve)
            meta[1] = v1;
            meta[2..4].copy_from_slice(&(initial_predictors[0][0] as u16).to_le_bytes());
            meta[4..6].copy_from_slice(&(initial_predictors[1][0] as u16).to_le_bytes());
            meta[6..8].copy_from_slice(&(initial_predictors[0][1] as u16).to_le_bytes());
            meta[8..10].copy_from_slice(&(initial_predictors[1][1] as u16).to_le_bytes());
            meta[10..12].copy_from_slice(&(csize as u16).to_le_bytes());

            let out_max = ((1u32 << bps) - 1) as f64;
            for i in 0..csize {
                let t = (i as f64) / ((csize - 1) as f64);
                // Strictly non-linear monotonic curve (quadratic-ish) so delta > 1 and
                // LookupTable::dither is genuinely exercised on every pixel.
                let val = ((t * t * 0.75 + t * 0.25) * out_max).round() as u16;
                let off = 12 + i * 2;
                meta[off..off + 2].copy_from_slice(&val.to_le_bytes());
            }
            meta[562..564].copy_from_slice(&(split_row as u16).to_le_bytes());

            let nef_bytes =
                build_synthetic_z7_nef(width, height, bps, height, &[strip.as_slice()], 0, &meta);

            let info = nef_writer::parse_nef_fast_decode_info(&nef_bytes)
                .expect("synthetic lossy NEF must qualify for fast_nef");
            match &info.mode {
                NefFastMode::LossyCurve {
                    real_bps,
                    split_row: parsed_split,
                    curve,
                } => {
                    assert_eq!(*real_bps, expected_real_bps);
                    assert_eq!(*parsed_split, split_row);
                    assert_eq!(curve.len(), 1usize << expected_real_bps);
                }
                NefFastMode::Lossless => panic!("expected LossyCurve mode"),
            }

            let rawfile = RawSource::new_from_slice(&nef_bytes);
            let decoder = rawler::get_decoder(&rawfile).expect("rawler get_decoder on lossy NEF");

            let rawler_img = decoder
                .raw_image(&rawfile, &RawDecodeParams::default(), false)
                .expect("rawler full decode on lossy NEF");
            let rawler_pixels = match rawler_img.data {
                RawImageData::Integer(v) => v,
                RawImageData::Float(_) => panic!("expected integer pixels"),
            };

            let fast_out = try_decode_nikon_lossless(&rawfile, decoder.as_ref(), false, None)
                .expect("fast_nef lossy decode")
                .expect("expected lossy NEF to hit fast_nef");

            assert_eq!(
                fast_out.pixels, rawler_pixels,
                "lossy NEF (bps={bps}, v1=0x{v1:02x}, split={split_row}) diverged from rawler"
            );

            // Verify cancellation aborts cleanly on lossy path too.
            let active_gen = AtomicU64::new(99);
            let stale = DecodeCancel {
                current_gen: &active_gen,
                expected_gen: 98,
            };
            let err = try_decode_nikon_lossless(&rawfile, decoder.as_ref(), false, Some(stale))
                .err()
                .expect("stale generation must cancel");
            assert_eq!(err, FastNefError::Cancelled);
        }
    }
}

