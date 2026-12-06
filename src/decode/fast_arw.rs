//! Pure-Rust fast Sony ARW decoder covering:
//! 1. **Sony Lossless Tiled LJPEG (`compression == 7`, `cpp == 1`)**:
//!    - Zero-copy access to `rawfile.buf()` (eliminating `ArwDecoder`'s two full-file `as_vec()`
//!      62 MB copies via a minimal metadata prefix `RawSource` for `dummy = true` metadata).
//!    - Full flat `(tile_row, tile_col)` Rayon parallelism across all 512×512 tiles using safe
//!      disjoint mutable row slices (`Vec<Vec<&mut [u16]>>`), zero `unsafe`, zero per-tile pixel
//!      buffer allocation, and per-thread reusable [`FastLjpegDecoder`] (`try_for_each_init`).
//! 2. **Sony Uncompressed (`compression == 1`, `model != "DSC-R1"`)**:
//!    - Zero-copy parallel LE `u16` unpacking with periodic cancellation.
//! 3. **Sony ARW2 (`compression == 32767`, `bps == 8`)**:
//!    - Zero-copy parallel row decoding with 128-bit (`u128::from_le_bytes`) 16-pixel block
//!      extraction, 8 KiB L1D-resident even-indexed dither LUT matching `rawler::bits::LookupTable`,
//!      and safe `FastLsbBitReader` fallback for any hypothetical `imax == imin` block.
//!
//! All three paths are 100% bit-exact with `rawler 0.8.0`'s `ArwDecoder` and return `Ok(None)`
//! on unsupported variants (ARW6 wavelet, ARW1, SRF, A100, `cpp == 3` reduced-res YCbCr,
//! `DSC-R1`, 12-bit packed) for seamless fallback to `rawler`.

use std::sync::Arc;

use rawler::decoders::{Decoder, FormatHint, RawDecodeParams};
use rawler::rawsource::RawSource;
use rayon::prelude::*;

use crate::decode::fast_ljpeg::{FastLjpegDecoder, FastLjpegError};
use crate::decode::DecodeCancel;

const TAG_IMAGE_WIDTH: u16 = 0x0100;
const TAG_IMAGE_LENGTH: u16 = 0x0101;
const TAG_BITS_PER_SAMPLE: u16 = 0x0102;
const TAG_COMPRESSION: u16 = 0x0103;
const TAG_STRIP_OFFSETS: u16 = 0x0111;
const TAG_SAMPLES_PER_PIXEL: u16 = 0x0115;
const TAG_STRIP_BYTE_COUNTS: u16 = 0x0117;
const TAG_TILE_WIDTH: u16 = 0x0142;
const TAG_TILE_LENGTH: u16 = 0x0143;
const TAG_TILE_OFFSETS: u16 = 0x0144;
const TAG_SUB_IFDS: u16 = 0x014A;
const TAG_SONY_CURVE: u16 = 0x7010;
const TAG_SONY_OFFSET: u16 = 0x7200;
const TAG_SONY_LENGTH: u16 = 0x7201;
const TAG_DNG_PRIVATE_AREA: u16 = 0xC634;

const MAX_IFD_CHAIN: usize = 32;
const MAX_VISITED_IFDS: usize = 64;

/// Error returned by [`try_decode_arw_fast`].
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum FastArwError {
    /// Caller's generation changed mid-decode; caller must abort without falling back.
    Cancelled,
    /// Unexpected parse or decode error; caller should fall back seamlessly to `rawler`.
    Fallback(String),
}

/// Successful output from [`try_decode_arw_fast`].
pub struct FastArwOutput {
    /// Authoritative metadata obtained from `rawler` (`dummy = true`).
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
        let b = buf.get(off..off + 2)?;
        Some(match self {
            Self::Little => u16::from_le_bytes([b[0], b[1]]),
            Self::Big => u16::from_be_bytes([b[0], b[1]]),
        })
    }

    #[inline]
    fn u32(self, buf: &[u8], off: usize) -> Option<u32> {
        let b = buf.get(off..off + 4)?;
        Some(match self {
            Self::Little => u32::from_le_bytes([b[0], b[1], b[2], b[3]]),
            Self::Big => u32::from_be_bytes([b[0], b[1], b[2], b[3]]),
        })
    }
}

fn tiff_type_size(field_type: u16) -> Option<usize> {
    match field_type {
        1 | 2 | 6 | 7 => Some(1),    // BYTE, ASCII, SBYTE, UNDEFINED
        3 | 8 => Some(2),            // SHORT, SSHORT
        4 | 9 | 11 | 13 => Some(4),  // LONG, SLONG, FLOAT, IFD
        5 | 10 | 12 => Some(8),      // RATIONAL, SRATIONAL, DOUBLE
        _ => None,
    }
}

fn read_ifd_int(
    buf: &[u8],
    endian: Endian,
    entry_off: usize,
    field_type: u16,
    count: usize,
    idx: usize,
) -> Option<usize> {
    if idx >= count {
        return None;
    }
    let elem_size: usize = match field_type {
        1 | 7 => 1,
        3 => 2,
        4 | 13 => 4,
        _ => return None,
    };
    let total_bytes = count.checked_mul(elem_size)?;
    let data_off = if total_bytes <= 4 {
        entry_off + 8
    } else {
        endian.u32(buf, entry_off + 8)? as usize
    };
    let pos = data_off.checked_add(idx.checked_mul(elem_size)?)?;
    match elem_size {
        1 => Some(*buf.get(pos)? as usize),
        2 => Some(endian.u16(buf, pos)? as usize),
        4 => Some(endian.u32(buf, pos)? as usize),
        _ => None,
    }
}

fn read_ifd_bytes<'a>(
    buf: &'a [u8],
    endian: Endian,
    entry_off: usize,
    field_type: u16,
    count: usize,
) -> Option<&'a [u8]> {
    let elem_size = tiff_type_size(field_type)?;
    let total_bytes = count.checked_mul(elem_size)?;
    let data_off = if total_bytes <= 4 {
        entry_off + 8
    } else {
        endian.u32(buf, entry_off + 8)? as usize
    };
    let end = data_off.checked_add(total_bytes)?;
    buf.get(data_off..end)
}

#[derive(Debug)]
struct ArwTiffInfo {
    width: usize,
    height: usize,
    strip_offset: usize,
    strip_byte_count: usize,
    compression: u32,
    bits_per_sample: Option<usize>,
    samples_per_pixel: Option<usize>,
    tile_width: Option<usize>,
    tile_length: Option<usize>,
    tile_offsets: Option<Vec<usize>>,
    sony_curve: Option<[u32; 4]>,
    dng_private_offset: Option<u32>,
}

