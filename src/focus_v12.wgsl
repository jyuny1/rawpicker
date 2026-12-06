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
@group(0) @binding(12) var<storage, read_write> buf_tmp3: array<f32>;
@group(0) @binding(13) var<storage, read_write> buf_tmp4: array<f32>;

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

var<workgroup> wg_gate_tile: array<f32, 324>;

// Fused vertical Gaussian gate convolution + axial gradient edge mask.
// Each 16x16 workgroup computes an 18x18 (1-px halo) tile in shared memory,
// eliminating the full-frame buf_tmp2 write/read round-trip and barrier.
@compute @workgroup_size(16, 16, 1)
fn cs_gate_conv_y_edge(
    @builtin(global_invocation_id) gid: vec3<u32>,
    @builtin(local_invocation_id) lid: vec3<u32>,
    @builtin(workgroup_id) wg_id: vec3<u32>,
) {
    if (params.half_w == 0u || params.half_h == 0u) {
        return;
    }

    let r = i32(params.gate_r);
    let k_len = 2 * r + 1;
    let max_x = i32(params.half_w) - 1;
    let max_y = i32(params.half_h) - 1;
    let k_off = params.gate_g_off;
    let base_x = i32(wg_id.x * 16u) - 1;
    let base_y = i32(wg_id.y * 16u) - 1;
    let tid = lid.y * 16u + lid.x;

    for (var i: u32 = tid; i < 324u; i = i + 256u) {
        let tx = i % 18u;
        let ty = i / 18u;
        let sx = u32(clamp(base_x + i32(tx), 0, max_x));
        let yi = clamp(base_y + i32(ty), 0, max_y);
        var acc = 0.0;
        for (var ki: i32 = 0; ki < k_len; ki = ki + 1) {
            let sy = u32(clamp(yi + ki - r, 0, max_y));
            acc += kernels[k_off + u32(ki)] * buf_tmp1[sy * params.half_w + sx];
        }
        wg_gate_tile[i] = acc;
    }

    workgroupBarrier();

    let hx = gid.x;
    let hy = gid.y;
    if (hx >= params.half_w || hy >= params.half_h) {
        return;
    }

    let tc = (lid.y + 1u) * 18u + (lid.x + 1u);
    let gx = 0.5 * (wg_gate_tile[tc + 1u] - wg_gate_tile[tc - 1u]);
    let gy = 0.5 * (wg_gate_tile[tc + 18u] - wg_gate_tile[tc - 18u]);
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

// Fused horizontal gradient convolution for Band 1 and Band 2.
// Reads each buf_h_lin tap once and accumulates both bands in exact left-to-right order.
@compute @workgroup_size(16, 16, 1)
fn cs_b12_conv_x(@builtin(global_invocation_id) gid: vec3<u32>) {
    let hx = gid.x;
    let hy = gid.y;
    if (hx >= params.half_w || hy >= params.half_h) {
        return;
    }

    let xi = i32(hx);
    let r1 = i32(params.b1_r);
    let r2 = i32(params.b2_r);
    let r_max = max(r1, r2);
    let max_x = i32(params.half_w) - 1;
    let row_off = hy * params.half_w;
    let b1_g_off = params.b1_g_off;
    let b1_gd_off = params.b1_gd_off;
    let b2_g_off = params.b2_g_off;
    let b2_gd_off = params.b2_gd_off;

    var b1_tx = 0.0;
    var b1_ty = 0.0;
    var b2_tx = 0.0;
    var b2_ty = 0.0;
    for (var d: i32 = -r_max; d <= r_max; d = d + 1) {
        let sx = u32(clamp(xi + d, 0, max_x));
        let v = buf_h_lin[row_off + sx];
        if (d >= -r1 && d <= r1) {
            let k1 = u32(d + r1);
            b1_tx += kernels[b1_gd_off + k1] * v;
            b1_ty += kernels[b1_g_off + k1] * v;
        }
        if (d >= -r2 && d <= r2) {
            let k2 = u32(d + r2);
            b2_tx += kernels[b2_gd_off + k2] * v;
            b2_ty += kernels[b2_g_off + k2] * v;
        }
    }
    let out_idx = row_off + hx;
    buf_tmp1[out_idx] = b1_tx;
    buf_tmp2[out_idx] = b1_ty;
    buf_tmp3[out_idx] = b2_tx;
    buf_tmp4[out_idx] = b2_ty;
}

// Fused vertical gradient convolution for Band 1 and Band 2.
@compute @workgroup_size(16, 16, 1)
fn cs_b12_conv_y(@builtin(global_invocation_id) gid: vec3<u32>) {
    let hx = gid.x;
    let hy = gid.y;
    if (hx >= params.half_w || hy >= params.half_h) {
        return;
    }

    let yi = i32(hy);
    let r1 = i32(params.b1_r);
    let r2 = i32(params.b2_r);
    let r_max = max(r1, r2);
    let max_y = i32(params.half_h) - 1;
    let b1_g_off = params.b1_g_off;
    let b1_gd_off = params.b1_gd_off;
    let b2_g_off = params.b2_g_off;
    let b2_gd_off = params.b2_gd_off;

    var gx1 = 0.0;
    var gy1 = 0.0;
    var gx2 = 0.0;
    var gy2 = 0.0;
    for (var d: i32 = -r_max; d <= r_max; d = d + 1) {
        let sy = u32(clamp(yi + d, 0, max_y));
        let idx_y = sy * params.half_w + hx;
        if (d >= -r1 && d <= r1) {
            let k1 = u32(d + r1);
            gx1 += kernels[b1_g_off + k1] * buf_tmp1[idx_y];
            gy1 += kernels[b1_gd_off + k1] * buf_tmp2[idx_y];
        }
        if (d >= -r2 && d <= r2) {
            let k2 = u32(d + r2);
            gx2 += kernels[b2_g_off + k2] * buf_tmp3[idx_y];
            gy2 += kernels[b2_gd_off + k2] * buf_tmp4[idx_y];
        }
    }
    let out_idx = hy * params.half_w + hx;
    buf_b1[out_idx] = gx1 * gx1 + gy1 * gy1;
    buf_b2[out_idx] = gx2 * gx2 + gy2 * gy2;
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
    m2: vec4<f32>,

    use_dcp: u32,
    look_h_divs: u32,
    look_s_divs: u32,
    look_v_divs: u32,

    look_encoding: u32,
    has_tone_curve: u32,
    row_offset: u32,
    strip_h: u32,

    use_cube_lut: u32,
    cube_size: u32,
    dst_is_srgb: u32,
    cube_shaper_inv_gamma: f32,

    p0: vec4<f32>,
    p1: vec4<f32>,
    p2: vec4<f32>,

    s2d0: vec4<f32>,
    s2d1: vec4<f32>,
    s2d2: vec4<f32>,

    tone_contrast: f32,
    tone_highlights: f32,
    tone_shadows: f32,
    tone_whites: f32,

    tone_blacks: f32,
    tone_pad0: f32,
    tone_pad1: f32,
    tone_pad2: f32
};

@group(0) @binding(0) var<uniform> dev_params: DevelopParams;
@group(0) @binding(1) var<storage, read> dev_raw_packed: array<u32>;
@group(0) @binding(2) var<storage, read_write> dev_rgba: array<u32>;
@group(0) @binding(3) var<storage, read> look_table: array<f32>;
@group(0) @binding(4) var<storage, read> tone_curve: array<f32>;
@group(0) @binding(5) var<storage, read> cube_lut: array<vec4<f32>>;

fn read_dev_raw(x: u32, y: u32) -> u32 {
    let idx = y * dev_params.width + x;
    let word = dev_raw_packed[idx >> 1u];
    let shift = (idx & 1u) * 16u;
    return (word >> shift) & 0xFFFFu;
}

fn reflect_dev_idx(i: i32, len: u32) -> u32 {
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

fn sample_dev_bs(ix: i32, iy: i32) -> f32 {
    let ux = reflect_dev_idx(ix, dev_params.width);
    let uy = reflect_dev_idx(iy, dev_params.height);
    let raw = f32(read_dev_raw(ux, uy));
    let phase = (ux & 1u) | ((uy & 1u) << 1u);
    var blk: f32 = dev_params.black_b;
    if (phase == dev_params.r_pos) {
        blk = dev_params.black_r;
    } else if (phase == dev_params.g1_pos) {
        blk = dev_params.black_g1;
    } else if (phase == dev_params.g2_pos) {
        blk = dev_params.black_g2;
    }
    return max(raw - blk, 0.0);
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

fn tone_adjust_active() -> bool {
    return dev_params.tone_contrast != 0.0
        || dev_params.tone_highlights != 0.0
        || dev_params.tone_shadows != 0.0
        || dev_params.tone_whites != 0.0
        || dev_params.tone_blacks != 0.0;
}

// Hue-preserving perceptual tone adjustments on OETF-encoded RGB in [0, 1].
fn apply_tone_adjustments(rgb_in: vec3<f32>) -> vec3<f32> {
    let rgb = clamp(rgb_in, vec3<f32>(0.0), vec3<f32>(1.0));
    let l = clamp(dot(rgb, vec3<f32>(0.2126, 0.7152, 0.0722)), 0.0, 1.0);

    let t_contrast = dev_params.tone_contrast / 100.0;
    let t_highlights = dev_params.tone_highlights / 100.0;
    let t_shadows = dev_params.tone_shadows / 100.0;
    let t_whites = dev_params.tone_whites / 100.0;
    let t_blacks = dev_params.tone_blacks / 100.0;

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
    let base = ((v_i * dev_params.look_h_divs + h_i) * dev_params.look_s_divs + s_i) * 3u;
    return vec3<f32>(look_table[base], look_table[base + 1u], look_table[base + 2u]);
}

fn sample_cube(r: u32, g: u32, b: u32, size: u32) -> vec3<f32> {
    let idx = (b * size + g) * size + r;
    return cube_lut[idx].xyz;
}

fn sample_tc(x: f32) -> f32 {
    let xc = clamp(x, 0.0, 1.0);
    let fidx = xc * 1023.0;
    let i0 = min(u32(floor(fidx)), 1023u);
    let i1 = min(i0 + 1u, 1023u);
    let frac = fidx - floor(fidx);
    return mix(tone_curve[i0], tone_curve[i1], frac);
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
        gamut_compress_channel(ach, rgb.z, 0.93)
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

@compute @workgroup_size(16, 16, 1)
fn cs_develop_raw(@builtin(global_invocation_id) gid: vec3<u32>) {
    let ox = gid.x;
    let oy_strip = gid.y;
    if (ox >= dev_params.out_w || oy_strip >= dev_params.strip_h || dev_params.width == 0u || dev_params.height == 0u) {
        return;
    }
    let oy = dev_params.row_offset + oy_strip;
    if (oy >= dev_params.out_h) {
        return;
    }

    let sx = dev_params.crop_x + ox;
    let sy = dev_params.crop_y + oy;
    if (sx >= dev_params.width || sy >= dev_params.height) {
        dev_rgba[oy_strip * dev_params.out_w + ox] = 0xFF000000u;
        return;
    }

    let ix = i32(sx);
    let iy = i32(sy);
    let phase = (sx & 1u) | ((sy & 1u) << 1u);

    let center_raw = f32(read_dev_raw(sx, sy));
    let clipped = center_raw >= dev_params.clip_thresh;

    var center_blk: f32 = dev_params.black_b;
    if (phase == dev_params.r_pos) {
        center_blk = dev_params.black_r;
    } else if (phase == dev_params.g1_pos) {
        center_blk = dev_params.black_g1;
    } else if (phase == dev_params.g2_pos) {
        center_blk = dev_params.black_g2;
    }
    let c00 = max(center_raw - center_blk, 0.0);

    let l1 = sample_dev_bs(ix - 1, iy);
    let r1 = sample_dev_bs(ix + 1, iy);
    let u1 = sample_dev_bs(ix, iy - 1);
    let d1 = sample_dev_bs(ix, iy + 1);

    let ul = sample_dev_bs(ix - 1, iy - 1);
    let ur = sample_dev_bs(ix + 1, iy - 1);
    let dl = sample_dev_bs(ix - 1, iy + 1);
    let dr = sample_dev_bs(ix + 1, iy + 1);

    let l2 = sample_dev_bs(ix - 2, iy);
    let r2 = sample_dev_bs(ix + 2, iy);
    let u2 = sample_dev_bs(ix, iy - 2);
    let d2 = sample_dev_bs(ix, iy + 2);

    let axial1_sum = l1 + r1 + u1 + d1;
    let diag1_sum = ul + ur + dl + dr;
    let axial2_sum = l2 + r2 + u2 + d2;

    var r_bs: f32;
    var g_bs: f32;
    var b_bs: f32;

    if (phase == dev_params.r_pos) {
        r_bs = c00;
        g_bs = (4.0 * c00 + 2.0 * axial1_sum - axial2_sum) * 0.125;
        b_bs = (12.0 * c00 + 4.0 * diag1_sum - 3.0 * axial2_sum) * 0.0625;
    } else if (phase == dev_params.b_pos) {
        b_bs = c00;
        g_bs = (4.0 * c00 + 2.0 * axial1_sum - axial2_sum) * 0.125;
        r_bs = (12.0 * c00 + 4.0 * diag1_sum - 3.0 * axial2_sum) * 0.0625;
    } else {
        g_bs = c00;
        let in_r_row = (sy & 1u) == ((dev_params.r_pos >> 1u) & 1u);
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

    let r_cam = max(r_bs, 0.0) * dev_params.inv_range_r * dev_params.wb_r * dev_params.exposure_scale;
    let g_cam = max(g_bs, 0.0) * dev_params.inv_range_g * dev_params.wb_g * dev_params.exposure_scale;
    let b_cam = max(b_bs, 0.0) * dev_params.inv_range_b * dev_params.wb_b * dev_params.exposure_scale;
    let cam_rgb = vec3<f32>(r_cam, g_cam, b_cam);

    var r_u8: u32;
    var g_u8: u32;
    var b_u8: u32;

    if (dev_params.use_cube_lut != 0u && dev_params.cube_size >= 2u) {
        let cam_clamped = clamp(cam_rgb, vec3<f32>(0.0), vec3<f32>(1.0));
        let inv_g = dev_params.cube_shaper_inv_gamma;
        let u = select(
            vec3<f32>(0.0),
            pow(max(cam_clamped, vec3<f32>(1e-10)), vec3<f32>(inv_g)),
            cam_clamped > vec3<f32>(0.0)
        );
        let size = dev_params.cube_size;
        let max_i = size - 1u;
        let coord = clamp(u, vec3<f32>(0.0), vec3<f32>(1.0)) * f32(max_i);
        let f_lo = floor(coord);
        let r0 = min(u32(f_lo.x), max_i);
        let g0 = min(u32(f_lo.y), max_i);
        let b0 = min(u32(f_lo.z), max_i);
        let r1 = min(r0 + 1u, max_i);
        let g1 = min(g0 + 1u, max_i);
        let b1 = min(b0 + 1u, max_i);
        let fr = coord.x - f_lo.x;
        let fg = coord.y - f_lo.y;
        let fb = coord.z - f_lo.z;

        let c000 = sample_cube(r0, g0, b0, size);
        let c100 = sample_cube(r1, g0, b0, size);
        let c010 = sample_cube(r0, g1, b0, size);
        let c110 = sample_cube(r1, g1, b0, size);
        let c001 = sample_cube(r0, g0, b1, size);
        let c101 = sample_cube(r1, g0, b1, size);
        let c011 = sample_cube(r0, g1, b1, size);
        let c111 = sample_cube(r1, g1, b1, size);

        let c00 = mix(c000, c100, fr);
        let c10 = mix(c010, c110, fr);
        let c01 = mix(c001, c101, fr);
        let c11 = mix(c011, c111, fr);
        let c0 = mix(c00, c10, fg);
        let c1 = mix(c01, c11, fg);
        let srgb_out = clamp(mix(c0, c1, fb), vec3<f32>(0.0), vec3<f32>(1.0));

        var out_enc = srgb_out;
        if (dev_params.dst_is_srgb == 0u) {
            let srgb_lin = vec3<f32>(
                srgb_eotf_scalar(srgb_out.x),
                srgb_eotf_scalar(srgb_out.y),
                srgb_eotf_scalar(srgb_out.z)
            );
            let dst_lin = clamp(vec3<f32>(
                dot(dev_params.s2d0.xyz, srgb_lin),
                dot(dev_params.s2d1.xyz, srgb_lin),
                dot(dev_params.s2d2.xyz, srgb_lin)
            ), vec3<f32>(0.0), vec3<f32>(1.0));
            out_enc = vec3<f32>(
                oetf_encode(dst_lin.x, dev_params.oetf_mode),
                oetf_encode(dst_lin.y, dev_params.oetf_mode),
                oetf_encode(dst_lin.z, dev_params.oetf_mode)
            );
        }

        if (tone_adjust_active()) {
            out_enc = apply_tone_adjustments(out_enc);
        }

        r_u8 = u32(clamp(round(out_enc.x * 255.0), 0.0, 255.0));
        g_u8 = u32(clamp(round(out_enc.y * 255.0), 0.0, 255.0));
        b_u8 = u32(clamp(round(out_enc.z * 255.0), 0.0, 255.0));
    } else {
        var r_lin: f32;
        var g_lin: f32;
        var b_lin: f32;

        if (dev_params.use_dcp == 0u) {
            let dst_raw = vec3<f32>(
                dot(dev_params.m0.xyz, cam_rgb),
                dot(dev_params.m1.xyz, cam_rgb),
                dot(dev_params.m2.xyz, cam_rgb)
            );
            let dst_comp = clamp(gamut_compress_dst(dst_raw), vec3<f32>(0.0), vec3<f32>(1.0));
            r_lin = dst_comp.x;
            g_lin = dst_comp.y;
            b_lin = dst_comp.z;
        } else {
            var prophoto = vec3<f32>(
                dot(dev_params.m0.xyz, cam_rgb),
                dot(dev_params.m1.xyz, cam_rgb),
                dot(dev_params.m2.xyz, cam_rgb)
            );

            if (dev_params.look_h_divs > 0u && dev_params.look_s_divs > 0u && dev_params.look_v_divs > 0u) {
                var rgb = clamp(prophoto, vec3<f32>(0.0), vec3<f32>(1.0));
                if (dev_params.look_encoding == 1u) {
                    rgb = vec3<f32>(
                        srgb_oetf_scalar(rgb.x),
                        srgb_oetf_scalar(rgb.y),
                        srgb_oetf_scalar(rgb.z)
                    );
                }

                let hsv = rgb_to_hsv(rgb);
                let h = hsv.x;
                let s = hsv.y;
                let v = hsv.z;

                let h_coord = (h / 6.0) * f32(dev_params.look_h_divs);
                let h_fl = floor(h_coord);
                let h0_i = u32(h_fl) % dev_params.look_h_divs;
                let h1_i = (h0_i + 1u) % dev_params.look_h_divs;
                let fh = h_coord - h_fl;

                var s0_i: u32 = 0u;
                var s1_i: u32 = 0u;
                var fs: f32 = 0.0;
                if (dev_params.look_s_divs > 1u) {
                    let s_coord = clamp(s, 0.0, 1.0) * f32(dev_params.look_s_divs - 1u);
                    let s_fl = floor(s_coord);
                    s0_i = min(u32(s_fl), dev_params.look_s_divs - 1u);
                    s1_i = min(s0_i + 1u, dev_params.look_s_divs - 1u);
                    fs = s_coord - s_fl;
                }

                var v0_i: u32 = 0u;
                var v1_i: u32 = 0u;
                var fv: f32 = 0.0;
                if (dev_params.look_v_divs > 1u) {
                    let v_coord = clamp(v, 0.0, 1.0) * f32(dev_params.look_v_divs - 1u);
                    let v_fl = floor(v_coord);
                    v0_i = min(u32(v_fl), dev_params.look_v_divs - 1u);
                    v1_i = min(v0_i + 1u, dev_params.look_v_divs - 1u);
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
                if (dev_params.look_encoding == 1u) {
                    rgb_out = vec3<f32>(
                        srgb_eotf_scalar(rgb_out.x),
                        srgb_eotf_scalar(rgb_out.y),
                        srgb_eotf_scalar(rgb_out.z)
                    );
                }
                prophoto = rgb_out;
            }

            if (dev_params.has_tone_curve != 0u) {
                prophoto = apply_tone_curve_hue_preserving(prophoto);
            }

            let dst_raw = vec3<f32>(
                dot(dev_params.p0.xyz, prophoto),
                dot(dev_params.p1.xyz, prophoto),
                dot(dev_params.p2.xyz, prophoto)
            );
            let dst_comp = clamp(gamut_compress_dst(dst_raw), vec3<f32>(0.0), vec3<f32>(1.0));
            r_lin = dst_comp.x;
            g_lin = dst_comp.y;
            b_lin = dst_comp.z;
        }

        var enc = vec3<f32>(
            oetf_encode(r_lin, dev_params.oetf_mode),
            oetf_encode(g_lin, dev_params.oetf_mode),
            oetf_encode(b_lin, dev_params.oetf_mode)
        );
        if (tone_adjust_active()) {
            enc = apply_tone_adjustments(enc);
        }
        r_u8 = u32(clamp(round(enc.x * 255.0), 0.0, 255.0));
        g_u8 = u32(clamp(round(enc.y * 255.0), 0.0, 255.0));
        b_u8 = u32(clamp(round(enc.z * 255.0), 0.0, 255.0));
    }

    if (dev_params.show_clip != 0u && clipped) {
        r_u8 = u32(clamp(round(0.3 * f32(r_u8) + 0.7 * 255.0), 0.0, 255.0));
        g_u8 = u32(clamp(round(0.3 * f32(g_u8)), 0.0, 255.0));
        b_u8 = u32(clamp(round(0.3 * f32(b_u8) + 0.7 * 220.0), 0.0, 255.0));
    }

    dev_rgba[oy_strip * dev_params.out_w + ox] = r_u8 | (g_u8 << 8u) | (b_u8 << 16u) | (255u << 24u);
}
