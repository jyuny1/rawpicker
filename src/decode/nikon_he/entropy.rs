//! Per-precinct entropy decoding (GCLI, magnitudes, signs, dequantize, predecessor state).
//!
//! Ported from LibRaw PR #826 (`nikon_he_gcli_decode`, `nikon_he_coefficient_decode`,
//! `nikon_he_dequantize`, `nikon_he_predecessor`, `nikon_he_precinct_decode`,
//! LGPL-2.1 / CDDL-1.0).

use super::bit_reader::BitReader;
use super::header::{parse_precinct_header, PictureHeader};
use super::tables::{
    compute_gtli_for_precinct, lookup_prediction, SubbandLayout, PREDICTION_LUT_SIZE,
    SUB_BANDS_PER_PRECINCT,
};

const MIDPOINT_SCALE_TABLE: [u64; 16] = [
    87_381, 74_898, 69_905, 67_650, 66_576, 66_052, 65_793, 65_664, 65_600, 65_568, 65_552, 65_544,
    65_540, 65_538, 65_537, 0,
];
const W4_SHIFT: u32 = 4;

/// Cross-precinct GCLI predecessor state for one tile.
pub(crate) struct PrecinctPredecessorState {
    /// Per-subband GCLI storage (sb 12 & 23 use `rot_b` & `rot_a` instead).
    gcli_store: [Vec<u8>; SUB_BANDS_PER_PRECINCT],
    /// `rot_a`: sb 23 from previous precinct -> sb 12's previous.
    rot_a: Vec<u8>,
    /// `rot_b`: sb 12 from current precinct -> sb 23's previous.
    rot_b: Vec<u8>,
    precinct_index: usize,
}

impl PrecinctPredecessorState {
    pub(crate) fn new(layout: &SubbandLayout) -> Self {
        let gcli_store = std::array::from_fn(|sb| {
            if sb == 12 || sb == 23 {
                Vec::new()
            } else {
                vec![0u8; layout.bands[sb].ng]
            }
        });
        let rot_len = layout.bands[12].ng.max(layout.bands[23].ng);
        Self {
            gcli_store,
            rot_a: vec![0u8; rot_len],
            rot_b: vec![0u8; rot_len],
            precinct_index: 0,
        }
    }

    #[inline]
    pub(crate) fn precinct_index(&self) -> usize {
        self.precinct_index
    }

    pub(crate) fn previous_gcli(&self, sb: usize) -> &[u8] {
        if sb == 12 {
            &self.rot_a
        } else if sb == 23 {
            &self.rot_b
        } else {
            &self.gcli_store[sb]
        }
    }

    pub(crate) fn save_gcli(&mut self, sb: usize, values: &[u8]) {
        let dst: &mut [u8] = if sb == 12 {
            &mut self.rot_b
        } else if sb == 23 {
            &mut self.rot_a
        } else {
            &mut self.gcli_store[sb]
        };
        let n = dst.len().min(values.len());
        dst[..n].copy_from_slice(&values[..n]);
    }

    pub(crate) fn advance_precinct(&mut self) {
        self.precinct_index += 1;
        self.rot_b.fill(0);
    }

    pub(crate) fn reset_gcli_state(&mut self) {
        for v in &mut self.gcli_store {
            v.fill(0);
        }
        self.rot_a.fill(0);
        self.rot_b.fill(0);
    }
}

/// Reusable scratch buffers for `decode_precinct` to avoid per-subband heap allocations.
pub(crate) struct PrecinctScratch {
    pub(crate) gcli: Vec<u8>,
    pub(crate) coeffs: Vec<i32>,
}

impl PrecinctScratch {
    pub(crate) fn new(layout: &SubbandLayout) -> Self {
        let max_ng = layout.bands.iter().map(|b| b.ng).max().unwrap_or(0);
        Self {
            gcli: vec![0u8; max_ng],
            coeffs: vec![0i32; max_ng * 4],
        }
    }
}

#[inline]
fn sb_to_dpb_index(sb: usize) -> usize {
    if sb < 23 {
        sb
    } else if sb == 23 {
        12
    } else if sb < 26 {
        sb - 1
    } else {
        0
    }
}

struct GcliDecodeParams<'a> {
    mode: u8,
    num_groups: usize,
    gtli: u8,
    predict_lut: &'a [u8; PREDICTION_LUT_SIZE],
    previous_gcli: &'a [u8],
}

