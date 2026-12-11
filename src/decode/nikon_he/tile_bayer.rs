//! Per-tile decode orchestration and 2-pass Bayer RGGB reconstruction for Nikon HE.
//!
//! Ported from LibRaw PR #826 (`nikon_he_tile.{h,cpp}`, `nikon_he_bayer.{h,cpp}`,
//! LGPL-2.1 / CDDL-1.0).

use super::entropy::{
    decode_precinct, PrecinctDecodeCtx, PrecinctPredecessorState, PrecinctScratch,
};
use super::header::{PictureHeader, LUT_SIZE};
use super::idwt::{idwt_horizontal_pass, ver_lift_lb_step, VerLiftPhase};
use super::tables::{SubbandLayout, PREDICTION_LUT_SIZE};

pub(crate) const PRECINCTS_PER_TILE: usize = 18;
pub(crate) const STRIPES_PER_TILE: usize = 32;
const MAX_TILE_STRIPES: usize = 40;

const LUT_SHIFT: u32 = 2;
const LUT_BIT_WIDTH: u32 = 14;
const CLIP_MAX: i32 = (1 << LUT_BIT_WIDTH) - 1; // 16383

fn run_one_ver_lift_loop(
    x0_per_lb: [Option<&[i32]>; 4],
    x1_base: &mut [i32],
    x2_carry: &mut [i32],
    x3_carry: &mut [i32],
    phases: &mut [VerLiftPhase; 4],
    lift_st: usize,
) {
    let lb_stride = [lift_st, lift_st, 0, lift_st];
    let mut x1_off = 0usize;
    for k in 0..4 {
        let n = lb_stride[k];
        let carry_off = k * lift_st;
        ver_lift_lb_step(
            x0_per_lb[k],
            &mut x1_base[x1_off..x1_off + n],
            &mut x2_carry[carry_off..carry_off + lift_st],
            &mut x3_carry[carry_off..carry_off + lift_st],
            n,
            &mut phases[k],
        );
        x1_off += n;
    }
}

/// Reusable per-tile working buffers to avoid re-allocating across tiles.
pub(crate) struct TileWorkspace {
    x2_carry: Vec<i32>,
    x3_carry: Vec<i32>,
    buf_a: Vec<i32>,
    buf_b: Vec<i32>,
    h_out: Vec<i32>,
    h_work: Vec<i32>,
    tile_buf: Vec<i32>,
    prec_scratch: PrecinctScratch,
}

impl TileWorkspace {
    pub(crate) fn new(layout: &SubbandLayout) -> Self {
        let li = &layout.info;
        let lift_st = li.lift_lb * 4;
        let stripe_ints = li.stripe_ints();
        Self {
            x2_carry: vec![0i32; 4 * lift_st],
            x3_carry: vec![0i32; 4 * lift_st],
            buf_a: vec![0i32; stripe_ints],
            buf_b: vec![0i32; stripe_ints],
            h_out: vec![0i32; 4 * lift_st],
            h_work: vec![0i32; 4 * lift_st + 16],
            tile_buf: vec![0i32; MAX_TILE_STRIPES * stripe_ints],
            prec_scratch: PrecinctScratch::new(layout),
        }
    }
}

/// Shared immutable context for tile decode and Bayer reconstruction.
pub(crate) struct ImageDecodeCtx<'a> {
    pub(crate) image_width: usize,
    pub(crate) half_w: usize,
    pub(crate) stripe_ints: usize,
    pub(crate) kband: usize,
    pub(crate) ph: &'a PictureHeader,
    pub(crate) layout: &'a SubbandLayout,
    pub(crate) predict_lut: &'a [u8; PREDICTION_LUT_SIZE],
}

