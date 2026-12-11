//! Pure-Rust Nikon High Efficiency (`NEFCompression = 13`) and High Efficiency* (`14`)
//! 14-bit Bayer RAW decoder (JPEG XS / TicoRAW).
//!
//! Ported from LibRaw PR #826 (`yogthos/LibRaw`, LGPL-2.1 / CDDL-1.0) and
//! `z8-qemu/qemu/nikon-he-runtime.cpp` (GPL-2.0-or-later), with zero `unsafe`,
//! zero global mutable state, and Rayon parallelization for the 2-pass Bayer reconstruction.

mod bit_reader;
mod entropy;
mod header;
mod idwt;
mod tables;
mod tile_bayer;

use rayon::prelude::*;

use crate::decode::fast_nef::DecodeCancel;
use header::{parse_picture_header, parse_precinct_header, read_be16, read_be24};
use tables::{compute_subband_layout, prediction_lut};
use tile_bayer::{
    decode_tile, step1_tile_merge_4_to_2, step2_tile_bayer_rows, ImageDecodeCtx, TileSpan,
    TileWorkspace, PRECINCTS_PER_TILE, STRIPES_PER_TILE,
};

/// Error returned by [`decode_nikon_he_strip`].
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum NikonHeError {
    /// Caller's generation changed mid-decode; abort cleanly.
    Cancelled,
    /// Invalid, truncated, or unsupported Nikon HE bitstream.
    Invalid(String),
}