#[inline]
fn decode_gcli_values(
    sig_reader: &mut BitReader<'_>,
    gcli_reader: &mut BitReader<'_>,
    params: &GcliDecodeParams<'_>,
    gcli_out: &mut [u8],
) {
    let mode = params.mode;
    let num_groups = params.num_groups;
    let gtli = params.gtli;
    let predict_lut = params.predict_lut;
    let previous_gcli = params.previous_gcli;
    let num_sig_blocks = num_groups.div_ceil(8);
    for block in 0..num_sig_blocks {
        let base = block * 8;
        let block_size = 8.min(num_groups - base);
        let sig_bit = sig_reader.read_bits(1);

        if sig_bit == 1 {
            if mode == 0x71 {
                gcli_out[base..base + block_size].fill(gtli);
            } else {
                for i in 0..block_size {
                    let prev = previous_gcli.get(base + i).copied().unwrap_or(0);
                    gcli_out[base + i] = prev.max(gtli);
                }
            }
        } else if mode == 0x71 {
            for i in 0..block_size {
                let u = gcli_reader.read_unary();
                gcli_out[base + i] = (u32::from(gtli) + u).min(255) as u8;
            }
        } else {
            for i in 0..block_size {
                let u = gcli_reader.read_unary();
                let prev = previous_gcli.get(base + i).copied().unwrap_or(0);
                gcli_out[base + i] = lookup_prediction(predict_lut, gtli, prev, u);
            }
        }
    }
}

#[inline]
fn unpack_coefficient_magnitudes(
    data_reader: &mut BitReader<'_>,
    gcli_values: &[u8],
    gtli: u8,
    num_groups: usize,
    coeffs_out: &mut [i32],
) {
    let total = num_groups * 4;
    coeffs_out[..total].fill(0);
    let gtli_u32 = u32::from(gtli);

    for (g, &gcli) in gcli_values.iter().take(num_groups).enumerate() {
        let num_bitplanes = i32::from(gcli) - i32::from(gtli);
        if num_bitplanes <= 0 {
            continue;
        }
        let mut m = [0u32; 4];
        for _ in 0..num_bitplanes {
            let nibble = data_reader.read_bits(4);
            m[0] = (m[0] << 1) | ((nibble >> 3) & 1);
            m[1] = (m[1] << 1) | ((nibble >> 2) & 1);
            m[2] = (m[2] << 1) | ((nibble >> 1) & 1);
            m[3] = (m[3] << 1) | (nibble & 1);
        }
        let dst = &mut coeffs_out[g * 4..g * 4 + 4];
        dst[0] = (m[0] << gtli_u32) as i32;
        dst[1] = (m[1] << gtli_u32) as i32;
        dst[2] = (m[2] << gtli_u32) as i32;
        dst[3] = (m[3] << gtli_u32) as i32;
    }
}

#[inline]
fn apply_sign_bits(sign_reader: &mut BitReader<'_>, coeffs: &mut [i32]) {
    for c in coeffs.iter_mut() {
        if *c != 0 && sign_reader.read_bits(1) == 1 {
            *c = -*c;
        }
    }
}

#[inline]
fn dequantize_coefficient(coefficient: i32, gcli: u8, gtli: u8) -> i32 {
    if coefficient == 0 || gcli <= gtli {
        return 0;
    }
    let bp = usize::from(gcli - gtli);
    if !(1..=15).contains(&bp) {
        return 0;
    }
    let magnitude = u64::from(coefficient.unsigned_abs() >> u32::from(gtli));
    let product = magnitude * MIDPOINT_SCALE_TABLE[bp - 1];
    let shifted = (product >> (16 - u32::from(gtli))) as i32;
    let result = shifted << W4_SHIFT;
    if coefficient < 0 {
        -result
    } else {
        result
    }
}

#[inline]
fn dequantize_array(coeffs: &mut [i32], gcli_values: &[u8], num_groups: usize, gtli: u8) {
    for (g, &gcli) in gcli_values.iter().take(num_groups).enumerate() {
        let base = g * 4;
        for c in 0..4 {
            let idx = base + c;
            if idx >= coeffs.len() {
                break;
            }
            coeffs[idx] = dequantize_coefficient(coeffs[idx], gcli, gtli);
        }
    }
}

