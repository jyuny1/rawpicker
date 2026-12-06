//! Pure-Rust fast Canon CR3 Lossless (`levels == 0`, `enc_type == 0`, `n_planes == 4`) decoder.
//!
//! Matches `rawler 0.8.0`'s `Cr3Decoder` / `decompress_crx_image` 100% bit-for-bit on lossless
//! CR3 files while eliminating `rawler`'s main bottlenecks:
//! - **Zero-copy BMFF box scanner** extracts `raw_trak_id`, `CMP1` parameters, and raw `mdat`
//!   slice directly from `rawfile.buf()` without re-parsing all boxes.
//! - **64-bit register MSB-first `FastRiceDecoder`** with `leading_zeros()` unary decoding
//!   (replacing `bitstream_io::BitReader<Cursor<&[u8]>>` per-bit overhead).
//! - **Zero per-row heap allocations**: each `(tile, plane)` worker reuses just two L1D-hot
//!   `Vec<i32>` line buffers (`plane_w + 2` elements) instead of allocating tens of thousands
//!   of `Vec<i32>` / `Vec<u16>` row buffers (~360 MB+ churn on 45 MP R5 files).
//! - **2-stage zero-`unsafe` Rayon parallelism**:
//!   1. Parallel decode across all `(tile_id, plane_id)` jobs (`4 × num_tiles` jobs) writing
//!      to disjoint flat `Vec<u16>` plane buffers (zero cache-line false sharing).
//!   2. Parallel row-pair Bayer interleave directly into the final `cfa: Vec<u16>`.
//! - **Periodic generation cancellation** via [`DecodeCancel`] every 128 lines/row-pairs.
//!
//! Lossy C-RAW (`levels > 0` with IDWT), `enc_type != 0`, `n_planes != 4`, non-CR3 files,
//! or custom `RAWLER_CRX_RAW_TRAK` overrides return `Ok(None)` to fall back seamlessly to
//! `rawler`.

use rawler::decoders::{Decoder, FormatHint, RawDecodeParams};
use rawler::rawsource::RawSource;
use rayon::prelude::*;

use crate::decode::DecodeCancel;

/// Canon CR3 descriptor UUID (`Cr3DescBox::UUID` in `rawler`).
const CR3_DESC_UUID: [u8; 16] = [
    0x85, 0xc0, 0xb6, 0x87, 0x82, 0x0f, 0x11, 0xe0, 0x81, 0x11, 0xf4, 0xce, 0x46, 0x2b, 0x6a, 0x48,
];

/// `Cr3ImageType::CrxBix = 0` in `CCTP`/`CCDT`.
const CR3_IMAGE_TYPE_CRX_BIX: u64 = 0;

/// Adaptive Golomb-Rice parameters matching `rawler-0.8.0/src/decompressors/crx/decoder.rs`.
const PREDICT_K_MAX: u32 = 15;
const PREDICT_K_ESCAPE: u32 = 41;
const PREDICT_K_ESCBITS: u32 = 21;

/// ITU T.87 run-length table `J[0..32]` and `1 << J[i]`.
#[rustfmt::skip]
const RUN_J: [u32; 32] = [
    0, 0,  0,  0,  1,  1,  1,  1,
    2, 2,  2,  2,  3,  3,  3,  3,
    4, 4,  5,  5,  6,  6,  7,  7,
    8, 9, 10, 11, 12, 13, 14, 15,
];

#[rustfmt::skip]
const RUN_JSHIFT: [u32; 32] = [
    1 << 0,  1 << 0,  1 << 0,  1 << 0,  1 << 1,  1 << 1,  1 << 1,  1 << 1,
    1 << 2,  1 << 2,  1 << 2,  1 << 2,  1 << 3,  1 << 3,  1 << 3,  1 << 3,
    1 << 4,  1 << 4,  1 << 5,  1 << 5,  1 << 6,  1 << 6,  1 << 7,  1 << 7,
    1 << 8,  1 << 9,  1 << 10, 1 << 11, 1 << 12, 1 << 13, 1 << 14, 1 << 15,
];

const MAX_BOX_ITERATIONS: usize = 512;

/// Error returned by [`try_decode_cr3_lossless`].
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum FastCr3Error {
    /// Caller's generation changed mid-decode; caller must abort without falling back.
    Cancelled,
    /// Unexpected parse or decode error; caller should fall back seamlessly to `rawler`.
    Fallback(String),
}

/// Successful output from [`try_decode_cr3_lossless`].
pub struct FastCr3Output {
    /// Authoritative metadata obtained from `rawler` (`dummy = true`, with `blackareas`
    /// black level recomputed if needed).
    pub raw_image: rawler::RawImage,
    /// Decoded, unmutated row-major 16-bit Bayer pixels (`width * height`).
    pub pixels: Vec<u16>,
}

// ─── Zero-Copy ISO-BMFF / CR3 Box Scanner ────────────────────────────────────

#[inline]
fn be_u16(buf: &[u8], off: usize) -> Option<u16> {
    let b = buf.get(off..off.checked_add(2)?)?;
    Some(u16::from_be_bytes([b[0], b[1]]))
}

#[inline]
fn be_u32(buf: &[u8], off: usize) -> Option<u32> {
    let b = buf.get(off..off.checked_add(4)?)?;
    Some(u32::from_be_bytes([b[0], b[1], b[2], b[3]]))
}

#[inline]
fn be_u64(buf: &[u8], off: usize) -> Option<u64> {
    let b = buf.get(off..off.checked_add(8)?)?;
    Some(u64::from_be_bytes([
        b[0], b[1], b[2], b[3], b[4], b[5], b[6], b[7],
    ]))
}

struct BmffBox<'a> {
    typ: [u8; 4],
    uuid: Option<[u8; 16]>,
    total_size: u64,
    payload: &'a [u8],
}

fn next_bmff_box<'a>(buf: &'a [u8], pos: &mut usize) -> Option<BmffBox<'a>> {
    let start = *pos;
    if start >= buf.len() {
        return None;
    }
    let size32 = be_u32(buf, start)?;
    let typ: [u8; 4] = buf.get(start + 4..start + 8)?.try_into().ok()?;
    let mut header_len: usize = 8;
    let total_size: u64 = if size32 == 1 {
        header_len = 16;
        be_u64(buf, start + 8)?
    } else if size32 == 0 {
        (buf.len() - start) as u64
    } else {
        size32 as u64
    };

    let uuid = if &typ == b"uuid" {
        let u: [u8; 16] = buf
            .get(start + header_len..start.checked_add(header_len + 16)?)?
            .try_into()
            .ok()?;
        header_len += 16;
        Some(u)
    } else {
        None
    };

    let size_usize = usize::try_from(total_size).ok()?;
    if size_usize < header_len {
        return None;
    }
    let end = start.checked_add(size_usize)?;
    let payload = buf.get(start + header_len..end)?;
    *pos = end;
    Some(BmffBox {
        typ,
        uuid,
        total_size,
        payload,
    })
}

