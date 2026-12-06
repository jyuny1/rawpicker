//! Pure-Rust fast Nikon Lossless Compressed (`34713`) NEF decoder with:
//! - Zero-copy 64-bit sliding-pointer bitreader (Fabian Giesen MSB-first design;
//!   avoids `rawler`'s 50 MB strip copy)
//! - Branchless 8-bit `Huff8Entry` lookup table (`2 KiB`, L1D-resident, `OnceLock`) —
//!   zero branch mispredictions across all 12-bit and 14-bit diff categories (`0..=14`)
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

/// Compact 8-byte entry for branchless Nikon lossless Huffman + diff decoding.
/// 256 entries × 8 bytes = `2 KiB` total, fitting effortlessly in L1D cache.
///
/// For `extra_len = k in 0..=14`:
/// - `code_len`: Huffman prefix bit length (`2..=8`)
/// - `total_len`: `code_len + k` (`2..=22`)
/// - `shift_r`: `63 - k` (`49..=63`); `((buf << code_len) >> 1) >> shift_r` extracts `k` bits
///   (and yields `0` cleanly when `k == 0` with no branch and no shift overflow)
/// - `half`: `0` when `k == 0`, else `1 << (k - 1)`
/// - `neg_adj`: `0` when `k == 0`, else `-((1 << k) - 1)`
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
struct Huff8Entry {
    code_len: u8,
    total_len: u8,
    shift_r: u8,
    _pad: u8,
    half: u16,
    neg_adj: i16,
}

static HUFF8_12: OnceLock<[Huff8Entry; 256]> = OnceLock::new();
static HUFF8_14: OnceLock<[Huff8Entry; 256]> = OnceLock::new();

fn build_huff8_table(table_index: usize) -> [Huff8Entry; 256] {
    assert!(
        table_index == 2 || table_index == 5,
        "Huff8Entry only supports lossless tables 2 (12-bit) and 5 (14-bit)"
    );
    let tree = &NIKON_TREE[table_index];
    let code_lengths = &tree[0];
    let symbols = &tree[1];

    let mut table = [Huff8Entry {
        code_len: 0,
        total_len: 0,
        shift_r: 63,
        _pad: 0,
        half: 0,
        neg_adj: 0,
    }; 256];

    let mut code: u32 = 0;
    let mut sym_idx: usize = 0;

    for bit_len in 1u8..=8 {
        let count = code_lengths[(bit_len - 1) as usize];
        for _ in 0..count {
            let symbol = symbols[sym_idx];
            sym_idx += 1;
            let k = symbol & 0x0F;
            let shl = symbol >> 4;
            debug_assert_eq!(shl, 0, "lossless Nikon table must have shl == 0");
            debug_assert!(k <= 14, "lossless Nikon extra_len must be <= 14");

            let entry = Huff8Entry {
                code_len: bit_len,
                total_len: bit_len + k,
                shift_r: 63 - k,
                _pad: 0,
                half: if k == 0 { 0 } else { 1u16 << (k - 1) },
                neg_adj: if k == 0 {
                    0
                } else {
                    -((1i32 << k) - 1) as i16
                },
            };

            let shift = 8 - bit_len;
            let prefix = (code as usize) << shift;
            let fill = 1usize << shift;
            for s in 0..fill {
                table[prefix | s] = entry;
            }

            code += 1;
        }
        code <<= 1;
    }

    // Both table 2 (max_bits == 7) and table 5 (max_bits == 8) are complete prefix-free trees.
    debug_assert!(
        table
            .iter()
            .all(|e| (2..=8).contains(&e.code_len) && (2..=22).contains(&e.total_len)),
        "lossless Nikon table {table_index} must be complete"
    );

    table
}

#[inline]
fn huff8_12bit() -> &'static [Huff8Entry; 256] {
    HUFF8_12.get_or_init(|| build_huff8_table(2))
}

#[inline]
fn huff8_14bit() -> &'static [Huff8Entry; 256] {
    HUFF8_14.get_or_init(|| build_huff8_table(5))
}

/// Safe single-symbol decoder for the final `< 8` bytes of the compressed strip
/// (or truncated inputs), verifying exact remaining bit counts down to the last bit.
#[cold]
#[inline(never)]
fn decode_one_tail(
    strip: &[u8],
    byte_pos: &mut usize,
    bit_off: &mut u32,
    huff8: &[Huff8Entry; 256],
) -> Result<i32, FastNefError> {
    let rem_bytes = strip.len().saturating_sub(*byte_pos);
    let rem_bits_total = rem_bytes.saturating_mul(8);
    if rem_bits_total <= *bit_off as usize {
        return Err(FastNefError::Fallback(
            "Nikon lossless bitstream truncated at EOF".to_string(),
        ));
    }
    let rem_bits = rem_bits_total - (*bit_off as usize);

    let mut raw = 0u64;
    let end = *byte_pos + rem_bytes.min(8);
    for (i, &b) in strip[*byte_pos..end].iter().enumerate() {
        raw |= (b as u64) << (56 - (i as u32) * 8);
    }
    let buf = raw << *bit_off;

    let h = huff8[(buf >> 56) as usize];
    if h.code_len == 0 {
        return Err(FastNefError::Fallback(
            "Nikon lossless invalid Huffman code".to_string(),
        ));
    }
    if rem_bits < h.total_len as usize {
        return Err(FastNefError::Fallback(
            "Nikon lossless bitstream truncated at EOF".to_string(),
        ));
    }

    let extra = (((buf << h.code_len) >> 1) >> h.shift_r) as i32;
    let d = extra + if extra < h.half as i32 { h.neg_adj as i32 } else { 0 };

    let consumed = *bit_off + h.total_len as u32;
    *byte_pos += (consumed >> 3) as usize;
    *bit_off = consumed & 7;
    Ok(d)
}

