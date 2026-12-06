// Headless per-batch GPU Export JPG compute shaders:
//   - cs_bayer_to_half_linear  : Bayer u16 (+ on-the-fly BL-Fix) -> L1 half-res Rgba16Float
//   - cs_mip_downsample        : 2x2 linear box mip chain (L1 -> L2 -> L3 -> L4 -> L5)
//   - cs_export_grade_from_mip : Downscale path (scale <= 0.5): 4-tap exact box filter + EXIF orient + grade -> RGBA8
//   - cs_export_grade_direct   : Full-res / light-downscale path (scale > 0.5): strip-based 5x5 MHC + area box + EXIF orient + grade -> RGBA8
//   - cs_export_usm_sharpen    : 3x3 binomial USM screen sharpening (18x18 workgroup shared tile) -> RGBA8

struct DemosaicUniform {
    width: u32,
    height: u32,
    crop_x: u32,
    crop_y: u32,

    out_w: u32,
    out_h: u32,
    roi_x: u32,
    roi_y: u32,

    roi_w: u32,
    roi_h: u32,
    r_pos: u32,
    g1_pos: u32,

    g2_pos: u32,
    b_pos: u32,
    _pad0: u32,
    _pad1: u32,

    bl_thresholds: vec4<u32>,

    black_r: f32,
    black_g1: f32,
    black_g2: f32,
    black_b: f32,

    inv_range_r: f32,
    inv_range_g: f32,
    inv_range_b: f32,
    clip_thresh: f32,
};

struct MipDownsampleUniform {
    src_w: u32,
    src_h: u32,
    dst_w: u32,
    dst_h: u32,
};

struct ExportGradeUniform {
    out_w: u32,
    out_h: u32,
    dst_w: u32,
    dst_h: u32,

    orientation: u32,
    strip_y0: u32,
    strip_h: u32,
    is_exact_1to1: u32,

    mip_level: u32,
    mip_w: u32,
    mip_h: u32,
    _pad_mip: u32,

    exposure_scale: f32,
    cube_shaper_inv_gamma: f32,
    wb_r: f32,
    wb_g: f32,

    wb_b: f32,
    _pad_wb0: f32,
    _pad_wb1: f32,
    _pad_wb2: f32,

    m0: vec4<f32>,
    m1: vec4<f32>,
    m2: vec4<f32>,

    p0: vec4<f32>,
    p1: vec4<f32>,
    p2: vec4<f32>,

    s2d0: vec4<f32>,
    s2d1: vec4<f32>,
    s2d2: vec4<f32>,

    cube_domain_min: vec4<f32>,
    cube_domain_inv_span: vec4<f32>,

    // 0u = off, 1u = CameraRaw (wb_applied_cam_rgb + shaper_gamma), 2u = Srgb (post-Stage-1)
    use_cube_lut: u32,
    cube_size: u32,
    dst_is_srgb: u32,
    oetf_mode: u32,

    use_dcp: u32,
    look_h_divs: u32,
    look_s_divs: u32,
    look_v_divs: u32,

    look_encoding: u32,
    has_tone_curve: u32,
    _pad_flags0: u32,
    _pad_flags1: u32,

    tone_contrast: f32,
    tone_highlights: f32,
    tone_shadows: f32,
    tone_whites: f32,

    tone_blacks: f32,
    _pad0: f32,
    _pad1: f32,
    _pad2: f32,
};

struct ExportUsmUniform {
    dst_w: u32,
    dst_h: u32,
    strip_y0: u32,
    strip_h: u32,

    pad_y0: u32,
    pad_h: u32,
    _pad0: u32,
    _pad1: u32,
};

// Demosaic bindings (0..=2)
@group(0) @binding(0) var<uniform> dm: DemosaicUniform;
@group(0) @binding(1) var<storage, read> raw_packed: array<u32>;
@group(0) @binding(2) var dst_linear_tex: texture_storage_2d<rgba16float, write>;

// Mip downsample bindings (3..=5)
@group(0) @binding(3) var<uniform> mip_u: MipDownsampleUniform;
@group(0) @binding(4) var mip_src_tex: texture_2d<f32>;
@group(0) @binding(5) var mip_dst_tex: texture_storage_2d<rgba16float, write>;

// Export grading bindings (6..=12)
@group(0) @binding(6) var<uniform> exp_u: ExportGradeUniform;
@group(0) @binding(7) var mip_tex: texture_2d<f32>;
@group(0) @binding(8) var lin_sampler: sampler;
@group(0) @binding(9) var cube_lut_tex: texture_3d<f32>;
@group(0) @binding(10) var<storage, read> dcp_look_table: array<f32>;
@group(0) @binding(11) var<storage, read> dcp_tone_curve: array<f32>;
@group(0) @binding(12) var<storage, read_write> dst_rgba: array<u32>;

// Export USM sharpen bindings (13..=15)
@group(0) @binding(13) var<uniform> usm_u: ExportUsmUniform;
@group(0) @binding(14) var<storage, read> usm_src_rgba: array<u32>;
@group(0) @binding(15) var<storage, read_write> usm_dst_rgba: array<u32>;

var<workgroup> half_tile_bs: array<f32, 400>;
var<workgroup> usm_tile: array<u32, 324>;

fn reflect_idx(i: i32, len: u32) -> u32 {
    if (len <= 1u) {
        return 0u;
    }
    if (len == 2u) {
        return u32(i & 1);
    }
    var idx = i;
    let max_i = i32(len) - 1;
    if (idx < 0) {
        idx = -idx;
    }
    if (idx > max_i) {
        idx = 2 * max_i - idx;
    }
    return u32(clamp(idx, 0, max_i));
}

fn read_raw_bl(x: u32, y: u32) -> u32 {
    let idx = y * dm.width + x;
    let word = raw_packed[idx >> 1u];
    let shift = (idx & 1u) * 16u;
    var v = (word >> shift) & 0xFFFFu;
    let q = ((y & 1u) << 1u) | (x & 1u);
    let t = dm.bl_thresholds[q];
    if (t > 0u && v <= t) {
        v = min(v + 1u, 65535u);
    }
    return v;
}

