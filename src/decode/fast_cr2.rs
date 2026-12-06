//! Pure-Rust fast Canon CR2 Lossless JPEG decoder with fused vertical-slice direct write.
//!
//! Matches `rawler 0.8.0`'s `Cr2Decoder` 100% bit-for-bit on Bayer lossless CR2 files
//! (`cpp == 1`, `super_h == 1`, `super_v == 1`, `predictor == 1`, `point_transform == 0`) while:
//! - Eliminating the intermediate 60 MB `ljpegout` allocation and vertical-slice copy pass via
//!   fused [`FastLjpegDecoder::decode_cr2_sliced`].
//! - Using 64-bit SWAR `0xFF` unstuffing and L1D-compact 12-bit fused Huffman LUTs from
//!   [`crate::decode::fast_ljpeg`].
//! - Supporting periodic (every 128 rows) generation cancellation via [`DecodeCancel`].
//!
//! Any unsupported CR2 variant (sRAW/mRAW YUV 4:2:2/4:2:0, `linearization`,
//! old MakerNote-offset TIFs, non-1 predictors) returns `Ok(None)` to fall back seamlessly
//! to `rawler`.

use rawler::decoders::{Decoder, FormatHint, RawDecodeParams};
use rawler::rawsource::RawSource;

use crate::decode::fast_ljpeg::{FastLjpegDecoder, FastLjpegError};
use crate::decode::DecodeCancel;

const TAG_STRIP_OFFSETS: u16 = 0x0111;
const TAG_SUB_IFDS: u16 = 0x014A;
const TAG_CFA_PATTERN: u16 = 0x828E;
const TAG_CR2_SUB_IFD: u16 = 0x8290;
const TAG_CR2_ID: u16 = 0xC5D8;
const TAG_CR2_STRIPE_WIDTHS: u16 = 0xC640;

const MAX_IFD_CHAIN: usize = 32;
const MAX_SUBIFD_DEPTH: usize = 4;
const MAX_VISITED_IFDS: usize = 64;
const MAX_CR2_SLICES: usize = 64;

/// Error returned by [`try_decode_cr2_lossless`].
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum FastCr2Error {
    /// Caller's generation changed mid-decode; caller must abort without falling back.
    Cancelled,
    /// Unexpected parse or decode error; caller should fall back seamlessly to `rawler`.
    Fallback(String),
}

