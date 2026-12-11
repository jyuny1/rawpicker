//! Nikon HE / HE* JPEG XS picture-header and precinct-header parsers.
//!
//! Ported from LibRaw PR #826 (`nikon_he_picture_header.{h,cpp}`,
//! `nikon_he_precinct_header.{h,cpp}`) and `z8-qemu/qemu/nikon-he-runtime.cpp`.

pub(crate) const MAX_WGT_BANDS: usize = 64;
pub(crate) const NIKON_HE_WGT_BANDS: usize = 25;
pub(crate) const LINE_BLOCKS_PER_PRECINCT: usize = 8;
pub(crate) const DPB_COUNT: usize = 28;
pub(crate) const LUT_SIZE: usize = 81_792;

const MARKER_SOC: u16 = 0xFF10;
const MARKER_EOC: u16 = 0xFF11;
const MARKER_PIH: u16 = 0xFF12;
const MARKER_CDT: u16 = 0xFF13;
const MARKER_WGT: u16 = 0xFF14;
const MARKER_NLT: u16 = 0xFF16;
const MARKER_SLH: u16 = 0xFF20;
const MARKER_CAP: u16 = 0xFF50;

#[inline]
pub(crate) fn read_be16(data: &[u8], off: usize) -> Option<u16> {
    let s = data.get(off..off.checked_add(2)?)?;
    Some(u16::from_be_bytes([s[0], s[1]]))
}

#[inline]
pub(crate) fn read_be24(data: &[u8], off: usize) -> Option<u32> {
    let s = data.get(off..off.checked_add(3)?)?;
    Some((u32::from(s[0]) << 16) | (u32::from(s[1]) << 8) | u32::from(s[2]))
}

#[inline]
pub(crate) fn read_be32(data: &[u8], off: usize) -> Option<u32> {
    let s = data.get(off..off.checked_add(4)?)?;
    Some(u32::from_be_bytes([s[0], s[1], s[2], s[3]]))
}

/// Parsed JPEG XS picture header from the start of a Nikon HE strip.
#[derive(Debug, Clone)]
pub(crate) struct PictureHeader {
    pub(crate) valid: bool,
    pub(crate) precinct_offset: usize,
    pub(crate) lcod: u32,
    pub(crate) hdr_width: u16,
    pub(crate) hdr_height: u16,
    pub(crate) precinct_width: u16,
    pub(crate) hsl: u16,
    pub(crate) comps_num: u8,
    pub(crate) coeff_group_size: u8,
    pub(crate) significance_group_size: u8,
    pub(crate) bw: u8,
    pub(crate) nbands: usize,
    pub(crate) gain: [u8; MAX_WGT_BANDS],
    pub(crate) priority: [u8; MAX_WGT_BANDS],
    pub(crate) has_nlt: bool,
    /// Optional 12-byte Nikon PIH tail (`pih_marker + 28`, when PIH length == 39).
    pub(crate) pih_tail: Option<[u8; 12]>,
}

impl Default for PictureHeader {
    fn default() -> Self {
        Self {
            valid: false,
            precinct_offset: 0,
            lcod: 0,
            hdr_width: 0,
            hdr_height: 0,
            precinct_width: 0,
            hsl: 0,
            comps_num: 0,
            coeff_group_size: 0,
            significance_group_size: 0,
            bw: 0,
            nbands: 0,
            gain: [0; MAX_WGT_BANDS],
            priority: [0; MAX_WGT_BANDS],
            has_nlt: false,
            pih_tail: None,
        }
    }
}

impl PictureHeader {
    /// `T[p,b] = clamp(Qp - G[b] - (P[b] < Rp), 0, 15)`
    #[inline]
    pub(crate) fn gtli_from_weights(&self, band: usize, qp: i32, rp: i32) -> u8 {
        if band >= self.nbands {
            return 0;
        }
        let prio_adj = i32::from(i32::from(self.priority[band]) < rp);
        let v = qp - i32::from(self.gain[band]) - prio_adj;
        v.clamp(0, 15) as u8
    }

