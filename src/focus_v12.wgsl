struct Params {
    width: u32,
    height: u32,
    half_w: u32,
    half_h: u32,

    grid_w: u32,
    grid_h: u32,
    cell_size: u32,
    g1x: u32,

    g1y: u32,
    g2x: u32,
    g2y: u32,
    r_max: u32,

    gate_dilate_r: u32,
    gate_r: u32,
    gate_g_off: u32,
    b1_r: u32,

    b1_g_off: u32,
    b1_gd_off: u32,
    b2_r: u32,
    b2_g_off: u32,

    b2_gd_off: u32,
    _pad0: u32,
    _pad1: u32,
    _pad2: u32,

    black_g1: f32,
    black_g2: f32,
    g2_scale: f32,
    noise_a: f32,

    noise_b: f32,
    a_half: f32,
    inv_a_half_x2: f32,
    anscombe_offset: f32,

    post_thresh_00: f32,
    post_thresh_01: f32,
    post_thresh_10: f32,
    post_thresh_11: f32,

    edge_thresh: f32,
    nk_g0: f32,
    nk_g1: f32,
    nk_g2: f32
};

struct GpuCellOut {
    n_r: u32,
    clip_px: u32,
    edge_px: u32,
    s_g_b0: f32,
    s_g_half: f32,
    s_e0: f32,
    s_e1: f32,
    s_e2: f32,
    raw_var0: f32,
    raw_var1: f32,
    raw_var2: f32,
    _pad: u32
};

@group(0) @binding(0) var<uniform> params: Params;
@group(0) @binding(1) var<storage, read> kernels: array<f32>;
@group(0) @binding(2) var<storage, read> raw_packed: array<u32>;
@group(0) @binding(3) var<storage, read_write> buf_h_lin: array<f32>;
@group(0) @binding(4) var<storage, read_write> buf_b0: array<f32>;
@group(0) @binding(5) var<storage, read_write> buf_b1: array<f32>;
@group(0) @binding(6) var<storage, read_write> buf_b2: array<f32>;
@group(0) @binding(7) var<storage, read_write> buf_flags: array<u32>;
@group(0) @binding(8) var<storage, read_write> buf_tmp1: array<f32>;
@group(0) @binding(9) var<storage, read_write> buf_tmp2: array<f32>;
@group(0) @binding(10) var<storage, read_write> cells_out: array<GpuCellOut>;

const FLAG_CLIP_RAW: u32 = 1u;
const FLAG_CLIP_DILATED: u32 = 4u;
const FLAG_EDGE_MASK: u32 = 8u;
const FLAG_EDGE_DILATED: u32 = 16u;

fn read_raw(x: u32, y: u32) -> u32 {
    let idx = y * params.width + x;
    let word = raw_packed[idx >> 1u];
    let shift = (idx & 1u) * 16u;
    return (word >> shift) & 0xFFFFu;
}

fn reflect_idx(i: i32, len: u32) -> u32 {
    if (i < 0) {
        return min(1u, len - 1u);
    }
    if (i >= i32(len)) {
        return select(0u, len - 2u, len >= 2u);
    }
    return u32(i);
}

fn green_at(sx: i32, sy: i32) -> f32 {
    let ux = reflect_idx(sx, params.width);
    let uy = reflect_idx(sy, params.height);
    let raw = f32(read_raw(ux, uy));
    if ((ux & 1u) == params.g1x && (uy & 1u) == params.g1y) {
        return raw - params.black_g1;
    }
    return (raw - params.black_g2) * params.g2_scale;
}

fn b0_g_site(sx: u32, sy: u32) -> f32 {
    let ix = i32(sx);
    let iy = i32(sy);
    let gc = green_at(ix, iy);
    let tr = green_at(ix + 1, iy - 1);
    let br = green_at(ix + 1, iy + 1);
    let d1 = br - gc;
    let d2 = tr - gc;
    return 0.5 * (d1 * d1 + d2 * d2);
}