/// Decodes one tile (up to 18 precincts × 2 passes) into `tile_out` (32 stripes) and updates
/// `overflow_carry` (2 stripes).
pub(crate) fn decode_tile(
    ctx: &ImageDecodeCtx<'_>,
    precinct_slices: &[&[u8]],
    ws: &mut TileWorkspace,
    tile_out: &mut [i32],
    overflow_carry: &mut [i32],
    is_first_tile: bool,
) -> bool {
    let image_width = ctx.image_width;
    let ph = ctx.ph;
    let layout = ctx.layout;
    let predict_lut = ctx.predict_lut;
    let li = &layout.info;
    let pass_a_stride = li.pass_a_stride();
    let stripe_ints = li.stripe_ints();
    let lift_st = li.lift_lb * 4;
    let memcpy_st = li.memcpy_lb * 4;
    let kband = lift_st;

    ws.x2_carry.fill(0);
    ws.x3_carry.fill(0);
    ws.tile_buf.fill(0);

    let init_phase = if is_first_tile {
        VerLiftPhase::Init2
    } else {
        VerLiftPhase::Init0
    };
    let mut phases = [init_phase; 4];

    if !is_first_tile {
        ws.tile_buf[..2 * stripe_ints].copy_from_slice(&overflow_carry[..2 * stripe_ints]);
    }

    let mut x1_write_offset = if is_first_tile { 0usize } else { 8usize };
    let mut memcpy_cursor = 0usize;
    let mut pred_state = PrecinctPredecessorState::new(layout);

    let prec_ctx = PrecinctDecodeCtx {
        image_width,
        ph,
        layout,
        predict_lut,
    };

    for (p, &prec_bytes) in precinct_slices.iter().enumerate() {
        ws.buf_a.fill(0);
        ws.buf_b.fill(0);
        if !decode_precinct(
            &prec_ctx,
            prec_bytes,
            &mut pred_state,
            &mut ws.prec_scratch,
            &mut ws.buf_a,
            &mut ws.buf_b,
        ) {
            return false;
        }

        // Pass A horizontal IDWT
        ws.h_out.fill(0);
        ws.h_work.fill(0);
        idwt_horizontal_pass(&ws.buf_a, layout, true, &mut ws.h_out, &mut ws.h_work);

        // LB 2 memcpy LL
        ws.tile_buf[memcpy_cursor + 3 * kband..memcpy_cursor + 3 * kband + memcpy_st]
            .copy_from_slice(&ws.h_out[2 * lift_st..2 * lift_st + memcpy_st]);
        memcpy_cursor += stripe_ints;

        // Pass A vertical lift (skip for path-B precinct 0)
        if is_first_tile || p != 0 {
            let pre_tick = phases[0].as_u8();
            let x1_off = x1_write_offset * pass_a_stride;
            let x0 = [
                Some(&ws.h_out[0..lift_st]),
                Some(&ws.h_out[lift_st..2 * lift_st]),
                None,
                Some(&ws.h_out[2 * lift_st + memcpy_st..3 * lift_st + memcpy_st]),
            ];
            run_one_ver_lift_loop(
                x0,
                &mut ws.tile_buf[x1_off..],
                &mut ws.x2_carry,
                &mut ws.x3_carry,
                &mut phases,
                lift_st,
            );
            if pre_tick > 5 {
                x1_write_offset += 4;
            }
        }

        // Pass B horizontal IDWT
        ws.h_out.fill(0);
        ws.h_work.fill(0);
        idwt_horizontal_pass(&ws.buf_b, layout, false, &mut ws.h_out, &mut ws.h_work);

        // LB 6 memcpy LL
        ws.tile_buf[memcpy_cursor + 3 * kband..memcpy_cursor + 3 * kband + memcpy_st]
            .copy_from_slice(&ws.h_out[2 * lift_st..2 * lift_st + memcpy_st]);
        memcpy_cursor += stripe_ints;

        // Pass B vertical lift
        let pre_tick = phases[0].as_u8();
        let x1_off = x1_write_offset * pass_a_stride;
        let x0 = [
            Some(&ws.h_out[0..lift_st]),
            Some(&ws.h_out[lift_st..2 * lift_st]),
            None,
            Some(&ws.h_out[2 * lift_st + memcpy_st..3 * lift_st + memcpy_st]),
        ];
        run_one_ver_lift_loop(
            x0,
            &mut ws.tile_buf[x1_off..],
            &mut ws.x2_carry,
            &mut ws.x3_carry,
            &mut phases,
            lift_st,
        );
        if pre_tick > 5 {
            x1_write_offset += 4;
        }
    }

    // 2 tail flushes with x0 = None
    for _ in 0..2 {
        let pre_tick = phases[0].as_u8();
        let x1_off = x1_write_offset * pass_a_stride;
        run_one_ver_lift_loop(
            [None, None, None, None],
            &mut ws.tile_buf[x1_off..],
            &mut ws.x2_carry,
            &mut ws.x3_carry,
            &mut phases,
            lift_st,
        );
        if pre_tick > 5 {
            x1_write_offset += 4;
        }
    }

    let tile_len = STRIPES_PER_TILE * stripe_ints;
    tile_out[..tile_len].copy_from_slice(&ws.tile_buf[..tile_len]);
    overflow_carry[..2 * stripe_ints]
        .copy_from_slice(&ws.tile_buf[tile_len..tile_len + 2 * stripe_ints]);

    true
}