fn find_child_box<'a>(parent_payload: &'a [u8], target: &[u8; 4]) -> Option<BmffBox<'a>> {
    let mut pos = 0usize;
    let mut iters = 0usize;
    while pos < parent_payload.len() && iters < MAX_BOX_ITERATIONS {
        iters += 1;
        let b = next_bmff_box(parent_payload, &mut pos)?;
        if &b.typ == target {
            return Some(b);
        }
    }
    None
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) struct Cr3Cmp1Info {
    pub version: u16,
    pub f_width: usize,
    pub f_height: usize,
    pub tile_width: usize,
    pub tile_height: usize,
    pub n_bits: u8,
    pub n_planes: u8,
    pub enc_type: u8,
    pub image_levels: u8,
    pub mdat_hdr_size: usize,
    pub median_bits: u8,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
struct Cr3BmffInfo {
    cmp1: Cr3Cmp1Info,
    raw_offset: usize,
    raw_size: usize,
}

fn parse_cmp1_payload(payload: &[u8], total_box_size: u64) -> Option<Cr3Cmp1Info> {
    if payload.len() < 36 {
        return None;
    }
    let version = be_u16(payload, 4)?;
    let f_width = be_u32(payload, 8)? as usize;
    let f_height = be_u32(payload, 12)? as usize;
    let tile_width = be_u32(payload, 16)? as usize;
    let tile_height = be_u32(payload, 20)? as usize;
    let n_bits = payload[24];
    let n_planes = payload[25] >> 4;
    let enc_type = payload[26] >> 4;
    let image_levels = payload[26] & 0x0F;
    let mdat_hdr_size = be_u32(payload, 28)? as usize;
    let ext_header = be_u32(payload, 32)?;

    let mut median_bits = n_bits;
    if (ext_header & 0x8000_0000) != 0 && n_planes == 4 && total_box_size >= 56 {
        if let Some(flags_56) = be_u32(payload, 56) {
            if (flags_56 & 0x4000_0000) != 0 && total_box_size > 84 {
                if let Some(&mb) = payload.get(84) {
                    median_bits = mb;
                }
            }
        }
    }

    Some(Cr3Cmp1Info {
        version,
        f_width,
        f_height,
        tile_width,
        tile_height,
        n_bits,
        n_planes,
        enc_type,
        image_levels,
        mdat_hdr_size,
        median_bits,
    })
}

fn parse_cr3_desc_raw_trak_id(cr3desc_payload: &[u8]) -> Option<usize> {
    let cctp = find_child_box(cr3desc_payload, b"CCTP")?;
    // Skip 4-byte fullbox version/flags + 4-byte unknown1 + 4-byte lines = 12 bytes.
    let entries = cctp.payload.get(12..)?;
    let mut pos = 0usize;
    let mut iters = 0usize;
    while pos < entries.len() && iters < MAX_BOX_ITERATIONS {
        iters += 1;
        let b = next_bmff_box(entries, &mut pos)?;
        if &b.typ == b"CCDT" && b.payload.len() >= 16 {
            let image_type = be_u64(b.payload, 0)?;
            let trak_index = be_u32(b.payload, 12)?;
            if image_type == CR3_IMAGE_TYPE_CRX_BIX && trak_index > 0 {
                return Some((trak_index - 1) as usize);
            }
        }
    }
    None
}

/// Zero-copy BMFF scan extracting `CMP1` and sample-0 `mdat` span for `CrxBix` track.
fn parse_cr3_bmff_info(buf: &[u8]) -> Option<Cr3BmffInfo> {
    let mut pos = 0usize;
    let mut iters = 0usize;
    let mut saw_ftyp = false;
    let mut moov_payload: Option<&[u8]> = None;

    while pos < buf.len() && iters < MAX_BOX_ITERATIONS {
        iters += 1;
        let b = next_bmff_box(buf, &mut pos)?;
        if &b.typ == b"ftyp" {
            saw_ftyp = true;
        } else if &b.typ == b"moov" {
            moov_payload = Some(b.payload);
            break;
        }
    }
    if !saw_ftyp {
        return None;
    }
    let moov = moov_payload?;

    // Collect `trak` payloads and locate `Cr3DescBox` (`uuid` == `CR3_DESC_UUID`).
    let mut raw_trak_id: Option<usize> = None;
    let mut traks: Vec<&[u8]> = Vec::new();
    let mut mpos = 0usize;
    let mut miters = 0usize;
    while mpos < moov.len() && miters < MAX_BOX_ITERATIONS {
        miters += 1;
        let b = next_bmff_box(moov, &mut mpos)?;
        if &b.typ == b"uuid" && b.uuid == Some(CR3_DESC_UUID) {
            raw_trak_id = parse_cr3_desc_raw_trak_id(b.payload);
        } else if &b.typ == b"trak" {
            traks.push(b.payload);
        }
    }

    let trak = *traks.get(raw_trak_id?)?;
    let mdia = find_child_box(trak, b"mdia")?;
    let minf = find_child_box(mdia.payload, b"minf")?;
    let stbl = find_child_box(minf.payload, b"stbl")?;

    // Locate `stsd` -> `CRAW` -> `CMP1`.
    let stsd = find_child_box(stbl.payload, b"stsd")?;
    // Skip 4-byte fullbox version/flags + 4-byte entry_count = 8 bytes.
    let stsd_entries = stsd.payload.get(8..)?;
    let craw = find_child_box(stsd_entries, b"CRAW")?;
    // Fixed `CrawBox` header fields total 82 bytes before nested boxes (`craw.rs:45-64`).
    let craw_children = craw.payload.get(82..)?;
    let cmp1_box = find_child_box(craw_children, b"CMP1")?;
    let cmp1 = parse_cmp1_payload(cmp1_box.payload, cmp1_box.total_size)?;

    // Locate sample 1 (`image_index == 0`) via `stsc`, `stsz`, and `co64`.
    let stsc = find_child_box(stbl.payload, b"stsc")?;
    let stsc_count = be_u32(stsc.payload, 4)?;
    if stsc_count == 0 {
        return None;
    }
    let first_chunk = be_u32(stsc.payload, 8)?;
    let samples_per_chunk = be_u32(stsc.payload, 12)?;
    if first_chunk == 0 || samples_per_chunk == 0 {
        return None;
    }

    let stsz = find_child_box(stbl.payload, b"stsz")?;
    let fixed_sample_size = be_u32(stsz.payload, 4)?;
    let sample_count = be_u32(stsz.payload, 8)?;
    if sample_count == 0 {
        return None;
    }
    let raw_size = if fixed_sample_size > 0 {
        fixed_sample_size as usize
    } else {
        be_u32(stsz.payload, 12)? as usize
    };

    let co64 = find_child_box(stbl.payload, b"co64")?;
    let co64_count = be_u32(co64.payload, 4)? as usize;
    let chunk_idx = (first_chunk as usize).checked_sub(1)?;
    if chunk_idx >= co64_count {
        return None;
    }
    let raw_offset_u64 = be_u64(co64.payload, 8usize.checked_add(chunk_idx.checked_mul(8)?)?)?;
    let raw_offset = usize::try_from(raw_offset_u64).ok()?;
    let raw_end = raw_offset.checked_add(raw_size)?;
    if raw_end > buf.len() {
        return None;
    }

    // Strict lossless-only eligibility gate (`levels == 0, enc_type == 0, n_planes == 4`).
    if !matches!(cmp1.version, 0x100 | 0x200)
        || cmp1.image_levels != 0
        || cmp1.enc_type != 0
        || cmp1.n_planes != 4
        || cmp1.n_bits == 0
        || cmp1.n_bits > 16
        || cmp1.f_width == 0
        || cmp1.f_height == 0
        || cmp1.f_width % 2 != 0
        || cmp1.f_height % 2 != 0
        || cmp1.tile_width == 0
        || cmp1.tile_height == 0
        || cmp1.tile_width % 2 != 0
        || cmp1.tile_height % 2 != 0
        || cmp1.median_bits == 0
        || cmp1.median_bits > 16
        || cmp1.mdat_hdr_size > raw_size
    {
        return None;
    }

    let tile_cols = cmp1.f_width.div_ceil(cmp1.tile_width);
    let tile_rows = cmp1.f_height.div_ceil(cmp1.tile_height);
    if tile_cols == 0 || tile_cols > 0xFF || tile_rows == 0 || tile_rows > 0xFF {
        return None;
    }

    Some(Cr3BmffInfo {
        cmp1,
        raw_offset,
        raw_size,
    })
}

// ─── CRX MDAT Header Parser (`levels == 0`) ──────────────────────────────────

#[derive(Debug, Clone)]
struct CrxPlaneMeta {
    support_partial: bool,
    rounded_bits_mask: i32,
    band_data_start: usize,
    band_data_size: usize,
}

#[derive(Debug, Clone)]
struct CrxTileMeta {
    tile_width: usize,
    tile_height: usize,
    plane_width: usize,
    plane_height: usize,
    planes: [CrxPlaneMeta; 4],
}

fn parse_crx_mdat_header(
    mdat_hdr: &[u8],
    data_len: usize,
    cmp1: &Cr3Cmp1Info,
) -> Result<(Vec<CrxTileMeta>, usize, usize), FastCr3Error> {
    let tile_cols = cmp1.f_width.div_ceil(cmp1.tile_width);
    let tile_rows = cmp1.f_height.div_ceil(cmp1.tile_height);
    let expected_tiles = tile_cols
        .checked_mul(tile_rows)
        .ok_or_else(|| FastCr3Error::Fallback("CRX tile count overflow".into()))?;

    let mut pos = 0usize;
    let read_u16 = |p: &mut usize| -> Option<u16> {
        let v = be_u16(mdat_hdr, *p)?;
        *p += 2;
        Some(v)
    };
    let read_u32 = |p: &mut usize| -> Option<u32> {
        let v = be_u32(mdat_hdr, *p)?;
        *p += 4;
        Some(v)
    };

    let mut tiles = Vec::with_capacity(expected_tiles);
    let mut tile_offset = 0usize;

    let mut ind = read_u16(&mut pos)
        .ok_or_else(|| FastCr3Error::Fallback("CRX mdat header empty".into()))?;

    loop {
        match ind {
            0xFF01 | 0xFF11 => {
                let size = read_u16(&mut pos)
                    .ok_or_else(|| FastCr3Error::Fallback("CRX truncated tile header".into()))?;
                let tile_size = read_u32(&mut pos)
                    .ok_or_else(|| FastCr3Error::Fallback("CRX truncated tile_size".into()))?
                    as usize;
                let flags = read_u32(&mut pos)
                    .ok_or_else(|| FastCr3Error::Fallback("CRX truncated tile flags".into()))?;
                let tail_sign = flags & 0xFFFF;
                let extra_size = if size == 16 {
                    if tail_sign != 0x4000 {
                        return Err(FastCr3Error::Fallback(format!(
                            "CRX unexpected tile tail_sign 0x{tail_sign:x}"
                        )));
                    }
                    let qp_data_size = read_u32(&mut pos)
                        .ok_or_else(|| FastCr3Error::Fallback("CRX truncated qp_data_size".into()))?
                        as usize;
                    let mdat_extra = read_u16(&mut pos)
                        .ok_or_else(|| FastCr3Error::Fallback("CRX truncated mdat_extra".into()))?
                        as usize;
                    let term = read_u16(&mut pos)
                        .ok_or_else(|| FastCr3Error::Fallback("CRX truncated tile term".into()))?;
                    if term != 0 {
                        return Err(FastCr3Error::Fallback("CRX nonzero tile terminator".into()));
                    }
                    qp_data_size
                        .checked_add(mdat_extra)
                        .ok_or_else(|| FastCr3Error::Fallback("CRX extra_size overflow".into()))?
                } else if size == 8 && tail_sign == 0 {
                    0
                } else {
                    return Err(FastCr3Error::Fallback(format!(
                        "CRX unexpected tile size={size} tail_sign=0x{tail_sign:x}"
                    )));
                };

                let tile_id = tiles.len();
                let tile_col_idx = tile_id % tile_cols;
                let tile_row_idx = tile_id / tile_cols;
                let tile_width = if tile_col_idx + 1 < tile_cols {
                    cmp1.tile_width
                } else {
                    cmp1.f_width
                        .checked_sub(cmp1.tile_width * (tile_cols - 1))
                        .ok_or_else(|| FastCr3Error::Fallback("CRX tile_width underflow".into()))?
                };
                let tile_height = if tile_row_idx + 1 < tile_rows {
                    cmp1.tile_height
                } else {
                    cmp1.f_height
                        .checked_sub(cmp1.tile_height * (tile_rows - 1))
                        .ok_or_else(|| FastCr3Error::Fallback("CRX tile_height underflow".into()))?
                };
                if tile_width == 0
                    || tile_height == 0
                    || tile_width % 2 != 0
                    || tile_height % 2 != 0
                {
                    return Err(FastCr3Error::Fallback(
                        "CRX odd or zero tile dimensions".into(),
                    ));
                }

                let tile_data_base = tile_offset
                    .checked_add(extra_size)
                    .ok_or_else(|| FastCr3Error::Fallback("CRX tile base overflow".into()))?;

                ind = read_u16(&mut pos)
                    .ok_or_else(|| FastCr3Error::Fallback("CRX missing plane header".into()))?;

                let mut plane_metas: Vec<CrxPlaneMeta> = Vec::with_capacity(4);
                let mut plane_offset = 0usize;
                let mut plane_sizes_sum = 0usize;

                while matches!(ind, 0xFF02 | 0xFF12) {
                    let _psize_hdr = read_u16(&mut pos).ok_or_else(|| {
                        FastCr3Error::Fallback("CRX truncated plane hdr size".into())
                    })?;
                    let plane_size = read_u32(&mut pos).ok_or_else(|| {
                        FastCr3Error::Fallback("CRX truncated plane_size".into())
                    })? as usize;
                    let pflags = read_u32(&mut pos).ok_or_else(|| {
                        FastCr3Error::Fallback("CRX truncated plane flags".into())
                    })?;
                    if (pflags & 0x00FF_FFFF) != 0 {
                        return Err(FastCr3Error::Fallback(format!(
                            "CRX unexpected plane flags 0x{pflags:x}"
                        )));
                    }
                    let support_partial = (pflags & 0x0800_0000) != 0;
                    let raw_rbm = ((pflags >> 25) & 0x3) as i32;
                    let rounded_bits_mask = if raw_rbm != 0 { 1 << (raw_rbm - 1) } else { 0 };

                    ind = read_u16(&mut pos).ok_or_else(|| {
                        FastCr3Error::Fallback("CRX missing subband header".into())
                    })?;

                    let mut band_count = 0usize;
                    let mut band_sizes_sum = 0usize;
                    let mut first_band_start = 0usize;
                    let mut first_band_size = 0usize;

                    while matches!(ind, 0xFF03 | 0xFF13) {
                        let bsize_hdr = read_u16(&mut pos).ok_or_else(|| {
                            FastCr3Error::Fallback("CRX truncated subband hdr size".into())
                        })?;
                        let subband_size = read_u32(&mut pos).ok_or_else(|| {
                            FastCr3Error::Fallback("CRX truncated subband_size".into())
                        })? as usize;

                        let unused_bytes: usize = match ind {
                            0xFF03 if bsize_hdr == 8 => {
                                let bflags = read_u32(&mut pos).ok_or_else(|| {
                                    FastCr3Error::Fallback("CRX truncated 0xFF03 flags".into())
                                })?;
                                (bflags & 0x7FFFF) as usize
                            }
                            0xFF13 if bsize_hdr == 16 => {
                                let _bflags = read_u16(&mut pos).ok_or_else(|| {
                                    FastCr3Error::Fallback("CRX truncated 0xFF13 flags".into())
                                })?;
                                let _qmult = read_u16(&mut pos).ok_or_else(|| {
                                    FastCr3Error::Fallback("CRX truncated 0xFF13 qmult".into())
                                })?;
                                let _qbase = read_u32(&mut pos).ok_or_else(|| {
                                    FastCr3Error::Fallback("CRX truncated 0xFF13 qbase".into())
                                })?;
                                let unused = read_u16(&mut pos).ok_or_else(|| {
                                    FastCr3Error::Fallback("CRX truncated 0xFF13 unused".into())
                                })? as usize;
                                let end_marker = read_u16(&mut pos).ok_or_else(|| {
                                    FastCr3Error::Fallback("CRX truncated 0xFF13 end".into())
                                })?;
                                if end_marker != 0 {
                                    return Err(FastCr3Error::Fallback(
                                        "CRX nonzero 0xFF13 end marker".into(),
                                    ));
                                }
                                unused
                            }
                            _ => {
                                return Err(FastCr3Error::Fallback(format!(
                                    "CRX invalid subband header ind=0x{ind:x} size={bsize_hdr}"
                                )));
                            }
                        };

                        if subband_size == 0
                            || subband_size % 8 != 0
                            || unused_bytes > subband_size
                        {
                            return Err(FastCr3Error::Fallback(
                                "CRX invalid subband_size / unused_bytes".into(),
                            ));
                        }

                        if band_count == 0 {
                            first_band_start = tile_data_base
                                .checked_add(plane_offset)
                                .ok_or_else(|| {
                                    FastCr3Error::Fallback("CRX band start overflow".into())
                                })?;
                            first_band_size = subband_size - unused_bytes;
                        }
                        band_count += 1;
                        band_sizes_sum = band_sizes_sum
                            .checked_add(subband_size)
                            .ok_or_else(|| FastCr3Error::Fallback("CRX band sum overflow".into()))?;

                        // Multi-tile headers omit the trailing 0x0000 terminator (`mdat.rs:400`).
                        ind = read_u16(&mut pos).unwrap_or(0x0000);
                    }

                    if band_count != 1 || band_sizes_sum != plane_size {
                        return Err(FastCr3Error::Fallback(format!(
                            "CRX levels=0 plane expects 1 subband matching plane_size (got {band_count}, sum={band_sizes_sum} vs {plane_size})"
                        )));
                    }
                    let band_end = first_band_start
                        .checked_add(first_band_size)
                        .ok_or_else(|| FastCr3Error::Fallback("CRX band end overflow".into()))?;
                    if band_end > data_len {
                        return Err(FastCr3Error::Fallback(
                            "CRX subband slice exceeds mdat data length".into(),
                        ));
                    }

                    plane_metas.push(CrxPlaneMeta {
                        support_partial,
                        rounded_bits_mask,
                        band_data_start: first_band_start,
                        band_data_size: first_band_size,
                    });
                    plane_offset = plane_offset
                        .checked_add(plane_size)
                        .ok_or_else(|| FastCr3Error::Fallback("CRX plane_offset overflow".into()))?;
                    plane_sizes_sum = plane_sizes_sum
                        .checked_add(plane_size)
                        .ok_or_else(|| FastCr3Error::Fallback("CRX plane sum overflow".into()))?;
                }

                let expected_plane_sum = tile_size
                    .checked_sub(extra_size)
                    .ok_or_else(|| FastCr3Error::Fallback("CRX tile_size < extra_size".into()))?;
                if plane_metas.len() != 4 || plane_sizes_sum != expected_plane_sum {
                    return Err(FastCr3Error::Fallback(format!(
                        "CRX tile plane count/size mismatch (planes={}, sum={}, expected={})",
                        plane_metas.len(),
                        plane_sizes_sum,
                        expected_plane_sum
                    )));
                }

                let planes_arr: [CrxPlaneMeta; 4] = plane_metas
                    .try_into()
                    .map_err(|_| FastCr3Error::Fallback("CRX expected 4 planes".into()))?;

                tiles.push(CrxTileMeta {
                    tile_width,
                    tile_height,
                    plane_width: tile_width >> 1,
                    plane_height: tile_height >> 1,
                    planes: planes_arr,
                });

                tile_offset = tile_offset
                    .checked_add(tile_size)
                    .ok_or_else(|| FastCr3Error::Fallback("CRX tile_offset overflow".into()))?;
            }
            0x0000 => break,
            other => {
                return Err(FastCr3Error::Fallback(format!(
                    "CRX unexpected mdat header indicator 0x{other:04x}"
                )));
            }
        }
    }

    if tiles.len() != expected_tiles {
        return Err(FastCr3Error::Fallback(format!(
            "CRX tile count mismatch: parsed {} vs expected {}",
            tiles.len(),
            expected_tiles
        )));
    }

    Ok((tiles, tile_cols, tile_rows))
}

// ─── 64-Bit Register MSB BitReader & Adaptive Golomb-Rice Decoder ────────────

struct FastRiceDecoder<'a> {
    data: &'a [u8],
    pos: usize,
    buf: u64,
    bits: u32,
    k_param: u32,
}