    pub(crate) fn is_supported(&self, strip_size: usize) -> bool {
        self.valid
            && usize::try_from(self.lcod).ok() == Some(strip_size)
            && self.hdr_width > 0
            && (self.hdr_width & 1) == 0
            && self.hdr_height > 0
            && self.precinct_width == 0
            && self.hsl == 16
            && self.comps_num == 4
            && self.coeff_group_size == 4
            && self.significance_group_size == 8
            && self.bw == 18
            && self.nbands == NIKON_HE_WGT_BANDS
            && !self.has_nlt
    }

    /// Builds the 81,792-entry tone-curve LUT from the Nikon PIH tail `(A, B, C)` if present.
    pub(crate) fn build_pih_lut(&self) -> Option<Vec<i32>> {
        let tail = self.pih_tail?;
        let b_param = i64::from(((u32::from(tail[3]) & 15) << 8) | u32::from(tail[4]));
        let a_param = i64::from(
            ((u32::from(tail[7]) & 3) << 16) | (u32::from(tail[8]) << 8) | u32::from(tail[9]),
        );
        let c_param = i64::from(u32::from(tail[10]) * 256 + u32::from(tail[11]));
        let mut lut = vec![0i32; LUT_SIZE];
        for (i, slot) in lut.iter_mut().enumerate() {
            let clamped_i = i64::from(i.min(65_535) as u32);
            let d = clamped_i - c_param;
            let q = if d < 0 {
                -d * d
            } else {
                let t = (d * a_param + 32_768) >> 16;
                t * t
            };
            let v = (b_param + ((q + 163_840) >> 18)).clamp(0, 16_383);
            *slot = (4 * v) as i32;
        }
        Some(lut)
    }
}

pub(crate) fn parse_picture_header(strip: &[u8]) -> Option<PictureHeader> {
    if strip.len() < 8 || read_be16(strip, 0)? != MARKER_SOC {
        return None;
    }

    let mut out = PictureHeader::default();
    let mut i = 2usize;
    let mut saw_cap = false;
    let mut saw_pih = false;
    let mut saw_cdt = false;
    let mut saw_wgt = false;

    while i + 2 <= strip.len() {
        let marker = read_be16(strip, i)?;
        if (marker & 0xFF00) != 0xFF00 || marker == MARKER_EOC {
            return None;
        }
        let lseg = usize::from(read_be16(strip, i + 2)?);
        let seg_end = i.checked_add(2)?.checked_add(lseg)?;
        if lseg < 2 || seg_end > strip.len() {
            return None;
        }
        let body = strip.get(i + 4..seg_end)?;
        let body_len = body.len();

        match marker {
            MARKER_CAP => {
                if saw_cap || body_len < 16 || body.get(0..16) != Some(b"CONTACT_INTOPIX_") {
                    return None;
                }
                saw_cap = true;
            }
            MARKER_PIH => {
                if saw_pih || body_len < 20 {
                    return None;
                }
                out.lcod = read_be32(body, 0)?;
                out.hdr_width = read_be16(body, 8)?;
                out.hdr_height = read_be16(body, 10)?;
                out.precinct_width = read_be16(body, 12)?;
                out.hsl = read_be16(body, 14)?;
                out.comps_num = body[16];
                out.coeff_group_size = body[17];
                out.significance_group_size = body[18];
                out.bw = body[19];
                if lseg == 39 {
                    // body starts at marker + 4; tail is at marker + 28 == body + 24 (12 bytes)
                    if let Some(tail_slice) = body.get(24..36) {
                        let mut tail = [0u8; 12];
                        tail.copy_from_slice(tail_slice);
                        out.pih_tail = Some(tail);
                    }
                }
                saw_pih = true;
            }
            MARKER_CDT => {
                if saw_cdt || body_len == 0 {
                    return None;
                }
                saw_cdt = true;
            }
            MARKER_WGT => {
                if saw_wgt || (body_len & 1) != 0 {
                    return None;
                }
                let n = body_len / 2;
                if n == 0 || n > MAX_WGT_BANDS {
                    return None;
                }
                for b in 0..n {
                    out.gain[b] = body[2 * b];
                    out.priority[b] = body[2 * b + 1];
                }
                out.nbands = n;
                saw_wgt = true;
            }
            MARKER_NLT => {
                out.has_nlt = true;
            }
            _ => {}
        }

        i = seg_end;

        if marker == MARKER_SLH {
            out.precinct_offset = i;
            out.valid = saw_cap && saw_pih && saw_cdt && saw_wgt;
            return out.valid.then_some(out);
        }
    }
    None
}