/// Step 1: Merge 4 sub-band planes (`p1=LL`, `p2=LH`, `p3=HH`, `p4=HL`) into `out_l` & `out_h`
/// for tile `tile_idx` (reading `prev_r`/`next_r` across tile boundaries from `tile_coeff_buf`).
pub(crate) fn step1_tile_merge_4_to_2(
    ctx: &ImageDecodeCtx<'_>,
    tile_coeff_buf: &[i32],
    tile_idx: usize,
    w_rows: usize,
    step1_tile_out: &mut [i32],
    is_first_tile: bool,
    is_last_tile: bool,
) {
    let w_cols = ctx.half_w;
    let stripe_ints = ctx.stripe_ints;
    let kband = ctx.kband;
    if w_rows == 0 || w_cols == 0 {
        return;
    }
    let tile_base_stripe = tile_idx * STRIPES_PER_TILE;

    for r in 0..w_rows {
        let abs_r = tile_base_stripe + r;
        let prev_abs_r = if r == 0 && is_first_tile {
            abs_r
        } else {
            abs_r - 1
        };
        let next_abs_r = if r == w_rows - 1 && is_last_tile {
            abs_r
        } else {
            abs_r + 1
        };

        let s_cur = abs_r * stripe_ints;
        let s_prev = prev_abs_r * stripe_ints;
        let s_next = next_abs_r * stripe_ints;

        let p2_row = &tile_coeff_buf[s_cur..s_cur + w_cols];
        let p2_next = &tile_coeff_buf[s_next..s_next + w_cols];
        let p1_row = &tile_coeff_buf[s_cur + kband..s_cur + kband + w_cols];
        let p1_next = &tile_coeff_buf[s_next + kband..s_next + kband + w_cols];
        let p4_row = &tile_coeff_buf[s_cur + 2 * kband..s_cur + 2 * kband + w_cols];
        let p4_prev = &tile_coeff_buf[s_prev + 2 * kband..s_prev + 2 * kband + w_cols];
        let p3_row = &tile_coeff_buf[s_cur + 3 * kband..s_cur + 3 * kband + w_cols];
        let p3_prev = &tile_coeff_buf[s_prev + 3 * kband..s_prev + 3 * kband + w_cols];
        let p3_next = &tile_coeff_buf[s_next + 3 * kband..s_next + 3 * kband + w_cols];

        let out_base = r * stripe_ints;
        let (out_l_part, out_h_part) =
            step1_tile_out[out_base..out_base + 2 * kband].split_at_mut(kband);

        // Column c = 0
        let cp0 = usize::from(w_cols > 1);
        let hh_sum0 = p3_row[0].wrapping_add(p3_row[cp0]);
        let lh_pred0 = p2_row[0]
            .wrapping_sub(hh_sum0.wrapping_add(p3_prev[0]).wrapping_add(p3_prev[cp0]) >> 3);
        let lh_next_pred0 = if next_abs_r == abs_r {
            lh_pred0
        } else {
            p2_next[0]
                .wrapping_sub(hh_sum0.wrapping_add(p3_next[0]).wrapping_add(p3_next[cp0]) >> 3)
        };
        let ll_hl0 = p1_row[0].wrapping_add(p4_row[0]);
        out_l_part[0] =
            lh_pred0.wrapping_sub(ll_hl0.wrapping_add(p1_row[cp0]).wrapping_add(p4_prev[0]) >> 3);
        let pred_2x = lh_pred0.wrapping_add(lh_next_pred0).wrapping_mul(2);
        let hh_pred0 =
            p3_row[0].wrapping_sub(ll_hl0.wrapping_add(p4_row[0]).wrapping_add(p1_next[0]) >> 3);
        out_h_part[0] = hh_pred0.wrapping_add(pred_2x >> 2);

        let mut carry_pred = lh_pred0;
        let mut carry_next_pred = lh_next_pred0;

        for c in 1..w_cols {
            let cp = if c == w_cols - 1 { c } else { c + 1 };
            let hh_col = p3_row[c].wrapping_add(p3_row[cp]);
            let cur_pred = p2_row[c]
                .wrapping_sub(hh_col.wrapping_add(p3_prev[cp]).wrapping_add(p3_prev[c]) >> 3);
            let next_pred = if next_abs_r == abs_r {
                cur_pred
            } else {
                p2_next[c]
                    .wrapping_sub(hh_col.wrapping_add(p3_next[c]).wrapping_add(p3_next[cp]) >> 3)
            };
            let ll_hl = p1_row[c].wrapping_add(p4_row[c]);
            out_l_part[c] =
                cur_pred.wrapping_sub(ll_hl.wrapping_add(p1_row[cp]).wrapping_add(p4_prev[c]) >> 3);
            let pred_4way = carry_pred
                .wrapping_add(cur_pred)
                .wrapping_add(next_pred)
                .wrapping_add(carry_next_pred);
            let hh_col_pred = p3_row[c]
                .wrapping_sub(ll_hl.wrapping_add(p4_row[c - 1]).wrapping_add(p1_next[c]) >> 3);
            out_h_part[c] = hh_col_pred.wrapping_add(pred_4way >> 2);

            carry_pred = cur_pred;
            carry_next_pred = next_pred;
        }
    }
}

