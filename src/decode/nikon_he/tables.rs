//! Sub-band layout configuration, GTLI lookup, and GCLI prediction LUT for Nikon HE.
//!
//! Ported from LibRaw PR #826 (`nikon_he_subband_config`, `nikon_he_gtli_table`,
//! `nikon_he_predict_lut`, LGPL-2.1 / CDDL-1.0).

use std::sync::OnceLock;

use super::header::PictureHeader;

pub(crate) const SUB_BANDS_PER_PRECINCT: usize = 26;
pub(crate) const PREDICTION_LUT_SIZE: usize = 8192;
pub(crate) const PREDICTION_LUT_SENTINEL: u8 = 0xFF;

#[inline]
pub(crate) const fn round_up(x: usize, m: usize) -> usize {
    x.div_ceil(m) * m
}

/// Static layout information shared across all 26 sub-bands for one image width.
#[derive(Debug, Clone)]
pub(crate) struct LayoutInfo {
    pub(crate) ng_max: usize,
    pub(crate) sample_width: usize,
    pub(crate) ng_lift: [usize; 6],
    pub(crate) memcpy_lb: usize,
    pub(crate) lift_lb: usize,
}

impl LayoutInfo {
    #[inline]
    pub(crate) fn pass_a_stride(&self) -> usize {
        3 * self.lift_lb + self.memcpy_lb
    }

    #[inline]
    pub(crate) fn stripe_ints(&self) -> usize {
        4 * self.pass_a_stride()
    }

    #[inline]
    pub(crate) fn kband(&self) -> usize {
        self.lift_lb * 4
    }
}

/// One entry per sub-band (`0..26`).
#[derive(Debug, Clone, Copy, Default)]
pub(crate) struct SubbandConfig {
    pub(crate) ng: usize,
    pub(crate) x24: usize,
    pub(crate) buffer_idx: u8,
}

/// Full sub-band layout for a given `half_pass_w = image_width / 2`.
#[derive(Debug, Clone)]
pub(crate) struct SubbandLayout {
    pub(crate) info: LayoutInfo,
    pub(crate) bands: [SubbandConfig; SUB_BANDS_PER_PRECINCT],
}

pub(crate) fn compute_subband_layout(half_pass_w: usize) -> SubbandLayout {
    let ng_max = half_pass_w.div_ceil(8);
    let ng_ll = half_pass_w.div_ceil(4);
    let n4 = ng_max.div_ceil(2);
    let n5 = n4.div_ceil(2);
    let n_h5 = n4 - n5;

    let ng_5level = [
        n5.div_ceil(4),
        n_h5.div_ceil(4),
        ng_max.div_ceil(8),
        ng_max.div_ceil(4),
        ng_max.div_ceil(2),
        ng_max,
    ];

    let memcpy_lb = round_up(ng_ll, 32);
    let lift_lb = memcpy_lb + round_up(ng_max.div_ceil(16), 32);

    let defs: [(usize, usize, usize); SUB_BANDS_PER_PRECINCT] = [
        // LB 0: sb 0..5
        (0, 0, ng_5level[0]),
        (1, 0, ng_5level[1]),
        (2, 0, ng_5level[2]),
        (3, 0, ng_5level[3]),
        (4, 0, ng_5level[4]),
        (5, 0, ng_5level[5]),
        // LB 1: sb 6..11
        (6, 1, ng_5level[0]),
        (7, 1, ng_5level[1]),
        (8, 1, ng_5level[2]),
        (9, 1, ng_5level[3]),
        (10, 1, ng_5level[4]),
        (11, 1, ng_5level[5]),
        // LB 2: sb 12 (LL)
        (12, 2, ng_ll),
        // LB 3: sb 13..18
        (13, 3, ng_5level[0]),
        (14, 3, ng_5level[1]),
        (15, 3, ng_5level[2]),
        (16, 3, ng_5level[3]),
        (17, 3, ng_5level[4]),
        (18, 3, ng_5level[5]),
        // LB 4: sb 19..20
        (19, 4, ng_max),
        (20, 4, ng_max),
        // LB 5: sb 21..22
        (21, 5, ng_max),
        (22, 5, ng_max),
        // LB 6: sb 23 (LL)
        (23, 6, ng_ll),
        // LB 7: sb 24..25
        (24, 7, ng_max),
        (25, 7, ng_max),
    ];

    let lb_base = [0, lift_lb, 2 * lift_lb, 2 * lift_lb + memcpy_lb];
    let mut lb_sb_x24 = [0usize; 8];
    let mut bands = [SubbandConfig::default(); SUB_BANDS_PER_PRECINCT];

    for (sb, lb, ng_val) in defs {
        let buffer_idx = u8::from(lb >= 4);
        let local_lb = if lb >= 4 { lb - 4 } else { lb };
        let x24 = lb_base[local_lb] + lb_sb_x24[lb];
        lb_sb_x24[lb] += round_up(ng_val, 8);
        bands[sb] = SubbandConfig {
            ng: ng_val,
            x24,
            buffer_idx,
        };
    }

    SubbandLayout {
        info: LayoutInfo {
            ng_max,
            sample_width: half_pass_w,
            ng_lift: ng_5level,
            memcpy_lb,
            lift_lb,
        },
        bands,
    }
}