#[cold]
#[inline(never)]
fn decode_pair_tail(
    strip: &[u8],
    byte_pos: &mut usize,
    bit_off: &mut u32,
    huff8: &[Huff8Entry; 256],
) -> Result<(i32, i32), FastNefError> {
    let d0 = decode_one_tail(strip, byte_pos, bit_off, huff8)?;
    let d1 = decode_one_tail(strip, byte_pos, bit_off, huff8)?;
    Ok((d0, d1))
}

/// Decodes a pair of horizontal differences using a single unaligned 8-byte big-endian load
/// and branchless 2 KiB `Huff8Entry` lookups.
///
/// Soundness invariant:
/// - `bit_off` is always in `0..=7`.
/// - Each lossless symbol consumes at most `8 + 14 = 22` bits, so 2 symbols + `bit_off`
///   consume at most `7 + 22 + 22 = 51 <= 64` bits — guaranteed to reside within the single
///   64-bit load whenever `byte_pos < fast_limit` (`byte_pos + 8 <= strip.len()`).
#[inline(always)]
fn decode_pair_fast(
    strip: &[u8],
    fast_limit: usize,
    byte_pos: &mut usize,
    bit_off: &mut u32,
    huff8: &[Huff8Entry; 256],
) -> Result<(i32, i32), FastNefError> {
    let bp = *byte_pos;
    if bp < fast_limit {
        let bo = *bit_off;
        let w = &strip[bp..bp + 8];
        let raw = u64::from_be_bytes([w[0], w[1], w[2], w[3], w[4], w[5], w[6], w[7]]);
        let mut buf = raw << bo;

        let h0 = huff8[(buf >> 56) as usize];
        let extra0 = (((buf << h0.code_len) >> 1) >> h0.shift_r) as i32;
        let d0 = extra0 + if extra0 < h0.half as i32 { h0.neg_adj as i32 } else { 0 };
        buf <<= h0.total_len;

        let h1 = huff8[(buf >> 56) as usize];
        let extra1 = (((buf << h1.code_len) >> 1) >> h1.shift_r) as i32;
        let d1 = extra1 + if extra1 < h1.half as i32 { h1.neg_adj as i32 } else { 0 };

        let consumed = bo + h0.total_len as u32 + h1.total_len as u32;
        *byte_pos = bp + (consumed >> 3) as usize;
        *bit_off = consumed & 7;
        Ok((d0, d1))
    } else {
        decode_pair_tail(strip, byte_pos, bit_off, huff8)
    }
}

type FourBinCounts = ([u64; 4], [u64; 4], [u64; 4], [u64; 4]);

#[allow(clippy::too_many_arguments)]
fn decode_rows<const COUNT_BL: bool>(
    strip: &[u8],
    width: usize,
    height: usize,
    bps: u32,
    huff8: &[Huff8Entry; 256],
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
    // `bp < fast_limit` iff `strip.len() >= 8 && bp + 8 <= strip.len()`.
    let fast_limit = strip.len().saturating_sub(7);
    let mut byte_pos: usize = 0;
    let mut bit_off: u32 = 0;
    let mut p_up = initial_predictors;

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
        let (d0, d1) = decode_pair_fast(strip, fast_limit, &mut byte_pos, &mut bit_off, huff8)?;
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

        // Remaining columns: branch-free 2-pixel unrolled horizontal predictor loop.
        for pair in row_slice[2..].chunks_exact_mut(2) {
            let (d0, d1) = decode_pair_fast(strip, fast_limit, &mut byte_pos, &mut bit_off, huff8)?;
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
    let huff8 = match (bps, huff_select) {
        (12, 2) => huff8_12bit(),
        (14, 5) => huff8_14bit(),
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
                huff8,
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
                huff8,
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
                huff8,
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
        // Verify compact 2 KiB Huff8Entry tables directly.
        assert_eq!(std::mem::size_of::<Huff8Entry>(), 8);
        assert_eq!(std::mem::size_of::<[Huff8Entry; 256]>(), 2048);

        for &(bps, huff_select, huff8) in &[
            (12u32, 2usize, huff8_12bit()),
            (14u32, 5usize, huff8_14bit()),
        ] {
            for e in huff8.iter() {
                let k = e.total_len - e.code_len;
                assert!((2..=8).contains(&e.code_len));
                assert!(k as u32 <= bps);
                assert_eq!(e.shift_r, 63 - k);
                if k == 0 {
                    assert_eq!(e.half, 0);
                    assert_eq!(e.neg_adj, 0);
                } else {
                    assert_eq!(e.half, 1u16 << (k - 1));
                    assert_eq!(e.neg_adj, -((1i32 << k) - 1) as i16);
                }
            }

            let max_val = (1u16 << bps) - 1;
            let initial_predictors = [[1008, 1008], [1008, 1008]];

            // Exercise every magnitude category (0, small diffs, and large diffs up to ±max_val)
            // across multiple widths/heights including tiny frames (< 8 bytes) exercising the
            // exact bit-level tail path.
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
                    pixels[2] = max_val; // diff = +max_val
                    pixels[3] = 0; // diff = -max_val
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
            huff8_14bit(),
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