fn parse_raw_ifd_at(buf: &[u8], endian: Endian, off: usize) -> Option<ArwTiffInfo> {
    let num_entries = endian.u16(buf, off)? as usize;
    let entries_end = off
        .checked_add(2)?
        .checked_add(num_entries.checked_mul(12)?)?;
    if entries_end + 4 > buf.len() {
        return None;
    }

    let mut width: Option<usize> = None;
    let mut height: Option<usize> = None;
    let mut strip_offset: Option<usize> = None;
    let mut strip_byte_count: Option<usize> = None;
    let mut compression: Option<u32> = None;
    let mut bits_per_sample: Option<usize> = None;
    let mut samples_per_pixel: Option<usize> = None;
    let mut tile_width: Option<usize> = None;
    let mut tile_length: Option<usize> = None;
    let mut tile_offsets: Option<Vec<usize>> = None;
    let mut sony_curve: Option<[u32; 4]> = None;

    for i in 0..num_entries {
        let eoff = off + 2 + i * 12;
        let tag = endian.u16(buf, eoff)?;
        let ftype = endian.u16(buf, eoff + 2)?;
        let count = endian.u32(buf, eoff + 4)? as usize;

        match tag {
            TAG_IMAGE_WIDTH => width = read_ifd_int(buf, endian, eoff, ftype, count, 0),
            TAG_IMAGE_LENGTH => height = read_ifd_int(buf, endian, eoff, ftype, count, 0),
            TAG_BITS_PER_SAMPLE => {
                bits_per_sample = read_ifd_int(buf, endian, eoff, ftype, count, 0);
            }
            TAG_COMPRESSION => {
                compression = read_ifd_int(buf, endian, eoff, ftype, count, 0)
                    .and_then(|v| u32::try_from(v).ok());
            }
            TAG_STRIP_OFFSETS => strip_offset = read_ifd_int(buf, endian, eoff, ftype, count, 0),
            TAG_SAMPLES_PER_PIXEL => {
                samples_per_pixel = read_ifd_int(buf, endian, eoff, ftype, count, 0);
            }
            TAG_STRIP_BYTE_COUNTS => {
                strip_byte_count = read_ifd_int(buf, endian, eoff, ftype, count, 0);
            }
            TAG_TILE_WIDTH => tile_width = read_ifd_int(buf, endian, eoff, ftype, count, 0),
            TAG_TILE_LENGTH => tile_length = read_ifd_int(buf, endian, eoff, ftype, count, 0),
            TAG_TILE_OFFSETS if count > 0 && count <= 65_536 => {
                let mut offs = Vec::with_capacity(count);
                let mut ok = true;
                for k in 0..count {
                    if let Some(v) = read_ifd_int(buf, endian, eoff, ftype, count, k) {
                        offs.push(v);
                    } else {
                        ok = false;
                        break;
                    }
                }
                if ok {
                    tile_offsets = Some(offs);
                }
            }
            TAG_SONY_CURVE if count >= 4 => {
                if let (Some(c0), Some(c1), Some(c2), Some(c3)) = (
                    read_ifd_int(buf, endian, eoff, ftype, count, 0),
                    read_ifd_int(buf, endian, eoff, ftype, count, 1),
                    read_ifd_int(buf, endian, eoff, ftype, count, 2),
                    read_ifd_int(buf, endian, eoff, ftype, count, 3),
                ) {
                    sony_curve = Some([c0 as u32, c1 as u32, c2 as u32, c3 as u32]);
                }
            }
            _ => {}
        }
    }

    let strip_offset = strip_offset?;
    Some(ArwTiffInfo {
        width: width?,
        height: height?,
        strip_offset,
        strip_byte_count: strip_byte_count?,
        compression: compression?,
        bits_per_sample,
        samples_per_pixel,
        tile_width,
        tile_length,
        tile_offsets,
        sony_curve,
        dng_private_offset: None,
    })
}

/// Lightweight TIFF scan matching `rawler::decoders::arw`'s `find_ifds_with_tag(StripOffsets)`
/// traversal order (root IFD chain -> each IFD's `SubIFDs`) plus `DNGPrivateArea`.
fn parse_arw_tiff_info(buf: &[u8]) -> Option<ArwTiffInfo> {
    if buf.len() < 8 {
        return None;
    }
    let endian = match (buf[0], buf[1]) {
        (b'I', b'I') => Endian::Little,
        (b'M', b'M') => Endian::Big,
        _ => return None,
    };
    if endian.u16(buf, 2)? != 42 {
        return None;
    }
    let mut cur_off = endian.u32(buf, 4)?;
    let mut visited = [0u32; MAX_VISITED_IFDS];
    let mut visited_len = 0usize;

    let mut found_raw: Option<ArwTiffInfo> = None;
    let mut dng_private_offset: Option<u32> = None;

    for _ in 0..MAX_IFD_CHAIN {
        if cur_off == 0
            || visited[..visited_len].contains(&cur_off)
            || visited_len >= MAX_VISITED_IFDS
        {
            break;
        }
        visited[visited_len] = cur_off;
        visited_len += 1;

        let off = cur_off as usize;
        let num_entries = endian.u16(buf, off)? as usize;
        let entries_end = off
            .checked_add(2)?
            .checked_add(num_entries.checked_mul(12)?)?;
        if entries_end + 4 > buf.len() {
            break;
        }

        let mut has_strip = false;
        let mut sub_ifds = Vec::new();
        for i in 0..num_entries {
            let eoff = off + 2 + i * 12;
            let tag = endian.u16(buf, eoff)?;
            let ftype = endian.u16(buf, eoff + 2)?;
            let count = endian.u32(buf, eoff + 4)? as usize;

            if tag == TAG_STRIP_OFFSETS {
                has_strip = true;
            } else if tag == TAG_DNG_PRIVATE_AREA && dng_private_offset.is_none() && count >= 4 {
                if let Some(bytes) = read_ifd_bytes(buf, endian, eoff, ftype, count) {
                    if bytes.len() >= 4 {
                        dng_private_offset =
                            Some(u32::from_le_bytes([bytes[0], bytes[1], bytes[2], bytes[3]]));
                    }
                }
            } else if tag == TAG_SUB_IFDS && count <= 16 {
                for k in 0..count {
                    if let Some(ptr) = read_ifd_int(buf, endian, eoff, ftype, count, k) {
                        if let Ok(ptr32) = u32::try_from(ptr) {
                            sub_ifds.push(ptr32);
                        }
                    }
                }
            }
        }

        if found_raw.is_none() && has_strip {
            found_raw = parse_raw_ifd_at(buf, endian, off);
        }
        if found_raw.is_none() {
            for sub_off in sub_ifds {
                if sub_off != 0 && !visited[..visited_len].contains(&sub_off) {
                    if let Some(raw_info) = parse_raw_ifd_at(buf, endian, sub_off as usize) {
                        found_raw = Some(raw_info);
                        break;
                    }
                }
            }
        }

        cur_off = endian.u32(buf, entries_end).unwrap_or(0);
    }

    let mut info = found_raw?;
    info.dng_private_offset = dng_private_offset;
    Some(info)
}

