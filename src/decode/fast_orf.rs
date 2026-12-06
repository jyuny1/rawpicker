//! Pure-Rust fast Olympus / OM System ORF decoder covering:
//! 1. **Olympus Compressed Lossless (12-bit & 14-bit)**:
//!    - 64-bit local-register MSB bitstream reader (eliminating per-pixel `BitPumpMSB`
//!      chunk refills and `PaddedBuf` copies).
//!    - Branchless O(1) `nbits` computation via `leading_zeros` (replacing the per-pixel
//!      `while ((acarry[s][0] >> (nbits + i)) & 0xffff) > 0` loop).
//!    - Branchless O(1) `high` unary count via `leading_zeros` with a sentinel bit
//!      (replacing the 4 KiB `bittable` lookup).
//!    - Separated border (`row < 2`, `col < 2`) and interior (`row >= 2, col >= 2`) loops
//!      with slice splitting (`chunks_exact_mut(2)`) for zero bounds checks and scalar
//!      register-resident carry/predictor state (`s = 0, 1` unrolled).
//!    - Periodic (every 128 rows) generation cancellation via [`DecodeCancel`].
//! 2. **Olympus 12-bit Packed MSB32 (`size >= width * height * 12 / 8`, non-interlaced)**:
//!    - Zero-copy Rayon parallel unpacking matching `rawler`'s `decompress_12be_msb32`
//!      100% bit-for-bit, with periodic cancellation.
//!
//! Unpacked left-aligned (`size >= width * height * 2`), `12le_wcontrol`
//! (`size >= width * height / 10 * 16`), interlaced cameras, and unsupported/malformed
//! layouts return `Ok(None)` for seamless fallback to `rawler`.

use rawler::decoders::{Decoder, FormatHint, RawDecodeParams};
use rawler::rawsource::RawSource;
use rayon::prelude::*;

use crate::decode::DecodeCancel;

const TAG_IMAGE_WIDTH: u16 = 0x0100;
const TAG_IMAGE_LENGTH: u16 = 0x0101;
const TAG_STRIP_OFFSETS: u16 = 0x0111;
const TAG_STRIP_BYTE_COUNTS: u16 = 0x0117;
const TAG_SUB_IFDS: u16 = 0x014A;
const TAG_EXIF_IFD: u16 = 0x8769;
const TAG_GPS_INFO: u16 = 0x8825;
const TAG_ICC_PROFILE: u16 = 0x8773;
const TAG_MAKERNOTE: u16 = 0x927C;

const TAG_ORF_IMAGE_PROCESSING_IFD: u16 = 0x2040;
const TAG_ORF_VALID_BITS: u16 = 0x0611;

const TIFF_MAGIC_STANDARD: u16 = 42;
const TIFF_MAGIC_OLYMPUS_RO: u16 = 0x4F52; // 20306 ("RO" in LE)
const TIFF_MAGIC_OLYMPUS_RS: u16 = 0x5352; // 21330 ("RS" in LE)

const MAX_IFD_CHAIN: usize = 32;
const MAX_VISITED_IFDS: usize = 64;

/// Error returned by [`try_decode_orf_fast`].
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum FastOrfError {
    /// Caller's generation changed mid-decode; caller must abort without falling back.
    Cancelled,
    /// Unexpected parse or decode error; caller should fall back seamlessly to `rawler`.
    Fallback(String),
}

/// Successful output from [`try_decode_orf_fast`].
pub struct FastOrfOutput {
    /// Authoritative metadata obtained from `rawler` (`dummy = true`, with `blackareas`
    /// black level recomputed if needed).
    pub raw_image: rawler::RawImage,
    /// Decoded, unmutated row-major 16-bit Bayer pixels (`width * height`).
    pub pixels: Vec<u16>,
}

#[derive(Clone, Copy)]
enum Endian {
    Little,
    Big,
}

impl Endian {
    #[inline]
    fn u16(self, buf: &[u8], off: usize) -> Option<u16> {
        let b = buf.get(off..off.checked_add(2)?)?;
        Some(match self {
            Self::Little => u16::from_le_bytes([b[0], b[1]]),
            Self::Big => u16::from_be_bytes([b[0], b[1]]),
        })
    }

    #[inline]
    fn u32(self, buf: &[u8], off: usize) -> Option<u32> {
        let b = buf.get(off..off.checked_add(4)?)?;
        Some(match self {
            Self::Little => u32::from_le_bytes([b[0], b[1], b[2], b[3]]),
            Self::Big => u32::from_be_bytes([b[0], b[1], b[2], b[3]]),
        })
    }
}

#[derive(Clone, Copy)]
struct IfdEntryRaw {
    tag: u16,
    field_type: u16,
    count: usize,
    entry_off: usize,
}

fn read_ifd_entries(buf: &[u8], endian: Endian, ifd_off: usize) -> Option<(Vec<IfdEntryRaw>, usize)> {
    let count = endian.u16(buf, ifd_off)? as usize;
    if count == 0 || count > 2048 {
        return None;
    }
    let entries_start = ifd_off.checked_add(2)?;
    let entries_bytes = count.checked_mul(12)?;
    let next_ifd_pos = entries_start.checked_add(entries_bytes)?;
    let next_ifd = endian.u32(buf, next_ifd_pos)? as usize;

    let mut entries = Vec::with_capacity(count);
    for i in 0..count {
        let off = entries_start + i * 12;
        let tag = endian.u16(buf, off)?;
        let field_type = endian.u16(buf, off + 2)?;
        let cnt = endian.u32(buf, off + 4)? as usize;
        entries.push(IfdEntryRaw {
            tag,
            field_type,
            count: cnt,
            entry_off: off,
        });
    }
    Some((entries, next_ifd))
}