const LB_SB_RANGES: [(usize, usize); 8] = [
    (0, 6),
    (6, 12),
    (12, 13),
    (13, 19),
    (19, 21),
    (21, 23),
    (23, 24),
    (24, 26),
];

/// Context for decoding one precinct.
pub(crate) struct PrecinctDecodeCtx<'a> {
    pub(crate) image_width: usize,
    pub(crate) ph: &'a PictureHeader,
    pub(crate) layout: &'a SubbandLayout,
    pub(crate) predict_lut: &'a [u8; PREDICTION_LUT_SIZE],
}

/// Decodes one precinct (26 sub-bands across 8 line-blocks) into `buf_a` and `buf_b`.
pub(crate) fn decode_precinct(
    ctx: &PrecinctDecodeCtx<'_>,
    precinct_data: &[u8],
    pred_state: &mut PrecinctPredecessorState,
    scratch: &mut PrecinctScratch,
    buf_a: &mut [i32],
    buf_b: &mut [i32],
) -> bool {
    let image_width = ctx.image_width;
    let ph = ctx.ph;
    let layout = ctx.layout;
    let predict_lut = ctx.predict_lut;
    let Some(sizes) = parse_precinct_header(precinct_data, image_width) else {
        return false;
    };

    if pred_state.precinct_index() == 16 {
        pred_state.reset_gcli_state();
    }

    let gtli_table = compute_gtli_for_precinct(ph, sizes.bp, sizes.br);
    let mut decoded_sbs = 0usize;

    for (lb, &(sb_start, sb_end)) in LB_SB_RANGES.iter().enumerate() {
        let sig_start = sizes.lb_sig_offset[lb];
        let gcli_start = sig_start + sizes.lb_sig_bytes[lb];
        let data_start = gcli_start + sizes.lb_gcli_bytes[lb];
        let sign_start = data_start + sizes.lb_data_bytes[lb];
        let sign_end = sign_start + sizes.lb_sign_bytes[lb];

        let (Some(sig_buf), Some(gcli_buf), Some(data_buf), Some(sign_buf)) = (
            precinct_data.get(sig_start..gcli_start),
            precinct_data.get(gcli_start..data_start),
            precinct_data.get(data_start..sign_start),
            precinct_data.get(sign_start..sign_end),
        ) else {
            return false;
        };

        let mut sig_reader = BitReader::new(sig_buf);
        let mut gcli_reader = BitReader::new(gcli_buf);
        let mut data_reader = BitReader::new(data_buf);
        let mut sign_reader = BitReader::new(sign_buf);

        for sb in sb_start..sb_end {
            let cfg = layout.bands[sb];
            let ng = cfg.ng;
            let dpb_idx = sb_to_dpb_index(sb);
            let dpb_mode = sizes.dpb[dpb_idx] | 0x70;
            let gtli = gtli_table[sb];

            let gcli_slice = &mut scratch.gcli[..ng];
            let gcli_params = GcliDecodeParams {
                mode: dpb_mode,
                num_groups: ng,
                gtli,
                predict_lut,
                previous_gcli: pred_state.previous_gcli(sb),
            };
            decode_gcli_values(&mut sig_reader, &mut gcli_reader, &gcli_params, gcli_slice);

            if gcli_reader.underflow()
                || sig_reader.underflow()
                || gcli_slice.iter().any(|&v| v > 15)
            {
                return false;
            }

            let coeff_count = ng * 4;
            let coeffs_slice = &mut scratch.coeffs[..coeff_count];
            unpack_coefficient_magnitudes(&mut data_reader, gcli_slice, gtli, ng, coeffs_slice);
            apply_sign_bits(&mut sign_reader, coeffs_slice);
            dequantize_array(coeffs_slice, gcli_slice, ng, gtli);

            pred_state.save_gcli(sb, gcli_slice);

            let dst_off = cfg.x24 * 4;
            let target_buf = if cfg.buffer_idx == 0 {
                &mut *buf_a
            } else {
                &mut *buf_b
            };
            let Some(dst) = target_buf.get_mut(dst_off..dst_off + coeff_count) else {
                return false;
            };
            dst.copy_from_slice(coeffs_slice);

            if data_reader.underflow() || sign_reader.underflow() {
                return false;
            }
            decoded_sbs += 1;
        }
    }

    pred_state.advance_precinct();
    decoded_sbs == SUB_BANDS_PER_PRECINCT
}
