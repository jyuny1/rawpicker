//! Fast LUT-based display color space conversion (`sRGB`, `Display P3`, `Adobe RGB`).

use std::sync::OnceLock;

use rayon::prelude::*;

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum ColorSpace {
    Srgb,
    DisplayP3,
    AdobeRgb,
}

impl ColorSpace {
    pub fn label(self) -> &'static str {
        match self {
            Self::Srgb => "sRGB",
            Self::DisplayP3 => "Display P3",
            Self::AdobeRgb => "Adobe RGB",
        }
    }
}

const PARALLEL_THRESHOLD_BYTES: usize = 256 * 1024;
const ENCODE_LUT_LEN: usize = 4096;

const MAT_ADOBE_TO_SRGB: [[f32; 3]; 3] = [
    [1.3983557, -0.3983557, 0.0],
    [0.0, 1.0, 0.0],
    [0.0, -0.0429290, 1.0429290],
];

const MAT_ADOBE_TO_DISPLAY_P3: [[f32; 3]; 3] = [
    [1.1500944, -0.1500944, 0.0],
    [0.0464173, 0.9535827, 0.0],
    [0.0238876, 0.0265048, 0.9496076],
];

const MAT_SRGB_TO_DISPLAY_P3: [[f32; 3]; 3] = [
    [0.8224620, 0.1775380, 0.0],
    [0.0331942, 0.9668058, 0.0],
    [0.0170826, 0.0723974, 0.9105199],
];

const MAT_SRGB_TO_ADOBE: [[f32; 3]; 3] = [
    [0.7151256, 0.2848744, 0.0],
    [0.0, 1.0, 0.0],
    [0.0, 0.0411619, 0.9588381],
];

const MAT_DISPLAY_P3_TO_SRGB: [[f32; 3]; 3] = [
    [1.2249402, -0.2249402, 0.0],
    [-0.0420570, 1.0420570, 0.0],
    [-0.0196376, -0.0786360, 1.0982736],
];

const MAT_DISPLAY_P3_TO_ADOBE: [[f32; 3]; 3] = [
    [0.8640051, 0.1359949, 0.0],
    [-0.0420570, 1.0420570, 0.0],
    [-0.0205604, -0.0325061, 1.0530665],
];

static SRGB_DECODE_LUT: OnceLock<[f32; 256]> = OnceLock::new();
static ADOBE_DECODE_LUT: OnceLock<[f32; 256]> = OnceLock::new();
static SRGB_ENCODE_LUT: OnceLock<[u8; ENCODE_LUT_LEN]> = OnceLock::new();
static ADOBE_ENCODE_LUT: OnceLock<[u8; ENCODE_LUT_LEN]> = OnceLock::new();

#[inline]
fn srgb_eotf(v: f32) -> f32 {
    if v <= 0.04045 {
        v / 12.92
    } else {
        ((v + 0.055) / 1.055).powf(2.4)
    }
}

#[inline]
fn srgb_oetf(x: f32) -> f32 {
    if x <= 0.0031308 {
        12.92 * x
    } else {
        1.055 * x.powf(1.0 / 2.4) - 0.055
    }
}

#[inline]
fn adobe_eotf(v: f32) -> f32 {
    v.powf(563.0 / 256.0)
}

#[inline]
fn adobe_oetf(x: f32) -> f32 {
    x.powf(256.0 / 563.0)
}

fn build_decode_lut(eotf: fn(f32) -> f32) -> [f32; 256] {
    let mut lut = [0.0f32; 256];
    let mut i = 0usize;
    while i < 256 {
        let v = i as f32 / 255.0;
        lut[i] = eotf(v).max(0.0).min(1.0);
        i += 1;
    }
    lut
}

fn build_encode_lut(oetf: fn(f32) -> f32) -> [u8; ENCODE_LUT_LEN] {
    let mut lut = [0u8; ENCODE_LUT_LEN];
    let max_idx = (ENCODE_LUT_LEN - 1) as f32;
    let mut i = 0usize;
    while i < ENCODE_LUT_LEN {
        let x = i as f32 / max_idx;
        let y = oetf(x).max(0.0).min(1.0);
        lut[i] = (y * 255.0 + 0.5) as u8;
        i += 1;
    }
    lut
}

fn decode_lut_for(cs: ColorSpace) -> &'static [f32; 256] {
    match cs {
        ColorSpace::Srgb | ColorSpace::DisplayP3 => {
            SRGB_DECODE_LUT.get_or_init(|| build_decode_lut(srgb_eotf))
        }
        ColorSpace::AdobeRgb => ADOBE_DECODE_LUT.get_or_init(|| build_decode_lut(adobe_eotf)),
    }
}

