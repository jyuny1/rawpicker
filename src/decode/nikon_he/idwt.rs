//! Horizontal and vertical 5/3 inverse discrete wavelet transforms for Nikon HE.
//!
//! Ported from LibRaw PR #826 (`nikon_he_idwt_horizontal.{h,cpp}`,
//! `nikon_he_idwt_vertical.{h,cpp}`, LGPL-2.1 / CDDL-1.0).

use super::tables::{round_up, SubbandLayout};

/// One level of inverse 5/3 lifting with whole-sample-symmetric boundary extension.
#[inline]
pub(crate) fn idwt53_inverse_one_level(
    l: &[i32],
    n_l: usize,
    h: &[i32],
    n_h: usize,
    out: &mut [i32],
) {
    let n = n_l + n_h;
    if n == 0 {
        return;
    }

    for (i, &val) in l.iter().take(n_l).enumerate() {
        let pos = 2 * i;
        if pos < n {
            out[pos] = val;
        }
    }
    for (i, &val) in h.iter().take(n_h).enumerate() {
        let pos = 2 * i + 1;
        if pos < n {
            out[pos] = val;
        }
    }

    // Inverse UPDATE on even positions
    let mut i = 0usize;
    while i < n {
        let left = if i > 0 {
            out[i - 1]
        } else if n > 1 {
            out[1]
        } else {
            0
        };
        let right = if i + 1 < n {
            out[i + 1]
        } else if i > 0 {
            out[i - 1]
        } else {
            0
        };
        out[i] -= (left + right + 2) >> 2;
        i += 2;
    }

    // Inverse PREDICT on odd positions
    let mut i = 1usize;
    while i < n {
        let left = out[i - 1];
        let right = if i + 1 < n { out[i + 1] } else { out[i - 1] };
        out[i] += (left + right) >> 1;
        i += 2;
    }
}

/// Inverse N-level horizontal 5/3 wavelet for one line-block (`levels` = 5 or 1).
fn idwt53_horizontal_lift_all(
    in_buf: &[i32],
    n: usize,
    levels: usize,
    hl_offsets: &[usize],
    out: &mut [i32],
    work: &mut [i32],
) {
    if levels == 0 || n == 0 {
        return;
    }

    let mut sizes = [0usize; 7];
    sizes[0] = n;
    for k in 1..=levels {
        sizes[k] = sizes[k - 1].div_ceil(2);
    }

    let ll_size = sizes[levels];
    let mut cur_in_work = (levels & 1) != 0;
    if cur_in_work {
        work[..ll_size].copy_from_slice(&in_buf[..ll_size]);
    } else {
        out[..ll_size].copy_from_slice(&in_buf[..ll_size]);
    }

    for k in (1..=levels).rev() {
        let n_l = sizes[k];
        let n_h = sizes[k - 1] - sizes[k];
        let h_slice = &in_buf[hl_offsets[k]..];
        if cur_in_work {
            idwt53_inverse_one_level(work, n_l, h_slice, n_h, out);
        } else {
            idwt53_inverse_one_level(out, n_l, h_slice, n_h, work);
        }
        cur_in_work = !cur_in_work;
    }
}

fn build_hl_offsets(levels: usize, ng_lift: &[usize]) -> [usize; 7] {
    let mut cum = [0usize; 7];
    for i in 0..=levels {
        cum[i] = (if i == 0 { 0 } else { cum[i - 1] }) + round_up(ng_lift[i], 8);
    }
    let mut out = [0usize; 7];
    for k in 0..=levels {
        out[k] = 4 * cum[levels - k];
    }
    out
}