fn black_for_phase(phase: u32) -> f32 {
    if (phase == dm.r_pos) {
        return dm.black_r;
    } else if (phase == dm.g1_pos) {
        return dm.black_g1;
    } else if (phase == dm.g2_pos) {
        return dm.black_g2;
    }
    return dm.black_b;
}

fn sample_bs_direct(ix: i32, iy: i32) -> f32 {
    let ux = reflect_idx(ix, dm.width);
    let uy = reflect_idx(iy, dm.height);
    let raw_val = f32(read_raw_bl(ux, uy));
    let phase = (ux & 1u) | ((uy & 1u) << 1u);
    return max(raw_val - black_for_phase(phase), 0.0);
}

fn mhc_demosaic_5x5(
    sx: u32,
    sy: u32,
    c00: f32,
    l1: f32,
    r1: f32,
    u1: f32,
    d1: f32,
    ul: f32,
    ur: f32,
    dl: f32,
    dr: f32,
    l2: f32,
    r2: f32,
    u2: f32,
    d2: f32,
) -> vec3<f32> {
    let phase = (sx & 1u) | ((sy & 1u) << 1u);
    let axial1_sum = l1 + r1 + u1 + d1;
    let diag1_sum = ul + ur + dl + dr;
    let axial2_sum = l2 + r2 + u2 + d2;

    var r_bs: f32;
    var g_bs: f32;
    var b_bs: f32;

    if (phase == dm.r_pos) {
        r_bs = c00;
        g_bs = (4.0 * c00 + 2.0 * axial1_sum - axial2_sum) * 0.125;
        b_bs = (12.0 * c00 + 4.0 * diag1_sum - 3.0 * axial2_sum) * 0.0625;
    } else if (phase == dm.b_pos) {
        b_bs = c00;
        g_bs = (4.0 * c00 + 2.0 * axial1_sum - axial2_sum) * 0.125;
        r_bs = (12.0 * c00 + 4.0 * diag1_sum - 3.0 * axial2_sum) * 0.0625;
    } else {
        g_bs = c00;
        let in_r_row = (sy & 1u) == ((dm.r_pos >> 1u) & 1u);
        let h_interp = (10.0 * c00 + 8.0 * (l1 + r1) - 2.0 * (diag1_sum + l2 + r2) + (u2 + d2)) * 0.0625;
        let v_interp = (10.0 * c00 + 8.0 * (u1 + d1) - 2.0 * (diag1_sum + u2 + d2) + (l2 + r2)) * 0.0625;
        if (in_r_row) {
            r_bs = h_interp;
            b_bs = v_interp;
        } else {
            r_bs = v_interp;
            b_bs = h_interp;
        }
    }

    return vec3<f32>(
        max(r_bs, 0.0) * dm.inv_range_r,
        max(g_bs, 0.0) * dm.inv_range_g,
        max(b_bs, 0.0) * dm.inv_range_b,
    );
}

fn mhc_demosaic_direct(sx: u32, sy: u32) -> vec3<f32> {
    let ix = i32(sx);
    let iy = i32(sy);
    return mhc_demosaic_5x5(
        sx,
        sy,
        sample_bs_direct(ix, iy),
        sample_bs_direct(ix - 1, iy),
        sample_bs_direct(ix + 1, iy),
        sample_bs_direct(ix, iy - 1),
        sample_bs_direct(ix, iy + 1),
        sample_bs_direct(ix - 1, iy - 1),
        sample_bs_direct(ix + 1, iy - 1),
        sample_bs_direct(ix - 1, iy + 1),
        sample_bs_direct(ix + 1, iy + 1),
        sample_bs_direct(ix - 2, iy),
        sample_bs_direct(ix + 2, iy),
        sample_bs_direct(ix, iy - 2),
        sample_bs_direct(ix, iy + 2),
    );
}

@compute @workgroup_size(8, 8, 1)
fn cs_bayer_to_half_linear(
    @builtin(global_invocation_id) gid: vec3<u32>,
    @builtin(local_invocation_id) lid: vec3<u32>,
    @builtin(workgroup_id) wg_id: vec3<u32>,
) {
    if (dm.width == 0u || dm.height == 0u) {
        return;
    }

    let base_sx = i32(dm.crop_x) + i32(wg_id.x * 16u) - 2;
    let base_sy = i32(dm.crop_y) + i32(wg_id.y * 16u) - 2;
    let tid = lid.y * 8u + lid.x;

    for (var i: u32 = tid; i < 400u; i = i + 64u) {
        let tx = i % 20u;
        let ty = i / 20u;
        let ux = reflect_idx(base_sx + i32(tx), dm.width);
        let uy = reflect_idx(base_sy + i32(ty), dm.height);
        let raw_val = f32(read_raw_bl(ux, uy));
        let phase = (ux & 1u) | ((uy & 1u) << 1u);
        half_tile_bs[i] = max(raw_val - black_for_phase(phase), 0.0);
    }

    workgroupBarrier();

    let hx = gid.x;
    let hy = gid.y;
    if (hx >= dm.roi_w || hy >= dm.roi_h) {
        return;
    }

    var sum_rgb = vec3<f32>(0.0);
    var count: f32 = 0.0;

    for (var dy: u32 = 0u; dy < 2u; dy = dy + 1u) {
        let oy = hy * 2u + dy;
        if (oy >= dm.out_h) {
            continue;
        }
        let sy = dm.crop_y + oy;
        if (sy >= dm.height) {
            continue;
        }
        let ty = lid.y * 2u + dy + 2u;
        for (var dx: u32 = 0u; dx < 2u; dx = dx + 1u) {
            let ox = hx * 2u + dx;
            if (ox >= dm.out_w) {
                continue;
            }
            let sx = dm.crop_x + ox;
            if (sx >= dm.width) {
                continue;
            }
            let tx = lid.x * 2u + dx + 2u;
            let tc = ty * 20u + tx;

            sum_rgb += mhc_demosaic_5x5(
                sx,
                sy,
                half_tile_bs[tc],
                half_tile_bs[tc - 1u],
                half_tile_bs[tc + 1u],
                half_tile_bs[tc - 20u],
                half_tile_bs[tc + 20u],
                half_tile_bs[tc - 21u],
                half_tile_bs[tc - 19u],
                half_tile_bs[tc + 19u],
                half_tile_bs[tc + 21u],
                half_tile_bs[tc - 2u],
                half_tile_bs[tc + 2u],
                half_tile_bs[tc - 40u],
                half_tile_bs[tc + 40u],
            );
            count += 1.0;
        }
    }

    let inv_count = 1.0 / max(count, 1.0);
    textureStore(
        dst_linear_tex,
        vec2<i32>(i32(hx), i32(hy)),
        vec4<f32>(sum_rgb * inv_count, 1.0),
    );
}

