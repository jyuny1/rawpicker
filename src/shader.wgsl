struct Params {
    width: u32,
    height: u32,
    out_width: u32,
    out_height: u32,
    r_pos: u32,
    g1_pos: u32,
    g2_pos: u32,
    b_pos: u32,
    black_r: f32,
    black_g1: f32,
    black_g2: f32,
    black_b: f32,
    scale_r: f32,
    scale_g: f32,
    scale_b: f32,
    peaking_threshold: u32,
    clip_threshold: u32,
    roi_x: u32,
    roi_y: u32,
    roi_w: u32,
    roi_h: u32,
    _pad0: u32,
    _pad1: u32,
    _pad2: u32,
};

@group(0) @binding(0) var<uniform> params: Params;
@group(0) @binding(1) var<storage, read> raw_packed: array<u32>;
@group(0) @binding(2) var<storage, read_write> out_rgba: array<u32>;
@group(0) @binding(3) var<storage, read_write> stats: array<atomic<u32>, 8>;

fn read_raw(x: u32, y: u32) -> u32 {
    let idx = y * params.width + x;
    let word = raw_packed[idx >> 1u];
    let shift = (idx & 1u) * 16u;
    return (word >> shift) & 0xFFFFu;
}

fn green_grad(x: u32, y: u32, g_val: u32) -> u32 {
    if (x < 1u || x + 1u >= params.width || y < 1u || y + 1u >= params.height) {
        return 0u;
    }
    let tl = i32(read_raw(x - 1u, y - 1u));
    let tr = i32(read_raw(x + 1u, y - 1u));
    let bl = i32(read_raw(x - 1u, y + 1u));
    let br = i32(read_raw(x + 1u, y + 1u));
    let diff = 4 * i32(g_val) - (tl + tr + bl + br);
    return u32(abs(diff)) >> 2u;
}

fn linear_to_srgb_u8(v: f32) -> u32 {
    let clamped = clamp(v, 0.0, 1.0);
    let gamma = select(0.0, pow(clamped, 1.0 / 2.2), clamped > 0.0);
    return u32(clamp(round(gamma * 255.0), 0.0, 255.0));
}

@compute @workgroup_size(16, 16, 1)
fn cs_demosaic_and_peaking(@builtin(global_invocation_id) gid: vec3<u32>) {
    let ox = gid.x;
    let oy = gid.y;
    if (ox >= params.out_width || oy >= params.out_height) {
        return;
    }

    let x0 = ox * 2u;
    let y0 = oy * 2u;

    let rx = x0 + (params.r_pos & 1u);
    let ry = y0 + ((params.r_pos >> 1u) & 1u);
    let g1x = x0 + (params.g1_pos & 1u);
    let g1y = y0 + ((params.g1_pos >> 1u) & 1u);
    let g2x = x0 + (params.g2_pos & 1u);
    let g2y = y0 + ((params.g2_pos >> 1u) & 1u);
    let bx = x0 + (params.b_pos & 1u);
    let by = y0 + ((params.b_pos >> 1u) & 1u);

    let r_raw = read_raw(rx, ry);
    let g1_raw = read_raw(g1x, g1y);
    let g2_raw = read_raw(g2x, g2y);
    let b_raw = read_raw(bx, by);

    let black_g = 0.5 * (params.black_g1 + params.black_g2);
    let g_avg = 0.5 * f32(g1_raw + g2_raw);

    let r_lin = max(f32(r_raw) - params.black_r, 0.0) * params.scale_r;
    let g_lin = max(g_avg - black_g, 0.0) * params.scale_g;
    let b_lin = max(f32(b_raw) - params.black_b, 0.0) * params.scale_b;

    let r_u8 = linear_to_srgb_u8(r_lin);
    let g_u8 = linear_to_srgb_u8(g_lin);
    let b_u8 = linear_to_srgb_u8(b_lin);

    let grad_g1 = green_grad(g1x, g1y, g1_raw);
    let grad_g2 = green_grad(g2x, g2y, g2_raw);
    let max_grad = max(grad_g1, grad_g2);
    let a_u8 = min(255u, max_grad);

    out_rgba[oy * params.out_width + ox] = r_u8 | (g_u8 << 8u) | (b_u8 << 16u) | (a_u8 << 24u);

    if (max_grad >= params.peaking_threshold) {
        atomicAdd(&stats[0], 1u);
    }
    if (r_raw >= params.clip_threshold) {
        atomicAdd(&stats[1], 1u);
    }
    let g_clip_count = u32(g1_raw >= params.clip_threshold) + u32(g2_raw >= params.clip_threshold);
    if (g_clip_count > 0u) {
        atomicAdd(&stats[2], g_clip_count);
    }
    if (b_raw >= params.clip_threshold) {
        atomicAdd(&stats[3], 1u);
    }

    let roi_x_end = params.roi_x + params.roi_w;
    let roi_y_end = params.roi_y + params.roi_h;

    let g1_in_roi = (g1x >= 1u) && (g1x + 1u < params.width) && (g1y >= 1u) && (g1y + 1u < params.height)
        && (g1x >= params.roi_x) && (g1x < roi_x_end) && (g1y >= params.roi_y) && (g1y < roi_y_end);
    let g2_in_roi = (g2x >= 1u) && (g2x + 1u < params.width) && (g2y >= 1u) && (g2y + 1u < params.height)
        && (g2x >= params.roi_x) && (g2x < roi_x_end) && (g2y >= params.roi_y) && (g2y < roi_y_end);

    let roi_samples = u32(g1_in_roi) + u32(g2_in_roi);
    if (roi_samples > 0u) {
        atomicAdd(&stats[4], roi_samples);
        let roi_grad_sum = select(0u, grad_g1, g1_in_roi) + select(0u, grad_g2, g2_in_roi);
        if (roi_grad_sum > 0u) {
            atomicAdd(&stats[5], roi_grad_sum);
        }
        let roi_grad_max = max(select(0u, grad_g1, g1_in_roi), select(0u, grad_g2, g2_in_roi));
        if (roi_grad_max > 0u) {
            atomicMax(&stats[6], roi_grad_max);
        }
    }
}