@compute @workgroup_size(16, 16, 1)
fn cs_preprocess(@builtin(global_invocation_id) gid: vec3<u32>) {
    let hx = gid.x;
    let hy = gid.y;
    if (hx >= params.half_w || hy >= params.half_h) {
        return;
    }

    let x0 = hx * 2u;
    let y0 = hy * 2u;
    let idx = hy * params.half_w + hx;

    let s00 = f32(read_raw(x0, y0));
    let s01 = f32(read_raw(x0 + 1u, y0));
    let s10 = f32(read_raw(x0, y0 + 1u));
    let s11 = f32(read_raw(x0 + 1u, y0 + 1u));

    let clipped = (s00 >= params.post_thresh_00)
        || (s01 >= params.post_thresh_01)
        || (s10 >= params.post_thresh_10)
        || (s11 >= params.post_thresh_11);
    buf_flags[idx] = select(0u, FLAG_CLIP_RAW, clipped);

    let g1 = f32(read_raw(x0 + params.g1x, y0 + params.g1y)) - params.black_g1;
    let g2 = (f32(read_raw(x0 + params.g2x, y0 + params.g2y)) - params.black_g2) * params.g2_scale;
    let hl = 0.5 * (g1 + g2);
    buf_h_lin[idx] = hl;

    // Temporarily store Anscombe(H_lin) in buf_b1 until gate E_c finishes.
    let inner = max(params.a_half * hl + params.anscombe_offset, 0.0);
    buf_b1[idx] = params.inv_a_half_x2 * sqrt(inner);

    // Order G Band 0: mean over the two green sites in this 2x2 Bayer cell.
    let e_g1 = b0_g_site(x0 + params.g1x, y0 + params.g1y);
    let e_g2 = b0_g_site(x0 + params.g2x, y0 + params.g2y);
    buf_b0[idx] = 0.5 * (e_g1 + e_g2);
}

@compute @workgroup_size(16, 16, 1)
fn cs_dilate_clip_x(@builtin(global_invocation_id) gid: vec3<u32>) {
    let hx = gid.x;
    let hy = gid.y;
    if (hx >= params.half_w || hy >= params.half_h) {
        return;
    }

    let xi = i32(hx);
    let r = i32(params.r_max);
    let max_x = i32(params.half_w) - 1;
    let x_start = u32(max(xi - r, 0));
    let x_end = u32(min(xi + r, max_x));
    let row_off = hy * params.half_w;

    var found = false;
    for (var sx = x_start; sx <= x_end; sx = sx + 1u) {
        if ((buf_flags[row_off + sx] & FLAG_CLIP_RAW) != 0u) {
            found = true;
            break;
        }
    }
    // Temporarily store horizontal clip dilation in buf_b2 before B2 runs.
    buf_b2[row_off + hx] = select(0.0, 1.0, found);
}

@compute @workgroup_size(16, 16, 1)
fn cs_dilate_clip_y(@builtin(global_invocation_id) gid: vec3<u32>) {
    let hx = gid.x;
    let hy = gid.y;
    if (hx >= params.half_w || hy >= params.half_h) {
        return;
    }

    let yi = i32(hy);
    let r = i32(params.r_max);
    let max_y = i32(params.half_h) - 1;
    let y_start = u32(max(yi - r, 0));
    let y_end = u32(min(yi + r, max_y));

    var found = false;
    for (var sy = y_start; sy <= y_end; sy = sy + 1u) {
        if (buf_b2[sy * params.half_w + hx] > 0.5) {
            found = true;
            break;
        }
    }
    let idx = hy * params.half_w + hx;
    let fl = buf_flags[idx];
    buf_flags[idx] = (fl & ~FLAG_CLIP_DILATED) | select(0u, FLAG_CLIP_DILATED, found);
}

@compute @workgroup_size(16, 16, 1)
fn cs_gate_conv_x(@builtin(global_invocation_id) gid: vec3<u32>) {
    let hx = gid.x;
    let hy = gid.y;
    if (hx >= params.half_w || hy >= params.half_h) {
        return;
    }

    let xi = i32(hx);
    let r = i32(params.gate_r);
    let k_len = 2 * r + 1;
    let max_x = i32(params.half_w) - 1;
    let row_off = hy * params.half_w;
    let k_off = params.gate_g_off;

    var acc = 0.0;
    for (var ki: i32 = 0; ki < k_len; ki = ki + 1) {
        let sx = u32(clamp(xi + ki - r, 0, max_x));
        acc += kernels[k_off + u32(ki)] * buf_b1[row_off + sx];
    }
    buf_tmp1[row_off + hx] = acc;
}

@compute @workgroup_size(16, 16, 1)
fn cs_gate_conv_y(@builtin(global_invocation_id) gid: vec3<u32>) {
    let hx = gid.x;
    let hy = gid.y;
    if (hx >= params.half_w || hy >= params.half_h) {
        return;
    }

    let yi = i32(hy);
    let r = i32(params.gate_r);
    let k_len = 2 * r + 1;
    let max_y = i32(params.half_h) - 1;
    let k_off = params.gate_g_off;

    var acc = 0.0;
    for (var ki: i32 = 0; ki < k_len; ki = ki + 1) {
        let sy = u32(clamp(yi + ki - r, 0, max_y));
        acc += kernels[k_off + u32(ki)] * buf_tmp1[sy * params.half_w + hx];
    }
    buf_tmp2[hy * params.half_w + hx] = acc;
}