/// Parsed precinct header + interleaved line-block substream offsets.
#[derive(Debug, Clone, Default)]
pub(crate) struct PrecinctSizes {
    pub(crate) bp: u8,
    pub(crate) br: u8,
    pub(crate) dpb: [u8; DPB_COUNT],
    pub(crate) lb_sig_bytes: [usize; LINE_BLOCKS_PER_PRECINCT],
    pub(crate) lb_gcli_bytes: [usize; LINE_BLOCKS_PER_PRECINCT],
    pub(crate) lb_data_bytes: [usize; LINE_BLOCKS_PER_PRECINCT],
    pub(crate) lb_sign_bytes: [usize; LINE_BLOCKS_PER_PRECINCT],
    pub(crate) lb_sig_offset: [usize; LINE_BLOCKS_PER_PRECINCT],
}

#[inline]
pub(crate) fn compute_f20(half_pass_width: usize) -> usize {
    half_pass_width.div_ceil(256)
}

pub(crate) fn parse_precinct_header(data: &[u8], image_width: usize) -> Option<PrecinctSizes> {
    if data.len() < 19 {
        return None;
    }

    let mut out = PrecinctSizes::default();
    let f20 = compute_f20(image_width / 2);

    out.bp = data[3];
    out.br = data[4];

    for i in 0..7 {
        let b = data[5 + i];
        for j in 0..4 {
            let idx = i * 4 + j;
            if idx >= DPB_COUNT {
                break;
            }
            out.dpb[idx] = (b >> (6 - 2 * j)) & 0x03;
        }
    }

    let mut cursor = 12usize;
    for lb in 0..LINE_BLOCKS_PER_PRECINCT {
        let mh = data.get(cursor..cursor.checked_add(7)?)?;
        let mut val = 0u64;
        for &byte in mh {
            val = (val << 8) | u64::from(byte);
        }
        out.lb_data_bytes[lb] = ((val >> 35) & 0xFFFFF) as usize;
        out.lb_gcli_bytes[lb] = ((val >> 15) & 0xFFFFF) as usize;
        out.lb_sign_bytes[lb] = (val & 0x7FFF) as usize;
        out.lb_sig_bytes[lb] = f20;

        cursor += 7;
        out.lb_sig_offset[lb] = cursor;

        let payload = out.lb_sig_bytes[lb]
            .checked_add(out.lb_gcli_bytes[lb])?
            .checked_add(out.lb_data_bytes[lb])?
            .checked_add(out.lb_sign_bytes[lb])?;
        cursor = cursor.checked_add(payload)?;
        if cursor > data.len() {
            return None;
        }
    }

    Some(out)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn reject_truncated_and_invalid_headers() {
        assert!(parse_picture_header(&[]).is_none());
        assert!(parse_picture_header(&[0xFF, 0x10, 0xFF, 0x11, 0, 0, 0, 0]).is_none());
        assert!(parse_precinct_header(&[0u8; 10], 8280).is_none());
    }

    #[test]
    fn gtli_clamps_to_0_15() {
        let mut ph = PictureHeader {
            nbands: 2,
            ..PictureHeader::default()
        };
        ph.gain[0] = 3;
        ph.priority[0] = 5;
        assert_eq!(ph.gtli_from_weights(0, 4, 6), 0); // 4 - 3 - 1 = 0
        assert_eq!(ph.gtli_from_weights(0, 4, 5), 1); // 4 - 3 - 0 = 1
        assert_eq!(ph.gtli_from_weights(0, 25, 0), 15);
    }
}