fn encode_lut_for(cs: ColorSpace) -> &'static [u8; ENCODE_LUT_LEN] {
    match cs {
        ColorSpace::Srgb | ColorSpace::DisplayP3 => {
            SRGB_ENCODE_LUT.get_or_init(|| build_encode_lut(srgb_oetf))
        }
        ColorSpace::AdobeRgb => ADOBE_ENCODE_LUT.get_or_init(|| build_encode_lut(adobe_oetf)),
    }
}

fn matrix_for(src: ColorSpace, dst: ColorSpace) -> &'static [[f32; 3]; 3] {
    const IDENTITY: [[f32; 3]; 3] = [[1.0, 0.0, 0.0], [0.0, 1.0, 0.0], [0.0, 0.0, 1.0]];
    match (src, dst) {
        (ColorSpace::AdobeRgb, ColorSpace::Srgb) => &MAT_ADOBE_TO_SRGB,
        (ColorSpace::AdobeRgb, ColorSpace::DisplayP3) => &MAT_ADOBE_TO_DISPLAY_P3,
        (ColorSpace::Srgb, ColorSpace::DisplayP3) => &MAT_SRGB_TO_DISPLAY_P3,
        (ColorSpace::Srgb, ColorSpace::AdobeRgb) => &MAT_SRGB_TO_ADOBE,
        (ColorSpace::DisplayP3, ColorSpace::Srgb) => &MAT_DISPLAY_P3_TO_SRGB,
        (ColorSpace::DisplayP3, ColorSpace::AdobeRgb) => &MAT_DISPLAY_P3_TO_ADOBE,
        _ => &IDENTITY,
    }
}

#[inline]
fn quantize_4096(x: f32) -> usize {
    let clamped = x.max(0.0).min(1.0);
    ((clamped * 4095.0 + 0.5) as usize).min(ENCODE_LUT_LEN - 1)
}

#[inline]
fn convert_pixel(
    px: &mut [u8],
    decode_lut: &[f32; 256],
    encode_lut: &[u8; ENCODE_LUT_LEN],
    mat: &[[f32; 3]; 3],
) {
    let r = decode_lut[px[0] as usize];
    let g = decode_lut[px[1] as usize];
    let b = decode_lut[px[2] as usize];

    let nr = mat[0][0] * r + mat[0][1] * g + mat[0][2] * b;
    let ng = mat[1][0] * r + mat[1][1] * g + mat[1][2] * b;
    let nb = mat[2][0] * r + mat[2][1] * g + mat[2][2] * b;

    px[0] = encode_lut[quantize_4096(nr)];
    px[1] = encode_lut[quantize_4096(ng)];
    px[2] = encode_lut[quantize_4096(nb)];
}

pub fn convert_rgba_in_place(rgba: &mut [u8], src: ColorSpace, dst: ColorSpace) {
    if src == dst {
        return;
    }

    let decode_lut = decode_lut_for(src);
    let encode_lut = encode_lut_for(dst);
    let mat = matrix_for(src, dst);

    if rgba.len() >= PARALLEL_THRESHOLD_BYTES {
        rgba.par_chunks_exact_mut(4)
            .for_each(|px| convert_pixel(px, decode_lut, encode_lut, mat));
    } else {
        for px in rgba.chunks_exact_mut(4) {
            convert_pixel(px, decode_lut, encode_lut, mat);
        }
    }
}

pub fn xyz_d65_to_rgb_matrix(dst: ColorSpace) -> [[f32; 3]; 3] {
    match dst {
        ColorSpace::Srgb => [
            [3.2404542, -1.5371385, -0.4985314],
            [-0.9692660, 1.8760108, 0.0415560],
            [0.0556434, -0.2040259, 1.0572252],
        ],
        ColorSpace::DisplayP3 => [
            [2.4934969, -0.9313836, -0.4027108],
            [-0.8294890, 1.7626641, 0.0236247],
            [0.0358458, -0.0761724, 0.9568845],
        ],
        ColorSpace::AdobeRgb => [
            [2.0413690, -0.5649464, -0.3446944],
            [-0.9692660, 1.8760108, 0.0415560],
            [0.0134474, -0.1183897, 1.0154096],
        ],
    }
}