/// Computes the smallest file prefix length guaranteed to cover every byte read by
/// `ArwDecoder::raw_image(..., dummy = true)`:
/// - `StripOffsets[0]` (so `file.subview_until_eof(offset)` succeeds)
/// - The single `DNGPrivateArea` little-endian IFD and all of its out-of-line entry payloads
/// - The encrypted `SR2SubIFD` slice `SonyOffset .. SonyOffset + SonyLength`
///
/// Returns `Some(prefix_len)` only when `prefix_len < buf.len() / 2` so passing a prefix
/// `RawSource` avoids `ArwDecoder`'s two full-file `file.as_vec()` copies (~124 MB on A7R V).
fn compute_arw_prefix_len(buf: &[u8], info: &ArwTiffInfo) -> Option<usize> {
    let priv_off = info.dng_private_offset? as usize;
    let mut max_end = info.strip_offset;
    let mut sony_offset: Option<usize> = None;
    let mut sony_length: Option<usize> = None;

    // `ArwDecoder::get_params` parses a single IFD via `IFD::new(..., Endian::Little, &[])`.
    let endian = Endian::Little;
    let num_entries = endian.u16(buf, priv_off)? as usize;
    let entries_end = priv_off
        .checked_add(2)?
        .checked_add(num_entries.checked_mul(12)?)?;
    let ifd_end = entries_end.checked_add(4)?;
    if ifd_end > buf.len() {
        return None;
    }
    max_end = max_end.max(ifd_end);

    for i in 0..num_entries {
        let eoff = priv_off + 2 + i * 12;
        let tag = endian.u16(buf, eoff)?;
        let ftype = endian.u16(buf, eoff + 2)?;
        let count = endian.u32(buf, eoff + 4)? as usize;
        let elem_size = tiff_type_size(ftype)?;
        let byte_len = count.checked_mul(elem_size)?;
        if byte_len > 4 {
            let val_off = endian.u32(buf, eoff + 8)? as usize;
            let val_end = val_off.checked_add(byte_len)?;
            if val_end > buf.len() {
                return None;
            }
            max_end = max_end.max(val_end);
        }
        if tag == TAG_SONY_OFFSET && sony_offset.is_none() {
            sony_offset = read_ifd_int(buf, endian, eoff, ftype, count, 0);
        } else if tag == TAG_SONY_LENGTH && sony_length.is_none() {
            sony_length = read_ifd_int(buf, endian, eoff, ftype, count, 0);
        }
    }

    let sony_end = sony_offset?.checked_add(sony_length?)?;
    if sony_end > buf.len() {
        return None;
    }
    max_end = max_end.max(sony_end);

    if max_end <= buf.len() && max_end < buf.len() / 2 {
        Some(max_end)
    } else {
        None
    }
}

/// Fetches authoritative `rawler::RawImage` metadata (`dummy = true`), using a compact prefix
/// `RawSource` whenever safe so `ArwDecoder`'s internal `file.as_vec()` copies only the header
/// instead of the entire 60+ MB RAW file.
fn fetch_arw_dummy_metadata(
    rawfile: &RawSource,
    decoder: &dyn Decoder,
    info: &ArwTiffInfo,
) -> Result<rawler::RawImage, FastArwError> {
    let params = RawDecodeParams::default();
    // Skip prefix truncation for Uncompressed (compression == 1) because `rawler`'s
    // `decompress_16le` checks `src.len() < width * height * 2` even when `dummy == true`.
    if info.compression != 1 {
        if let Some(prefix_len) = compute_arw_prefix_len(rawfile.buf(), info) {
            let prefix_src =
                RawSource::new_from_shared_vec(Arc::new(rawfile.buf()[..prefix_len].to_vec()));
            if let Ok(raw_image) = decoder.raw_image(&prefix_src, &params, true) {
                return Ok(raw_image);
            }
        }
    }
    decoder
        .raw_image(rawfile, &params, true)
        .map_err(|e| FastArwError::Fallback(format!("rawler ARW dummy metadata failed: {e}")))
}

#[inline]
fn map_ljpeg_err(err: FastLjpegError) -> FastArwError {
    match err {
        FastLjpegError::Cancelled => FastArwError::Cancelled,
        other => FastArwError::Fallback(other.to_string()),
    }
}

/// Path 1: Sony Lossless Tiled LJPEG (`compression == 7`, `cpp == 1`, 512×512 tiles of 256×256×4).
fn decode_arw_ljpeg_tiled<'a>(
    buf: &'a [u8],
    width: usize,
    height: usize,
    twidth: usize,
    tlength: usize,
    tile_offsets: &[usize],
    cancel: Option<DecodeCancel<'_>>,
) -> Result<Vec<u16>, FastArwError> {
    if twidth != 512 || tlength != 512 || width == 0 || height == 0 {
        return Err(FastArwError::Fallback(format!(
            "unsupported ARW LJPEG tile geometry {twidth}x{tlength} for {width}x{height}"
        )));
    }
    if width % twidth != 0 || height % tlength != 0 {
        return Err(FastArwError::Fallback(format!(
            "ARW LJPEG dimensions {width}x{height} not divisible by tile {twidth}x{tlength}"
        )));
    }
    let coltiles = width / twidth;
    let rowtiles = height / tlength;
    let num_tiles = coltiles
        .checked_mul(rowtiles)
        .ok_or_else(|| FastArwError::Fallback("ARW tile count overflow".to_string()))?;
    if tile_offsets.len() != num_tiles {
        return Err(FastArwError::Fallback(format!(
            "ARW tile offsets count {} != expected {num_tiles}",
            tile_offsets.len()
        )));
    }
    for (i, &off) in tile_offsets.iter().enumerate() {
        if off >= buf.len() {
            return Err(FastArwError::Fallback(format!(
                "ARW tile {i} offset {off} out of bounds"
            )));
        }
    }

    let total_pixels = width
        .checked_mul(height)
        .ok_or_else(|| FastArwError::Fallback("ARW image size overflow".to_string()))?;
    let mut pixels = vec![0u16; total_pixels];

    // Partition `pixels` into `num_tiles` disjoint tiles, each owning `tlength` mutable slices
    // of length `twidth`, enabling full flat `(tile_row, tile_col)` Rayon parallelism with
    // zero `unsafe` and zero intermediate per-tile pixel buffers.
    let mut tile_rows: Vec<Vec<&mut [u16]>> = (0..num_tiles)
        .map(|_| Vec::with_capacity(tlength))
        .collect();
    for (tr, strip) in pixels.chunks_exact_mut(width * tlength).enumerate() {
        let tile_base = tr * coltiles;
        for row_slice in strip.chunks_exact_mut(width) {
            for (tc, chunk) in row_slice.chunks_exact_mut(twidth).enumerate() {
                tile_rows[tile_base + tc].push(chunk);
            }
        }
    }

    let expected_w = twidth / 2;
    let expected_h = tlength / 2;

    tile_rows
        .par_iter_mut()
        .enumerate()
        .try_for_each_init(
            || Box::new(FastLjpegDecoder::<'a>::empty()),
            |dec, (tile_idx, rows)| -> Result<(), FastArwError> {
                if cancel.is_some_and(DecodeCancel::is_cancelled) {
                    return Err(FastArwError::Cancelled);
                }
                let off = tile_offsets[tile_idx];
                let tile_src = buf.get(off..).ok_or_else(|| {
                    FastArwError::Fallback(format!("ARW tile {tile_idx} out of bounds"))
                })?;
                dec.parse_into(tile_src).map_err(map_ljpeg_err)?;
                if dec.header.width != expected_w
                    || dec.header.height != expected_h
                    || dec.header.components != 4
                    || dec.header.predictor != 1
                    || dec.header.point_transform != 0
                {
                    return Err(FastArwError::Fallback(format!(
                        "ARW tile {tile_idx} unexpected LJPEG header: {:?}",
                        dec.header
                    )));
                }
                dec.decode_arw_tile_rggb_rows(rows, cancel)
                    .map_err(map_ljpeg_err)
            },
        )?;

    Ok(pixels)
}

/// Path 2: Sony Uncompressed 16-bit LE (`compression == 1`, `model != "DSC-R1"`).
fn decode_arw_uncompressed_16le(
    src: &[u8],
    width: usize,
    height: usize,
    cancel: Option<DecodeCancel<'_>>,
) -> Result<Vec<u16>, FastArwError> {
    let total_pixels = width
        .checked_mul(height)
        .ok_or_else(|| FastArwError::Fallback("ARW uncompressed size overflow".to_string()))?;
    let row_bytes = width
        .checked_mul(2)
        .ok_or_else(|| FastArwError::Fallback("ARW row bytes overflow".to_string()))?;
    let need_bytes = row_bytes
        .checked_mul(height)
        .ok_or_else(|| FastArwError::Fallback("ARW byte size overflow".to_string()))?;
    if src.len() < need_bytes {
        return Err(FastArwError::Fallback(format!(
            "ARW uncompressed buffer too short ({} < {need_bytes})",
            src.len()
        )));
    }

    let mut pixels = vec![0u16; total_pixels];
    pixels
        .par_chunks_exact_mut(width)
        .enumerate()
        .try_for_each(|(row, dst_row)| -> Result<(), FastArwError> {
            if (row & 127) == 0 && cancel.is_some_and(DecodeCancel::is_cancelled) {
                return Err(FastArwError::Cancelled);
            }
            let src_row = &src[row * row_bytes..(row + 1) * row_bytes];
            for (dst, chunk) in dst_row.iter_mut().zip(src_row.chunks_exact(2)) {
                *dst = u16::from_le_bytes([chunk[0], chunk[1]]);
            }
            Ok(())
        })?;

    Ok(pixels)
}

/// 8 KiB L1D-resident ARW2 curve + dither lookup table matching
/// `rawler::decoders::arw::ArwDecoder::calculate_curve` and `rawler::bits::LookupTable::dither`.
///
/// Since ARW2 only ever queries even indices `(val << 1)` for `val ∈ 0..=2047`, storing only the
/// 2048 even entries `(base, delta)` halves the cache footprint (8 KiB) with zero shift overhead.
struct FastArw2Curve {
    even_table: [(u16, u16); 2048],
}

impl FastArw2Curve {
    fn from_sony_curve(raw_curve: [u32; 4]) -> Result<Self, FastArwError> {
        let mut curve: [usize; 6] = [0, 0, 0, 0, 0, 4095];
        for i in 0..4 {
            curve[i + 1] = ((raw_curve[i] >> 2) & 0x0FFF) as usize;
        }
        let mut out = [0u16; 4096];
        for i in 0..5 {
            let step = 1u16 << i;
            for j in (curve[i] + 1)..(curve[i + 1] + 1) {
                out[j] = out[j - 1].checked_add(step).ok_or_else(|| {
                    FastArwError::Fallback("ARW2 SonyCurve accumulation overflow".to_string())
                })?;
            }
        }

        let mut even_table = [(0u16, 0u16); 2048];
        for val in 0..2048 {
            let i = val << 1;
            let center = out[i];
            let lower = if i > 0 { out[i - 1] } else { center };
            let upper = out[i + 1]; // i <= 4094 < 4095
            let delta = upper.checked_sub(lower).ok_or_else(|| {
                FastArwError::Fallback("ARW2 non-monotonic SonyCurve".to_string())
            })?;
            let adj = (delta as u32 + 2) / 4;
            let base = if center == 0 {
                0
            } else {
                center.checked_sub(adj as u16).ok_or_else(|| {
                    FastArwError::Fallback("ARW2 curve base underflow".to_string())
                })?
            };
            even_table[val] = (base, delta);
        }

        Ok(Self { even_table })
    }

    /// Exact match for `rawler::bits::LookupTable::dither((val << 1) as u16, rand)`.
    #[inline(always)]
    fn dither_even(&self, val: usize, rand: &mut u32) -> u16 {
        let (sbase, sdelta) = self.even_table[val];
        let base = sbase as u32;
        let delta = sdelta as u32;
        let pixel = base + ((delta * (*rand & 2047) + 1024) >> 12);
        *rand = 15700u32
            .wrapping_mul(*rand & 65535)
            .wrapping_add(*rand >> 16);
        pixel as u16
    }
}

/// 64-bit LSB-first bit reader matching `rawler::pumps::BitPumpLSB`, used as a safe fallback
/// inside `decode_arw2_row` if a malformed/exotic block ever has `imax == imin`.
struct FastLsbBitReader<'a> {
    data: &'a [u8],
    pos: usize,
    bits: u64,
    nbits: u32,
}