fn read_entry_int_at(
    buf: &[u8],
    endian: Endian,
    base: usize,
    entry: &IfdEntryRaw,
    idx: usize,
) -> Option<usize> {
    if idx >= entry.count {
        return None;
    }
    let elem_size: usize = match entry.field_type {
        1 | 7 => 1,
        3 => 2,
        4 | 13 => 4,
        _ => return None,
    };
    let total_bytes = entry.count.checked_mul(elem_size)?;
    let data_off = if total_bytes <= 4 {
        entry.entry_off.checked_add(8)?
    } else {
        base.checked_add(endian.u32(buf, entry.entry_off + 8)? as usize)?
    };
    let pos = data_off.checked_add(idx.checked_mul(elem_size)?)?;
    match elem_size {
        1 => Some(*buf.get(pos)? as usize),
        2 => Some(endian.u16(buf, pos)? as usize),
        4 => Some(endian.u32(buf, pos)? as usize),
        _ => None,
    }
}

fn read_entry_u32_vec(
    buf: &[u8],
    endian: Endian,
    base: usize,
    entry: &IfdEntryRaw,
) -> Option<Vec<usize>> {
    if entry.count == 0 || entry.count > 65_536 {
        return None;
    }
    let mut out = Vec::with_capacity(entry.count);
    for idx in 0..entry.count {
        out.push(read_entry_int_at(buf, endian, base, entry, idx)?);
    }
    Some(out)
}