@compute @workgroup_size(16, 16, 1)
fn cs_mip_downsample(@builtin(global_invocation_id) gid: vec3<u32>) {
    if (gid.x >= mip_u.dst_w || gid.y >= mip_u.dst_h || mip_u.src_w == 0u || mip_u.src_h == 0u) {
        return;
    }
    let x_start = gid.x * 2u;
    let y_start = gid.y * 2u;
    let x_end = select(min(x_start + 2u, mip_u.src_w), mip_u.src_w, gid.x + 1u == mip_u.dst_w);
    let y_end = select(min(y_start + 2u, mip_u.src_h), mip_u.src_h, gid.y + 1u == mip_u.dst_h);

    var acc = vec4<f32>(0.0);
    var cnt: f32 = 0.0;
    for (var sy: u32 = y_start; sy < y_end; sy = sy + 1u) {
        for (var sx: u32 = x_start; sx < x_end; sx = sx + 1u) {
            acc += textureLoad(mip_src_tex, vec2<i32>(i32(sx), i32(sy)), 0);
            cnt += 1.0;
        }
    }
    textureStore(
        mip_dst_tex,
        vec2<i32>(i32(gid.x), i32(gid.y)),
        acc / max(cnt, 1.0),
    );
}

fn unorient_uv(uv: vec2<f32>, orient: u32) -> vec2<f32> {
    if (orient == 2u) {
        return vec2<f32>(1.0 - uv.x, uv.y);
    } else if (orient == 3u) {
        return vec2<f32>(1.0 - uv.x, 1.0 - uv.y);
    } else if (orient == 4u) {
        return vec2<f32>(uv.x, 1.0 - uv.y);
    } else if (orient == 5u) {
        return vec2<f32>(uv.y, uv.x);
    } else if (orient == 6u) {
        return vec2<f32>(uv.y, 1.0 - uv.x);
    } else if (orient == 7u) {
        return vec2<f32>(1.0 - uv.y, 1.0 - uv.x);
    } else if (orient == 8u) {
        return vec2<f32>(1.0 - uv.y, uv.x);
    }
    return uv;
}

fn unorient_pixel(dx: u32, dy: u32, out_w: u32, out_h: u32, orient: u32) -> vec2<u32> {
    let mw = out_w - 1u;
    let mh = out_h - 1u;
    if (orient == 2u) {
        return vec2<u32>(mw - min(dx, mw), min(dy, mh));
    } else if (orient == 3u) {
        return vec2<u32>(mw - min(dx, mw), mh - min(dy, mh));
    } else if (orient == 4u) {
        return vec2<u32>(min(dx, mw), mh - min(dy, mh));
    } else if (orient == 5u) {
        return vec2<u32>(min(dy, mw), min(dx, mh));
    } else if (orient == 6u) {
        return vec2<u32>(min(dy, mw), mh - min(dx, mh));
    } else if (orient == 7u) {
        return vec2<u32>(mw - min(dy, mw), mh - min(dx, mh));
    } else if (orient == 8u) {
        return vec2<u32>(mw - min(dy, mw), min(dx, mh));
    }
    return vec2<u32>(min(dx, mw), min(dy, mh));
}

fn box_filter_1d_taps(center: f32, width: f32, valid_dim: f32, tex_dim: f32) -> vec4<f32> {
    let w = clamp(width, 1e-4, 2.0);
    let a = center - 0.5 * w;
    let b = center + 0.5 * w;
    let i0 = floor(a);

    let l0 = max(min(b, i0 + 1.0) - a, 0.0);
    let l1 = clamp(b - (i0 + 1.0), 0.0, 1.0);
    let l2 = max(b - (i0 + 2.0), 0.0);

    let l1a = 0.5 * l1;
    let l1b = 0.5 * l1;

    let w0 = l0 + l1a;
    let w1 = l1b + l2;

    let max_p = max(valid_dim - 0.5, 0.5);
    let p0 = clamp(select(i0 + 0.5, i0 + 0.5 + l1a / w0, w0 > 1e-6), 0.5, max_p);
    let p1 = clamp(select(i0 + 1.5, i0 + 1.5 + l2 / w1, w1 > 1e-6), 0.5, max_p);

    let inv_sum = 1.0 / max(w0 + w1, 1e-6);
    let nw0 = w0 * inv_sum;
    let nw1 = 1.0 - nw0;
    let inv_dim = 1.0 / max(tex_dim, 1.0);

    return vec4<f32>(p0 * inv_dim, p1 * inv_dim, nw0, nw1);
}

