//! Pure-Rust fast Nikon Lossless Compressed (`34713`) NEF decoder with:
//! - 14-bit `u16` fused Huffman + extra-bits LUT (`[u16; 16384]` = `32 KiB`, L1D-resident,
//!   `OnceLock`), covering `len = 0..=10` (`diff ∈ [-1023, +1023]`, ~97–99% of Z8/Z9 pixels)
//!   in a single table lookup
//! - Inline 8-bit `huff8` fallback for `len >= 11` (no `#[cold]` / `#[inline(never)]` call)
//! - Local-register 64-bit MSB-first bitstream (`pos`, `buf`, `bits`) refilling only when
//!   `bits < 22` (~once every 5 pixels), zero copy (avoids `rawler`'s 50 MB strip copy)
//! - 2-pixel unrolled row decoder with branch-free horizontal predictors
//! - Const-generic fused 4-bin Nikon Z8/Z9 black-level notch histogram counting
//! - Periodic (every 128 rows) atomic generation cancellation
//!
//! Outputs true lossless `clampbits(pred, bps)` sensor ADU values (matching
//! `crate::nef_writer::nikon_lossless::decode`, LibRaw, Save_Z8, and Nikon NX Studio),
//! avoiding `rawler 0.8.0`'s upstream `LookupTable::dither` `-0.75 LSB` shift on
//! identity (`v0 == 0x46`) curves.

use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::OnceLock;

use rawler::decoders::{Decoder, RawDecodeParams};
use rawler::rawsource::RawSource;

use crate::black_level_fix::{self, BlackLevelFixResult};
use crate::decode::detect_bayer_layout;
use crate::meta::quirks;
use crate::nef_writer::{self, NIKON_TREE};

/// Number of top bits indexed by the fused Huffman + extra-bits lookup table.
/// `2^14 = 16384` entries × 2 bytes = `32 KiB` (fits inside Ryzen 32 KiB L1D cache).
const LUT_BITS: u32 = 14;
const LUT_SIZE: usize = 1 << LUT_BITS;

/// Maximum bits required to decode a single lossless Nikon symbol:
/// `max_code_len (8) + max_extra_len (14) = 22`.
const MAX_SYMBOL_BITS: u32 = 22;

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

/// Attempts to decode a RAW file using the fast pure-Rust Nikon Lossless Compressed (`34713`)
/// decoder with authoritative metadata from `rawler` (`dummy = true`).
///
/// Returns:
/// - `Ok(Some(FastNefOutput))` when the file qualified and decoded cleanly.
/// - `Ok(None)` when the file is not an eligible Nikon Lossless NEF (zero `dummy` overhead on
///   non-Nikon, HE/HE*, lossy, uncompressed, or multi-strip files); caller should use `rawler`.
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

    // Fast read-only TIFF / SubIFD / MakerNote gate (~10 µs). Non-Nikon and non-lossless files
    // bail out here without invoking `decoder.raw_image(..., true)` at all.
    let Some(info) = nef_writer::parse_nef_fast_decode_info(rawfile.buf()) else {
        return Ok(None);
    };

    if is_possibly_uncompressed_or_snef(
        info.width,
        info.height,
        info.bps as usize,
        info.raw_strip_length,
    ) {
        return Ok(None);
    }

    // Obtain authoritative camera/WB/black/white/crop/CFA/color-matrix metadata without decoding.
    let raw_image = decoder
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

    let (pixels, bl_fix) = decode_strip_fast(
        strip,
        info.width,
        info.height,
        info.bps,
        info.huff_select,
        info.initial_predictors,
        bl_detect_level,
        cancel,
    )?;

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
}