@compute @workgroup_size(16, 16, 1)
fn cs_gate_edge(@builtin(global_invocation_id) gid: vec3<u32>) {
    let hx = gid.x;
    let hy = gid.y;
    if (hx >= params.half_w || hy >= params.half_h) {
        return;
    }

    let xm = select(0u, hx - 1u, hx > 0u);
    let xp = min(hx + 1u, params.half_w - 1u);
    let ym = select(0u, hy - 1u, hy > 0u);
    let yp = min(hy + 1u, params.half_h - 1u);

    let gx = 0.5 * (buf_tmp2[hy * params.half_w + xp] - buf_tmp2[hy * params.half_w + xm]);
    let gy = 0.5 * (buf_tmp2[yp * params.half_w + hx] - buf_tmp2[ym * params.half_w + hx]);
    let ec = sqrt(gx * gx + gy * gy);

    let idx = hy * params.half_w + hx;
    let fl = buf_flags[idx];
    let is_clip = (fl & FLAG_CLIP_DILATED) != 0u;
    let is_edge = (!is_clip) && (ec > params.edge_thresh);
    buf_flags[idx] = (fl & ~FLAG_EDGE_MASK) | select(0u, FLAG_EDGE_MASK, is_edge);
}

@compute @workgroup_size(16, 16, 1)
fn cs_dilate_edge_x(@builtin(global_invocation_id) gid: vec3<u32>) {
    let hx = gid.x;
    let hy = gid.y;
    if (hx >= params.half_w || hy >= params.half_h) {
        return;
    }

    let xi = i32(hx);
    let r = i32(params.gate_dilate_r);
    let max_x = i32(params.half_w) - 1;
    let x_start = u32(max(xi - r, 0));
    let x_end = u32(min(xi + r, max_x));
    let row_off = hy * params.half_w;

    var found = false;
    for (var sx = x_start; sx <= x_end; sx = sx + 1u) {
        if ((buf_flags[row_off + sx] & FLAG_EDGE_MASK) != 0u) {
            found = true;
            break;
        }
    }
    buf_tmp1[row_off + hx] = select(0.0, 1.0, found);
}

@compute @workgroup_size(16, 16, 1)
fn cs_dilate_edge_y(@builtin(global_invocation_id) gid: vec3<u32>) {
    let hx = gid.x;
    let hy = gid.y;
    if (hx >= params.half_w || hy >= params.half_h) {
        return;
    }

    let yi = i32(hy);
    let r = i32(params.gate_dilate_r);
    let max_y = i32(params.half_h) - 1;
    let y_start = u32(max(yi - r, 0));
    let y_end = u32(min(yi + r, max_y));

    var found = false;
    for (var sy = y_start; sy <= y_end; sy = sy + 1u) {
        if (buf_tmp1[sy * params.half_w + hx] > 0.5) {
            found = true;
            break;
        }
    }
    let idx = hy * params.half_w + hx;
    let fl = buf_flags[idx];
    buf_flags[idx] = (fl & ~FLAG_EDGE_DILATED) | select(0u, FLAG_EDGE_DILATED, found);
}

@compute @workgroup_size(16, 16, 1)
fn cs_b1_conv_x(@builtin(global_invocation_id) gid: vec3<u32>) {
    let hx = gid.x;
    let hy = gid.y;
    if (hx >= params.half_w || hy >= params.half_h) {
        return;
    }

    let xi = i32(hx);
    let r = i32(params.b1_r);
    let k_len = 2 * r + 1;
    let max_x = i32(params.half_w) - 1;
    let row_off = hy * params.half_w;
    let g_off = params.b1_g_off;
    let gd_off = params.b1_gd_off;

    var acc_tx = 0.0;
    var acc_ty = 0.0;
    for (var ki: i32 = 0; ki < k_len; ki = ki + 1) {
        let sx = u32(clamp(xi + ki - r, 0, max_x));
        let v = buf_h_lin[row_off + sx];
        acc_tx += kernels[gd_off + u32(ki)] * v;
        acc_ty += kernels[g_off + u32(ki)] * v;
    }
    buf_tmp1[row_off + hx] = acc_tx;
    buf_tmp2[row_off + hx] = acc_ty;
}