fn sample_box4_2d(
    tex: texture_2d<f32>,
    center: vec2<f32>,
    footprint: vec2<f32>,
    valid_size: vec2<f32>,
    tex_size: vec2<f32>,
    mip_level: f32,
) -> vec4<f32> {
    if (footprint.x <= 1.001 && footprint.y <= 1.001) {
        let clamped_c = clamp(
            center,
            vec2<f32>(0.5),
            max(valid_size - vec2<f32>(0.5), vec2<f32>(0.5)),
        );
        let uv = clamped_c / max(tex_size, vec2<f32>(1.0));
        return textureSampleLevel(tex, lin_sampler, uv, mip_level);
    }
    let tx = box_filter_1d_taps(center.x, footprint.x, valid_size.x, tex_size.x);
    let ty = box_filter_1d_taps(center.y, footprint.y, valid_size.y, tex_size.y);

    let s00 = textureSampleLevel(tex, lin_sampler, vec2<f32>(tx.x, ty.x), mip_level);
    let s10 = textureSampleLevel(tex, lin_sampler, vec2<f32>(tx.y, ty.x), mip_level);
    let s01 = textureSampleLevel(tex, lin_sampler, vec2<f32>(tx.x, ty.y), mip_level);
    let s11 = textureSampleLevel(tex, lin_sampler, vec2<f32>(tx.y, ty.y), mip_level);

    let row0 = s00 * tx.z + s10 * tx.w;
    let row1 = s01 * tx.z + s11 * tx.w;
    return row0 * ty.z + row1 * ty.w;
}

fn oetf_encode(x: f32, mode: u32) -> f32 {
    let c = clamp(x, 0.0, 1.0);
    if (mode == 1u) {
        return select(0.0, pow(c, 256.0 / 563.0), c > 0.0);
    }
    if (c <= 0.0031308) {
        return 12.92 * c;
    }
    return 1.055 * pow(c, 1.0 / 2.4) - 0.055;
}

fn srgb_oetf_scalar(x: f32) -> f32 {
    let c = clamp(x, 0.0, 1.0);
    if (c <= 0.0031308) {
        return 12.92 * c;
    }
    return 1.055 * pow(c, 1.0 / 2.4) - 0.055;
}

fn srgb_eotf_scalar(x: f32) -> f32 {
    let c = clamp(x, 0.0, 1.0);
    if (c <= 0.04045) {
        return c / 12.92;
    }
    return pow((c + 0.055) / 1.055, 2.4);
}

fn tone_adjust_active() -> bool {
    return exp_u.tone_contrast != 0.0
        || exp_u.tone_highlights != 0.0
        || exp_u.tone_shadows != 0.0
        || exp_u.tone_whites != 0.0
        || exp_u.tone_blacks != 0.0;
}

fn apply_tone_adjustments(rgb_in: vec3<f32>) -> vec3<f32> {
    let rgb = clamp(rgb_in, vec3<f32>(0.0), vec3<f32>(1.0));
    let l = clamp(dot(rgb, vec3<f32>(0.2126, 0.7152, 0.0722)), 0.0, 1.0);

    let t_contrast = exp_u.tone_contrast / 100.0;
    let t_highlights = exp_u.tone_highlights / 100.0;
    let t_shadows = exp_u.tone_shadows / 100.0;
    let t_whites = exp_u.tone_whites / 100.0;
    let t_blacks = exp_u.tone_blacks / 100.0;

    let w_black = 1.0 - smoothstep(0.0, 0.28, l);
    let w_shadow = (1.0 - smoothstep(0.05, 0.60, l)) * (0.35 + 0.65 * smoothstep(0.0, 0.18, l));
    let w_high = smoothstep(0.40, 0.95, l) * (1.0 - 0.35 * smoothstep(0.85, 1.0, l));
    let w_white = smoothstep(0.70, 1.0, l);

    var delta = 0.0;
    delta += t_blacks * 0.18 * w_black;
    delta += t_shadows * 0.28 * w_shadow;
    delta += t_highlights * 0.28 * w_high;
    delta += t_whites * 0.18 * w_white;
    let s = l * l * (3.0 - 2.0 * l);
    delta += t_contrast * 0.55 * (s - l);

    let l_new = clamp(l + delta, 0.0, 1.0);
    var out_rgb: vec3<f32>;
    if (l > 1e-4) {
        out_rgb = rgb * (l_new / max(l, 1e-4));
    } else {
        out_rgb = rgb + vec3<f32>(l_new);
    }
    return clamp(out_rgb, vec3<f32>(0.0), vec3<f32>(1.0));
}

fn rgb_to_hsv(rgb: vec3<f32>) -> vec3<f32> {
    let r = rgb.x;
    let g = rgb.y;
    let b = rgb.z;
    let cmax = max(r, max(g, b));
    let cmin = min(r, min(g, b));
    let delta = cmax - cmin;
    var h: f32 = 0.0;
    if (delta > 1e-7) {
        if (cmax == r) {
            h = (g - b) / delta;
            if (h < 0.0) {
                h = h + 6.0;
            }
        } else if (cmax == g) {
            h = 2.0 + (b - r) / delta;
        } else {
            h = 4.0 + (r - g) / delta;
        }
        h = h - 6.0 * floor(h / 6.0);
    }
    let s = select(0.0, delta / cmax, cmax > 1e-7);
    return vec3<f32>(h, s, cmax);
}

fn hsv_to_rgb(hsv: vec3<f32>) -> vec3<f32> {
    var hw = hsv.x - 6.0 * floor(hsv.x / 6.0);
    if (hw >= 6.0 || hw < 0.0) {
        hw = 0.0;
    }
    let s = hsv.y;
    let v = hsv.z;
    if (s <= 0.0) {
        return vec3<f32>(v, v, v);
    }
    let hf = floor(hw);
    let sector = u32(hf) % 6u;
    let f = hw - hf;
    let p = v * (1.0 - s);
    let q = v * (1.0 - s * f);
    let t = v * (1.0 - s * (1.0 - f));
    if (sector == 0u) {
        return vec3<f32>(v, t, p);
    }
    if (sector == 1u) {
        return vec3<f32>(q, v, p);
    }
    if (sector == 2u) {
        return vec3<f32>(p, v, t);
    }
    if (sector == 3u) {
        return vec3<f32>(p, q, v);
    }
    if (sector == 4u) {
        return vec3<f32>(t, p, v);
    }
    return vec3<f32>(v, p, q);
}