impl<'a> FastRiceDecoder<'a> {
    #[inline]
    fn new(data: &'a [u8]) -> Self {
        let mut r = Self {
            data,
            pos: 0,
            buf: 0,
            bits: 0,
            k_param: 0,
        };
        r.refill();
        r
    }

    /// Refills `buf` up to `57..=64` valid bits. Must only be called when `self.bits <= 56`.
    #[inline(always)]
    fn refill(&mut self) {
        debug_assert!(self.bits <= 56);
        if self.pos + 8 <= self.data.len() {
            let w = &self.data[self.pos..self.pos + 8];
            let raw = u64::from_be_bytes([w[0], w[1], w[2], w[3], w[4], w[5], w[6], w[7]]);
            let added = (64 - self.bits) & !7; // 8..=64
            let mask = !0u64 << (64 - added);
            self.buf |= (raw & mask) >> self.bits;
            self.pos += (added >> 3) as usize;
            self.bits += added;
        } else {
            self.refill_tail();
        }
    }

    #[cold]
    #[inline(never)]
    fn refill_tail(&mut self) {
        while self.bits <= 56 && self.pos < self.data.len() {
            self.buf |= (self.data[self.pos] as u64) << (56 - self.bits);
            self.pos += 1;
            self.bits += 8;
        }
    }

    #[inline(always)]
    fn read_bit(&mut self) -> Result<u32, FastCr3Error> {
        if self.bits == 0 {
            self.refill();
            if self.bits == 0 {
                return Err(FastCr3Error::Fallback(
                    "CRX bitstream EOF in read_bit".into(),
                ));
            }
        }
        let b = (self.buf >> 63) as u32;
        self.buf <<= 1;
        self.bits -= 1;
        Ok(b)
    }

    #[inline(always)]
    fn read_bits(&mut self, n: u32) -> Result<u32, FastCr3Error> {
        debug_assert!(n <= 32);
        if n == 0 {
            return Ok(0);
        }
        if self.bits < n {
            self.refill();
            if self.bits < n {
                return Err(FastCr3Error::Fallback(
                    "CRX bitstream EOF in read_bits".into(),
                ));
            }
        }
        let val = (self.buf >> (64 - n)) as u32;
        self.buf <<= n;
        self.bits -= n;
        Ok(val)
    }

    /// Counts leading 0-bits until the terminating 1-bit (consuming the 1-bit),
    /// matching `bitstream_io::BitReader::read_unary::<1>()`.
    #[inline(always)]
    fn read_unary_zeros(&mut self) -> Result<u32, FastCr3Error> {
        if self.bits < 32 {
            self.refill();
        }
        let lz = self.buf.leading_zeros();
        if lz < self.bits {
            let consume = lz + 1;
            if consume == 64 {
                self.buf = 0;
            } else {
                self.buf <<= consume;
            }
            self.bits -= consume;
            return Ok(lz);
        }
        self.read_unary_zeros_slow()
    }

    #[cold]
    #[inline(never)]
    fn read_unary_zeros_slow(&mut self) -> Result<u32, FastCr3Error> {
        let mut total = self.bits;
        self.buf = 0;
        self.bits = 0;
        loop {
            self.refill();
            if self.bits == 0 {
                return Err(FastCr3Error::Fallback("CRX bitstream EOF in unary".into()));
            }
            let lz = self.buf.leading_zeros();
            if lz < self.bits {
                let consume = lz + 1;
                if consume == 64 {
                    self.buf = 0;
                } else {
                    self.buf <<= consume;
                }
                self.bits -= consume;
                return total
                    .checked_add(lz)
                    .ok_or_else(|| FastCr3Error::Fallback("CRX unary count overflow".into()));
            }
            total = total
                .checked_add(self.bits)
                .ok_or_else(|| FastCr3Error::Fallback("CRX unary count overflow".into()))?;
            self.buf = 0;
            self.bits = 0;
        }
    }