impl<'a> FastLsbBitReader<'a> {
    #[inline(always)]
    fn new(data: &'a [u8]) -> Self {
        Self {
            data,
            pos: 0,
            bits: 0,
            nbits: 0,
        }
    }

    #[inline(always)]
    fn refill(&mut self) -> Result<(), FastArwError> {
        if self.pos + 4 <= self.data.len() {
            let b = &self.data[self.pos..self.pos + 4];
            let w = u32::from_le_bytes([b[0], b[1], b[2], b[3]]) as u64;
            self.bits |= w << self.nbits;
            self.pos += 4;
            self.nbits += 32;
            Ok(())
        } else if self.pos < self.data.len() {
            let mut w = 0u64;
            let mut shift = 0u32;
            while self.pos < self.data.len() {
                w |= (self.data[self.pos] as u64) << shift;
                self.pos += 1;
                shift += 8;
            }
            self.bits |= w << self.nbits;
            self.nbits += shift;
            Ok(())
        } else {
            Err(FastArwError::Fallback(
                "ARW2 LSB bitstream unexpectedly exhausted".to_string(),
            ))
        }
    }

    #[inline(always)]
    fn peek_bits(&mut self, n: u32) -> Result<u32, FastArwError> {
        if n > self.nbits {
            self.refill()?;
            if n > self.nbits {
                return Err(FastArwError::Fallback(
                    "ARW2 LSB bitstream truncated".to_string(),
                ));
            }
        }
        Ok((self.bits & ((1u64 << n) - 1)) as u32)
    }

    #[inline(always)]
    fn get_bits(&mut self, n: u32) -> Result<u32, FastArwError> {
        let v = self.peek_bits(n)?;
        self.bits >>= n;
        self.nbits -= n;
        Ok(v)
    }
}

#[cold]
#[inline(never)]
fn decode_arw2_row_lsb_fallback(
    row_src: &[u8],
    row_out: &mut [u16],
    curve: &FastArw2Curve,
) -> Result<(), FastArwError> {
    let mut reader = FastLsbBitReader::new(row_src);
    let mut random = reader.peek_bits(16)?;
    for out32 in row_out.chunks_exact_mut(32) {
        for j in 0..2 {
            let max = reader.get_bits(11)?;
            let min = reader.get_bits(11)?;
            if max < min {
                return Err(FastArwError::Fallback(
                    "ARW2 block max < min".to_string(),
                ));
            }
            let delta = max - min;
            let delta_shift = (32 - delta.leading_zeros()).saturating_sub(7);
            let imax = reader.get_bits(4)? as usize;
            let imin = reader.get_bits(4)? as usize;

            for i in 0..16 {
                let val = if i == imax {
                    max
                } else if i == imin {
                    min
                } else {
                    ((reader.get_bits(7)? << delta_shift) + min).min(0x7FF)
                };
                out32[j + (i * 2)] = curve.dither_even(val as usize, &mut random);
            }
        }
    }
    Ok(())
}

