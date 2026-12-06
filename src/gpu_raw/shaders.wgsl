// Shared-device GPU RAW pipeline shaders:
//   - cs_bayer_to_half_linear : Pass A1, Bayer u16 -> L1 half-res Rgba16Float linear cam RGB + clip
//   - cs_mip_downsample       : Pass A2, 2x2 linear box mip chain (L1 -> L2 -> L3 -> L4 -> L5)
//   - cs_demosaic_roi         : Pass B,  on-demand 1:1 sensor ROI MHC 5x5 -> Rgba16Float
//   - vs_fullscreen           : Fullscreen triangle covering the viewport rect
//   - fs_viewport_grade       : Exact 4-tap box filter + WB/Exposure/LUT/DCP/Gamut/OETF/Tone/Clip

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

struct GradeUniform {
    uv_origin: vec2<f32>,
    uv_scale: vec2<f32>,

    out_w: u32,
    out_h: u32,
    orientation: u32,
    use_roi: u32,

    roi_x: u32,
    roi_y: u32,
    roi_w: u32,
    roi_h: u32,

    roi_tex_w: u32,
    roi_tex_h: u32,
    mip_level: u32,
    target_is_srgb: u32,

    mip_w: u32,
    mip_h: u32,
    _pad_dim0: u32,
    _pad_dim1: u32,

    zoom_phys: f32,
    exposure_scale: f32,
    cube_shaper_inv_gamma: f32,
    _pad_z: f32,

    wb_r: f32,
    wb_g: f32,
    wb_b: f32,
    _pad_wb: f32,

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
    show_clip: u32,
    _pad_flags: u32,

    tone_contrast: f32,
    tone_highlights: f32,
    tone_shadows: f32,
    tone_whites: f32,

    tone_blacks: f32,
    _pad0: f32,
    _pad1: f32,
    _pad2: f32,
};

// Pass A1 & Pass B bindings (0..=2)
@group(0) @binding(0) var<uniform> dm: DemosaicUniform;
@group(0) @binding(1) var<storage, read> raw_packed: array<u32>;
@group(0) @binding(2) var dst_linear_tex: texture_storage_2d<rgba16float, write>;

// Pass A2 bindings (3..=5)
@group(0) @binding(3) var<uniform> mip_u: MipDownsampleUniform;
@group(0) @binding(4) var mip_src_tex: texture_2d<f32>;
@group(0) @binding(5) var mip_dst_tex: texture_storage_2d<rgba16float, write>;

// Viewport Fragment Grading bindings (6..=12)
@group(0) @binding(6) var<uniform> grade: GradeUniform;
@group(0) @binding(7) var mip_tex: texture_2d<f32>;
@group(0) @binding(8) var roi_tex: texture_2d<f32>;
@group(0) @binding(9) var lin_sampler: sampler;
@group(0) @binding(10) var cube_lut_tex: texture_3d<f32>;
@group(0) @binding(11) var<storage, read> dcp_look_table: array<f32>;
@group(0) @binding(12) var<storage, read> dcp_tone_curve: array<f32>;

// Shared-memory 20x20 tiles (16x16 core + 2px MHC halo on all 4 sides)
var<workgroup> half_tile_bs: array<f32, 400>;
var<workgroup> half_tile_clip: array<u32, 400>;

var<workgroup> roi_tile_bs: array<f32, 400>;
var<workgroup> roi_tile_clip: array<u32, 400>;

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