@compute @workgroup_size(16, 16, 1)
fn cs_b1_conv_y(@builtin(global_invocation_id) gid: vec3<u32>) {
    let hx = gid.x;
    let hy = gid.y;
    if (hx >= params.half_w || hy >= params.half_h) {
        return;
    }

    let yi = i32(hy);
    let r = i32(params.b1_r);
    let k_len = 2 * r + 1;
    let max_y = i32(params.half_h) - 1;
    let g_off = params.b1_g_off;
    let gd_off = params.b1_gd_off;

    var gx = 0.0;
    var gy = 0.0;
    for (var ki: i32 = 0; ki < k_len; ki = ki + 1) {
        let sy = u32(clamp(yi + ki - r, 0, max_y));
        let idx_y = sy * params.half_w + hx;
        gx += kernels[g_off + u32(ki)] * buf_tmp1[idx_y];
        gy += kernels[gd_off + u32(ki)] * buf_tmp2[idx_y];
    }
    buf_b1[hy * params.half_w + hx] = gx * gx + gy * gy;
}

@compute @workgroup_size(16, 16, 1)
fn cs_b2_conv_x(@builtin(global_invocation_id) gid: vec3<u32>) {
    let hx = gid.x;
    let hy = gid.y;
    if (hx >= params.half_w || hy >= params.half_h) {
        return;
    }

    let xi = i32(hx);
    let r = i32(params.b2_r);
    let k_len = 2 * r + 1;
    let max_x = i32(params.half_w) - 1;
    let row_off = hy * params.half_w;
    let g_off = params.b2_g_off;
    let gd_off = params.b2_gd_off;

    var acc_tx = 0.0;
    var acc_ty = 0.0;
    for (var ki: i32 = 0; ki < k_len; ki = ki + 1) {
        let sx = u32(clamp(xi + ki - r, 0, max_x));
        let v = buf_h_lin[row_off + sx];
        acc_tx += kernels[gd_off + u32(ki)] * v;
        acc_ty += kernels[g_off + u32(ki)] * v;
    }
    buf_tmp1[row_off + hx] = acc_tx;
    buf_tmp2[row_off + hx] = acc_ty;
}

@compute @workgroup_size(16, 16, 1)
fn cs_b2_conv_y(@builtin(global_invocation_id) gid: vec3<u32>) {
    let hx = gid.x;
    let hy = gid.y;
    if (hx >= params.half_w || hy >= params.half_h) {
        return;
    }

    let yi = i32(hy);
    let r = i32(params.b2_r);
    let k_len = 2 * r + 1;
    let max_y = i32(params.half_h) - 1;
    let g_off = params.b2_g_off;
    let gd_off = params.b2_gd_off;

    var gx = 0.0;
    var gy = 0.0;
    for (var ki: i32 = 0; ki < k_len; ki = ki + 1) {
        let sy = u32(clamp(yi + ki - r, 0, max_y));
        let idx_y = sy * params.half_w + hx;
        gx += kernels[g_off + u32(ki)] * buf_tmp1[idx_y];
        gy += kernels[gd_off + u32(ki)] * buf_tmp2[idx_y];
    }
    buf_b2[hy * params.half_w + hx] = gx * gx + gy * gy;
}

var<workgroup> wg_n_r: array<u32, 256>;
var<workgroup> wg_clip_px: array<u32, 256>;
var<workgroup> wg_edge_px: array<u32, 256>;
var<workgroup> wg_s_g: array<f32, 256>;
var<workgroup> wg_se0: array<f32, 256>;
var<workgroup> wg_se1: array<f32, 256>;
var<workgroup> wg_se2: array<f32, 256>;
var<workgroup> wg_rv0: array<f32, 256>;
var<workgroup> wg_rv1: array<f32, 256>;
var<workgroup> wg_rv2: array<f32, 256>;