/// Successful output from [`try_decode_cr2_lossless`].
pub struct FastCr2Output {
    /// Authoritative metadata obtained from `rawler` (`dummy = true`).
    pub raw_image: rawler::RawImage,
    /// Decoded, unmutated row-major 16-bit Bayer pixels (`width * height`).
    pub pixels: Vec<u16>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum StripeWidths {
    Absent,
    Valid([usize; 3]),
    Malformed,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
struct Cr2TiffInfo {
    strip_offset: usize,
    stripe_widths: StripeWidths,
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

/// Reads `idx`-th integer value (supports TIFF BYTE/SHORT/LONG) from a 12-byte IFD entry.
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
        1 => 1,      // BYTE
        3 => 2,      // SHORT
        4 | 13 => 4, // LONG / IFD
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

struct Cr2IfdSearch {
    cr2_id_match: Option<Cr2TiffInfo>,
    cfa_match: Option<Cr2TiffInfo>,
    visited: [u32; MAX_VISITED_IFDS],
    visited_len: usize,
}

impl Cr2IfdSearch {
    fn new() -> Self {
        Self {
            cr2_id_match: None,
            cfa_match: None,
            visited: [0; MAX_VISITED_IFDS],
            visited_len: 0,
        }
    }

    fn mark_visited(&mut self, offset: u32) -> bool {
        if self.visited[..self.visited_len].contains(&offset) {
            return false;
        }
        if self.visited_len >= MAX_VISITED_IFDS {
            return false;
        }
        self.visited[self.visited_len] = offset;
        self.visited_len += 1;
        true
    }

    fn walk_ifd_chain(&mut self, buf: &[u8], endian: Endian, start_off: u32, depth: usize) {
        if depth > MAX_SUBIFD_DEPTH || self.cr2_id_match.is_some() {
            return;
        }
        let mut cur_off = start_off;
        for _ in 0..MAX_IFD_CHAIN {
            if cur_off == 0 || !self.mark_visited(cur_off) {
                break;
            }
            let off = cur_off as usize;
            let Some(num_entries) = endian.u16(buf, off).map(|v| v as usize) else {
                break;
            };
            let Some(entries_end) = off
                .checked_add(2)
                .and_then(|v| v.checked_add(num_entries.checked_mul(12)?))
            else {
                break;
            };
            if entries_end + 4 > buf.len() {
                break;
            }

            let mut has_cr2_id = false;
            let mut has_cfa = false;
            let mut strip_offset: Option<usize> = None;
            let mut stripe_widths = StripeWidths::Absent;
            let mut sub_ifds: [u32; 8] = [0; 8];
            let mut sub_count = 0usize;

            for i in 0..num_entries {
                let eoff = off + 2 + i * 12;
                let Some(tag) = endian.u16(buf, eoff) else {
                    break;
                };
                let Some(ftype) = endian.u16(buf, eoff + 2) else {
                    break;
                };
                let Some(count) = endian.u32(buf, eoff + 4).map(|v| v as usize) else {
                    break;
                };

                match tag {
                    TAG_CR2_ID => has_cr2_id = true,
                    TAG_CFA_PATTERN => has_cfa = true,
                    TAG_STRIP_OFFSETS => {
                        strip_offset = read_ifd_int(buf, endian, eoff, ftype, count, 0);
                    }
                    TAG_CR2_STRIPE_WIDTHS => {
                        if count >= 3 {
                            if let (Some(n), Some(w0), Some(w1)) = (
                                read_ifd_int(buf, endian, eoff, ftype, count, 0),
                                read_ifd_int(buf, endian, eoff, ftype, count, 1),
                                read_ifd_int(buf, endian, eoff, ftype, count, 2),
                            ) {
                                stripe_widths = StripeWidths::Valid([n, w0, w1]);
                            } else {
                                stripe_widths = StripeWidths::Malformed;
                            }
                        } else {
                            stripe_widths = StripeWidths::Malformed;
                        }
                    }
                    TAG_SUB_IFDS | TAG_CR2_SUB_IFD if depth < MAX_SUBIFD_DEPTH => {
                        let take = count.min(sub_ifds.len().saturating_sub(sub_count));
                        for k in 0..take {
                            if let Some(ptr) = read_ifd_int(buf, endian, eoff, ftype, count, k) {
                                if let Ok(ptr32) = u32::try_from(ptr) {
                                    sub_ifds[sub_count] = ptr32;
                                    sub_count += 1;
                                }
                            }
                        }
                    }
                    _ => {}
                }
            }

            if has_cr2_id && self.cr2_id_match.is_none() {
                if let Some(so) = strip_offset {
                    self.cr2_id_match = Some(Cr2TiffInfo {
                        strip_offset: so,
                        stripe_widths,
                    });
                    return;
                }
            } else if has_cfa && self.cfa_match.is_none() {
                if let Some(so) = strip_offset {
                    self.cfa_match = Some(Cr2TiffInfo {
                        strip_offset: so,
                        stripe_widths,
                    });
                }
            }

            for &sub_off in &sub_ifds[..sub_count] {
                self.walk_ifd_chain(buf, endian, sub_off, depth + 1);
                if self.cr2_id_match.is_some() {
                    return;
                }
            }

            cur_off = endian.u32(buf, entries_end).unwrap_or(0);
        }
    }
}

/// Lightweight zero-allocation TIFF scan locating the CR2 RAW IFD (`Cr2Id` or `CFAPattern`),
/// `StripOffsets`, and optional `Cr2StripeWidths`.
fn parse_cr2_raw_ifd(buf: &[u8]) -> Option<Cr2TiffInfo> {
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
    let root_off = endian.u32(buf, 4)?;
    let mut search = Cr2IfdSearch::new();
    search.walk_ifd_chain(buf, endian, root_off, 0);
    search.cr2_id_match.or(search.cfa_match)
}

/// Attempts to decode a Canon CR2 file using the fast pure-Rust LJPEG + fused vertical-slice
/// direct-write path, with authoritative metadata from `rawler` (`dummy = true`).
///
/// Returns:
/// - `Ok(Some(FastCr2Output))` when eligible and decoded cleanly.
/// - `Ok(None)` when not an eligible lossless Bayer CR2 (caller falls back to `rawler`).
/// - `Err(FastCr2Error::Fallback(_))` on unexpected error (caller falls back to `rawler`).
/// - `Err(FastCr2Error::Cancelled)` when cancelled via `cancel`.
pub fn try_decode_cr2_lossless(
    rawfile: &RawSource,
    decoder: &dyn Decoder,
    cancel: Option<DecodeCancel<'_>>,
) -> Result<Option<FastCr2Output>, FastCr2Error> {
    if cancel.is_some_and(DecodeCancel::is_cancelled) {
        return Err(FastCr2Error::Cancelled);
    }

    if decoder.format_hint() != FormatHint::CR2 {
        return Ok(None);
    }

    let buf = rawfile.buf();
    let Some(info) = parse_cr2_raw_ifd(buf) else {
        return Ok(None);
    };
    if info.stripe_widths == StripeWidths::Malformed {
        return Ok(None);
    }

    let Some(ljpeg_src) = buf.get(info.strip_offset..) else {
        return Ok(None);
    };

    // Gate on LJPEG header before paying for `dummy = true` metadata extraction so unsupported
    // sRAW/mRAW (`super_h == 2`) or non-pred-1 files exit immediately.
    let ljpeg = match FastLjpegDecoder::parse(ljpeg_src) {
        Ok(dec) => dec,
        Err(_) => return Ok(None),
    };
    if ljpeg.header.predictor != 1
        || ljpeg.header.point_transform != 0
        || !matches!(ljpeg.header.components, 1 | 2 | 4)
    {
        return Ok(None);
    }

    // Obtain authoritative camera/WB/black/white/crop/CFA/color-matrix metadata without decoding.
    let mut raw_image = decoder
        .raw_image(rawfile, &RawDecodeParams::default(), true)
        .map_err(|e| FastCr2Error::Fallback(format!("rawler CR2 dummy metadata failed: {e}")))?;

    if raw_image.cpp != 1
        || raw_image.width == 0
        || raw_image.height == 0
        || raw_image.camera.find_hint("linearization")
    {
        return Ok(None);
    }

    let width = raw_image.width;
    let height = raw_image.height;
    let Some(total_pixels) = width.checked_mul(height) else {
        return Ok(None);
    };
    let double_line = raw_image.camera.find_hint("double_line");
    let dims_ok = if double_line {
        height % 2 == 0
            && ljpeg.header.width.checked_mul(ljpeg.header.components) == width.checked_mul(2)
            && ljpeg.header.height == height / 2
    } else {
        ljpeg.header.width.checked_mul(ljpeg.header.components) == Some(width)
            && ljpeg.header.height == height
    };
    if !dims_ok {
        return Ok(None);
    }

    // Validate optional Cr2StripeWidths before allocating the output buffer.
    let slice_widths: Option<Vec<usize>> = match info.stripe_widths {
        StripeWidths::Malformed => return Ok(None),
        StripeWidths::Absent => None,
        StripeWidths::Valid([n_first, w_first, w_last]) if n_first > 0 => {
            if n_first > MAX_CR2_SLICES || w_first == 0 || w_last == 0 {
                return Ok(None);
            }
            let mut slices = Vec::with_capacity(n_first + 1);
            for _ in 0..n_first {
                slices.push(w_first);
            }
            slices.push(w_last);
            let sum = slices
                .iter()
                .try_fold(0usize, |acc, &w| acc.checked_add(w));
            if sum != Some(width) {
                return Ok(None);
            }
            Some(slices)
        }
        StripeWidths::Valid(_) => None,
    };

    if cancel.is_some_and(DecodeCancel::is_cancelled) {
        return Err(FastCr2Error::Cancelled);
    }

    let mut pixels = vec![0u16; total_pixels];
    let decode_res = match slice_widths.as_deref() {
        Some(slices) => ljpeg.decode_cr2_sliced(&mut pixels, width, height, slices, cancel),
        None => ljpeg.decode_into(&mut pixels, cancel),
    };

    match decode_res {
        Ok(()) => {
            crate::decode::recompute_black_level_from_areas(&mut raw_image, &pixels);
            Ok(Some(FastCr2Output { raw_image, pixels }))
        }
        Err(FastLjpegError::Cancelled) => Err(FastCr2Error::Cancelled),
        Err(err) => Err(FastCr2Error::Fallback(err.to_string())),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::decode::fast_ljpeg::test_util::encode_ljpeg;
    use rawler::decompressors::ljpeg::LjpegDecompressor;
    use rawler::RawImageData;
    use std::path::Path;
    use std::time::Instant;

    /// Reference CR2 vertical un-slicing identical to `rawler::decoders::cr2` (lines 215-236).
    fn rawler_unslice(
        ljpegout: &[u16],
        width: usize,
        height: usize,
        slice_widths: &[usize],
    ) -> Vec<u16> {
        let mut out = vec![0u16; width * height];
        let mut fieldstart = 0usize;
        let mut fieldpos = 0usize;
        for &fw in slice_widths {
            for row in 0..height {
                let outpos = row * width + fieldstart;
                let inpos = fieldpos + row * fw;
                out[outpos..outpos + fw].copy_from_slice(&ljpegout[inpos..inpos + fw]);
            }
            fieldstart += fw;
            fieldpos += fw * height;
        }
        out
    }

    #[test]
    fn fused_cr2_sliced_and_linear_match_rawler_bit_exact() {
        // Test ncomp = 2 and ncomp = 4, unsliced, 3-slice, and `double_line` 2-slice (5D4 layout:
        // sof_w * ncomp == img_w * 2, sof_h == img_h / 2) with 0xFF 0x00 stuffing.
        let cases: &[(usize, usize, usize, usize, usize, &[usize])] = &[
            (2, 32, 32, 64, 32, &[]),
            (4, 16, 32, 64, 32, &[]),
            (2, 47, 48, 94, 48, &[30, 30, 34]),
            (4, 24, 48, 96, 48, &[30, 30, 36]),
            (4, 32, 16, 64, 32, &[32, 32]), // double_line (e.g. Canon 5D Mark IV)
            (4, 35, 18, 70, 36, &[22, 22, 26]), // double_line 3-slice
            (2, 51, 12, 51, 24, &[15, 15, 21]), // double_line odd width
        ];

        for &(ncomp, sof_w, sof_h, img_w, img_h, slices) in cases {
            let total = img_w * img_h;
            assert_eq!(sof_w * ncomp * sof_h, total);

            let mut ljpeg_samples = vec![0u16; total];
            let mut acc = 8192u16;
            for i in 0..total {
                let delta: i32 = match i % 23 {
                    0 => 0,
                    1 => 16383,
                    2 => -16383,
                    3 => 1023,
                    4 => -1023,
                    5 => 1024,
                    6 => -1024,
                    7 => 4095,
                    8 => -4095,
                    9 => -32768,
                    10 => 0x0FFF, // encourages 0xFF byte runs -> 0xFF 0x00 stuffing
                    _ => (((i * 97 + 13) % 511) as i32) - 255,
                };
                acc = acc.wrapping_add(delta as u16);
                ljpeg_samples[i] = acc;
            }

            let encoded = encode_ljpeg(&ljpeg_samples, sof_w, sof_h, ncomp, 14, 1);

            // Reference rawler decode (+ unslice if sliced)
            let ref_dec = LjpegDecompressor::new(&encoded).expect("rawler parse");
            let mut ref_linear = vec![0u16; total];
            ref_dec
                .decode(&mut ref_linear, 0, sof_w * ncomp, sof_w * ncomp, sof_h, false)
                .expect("rawler decode");
            let expected = if slices.is_empty() {
                ref_linear
            } else {
                rawler_unslice(&ref_linear, img_w, img_h, slices)
            };

            // Fast decode
            let fast_dec = FastLjpegDecoder::parse(&encoded).expect("fast parse");
            let mut fast_out = vec![0u16; total];
            if slices.is_empty() {
                fast_dec
                    .decode_into(&mut fast_out, None)
                    .expect("fast linear decode");
            } else {
                fast_dec
                    .decode_cr2_sliced(&mut fast_out, img_w, img_h, slices, None)
                    .expect("fast sliced decode");
            }

            assert_eq!(
                fast_out, expected,
                "mismatch for ncomp={ncomp}, {img_w}x{img_h}, slices={slices:?}"
            );
        }
    }

    #[test]
    fn parse_cr2_raw_ifd_extracts_strip_and_stripes() {
        // Minimal little-endian TIFF with IFD0 -> IFD1 (RAW IFD with Cr2Id, StripOffsets, Cr2StripeWidths)
        let mut buf = Vec::new();
        buf.extend_from_slice(b"II");
        buf.extend_from_slice(&42u16.to_le_bytes());
        buf.extend_from_slice(&8u32.to_le_bytes()); // IFD0 at 8

        // IFD0 at 8: 0 entries, next IFD = 14
        buf.extend_from_slice(&0u16.to_le_bytes());
        buf.extend_from_slice(&14u32.to_le_bytes());

        // IFD1 at 14: 3 entries (2 + 36 + 4 = 42 bytes -> ends at 56)
        buf.extend_from_slice(&3u16.to_le_bytes());
        // Entry 1: StripOffsets (0x0111), LONG (4), count=1, val=1024
        buf.extend_from_slice(&TAG_STRIP_OFFSETS.to_le_bytes());
        buf.extend_from_slice(&4u16.to_le_bytes());
        buf.extend_from_slice(&1u32.to_le_bytes());
        buf.extend_from_slice(&1024u32.to_le_bytes());
        // Entry 2: Cr2Id (0xC5D8), LONG (4), count=1, val=1
        buf.extend_from_slice(&TAG_CR2_ID.to_le_bytes());
        buf.extend_from_slice(&4u16.to_le_bytes());
        buf.extend_from_slice(&1u32.to_le_bytes());
        buf.extend_from_slice(&1u32.to_le_bytes());
        // Entry 3: Cr2StripeWidths (0xC640), SHORT (3), count=3, offset=56
        buf.extend_from_slice(&TAG_CR2_STRIPE_WIDTHS.to_le_bytes());
        buf.extend_from_slice(&3u16.to_le_bytes());
        buf.extend_from_slice(&3u32.to_le_bytes());
        buf.extend_from_slice(&56u32.to_le_bytes());
        // next IFD = 0
        buf.extend_from_slice(&0u32.to_le_bytes());

        assert_eq!(buf.len(), 56);
        buf.extend_from_slice(&2u16.to_le_bytes());
        buf.extend_from_slice(&2288u16.to_le_bytes());
        buf.extend_from_slice(&2304u16.to_le_bytes());

        let info = parse_cr2_raw_ifd(&buf).expect("parse CR2 IFD");
        assert_eq!(info.strip_offset, 1024);
        assert_eq!(info.stripe_widths, StripeWidths::Valid([2, 2288, 2304]));
    }

    #[test]
    fn parse_cr2_raw_ifd_marks_malformed_and_absent_stripes() {
        let make_cr2_ifd = |stripe_entry: Option<(u16, u32, u32)>| -> Vec<u8> {
            let mut buf = Vec::new();
            buf.extend_from_slice(b"II");
            buf.extend_from_slice(&42u16.to_le_bytes());
            buf.extend_from_slice(&8u32.to_le_bytes());

            let num_entries: u16 = if stripe_entry.is_some() { 3 } else { 2 };
            buf.extend_from_slice(&num_entries.to_le_bytes());
            // StripOffsets
            buf.extend_from_slice(&TAG_STRIP_OFFSETS.to_le_bytes());
            buf.extend_from_slice(&4u16.to_le_bytes());
            buf.extend_from_slice(&1u32.to_le_bytes());
            buf.extend_from_slice(&512u32.to_le_bytes());
            // Cr2Id
            buf.extend_from_slice(&TAG_CR2_ID.to_le_bytes());
            buf.extend_from_slice(&4u16.to_le_bytes());
            buf.extend_from_slice(&1u32.to_le_bytes());
            buf.extend_from_slice(&1u32.to_le_bytes());
            if let Some((ftype, count, val_or_off)) = stripe_entry {
                buf.extend_from_slice(&TAG_CR2_STRIPE_WIDTHS.to_le_bytes());
                buf.extend_from_slice(&ftype.to_le_bytes());
                buf.extend_from_slice(&count.to_le_bytes());
                buf.extend_from_slice(&val_or_off.to_le_bytes());
            }
            buf.extend_from_slice(&0u32.to_le_bytes());
            buf
        };

        let absent = parse_cr2_raw_ifd(&make_cr2_ifd(None)).expect("absent stripe IFD");
        assert_eq!(absent.stripe_widths, StripeWidths::Absent);

        let short_count =
            parse_cr2_raw_ifd(&make_cr2_ifd(Some((3, 2, 0)))).expect("short count stripe IFD");
        assert_eq!(short_count.stripe_widths, StripeWidths::Malformed);

        let oob_offset = parse_cr2_raw_ifd(&make_cr2_ifd(Some((3, 3, 0x00FF_0000))))
            .expect("oob stripe IFD");
        assert_eq!(oob_offset.stripe_widths, StripeWidths::Malformed);
    }

    #[test]
    fn real_cr2_sample_bit_exact_and_benchmark() {
        let sample_path = Path::new("/mnt/e/rawpicker/sample_raw/5F1A6868.CR2");
        if !sample_path.exists() {
            return;
        }
        let rawfile = crate::decode::open_raw_source(sample_path).expect("open sample CR2");
        let decoder = rawler::get_decoder(&rawfile).expect("get CR2 decoder");
        assert_eq!(decoder.format_hint(), FormatHint::CR2);

        // Reference rawler decode
        let t_ref = Instant::now();
        let ref_raw = decoder
            .raw_image(&rawfile, &RawDecodeParams::default(), false)
            .expect("rawler CR2 decode");
        let rawler_ms = t_ref.elapsed().as_secs_f64() * 1000.0;
        let ref_pixels = match ref_raw.data {
            RawImageData::Integer(v) => v,
            RawImageData::Float(_) => panic!("expected Integer pixels"),
        };

        // Separate dummy metadata vs pure decode timing
        let t_meta = Instant::now();
        let _dummy = decoder
            .raw_image(&rawfile, &RawDecodeParams::default(), true)
            .expect("rawler CR2 dummy");
        let dummy_meta_ms = t_meta.elapsed().as_secs_f64() * 1000.0;

        // End-to-end fast_cr2
        let t_fast = Instant::now();
        let fast_out = try_decode_cr2_lossless(&rawfile, decoder.as_ref(), None)
            .expect("fast_cr2 no error")
            .expect("fast_cr2 should qualify for 5F1A6868.CR2");
        let fast_cr2_ms = t_fast.elapsed().as_secs_f64() * 1000.0;
        let decode_ms = (fast_cr2_ms - dummy_meta_ms).max(0.0);

        eprintln!(
            "[fast_cr2] {}x{} ({} px): rawler_ms={:.2} ms, fast_cr2_ms={:.2} ms (dummy_meta_ms={:.2} ms, decode_ms={:.2} ms), speedup={:.2}x",
            fast_out.raw_image.width,
            fast_out.raw_image.height,
            fast_out.pixels.len(),
            rawler_ms,
            fast_cr2_ms,
            dummy_meta_ms,
            decode_ms,
            rawler_ms / fast_cr2_ms.max(0.001)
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
                "CR2 pixel mismatch at index {idx} (row {}, col {}): got={got}, want={want}",
                idx / ref_raw.width,
                idx % ref_raw.width
            );
        }
    }
}