// Pass A1: Bayer u16 -> L1 half-resolution Rgba16Float linear camera RGB + clip fraction.
// Each 8x8 workgroup covers 16x16 crop pixels using a 20x20 shared-memory tile.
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
        let blk = black_for_phase(phase);
        half_tile_bs[i] = max(raw_val - blk, 0.0);
        half_tile_clip[i] = select(0u, 1u, raw_val >= dm.clip_thresh);
    }

    workgroupBarrier();

    let hx = gid.x;
    let hy = gid.y;
    if (hx >= dm.roi_w || hy >= dm.roi_h) {
        return;
    }

    var sum_rgb = vec3<f32>(0.0);
    var sum_clip: f32 = 0.0;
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

            let rgb = mhc_demosaic_5x5(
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
            sum_rgb += rgb;
            sum_clip += f32(half_tile_clip[tc]);
            count += 1.0;
        }
    }

    let inv_count = 1.0 / max(count, 1.0);
    textureStore(
        dst_linear_tex,
        vec2<i32>(i32(hx), i32(hy)),
        vec4<f32>(sum_rgb * inv_count, sum_clip * inv_count),
    );
}

// Pass A2: Linear-light box mip downsample (L1 -> L2 -> L3 -> L4 -> L5).
// Integrates the extra trailing edge texel cleanly when src dimensions are odd.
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

// Pass B: On-demand 1:1 sensor ROI MHC 5x5 demosaic into Rgba16Float.
// Each 16x16 workgroup uses a 20x20 shared-memory tile.
@compute @workgroup_size(16, 16, 1)
fn cs_demosaic_roi(
    @builtin(global_invocation_id) gid: vec3<u32>,
    @builtin(local_invocation_id) lid: vec3<u32>,
    @builtin(workgroup_id) wg_id: vec3<u32>,
) {
    if (dm.width == 0u || dm.height == 0u) {
        return;
    }

    let base_sx = i32(dm.crop_x + dm.roi_x) + i32(wg_id.x * 16u) - 2;
    let base_sy = i32(dm.crop_y + dm.roi_y) + i32(wg_id.y * 16u) - 2;
    let tid = lid.y * 16u + lid.x;

    for (var i: u32 = tid; i < 400u; i = i + 256u) {
        let tx = i % 20u;
        let ty = i / 20u;
        let ux = reflect_idx(base_sx + i32(tx), dm.width);
        let uy = reflect_idx(base_sy + i32(ty), dm.height);
        let raw_val = f32(read_raw_bl(ux, uy));
        let phase = (ux & 1u) | ((uy & 1u) << 1u);
        let blk = black_for_phase(phase);
        roi_tile_bs[i] = max(raw_val - blk, 0.0);
        roi_tile_clip[i] = select(0u, 1u, raw_val >= dm.clip_thresh);
    }

    workgroupBarrier();

    if (gid.x >= dm.roi_w || gid.y >= dm.roi_h) {
        return;
    }

    let ox = dm.roi_x + gid.x;
    let oy = dm.roi_y + gid.y;
    if (ox >= dm.out_w || oy >= dm.out_h) {
        textureStore(dst_linear_tex, vec2<i32>(i32(gid.x), i32(gid.y)), vec4<f32>(0.0));
        return;
    }

    let sx = dm.crop_x + ox;
    let sy = dm.crop_y + oy;
    if (sx >= dm.width || sy >= dm.height) {
        textureStore(dst_linear_tex, vec2<i32>(i32(gid.x), i32(gid.y)), vec4<f32>(0.0));
        return;
    }

    let tx = lid.x + 2u;
    let ty = lid.y + 2u;
    let tc = ty * 20u + tx;

    let rgb = mhc_demosaic_5x5(
        sx,
        sy,
        roi_tile_bs[tc],
        roi_tile_bs[tc - 1u],
        roi_tile_bs[tc + 1u],
        roi_tile_bs[tc - 20u],
        roi_tile_bs[tc + 20u],
        roi_tile_bs[tc - 21u],
        roi_tile_bs[tc - 19u],
        roi_tile_bs[tc + 19u],
        roi_tile_bs[tc + 21u],
        roi_tile_bs[tc - 2u],
        roi_tile_bs[tc + 2u],
        roi_tile_bs[tc - 40u],
        roi_tile_bs[tc + 40u],
    );

    textureStore(
        dst_linear_tex,
        vec2<i32>(i32(gid.x), i32(gid.y)),
        vec4<f32>(rgb, f32(roi_tile_clip[tc])),
    );
}