    #[inline(always)]
    fn rice_decode(&mut self) -> Result<u32, FastCr3Error> {
        let prefix = self.read_unary_zeros()?;
        if prefix >= PREDICT_K_ESCAPE {
            self.read_bits(PREDICT_K_ESCBITS)
        } else if self.k_param > 0 {
            let rem = self.read_bits(self.k_param)?;
            Ok((prefix << self.k_param) | rem)
        } else {
            Ok(prefix)
        }
    }

    #[inline(always)]
    fn adaptive_rice_decode(&mut self, adapt_k: bool, k_max: u32) -> Result<u32, FastCr3Error> {
        let val = self.rice_decode()?;
        if adapt_k {
            self.k_param = Self::predict_k_param_max(self.k_param, val, k_max);
        }
        Ok(val)
    }

    #[inline(always)]
    fn update_k_param(&mut self, bit_code: u32, k_max: u32) {
        self.k_param = Self::predict_k_param_max(self.k_param, bit_code, k_max);
    }

    #[inline(always)]
    fn predict_k_param_max(prev_k: u32, value: u32, k_max: u32) -> u32 {
        let mut new_k = prev_k;
        if (value >> prev_k) > 2 {
            new_k += 1;
        }
        if (value >> prev_k) > 5 {
            new_k += 1;
        }
        if value < ((1u32 << prev_k) >> 1) {
            new_k -= 1;
        }
        if k_max > 0 {
            new_k.min(k_max)
        } else {
            new_k
        }
    }
}

#[inline(always)]
fn error_code_signed(bit_code: u32) -> i32 {
    -((bit_code & 1) as i32) ^ ((bit_code >> 1) as i32)
}

#[inline(always)]
fn med(a: i32, b: i32, c: i32) -> i32 {
    let hi = a.max(b);
    let lo = a.min(b);
    if c >= hi {
        lo
    } else if c <= lo {
        hi
    } else {
        a.wrapping_add(b).wrapping_sub(c)
    }
}

#[inline(always)]
fn symbol_run_count(
    rice: &mut FastRiceDecoder<'_>,
    s_param: &mut u32,
    remaining: u32,
) -> Result<u32, FastCr3Error> {
    debug_assert!(remaining > 1);
    let mut run_cnt: u32 = 1;
    while run_cnt != remaining && rice.read_bit()? == 1 {
        run_cnt += RUN_JSHIFT[*s_param as usize];
        if run_cnt > remaining {
            run_cnt = remaining;
            break;
        }
        *s_param = (*s_param + 1).min(31);
    }
    if run_cnt < remaining {
        let j = RUN_J[*s_param as usize];
        if j > 0 {
            run_cnt += rice.read_bits(j)?;
        }
        *s_param = s_param.saturating_sub(1);
        if run_cnt > remaining {
            return Err(FastCr3Error::Fallback(
                "CRX run-length exceeded remaining line width".into(),
            ));
        }
    }
    Ok(run_cnt)
}

// ─── CRX Line Decoders (Exact Match to `rawler` `crx/decoder.rs`) ────────────

fn decode_top_line(
    rice: &mut FastRiceDecoder<'_>,
    s_param: &mut u32,
    cur: &mut [i32],
    width: usize,
) -> Result<(), FastCr3Error> {
    let mut pos = 1usize;
    let mut remaining = width as u32;
    cur[0] = 0;

    while remaining > 1 {
        let a = cur[pos - 1];
        if a != 0 {
            cur[pos] = a;
        } else {
            if rice.read_bit()? == 1 {
                let n_syms = symbol_run_count(rice, s_param, remaining)?;
                remaining = remaining.saturating_sub(n_syms);
                for _ in 0..n_syms {
                    cur[pos] = cur[pos - 1];
                    pos += 1;
                }
                if remaining == 0 {
                    break;
                }
            }
            cur[pos] = 0;
        }
        let bit_code = rice.adaptive_rice_decode(true, PREDICT_K_MAX)?;
        cur[pos] = cur[pos].wrapping_add(error_code_signed(bit_code));
        pos += 1;
        remaining = remaining.saturating_sub(1);
    }

    if remaining == 1 {
        let x = cur[pos - 1];
        let bit_code = rice.adaptive_rice_decode(true, PREDICT_K_MAX)?;
        cur[pos] = x.wrapping_add(error_code_signed(bit_code));
        pos += 1;
    }

    cur[pos] = cur[pos - 1].wrapping_add(1);
    Ok(())
}

fn decode_nontop_line(
    rice: &mut FastRiceDecoder<'_>,
    s_param: &mut u32,
    prev: &[i32],
    cur: &mut [i32],
    width: usize,
) -> Result<(), FastCr3Error> {
    let mut pos = 1usize;
    let mut remaining = width as u32;
    cur[0] = prev[1];

    while remaining > 1 {
        let a = cur[pos - 1];
        let b = prev[pos];
        let d = prev[pos + 1];
        let x;
        if a == b && a == d {
            if rice.read_bit()? == 1 {
                let n_syms = symbol_run_count(rice, s_param, remaining)?;
                remaining = remaining.saturating_sub(n_syms);
                for _ in 0..n_syms {
                    cur[pos] = cur[pos - 1];
                    pos += 1;
                }
            }
            if remaining > 0 {
                x = prev[pos];
            } else {
                remaining = remaining.saturating_sub(1);
                continue;
            }
        } else {
            let c = prev[pos - 1];
            x = med(a, b, c);
        }

        let mut bit_code = rice.adaptive_rice_decode(false, PREDICT_K_MAX)?;
        cur[pos] = x.wrapping_add(error_code_signed(bit_code));
        if remaining > 1 {
            let delta = prev[pos + 1].wrapping_sub(prev[pos]).wrapping_shl(1);
            bit_code = bit_code.wrapping_add(delta.unsigned_abs()) >> 1;
        }
        rice.update_k_param(bit_code, PREDICT_K_MAX);
        pos += 1;
        remaining = remaining.saturating_sub(1);
    }

    if remaining == 1 {
        let x = med(cur[pos - 1], prev[pos], prev[pos - 1]);
        let bit_code = rice.adaptive_rice_decode(true, PREDICT_K_MAX)?;
        cur[pos] = x.wrapping_add(error_code_signed(bit_code));
        pos += 1;
    }

    cur[pos] = cur[pos - 1].wrapping_add(1);
    Ok(())
}

#[allow(clippy::too_many_arguments)]
#[inline(always)]
fn decode_symbol_rounded(
    rice: &mut FastRiceDecoder<'_>,
    prev: &[i32],
    cur: &mut [i32],
    pos: &mut usize,
    rounded_bits_mask: i32,
    rounded_bits: i32,
    use_med: bool,
    not_eol: bool,
) -> Result<(), FastCr3Error> {
    let p = *pos;
    let sym = if use_med {
        med(cur[p - 1], prev[p], prev[p - 1])
    } else {
        prev[p]
    };
    let bit_code = rice.adaptive_rice_decode(false, PREDICT_K_MAX)?;
    let mut code = error_code_signed(bit_code);
    let x = rounded_bits_mask
        .wrapping_mul(2)
        .wrapping_mul(code)
        .wrapping_add(code >> 31);
    cur[p] = x.wrapping_add(sym);

    if not_eol {
        let b = prev[p];
        let d = prev[p + 1];
        if d > b {
            code = d.wrapping_sub(b).wrapping_add(rounded_bits_mask - 1) >> rounded_bits;
        } else {
            code = -(b.wrapping_sub(d).wrapping_add(rounded_bits_mask) >> rounded_bits);
        }
        rice.update_k_param(
            bit_code.wrapping_add(2u32.wrapping_mul(code.unsigned_abs())) >> 1,
            PREDICT_K_MAX,
        );
    } else {
        rice.update_k_param(bit_code, PREDICT_K_MAX);
    }

    *pos = p + 1;
    Ok(())
}

fn decode_top_line_rounded(
    rice: &mut FastRiceDecoder<'_>,
    s_param: &mut u32,
    cur: &mut [i32],
    width: usize,
    rounded_bits_mask: i32,
) -> Result<(), FastCr3Error> {
    let mut pos = 1usize;
    let mut remaining = width as u32;
    cur[0] = 0;

    while remaining > 1 {
        let a = cur[pos - 1];
        if a.wrapping_abs() > rounded_bits_mask {
            cur[pos] = a;
        } else {
            if rice.read_bit()? == 1 {
                let n_syms = symbol_run_count(rice, s_param, remaining)?;
                remaining = remaining.saturating_sub(n_syms);
                for _ in 0..n_syms {
                    cur[pos] = cur[pos - 1];
                    pos += 1;
                }
                if remaining == 0 {
                    break;
                }
            }
            cur[pos] = 0;
        }
        let bit_code = rice.adaptive_rice_decode(true, PREDICT_K_MAX)?;
        let code = error_code_signed(bit_code);
        cur[pos] = cur[pos].wrapping_add(
            rounded_bits_mask
                .wrapping_mul(2)
                .wrapping_mul(code)
                .wrapping_add(code >> 31),
        );
        pos += 1;
        remaining = remaining.saturating_sub(1);
    }

    if remaining == 1 {
        let bit_code = rice.adaptive_rice_decode(true, PREDICT_K_MAX)?;
        let code = error_code_signed(bit_code);
        cur[pos] = cur[pos].wrapping_add(
            rounded_bits_mask
                .wrapping_mul(2)
                .wrapping_mul(code)
                .wrapping_add(code >> 31),
        );
        pos += 1;
    }

    cur[pos] = cur[pos - 1].wrapping_add(1);
    Ok(())
}