fn sample_look(v_i: u32, h_i: u32, s_i: u32) -> vec3<f32> {
    let base = ((v_i * exp_u.look_h_divs + h_i) * exp_u.look_s_divs + s_i) * 3u;
    return vec3<f32>(
        dcp_look_table[base],
        dcp_look_table[base + 1u],
        dcp_look_table[base + 2u],
    );
}

fn sample_tc(x: f32) -> f32 {
    let xc = clamp(x, 0.0, 1.0);
    let fidx = xc * 1023.0;
    let i0 = min(u32(floor(fidx)), 1023u);
    let i1 = min(i0 + 1u, 1023u);
    let frac = fidx - floor(fidx);
    return mix(dcp_tone_curve[i0], dcp_tone_curve[i1], frac);
}

fn apply_tone_curve_hue_preserving(rgb_in: vec3<f32>) -> vec3<f32> {
    let rgb = clamp(rgb_in, vec3<f32>(0.0), vec3<f32>(1.0));
    let r = rgb.x;
    let g = rgb.y;
    let b = rgb.z;

    let c_min = min(r, min(g, b));
    let c_max = max(r, max(g, b));
    let c_mid = r + g + b - c_min - c_max;

    let new_min = sample_tc(c_min);
    let new_max = sample_tc(c_max);
    let new_mid = new_min + (new_max - new_min) * ((c_mid - c_min) / max(c_max - c_min, 1e-6));

    if (r >= g) {
        if (g >= b) {
            return vec3<f32>(new_max, new_mid, new_min);
        } else if (r >= b) {
            return vec3<f32>(new_max, new_min, new_mid);
        } else {
            return vec3<f32>(new_mid, new_min, new_max);
        }
    } else {
        if (r >= b) {
            return vec3<f32>(new_mid, new_max, new_min);
        } else if (g >= b) {
            return vec3<f32>(new_min, new_max, new_mid);
        } else {
            return vec3<f32>(new_min, new_mid, new_max);
        }
    }
}

fn gamut_compress_channel(ach: f32, c: f32, th: f32) -> f32 {
    let d = (ach - c) / ach;
    if (d > th) {
        let pwr = 1.2;
        let s = 1.0 - th;
        let x = d - th;
        let dc = th + x / pow(1.0 + pow(x / s, pwr), 1.0 / pwr);
        return ach * (1.0 - dc);
    }
    return c;
}

fn gamut_compress_dst(rgb: vec3<f32>) -> vec3<f32> {
    let ach = max(rgb.x, max(rgb.y, rgb.z));
    if (ach <= 1e-6) {
        return max(rgb, vec3<f32>(0.0));
    }
    return vec3<f32>(
        gamut_compress_channel(ach, rgb.x, 0.85),
        gamut_compress_channel(ach, rgb.y, 0.93),
        gamut_compress_channel(ach, rgb.z, 0.93),
    );
}

fn soft_cap(x: f32, knee: f32, limit: f32) -> f32 {
    if (x <= knee) {
        return x;
    }
    let span = limit - knee;
    let d = x - knee;
    return knee + span * d / (d + span);
}