#[inline]
fn decode_arw2_row(
    row_src: &[u8],
    row_out: &mut [u16],
    curve: &FastArw2Curve,
) -> Result<(), FastArwError> {
    debug_assert!(row_out.len() % 32 == 0);
    debug_assert!(row_src.len() >= row_out.len());
    let mut random = u16::from_le_bytes([row_src[0], row_src[1]]) as u32;

    for (block_idx, out32) in row_out.chunks_exact_mut(32).enumerate() {
        let block_off = block_idx * 32;
        for j in 0..2 {
            let off = block_off + j * 16;
            let b = &row_src[off..off + 16];
            let mut word = u128::from_le_bytes([
                b[0], b[1], b[2], b[3], b[4], b[5], b[6], b[7], b[8], b[9], b[10], b[11], b[12],
                b[13], b[14], b[15],
            ]);
            let max = (word & 0x7FF) as u32;
            let min = ((word >> 11) & 0x7FF) as u32;
            let imax = ((word >> 22) & 0xF) as usize;
            let imin = ((word >> 26) & 0xF) as usize;

            if max < min {
                return Err(FastArwError::Fallback(
                    "ARW2 block max < min".to_string(),
                ));
            }
            if imax == imin {
                return decode_arw2_row_lsb_fallback(row_src, row_out, curve);
            }

            let delta = max - min;
            let delta_shift = (32 - delta.leading_zeros()).saturating_sub(7);
            word >>= 30;

            for i in 0..16 {
                let val = if i == imax {
                    max
                } else if i == imin {
                    min
                } else {
                    let bits7 = (word & 0x7F) as u32;
                    word >>= 7;
                    ((bits7 << delta_shift) + min).min(0x7FF)
                };
                out32[j + (i * 2)] = curve.dither_even(val as usize, &mut random);
            }
        }
    }

    Ok(())
}

/// Path 3: Sony ARW2 (`compression == 32767`, `bps == 8`, 8-bit/pixel 32-pixel blocks).
fn decode_arw2_fast(
    src: &[u8],
    width: usize,
    height: usize,
    curve: &FastArw2Curve,
    cancel: Option<DecodeCancel<'_>>,
) -> Result<Vec<u16>, FastArwError> {
    if width == 0 || height == 0 || width % 32 != 0 {
        return Err(FastArwError::Fallback(format!(
            "unsupported ARW2 dimensions {width}x{height}"
        )));
    }
    let total_pixels = width
        .checked_mul(height)
        .ok_or_else(|| FastArwError::Fallback("ARW2 size overflow".to_string()))?;
    if src.len() < total_pixels {
        return Err(FastArwError::Fallback(format!(
            "ARW2 buffer too short ({} < {total_pixels})",
            src.len()
        )));
    }

    let mut pixels = vec![0u16; total_pixels];
    pixels
        .par_chunks_exact_mut(width)
        .enumerate()
        .try_for_each(|(row, row_out)| -> Result<(), FastArwError> {
            if (row & 127) == 0 && cancel.is_some_and(DecodeCancel::is_cancelled) {
                return Err(FastArwError::Cancelled);
            }
            decode_arw2_row(&src[row * width..], row_out, curve)
        })?;

    Ok(pixels)
}