fn decode_nontop_line_rounded(
    rice: &mut FastRiceDecoder<'_>,
    s_param: &mut u32,
    prev: &mut [i32],
    cur: &mut [i32],
    width: usize,
    rounded_bits_mask: i32,
    rounded_bits: i32,
) -> Result<(), FastCr3Error> {
    let mut pos = 1usize;
    let mut remaining = width as u32;
    let mut value_reached = false;
    prev[0] = prev[1];
    cur[0] = prev[1];

    while remaining > 1 {
        if prev[pos + 1].wrapping_sub(prev[pos]).wrapping_abs() > rounded_bits_mask {
            decode_symbol_rounded(
                rice,
                prev,
                cur,
                &mut pos,
                rounded_bits_mask,
                rounded_bits,
                true,
                true,
            )?;
            value_reached = true;
        } else if value_reached
            || prev[pos - 1].wrapping_sub(cur[pos - 1]).wrapping_abs() > rounded_bits_mask
        {
            decode_symbol_rounded(
                rice,
                prev,
                cur,
                &mut pos,
                rounded_bits_mask,
                rounded_bits,
                true,
                true,
            )?;
            value_reached = false;
        } else {
            if rice.read_bit()? == 1 {
                let n_syms = symbol_run_count(rice, s_param, remaining)?;
                remaining = remaining.saturating_sub(n_syms);
                for _ in 0..n_syms {
                    cur[pos] = cur[pos - 1];
                    pos += 1;
                }
            }
            if remaining > 1 {
                decode_symbol_rounded(
                    rice,
                    prev,
                    cur,
                    &mut pos,
                    rounded_bits_mask,
                    rounded_bits,
                    false,
                    true,
                )?;
                // Note: `pos` was already incremented inside `decode_symbol_rounded` (`decoder.rs:547`).
                value_reached =
                    prev[pos].wrapping_sub(prev[pos - 1]).wrapping_abs() > rounded_bits_mask;
            } else if remaining == 1 {
                decode_symbol_rounded(
                    rice,
                    prev,
                    cur,
                    &mut pos,
                    rounded_bits_mask,
                    rounded_bits,
                    false,
                    false,
                )?;
            }
        }
        remaining = remaining.saturating_sub(1);
    }

    if remaining == 1 {
        decode_symbol_rounded(
            rice,
            prev,
            cur,
            &mut pos,
            rounded_bits_mask,
            rounded_bits,
            true,
            false,
        )?;
    }

    cur[pos] = cur[pos - 1].wrapping_add(1);
    Ok(())
}

fn decode_top_line_no_ref(
    rice: &mut FastRiceDecoder<'_>,
    s_param: &mut u32,
    prev: &mut [i32],
    cur: &mut [i32],
    line_k: &mut [u32],
    width: usize,
) -> Result<(), FastCr3Error> {
    let mut pos = 1usize;
    let mut remaining = width as u32;
    prev[0] = 0;
    cur[0] = 0;

    while remaining > 1 {
        if cur[pos - 1] != 0 {
            let bit_code = rice.adaptive_rice_decode(true, PREDICT_K_MAX)?;
            cur[pos] = error_code_signed(bit_code);
        } else {
            if rice.read_bit()? == 1 {
                let n_syms = symbol_run_count(rice, s_param, remaining)?;
                remaining = remaining.saturating_sub(n_syms);
                for _ in 0..n_syms {
                    cur[pos] = 0;
                    line_k[pos - 1] = 0;
                    pos += 1;
                }
                if remaining == 0 {
                    break;
                }
            }
            let bit_code = rice.adaptive_rice_decode(true, PREDICT_K_MAX)?;
            cur[pos] = error_code_signed(bit_code + 1);
        }
        line_k[pos - 1] = rice.k_param;
        pos += 1;
        remaining = remaining.saturating_sub(1);
    }

    if remaining == 1 {
        let bit_code = rice.adaptive_rice_decode(true, PREDICT_K_MAX)?;
        cur[pos] = error_code_signed(bit_code);
        line_k[pos - 1] = rice.k_param;
        pos += 1;
    }

    cur[pos] = 0;
    Ok(())
}

fn decode_nontop_line_no_ref(
    rice: &mut FastRiceDecoder<'_>,
    s_param: &mut u32,
    prev: &[i32],
    cur: &mut [i32],
    line_k: &mut [u32],
    width: usize,
) -> Result<(), FastCr3Error> {
    let mut pos = 1usize;
    let mut remaining = width as u32;

    while remaining > 1 {
        if (prev[pos + 1] | prev[pos] | cur[pos - 1]) != 0 {
            let bit_code = rice.adaptive_rice_decode(true, 0)?;
            cur[pos] = error_code_signed(bit_code);
            if line_k[pos].saturating_sub(rice.k_param) <= 1 {
                if rice.k_param >= 15 {
                    rice.k_param = 15;
                }
            } else {
                rice.k_param += 1;
            }
        } else {
            if rice.read_bit()? == 1 {
                let n_syms = symbol_run_count(rice, s_param, remaining)?;
                remaining = remaining.saturating_sub(n_syms);
                for _ in 0..n_syms {
                    cur[pos] = 0;
                    line_k[pos - 1] = 0;
                    pos += 1;
                }
            }
            if remaining <= 1 {
                if remaining == 1 {
                    let bit_code = rice.adaptive_rice_decode(true, PREDICT_K_MAX)?;
                    cur[pos] = error_code_signed(bit_code + 1);
                    line_k[pos - 1] = rice.k_param;
                    pos += 1;
                    remaining = remaining.saturating_sub(1);
                }
                break;
            } else {
                let bit_code = rice.adaptive_rice_decode(true, 0)?;
                cur[pos] = error_code_signed(bit_code + 1);
                if line_k[pos].saturating_sub(rice.k_param) <= 1 {
                    if rice.k_param >= 15 {
                        rice.k_param = 15;
                    }
                } else {
                    rice.k_param += 1;
                }
            }
        }
        line_k[pos - 1] = rice.k_param;
        pos += 1;
        remaining = remaining.saturating_sub(1);
    }

    if remaining == 1 {
        let bit_code = rice.adaptive_rice_decode(true, PREDICT_K_MAX)?;
        cur[pos] = error_code_signed(bit_code);
        line_k[pos - 1] = rice.k_param;
    }

    Ok(())
}

// ─── Parallel Plane Decode + Row-Pair Bayer Interleave ───────────────────────

struct PlaneJob<'a> {
    plane_width: usize,
    plane_height: usize,
    support_partial: bool,
    rounded_bits_mask: i32,
    band_data: &'a [u8],
}

fn decode_plane_lossless(
    job: &PlaneJob<'_>,
    median: i32,
    max_val: i32,
    cancel: Option<DecodeCancel<'_>>,
) -> Result<Vec<u16>, FastCr3Error> {
    let pw = job.plane_width;
    let ph = job.plane_height;
    let line_len = pw + 2;

    let mut prev_line = vec![0i32; line_len];
    let mut cur_line = vec![0i32; line_len];
    let mut line_k = if !job.support_partial {
        vec![0u32; line_len]
    } else {
        Vec::new()
    };

    let rounded_bits_mask = if job.support_partial {
        job.rounded_bits_mask
    } else {
        0
    };
    let mut rounded_bits = 0i32;
    if job.support_partial && rounded_bits_mask > 0 {
        rounded_bits = 1;
        if (rounded_bits_mask & !1) != 0 {
            while (rounded_bits_mask >> rounded_bits) != 0 {
                rounded_bits += 1;
            }
        }
    }

    let mut rice = FastRiceDecoder::new(job.band_data);
    let mut s_param = 0u32;

    let plane_pixels = pw
        .checked_mul(ph)
        .ok_or_else(|| FastCr3Error::Fallback("CRX plane pixel count overflow".into()))?;
    let mut plane_out = vec![0u16; plane_pixels];

    for (row, out_row) in plane_out.chunks_exact_mut(pw).enumerate() {
        if (row & 127) == 0 && cancel.is_some_and(DecodeCancel::is_cancelled) {
            return Err(FastCr3Error::Cancelled);
        }

        if row == 0 {
            if job.support_partial {
                if rounded_bits_mask <= 0 {
                    decode_top_line(&mut rice, &mut s_param, &mut cur_line, pw)?;
                } else {
                    decode_top_line_rounded(
                        &mut rice,
                        &mut s_param,
                        &mut cur_line,
                        pw,
                        rounded_bits_mask,
                    )?;
                }
            } else {
                decode_top_line_no_ref(
                    &mut rice,
                    &mut s_param,
                    &mut prev_line,
                    &mut cur_line,
                    &mut line_k,
                    pw,
                )?;
            }
        } else {
            std::mem::swap(&mut prev_line, &mut cur_line);
            if !job.support_partial {
                decode_nontop_line_no_ref(
                    &mut rice,
                    &mut s_param,
                    &prev_line,
                    &mut cur_line,
                    &mut line_k,
                    pw,
                )?;
            } else if rounded_bits_mask <= 0 {
                decode_nontop_line(&mut rice, &mut s_param, &prev_line, &mut cur_line, pw)?;
            } else {
                decode_nontop_line_rounded(
                    &mut rice,
                    &mut s_param,
                    &mut prev_line,
                    &mut cur_line,
                    pw,
                    rounded_bits_mask,
                    rounded_bits,
                )?;
            }
        }

        // Convert L1D-hot `cur_line[1..=pw]` straight into final `u16` plane row (`enc_type == 0`).
        for (dst, &v) in out_row.iter_mut().zip(&cur_line[1..=pw]) {
            *dst = v.wrapping_add(median).clamp(0, max_val) as u16;
        }
    }

    Ok(plane_out)
}