fn grade_linear_rgb(lin_rgb: vec3<f32>) -> vec3<f32> {
    let cam_rgb = max(lin_rgb, vec3<f32>(0.0))
        * vec3<f32>(exp_u.wb_r, exp_u.wb_g, exp_u.wb_b)
        * exp_u.exposure_scale;

    var enc: vec3<f32>;

    if (exp_u.use_cube_lut == 1u && exp_u.cube_size >= 2u) {
        let cam_clamped = clamp(cam_rgb, vec3<f32>(0.0), vec3<f32>(1.0));
        let inv_g = exp_u.cube_shaper_inv_gamma;
        let u_raw = select(
            vec3<f32>(0.0),
            pow(max(cam_clamped, vec3<f32>(1e-10)), vec3<f32>(inv_g)),
            cam_clamped > vec3<f32>(0.0),
        );
        let u = clamp(
            (u_raw - exp_u.cube_domain_min.xyz) * exp_u.cube_domain_inv_span.xyz,
            vec3<f32>(0.0),
            vec3<f32>(1.0),
        );
        let sz = f32(exp_u.cube_size);
        let coord = (u * (sz - 1.0) + 0.5) / sz;
        let srgb_out = clamp(
            textureSampleLevel(cube_lut_tex, lin_sampler, coord, 0.0).xyz,
            vec3<f32>(0.0),
            vec3<f32>(1.0),
        );

        enc = srgb_out;
        if (exp_u.dst_is_srgb == 0u) {
            let srgb_lin = vec3<f32>(
                srgb_eotf_scalar(srgb_out.x),
                srgb_eotf_scalar(srgb_out.y),
                srgb_eotf_scalar(srgb_out.z),
            );
            let dst_lin = clamp(
                vec3<f32>(
                    dot(exp_u.s2d0.xyz, srgb_lin),
                    dot(exp_u.s2d1.xyz, srgb_lin),
                    dot(exp_u.s2d2.xyz, srgb_lin),
                ),
                vec3<f32>(0.0),
                vec3<f32>(1.0),
            );
            enc = vec3<f32>(
                oetf_encode(dst_lin.x, exp_u.oetf_mode),
                oetf_encode(dst_lin.y, exp_u.oetf_mode),
                oetf_encode(dst_lin.z, exp_u.oetf_mode),
            );
        }
    } else {
        var dst_lin: vec3<f32>;

        if (exp_u.use_dcp == 0u) {
            let dst_raw = vec3<f32>(
                dot(exp_u.m0.xyz, cam_rgb),
                dot(exp_u.m1.xyz, cam_rgb),
                dot(exp_u.m2.xyz, cam_rgb),
            );
            dst_lin = clamp(gamut_compress_dst(dst_raw), vec3<f32>(0.0), vec3<f32>(1.0));
        } else {
            var prophoto = vec3<f32>(
                dot(exp_u.m0.xyz, cam_rgb),
                dot(exp_u.m1.xyz, cam_rgb),
                dot(exp_u.m2.xyz, cam_rgb),
            );

            if (exp_u.look_h_divs > 0u && exp_u.look_s_divs > 0u && exp_u.look_v_divs > 0u) {
                var rgb = clamp(prophoto, vec3<f32>(0.0), vec3<f32>(1.0));
                if (exp_u.look_encoding == 1u) {
                    rgb = vec3<f32>(
                        srgb_oetf_scalar(rgb.x),
                        srgb_oetf_scalar(rgb.y),
                        srgb_oetf_scalar(rgb.z),
                    );
                }

                let hsv = rgb_to_hsv(rgb);
                let h = hsv.x;
                let s = hsv.y;
                let v = hsv.z;

                let h_coord = (h / 6.0) * f32(exp_u.look_h_divs);
                let h_fl = floor(h_coord);
                let h0_i = u32(h_fl) % exp_u.look_h_divs;
                let h1_i = (h0_i + 1u) % exp_u.look_h_divs;
                let fh = h_coord - h_fl;

                var s0_i: u32 = 0u;
                var s1_i: u32 = 0u;
                var fs: f32 = 0.0;
                if (exp_u.look_s_divs > 1u) {
                    let s_coord = clamp(s, 0.0, 1.0) * f32(exp_u.look_s_divs - 1u);
                    let s_fl = floor(s_coord);
                    s0_i = min(u32(s_fl), exp_u.look_s_divs - 1u);
                    s1_i = min(s0_i + 1u, exp_u.look_s_divs - 1u);
                    fs = s_coord - s_fl;
                }

                var v0_i: u32 = 0u;
                var v1_i: u32 = 0u;
                var fv: f32 = 0.0;
                if (exp_u.look_v_divs > 1u) {
                    let v_coord = clamp(v, 0.0, 1.0) * f32(exp_u.look_v_divs - 1u);
                    let v_fl = floor(v_coord);
                    v0_i = min(u32(v_fl), exp_u.look_v_divs - 1u);
                    v1_i = min(v0_i + 1u, exp_u.look_v_divs - 1u);
                    fv = v_coord - v_fl;
                }

                let c000 = sample_look(v0_i, h0_i, s0_i);
                let c001 = sample_look(v0_i, h0_i, s1_i);
                let c010 = sample_look(v0_i, h1_i, s0_i);
                let c011 = sample_look(v0_i, h1_i, s1_i);
                let c100 = sample_look(v1_i, h0_i, s0_i);
                let c101 = sample_look(v1_i, h0_i, s1_i);
                let c110 = sample_look(v1_i, h1_i, s0_i);
                let c111 = sample_look(v1_i, h1_i, s1_i);

                let c00 = mix(c000, c001, fs);
                let c01 = mix(c010, c011, fs);
                let c10 = mix(c100, c101, fs);
                let c11 = mix(c110, c111, fs);
                let c0 = mix(c00, c01, fh);
                let c1 = mix(c10, c11, fh);
                let delta_hsv = mix(c0, c1, fv);

                var h_out = h + delta_hsv.x / 60.0;
                h_out = h_out - 6.0 * floor(h_out / 6.0);
                if (h_out >= 6.0 || h_out < 0.0) {
                    h_out = 0.0;
                }
                let s_out = clamp(s * soft_cap(delta_hsv.y, 1.05, 1.20), 0.0, 1.0);
                let v_out = clamp(v * soft_cap(delta_hsv.z, 1.02, 1.06), 0.0, 1.0);

                var rgb_out = hsv_to_rgb(vec3<f32>(h_out, s_out, v_out));
                if (exp_u.look_encoding == 1u) {
                    rgb_out = vec3<f32>(
                        srgb_eotf_scalar(rgb_out.x),
                        srgb_eotf_scalar(rgb_out.y),
                        srgb_eotf_scalar(rgb_out.z),
                    );
                }
                prophoto = rgb_out;
            }

            if (exp_u.has_tone_curve != 0u) {
                prophoto = apply_tone_curve_hue_preserving(prophoto);
            }

            let dst_raw = vec3<f32>(
                dot(exp_u.p0.xyz, prophoto),
                dot(exp_u.p1.xyz, prophoto),
                dot(exp_u.p2.xyz, prophoto),
            );
            dst_lin = clamp(gamut_compress_dst(dst_raw), vec3<f32>(0.0), vec3<f32>(1.0));
        }

        if (exp_u.use_cube_lut == 2u && exp_u.cube_size >= 2u) {
            let srgb_in = vec3<f32>(
                srgb_oetf_scalar(dst_lin.x),
                srgb_oetf_scalar(dst_lin.y),
                srgb_oetf_scalar(dst_lin.z),
            );
            let u = clamp(
                (srgb_in - exp_u.cube_domain_min.xyz) * exp_u.cube_domain_inv_span.xyz,
                vec3<f32>(0.0),
                vec3<f32>(1.0),
            );
            let sz = f32(exp_u.cube_size);
            let coord = (u * (sz - 1.0) + 0.5) / sz;
            let srgb_out = clamp(
                textureSampleLevel(cube_lut_tex, lin_sampler, coord, 0.0).xyz,
                vec3<f32>(0.0),
                vec3<f32>(1.0),
            );

            enc = srgb_out;
            if (exp_u.dst_is_srgb == 0u) {
                let srgb_lin = vec3<f32>(
                    srgb_eotf_scalar(srgb_out.x),
                    srgb_eotf_scalar(srgb_out.y),
                    srgb_eotf_scalar(srgb_out.z),
                );
                let out_lin = clamp(
                    vec3<f32>(
                        dot(exp_u.s2d0.xyz, srgb_lin),
                        dot(exp_u.s2d1.xyz, srgb_lin),
                        dot(exp_u.s2d2.xyz, srgb_lin),
                    ),
                    vec3<f32>(0.0),
                    vec3<f32>(1.0),
                );
                enc = vec3<f32>(
                    oetf_encode(out_lin.x, exp_u.oetf_mode),
                    oetf_encode(out_lin.y, exp_u.oetf_mode),
                    oetf_encode(out_lin.z, exp_u.oetf_mode),
                );
            }
        } else {
            enc = vec3<f32>(
                oetf_encode(dst_lin.x, exp_u.oetf_mode),
                oetf_encode(dst_lin.y, exp_u.oetf_mode),
                oetf_encode(dst_lin.z, exp_u.oetf_mode),
            );
        }
    }

    if (tone_adjust_active()) {
        enc = apply_tone_adjustments(enc);
    }

    return clamp(enc, vec3<f32>(0.0), vec3<f32>(1.0));
}