@compute @workgroup_size(16, 16, 1)
fn cs_cell_reduce(
    @builtin(workgroup_id) wid: vec3<u32>,
    @builtin(local_invocation_id) lid: vec3<u32>,
    @builtin(local_invocation_index) lidx: u32
) {
    let cx = wid.x;
    let cy = wid.y;

    var t_n_r: u32 = 0u;
    var t_clip_px: u32 = 0u;
    var t_edge_px: u32 = 0u;
    var t_s_g: f32 = 0.0;
    var t_se0: f32 = 0.0;
    var t_se1: f32 = 0.0;
    var t_se2: f32 = 0.0;
    var t_rv0: f32 = 0.0;
    var t_rv1: f32 = 0.0;
    var t_rv2: f32 = 0.0;

    if (cx < params.grid_w && cy < params.grid_h) {
        let hx0 = cx * params.cell_size;
        let hy0 = cy * params.cell_size;
        var dy = lid.y;
        while (dy < params.cell_size) {
            let hy = hy0 + dy;
            if (hy < params.half_h) {
                let row_off = hy * params.half_w;
                var dx = lid.x;
                while (dx < params.cell_size) {
                    let hx = hx0 + dx;
                    if (hx < params.half_w) {
                        let p = row_off + hx;
                        let fl = buf_flags[p];
                        let is_clip = (fl & FLAG_CLIP_DILATED) != 0u;
                        let is_edge = (fl & FLAG_EDGE_MASK) != 0u;
                        let is_edge_dil = (fl & FLAG_EDGE_DILATED) != 0u;

                        if (is_edge) {
                            t_edge_px += 1u;
                        }
                        if (is_clip) {
                            t_clip_px += 1u;
                        } else if (is_edge_dil) {
                            t_n_r += 1u;
                            let g_p = buf_h_lin[p];
                            t_s_g += g_p;

                            let v0_p = max(params.noise_a * g_p + params.noise_b, 1e-6);
                            let v12_p = 0.5 * v0_p;

                            let e0 = buf_b0[p];
                            let e1 = buf_b1[p];
                            let e2 = buf_b2[p];

                            t_se0 += e0;
                            t_se1 += e1;
                            t_se2 += e2;

                            let nv0 = params.nk_g0 * v0_p;
                            let nv1 = params.nk_g1 * v12_p;
                            let nv2 = params.nk_g2 * v12_p;

                            t_rv0 += 2.0 * nv0 * nv0 + 4.0 * max(e0 - nv0, 0.0) * nv0;
                            t_rv1 += 2.0 * nv1 * nv1 + 4.0 * max(e1 - nv1, 0.0) * nv1;
                            t_rv2 += 2.0 * nv2 * nv2 + 4.0 * max(e2 - nv2, 0.0) * nv2;
                        }
                    }
                    dx += 16u;
                }
            }
            dy += 16u;
        }
    }

    wg_n_r[lidx] = t_n_r;
    wg_clip_px[lidx] = t_clip_px;
    wg_edge_px[lidx] = t_edge_px;
    wg_s_g[lidx] = t_s_g;
    wg_se0[lidx] = t_se0;
    wg_se1[lidx] = t_se1;
    wg_se2[lidx] = t_se2;
    wg_rv0[lidx] = t_rv0;
    wg_rv1[lidx] = t_rv1;
    wg_rv2[lidx] = t_rv2;
    workgroupBarrier();

    var stride: u32 = 128u;
    while (stride > 0u) {
        if (lidx < stride) {
            let other = lidx + stride;
            wg_n_r[lidx] += wg_n_r[other];
            wg_clip_px[lidx] += wg_clip_px[other];
            wg_edge_px[lidx] += wg_edge_px[other];
            wg_s_g[lidx] += wg_s_g[other];
            wg_se0[lidx] += wg_se0[other];
            wg_se1[lidx] += wg_se1[other];
            wg_se2[lidx] += wg_se2[other];
            wg_rv0[lidx] += wg_rv0[other];
            wg_rv1[lidx] += wg_rv1[other];
            wg_rv2[lidx] += wg_rv2[other];
        }
        workgroupBarrier();
        stride = stride >> 1u;
    }

    if (lidx == 0u && cx < params.grid_w && cy < params.grid_h) {
        let cell_idx = cy * params.grid_w + cx;
        cells_out[cell_idx] = GpuCellOut(
            wg_n_r[0],
            wg_clip_px[0],
            wg_edge_px[0],
            wg_s_g[0],
            wg_s_g[0],
            wg_se0[0],
            wg_se1[0],
            wg_se2[0],
            wg_rv0[0],
            wg_rv1[0],
            wg_rv2[0],
            0u
        );
    }
}

struct DevelopParams {
    width: u32,
    height: u32,
    out_w: u32,
    out_h: u32,

    crop_x: u32,
    crop_y: u32,
    r_pos: u32,
    g1_pos: u32,

    g2_pos: u32,
    b_pos: u32,
    oetf_mode: u32,
    show_clip: u32,

    black_r: f32,
    black_g1: f32,
    black_g2: f32,
    black_b: f32,