/// Runs horizontal IDWT for Pass A (5-level lift + sb 12 memcpy) or Pass B (1-level lift + sb 23 memcpy).
pub(crate) fn idwt_horizontal_pass(
    buf: &[i32],
    layout: &SubbandLayout,
    is_pass_a: bool,
    out_stripe: &mut [i32],
    work: &mut [i32],
) {
    let li = &layout.info;
    let lift_st = li.lift_lb * 4;
    let memcpy_st = li.memcpy_lb * 4;
    let n = li.sample_width;

    let lb0_off = 0;
    let lb1_off = lift_st;
    let lb2_off = 2 * lift_st;
    let lb3_off = 2 * lift_st + memcpy_st;

    let (levels, hl_offsets, ll_sb) = if is_pass_a {
        (5usize, build_hl_offsets(5, &li.ng_lift), 12usize)
    } else {
        let ng_pass_b = [li.ng_max, li.ng_max];
        (1usize, build_hl_offsets(1, &ng_pass_b), 23usize)
    };

    idwt53_horizontal_lift_all(
        &buf[lb0_off..],
        n,
        levels,
        &hl_offsets,
        &mut out_stripe[lb0_off..],
        work,
    );
    idwt53_horizontal_lift_all(
        &buf[lb1_off..],
        n,
        levels,
        &hl_offsets,
        &mut out_stripe[lb1_off..],
        work,
    );

    let ll_cfg = layout.bands[ll_sb];
    let ll_len = ll_cfg.ng * 4;
    let ll_src = ll_cfg.x24 * 4;
    out_stripe[lb2_off..lb2_off + ll_len].copy_from_slice(&buf[ll_src..ll_src + ll_len]);

    idwt53_horizontal_lift_all(
        &buf[lb3_off..],
        n,
        levels,
        &hl_offsets,
        &mut out_stripe[lb3_off..],
        work,
    );
}

/// Vertical 5/3 IDWT state machine per line-block.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
#[repr(u8)]
pub(crate) enum VerLiftPhase {
    Init0 = 0,
    Init1 = 1,
    Init2 = 2,
    Init4 = 4,
    State5 = 5,
    State7 = 7,
    State8 = 8,
    State9 = 9,
    State11 = 11,
}

impl VerLiftPhase {
    #[inline]
    pub(crate) fn as_u8(self) -> u8 {
        self as u8
    }
}

/// Advances one line-block vertical lifting step (exact signed arithmetic matching C++).
pub(crate) fn ver_lift_lb_step(
    x0: Option<&[i32]>,
    x1_out: &mut [i32],
    x2: &mut [i32],
    x3: &mut [i32],
    n: usize,
    phase: &mut VerLiftPhase,
) {
    match *phase {
        VerLiftPhase::Init0 => {
            if let Some(src) = x0 {
                x2[..n].copy_from_slice(&src[..n]);
            }
            *phase = VerLiftPhase::Init1;
        }
        VerLiftPhase::Init1 => {
            if let Some(src) = x0 {
                for i in 0..n {
                    x2[i] = src[i].wrapping_mul(4).wrapping_sub(x2[i]);
                }
            }
            *phase = VerLiftPhase::Init4;
        }
        VerLiftPhase::Init4 => {
            if let Some(src) = x0 {
                for i in 0..n {
                    let w = x2[i].wrapping_sub(src[i]);
                    x3[i] = w.wrapping_add(1) >> 2;
                    x2[i] = src[i];
                }
            }
            *phase = VerLiftPhase::State7;
        }
        VerLiftPhase::Init2 => {
            if let Some(src) = x0 {
                for i in 0..n {
                    x2[i] = src[i].wrapping_mul(4);
                }
            }
            *phase = VerLiftPhase::State5;
        }
        VerLiftPhase::State5 => {
            if let Some(src) = x0 {
                for i in 0..n {
                    let w = x2[i].wrapping_sub(src[i].wrapping_mul(2));
                    x3[i] = w.wrapping_add(1) >> 2;
                    x2[i] = src[i];
                }
            }
            *phase = VerLiftPhase::State7;
        }
        VerLiftPhase::State7 => match x0 {
            None => {
                x1_out[..n].copy_from_slice(&x3[..n]);
                *phase = VerLiftPhase::State9;
            }
            Some(src) => {
                for i in 0..n {
                    let tmp = x3[i];
                    x1_out[i] = tmp;
                    x3[i] = tmp.wrapping_add(x2[i].wrapping_mul(2));
                    x2[i] = src[i].wrapping_mul(4).wrapping_sub(x2[i]);
                }
                *phase = VerLiftPhase::State8;
            }
        },
        VerLiftPhase::State8 => {
            if let Some(src) = x0 {
                for i in 0..n {
                    let w = x2[i].wrapping_sub(src[i]).wrapping_add(1) >> 2;
                    x1_out[i] = w.wrapping_add(x3[i]) >> 1;
                    x2[i] = src[i];
                    x3[i] = w;
                }
            }
            *phase = VerLiftPhase::State7;
        }
        VerLiftPhase::State9 => {
            for i in 0..n {
                x1_out[i] = x3[i].wrapping_add(x2[i]);
            }
            *phase = VerLiftPhase::State11;
        }
        VerLiftPhase::State11 => {}
    }
}