fn pack_rgba8(enc: vec3<f32>) -> u32 {
    let c = clamp(enc, vec3<f32>(0.0), vec3<f32>(1.0));
    let r_u8 = u32(clamp(floor(c.x * 255.0 + 0.5), 0.0, 255.0));
    let g_u8 = u32(clamp(floor(c.y * 255.0 + 0.5), 0.0, 255.0));
    let b_u8 = u32(clamp(floor(c.z * 255.0 + 0.5), 0.0, 255.0));
    return r_u8 | (g_u8 << 8u) | (b_u8 << 16u) | (255u << 24u);
}

fn unpack_rgb_f32(packed: u32) -> vec3<f32> {
    return vec3<f32>(
        f32(packed & 0xFFu),
        f32((packed >> 8u) & 0xFFu),
        f32((packed >> 16u) & 0xFFu),
    );
}

// Downscale export path (scale <= 0.5): samples the precomputed linear mip chain
// using an exact 4-tap area box filter and bakes EXIF orientation + color grading.
@compute @workgroup_size(16, 16, 1)
fn cs_export_grade_from_mip(@builtin(global_invocation_id) gid: vec3<u32>) {
    let dx = gid.x;
    let local_y = gid.y;
    let gy = exp_u.strip_y0 + local_y;
    if (dx >= exp_u.dst_w || local_y >= exp_u.strip_h || gy >= exp_u.dst_h) {
        return;
    }

    let oriented_uv = vec2<f32>(
        (f32(dx) + 0.5) / max(f32(exp_u.dst_w), 1.0),
        (f32(gy) + 0.5) / max(f32(exp_u.dst_h), 1.0),
    );
    let src_uv = clamp(unorient_uv(oriented_uv, exp_u.orientation), vec2<f32>(0.0), vec2<f32>(1.0));
    let mip_size = vec2<f32>(f32(exp_u.mip_w), f32(exp_u.mip_h));
    let swapped = exp_u.orientation >= 5u && exp_u.orientation <= 8u;
    let src_span_x = select(
        1.0 / max(f32(exp_u.dst_w), 1.0),
        1.0 / max(f32(exp_u.dst_h), 1.0),
        swapped,
    );
    let src_span_y = select(
        1.0 / max(f32(exp_u.dst_h), 1.0),
        1.0 / max(f32(exp_u.dst_w), 1.0),
        swapped,
    );
    let fp = vec2<f32>(src_span_x * mip_size.x, src_span_y * mip_size.y);
    let lin_sample = sample_box4_2d(
        mip_tex,
        src_uv * mip_size,
        fp,
        mip_size,
        mip_size,
        f32(exp_u.mip_level),
    );

    let enc = grade_linear_rgb(lin_sample.xyz);
    dst_rgba[local_y * exp_u.dst_w + dx] = pack_rgba8(enc);
}

// Original / light-downscale export path (scale > 0.5, or fallback when half-res > max_texture_dim):
// runs 5x5 MHC demosaic directly from raw_packed in strips, with exact linear-light area box
// integration when scale < 1.0 and EXIF orientation baked into output coordinates.
@compute @workgroup_size(16, 16, 1)
fn cs_export_grade_direct(@builtin(global_invocation_id) gid: vec3<u32>) {
    let dx = gid.x;
    let local_y = gid.y;
    let gy = exp_u.strip_y0 + local_y;
    if (
        dx >= exp_u.dst_w
            || local_y >= exp_u.strip_h
            || gy >= exp_u.dst_h
            || dm.width == 0u
            || dm.height == 0u
            || exp_u.out_w == 0u
            || exp_u.out_h == 0u
    ) {
        return;
    }

    var lin_rgb: vec3<f32>;
    if (exp_u.is_exact_1to1 != 0u) {
        let op = unorient_pixel(dx, gy, exp_u.out_w, exp_u.out_h, exp_u.orientation);
        let sx = min(dm.crop_x + op.x, dm.width - 1u);
        let sy = min(dm.crop_y + op.y, dm.height - 1u);
        lin_rgb = mhc_demosaic_direct(sx, sy);
    } else {
        let inv_w = 1.0 / max(f32(exp_u.dst_w), 1.0);
        let inv_h = 1.0 / max(f32(exp_u.dst_h), 1.0);
        let u0 = f32(dx) * inv_w;
        let u1 = f32(dx + 1u) * inv_w;
        let v0 = f32(gy) * inv_h;
        let v1 = f32(gy + 1u) * inv_h;

        let c0 = unorient_uv(vec2<f32>(u0, v0), exp_u.orientation);
        let c1 = unorient_uv(vec2<f32>(u1, v1), exp_u.orientation);
        let su_min = clamp(min(c0.x, c1.x), 0.0, 1.0) * f32(exp_u.out_w);
        let su_max = clamp(max(c0.x, c1.x), 0.0, 1.0) * f32(exp_u.out_w);
        let sv_min = clamp(min(c0.y, c1.y), 0.0, 1.0) * f32(exp_u.out_h);
        let sv_max = clamp(max(c0.y, c1.y), 0.0, 1.0) * f32(exp_u.out_h);

        let max_ox = i32(exp_u.out_w) - 1;
        let max_oy = i32(exp_u.out_h) - 1;
        let x_start = clamp(i32(floor(su_min)), 0, max_ox);
        let x_end = clamp(i32(ceil(su_max)) - 1, x_start, max_ox);
        let y_start = clamp(i32(floor(sv_min)), 0, max_oy);
        let y_end = clamp(i32(ceil(sv_max)) - 1, y_start, max_oy);

        var acc = vec3<f32>(0.0);
        var w_sum: f32 = 0.0;
        for (var oy_i: i32 = y_start; oy_i <= y_end; oy_i = oy_i + 1) {
            let wy = max(min(f32(oy_i + 1), sv_max) - max(f32(oy_i), sv_min), 0.0);
            if (wy <= 0.0) {
                continue;
            }
            let sy = min(dm.crop_y + u32(oy_i), dm.height - 1u);
            for (var ox_i: i32 = x_start; ox_i <= x_end; ox_i = ox_i + 1) {
                let wx = max(min(f32(ox_i + 1), su_max) - max(f32(ox_i), su_min), 0.0);
                let w = wx * wy;
                if (w > 0.0) {
                    let sx = min(dm.crop_x + u32(ox_i), dm.width - 1u);
                    acc += w * mhc_demosaic_direct(sx, sy);
                    w_sum += w;
                }
            }
        }
        if (w_sum > 1e-6) {
            lin_rgb = acc / w_sum;
        } else {
            let sx = min(dm.crop_x + u32(x_start), dm.width - 1u);
            let sy = min(dm.crop_y + u32(y_start), dm.height - 1u);
            lin_rgb = mhc_demosaic_direct(sx, sy);
        }
    }

    let enc = grade_linear_rgb(lin_rgb);
    dst_rgba[local_y * exp_u.dst_w + dx] = pack_rgba8(enc);
}