/// Maps 26 decoder sub-bands to the 25 WGT bands (sb 23 shares sb 12).
#[inline]
pub(crate) const fn wgt_index_for_band(sb: usize) -> usize {
    if sb < 23 {
        sb
    } else if sb == 23 {
        12
    } else {
        sb - 1
    }
}

/// Computes the 26 sub-band GTLI values directly from the active `PictureHeader`.
#[inline]
pub(crate) fn compute_gtli_for_precinct(
    ph: &PictureHeader,
    bp: u8,
    br: u8,
) -> [u8; SUB_BANDS_PER_PRECINCT] {
    let mut out = [0u8; SUB_BANDS_PER_PRECINCT];
    let qp = i32::from(bp);
    let rp = i32::from(br);
    for (sb, slot) in out.iter_mut().enumerate() {
        *slot = ph.gtli_from_weights(wgt_index_for_band(sb), qp, rp);
    }
    out
}

/// Returns the cached 8192-entry GCLI prediction LUT.
pub(crate) fn prediction_lut() -> &'static [u8; PREDICTION_LUT_SIZE] {
    static LUT: OnceLock<Box<[u8; PREDICTION_LUT_SIZE]>> = OnceLock::new();
    LUT.get_or_init(|| {
        let mut lut = Box::new([0u8; PREDICTION_LUT_SIZE]);
        for gtli in 0..16i32 {
            for prev in 0..16i32 {
                let m_top = prev.max(gtli);
                let threshold = m_top - gtli;
                let max_stored = 15 + threshold;
                for u in 0..32i32 {
                    let delta = if u == 0 {
                        0
                    } else if u <= 2 * threshold {
                        if (u & 1) != 0 {
                            -((u + 1) / 2)
                        } else {
                            u / 2
                        }
                    } else {
                        u - threshold
                    };
                    let gcli = m_top + delta;
                    let idx = ((gtli as usize) << 9) | ((prev as usize) << 5) | (u as usize);
                    lut[idx] = if gcli > max_stored {
                        PREDICTION_LUT_SENTINEL
                    } else {
                        gcli as u8
                    };
                }
            }
        }
        lut
    })
}

#[inline]
pub(crate) fn lookup_prediction(
    lut: &[u8; PREDICTION_LUT_SIZE],
    gtli: u8,
    previous_gcli: u8,
    unary_code: u32,
) -> u8 {
    if gtli > 15 || previous_gcli > 15 || unary_code > 31 {
        return PREDICTION_LUT_SENTINEL;
    }
    let idx = (usize::from(gtli) << 9) | (usize::from(previous_gcli) << 5) | (unary_code as usize);
    lut[idx]
}