/// Reads a raw 4-byte `u32` matching `rawler`'s `IFD::get_entry_raw_with_len(tag, reader, 4)` +
/// `get_force_u32(0)` (used for Olympus MakerNote `ImageProcessingIFD (0x2040)`).
fn read_entry_raw_u32(buf: &[u8], endian: Endian, base: usize, entry: &IfdEntryRaw) -> Option<u32> {
    let elem_size: usize = match entry.field_type {
        1 | 2 | 6 | 7 => 1,
        3 | 8 => 2,
        4 | 9 | 11 | 13 => 4,
        5 | 10 | 12 => 8,
        _ => 1, // rawler maps unknown types to UNDEFINED (1 byte)
    };
    let total_bytes = entry.count.checked_mul(elem_size)?;
    let data_off = if total_bytes <= 4 {
        entry.entry_off.checked_add(8)?
    } else {
        base.checked_add(endian.u32(buf, entry.entry_off + 8)? as usize)?
    };
    endian.u32(buf, data_off)
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
struct OrfTiffInfo {
    width: usize,
    height: usize,
    strip_offset: usize,
    strip_size: usize,
    bps: usize,
}

/// Parses Olympus / OM System MakerNote to extract `ValidBits (0x0611)`, matching
/// `rawler-0.8.0/src/decoders/orf.rs:52-117, 152-162, 378-384`.
fn parse_orf_makernote_bps(
    buf: &[u8],
    endian: Endian,
    mn_entry: &IfdEntryRaw,
) -> Option<usize> {
    // MakerNote must be UNDEFINED (7) with out-of-line data (`count > 4`).
    if mn_entry.field_type != 7 || mn_entry.count <= 4 {
        return None;
    }
    let mn_offset = endian.u32(buf, mn_entry.entry_off + 8)? as usize;
    let mn_end = mn_offset.checked_add(mn_entry.count)?;
    let mn_data = buf.get(mn_offset..mn_end)?;

    let mut off = 0usize;
    if mn_data.len() >= 5 && &mn_data[0..5] == b"OLYMP" {
        off += 8;
        if mn_data.len() >= 7 && &mn_data[0..7] == b"OLYMPUS" {
            off += 4;
        }
    }
    if mn_data.len() >= 9 && &mn_data[0..9] == b"OM SYSTEM" {
        if mn_data.get(12..14) != Some(b"II") {
            return None;
        }
        off += 16;
    }

    let main_ifd_off = mn_offset.checked_add(off)?;
    let (main_entries, _) = read_ifd_entries(buf, endian, main_ifd_off)?;

    // 1. Check `ValidBits` directly in main MakerNote IFD.
    if let Some(vb) = main_entries.iter().find(|e| e.tag == TAG_ORF_VALID_BITS) {
        let bps = read_entry_int_at(buf, endian, 0, vb, 0)?;
        return Some(bps);
    }

    // 2. Check sub-IFD tag `0x3000` (passed by `rawler` `orf.rs:76`).
    if let Some(sub3000) = main_entries.iter().find(|e| e.tag == 0x3000) {
        if let Some(sub_off) = read_entry_int_at(buf, endian, 0, sub3000, 0) {
            if let Some((sub_entries, _)) = read_ifd_entries(buf, endian, sub_off) {
                if let Some(vb) = sub_entries.iter().find(|e| e.tag == TAG_ORF_VALID_BITS) {
                    return read_entry_int_at(buf, endian, 0, vb, 0);
                }
            }
        }
    }

    // 3. For Olympus (off == 12) or OM System (off == 16), check `ImageProcessingIFD (0x2040)`.
    // All offsets inside `ImageProcessingIFD` are relative to `mn_offset` (`orf.rs:104`).
    if off == 12 || off == 16 {
        if let Some(iproc_entry) = main_entries
            .iter()
            .find(|e| e.tag == TAG_ORF_IMAGE_PROCESSING_IFD)
        {
            let ioff = read_entry_raw_u32(buf, endian, 0, iproc_entry)? as usize;
            if ioff != 0 {
                let iproc_off = mn_offset.checked_add(ioff)?;
                let (iproc_entries, _) = read_ifd_entries(buf, endian, iproc_off)?;
                if let Some(vb) = iproc_entries.iter().find(|e| e.tag == TAG_ORF_VALID_BITS) {
                    return read_entry_int_at(buf, endian, mn_offset, vb, 0);
                }
            }
        }
    }

    // Matches `orf.rs:158-161`: if `ValidBits` is absent, default to 12.
    Some(12)
}

/// Lightweight zero-copy TIFF/ORF + MakerNote inspection matching `rawler`'s `OrfDecoder`.
fn parse_orf_tiff_info(buf: &[u8]) -> Option<OrfTiffInfo> {
    if buf.len() < 8 {
        return None;
    }
    let endian = match &buf[0..2] {
        b"II" => Endian::Little,
        b"MM" => Endian::Big,
        _ => return None,
    };
    let magic = endian.u16(buf, 2)?;
    if magic != TIFF_MAGIC_STANDARD
        && magic != TIFF_MAGIC_OLYMPUS_RO
        && magic != TIFF_MAGIC_OLYMPUS_RS
    {
        return None;
    }
    let first_ifd = endian.u32(buf, 4)? as usize;
    if first_ifd == 0 || first_ifd >= buf.len() {
        return None;
    }

    // Walk IFDs in `rawler`'s `TiffReader::find_ifds_with_tag` order:
    // for each root IFD in `chain`, visit the IFD itself, then its well-known SubIFDs.
    let mut visited = Vec::with_capacity(16);
    let mut raw_ifd: Option<Vec<IfdEntryRaw>> = None;
    let mut makernote_entry: Option<IfdEntryRaw> = None;

    let mut cur_ifd = first_ifd;
    let mut chain_steps = 0usize;
    while cur_ifd != 0 && chain_steps < MAX_IFD_CHAIN && visited.len() < MAX_VISITED_IFDS {
        if visited.contains(&cur_ifd) {
            break;
        }
        visited.push(cur_ifd);
        chain_steps += 1;

        let Some((entries, next_ifd)) = read_ifd_entries(buf, endian, cur_ifd) else {
            break;
        };

        if raw_ifd.is_none() && entries.iter().any(|e| e.tag == TAG_STRIP_OFFSETS) {
            raw_ifd = Some(entries.clone());
        }
        if makernote_entry.is_none() {
            if let Some(mn) = entries.iter().find(|e| e.tag == TAG_MAKERNOTE) {
                makernote_entry = Some(*mn);
            }
        }

        // Well-known sub-IFD pointer tags matching `rawler`'s `wellknown_sub_ifd_tags()`.
        for &sub_tag in &[TAG_SUB_IFDS, TAG_EXIF_IFD, TAG_GPS_INFO, TAG_ICC_PROFILE] {
            if raw_ifd.is_some() && makernote_entry.is_some() {
                break;
            }
            if let Some(ptr_entry) = entries.iter().find(|e| e.tag == sub_tag) {
                if let Some(sub_offsets) = read_entry_u32_vec(buf, endian, 0, ptr_entry) {
                    for sub_off in sub_offsets {
                        if sub_off == 0 || visited.len() >= MAX_VISITED_IFDS || visited.contains(&sub_off) {
                            continue;
                        }
                        visited.push(sub_off);
                        if let Some((sub_entries, _)) = read_ifd_entries(buf, endian, sub_off) {
                            if raw_ifd.is_none()
                                && sub_entries.iter().any(|e| e.tag == TAG_STRIP_OFFSETS)
                            {
                                raw_ifd = Some(sub_entries.clone());
                            }
                            if makernote_entry.is_none() {
                                if let Some(mn) = sub_entries.iter().find(|e| e.tag == TAG_MAKERNOTE) {
                                    makernote_entry = Some(*mn);
                                }
                            }
                        }
                    }
                }
            }
        }

        if raw_ifd.is_some() && makernote_entry.is_some() {
            break;
        }
        cur_ifd = next_ifd;
    }

    let raw_entries = raw_ifd?;
    let mn_entry = makernote_entry?;

    let width = raw_entries
        .iter()
        .find(|e| e.tag == TAG_IMAGE_WIDTH)
        .and_then(|e| read_entry_int_at(buf, endian, 0, e, 0))?;
    let height = raw_entries
        .iter()
        .find(|e| e.tag == TAG_IMAGE_LENGTH)
        .and_then(|e| read_entry_int_at(buf, endian, 0, e, 0))?;
    if width == 0 || height == 0 {
        return None;
    }

    let offsets_entry = raw_entries.iter().find(|e| e.tag == TAG_STRIP_OFFSETS)?;
    let counts_entry = raw_entries.iter().find(|e| e.tag == TAG_STRIP_BYTE_COUNTS)?;
    let offsets = read_entry_u32_vec(buf, endian, 0, offsets_entry)?;
    let counts = read_entry_u32_vec(buf, endian, 0, counts_entry)?;
    if offsets.is_empty() || offsets.len() != counts.len() {
        return None;
    }

    // Verify contiguous strips (`offsets[i] + counts[i] == offsets[i + 1]`).
    let strip_offset = offsets[0];
    let mut running_end = strip_offset;
    for (&o, &c) in offsets.iter().zip(&counts) {
        if o != running_end {
            return None;
        }
        running_end = running_end.checked_add(c)?;
    }
    let strip_size = running_end.checked_sub(strip_offset)?;
    if strip_size == 0 || running_end > buf.len() {
        return None;
    }

    let bps = parse_orf_makernote_bps(buf, endian, &mn_entry)?;
    if bps != 12 && bps != 14 {
        return None;
    }

    Some(OrfTiffInfo {
        width,
        height,
        strip_offset,
        strip_size,
        bps,
    })
}

/// O(1) branchless `nbits` calculation matching `rawler`'s `orf.rs:295-300`:
/// ```ignore
/// let i = if ac2 < 3 { 2 } else { 0 };
/// let mut nbits = 2 + i;
/// while ((ac0 >> (nbits + i)) & 0xffff) > 0 { nbits += 1; }
/// nbits = nbits.min(16);
/// ```
///
/// Proof: `ac0` is always in `0..=0x000B_FFFF`, and whenever `ac0 > 16`, `ac2` is reset
/// to `0` (`i = 2`, initial shift `6`, `ac0 >> 6 <= 0x2FFF < 0x10000`). When `i = 0`,
/// `ac0 <= 16` so `ac0 >> 2 <= 4 < 0x10000`. Thus `(ac0 >> (2 + 2*i))` is always `< 0x10000`,
/// and `32 - shifted.leading_zeros()` equals the exact `while`-loop iteration count (0 when
/// `shifted == 0`).
#[inline(always)]
fn fast_orf_nbits(ac0: i32, ac2: i32) -> u32 {
    let i: u32 = if ac2 < 3 { 2 } else { 0 };
    let shifted = (ac0 as u32) >> (2 + i + i);
    (2 + i + (32 - shifted.leading_zeros())).min(16)
}

#[cold]
#[inline(never)]
fn refill_tail_padded(
    data: &[u8],
    pos: &mut usize,
    buf: &mut u64,
    bits: &mut u32,
    pad_bytes: &mut usize,
    max_pad_bytes: usize,
) -> Result<(), FastOrfError> {
    while *bits <= 56 && *pos < data.len() {
        *buf |= (data[*pos] as u64) << (56 - *bits);
        *pos += 1;
        *bits += 8;
    }
    while *bits < 32 {
        if *pad_bytes >= max_pad_bytes {
            return Err(FastOrfError::Fallback(
                "ORF compressed bitstream truncated past padding".to_string(),
            ));
        }
        // Bottom bits of `buf` are already zero-filled; advancing `bits` supplies 0-bits
        // identically to `rawler`'s 16-byte zero-padded `PaddedBuf`.
        *pad_bytes += 1;
        *bits += 8;
    }
    Ok(())
}

#[cold]
#[inline(never)]
fn decode_high_escape(buf: &mut u64, bits: &mut u32, nbits: u32) -> (i32, i32) {
    *buf <<= 15;
    *bits -= 15;
    let rem_bits = 16 - nbits;
    let high = if rem_bits > 0 {
        let h = ((*buf >> (64 - rem_bits)) as i32) >> 1;
        *buf <<= rem_bits;
        *bits -= rem_bits;
        h
    } else {
        0
    };
    let extra = (*buf >> (64 - nbits)) as i32;
    *buf <<= nbits;
    *bits -= nbits;
    (high, extra)
}

/// Decodes an Olympus / OM System compressed lossless strip (12-bit or 14-bit), 100% bit-exact
/// with `rawler-0.8.0/src/decoders/orf.rs` `OrfDecoder::decode_compressed`.
///
/// `data` should start at byte 0 of the strip (including the 7- or 8-byte header that is skipped),
/// and may include up to 16 bytes of trailing file data matching `RawSource::subview_padded`.
/// `max_zero_pad` is the remaining virtual zero-padding budget (`16 - trailing_bytes_included`).
pub(crate) fn decode_orf_compressed(
    strip_padded: &[u8],
    width: usize,
    height: usize,
    bps: usize,
    max_zero_pad: usize,
    cancel: Option<DecodeCancel<'_>>,
) -> Result<Vec<u16>, FastOrfError> {
    if width == 0 || height == 0 || width % 2 != 0 {
        return Err(FastOrfError::Fallback(format!(
            "invalid ORF dimensions {width}x{height}"
        )));
    }
    let skip = if bps == 14 { 8 } else { 7 };
    let data = strip_padded.get(skip..).ok_or_else(|| {
        FastOrfError::Fallback(format!(
            "ORF compressed strip shorter than {skip}-byte header"
        ))
    })?;

    if cancel.is_some_and(DecodeCancel::is_cancelled) {
        return Err(FastOrfError::Cancelled);
    }

    let total = width
        .checked_mul(height)
        .ok_or_else(|| FastOrfError::Fallback(format!("ORF dimensions overflow: {width}x{height}")))?;
    let mut out = vec![0u16; total];

    // Local-register 64-bit MSB-first bit buffer.
    // Every pixel consumes at most 31 bits (`15 + (16 - nbits) + nbits = 31`), so refilling
    // 32 bits whenever `bits < 32` guarantees `bits ∈ 32..=63` for the entire pixel decode.
    let fast_limit = data.len().saturating_sub(3);
    let mut pos: usize = 0;
    let mut buf: u64 = 0;
    let mut bits: u32 = 0;
    let mut pad_bytes: usize = 0;

    macro_rules! decode_residual {
        ($ac1:ident, $ac2:ident, $nbits:ident) => {{
            if bits < 32 {
                if pos < fast_limit {
                    let raw = u32::from_be_bytes([
                        data[pos],
                        data[pos + 1],
                        data[pos + 2],
                        data[pos + 3],
                    ]) as u64;
                    // `bits ∈ 0..=31` => `32 - bits ∈ 1..=32`, zero overlap with top `bits` bits.
                    buf |= raw << (32 - bits);
                    pos += 4;
                    bits += 32;
                } else {
                    refill_tail_padded(
                        data,
                        &mut pos,
                        &mut buf,
                        &mut bits,
                        &mut pad_bytes,
                        max_zero_pad,
                    )?;
                }
            }

            let nbits = $nbits;
            // Bit 63 -> sign (`0` or `-1`); bits 62..61 -> `low` (`0..=3`);
            // bits 60..49 -> 12-bit unary prefix with sentinel at bit 51 (`high_lz ∈ 0..=12`).
            let sign = (buf as i64 >> 63) as i32;
            let low = ((buf >> 61) & 3) as i32;
            let high_lz = ((buf << 3) | (1u64 << 51)).leading_zeros();

            let (high, extra) = if high_lz < 12 {
                // Fast path (99.9%+ pixels): single shift consumes prefix + extra together.
                // `shift ∈ 4..=15`, `nbits ∈ 2..=16` => `total ∈ 6..=31 <= 32 <= bits`.
                let shift = high_lz + 4;
                let extra = ((buf << shift) >> (64 - nbits)) as i32;
                let total = shift + nbits;
                buf <<= total;
                bits -= total;
                (high_lz as i32, extra)
            } else {
                decode_high_escape(&mut buf, &mut bits, nbits)
            };

            let new_ac0 = (high << nbits) | extra;
            let diff = (new_ac0 ^ sign).wrapping_add($ac1);
            $ac1 = diff.wrapping_mul(3).wrapping_add($ac1) >> 5;
            $ac2 = if new_ac0 > 16 { 0 } else { $ac2 + 1 };
            $nbits = fast_orf_nbits(new_ac0, $ac2);

            (diff.wrapping_shl(2)) | low
        }};
    }

    // 100% branchless (`cmov`) gradient predictor eliminating ~50% data-dependent mispredicts.
    macro_rules! predict_interior {
        ($left:ident, $nw:ident, $up:expr) => {{
            let up: i32 = $up as i32;
            let lmn = $left.wrapping_sub($nw);
            let umn = up.wrapping_sub($nw);
            let abs_l = lmn.wrapping_abs();
            let abs_u = umn.wrapping_abs();
            let pred_same = if abs_l > abs_u { $left } else { up };
            let pred_large = $left.wrapping_add(umn);
            let pred_avg = $left.wrapping_add(up) >> 1;
            let pred_opp = if abs_l.max(abs_u) > 32 {
                pred_large
            } else {
                pred_avg
            };
            let opp_sign = ((lmn ^ umn) < 0) & (lmn != 0) & (umn != 0);
            let pred = if opp_sign { pred_opp } else { pred_same };
            $nw = up;
            pred
        }};
    }

    // Top 2 border rows (`row < 2`): `col < 2` uses `pred = 0`; `col >= 2` uses `pred = left[s]`.
    let border_rows = height.min(2);
    for row in 0..border_rows {
        let mut ac1_0: i32 = 0;
        let mut ac2_0: i32 = 0;
        let mut nbits0: u32 = 4; // fast_orf_nbits(0, 0) == 4
        let mut ac1_1: i32 = 0;
        let mut ac2_1: i32 = 0;
        let mut nbits1: u32 = 4;

        let cur_row = &mut out[row * width..(row + 1) * width];

        // col == 0 (`s = 0, 1`): top-left corner, pred = 0
        let mut left0 = decode_residual!(ac1_0, ac2_0, nbits0);
        cur_row[0] = left0 as u16;
        let mut left1 = decode_residual!(ac1_1, ac2_1, nbits1);
        cur_row[1] = left1 as u16;

        // col >= 2: top border, pred = left[s]
        for pair in cur_row[2..].chunks_exact_mut(2) {
            let d0 = decode_residual!(ac1_0, ac2_0, nbits0);
            left0 = left0.wrapping_add(d0);
            pair[0] = left0 as u16;

            let d1 = decode_residual!(ac1_1, ac2_1, nbits1);
            left1 = left1.wrapping_add(d1);
            pair[1] = left1 as u16;
        }
    }

    // Interior rows (`row >= 2`): split buffer into disjoint `prev2_row` and `cur_row`
    // slices so the inner loop has zero bounds checks.
    for row in 2..height {
        if (row & 127) == 0 && cancel.is_some_and(DecodeCancel::is_cancelled) {
            return Err(FastOrfError::Cancelled);
        }

        let mut ac1_0: i32 = 0;
        let mut ac2_0: i32 = 0;
        let mut nbits0: u32 = 4; // fast_orf_nbits(0, 0) == 4
        let mut ac1_1: i32 = 0;
        let mut ac2_1: i32 = 0;
        let mut nbits1: u32 = 4;

        let (prev_part, cur_part) = out.split_at_mut(row * width);
        let prev2_row = &prev_part[(row - 2) * width..(row - 1) * width];
        let cur_row = &mut cur_part[..width];

        // col == 0 (`s = 0, 1`): start of line, `nw[s] = prev2_row[s]`, `pred = nw[s]`
        let d0 = decode_residual!(ac1_0, ac2_0, nbits0);
        let mut nw0 = prev2_row[0] as i32;
        let mut left0 = nw0.wrapping_add(d0);
        cur_row[0] = left0 as u16;

        let d1 = decode_residual!(ac1_1, ac2_1, nbits1);
        let mut nw1 = prev2_row[1] as i32;
        let mut left1 = nw1.wrapping_add(d1);
        cur_row[1] = left1 as u16;

        // col >= 2: interleave branchless gradient predictor with bitstream decode so OoO
        // execution overlaps `pred0`/`pred1` computation with `decode_residual!`.
        for (cur_pair, prev_pair) in cur_row[2..]
            .chunks_exact_mut(2)
            .zip(prev2_row[2..].chunks_exact(2))
        {
            let pred0 = predict_interior!(left0, nw0, prev_pair[0]);
            let d0 = decode_residual!(ac1_0, ac2_0, nbits0);
            left0 = pred0.wrapping_add(d0);
            cur_pair[0] = left0 as u16;

            let pred1 = predict_interior!(left1, nw1, prev_pair[1]);
            let d1 = decode_residual!(ac1_1, ac2_1, nbits1);
            left1 = pred1.wrapping_add(d1);
            cur_pair[1] = left1 as u16;
        }
    }

    Ok(out)
}

/// Zero-copy Rayon parallel 12-bit MSB32 unpacker matching `rawler`'s
/// `decompress_12be_msb32` (`packed.rs:544-578`) 100% bit-for-bit.
pub(crate) fn decode_orf_12be_msb32_par(
    src: &[u8],
    width: usize,
    height: usize,
    cancel: Option<DecodeCancel<'_>>,
) -> Result<Vec<u16>, FastOrfError> {
    let total = width
        .checked_mul(height)
        .ok_or_else(|| FastOrfError::Fallback(format!("ORF dimensions overflow: {width}x{height}")))?;
    let need = total
        .checked_mul(12)
        .ok_or_else(|| FastOrfError::Fallback("ORF 12-bit byte count overflow".to_string()))?
        .div_ceil(8);
    if src.len() < need {
        return Err(FastOrfError::Fallback(format!(
            "ORF 12be_msb32 buffer too short ({} < {})",
            src.len(),
            need
        )));
    }
    if cancel.is_some_and(DecodeCancel::is_cancelled) {
        return Err(FastOrfError::Cancelled);
    }

    let mut out = vec![0u16; total];
    let n_groups = total / 8;
    let aligned_pixels = n_groups * 8;

    // 4096 pixels = 512 groups of 8 pixels = 6144 input bytes per Rayon work chunk.
    const PIXELS_PER_CHUNK: usize = 4096;
    const BYTES_PER_CHUNK: usize = (PIXELS_PER_CHUNK / 8) * 12;

    out[..aligned_pixels]
        .par_chunks_mut(PIXELS_PER_CHUNK)
        .enumerate()
        .try_for_each(|(chunk_idx, out_chunk)| -> Result<(), FastOrfError> {
            if cancel.is_some_and(DecodeCancel::is_cancelled) {
                return Err(FastOrfError::Cancelled);
            }
            let in_start = chunk_idx * BYTES_PER_CHUNK;
            let in_len = (out_chunk.len() / 8) * 12;
            let in_chunk = &src[in_start..in_start + in_len];
            for (o, i) in out_chunk.chunks_exact_mut(8).zip(in_chunk.chunks_exact(12)) {
                let g1 = i[0] as u16;
                let g2 = i[1] as u16;
                let g3 = i[2] as u16;
                let g4 = i[3] as u16;
                let g5 = i[4] as u16;
                let g6 = i[5] as u16;
                let g7 = i[6] as u16;
                let g8 = i[7] as u16;
                let g9 = i[8] as u16;
                let g10 = i[9] as u16;
                let g11 = i[10] as u16;
                let g12 = i[11] as u16;

                o[0] = (g4 << 4) | (g3 >> 4);
                o[1] = ((g3 & 0x0f) << 8) | g2;
                o[2] = (g1 << 4) | (g8 >> 4);
                o[3] = ((g8 & 0x0f) << 8) | g7;
                o[4] = (g6 << 4) | (g5 >> 4);
                o[5] = ((g5 & 0x0f) << 8) | g12;
                o[6] = (g11 << 4) | (g10 >> 4);
                o[7] = ((g10 & 0x0f) << 8) | g9;
            }
            Ok(())
        })?;

    Ok(out)
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum OrfDecodePath {
    Compressed,
    Packed12BeMsb32,
}

fn classify_orf_path(width: usize, height: usize, size: usize) -> Option<OrfDecodePath> {
    let pixels = width.checked_mul(height)?;
    let unpacked_thresh = pixels.checked_mul(2)?;
    let wcontrol_thresh = (pixels / 10).checked_mul(16)?;
    let msb32_thresh = pixels.checked_mul(12)? / 8;

    // Matches `rawler-0.8.0/src/decoders/orf.rs:188-225` branch order exactly.
    if size >= unpacked_thresh || size >= wcontrol_thresh {
        None
    } else if size >= msb32_thresh {
        Some(OrfDecodePath::Packed12BeMsb32)
    } else {
        Some(OrfDecodePath::Compressed)
    }
}

/// Attempts to decode an Olympus / OM System ORF file using the pure-Rust fast decoder
/// with authoritative metadata from `rawler` (`dummy = true`).
///
/// Returns:
/// - `Ok(Some(FastOrfOutput))` when decoded cleanly (100% bit-exact with `rawler`).
/// - `Ok(None)` when the file is not eligible (non-ORF, unpacked left-aligned, `12le_wcontrol`,
///   interlaced, non-contiguous strips, or unsupported bps); caller falls back to `rawler`.
/// - `Err(FastOrfError::Fallback(_))` on unexpected decode error; caller falls back to `rawler`.
/// - `Err(FastOrfError::Cancelled)` if cancelled via `cancel`; caller must abort immediately.
pub fn try_decode_orf_fast(
    rawfile: &RawSource,
    decoder: &dyn Decoder,
    cancel: Option<DecodeCancel<'_>>,
) -> Result<Option<FastOrfOutput>, FastOrfError> {
    if cancel.is_some_and(DecodeCancel::is_cancelled) {
        return Err(FastOrfError::Cancelled);
    }
    if decoder.format_hint() != FormatHint::ORF {
        return Ok(None);
    }

    let buf = rawfile.buf();
    let Some(info) = parse_orf_tiff_info(buf) else {
        return Ok(None);
    };
    let Some(path) = classify_orf_path(info.width, info.height, info.strip_size) else {
        return Ok(None);
    };
    if path == OrfDecodePath::Compressed && info.width % 2 != 0 {
        return Ok(None);
    }

    let mut raw_image = decoder
        .raw_image(rawfile, &RawDecodeParams::default(), true)
        .map_err(|e| FastOrfError::Fallback(format!("rawler ORF dummy metadata failed: {e}")))?;

    if raw_image.cpp != 1 || raw_image.width != info.width || raw_image.height != info.height {
        return Ok(None);
    }
    if path == OrfDecodePath::Packed12BeMsb32 && raw_image.camera.find_hint("interlaced") {
        return Ok(None);
    }
    if cancel.is_some_and(DecodeCancel::is_cancelled) {
        return Err(FastOrfError::Cancelled);
    }

    let strip_end = info
        .strip_offset
        .checked_add(info.strip_size)
        .ok_or_else(|| FastOrfError::Fallback("ORF strip end overflow".to_string()))?;

    let pixels = match path {
        OrfDecodePath::Compressed => {
            // Expose up to 16 trailing bytes matching `RawSource::subview_padded` with zero copy.
            let padded_end = strip_end.saturating_add(16).min(buf.len());
            let trailing_included = padded_end - strip_end;
            let max_zero_pad = 16 - trailing_included;
            let slice = buf
                .get(info.strip_offset..padded_end)
                .ok_or_else(|| FastOrfError::Fallback("ORF strip out of bounds".to_string()))?;
            decode_orf_compressed(slice, info.width, info.height, info.bps, max_zero_pad, cancel)?
        }
        OrfDecodePath::Packed12BeMsb32 => {
            let slice = buf
                .get(info.strip_offset..strip_end)
                .ok_or_else(|| FastOrfError::Fallback("ORF strip out of bounds".to_string()))?;
            decode_orf_12be_msb32_par(slice, info.width, info.height, cancel)?
        }
    };

    crate::decode::recompute_black_level_from_areas(&mut raw_image, &pixels);

    Ok(Some(FastOrfOutput { raw_image, pixels }))
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::path::Path;
    use std::sync::atomic::AtomicU64;
    use std::time::Instant;

    use rawler::buffer::PaddedBuf;
    use rawler::decoders::orf::OrfDecoder;
    use rawler::RawImageData;

    struct MsbBitWriter {
        bytes: Vec<u8>,
        cur: u8,
        used: u8,
    }

    impl MsbBitWriter {
        fn new(header_len: usize) -> Self {
            Self {
                bytes: vec![0u8; header_len],
                cur: 0,
                used: 0,
            }
        }

        fn write_bits(&mut self, val: u32, nbits: u32) {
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

    /// Reference encoder for Olympus compressed lossless (12-bit & 14-bit), exact inverse of
    /// `OrfDecoder::decode_compressed`.
    fn encode_orf_compressed(pixels: &[u16], width: usize, height: usize, bps: usize) -> Vec<u8> {
        let skip = if bps == 14 { 8 } else { 7 };
        let mut w = MsbBitWriter::new(skip);
        let mut left = [0i32; 2];
        let mut nw = [0i32; 2];

        for row in 0..height {
            let mut acarry = [[0i32; 3]; 2];
            for c in 0..width / 2 {
                let col = c * 2;
                for s in 0..2 {
                    let target = pixels[row * width + col + s] as i32;
                    let pred = if row < 2 || col < 2 {
                        if row < 2 && col < 2 {
                            0
                        } else if row < 2 {
                            left[s]
                        } else {
                            nw[s] = pixels[(row - 2) * width + (col + s)] as i32;
                            nw[s]
                        }
                    } else {
                        let up = pixels[(row - 2) * width + (col + s)] as i32;
                        let lmn = left[s] - nw[s];
                        let umn = up - nw[s];
                        let p = if lmn * umn < 0 {
                            if lmn.abs() > 32 || umn.abs() > 32 {
                                left[s] + umn
                            } else {
                                (left[s] + up) >> 1
                            }
                        } else if lmn.abs() > umn.abs() {
                            left[s]
                        } else {
                            up
                        };
                        nw[s] = up;
                        p
                    };

                    let delta = target - pred;
                    let low = (delta & 3) as u32;
                    let diff = delta >> 2;
                    let signed_val = diff - acarry[s][1];
                    let (sign, sign_bit, ac0) = if signed_val >= 0 {
                        (0i32, 0u32, signed_val)
                    } else {
                        (-1i32, 1u32, !signed_val)
                    };

                    let i = if acarry[s][2] < 3 { 2 } else { 0 };
                    let mut nbits = 2 + i;
                    while ((acarry[s][0] >> (nbits + i)) & 0xffff) > 0 {
                        nbits += 1;
                    }
                    nbits = nbits.min(16);

                    let high = (ac0 as u32) >> nbits;
                    let rem = (ac0 as u32) & ((1u32 << nbits) - 1);

                    w.write_bits(sign_bit, 1);
                    w.write_bits(low, 2);
                    if high < 12 {
                        w.write_bits(0, high);
                        w.write_bits(1, 1);
                    } else {
                        w.write_bits(0, 12);
                        let rem_bits = 16 - nbits;
                        assert!(
                            rem_bits > 0 && (high << 1) < (1u32 << rem_bits),
                            "high={high} overflows escape field rem_bits={rem_bits}"
                        );
                        w.write_bits(high << 1, rem_bits);
                    }
                    w.write_bits(rem, nbits);

                    acarry[s][0] = ac0;
                    let decoded_diff = (acarry[s][0] ^ sign) + acarry[s][1];
                    assert_eq!(decoded_diff, diff);
                    acarry[s][1] = (decoded_diff * 3 + acarry[s][1]) >> 5;
                    acarry[s][2] = if acarry[s][0] > 16 { 0 } else { acarry[s][2] + 1 };
                    left[s] = pred + ((decoded_diff << 2) | (low as i32));
                    assert_eq!(left[s], target);
                }
            }
        }
        w.finish()
    }

    #[test]
    fn fast_orf_o1_nbits_and_high_match_reference_exhaustively() {
        // Exhaustive proof for `fast_orf_nbits`:
        // - For `i == 0` (`ac2 >= 3`), reachable `ac0` is `0..=16`.
        for ac0 in 0..=16i32 {
            let mut ref_nbits = 2usize;
            while ((ac0 >> ref_nbits) & 0xffff) > 0 {
                ref_nbits += 1;
            }
            ref_nbits = ref_nbits.min(16);
            assert_eq!(fast_orf_nbits(ac0, 3) as usize, ref_nbits, "i=0 ac0={ac0}");
        }
        // - For `i == 2` (`ac2 < 3`), reachable `ac0` is `0..=0x000B_FFFF`.
        for ac0 in 0..=0x000B_FFFFi32 {
            let mut ref_nbits = 4usize;
            while ((ac0 >> (ref_nbits + 2)) & 0xffff) > 0 {
                ref_nbits += 1;
            }
            ref_nbits = ref_nbits.min(16);
            assert_eq!(fast_orf_nbits(ac0, 0) as usize, ref_nbits, "i=2 ac0={ac0}");
        }

        // Exhaustive proof for O(1) `high` sentinel formula across all 4096 12-bit values.
        for x in 0..4096u64 {
            let mut ref_high = 12u32;
            for h in 0..12u32 {
                if ((x >> (11 - h)) & 1) != 0 {
                    ref_high = h;
                    break;
                }
            }
            let buf = x << 49;
            let fast_high = ((buf << 3) | (1u64 << 51)).leading_zeros();
            assert_eq!(fast_high, ref_high, "x=0x{x:03x}");
        }
    }

    #[test]
    fn fast_orf_compressed_synthetic_12bit_and_14bit_bit_exact() {
        for &(bps, max_val) in &[(12usize, 4095u16), (14usize, 16383u16)] {
            let width = 64usize;
            let height = 48usize;
            let mut pixels = vec![0u16; width * height];
            let mut state = 0x5EED_1234u32 ^ (bps as u32);
            for r in 0..height {
                for c in 0..width {
                    state = state.wrapping_mul(1664525).wrapping_add(1013904223);
                    // Mix smooth ramps, sharp edges (triggering `high == 12` escape & all
                    // predictor branches), and plateaus (`ac2 >= 3` -> `i = 0`).
                    let v = if r < 8 {
                        256 + ((c & 1) * 4) as u16
                    } else if (r + c) % 19 == 0 {
                        (state as u16) & max_val
                    } else {
                        ((r * 73 + c * 41 + ((state >> 24) as usize & 31)) as u16) & max_val
                    };
                    pixels[r * width + c] = v;
                }
            }

            let encoded = encode_orf_compressed(&pixels, width, height, bps);
            let mut padded = encoded.clone();
            padded.resize(padded.len() + 16, 0);
            let rawler_buf = PaddedBuf::new_ref(&padded, encoded.len());
            let rawler_out = OrfDecoder::decode_compressed(&rawler_buf, width, height, bps, false);

            let fast_out = decode_orf_compressed(&encoded, width, height, bps, 16, None)
                .expect("fast ORF synthetic decode");
            assert_eq!(fast_out, pixels, "bps={bps} diverged from source pixels");
            assert_eq!(
                fast_out,
                rawler_out.pixels(),
                "bps={bps} diverged from OrfDecoder::decode_compressed"
            );
        }
    }

    #[test]
    fn fast_orf_12be_msb32_matches_reference() {
        let width = 32usize;
        let height = 16usize;
        let need = (width * height * 12).div_ceil(8);
        let src: Vec<u8> = (0..need).map(|i| ((i * 73 + 19) & 0xFF) as u8).collect();

        let fast = decode_orf_12be_msb32_par(&src, width, height, None)
            .expect("fast 12be_msb32 decode");

        // Compare pixel-by-pixel against exact scalar formula from `rawler` `packed.rs:551-576`.
        let mut expected = vec![0u16; width * height];
        for (o, i) in expected.chunks_exact_mut(8).zip(src.chunks_exact(12)) {
            let g1 = i[0] as u16;
            let g2 = i[1] as u16;
            let g3 = i[2] as u16;
            let g4 = i[3] as u16;
            let g5 = i[4] as u16;
            let g6 = i[5] as u16;
            let g7 = i[6] as u16;
            let g8 = i[7] as u16;
            let g9 = i[8] as u16;
            let g10 = i[9] as u16;
            let g11 = i[10] as u16;
            let g12 = i[11] as u16;
            o[0] = (g4 << 4) | (g3 >> 4);
            o[1] = ((g3 & 0x0f) << 8) | g2;
            o[2] = (g1 << 4) | (g8 >> 4);
            o[3] = ((g8 & 0x0f) << 8) | g7;
            o[4] = (g6 << 4) | (g5 >> 4);
            o[5] = ((g5 & 0x0f) << 8) | g12;
            o[6] = (g11 << 4) | (g10 >> 4);
            o[7] = ((g10 & 0x0f) << 8) | g9;
        }
        assert_eq!(fast, expected);
    }

    #[test]
    fn fast_orf_cancellation_and_truncation() {
        let width = 32usize;
        let height = 256usize;
        let pixels: Vec<u16> = (0..(width * height))
            .map(|i| (256 + (i % 1024)) as u16)
            .collect();
        let encoded = encode_orf_compressed(&pixels, width, height, 12);

        let gen_atom = AtomicU64::new(5);
        let stale = DecodeCancel {
            current_gen: &gen_atom,
            expected_gen: 4,
        };
        assert_eq!(
            decode_orf_compressed(&encoded, width, height, 12, 16, Some(stale)).unwrap_err(),
            FastOrfError::Cancelled
        );

        let packed_src = vec![0u8; (width * height * 12).div_ceil(8)];
        assert_eq!(
            decode_orf_12be_msb32_par(&packed_src, width, height, Some(stale)).unwrap_err(),
            FastOrfError::Cancelled
        );

        // Truncated strip returns clean Fallback (never panics).
        let err = decode_orf_compressed(&[0u8; 4], width, height, 12, 16, None).unwrap_err();
        assert!(matches!(err, FastOrfError::Fallback(_)));
        let err_short = decode_orf_compressed(&[0u8; 10], width, height, 12, 16, None).unwrap_err();
        assert!(matches!(err_short, FastOrfError::Fallback(_)));

        // Non-ORF garbage returns None from TIFF parser.
        assert!(parse_orf_tiff_info(&[]).is_none());
        assert!(parse_orf_tiff_info(b"not an orf").is_none());
    }

    #[test]
    fn fast_orf_bit_exact_on_real_sample() {
        let path = Path::new("/mnt/e/rawpicker/sample_raw/PB090191.ORF");
        if !path.is_file() {
            return;
        }
        let rawfile = crate::decode::open_raw_source(path).expect("open PB090191.ORF");
        let decoder = rawler::get_decoder(&rawfile).expect("get ORF rawler decoder");

        let t_rawler = Instant::now();
        let rawler_img = decoder
            .raw_image(&rawfile, &RawDecodeParams::default(), false)
            .expect("rawler ORF full decode");
        let rawler_ms = t_rawler.elapsed().as_secs_f64() * 1000.0;
        let rawler_pixels = match rawler_img.data {
            RawImageData::Integer(v) => v,
            RawImageData::Float(_) => panic!("expected integer ORF pixels"),
        };

        let t_dummy = Instant::now();
        let _dummy = decoder
            .raw_image(&rawfile, &RawDecodeParams::default(), true)
            .expect("rawler ORF dummy metadata");
        let dummy_meta_ms = t_dummy.elapsed().as_secs_f64() * 1000.0;

        let info = parse_orf_tiff_info(rawfile.buf()).expect("parse PB090191.ORF TIFF");
        let strip_end = info.strip_offset + info.strip_size;
        let padded_end = strip_end.saturating_add(16).min(rawfile.buf().len());
        let max_zero_pad = 16 - (padded_end - strip_end);
        let t_decode = Instant::now();
        let _decoded_only = decode_orf_compressed(
            &rawfile.buf()[info.strip_offset..padded_end],
            info.width,
            info.height,
            info.bps,
            max_zero_pad,
            None,
        )
        .expect("decode_orf_compressed timing");
        let decode_ms = t_decode.elapsed().as_secs_f64() * 1000.0;

        let t_fast = Instant::now();
        let fast_out = try_decode_orf_fast(&rawfile, decoder.as_ref(), None)
            .expect("fast_orf decode error")
            .expect("expected PB090191.ORF to hit fast_orf");
        let fast_ms = t_fast.elapsed().as_secs_f64() * 1000.0;

        assert_eq!(fast_out.raw_image.width, rawler_img.width);
        assert_eq!(fast_out.raw_image.height, rawler_img.height);
        assert_eq!(
            fast_out.pixels, rawler_pixels,
            "PB090191.ORF: fast_orf pixels diverged from rawler"
        );

        eprintln!(
            "[fast_orf benchmark] PB090191.ORF ({}x{}): rawler={rawler_ms:.1} ms, fast_orf={fast_ms:.1} ms (dummy_meta={dummy_meta_ms:.2} ms, decode={decode_ms:.1} ms), speedup={:.2}x",
            fast_out.raw_image.width,
            fast_out.raw_image.height,
            rawler_ms / fast_ms.max(0.001),
        );
    }
}