// 3x3 binomial unsharp mask matching export_jpg::apply_screen_sharpen_rgb:
//   kernel = [1 2 1; 2 4 2; 1 2 1] / 16, amount = 0.45, threshold = 2.0, border 1px untouched.
@compute @workgroup_size(16, 16, 1)
fn cs_export_usm_sharpen(
    @builtin(global_invocation_id) gid: vec3<u32>,
    @builtin(local_invocation_id) lid: vec3<u32>,
    @builtin(workgroup_id) wg_id: vec3<u32>,
) {
    if (usm_u.dst_w == 0u || usm_u.dst_h == 0u || usm_u.strip_h == 0u || usm_u.pad_h == 0u) {
        return;
    }

    let base_x = i32(wg_id.x * 16u) - 1;
    let base_src_y = i32(usm_u.strip_y0 - usm_u.pad_y0) + i32(wg_id.y * 16u) - 1;
    let max_x = i32(usm_u.dst_w) - 1;
    let max_src_y = i32(usm_u.pad_h) - 1;
    let tid = lid.y * 16u + lid.x;

    for (var i: u32 = tid; i < 324u; i = i + 256u) {
        let tx = i % 18u;
        let ty = i / 18u;
        let sx = u32(clamp(base_x + i32(tx), 0, max_x));
        let sy = u32(clamp(base_src_y + i32(ty), 0, max_src_y));
        usm_tile[i] = usm_src_rgba[sy * usm_u.dst_w + sx];
    }

    workgroupBarrier();

    let x = gid.x;
    let local_y = gid.y;
    if (x >= usm_u.dst_w || local_y >= usm_u.strip_h) {
        return;
    }

    let gy = usm_u.strip_y0 + local_y;
    let tc = (lid.y + 1u) * 18u + (lid.x + 1u);
    let center_packed = usm_tile[tc];

    if (
        usm_u.dst_w < 3u
            || usm_u.dst_h < 3u
            || x == 0u
            || x + 1u >= usm_u.dst_w
            || gy == 0u
            || gy + 1u >= usm_u.dst_h
    ) {
        usm_dst_rgba[local_y * usm_u.dst_w + x] = center_packed;
        return;
    }

    let c_tl = unpack_rgb_f32(usm_tile[tc - 19u]);
    let c_t = unpack_rgb_f32(usm_tile[tc - 18u]);
    let c_tr = unpack_rgb_f32(usm_tile[tc - 17u]);
    let c_l = unpack_rgb_f32(usm_tile[tc - 1u]);
    let orig = unpack_rgb_f32(center_packed);
    let c_r = unpack_rgb_f32(usm_tile[tc + 1u]);
    let c_bl = unpack_rgb_f32(usm_tile[tc + 17u]);
    let c_b = unpack_rgb_f32(usm_tile[tc + 18u]);
    let c_br = unpack_rgb_f32(usm_tile[tc + 19u]);

    let blur = (c_tl + 2.0 * c_t + c_tr
        + 2.0 * c_l + 4.0 * orig + 2.0 * c_r
        + c_bl + 2.0 * c_b + c_br) / 16.0;
    let diff = orig - blur;

    let out_r = u32(select(
        orig.x,
        floor(clamp(orig.x + 0.45 * diff.x, 0.0, 255.0) + 0.5),
        abs(diff.x) >= 2.0,
    ));
    let out_g = u32(select(
        orig.y,
        floor(clamp(orig.y + 0.45 * diff.y, 0.0, 255.0) + 0.5),
        abs(diff.y) >= 2.0,
    ));
    let out_b = u32(select(
        orig.z,
        floor(clamp(orig.z + 0.45 * diff.z, 0.0, 255.0) + 0.5),
        abs(diff.z) >= 2.0,
    ));

    usm_dst_rgba[local_y * usm_u.dst_w + x] =
        out_r | (out_g << 8u) | (out_b << 16u) | (center_packed & 0xFF000000u);
}