/// Attempts to decode a Sony ARW file via one of the three zero-copy parallel fast paths
/// (Lossless Tiled LJPEG, Uncompressed 16-bit LE, or ARW2), fetching authoritative metadata
/// from `rawler` (`dummy = true`) without copying the full 60+ MB file.
///
/// Returns:
/// - `Ok(Some(FastArwOutput))` when eligible and decoded cleanly.
/// - `Ok(None)` when not an eligible ARW variant (caller falls back to `rawler`).
/// - `Err(FastArwError::Fallback(_))` on unexpected error (caller falls back to `rawler`).
/// - `Err(FastArwError::Cancelled)` when cancelled via `cancel`.
pub fn try_decode_arw_fast(
    rawfile: &RawSource,
    decoder: &dyn Decoder,
    cancel: Option<DecodeCancel<'_>>,
) -> Result<Option<FastArwOutput>, FastArwError> {
    if cancel.is_some_and(DecodeCancel::is_cancelled) {
        return Err(FastArwError::Cancelled);
    }

    if decoder.format_hint() != FormatHint::ARW {
        return Ok(None);
    }

    let buf = rawfile.buf();
    let Some(info) = parse_arw_tiff_info(buf) else {
        return Ok(None);
    };

    // Fast pre-gate before `dummy = true` metadata extraction so ARW6 (32766), reduced-res
    // YCbCr (`cpp == 3`), ARW1, or 12-bit packed files exit immediately.
    let eligible_compression = match info.compression {
        1 => info.width > 0 && info.height > 0,
        7 => {
            info.samples_per_pixel == Some(1)
                && info.tile_width == Some(512)
                && info.tile_length == Some(512)
                && info.tile_offsets.is_some()
                && info.width > 0
                && info.height > 0
                && info.width % 512 == 0
                && info.height % 512 == 0
        }
        32767 => {
            // Note: `camera.bps` can override TIFF BitsPerSample (e.g. ILCE-7SM3 / ILCE-7RM5
            // set `bps = 8` in cameras.toml), so pre-check `width * height == strip_byte_count`
            // and verify exact `bps == 8` after metadata fetch.
            info.width > 0
                && info.height > 0
                && info.width % 32 == 0
                && info.width.checked_mul(info.height) == Some(info.strip_byte_count)
                && info.sony_curve.is_some()
        }
        _ => false,
    };
    if !eligible_compression {
        return Ok(None);
    }

    let mut raw_image = fetch_arw_dummy_metadata(rawfile, decoder, &info)?;

    if raw_image.cpp != 1 || raw_image.width != info.width || raw_image.height != info.height {
        return Ok(None);
    }

    if cancel.is_some_and(DecodeCancel::is_cancelled) {
        return Err(FastArwError::Cancelled);
    }

    let pixels = match info.compression {
        7 => {
            let Some(tile_offsets) = info.tile_offsets.as_deref() else {
                return Ok(None);
            };
            let (Some(tw), Some(tl)) = (info.tile_width, info.tile_length) else {
                return Ok(None);
            };
            decode_arw_ljpeg_tiled(buf, info.width, info.height, tw, tl, tile_offsets, cancel)?
        }
        1 => {
            if raw_image.camera.model == "DSC-R1" {
                return Ok(None);
            }
            let Some(src) = buf.get(info.strip_offset..) else {
                return Ok(None);
            };
            decode_arw_uncompressed_16le(src, info.width, info.height, cancel)?
        }
        32767 => {
            let Some(bps) = raw_image.camera.bps.or(info.bits_per_sample) else {
                return Ok(None);
            };
            if bps != 8
                || info
                    .width
                    .checked_mul(info.height)
                    .and_then(|n| n.checked_mul(bps))
                    != info.strip_byte_count.checked_mul(8)
            {
                return Ok(None);
            }
            let Some(raw_curve) = info.sony_curve else {
                return Ok(None);
            };
            let curve = FastArw2Curve::from_sony_curve(raw_curve)?;
            let Some(src) = buf.get(info.strip_offset..) else {
                return Ok(None);
            };
            decode_arw2_fast(src, info.width, info.height, &curve, cancel)?
        }
        _ => return Ok(None),
    };

    crate::decode::recompute_black_level_from_areas(&mut raw_image, &pixels);

    Ok(Some(FastArwOutput { raw_image, pixels }))
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::decode::fast_ljpeg::test_util::encode_ljpeg;
    use rawler::RawImageData;
    use std::path::Path;
    use std::time::Instant;

    /// Exact inverse/forward XOR stream cipher matching `rawler::decoders::arw::ArwDecoder::sony_decrypt`.
    fn sony_xor_crypt(data: &[u8], key: u32) -> Vec<u8> {
        assert_eq!(data.len() % 4, 0);
        let mut pad = [0u32; 128];
        let mut mkey = key;
        for p in 0..4 {
            mkey = mkey.wrapping_mul(48828125).wrapping_add(1);
            pad[p] = mkey;
        }
        pad[3] = (pad[3] << 1) | ((pad[0] ^ pad[2]) >> 31);
        for p in 4..127 {
            pad[p] = ((pad[p - 4] ^ pad[p - 2]) << 1) | ((pad[p - 3] ^ pad[p - 1]) >> 31);
        }
        for p in 0..127 {
            pad[p] = u32::from_be(pad[p]);
        }

        let mut out = Vec::with_capacity(data.len());
        for i in 0..(data.len() / 4) {
            let p = i + 127;
            pad[p & 127] = pad[(p + 1) & 127] ^ pad[(p + 1 + 64) & 127];
            let word = u32::from_le_bytes([
                data[i * 4],
                data[i * 4 + 1],
                data[i * 4 + 2],
                data[i * 4 + 3],
            ]) ^ pad[p & 127];
            out.extend_from_slice(&word.to_le_bytes());
        }
        out
    }

    struct IfdEntrySpec {
        tag: u16,
        ftype: u16,
        count: u32,
        data: Vec<u8>,
    }

    fn write_le_ifd(buf: &mut Vec<u8>, entries: &[IfdEntrySpec], corr: i32) -> u32 {
        // Align to 4 bytes
        while buf.len() % 4 != 0 {
            buf.push(0);
        }
        let ifd_start = buf.len() as u32;
        let n = entries.len();
        buf.extend_from_slice(&(n as u16).to_le_bytes());
        let entries_base = buf.len();
        buf.resize(entries_base + n * 12 + 4, 0); // entries + next_ifd=0

        for (i, e) in entries.iter().enumerate() {
            let eoff = entries_base + i * 12;
            buf[eoff..eoff + 2].copy_from_slice(&e.tag.to_le_bytes());
            buf[eoff + 2..eoff + 4].copy_from_slice(&e.ftype.to_le_bytes());
            buf[eoff + 4..eoff + 8].copy_from_slice(&e.count.to_le_bytes());
            if e.data.len() <= 4 {
                buf[eoff + 8..eoff + 8 + e.data.len()].copy_from_slice(&e.data);
            } else {
                while buf.len() % 4 != 0 {
                    buf.push(0);
                }
                let val_off = (buf.len() as i32 - corr) as u32;
                buf[eoff + 8..eoff + 12].copy_from_slice(&val_off.to_le_bytes());
                buf.extend_from_slice(&e.data);
            }
        }
        ifd_start
    }

    enum SyntheticArwPayload {
        TiledLjpeg {
            tile_width: usize,
            tile_length: usize,
            tiles: Vec<Vec<u8>>,
        },
        Uncompressed16Le(Vec<u8>),
        Arw2 {
            sony_curve: [u16; 4],
            data: Vec<u8>,
        },
    }

    /// Builds a minimal, fully compliant Sony `ILCE-7RM5` ARW binary recognized by `rawler::get_decoder`.
    fn build_synthetic_arw(width: usize, height: usize, payload: SyntheticArwPayload) -> Vec<u8> {
        let mut buf = Vec::new();
        // TIFF Little-Endian header ("II", 42, IFD0 offset placeholder)
        buf.extend_from_slice(b"II");
        buf.extend_from_slice(&42u16.to_le_bytes());
        buf.extend_from_slice(&0u32.to_le_bytes());

        // 1. Exif IFD with minimal valid Sony MakerNote ("SONY DSC \0\0\0" + 0-entry IFD)
        let mut mn_bytes = b"SONY DSC \0\0\0".to_vec();
        mn_bytes.extend_from_slice(&[0u8; 6]); // 0 entries + next_ifd=0
        let exif_ifd_off = write_le_ifd(
            &mut buf,
            &[IfdEntrySpec {
                tag: 0x927C, // MakerNotes
                ftype: 7,    // UNDEFINED
                count: mn_bytes.len() as u32,
                data: mn_bytes,
            }],
            0,
        );

        // 2. Encrypted SR2SubIFD (BlackLevel2, SonyRGGB, WhiteLevel)
        while buf.len() % 4 != 0 {
            buf.push(0);
        }
        let sony_offset = buf.len() as u32;
        let sony_key: u32 = 0x1234_5678;
        let mut sr2_plain = Vec::new();
        let bl_bytes: Vec<u8> = [512u16, 512, 512, 512]
            .iter()
            .flat_map(|v| v.to_le_bytes())
            .collect();
        let wb_bytes: Vec<u8> = [2048u16, 1024, 1024, 1536]
            .iter()
            .flat_map(|v| v.to_le_bytes())
            .collect();
        let wl_bytes: Vec<u8> = [16300u16, 16300, 16300, 16300]
            .iter()
            .flat_map(|v| v.to_le_bytes())
            .collect();
        // `ArwDecoder::get_params` passes `corr = -(sony_offset as i32)` when reading SR2SubIFD,
        // so out-of-line entry offsets inside `sr2_plain` must be stored as `local_off + sony_offset`.
        write_le_ifd(
            &mut sr2_plain,
            &[
                IfdEntrySpec {
                    tag: 0x7310, // BlackLevel2
                    ftype: 3,
                    count: 4,
                    data: bl_bytes,
                },
                IfdEntrySpec {
                    tag: 0x7313, // SonyRGGB
                    ftype: 3,
                    count: 4,
                    data: wb_bytes,
                },
                IfdEntrySpec {
                    tag: 0x787F, // WhiteLevel
                    ftype: 3,
                    count: 4,
                    data: wl_bytes,
                },
            ],
            -(sony_offset as i32),
        );
        while sr2_plain.len() % 4 != 0 {
            sr2_plain.push(0);
        }
        let sr2_enc = sony_xor_crypt(&sr2_plain, sony_key);
        let sony_length = sr2_enc.len() as u32;
        buf.extend_from_slice(&sr2_enc);

        // 3. DNGPrivateArea LE IFD pointing to encrypted SR2SubIFD
        let priv_ifd_off = write_le_ifd(
            &mut buf,
            &[
                IfdEntrySpec {
                    tag: TAG_SONY_OFFSET,
                    ftype: 4,
                    count: 1,
                    data: sony_offset.to_le_bytes().to_vec(),
                },
                IfdEntrySpec {
                    tag: TAG_SONY_LENGTH,
                    ftype: 4,
                    count: 1,
                    data: sony_length.to_le_bytes().to_vec(),
                },
                IfdEntrySpec {
                    tag: 0x7221, // SonyKey
                    ftype: 7,    // UNDEFINED
                    count: 4,
                    data: sony_key.to_le_bytes().to_vec(),
                },
            ],
            0,
        );

        // 4. Write RAW SubIFD + IFD0 BEFORE the bulk raw payload so `prefix_len < buf.len() / 2`!
        // Reserve a known offset for the payload right after SubIFD and IFD0.
        // We compute exact offsets by writing SubIFD first with placeholder offsets, then IFD0,
        // then appending payload and patching offsets.
        let (compression, bps, raw_entries_base, payload_bytes, tile_rel_offsets) = match payload {
            SyntheticArwPayload::TiledLjpeg {
                tile_width,
                tile_length,
                tiles,
            } => {
                let mut blob = Vec::new();
                let mut rel_offs = Vec::with_capacity(tiles.len());
                for t in tiles {
                    rel_offs.push(blob.len() as u32);
                    blob.extend_from_slice(&t);
                }
                (
                    7u16,
                    16u16,
                    vec![
                        IfdEntrySpec {
                            tag: TAG_TILE_WIDTH,
                            ftype: 4,
                            count: 1,
                            data: (tile_width as u32).to_le_bytes().to_vec(),
                        },
                        IfdEntrySpec {
                            tag: TAG_TILE_LENGTH,
                            ftype: 4,
                            count: 1,
                            data: (tile_length as u32).to_le_bytes().to_vec(),
                        },
                    ],
                    blob,
                    Some(rel_offs),
                )
            }
            SyntheticArwPayload::Uncompressed16Le(blob) => (1u16, 16u16, Vec::new(), blob, None),
            SyntheticArwPayload::Arw2 { sony_curve, data } => {
                let curve_bytes: Vec<u8> = sony_curve
                    .iter()
                    .flat_map(|v| v.to_le_bytes())
                    .collect();
                (
                    32767u16,
                    8u16,
                    vec![IfdEntrySpec {
                        tag: TAG_SONY_CURVE,
                        ftype: 3,
                        count: 4,
                        data: curve_bytes,
                    }],
                    data,
                    None,
                )
            }
        };

        // Reserve RAW SubIFD entries with placeholder strip/tile offsets, then patch once payload starts.
        let mut raw_entries = vec![
            IfdEntrySpec {
                tag: TAG_IMAGE_WIDTH,
                ftype: 4,
                count: 1,
                data: (width as u32).to_le_bytes().to_vec(),
            },
            IfdEntrySpec {
                tag: TAG_IMAGE_LENGTH,
                ftype: 4,
                count: 1,
                data: (height as u32).to_le_bytes().to_vec(),
            },
            IfdEntrySpec {
                tag: TAG_BITS_PER_SAMPLE,
                ftype: 3,
                count: 1,
                data: bps.to_le_bytes().to_vec(),
            },
            IfdEntrySpec {
                tag: TAG_COMPRESSION,
                ftype: 3,
                count: 1,
                data: compression.to_le_bytes().to_vec(),
            },
            IfdEntrySpec {
                tag: TAG_STRIP_OFFSETS,
                ftype: 4,
                count: 1,
                data: 0u32.to_le_bytes().to_vec(), // patched below
            },
            IfdEntrySpec {
                tag: TAG_SAMPLES_PER_PIXEL,
                ftype: 3,
                count: 1,
                data: 1u16.to_le_bytes().to_vec(),
            },
            IfdEntrySpec {
                tag: TAG_STRIP_BYTE_COUNTS,
                ftype: 4,
                count: 1,
                data: (payload_bytes.len() as u32).to_le_bytes().to_vec(),
            },
        ];
        raw_entries.extend(raw_entries_base);
        if let Some(ref rels) = tile_rel_offsets {
            raw_entries.push(IfdEntrySpec {
                tag: TAG_TILE_OFFSETS,
                ftype: 4,
                count: rels.len() as u32,
                data: vec![0u8; rels.len() * 4], // patched below
            });
        }
        raw_entries.sort_by_key(|e| e.tag);

        let raw_subifd_off = write_le_ifd(&mut buf, &raw_entries, 0);

        // 5. Write IFD0
        let ifd0_off = write_le_ifd(
            &mut buf,
            &[
                IfdEntrySpec {
                    tag: 0x010F, // Make
                    ftype: 2,
                    count: 5,
                    data: b"SONY\0".to_vec(),
                },
                IfdEntrySpec {
                    tag: 0x0110, // Model
                    ftype: 2,
                    count: 10,
                    data: b"ILCE-7RM5\0".to_vec(),
                },
                IfdEntrySpec {
                    tag: TAG_SUB_IFDS,
                    ftype: 4,
                    count: 1,
                    data: raw_subifd_off.to_le_bytes().to_vec(),
                },
                IfdEntrySpec {
                    tag: 0x8769, // ExifIFDPointer
                    ftype: 4,
                    count: 1,
                    data: exif_ifd_off.to_le_bytes().to_vec(),
                },
                IfdEntrySpec {
                    tag: TAG_DNG_PRIVATE_AREA,
                    ftype: 1, // BYTE
                    count: 4,
                    data: priv_ifd_off.to_le_bytes().to_vec(),
                },
            ],
            0,
        );
        buf[4..8].copy_from_slice(&ifd0_off.to_le_bytes());

        // 6. Append bulk raw payload and patch StripOffsets + TileOffsets in RAW SubIFD
        while buf.len() % 4 != 0 {
            buf.push(0);
        }
        let payload_start = buf.len() as u32;
        buf.extend_from_slice(&payload_bytes);

        let raw_entries_start = raw_subifd_off as usize + 2;
        for (i, e) in raw_entries.iter().enumerate() {
            let eoff = raw_entries_start + i * 12;
            if e.tag == TAG_STRIP_OFFSETS {
                buf[eoff + 8..eoff + 12].copy_from_slice(&payload_start.to_le_bytes());
            } else if e.tag == TAG_TILE_OFFSETS {
                let rels = tile_rel_offsets.as_ref().unwrap();
                let data_off = if rels.len() <= 1 {
                    eoff + 8
                } else {
                    u32::from_le_bytes([
                        buf[eoff + 8],
                        buf[eoff + 9],
                        buf[eoff + 10],
                        buf[eoff + 11],
                    ]) as usize
                };
                for (k, &rel) in rels.iter().enumerate() {
                    let abs = payload_start + rel;
                    buf[data_off + k * 4..data_off + k * 4 + 4]
                        .copy_from_slice(&abs.to_le_bytes());
                }
            }
        }

        buf
    }

    #[test]
    fn synthetic_sony_lossless_tiled_arw_matches_rawler_bit_exact() {
        // 1024x1024 = 2x2 tiles of 512x512, each LJPEG encoded as 256x256 with 4 components.
        let width = 1024usize;
        let height = 1024usize;
        let mut tiles = Vec::with_capacity(4);

        for tile_idx in 0..4usize {
            let mut tile_samples = vec![0u16; 256 * 256 * 4];
            let mut acc = 4096u16.wrapping_add((tile_idx as u16) * 500);
            for i in 0..tile_samples.len() {
                let delta: i32 = match (i + tile_idx * 7) % 29 {
                    0 => 0,
                    1 => 1023,
                    2 => -1023,
                    3 => 1024,
                    4 => -1024,
                    5 => 4095,
                    6 => -4095,
                    7 => 8191,
                    8 => -8191,
                    9 => -32768,
                    10 => 0x0FFF, // triggers 0xFF 0x00 stuffing
                    _ => (((i * 73 + tile_idx * 19) % 401) as i32) - 200,
                };
                acc = acc.wrapping_add(delta as u16);
                tile_samples[i] = acc;
            }
            tiles.push(encode_ljpeg(&tile_samples, 256, 256, 4, 14, 1));
        }

        let arw_bytes = build_synthetic_arw(
            width,
            height,
            SyntheticArwPayload::TiledLjpeg {
                tile_width: 512,
                tile_length: 512,
                tiles,
            },
        );

        // Verify metadata prefix optimization activates (< half file size).
        let info = parse_arw_tiff_info(&arw_bytes).expect("parse synthetic ARW TIFF");
        let prefix_len = compute_arw_prefix_len(&arw_bytes, &info)
            .expect("prefix optimization should activate on tiled ARW");
        assert!(prefix_len < arw_bytes.len() / 2);

        let rawfile = RawSource::new_from_shared_vec(Arc::new(arw_bytes));
        let decoder = rawler::get_decoder(&rawfile).expect("rawler get_decoder ARW");
        assert_eq!(decoder.format_hint(), FormatHint::ARW);

        let ref_raw = decoder
            .raw_image(&rawfile, &RawDecodeParams::default(), false)
            .expect("rawler decode tiled ARW");
        let ref_pixels = match ref_raw.data {
            RawImageData::Integer(v) => v,
            RawImageData::Float(_) => panic!("expected Integer"),
        };

        let fast_out = try_decode_arw_fast(&rawfile, decoder.as_ref(), None)
            .expect("fast_arw no error")
            .expect("fast_arw should qualify for synthetic tiled ARW");

        assert_eq!(fast_out.raw_image.width, width);
        assert_eq!(fast_out.raw_image.height, height);
        assert_eq!(fast_out.raw_image.blacklevel, ref_raw.blacklevel);
        assert_eq!(fast_out.pixels.len(), ref_pixels.len());
        assert_eq!(
            fast_out.pixels, ref_pixels,
            "synthetic Sony Lossless Tiled ARW mismatch vs rawler"
        );
    }

    #[test]
    fn synthetic_sony_uncompressed_and_arw2_match_rawler_bit_exact() {
        // 1. Uncompressed 16-bit LE (64x32)
        {
            let width = 64usize;
            let height = 32usize;
            let mut blob = Vec::with_capacity(width * height * 2);
            for i in 0..(width * height) {
                let v = ((i * 251 + 17) & 0x3FFF) as u16;
                blob.extend_from_slice(&v.to_le_bytes());
            }
            let arw_bytes = build_synthetic_arw(
                width,
                height,
                SyntheticArwPayload::Uncompressed16Le(blob),
            );
            let rawfile = RawSource::new_from_shared_vec(Arc::new(arw_bytes));
            let decoder = rawler::get_decoder(&rawfile).expect("get_decoder uncompressed ARW");

            let ref_raw = decoder
                .raw_image(&rawfile, &RawDecodeParams::default(), false)
                .expect("rawler uncompressed ARW");
            let ref_pixels = match ref_raw.data {
                RawImageData::Integer(v) => v,
                RawImageData::Float(_) => panic!("expected Integer"),
            };

            let fast_out = try_decode_arw_fast(&rawfile, decoder.as_ref(), None)
                .expect("fast_arw uncompressed no error")
                .expect("fast_arw should qualify for uncompressed ARW");
            assert_eq!(fast_out.raw_image.blacklevel, ref_raw.blacklevel);
            assert_eq!(fast_out.pixels, ref_pixels);
        }

        // 2. ARW2 (64x32, non-trivial SonyCurve, varied delta_shift 0..=4 and imax/imin positions)
        {
            let width = 64usize;
            let height = 32usize;
            let sony_curve = [1024u16, 2048, 4096, 8192];
            let mut data = Vec::with_capacity(width * height);
            for row in 0..height {
                for blk in 0..(width / 32) {
                    for j in 0..2usize {
                        let seed = row * 17 + blk * 5 + j;
                        let min = ((seed * 37) % 900) as u32;
                        let delta = match seed % 5 {
                            0 => 40,   // delta_shift = 0
                            1 => 200,  // delta_shift = 1
                            2 => 450,  // delta_shift = 2
                            3 => 900,  // delta_shift = 3
                            _ => 1100, // delta_shift = 4 (can hit 0x7FF clamp)
                        };
                        let max = (min + delta).min(0x7FF);
                        let imax = (seed * 3) % 16;
                        let imin = (imax + 1 + (seed % 15)) % 16;

                        let mut word: u128 = (max as u128)
                            | ((min as u128) << 11)
                            | ((imax as u128) << 22)
                            | ((imin as u128) << 26);
                        for k in 0..14u32 {
                            let v7 = ((seed as u32 * 13 + k * 11) & 0x7F) as u128;
                            word |= v7 << (30 + k * 7);
                        }
                        data.extend_from_slice(&word.to_le_bytes());
                    }
                }
            }

            let arw_bytes = build_synthetic_arw(
                width,
                height,
                SyntheticArwPayload::Arw2 { sony_curve, data },
            );
            let rawfile = RawSource::new_from_shared_vec(Arc::new(arw_bytes));
            let decoder = rawler::get_decoder(&rawfile).expect("get_decoder ARW2");

            let ref_raw = decoder
                .raw_image(&rawfile, &RawDecodeParams::default(), false)
                .expect("rawler ARW2");
            let ref_pixels = match ref_raw.data {
                RawImageData::Integer(v) => v,
                RawImageData::Float(_) => panic!("expected Integer"),
            };

            let fast_out = try_decode_arw_fast(&rawfile, decoder.as_ref(), None)
                .expect("fast_arw ARW2 no error")
                .expect("fast_arw should qualify for ARW2");
            assert_eq!(fast_out.raw_image.blacklevel, ref_raw.blacklevel);
            assert_eq!(fast_out.pixels, ref_pixels);
        }
    }

    #[test]
    fn real_arw_samples_bit_exact_and_benchmark() {
        let samples = [
            "/mnt/e/rawpicker/sample_raw/DSC01381.ARW",
            "/mnt/e/rawpicker/sample_raw/DSC09047.ARW",
        ];

        for path_str in samples {
            let sample_path = Path::new(path_str);
            if !sample_path.exists() {
                continue;
            }
            let rawfile = crate::decode::open_raw_source(sample_path).expect("open sample ARW");
            let decoder = rawler::get_decoder(&rawfile).expect("get ARW decoder");
            assert_eq!(decoder.format_hint(), FormatHint::ARW);

            let info = parse_arw_tiff_info(rawfile.buf()).expect("parse sample ARW TIFF");
            let prefix_len = compute_arw_prefix_len(rawfile.buf(), &info);

            let t_ref = Instant::now();
            let ref_raw = decoder
                .raw_image(&rawfile, &RawDecodeParams::default(), false)
                .expect("rawler ARW decode");
            let rawler_ms = t_ref.elapsed().as_secs_f64() * 1000.0;
            let ref_pixels = match ref_raw.data {
                RawImageData::Integer(v) => v,
                RawImageData::Float(_) => panic!("expected Integer pixels"),
            };

            let t_fast = Instant::now();
            let fast_out = try_decode_arw_fast(&rawfile, decoder.as_ref(), None)
                .expect("fast_arw no error")
                .unwrap_or_else(|| {
                    panic!(
                        "fast_arw did not qualify for {path_str} (compression={}, cpp={}, {}x{})",
                        info.compression, ref_raw.cpp, ref_raw.width, ref_raw.height
                    )
                });
            let fast_arw_ms = t_fast.elapsed().as_secs_f64() * 1000.0;

            eprintln!(
                "[fast_arw] {path_str} (comp={}, {}x{}, prefix={:?}/{} B): rawler_ms={:.2} ms, fast_arw_ms={:.2} ms, speedup={:.2}x",
                info.compression,
                fast_out.raw_image.width,
                fast_out.raw_image.height,
                prefix_len,
                rawfile.buf().len(),
                rawler_ms,
                fast_arw_ms,
                rawler_ms / fast_arw_ms.max(0.001)
            );

            assert_eq!(fast_out.raw_image.width, ref_raw.width);
            assert_eq!(fast_out.raw_image.height, ref_raw.height);
            assert_eq!(fast_out.raw_image.blacklevel, ref_raw.blacklevel);
            assert_eq!(fast_out.pixels.len(), ref_pixels.len());
            if fast_out.pixels != ref_pixels {
                let (idx, (&got, &want)) = fast_out
                    .pixels
                    .iter()
                    .zip(ref_pixels.iter())
                    .enumerate()
                    .find(|(_, (a, b))| a != b)
                    .unwrap();
                panic!(
                    "ARW pixel mismatch in {path_str} at index {idx} (row {}, col {}): got={got}, want={want}",
                    idx / ref_raw.width,
                    idx % ref_raw.width
                );
            }
        }
    }
}