/// Decodes a Nikon HE (`13`) or HE* (`14`) RAW strip into row-major 14-bit RGGB `Vec<u16>`.
pub fn decode_nikon_he_strip(
    strip: &[u8],
    expected_width: usize,
    expected_height: usize,
    cancel: Option<DecodeCancel<'_>>,
) -> Result<Vec<u16>, NikonHeError> {
    if cancel.is_some_and(DecodeCancel::is_cancelled) {
        return Err(NikonHeError::Cancelled);
    }

    if expected_width < 64
        || expected_height < 8
        || ((expected_width | expected_height) & 1) != 0
        || expected_width > 16_384
        || expected_height > 8_192
        || expected_width.saturating_mul(expected_height) > 50_000_000
    {
        return Err(NikonHeError::Invalid(format!(
            "unsupported Nikon HE dimensions {expected_width}x{expected_height}"
        )));
    }

    let ph = parse_picture_header(strip)
        .ok_or_else(|| NikonHeError::Invalid("failed to parse Nikon HE picture header".into()))?;
    if !ph.is_supported(strip.len())
        || usize::from(ph.hdr_width) != expected_width
        || usize::from(ph.hdr_height) != expected_height
    {
        return Err(NikonHeError::Invalid(format!(
            "unsupported Nikon HE profile ({}x{}, bands={}, comps={})",
            ph.hdr_width, ph.hdr_height, ph.nbands, ph.comps_num
        )));
    }

    let lut = ph
        .build_pih_lut()
        .ok_or_else(|| NikonHeError::Invalid("missing 39-byte Nikon PIH tone-curve tail".into()))?;

    // Walk and validate all file precincts, slice headers (0xFF20), and EOC (0xFF11).
    let expected_precincts = expected_height.div_ceil(4);
    let mut precinct_slices: Vec<&[u8]> = Vec::with_capacity(expected_precincts);
    let mut at = ph.precinct_offset;

    for row in 0..expected_precincts {
        let Some(sz_minus_12) = read_be24(strip, at) else {
            return Err(NikonHeError::Invalid(format!(
                "truncated precinct header at row {row}"
            )));
        };
        let prec_size = (sz_minus_12 as usize).saturating_add(12);
        let Some(prec_bytes) = strip.get(at..at.saturating_add(prec_size)) else {
            return Err(NikonHeError::Invalid(format!(
                "precinct {row} exceeds strip bounds"
            )));
        };
        if prec_bytes.len() < 12 || prec_bytes[3] > 15 || prec_bytes[4] > 25 {
            return Err(NikonHeError::Invalid(format!(
                "invalid precinct {row} Bp/Br"
            )));
        }
        let Some(psizes) = parse_precinct_header(prec_bytes, expected_width) else {
            return Err(NikonHeError::Invalid(format!(
                "malformed precinct {row} mini-headers"
            )));
        };
        if psizes.dpb[..25].iter().any(|&d| d != 3) || (prec_bytes[11] & 63) != 0 {
            return Err(NikonHeError::Invalid(format!(
                "unsupported precinct {row} Dpb mode"
            )));
        }
        precinct_slices.push(prec_bytes);
        at += prec_size;

        if (row & 15) == 15 && row + 1 < expected_precincts {
            let expected_slice_idx = ((row + 1) / 16) as u16;
            if read_be16(strip, at) != Some(0xFF20)
                || read_be16(strip, at + 2) != Some(4)
                || read_be16(strip, at + 4) != Some(expected_slice_idx)
            {
                return Err(NikonHeError::Invalid(format!(
                    "missing or invalid SLH marker after precinct {row}"
                )));
            }
            at += 6;
        }
    }

    if at + 2 != strip.len() || read_be16(strip, at) != Some(0xFF11) {
        return Err(NikonHeError::Invalid(
            "missing or misplaced Nikon HE EOC marker".into(),
        ));
    }

    let half_w = expected_width / 2;
    let layout = compute_subband_layout(half_w);
    let stripe_ints = layout.info.stripe_ints();
    let kband = layout.info.kband();
    let n_tiles = expected_height.div_ceil(64);
    let tile_ints = STRIPES_PER_TILE * stripe_ints;

    let mut tile_coeff_buf = vec![0i32; n_tiles * tile_ints];
    let mut overflow = vec![0i32; 2 * stripe_ints];
    let mut ws = TileWorkspace::new(&layout);
    let pred_lut = prediction_lut();
    let ctx = ImageDecodeCtx {
        image_width: expected_width,
        half_w,
        stripe_ints,
        kband,
        ph: &ph,
        layout: &layout,
        predict_lut: pred_lut,
    };

    // Pass 1: Sequential tile decode (carries 2-stripe overflow from tile t to t+1).
    for (t, tile_out) in tile_coeff_buf.chunks_exact_mut(tile_ints).enumerate() {
        if (t & 7) == 0 && cancel.is_some_and(DecodeCancel::is_cancelled) {
            return Err(NikonHeError::Cancelled);
        }
        let base = t * 16;
        let end = (base + PRECINCTS_PER_TILE).min(precinct_slices.len());
        if !decode_tile(
            &ctx,
            &precinct_slices[base..end],
            &mut ws,
            tile_out,
            &mut overflow,
            t == 0,
        ) {
            return Err(NikonHeError::Invalid(format!(
                "Nikon HE entropy/IDWT decode failed at tile {t}"
            )));
        }
    }

    if cancel.is_some_and(DecodeCancel::is_cancelled) {
        return Err(NikonHeError::Cancelled);
    }

    // Pass 2: Parallel step1 (4 planes -> 2 planes) across tiles.
    let mut step1_scratch = vec![0i32; n_tiles * tile_ints];
    step1_scratch
        .par_chunks_exact_mut(tile_ints)
        .enumerate()
        .for_each(|(t, step1_tile)| {
            let is_first = t == 0;
            let is_last = t + 1 == n_tiles;
            let w_rows = if is_last && !expected_height.is_multiple_of(64) {
                (expected_height % 64) / 2
            } else {
                STRIPES_PER_TILE
            };
            step1_tile_merge_4_to_2(
                &ctx,
                &tile_coeff_buf,
                t,
                w_rows,
                step1_tile,
                is_first,
                is_last,
            );
        });

    if cancel.is_some_and(DecodeCancel::is_cancelled) {
        return Err(NikonHeError::Cancelled);
    }

    // Pass 3: Parallel step2 (tone-curve LUT + RGGB Bayer output) across tiles.
    let mut out_bayer = vec![0u16; expected_width * expected_height];
    let tile_bayer_elems = 64 * expected_width;
    out_bayer
        .par_chunks_mut(tile_bayer_elems)
        .enumerate()
        .for_each(|(t, out_tile)| {
            let is_first = t == 0;
            let is_last = t + 1 == n_tiles;
            let w_rows = if is_last && !expected_height.is_multiple_of(64) {
                (expected_height % 64) / 2
            } else {
                STRIPES_PER_TILE
            };
            let span = TileSpan {
                tile_idx: t,
                w_rows,
                is_first_tile: is_first,
                is_last_tile: is_last,
            };
            step2_tile_bayer_rows(&ctx, span, &tile_coeff_buf, &step1_scratch, &lut, out_tile);
        });

    Ok(out_bayer)
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::atomic::AtomicU64;

    #[test]
    fn rejects_bad_dimensions_and_honors_cancel() {
        assert!(matches!(
            decode_nikon_he_strip(&[], 10, 10, None),
            Err(NikonHeError::Invalid(_))
        ));
        let gen = AtomicU64::new(2);
        let cancel = DecodeCancel {
            current_gen: &gen,
            expected_gen: 1,
        };
        assert_eq!(
            decode_nikon_he_strip(&[], 8280, 5520, Some(cancel)),
            Err(NikonHeError::Cancelled)
        );
    }

    #[test]
    #[ignore = "requires local Z8 HE / HE* NEF samples in E:\\rawpicker\\sample_raw"]
    fn verify_z8_he_and_he_star_bit_exact_against_cpp_golden() {
        use sha2::{Digest, Sha256};
        let cases = [
            (
                "/mnt/e/rawpicker/sample_raw/_DBJ2173.NEF",
                "6ab0a8a984f177846f31e592f7c38a90c0dcaf817bf26ef56f08013594a891e6",
            ),
            (
                "/mnt/e/rawpicker/sample_raw/_DBJ2174.NEF",
                "a6030c021a6127e9f8c4c4c4b83d6ba7983b3204bd11912799fbe88c2cb3eedc",
            ),
        ];
        for (path_str, expected_sha) in cases {
            let p = std::path::Path::new(path_str);
            let rawfile = crate::decode::open_raw_source(p).expect("open raw source");
            let dec = crate::decode::decode_raw_pixels_from_source(&rawfile, true, None)
                .expect("decode HE NEF");
            assert_eq!(dec.width, 8280);
            assert_eq!(dec.height, 5520);
            assert_eq!(dec.crop_area, Some((12, 8, 8256, 5504)));
            assert_eq!(dec.black_level, 1008);
            assert!(dec.dev_params.wb_coeffs[0].is_finite() && dec.dev_params.wb_coeffs[0] > 1.0);
            let mut hasher = Sha256::new();
            for &px in &dec.pixels {
                hasher.update(px.to_le_bytes());
            }
            let got = format!("{:x}", hasher.finalize());
            assert_eq!(got, expected_sha, "pixel mismatch on {path_str}");
        }
    }
}