// ============================================================================
// Viewport Fragment Grading Pass
// ============================================================================

struct VsOut {
    @builtin(position) pos: vec4<f32>,
    @location(0) vp_uv: vec2<f32>,
};

@vertex
fn vs_fullscreen(@builtin(vertex_index) vid: u32) -> VsOut {
    let x = f32((vid << 1u) & 2u);
    let y = f32(vid & 2u);
    var out: VsOut;
    out.pos = vec4<f32>(x * 2.0 - 1.0, 1.0 - y * 2.0, 0.0, 1.0);
    out.vp_uv = vec2<f32>(x, y);
    return out;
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

// Computes exact 2-tap linear-sampler positions and weights for a 1D box integral
// over [center - 0.5 * width, center + 0.5 * width] with 0 < width <= 2.0.
// Clamps tap positions to [0.5, valid_dim - 0.5] before dividing by tex_dim so
// oversized reused ROI textures never bleed stale texels.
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
    return grade.tone_contrast != 0.0
        || grade.tone_highlights != 0.0
        || grade.tone_shadows != 0.0
        || grade.tone_whites != 0.0
        || grade.tone_blacks != 0.0;
}

fn apply_tone_adjustments(rgb_in: vec3<f32>) -> vec3<f32> {
    let rgb = clamp(rgb_in, vec3<f32>(0.0), vec3<f32>(1.0));
    let l = clamp(dot(rgb, vec3<f32>(0.2126, 0.7152, 0.0722)), 0.0, 1.0);

    let t_contrast = grade.tone_contrast / 100.0;
    let t_highlights = grade.tone_highlights / 100.0;
    let t_shadows = grade.tone_shadows / 100.0;
    let t_whites = grade.tone_whites / 100.0;
    let t_blacks = grade.tone_blacks / 100.0;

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
    let base = ((v_i * grade.look_h_divs + h_i) * grade.look_s_divs + s_i) * 3u;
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

@fragment
fn fs_viewport_grade(in: VsOut) -> @location(0) vec4<f32> {
    let oriented_uv = grade.uv_origin + in.vp_uv * grade.uv_scale;
    if (oriented_uv.x < 0.0 || oriented_uv.x > 1.0 || oriented_uv.y < 0.0 || oriented_uv.y > 1.0) {
        discard;
    }

    let src_uv = clamp(unorient_uv(oriented_uv, grade.orientation), vec2<f32>(0.0), vec2<f32>(1.0));
    let zoom = max(grade.zoom_phys, 1e-4);

    var lin_sample: vec4<f32>;
    if (grade.use_roi != 0u) {
        let center = vec2<f32>(
            src_uv.x * f32(grade.out_w) - f32(grade.roi_x),
            src_uv.y * f32(grade.out_h) - f32(grade.roi_y),
        );
        let fp = vec2<f32>(1.0 / zoom, 1.0 / zoom);
        lin_sample = sample_box4_2d(
            roi_tex,
            center,
            fp,
            vec2<f32>(f32(grade.roi_w), f32(grade.roi_h)),
            vec2<f32>(f32(grade.roi_tex_w), f32(grade.roi_tex_h)),
            0.0,
        );
    } else {
        let mip_size = vec2<f32>(f32(grade.mip_w), f32(grade.mip_h));
        let center = src_uv * mip_size;
        let fp = vec2<f32>(
            (mip_size.x / max(f32(grade.out_w), 1.0)) / zoom,
            (mip_size.y / max(f32(grade.out_h), 1.0)) / zoom,
        );
        lin_sample = sample_box4_2d(
            mip_tex,
            center,
            fp,
            mip_size,
            mip_size,
            f32(grade.mip_level),
        );
    }

    let cam_rgb = max(lin_sample.xyz, vec3<f32>(0.0))
        * vec3<f32>(grade.wb_r, grade.wb_g, grade.wb_b)
        * grade.exposure_scale;
    let clip_frac = clamp(lin_sample.w, 0.0, 1.0);

    var enc: vec3<f32>;

    if (grade.use_cube_lut == 1u && grade.cube_size >= 2u) {
        let cam_clamped = clamp(cam_rgb, vec3<f32>(0.0), vec3<f32>(1.0));
        let inv_g = grade.cube_shaper_inv_gamma;
        let u_raw = select(
            vec3<f32>(0.0),
            pow(max(cam_clamped, vec3<f32>(1e-10)), vec3<f32>(inv_g)),
            cam_clamped > vec3<f32>(0.0),
        );
        let u = clamp(
            (u_raw - grade.cube_domain_min.xyz) * grade.cube_domain_inv_span.xyz,
            vec3<f32>(0.0),
            vec3<f32>(1.0),
        );
        let sz = f32(grade.cube_size);
        let coord = (u * (sz - 1.0) + 0.5) / sz;
        let srgb_out = clamp(
            textureSampleLevel(cube_lut_tex, lin_sampler, coord, 0.0).xyz,
            vec3<f32>(0.0),
            vec3<f32>(1.0),
        );

        enc = srgb_out;
        if (grade.dst_is_srgb == 0u) {
            let srgb_lin = vec3<f32>(
                srgb_eotf_scalar(srgb_out.x),
                srgb_eotf_scalar(srgb_out.y),
                srgb_eotf_scalar(srgb_out.z),
            );
            let dst_lin = clamp(
                vec3<f32>(
                    dot(grade.s2d0.xyz, srgb_lin),
                    dot(grade.s2d1.xyz, srgb_lin),
                    dot(grade.s2d2.xyz, srgb_lin),
                ),
                vec3<f32>(0.0),
                vec3<f32>(1.0),
            );
            enc = vec3<f32>(
                oetf_encode(dst_lin.x, grade.oetf_mode),
                oetf_encode(dst_lin.y, grade.oetf_mode),
                oetf_encode(dst_lin.z, grade.oetf_mode),
            );
        }
    } else {
        var dst_lin: vec3<f32>;

        if (grade.use_dcp == 0u) {
            let dst_raw = vec3<f32>(
                dot(grade.m0.xyz, cam_rgb),
                dot(grade.m1.xyz, cam_rgb),
                dot(grade.m2.xyz, cam_rgb),
            );
            dst_lin = clamp(gamut_compress_dst(dst_raw), vec3<f32>(0.0), vec3<f32>(1.0));
        } else {
            var prophoto = vec3<f32>(
                dot(grade.m0.xyz, cam_rgb),
                dot(grade.m1.xyz, cam_rgb),
                dot(grade.m2.xyz, cam_rgb),
            );

            if (grade.look_h_divs > 0u && grade.look_s_divs > 0u && grade.look_v_divs > 0u) {
                var rgb = clamp(prophoto, vec3<f32>(0.0), vec3<f32>(1.0));
                if (grade.look_encoding == 1u) {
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

                let h_coord = (h / 6.0) * f32(grade.look_h_divs);
                let h_fl = floor(h_coord);
                let h0_i = u32(h_fl) % grade.look_h_divs;
                let h1_i = (h0_i + 1u) % grade.look_h_divs;
                let fh = h_coord - h_fl;

                var s0_i: u32 = 0u;
                var s1_i: u32 = 0u;
                var fs: f32 = 0.0;
                if (grade.look_s_divs > 1u) {
                    let s_coord = clamp(s, 0.0, 1.0) * f32(grade.look_s_divs - 1u);
                    let s_fl = floor(s_coord);
                    s0_i = min(u32(s_fl), grade.look_s_divs - 1u);
                    s1_i = min(s0_i + 1u, grade.look_s_divs - 1u);
                    fs = s_coord - s_fl;
                }

                var v0_i: u32 = 0u;
                var v1_i: u32 = 0u;
                var fv: f32 = 0.0;
                if (grade.look_v_divs > 1u) {
                    let v_coord = clamp(v, 0.0, 1.0) * f32(grade.look_v_divs - 1u);
                    let v_fl = floor(v_coord);
                    v0_i = min(u32(v_fl), grade.look_v_divs - 1u);
                    v1_i = min(v0_i + 1u, grade.look_v_divs - 1u);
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
                if (grade.look_encoding == 1u) {
                    rgb_out = vec3<f32>(
                        srgb_eotf_scalar(rgb_out.x),
                        srgb_eotf_scalar(rgb_out.y),
                        srgb_eotf_scalar(rgb_out.z),
                    );
                }
                prophoto = rgb_out;
            }

            if (grade.has_tone_curve != 0u) {
                prophoto = apply_tone_curve_hue_preserving(prophoto);
            }

            let dst_raw = vec3<f32>(
                dot(grade.p0.xyz, prophoto),
                dot(grade.p1.xyz, prophoto),
                dot(grade.p2.xyz, prophoto),
            );
            dst_lin = clamp(gamut_compress_dst(dst_raw), vec3<f32>(0.0), vec3<f32>(1.0));
        }

        if (grade.use_cube_lut == 2u && grade.cube_size >= 2u) {
            let srgb_in = vec3<f32>(
                srgb_oetf_scalar(dst_lin.x),
                srgb_oetf_scalar(dst_lin.y),
                srgb_oetf_scalar(dst_lin.z),
            );
            let u = clamp(
                (srgb_in - grade.cube_domain_min.xyz) * grade.cube_domain_inv_span.xyz,
                vec3<f32>(0.0),
                vec3<f32>(1.0),
            );
            let sz = f32(grade.cube_size);
            let coord = (u * (sz - 1.0) + 0.5) / sz;
            let srgb_out = clamp(
                textureSampleLevel(cube_lut_tex, lin_sampler, coord, 0.0).xyz,
                vec3<f32>(0.0),
                vec3<f32>(1.0),
            );

            enc = srgb_out;
            if (grade.dst_is_srgb == 0u) {
                let srgb_lin = vec3<f32>(
                    srgb_eotf_scalar(srgb_out.x),
                    srgb_eotf_scalar(srgb_out.y),
                    srgb_eotf_scalar(srgb_out.z),
                );
                let out_lin = clamp(
                    vec3<f32>(
                        dot(grade.s2d0.xyz, srgb_lin),
                        dot(grade.s2d1.xyz, srgb_lin),
                        dot(grade.s2d2.xyz, srgb_lin),
                    ),
                    vec3<f32>(0.0),
                    vec3<f32>(1.0),
                );
                enc = vec3<f32>(
                    oetf_encode(out_lin.x, grade.oetf_mode),
                    oetf_encode(out_lin.y, grade.oetf_mode),
                    oetf_encode(out_lin.z, grade.oetf_mode),
                );
            }
        } else {
            enc = vec3<f32>(
                oetf_encode(dst_lin.x, grade.oetf_mode),
                oetf_encode(dst_lin.y, grade.oetf_mode),
                oetf_encode(dst_lin.z, grade.oetf_mode),
            );
        }
    }

    if (tone_adjust_active()) {
        enc = apply_tone_adjustments(enc);
    }

    if (grade.show_clip != 0u && clip_frac > 0.01) {
        let clip_alpha = 0.7 * clamp(clip_frac * 2.0, 0.0, 1.0);
        enc = mix(enc, vec3<f32>(1.0, 0.0, 220.0 / 255.0), clip_alpha);
    }

    var out_rgb = clamp(enc, vec3<f32>(0.0), vec3<f32>(1.0));
    if (grade.target_is_srgb != 0u) {
        out_rgb = vec3<f32>(
            srgb_eotf_scalar(out_rgb.x),
            srgb_eotf_scalar(out_rgb.y),
            srgb_eotf_scalar(out_rgb.z),
        );
    }

    return vec4<f32>(out_rgb, 1.0);
}