/// Tile-index and boundary flags for Bayer reconstruction passes.
#[derive(Clone, Copy)]
pub(crate) struct TileSpan {
    pub(crate) tile_idx: usize,
    pub(crate) w_rows: usize,
    pub(crate) is_first_tile: bool,
    pub(crate) is_last_tile: bool,
}

/// Step 2: Final Bayer RGGB reconstruction with tone-curve LUT for one tile.
pub(crate) fn step2_tile_bayer_rows(
    ctx: &ImageDecodeCtx<'_>,
    span: TileSpan,
    tile_coeff_buf: &[i32],
    step1_scratch: &[i32],
    lut: &[i32],
    out_tile_bayer: &mut [u16],
) {
    let TileSpan {
        tile_idx,
        w_rows,
        is_first_tile,
        is_last_tile,
    } = span;
    let w_cols = ctx.half_w;
    let stripe_ints = ctx.stripe_ints;
    let kband = ctx.kband;
    let image_w = ctx.image_width;
    let lut_rounding = 1i32 << (LUT_SHIFT - 1);
    let midpoint_bias = 1i32 << (LUT_SHIFT + LUT_BIT_WIDTH - 1);

    let lookup = |v: i32| -> u16 {
        let idx = v.clamp(0, (LUT_SIZE as i32) - 1) as usize;
        let val = (lut[idx] + lut_rounding) >> LUT_SHIFT;
        val.clamp(0, CLIP_MAX) as u16
    };

    let tile_base_stripe = tile_idx * STRIPES_PER_TILE;

    for r in 0..w_rows {
        let abs_r = tile_base_stripe + r;
        let prev_abs_r = if r == 0 && is_first_tile {
            abs_r
        } else {
            abs_r - 1
        };
        let next_abs_r = if r == w_rows - 1 && is_last_tile {
            abs_r
        } else {
            abs_r + 1
        };

        let s_cur = abs_r * stripe_ints;
        let s_prev = prev_abs_r * stripe_ints;
        let s_next = next_abs_r * stripe_ints;

        let p1_row = &tile_coeff_buf[s_cur + kband..s_cur + kband + w_cols];
        let p4_row = &tile_coeff_buf[s_cur + 2 * kband..s_cur + 2 * kband + w_cols];
        let p2_row = &step1_scratch[s_cur..s_cur + w_cols];
        let p2_next = &step1_scratch[s_next..s_next + w_cols];
        let p3_row = &step1_scratch[s_cur + kband..s_cur + kband + w_cols];
        let p3_prev = &step1_scratch[s_prev + kband..s_prev + kband + w_cols];

        let top_start = 2 * r * image_w;
        let bot_start = (2 * r + 1) * image_w;
        let (top_row, rest) = out_tile_bayer[top_start..bot_start + image_w].split_at_mut(image_w);
        let bot_row = &mut rest[..image_w];

        // Column c = 0
        let cp0 = usize::from(w_cols > 1);
        let hh_c0 = p3_row[0];
        let hh_cp0 = p3_row[cp0];
        let lh_c0 = p2_row[0];
        let lh_next_c0 = p2_next[0];
        let hl_c0 = p4_row[0];

        top_row[0] = lookup(
            (p3_prev[0]
                .wrapping_add(lh_c0)
                .wrapping_add(hh_c0)
                .wrapping_add(lh_c0)
                >> 2)
                .wrapping_add(midpoint_bias)
                .wrapping_add(p1_row[0]),
        );
        top_row[1] = lookup(lh_c0.wrapping_add(midpoint_bias));
        bot_row[0] = lookup(hh_c0.wrapping_add(midpoint_bias));
        bot_row[1] = lookup(
            hl_c0.wrapping_add(midpoint_bias).wrapping_add(
                hh_cp0
                    .wrapping_add(hh_c0)
                    .wrapping_add(lh_c0)
                    .wrapping_add(lh_next_c0)
                    >> 2,
            ),
        );

        for c in 1..w_cols {
            let cp = if c == w_cols - 1 { c } else { c + 1 };
            let hh_c = p3_row[c];
            let hh_cp = p3_row[cp];
            let hh_plus_lh = hh_c.wrapping_add(p2_row[c]);
            let lh_next = p2_next[c];
            let hl_c = p4_row[c];

            top_row[2 * c] = lookup(
                (p2_row[c - 1]
                    .wrapping_add(p3_prev[c])
                    .wrapping_add(hh_plus_lh)
                    >> 2)
                    .wrapping_add(midpoint_bias)
                    .wrapping_add(p1_row[c]),
            );
            top_row[2 * c + 1] = lookup(p2_row[c].wrapping_add(midpoint_bias));
            bot_row[2 * c] = lookup(hh_c.wrapping_add(midpoint_bias));
            bot_row[2 * c + 1] = lookup(
                hl_c.wrapping_add(midpoint_bias)
                    .wrapping_add(hh_cp.wrapping_add(hh_plus_lh).wrapping_add(lh_next) >> 2),
            );
        }
    }
}