    inv_range_r: f32,
    inv_range_g: f32,
    inv_range_b: f32,
    exposure_scale: f32,

    wb_r: f32,
    wb_g: f32,
    wb_b: f32,
    clip_thresh: f32,

    m0: vec4<f32>,
    m1: vec4<f32>,
    m2: vec4<f32>
};

@group(0) @binding(0) var<uniform> dev_params: DevelopParams;
@group(0) @binding(1) var<storage, read> dev_raw_packed: array<u32>;
@group(0) @binding(2) var<storage, read_write> dev_rgba: array<u32>;

fn read_dev_raw(x: u32, y: u32) -> u32 {
    let idx = y * dev_params.width + x;
    let word = dev_raw_packed[idx >> 1u];
    let shift = (idx & 1u) * 16u;
    return (word >> shift) & 0xFFFFu;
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

@compute @workgroup_size(16, 16, 1)
fn cs_develop_raw(@builtin(global_invocation_id) gid: vec3<u32>) {
    let ox = gid.x;
    let oy = gid.y;
    if (ox >= dev_params.out_w || oy >= dev_params.out_h || dev_params.width == 0u || dev_params.height == 0u) {
        return;
    }

    let x0 = (dev_params.crop_x & ~1u) + ox * 2u;
    let y0 = (dev_params.crop_y & ~1u) + oy * 2u;
    if (x0 + 1u >= dev_params.width || y0 + 1u >= dev_params.height) {
        dev_rgba[oy * dev_params.out_w + ox] = 0xFF000000u;
        return;
    }

    let r_raw = f32(read_dev_raw(x0 + (dev_params.r_pos & 1u), y0 + ((dev_params.r_pos >> 1u) & 1u)));
    let g1_raw = f32(read_dev_raw(x0 + (dev_params.g1_pos & 1u), y0 + ((dev_params.g1_pos >> 1u) & 1u)));
    let g2_raw = f32(read_dev_raw(x0 + (dev_params.g2_pos & 1u), y0 + ((dev_params.g2_pos >> 1u) & 1u)));
    let b_raw = f32(read_dev_raw(x0 + (dev_params.b_pos & 1u), y0 + ((dev_params.b_pos >> 1u) & 1u)));

    let clipped = (r_raw >= dev_params.clip_thresh)
        || (g1_raw >= dev_params.clip_thresh)
        || (g2_raw >= dev_params.clip_thresh)
        || (b_raw >= dev_params.clip_thresh);

    let r_cam = max(r_raw - dev_params.black_r, 0.0) * dev_params.inv_range_r * dev_params.wb_r * dev_params.exposure_scale;
    let g_cam = 0.5 * (max(g1_raw - dev_params.black_g1, 0.0) + max(g2_raw - dev_params.black_g2, 0.0)) * dev_params.inv_range_g * dev_params.wb_g * dev_params.exposure_scale;
    let b_cam = max(b_raw - dev_params.black_b, 0.0) * dev_params.inv_range_b * dev_params.wb_b * dev_params.exposure_scale;
    let cam_rgb = vec3<f32>(r_cam, g_cam, b_cam);

    let r_lin = clamp(dot(dev_params.m0.xyz, cam_rgb), 0.0, 1.0);
    let g_lin = clamp(dot(dev_params.m1.xyz, cam_rgb), 0.0, 1.0);
    let b_lin = clamp(dot(dev_params.m2.xyz, cam_rgb), 0.0, 1.0);

    var r_u8 = u32(clamp(round(oetf_encode(r_lin, dev_params.oetf_mode) * 255.0), 0.0, 255.0));
    var g_u8 = u32(clamp(round(oetf_encode(g_lin, dev_params.oetf_mode) * 255.0), 0.0, 255.0));
    var b_u8 = u32(clamp(round(oetf_encode(b_lin, dev_params.oetf_mode) * 255.0), 0.0, 255.0));

    if (dev_params.show_clip != 0u && clipped) {
        r_u8 = u32(clamp(round(0.3 * f32(r_u8) + 0.7 * 255.0), 0.0, 255.0));
        g_u8 = u32(clamp(round(0.3 * f32(g_u8)), 0.0, 255.0));
        b_u8 = u32(clamp(round(0.3 * f32(b_u8) + 0.7 * 220.0), 0.0, 255.0));
    }

    dev_rgba[oy * dev_params.out_w + ox] = r_u8 | (g_u8 << 8u) | (b_u8 << 16u) | (255u << 24u);
}