pub fn cam_to_dst_rgb_matrix(cam_to_xyz_norm: [[f32; 4]; 3], dst: ColorSpace) -> [[f32; 3]; 3] {
    const IDENTITY: [[f32; 3]; 3] = [[1.0, 0.0, 0.0], [0.0, 1.0, 0.0], [0.0, 0.0, 1.0]];
    let xyz_to_rgb = xyz_d65_to_rgb_matrix(dst);
    let mut out = [[0.0f32; 3]; 3];

    for i in 0..3 {
        let mut row_sum = 0.0f32;
        for j in 0..3 {
            let v = xyz_to_rgb[i][0] * cam_to_xyz_norm[0][j]
                + xyz_to_rgb[i][1] * cam_to_xyz_norm[1][j]
                + xyz_to_rgb[i][2] * cam_to_xyz_norm[2][j];
            if !v.is_finite() {
                return IDENTITY;
            }
            out[i][j] = v;
            row_sum += v;
        }
        if !row_sum.is_finite() || row_sum <= 1e-6 {
            return IDENTITY;
        }
        for j in 0..3 {
            out[i][j] /= row_sum;
        }
    }

    out
}

pub fn convert_rgba(rgba: &[u8], src: ColorSpace, dst: ColorSpace) -> Vec<u8> {
    let mut out = rgba.to_vec();
    convert_rgba_in_place(&mut out, src, dst);
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    const ALL_SPACES: [ColorSpace; 3] = [
        ColorSpace::Srgb,
        ColorSpace::DisplayP3,
        ColorSpace::AdobeRgb,
    ];

    fn abs_diff(a: u8, b: u8) -> u8 {
        a.abs_diff(b)
    }

    #[test]
    fn test_identity_is_exact_noop() {
        let orig = [12u8, 128, 240, 177, 0, 0, 0, 0, 255, 255, 255, 255];
        for cs in ALL_SPACES {
            let out = convert_rgba(&orig, cs, cs);
            assert_eq!(out, orig);
        }
    }

    #[test]
    fn test_neutrals_stay_neutral_across_all_pairs() {
        let neutrals = [(0u8, 0u8, 0u8), (128, 128, 128), (255, 255, 255)];
        for &src in &ALL_SPACES {
            for &dst in &ALL_SPACES {
                if src == dst {
                    continue;
                }
                for &(r, g, b) in &neutrals {
                    let out = convert_rgba(&[r, g, b, 200], src, dst);
                    assert_eq!(out[3], 200);
                    assert!(
                        abs_diff(out[0], r) <= 1
                            && abs_diff(out[1], g) <= 1
                            && abs_diff(out[2], b) <= 1,
                        "{src:?} -> {dst:?} neutral ({r},{g},{b}) became {:?}",
                        &out[..3]
                    );
                }
            }
        }
    }

    #[test]
    fn test_round_trip_midrange_colors() {
        let sample = [60u8, 150, 210, 255];

        let adobe = convert_rgba(&sample, ColorSpace::Srgb, ColorSpace::AdobeRgb);
        let back_from_adobe = convert_rgba(&adobe, ColorSpace::AdobeRgb, ColorSpace::Srgb);
        for c in 0..3 {
            assert!(
                abs_diff(back_from_adobe[c], sample[c]) <= 1,
                "sRGB->Adobe->sRGB channel {c}: {} vs {}",
                back_from_adobe[c],
                sample[c]
            );
        }
        assert_eq!(back_from_adobe[3], 255);

        let p3 = convert_rgba(&sample, ColorSpace::Srgb, ColorSpace::DisplayP3);
        let back_from_p3 = convert_rgba(&p3, ColorSpace::DisplayP3, ColorSpace::Srgb);
        for c in 0..3 {
            assert!(
                abs_diff(back_from_p3[c], sample[c]) <= 1,
                "sRGB->P3->sRGB channel {c}: {} vs {}",
                back_from_p3[c],
                sample[c]
            );
        }
        assert_eq!(back_from_p3[3], 255);

        let adobe_to_p3 = convert_rgba(&sample, ColorSpace::AdobeRgb, ColorSpace::DisplayP3);
        let back_from_adobe_p3 = convert_rgba(&adobe_to_p3, ColorSpace::DisplayP3, ColorSpace::AdobeRgb);
        for c in 0..3 {
            assert!(
                abs_diff(back_from_adobe_p3[c], sample[c]) <= 1,
                "Adobe->P3->Adobe channel {c}: {} vs {}",
                back_from_adobe_p3[c],
                sample[c]
            );
        }
        assert_eq!(back_from_adobe_p3[3], 255);
    }

    fn mat_mul(a: &[[f32; 3]; 3], b: &[[f32; 3]; 3]) -> [[f32; 3]; 3] {
        let mut out = [[0.0f32; 3]; 3];
        for i in 0..3 {
            for j in 0..3 {
                out[i][j] = a[i][0] * b[0][j] + a[i][1] * b[1][j] + a[i][2] * b[2][j];
            }
        }
        out
    }

    fn assert_mat_approx_eq(lhs: &[[f32; 3]; 3], rhs: &[[f32; 3]; 3], tol: f32, label: &str) {
        for i in 0..3 {
            for j in 0..3 {
                let diff = (lhs[i][j] - rhs[i][j]).abs();
                assert!(
                    diff <= tol,
                    "{label} mismatch at [{i}][{j}]: {} vs {} (diff {diff})",
                    lhs[i][j],
                    rhs[i][j]
                );
            }
        }
    }

    #[test]
    fn test_matrix_transitivity_and_inverses() {
        const TOL: f32 = 1e-5;
        let identity = [[1.0f32, 0.0, 0.0], [0.0, 1.0, 0.0], [0.0, 0.0, 1.0]];

        // Explicit transitivity check: M(srgb->p3) * M(adobe->srgb) == M(adobe->p3)
        let adobe_via_srgb_to_p3 = mat_mul(&MAT_SRGB_TO_DISPLAY_P3, &MAT_ADOBE_TO_SRGB);
        assert_mat_approx_eq(
            &adobe_via_srgb_to_p3,
            &MAT_ADOBE_TO_DISPLAY_P3,
            TOL,
            "M(srgb->p3) * M(adobe->srgb) == M(adobe->p3)",
        );

        // All ordered transitivity triples and inverse pairs
        for &a in &ALL_SPACES {
            for &b in &ALL_SPACES {
                let prod_inv = mat_mul(matrix_for(a, b), matrix_for(b, a));
                assert_mat_approx_eq(
                    &prod_inv,
                    &identity,
                    TOL,
                    &format!("M({a:?}->{b:?}) * M({b:?}->{a:?}) == I"),
                );

                for &c in &ALL_SPACES {
                    let composed = mat_mul(matrix_for(b, c), matrix_for(a, b));
                    assert_mat_approx_eq(
                        &composed,
                        matrix_for(a, c),
                        TOL,
                        &format!("M({b:?}->{c:?}) * M({a:?}->{b:?}) == M({a:?}->{c:?})"),
                    );
                }
            }
        }
    }

    #[test]
    fn test_saturated_adobe_red_expands_into_srgb() {
        let adobe_red = [200u8, 40, 40, 255];
        let srgb_red = convert_rgba(&adobe_red, ColorSpace::AdobeRgb, ColorSpace::Srgb);
        assert!(
            srgb_red[0] > adobe_red[0],
            "expected red expansion from Adobe RGB to sRGB, got {:?}",
            &srgb_red[..3]
        );
        assert_eq!(srgb_red[3], 255);
    }

    #[test]
    fn test_parallel_path_matches_sequential() {
        let mut buf = vec![0u8; PARALLEL_THRESHOLD_BYTES + 16];
        for (i, px) in buf.chunks_exact_mut(4).enumerate() {
            px[0] = ((i * 37) % 256) as u8;
            px[1] = ((i * 73) % 256) as u8;
            px[2] = ((i * 113) % 256) as u8;
            px[3] = (i % 256) as u8;
        }
        let expected_head = convert_rgba(&buf[..64], ColorSpace::AdobeRgb, ColorSpace::Srgb);
        convert_rgba_in_place(&mut buf, ColorSpace::AdobeRgb, ColorSpace::Srgb);
        assert_eq!(&buf[..64], expected_head.as_slice());
    }

    #[test]
    fn test_cam_to_dst_rgb_matrix_preserves_neutral() {
        // Representative normalized camera-to-XYZ matrix (maps neutral (1,1,1) near D65 white).
        let cam_to_xyz_norm: [[f32; 4]; 3] = [
            [0.64, 0.21, 0.10, 0.0],
            [0.31, 0.67, 0.02, 0.0],
            [0.04, 0.15, 0.90, 0.0],
        ];
        for &dst in &ALL_SPACES {
            let mat = cam_to_dst_rgb_matrix(cam_to_xyz_norm, dst);
            for (i, row) in mat.iter().enumerate() {
                let sum = row[0] + row[1] + row[2];
                assert!(
                    (sum - 1.0).abs() <= 1e-5,
                    "{dst:?} row {i} neutral (1,1,1) mapped to {sum}, expected 1.0"
                );
            }
        }

        let zero_mat = [[0.0f32; 4]; 3];
        let identity = [[1.0f32, 0.0, 0.0], [0.0, 1.0, 0.0], [0.0, 0.0, 1.0]];
        for &dst in &ALL_SPACES {
            assert_eq!(cam_to_dst_rgb_matrix(zero_mat, dst), identity);
        }
    }
}