/// Decodes a Canon CRX Lossless (`levels == 0, enc_type == 0, n_planes == 4`) `mdat` buffer
/// using 2-stage zero-`unsafe`, zero-per-row-alloc Rayon parallelism.
pub(crate) fn decode_crx_lossless(
    mdat: &[u8],
    cmp1: &Cr3Cmp1Info,
    cancel: Option<DecodeCancel<'_>>,
) -> Result<Vec<u16>, FastCr3Error> {
    if cancel.is_some_and(DecodeCancel::is_cancelled) {
        return Err(FastCr3Error::Cancelled);
    }
    if cmp1.image_levels != 0 || cmp1.enc_type != 0 || cmp1.n_planes != 4 {
        return Err(FastCr3Error::Fallback(format!(
            "unsupported CRX mode: levels={}, enc_type={}, n_planes={}",
            cmp1.image_levels, cmp1.enc_type, cmp1.n_planes
        )));
    }
    if cmp1.median_bits == 0
        || cmp1.median_bits > 16
        || cmp1.tile_width < 2
        || cmp1.tile_height < 2
        || cmp1.tile_width % 2 != 0
        || cmp1.tile_height % 2 != 0
        || cmp1.f_width < 2
        || cmp1.f_height < 2
        || cmp1.f_width % 2 != 0
        || cmp1.f_height % 2 != 0
    {
        return Err(FastCr3Error::Fallback(
            "invalid CRX dimensions or median_bits".into(),
        ));
    }
    if cmp1.mdat_hdr_size > mdat.len() {
        return Err(FastCr3Error::Fallback(
            "CRX mdat shorter than mdat_hdr_size".into(),
        ));
    }

    let mdat_hdr = &mdat[..cmp1.mdat_hdr_size];
    let data = &mdat[cmp1.mdat_hdr_size..];
    let (tiles, tile_cols, tile_rows) = parse_crx_mdat_header(mdat_hdr, data.len(), cmp1)?;

    let median: i32 = 1i32 << (cmp1.median_bits as u32 - 1);
    let max_val: i32 = (1i32 << (cmp1.median_bits as u32)) - 1;

    // Stage 1: Decode all `4 * tiles.len()` independent planes in parallel via Rayon.
    let mut jobs = Vec::with_capacity(tiles.len() * 4);
    for tile in &tiles {
        for plane in &tile.planes {
            jobs.push(PlaneJob {
                plane_width: tile.plane_width,
                plane_height: tile.plane_height,
                support_partial: plane.support_partial,
                rounded_bits_mask: plane.rounded_bits_mask,
                band_data: &data
                    [plane.band_data_start..plane.band_data_start + plane.band_data_size],
            });
        }
    }

    let decoded_planes: Vec<Vec<u16>> = jobs
        .par_iter()
        .map(|job| decode_plane_lossless(job, median, max_val, cancel))
        .collect::<Result<Vec<_>, _>>()?;

    if cancel.is_some_and(DecodeCancel::is_cancelled) {
        return Err(FastCr3Error::Cancelled);
    }

    // Stage 2: Parallel row-pair Bayer interleave directly into final `cfa: Vec<u16>`.
    let image_width = cmp1.f_width;
    let image_height = cmp1.f_height;
    let total_pixels = image_width
        .checked_mul(image_height)
        .ok_or_else(|| FastCr3Error::Fallback("CRX image pixel count overflow".into()))?;
    let mut cfa = vec![0u16; total_pixels];

    let tile_plane_h = cmp1.tile_height / 2;

    cfa.par_chunks_exact_mut(image_width * 2)
        .enumerate()
        .try_for_each(|(y_pair, row_pair)| -> Result<(), FastCr3Error> {
            if (y_pair & 127) == 0 && cancel.is_some_and(DecodeCancel::is_cancelled) {
                return Err(FastCr3Error::Cancelled);
            }
            let tile_row_idx = (y_pair / tile_plane_h).min(tile_rows - 1);
            let plane_row = y_pair - tile_row_idx * tile_plane_h;
            let (even_row, odd_row) = row_pair.split_at_mut(image_width);

            for tile_col_idx in 0..tile_cols {
                let tile_id = tile_row_idx * tile_cols + tile_col_idx;
                let tile = &tiles[tile_id];
                let col_offset = tile_col_idx * cmp1.tile_width;
                let pw = tile.plane_width;
                let row_off = plane_row * pw;

                let p0 = &decoded_planes[tile_id * 4][row_off..row_off + pw];
                let p1 = &decoded_planes[tile_id * 4 + 1][row_off..row_off + pw];
                let p2 = &decoded_planes[tile_id * 4 + 2][row_off..row_off + pw];
                let p3 = &decoded_planes[tile_id * 4 + 3][row_off..row_off + pw];

                let even_dst = &mut even_row[col_offset..col_offset + tile.tile_width];
                for (pair, (&v0, &v1)) in even_dst
                    .chunks_exact_mut(2)
                    .zip(p0.iter().zip(p1.iter()))
                {
                    pair[0] = v0;
                    pair[1] = v1;
                }

                let odd_dst = &mut odd_row[col_offset..col_offset + tile.tile_width];
                for (pair, (&v2, &v3)) in odd_dst
                    .chunks_exact_mut(2)
                    .zip(p2.iter().zip(p3.iter()))
                {
                    pair[0] = v2;
                    pair[1] = v3;
                }
            }
            Ok(())
        })?;

    Ok(cfa)
}

/// Attempts to decode a Canon CR3 Lossless (`levels == 0, enc_type == 0`) file using
/// the pure-Rust fast parallel decoder with authoritative metadata from `rawler` (`dummy = true`).
///
/// Returns:
/// - `Ok(Some(FastCr3Output))` when decoded cleanly (100% bit-exact with `rawler`).
/// - `Ok(None)` when the file is not an eligible lossless CR3 (e.g. C-RAW `levels > 0`,
///   `enc_type == 3`, non-CR3, or `RAWLER_CRX_RAW_TRAK` override); caller falls back to `rawler`.
/// - `Err(FastCr3Error::Fallback(_))` on unexpected error; caller falls back to `rawler`.
/// - `Err(FastCr3Error::Cancelled)` if cancelled via `cancel`; caller must abort immediately.
pub fn try_decode_cr3_lossless(
    rawfile: &RawSource,
    decoder: &dyn Decoder,
    cancel: Option<DecodeCancel<'_>>,
) -> Result<Option<FastCr3Output>, FastCr3Error> {
    if cancel.is_some_and(DecodeCancel::is_cancelled) {
        return Err(FastCr3Error::Cancelled);
    }
    if decoder.format_hint() != FormatHint::CR3 {
        return Ok(None);
    }
    // Honor rawler's debug override environment variable if set.
    if std::env::var_os("RAWLER_CRX_RAW_TRAK").is_some() {
        return Ok(None);
    }

    let buf = rawfile.buf();
    let Some(info) = parse_cr3_bmff_info(buf) else {
        return Ok(None);
    };

    let mut raw_image = decoder
        .raw_image(rawfile, &RawDecodeParams::default(), true)
        .map_err(|e| FastCr3Error::Fallback(format!("rawler CR3 dummy metadata failed: {e}")))?;

    if raw_image.cpp != 1
        || raw_image.width != info.cmp1.f_width
        || raw_image.height != info.cmp1.f_height
    {
        return Ok(None);
    }
    if cancel.is_some_and(DecodeCancel::is_cancelled) {
        return Err(FastCr3Error::Cancelled);
    }

    let mdat_end = info
        .raw_offset
        .checked_add(info.raw_size)
        .ok_or_else(|| FastCr3Error::Fallback("CR3 mdat end overflow".into()))?;
    let mdat = buf
        .get(info.raw_offset..mdat_end)
        .ok_or_else(|| FastCr3Error::Fallback("CR3 mdat out of bounds".into()))?;

    let pixels = decode_crx_lossless(mdat, &info.cmp1, cancel)?;
    crate::decode::recompute_black_level_from_areas(&mut raw_image, &pixels);

    Ok(Some(FastCr3Output { raw_image, pixels }))
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::atomic::AtomicU64;
    use std::time::Instant;

    use rawler::decompressors::crx::decompress_crx_image;
    use rawler::formats::bmff::ext_cr3::cmp1::Cmp1Box;
    use rawler::formats::bmff::{BoxHeader, FourCC};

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

        fn write_bit(&mut self, bit: u32) {
            self.cur = (self.cur << 1) | ((bit & 1) as u8);
            self.used += 1;
            if self.used == 8 {
                self.bytes.push(self.cur);
                self.cur = 0;
                self.used = 0;
            }
        }

        fn write_bits(&mut self, val: u32, nbits: u32) {
            for i in (0..nbits).rev() {
                self.write_bit((val >> i) & 1);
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

    #[inline]
    fn signed_to_error_code(err: i32) -> u32 {
        if err >= 0 {
            (err as u32) << 1
        } else {
            (((!err) as u32) << 1) | 1
        }
    }

    fn write_rice(w: &mut MsbBitWriter, val: u32, k: u32) {
        let q = val >> k;
        if q >= PREDICT_K_ESCAPE {
            for _ in 0..PREDICT_K_ESCAPE {
                w.write_bit(0);
            }
            w.write_bit(1);
            w.write_bits(val, PREDICT_K_ESCBITS);
        } else {
            for _ in 0..q {
                w.write_bit(0);
            }
            w.write_bit(1);
            if k > 0 {
                w.write_bits(val & ((1u32 << k) - 1), k);
            }
        }
    }

    fn write_run_count(w: &mut MsbBitWriter, s_param: &mut u32, n_syms: u32, remaining: u32) {
        assert!(n_syms >= 1 && n_syms <= remaining && remaining > 1);
        let mut run_cnt: u32 = 1;
        while run_cnt != remaining {
            let step = RUN_JSHIFT[*s_param as usize];
            if run_cnt + step <= n_syms || (n_syms == remaining && run_cnt + step >= remaining) {
                w.write_bit(1);
                run_cnt += step;
                if run_cnt > remaining {
                    run_cnt = remaining;
                    break;
                }
                *s_param = (*s_param + 1).min(31);
            } else {
                w.write_bit(0);
                break;
            }
        }
        if run_cnt < remaining {
            let j = RUN_J[*s_param as usize];
            if j > 0 {
                let rem = n_syms - run_cnt;
                assert!(rem < (1u32 << j));
                w.write_bits(rem, j);
            }
            *s_param = s_param.saturating_sub(1);
        }
    }

    /// Reference CRX Lossless (`levels == 0, support_partial == true, rounded_bits_mask == 0`)
    /// plane encoder matching `rawler-0.8.0/src/decompressors/crx/decoder.rs`.
    fn encode_crx_plane(plane: &[i32], pw: usize, ph: usize) -> Vec<u8> {
        let mut w = MsbBitWriter::new();
        let mut k_param = 0u32;
        let mut s_param = 0u32;
        let mut prev = vec![0i32; pw + 2];
        let mut cur = vec![0i32; pw + 2];

        for row in 0..ph {
            let src_row = &plane[row * pw..(row + 1) * pw];
            if row == 0 {
                cur[0] = 0;
                let mut pos = 1usize;
                let mut remaining = pw as u32;
                while remaining > 1 {
                    let a = cur[pos - 1];
                    let pred = if a != 0 {
                        a
                    } else {
                        // Count zero run starting at `pos`.
                        let mut run = 0u32;
                        while run < remaining && src_row[pos - 1 + run as usize] == 0 {
                            run += 1;
                        }
                        if run > 0 {
                            w.write_bit(1);
                            write_run_count(&mut w, &mut s_param, run, remaining);
                            for _ in 0..run {
                                cur[pos] = 0;
                                pos += 1;
                            }
                            remaining -= run;
                            if remaining == 0 {
                                break;
                            }
                        } else {
                            w.write_bit(0);
                        }
                        0
                    };
                    let target = src_row[pos - 1];
                    let err = target - pred;
                    let code = signed_to_error_code(err);
                    write_rice(&mut w, code, k_param);
                    k_param = FastRiceDecoder::predict_k_param_max(k_param, code, PREDICT_K_MAX);
                    cur[pos] = target;
                    pos += 1;
                    remaining -= 1;
                }
                if remaining == 1 {
                    let pred = cur[pos - 1];
                    let target = src_row[pos - 1];
                    let code = signed_to_error_code(target - pred);
                    write_rice(&mut w, code, k_param);
                    k_param = FastRiceDecoder::predict_k_param_max(k_param, code, PREDICT_K_MAX);
                    cur[pos] = target;
                    pos += 1;
                }
                cur[pos] = cur[pos - 1] + 1;
            } else {
                std::mem::swap(&mut prev, &mut cur);
                cur[0] = prev[1];
                let mut pos = 1usize;
                let mut remaining = pw as u32;
                while remaining > 1 {
                    let a = cur[pos - 1];
                    let b = prev[pos];
                    let d = prev[pos + 1];
                    let pred;
                    if a == b && a == d {
                        let mut run = 0u32;
                        while run < remaining && src_row[pos - 1 + run as usize] == a {
                            run += 1;
                        }
                        if run > 0 {
                            w.write_bit(1);
                            write_run_count(&mut w, &mut s_param, run, remaining);
                            for _ in 0..run {
                                cur[pos] = a;
                                pos += 1;
                            }
                            remaining -= run;
                        } else {
                            w.write_bit(0);
                        }
                        if remaining == 0 {
                            break;
                        }
                        pred = prev[pos];
                    } else {
                        pred = med(a, b, prev[pos - 1]);
                    }

                    let target = src_row[pos - 1];
                    let mut code = signed_to_error_code(target - pred);
                    write_rice(&mut w, code, k_param);
                    cur[pos] = target;
                    if remaining > 1 {
                        let delta = (prev[pos + 1] - prev[pos]) << 1;
                        code = (code + delta.unsigned_abs()) >> 1;
                    }
                    k_param = FastRiceDecoder::predict_k_param_max(k_param, code, PREDICT_K_MAX);
                    pos += 1;
                    remaining -= 1;
                }
                if remaining == 1 {
                    let pred = med(cur[pos - 1], prev[pos], prev[pos - 1]);
                    let target = src_row[pos - 1];
                    let code = signed_to_error_code(target - pred);
                    write_rice(&mut w, code, k_param);
                    k_param = FastRiceDecoder::predict_k_param_max(k_param, code, PREDICT_K_MAX);
                    cur[pos] = target;
                    pos += 1;
                }
                cur[pos] = cur[pos - 1] + 1;
            }
        }
        w.finish()
    }

    /// Builds a valid CRX Lossless (`levels == 0, enc_type == 0, n_planes == 4`) `mdat` buffer
    /// along with matching `Cr3Cmp1Info` and `rawler::formats::bmff::ext_cr3::cmp1::Cmp1Box`.
    fn build_synthetic_crx_mdat(
        pixels: &[u16],
        f_width: usize,
        f_height: usize,
        tile_width: usize,
        tile_height: usize,
        n_bits: u8,
    ) -> (Vec<u8>, Cr3Cmp1Info, Cmp1Box) {
        let median: i32 = 1 << (n_bits as u32 - 1);
        let tile_cols = f_width.div_ceil(tile_width);
        let tile_rows = f_height.div_ceil(tile_height);

        let mut hdr = Vec::new();
        let mut data = Vec::new();

        for tr in 0..tile_rows {
            for tc in 0..tile_cols {
                let tw = if tc + 1 < tile_cols {
                    tile_width
                } else {
                    f_width - tile_width * (tile_cols - 1)
                };
                let th = if tr + 1 < tile_rows {
                    tile_height
                } else {
                    f_height - tile_height * (tile_rows - 1)
                };
                let pw = tw / 2;
                let ph = th / 2;
                let row_off = tr * tile_height;
                let col_off = tc * tile_width;

                let mut plane_streams = Vec::with_capacity(4);
                let mut plane_padded_sizes = Vec::with_capacity(4);
                let mut plane_unused = Vec::with_capacity(4);
                let mut tile_total_size = 0usize;

                for pid in 0..4usize {
                    let (rs, cs) = match pid {
                        0 => (0, 0),
                        1 => (0, 1),
                        2 => (1, 0),
                        _ => (1, 1),
                    };
                    let mut plane = Vec::with_capacity(pw * ph);
                    for py in 0..ph {
                        let y = row_off + py * 2 + rs;
                        for px in 0..pw {
                            let x = col_off + px * 2 + cs;
                            plane.push(pixels[y * f_width + x] as i32 - median);
                        }
                    }
                    let encoded = encode_crx_plane(&plane, pw, ph);
                    let padded = encoded.len().max(1).div_ceil(8) * 8;
                    let unused = padded - encoded.len();
                    plane_streams.push(encoded);
                    plane_padded_sizes.push(padded);
                    plane_unused.push(unused);
                    tile_total_size += padded;
                }

                // Tile header (`0xFF01`, size 8, tail_sign 0)
                let tile_id = tr * tile_cols + tc;
                hdr.extend_from_slice(&0xFF01u16.to_be_bytes());
                hdr.extend_from_slice(&8u16.to_be_bytes());
                hdr.extend_from_slice(&(tile_total_size as u32).to_be_bytes());
                let tile_flags = ((tile_id as u32 & 0xF) << 16) | 0;
                hdr.extend_from_slice(&tile_flags.to_be_bytes());

                for pid in 0..4usize {
                    let psize = plane_padded_sizes[pid];
                    let unused = plane_unused[pid];
                    // Plane header (`0xFF02`, support_partial = true, rounded_bits_mask = 0)
                    hdr.extend_from_slice(&0xFF02u16.to_be_bytes());
                    hdr.extend_from_slice(&8u16.to_be_bytes());
                    hdr.extend_from_slice(&(psize as u32).to_be_bytes());
                    let pflags = ((pid as u32) << 28) | 0x0800_0000;
                    hdr.extend_from_slice(&pflags.to_be_bytes());

                    // Subband header (`0xFF03`, size 8)
                    hdr.extend_from_slice(&0xFF03u16.to_be_bytes());
                    hdr.extend_from_slice(&8u16.to_be_bytes());
                    hdr.extend_from_slice(&(psize as u32).to_be_bytes());
                    let bflags = (unused as u32) & 0x7FFFF;
                    hdr.extend_from_slice(&bflags.to_be_bytes());

                    data.extend_from_slice(&plane_streams[pid]);
                    data.resize(data.len() + unused, 0);
                }
            }
        }
        // End marker
        hdr.extend_from_slice(&0x0000u16.to_be_bytes());

        let mdat_hdr_size = hdr.len();
        let mut mdat = hdr;
        mdat.extend_from_slice(&data);

        let cmp1_info = Cr3Cmp1Info {
            version: 0x100,
            f_width,
            f_height,
            tile_width,
            tile_height,
            n_bits,
            n_planes: 4,
            enc_type: 0,
            image_levels: 0,
            mdat_hdr_size,
            median_bits: n_bits,
        };

        let cmp1_box = Cmp1Box {
            header: BoxHeader {
                size: 44,
                typ: FourCC { value: *b"CMP1" },
                uuid: None,
                offset: 0,
                header_len: 8,
            },
            unknown1: 0,
            header_size: 44,
            version: 0x100,
            version_sub: 0,
            f_width: f_width as u32,
            f_height: f_height as u32,
            tile_width: tile_width as u32,
            tile_height: tile_height as u32,
            n_bits,
            n_planes: 4,
            cfa_layout: 0,
            enc_type: 0,
            image_levels: 0,
            has_tile_cols: u8::from(tile_cols > 1),
            has_tile_rows: u8::from(tile_rows > 1),
            mdat_hdr_size: mdat_hdr_size as u32,
            ext_header: 0,
            median_bits: n_bits,
        };

        (mdat, cmp1_info, cmp1_box)
    }

    fn make_bmff_box(typ: &[u8; 4], payload: &[u8]) -> Vec<u8> {
        let size = (8 + payload.len()) as u32;
        let mut out = Vec::with_capacity(size as usize);
        out.extend_from_slice(&size.to_be_bytes());
        out.extend_from_slice(typ);
        out.extend_from_slice(payload);
        out
    }

    fn make_uuid_box(uuid: &[u8; 16], payload: &[u8]) -> Vec<u8> {
        let size = (24 + payload.len()) as u32;
        let mut out = Vec::with_capacity(size as usize);
        out.extend_from_slice(&size.to_be_bytes());
        out.extend_from_slice(b"uuid");
        out.extend_from_slice(uuid);
        out.extend_from_slice(payload);
        out
    }

    fn build_synthetic_cr3_file(cmp1: &Cr3Cmp1Info, mdat_payload: &[u8]) -> Vec<u8> {
        let ftyp = make_bmff_box(b"ftyp", b"crx \x00\x00\x00\x01crx isom");

        // Build `CCTP` -> `CCDT` pointing `CrxBix (0)` to `trak_index = 2` (index 1, after a dummy preview track 0).
        let mut ccdt_payload = Vec::new();
        ccdt_payload.extend_from_slice(&CR3_IMAGE_TYPE_CRX_BIX.to_be_bytes());
        ccdt_payload.extend_from_slice(&0u32.to_be_bytes()); // dual_pixel
        ccdt_payload.extend_from_slice(&2u32.to_be_bytes()); // trak_index (1-based -> trak[1])
        let ccdt = make_bmff_box(b"CCDT", &ccdt_payload);

        let mut cctp_payload = vec![0u8; 12]; // version/flags + unknown1 + lines
        cctp_payload.extend_from_slice(&ccdt);
        let cctp = make_bmff_box(b"CCTP", &cctp_payload);
        let cr3desc = make_uuid_box(&CR3_DESC_UUID, &cctp);

        // Dummy trak[0] (preview track)
        let dummy_trak = make_bmff_box(b"trak", &[]);

        // Build `CMP1`
        let mut cmp1_payload = Vec::with_capacity(36);
        cmp1_payload.extend_from_slice(&0i16.to_be_bytes());
        cmp1_payload.extend_from_slice(&44u16.to_be_bytes());
        cmp1_payload.extend_from_slice(&cmp1.version.to_be_bytes());
        cmp1_payload.extend_from_slice(&0u16.to_be_bytes());
        cmp1_payload.extend_from_slice(&(cmp1.f_width as u32).to_be_bytes());
        cmp1_payload.extend_from_slice(&(cmp1.f_height as u32).to_be_bytes());
        cmp1_payload.extend_from_slice(&(cmp1.tile_width as u32).to_be_bytes());
        cmp1_payload.extend_from_slice(&(cmp1.tile_height as u32).to_be_bytes());
        cmp1_payload.push(cmp1.n_bits);
        cmp1_payload.push(cmp1.n_planes << 4);
        cmp1_payload.push((cmp1.enc_type << 4) | (cmp1.image_levels & 0x0F));
        cmp1_payload.push(0);
        cmp1_payload.extend_from_slice(&(cmp1.mdat_hdr_size as u32).to_be_bytes());
        cmp1_payload.extend_from_slice(&0u32.to_be_bytes()); // ext_header
        let cmp1_box = make_bmff_box(b"CMP1", &cmp1_payload);

        let mut craw_payload = vec![0u8; 82];
        craw_payload.extend_from_slice(&cmp1_box);
        let craw = make_bmff_box(b"CRAW", &craw_payload);

        let mut stsd_payload = vec![0u8; 4]; // version/flags
        stsd_payload.extend_from_slice(&1u32.to_be_bytes()); // entry_count
        stsd_payload.extend_from_slice(&craw);
        let stsd = make_bmff_box(b"stsd", &stsd_payload);

        let mut stsc_payload = vec![0u8; 4];
        stsc_payload.extend_from_slice(&1u32.to_be_bytes()); // entry_count
        stsc_payload.extend_from_slice(&1u32.to_be_bytes()); // first_chunk
        stsc_payload.extend_from_slice(&1u32.to_be_bytes()); // samples_per_chunk
        stsc_payload.extend_from_slice(&1u32.to_be_bytes()); // sample_desc_index
        let stsc = make_bmff_box(b"stsc", &stsc_payload);

        let mut stsz_payload = vec![0u8; 4];
        stsz_payload.extend_from_slice(&(mdat_payload.len() as u32).to_be_bytes()); // fixed sample_size
        stsz_payload.extend_from_slice(&1u32.to_be_bytes()); // sample_count
        let stsz = make_bmff_box(b"stsz", &stsz_payload);

        // Build once with placeholder co64 to know exact mdat offset, then patch co64.
        let build_with_offset = |raw_offset: u64| -> Vec<u8> {
            let mut co64_payload = vec![0u8; 4];
            co64_payload.extend_from_slice(&1u32.to_be_bytes());
            co64_payload.extend_from_slice(&raw_offset.to_be_bytes());
            let co64 = make_bmff_box(b"co64", &co64_payload);

            let mut stbl_payload = Vec::new();
            stbl_payload.extend_from_slice(&stsd);
            stbl_payload.extend_from_slice(&stsc);
            stbl_payload.extend_from_slice(&stsz);
            stbl_payload.extend_from_slice(&co64);
            let stbl = make_bmff_box(b"stbl", &stbl_payload);
            let minf = make_bmff_box(b"minf", &stbl);
            let mdia = make_bmff_box(b"mdia", &minf);
            let raw_trak = make_bmff_box(b"trak", &mdia);

            let mut moov_payload = Vec::new();
            moov_payload.extend_from_slice(&cr3desc);
            moov_payload.extend_from_slice(&dummy_trak);
            moov_payload.extend_from_slice(&raw_trak);
            let moov = make_bmff_box(b"moov", &moov_payload);

            let mdat_box = make_bmff_box(b"mdat", mdat_payload);

            let mut file = Vec::with_capacity(ftyp.len() + moov.len() + mdat_box.len());
            file.extend_from_slice(&ftyp);
            file.extend_from_slice(&moov);
            file.extend_from_slice(&mdat_box);
            file
        };

        let probe = build_with_offset(0);
        let mdat_data_offset = (probe.len() - mdat_payload.len()) as u64;
        build_with_offset(mdat_data_offset)
    }

    fn make_challenging_bayer_image(width: usize, height: usize, n_bits: u8) -> Vec<u16> {
        let max_val = ((1u32 << n_bits) - 1) as u16;
        let mut pixels = vec![0u16; width * height];
        let mut rng = 0xCAFE_BABEu32;

        for y in 0..height {
            for x in 0..width {
                rng = rng.wrapping_mul(1664525).wrapping_add(1013904223);
                let v: u16 = if y < 12 && x < 24 {
                    // Constant plateau (exercises ITU T.87 run-length coding heavily).
                    2048
                } else if (x / 16 + y / 16) % 5 == 0 {
                    // Extreme high-contrast checkerboard (exercises Rice escape `q >= 41`).
                    if ((x ^ y) & 2) == 0 {
                        0
                    } else {
                        max_val
                    }
                } else if y % 7 == 0 {
                    // Smooth horizontal ramp (exercises MED edge branches).
                    ((x * 137 + y * 53) as u16) & max_val
                } else {
                    // Textured noise around mid-tones.
                    (2048i32 + ((rng >> 20) as i32 - 2048) / 2).clamp(0, max_val as i32) as u16
                };
                pixels[y * width + x] = v;
            }
        }
        pixels
    }

    #[test]
    fn fast_cr3_single_and_multi_tile_bit_exact_vs_rawler() {
        // 1. Single-tile 14-bit (`64x64`, `tile=64x64`)
        // 2. Multi-tile 2x2 14-bit with partial edge tiles (`80x80`, `tile=48x48` -> 48+32)
        // 3. Single-tile 12-bit (`64x48`, `tile=64x48`)
        let configs = [
            (64usize, 64usize, 64usize, 64usize, 14u8),
            (80, 80, 48, 48, 14),
            (64, 48, 64, 48, 12),
        ];

        for (w, h, tw, th, n_bits) in configs {
            let pixels = make_challenging_bayer_image(w, h, n_bits);
            let (mdat, cmp1_info, cmp1_box) =
                build_synthetic_crx_mdat(&pixels, w, h, tw, th, n_bits);

            let rawler_out =
                decompress_crx_image(&mdat, &cmp1_box).expect("rawler decompress_crx_image");
            assert_eq!(
                rawler_out, pixels,
                "synthetic encoder mismatch vs rawler ({w}x{h}, tile {tw}x{th}, {n_bits}-bit)"
            );

            let fast_out = decode_crx_lossless(&mdat, &cmp1_info, None)
                .expect("fast_cr3 decode_crx_lossless");
            assert_eq!(
                fast_out, rawler_out,
                "fast_cr3 diverged from rawler ({w}x{h}, tile {tw}x{th}, {n_bits}-bit)"
            );
        }
    }

    #[test]
    fn fast_cr3_bmff_parser_and_craw_fallback_gate() {
        let pixels = make_challenging_bayer_image(64, 64, 14);
        let (mdat, cmp1_info, _) = build_synthetic_crx_mdat(&pixels, 64, 64, 64, 64, 14);
        let cr3_bytes = build_synthetic_cr3_file(&cmp1_info, &mdat);

        let parsed = parse_cr3_bmff_info(&cr3_bytes).expect("lossless CR3 must parse cleanly");
        assert_eq!(parsed.cmp1, cmp1_info);
        assert_eq!(parsed.raw_size, mdat.len());
        assert_eq!(
            &cr3_bytes[parsed.raw_offset..parsed.raw_offset + parsed.raw_size],
            mdat.as_slice()
        );

        let decoded = decode_crx_lossless(
            &cr3_bytes[parsed.raw_offset..parsed.raw_offset + parsed.raw_size],
            &parsed.cmp1,
            None,
        )
        .expect("decode parsed CR3 mdat");
        assert_eq!(decoded, pixels);

        // Lossy C-RAW (`image_levels == 3`) must return None to fall back to rawler.
        let mut craw_cmp1 = cmp1_info;
        craw_cmp1.image_levels = 3;
        let craw_bytes = build_synthetic_cr3_file(&craw_cmp1, &mdat);
        assert!(
            parse_cr3_bmff_info(&craw_bytes).is_none(),
            "C-RAW (levels=3) must fall back to rawler"
        );

        // `enc_type == 3` must return None.
        let mut enc3_cmp1 = cmp1_info;
        enc3_cmp1.enc_type = 3;
        let enc3_bytes = build_synthetic_cr3_file(&enc3_cmp1, &mdat);
        assert!(
            parse_cr3_bmff_info(&enc3_bytes).is_none(),
            "enc_type=3 must fall back to rawler"
        );

        // Garbage / non-BMFF returns None cleanly.
        assert!(parse_cr3_bmff_info(&[]).is_none());
        assert!(parse_cr3_bmff_info(b"not a cr3 file").is_none());
    }

    #[test]
    fn fast_cr3_cancellation_and_truncation() {
        let pixels = make_challenging_bayer_image(64, 256, 14);
        let (mdat, cmp1_info, _) = build_synthetic_crx_mdat(&pixels, 64, 256, 64, 256, 14);

        let gen_atom = AtomicU64::new(11);
        let stale = DecodeCancel {
            current_gen: &gen_atom,
            expected_gen: 10,
        };
        assert_eq!(
            decode_crx_lossless(&mdat, &cmp1_info, Some(stale)).unwrap_err(),
            FastCr3Error::Cancelled
        );

        // Truncated mdat returns clean Fallback (no panic).
        let err = decode_crx_lossless(&mdat[..cmp1_info.mdat_hdr_size + 4], &cmp1_info, None)
            .unwrap_err();
        assert!(matches!(err, FastCr3Error::Fallback(_)));
    }

    #[test]
    fn fast_cr3_synthetic_1mp_benchmark_bit_exact() {
        let w = 1024usize;
        let h = 1024usize;
        let pixels = make_challenging_bayer_image(w, h, 14);
        let (mdat, cmp1_info, cmp1_box) = build_synthetic_crx_mdat(&pixels, w, h, 512, 512, 14);

        let t_rawler = Instant::now();
        let rawler_out =
            decompress_crx_image(&mdat, &cmp1_box).expect("rawler 1MP decompress_crx_image");
        let rawler_ms = t_rawler.elapsed().as_secs_f64() * 1000.0;

        let t_fast = Instant::now();
        let fast_out =
            decode_crx_lossless(&mdat, &cmp1_info, None).expect("fast_cr3 1MP decode");
        let fast_ms = t_fast.elapsed().as_secs_f64() * 1000.0;

        assert_eq!(fast_out, rawler_out);
        eprintln!(
            "[fast_cr3 synthetic 1MP 2x2-tile benchmark]: rawler={rawler_ms:.1} ms, fast_cr3={fast_ms:.1} ms, speedup={:.2}x",
            rawler_ms / fast_ms.max(0.001),
        );
    }
}
