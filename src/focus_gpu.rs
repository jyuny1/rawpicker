use std::mem::size_of;
use std::path::PathBuf;
use std::sync::{mpsc, Arc};
use std::time::{Duration, Instant};

use crate::color::{cam_to_dst_rgb_matrix, ColorSpace};
use crate::focus::{
    finalize_gpu_order_g_analysis, fit_noise_for_external, gaussian_kernel_f64, grad_kernels_f64,
    AfBoxInput, BayerLayout, CropRect, FocusAnalysis, FocusParams, GpuCellAccum, MismatchResult,
    NoiseFitResult, Order, ReferenceStats,
};

const MIN_REQUIRED_BUFFER_BYTES: u64 = 128 * 1024 * 1024;
const KERNEL_BUF_CAP_FLOATS: usize = 1024;

#[derive(Debug, Clone, Copy)]
pub struct RawDevelopParams {
    pub cam_to_xyz_norm: [[f32; 4]; 3],
    pub xyz_to_cam: [[f32; 3]; 3],
    pub wb_coeffs: [f32; 4],
    pub black_bayer: [f64; 4],
    pub white_bayer: [f64; 4],
    pub crop_rect: Option<CropRect>,
    pub layout: BayerLayout,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum DevelopColorMode {
    Auto,
    CubeLut,
    Dcp,
    Linear,
}

impl DevelopColorMode {
    pub fn ui_label(self) -> &'static str {
        match self {
            Self::Auto => "Auto (LUT / DCP)",
            Self::CubeLut => "3D LUT",
            Self::Dcp => "DCP",
            Self::Linear => "Linear",
        }
    }
}

pub struct RawDevelopOutput {
    pub width: usize,
    pub height: usize,
    pub rgba: Vec<u8>,
    pub develop_ms: f64,
    pub active_mode: DevelopColorMode,
}

/// Perceptual tone sliders applied in the GPU develop pass (each in `-100.0..=100.0`).
#[derive(Debug, Clone, Copy, PartialEq, Default, serde::Serialize, serde::Deserialize)]
#[serde(default)]
pub struct ToneAdjustments {
    pub contrast: f32,
    pub highlights: f32,
    pub shadows: f32,
    pub whites: f32,
    pub blacks: f32,
}

impl ToneAdjustments {
    /// Returns `true` when all five sliders are effectively at their neutral `0.0` position.
    #[inline]
    pub fn is_default(self) -> bool {
        self.contrast.abs() <= 1e-4
            && self.highlights.abs() <= 1e-4
            && self.shadows.abs() <= 1e-4
            && self.whites.abs() <= 1e-4
            && self.blacks.abs() <= 1e-4
    }

    /// Replace non-finite values with `0.0` and clamp each field to `-100.0..=100.0`.
    pub fn clamped(self) -> Self {
        fn sanitize(v: f32) -> f32 {
            if v.is_finite() {
                v.clamp(-100.0, 100.0)
            } else {
                0.0
            }
        }
        Self {
            contrast: sanitize(self.contrast),
            highlights: sanitize(self.highlights),
            shadows: sanitize(self.shadows),
            whites: sanitize(self.whites),
            blacks: sanitize(self.blacks),
        }
    }

    /// True when every clamped field is effectively zero.
    pub fn is_identity(self) -> bool {
        let c = self.clamped();
        c.contrast.abs() < 1e-6
            && c.highlights.abs() < 1e-6
            && c.shadows.abs() < 1e-6
            && c.whites.abs() < 1e-6
            && c.blacks.abs() < 1e-6
    }
}

// Byte offsets (16-byte WGSL uniform groups, total = 320 bytes):
//   0: width, height, out_w, out_h (u32 x 4)
//  16: crop_x, crop_y, r_pos, g1_pos (u32 x 4)
//  32: g2_pos, b_pos, oetf_mode, show_clip (u32 x 4)
//  48: black_r, black_g1, black_g2, black_b (f32 x 4)
//  64: inv_range_r, inv_range_g, inv_range_b, exposure_scale (f32 x 4)
//  80: wb_r, wb_g, wb_b, clip_thresh (f32 x 4)
//  96: m0 (vec4<f32>)
// 112: m1 (vec4<f32>)
// 128: m2 (vec4<f32>)
// 144: use_dcp, look_h_divs, look_s_divs, look_v_divs (u32 x 4)
// 160: look_encoding, has_tone_curve, row_offset, strip_h (u32 x 4)
// 176: use_cube_lut, cube_size, dst_is_srgb, cube_shaper_inv_gamma (u32 x 3 + f32)
// 192: p0 (vec4<f32>)
// 208: p1 (vec4<f32>)
// 224: p2 (vec4<f32>)
// 240: s2d0 (vec4<f32>)
// 256: s2d1 (vec4<f32>)
// 272: s2d2 (vec4<f32>)
// 288: tone_contrast, tone_highlights, tone_shadows, tone_whites (f32 x 4)
// 304: tone_blacks, pad0, pad1, pad2 (f32 + 3 x u32 padding)
#[repr(C)]
#[derive(Copy, Clone, Debug, bytemuck::Pod, bytemuck::Zeroable)]
struct GpuDevelopParams {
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

    m0: [f32; 4],
    m1: [f32; 4],
    m2: [f32; 4],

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

    p0: [f32; 4],
    p1: [f32; 4],
    p2: [f32; 4],

    s2d0: [f32; 4],
    s2d1: [f32; 4],
    s2d2: [f32; 4],

    tone_contrast: f32,
    tone_highlights: f32,
    tone_shadows: f32,
    tone_whites: f32,

    tone_blacks: f32,
    tone_pad0: u32,
    tone_pad1: u32,
    tone_pad2: u32,
}

const _: () = assert!(size_of::<GpuDevelopParams>() == 320);

pub(crate) fn srgb_to_dst_matrix(dst: ColorSpace) -> [[f32; 3]; 3] {
    match dst {
        ColorSpace::Srgb => [[1.0, 0.0, 0.0], [0.0, 1.0, 0.0], [0.0, 0.0, 1.0]],
        ColorSpace::DisplayP3 => [
            [0.8224620, 0.1775380, 0.0],
            [0.0331942, 0.9668058, 0.0],
            [0.0170826, 0.0723974, 0.9105199],
        ],
        ColorSpace::AdobeRgb => [
            [0.7151256, 0.2848744, 0.0],
            [0.0, 1.0, 0.0],
            [0.0, 0.0411619, 0.9588381],
        ],
    }
}

#[derive(Debug, Clone, Copy, Default)]
pub struct FocusGpuTiming {
    pub upload_ms: f64,
    pub compute_ms: f64,
    pub readback_ms: f64,
    pub noise_fit_ms: f64,
    pub finalize_ms: f64,
}

#[repr(C)]
#[derive(Copy, Clone, Debug, bytemuck::Pod, bytemuck::Zeroable)]
struct GpuParams {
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
    nk_g2: f32,
}

#[repr(C)]
#[derive(Copy, Clone, Debug, Default, bytemuck::Pod, bytemuck::Zeroable)]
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
    _pad: u32,
}

const _: () = assert!(size_of::<GpuCellOut>() == 48);

fn device_type_rank(dt: wgpu::DeviceType) -> u8 {
    match dt {
        wgpu::DeviceType::DiscreteGpu => 0,
        wgpu::DeviceType::IntegratedGpu => 1,
        wgpu::DeviceType::VirtualGpu => 2,
        wgpu::DeviceType::Cpu => 3,
        wgpu::DeviceType::Other => 4,
    }
}

fn backend_rank(backend: wgpu::Backend) -> u8 {
    match backend {
        wgpu::Backend::Vulkan | wgpu::Backend::Metal | wgpu::Backend::Dx12 => 0,
        wgpu::Backend::BrowserWebGpu => 1,
        wgpu::Backend::Gl => 2,
        wgpu::Backend::Noop => 3,
    }
}

fn bgl_entry(binding: u32, ty: wgpu::BufferBindingType) -> wgpu::BindGroupLayoutEntry {
    wgpu::BindGroupLayoutEntry {
        binding,
        visibility: wgpu::ShaderStages::COMPUTE,
        ty: wgpu::BindingType::Buffer {
            ty,
            has_dynamic_offset: false,
            min_binding_size: None,
        },
        count: None,
    }
}

fn create_bgl_and_pipeline(
    device: &wgpu::Device,
    shader: &wgpu::ShaderModule,
    label: &str,
    entry_point: &str,
    entries: &[wgpu::BindGroupLayoutEntry],
) -> (wgpu::BindGroupLayout, wgpu::ComputePipeline) {
    let bgl = device.create_bind_group_layout(&wgpu::BindGroupLayoutDescriptor {
        label: Some(&format!("{label}_bgl")),
        entries,
    });
    let pipeline_layout = device.create_pipeline_layout(&wgpu::PipelineLayoutDescriptor {
        label: Some(&format!("{label}_layout")),
        bind_group_layouts: &[&bgl],
        push_constant_ranges: &[],
    });
    let pipeline = device.create_compute_pipeline(&wgpu::ComputePipelineDescriptor {
        label: Some(&format!("{label}_pipeline")),
        layout: Some(&pipeline_layout),
        module: shader,
        entry_point: Some(entry_point),
        compilation_options: Default::default(),
        cache: None,
    });
    (bgl, pipeline)
}

fn create_pipeline_with_bgl(
    device: &wgpu::Device,
    shader: &wgpu::ShaderModule,
    label: &str,
    entry_point: &str,
    bgl: &wgpu::BindGroupLayout,
) -> wgpu::ComputePipeline {
    let pipeline_layout = device.create_pipeline_layout(&wgpu::PipelineLayoutDescriptor {
        label: Some(&format!("{label}_layout")),
        bind_group_layouts: &[bgl],
        push_constant_ranges: &[],
    });
    device.create_compute_pipeline(&wgpu::ComputePipelineDescriptor {
        label: Some(&format!("{label}_pipeline")),
        layout: Some(&pipeline_layout),
        module: shader,
        entry_point: Some(entry_point),
        compilation_options: Default::default(),
        cache: None,
    })
}

fn read_mapped_buffer<T>(
    device: &wgpu::Device,
    staging: &wgpu::Buffer,
    f: impl FnOnce(&[u8]) -> T,
) -> Result<T, String> {
    let slice = staging.slice(..);
    let (tx, rx) = mpsc::channel();
    slice.map_async(wgpu::MapMode::Read, move |res| {
        let _ = tx.send(res);
    });
    device
        .poll(wgpu::PollType::wait_indefinitely())
        .map_err(|e| format!("wgpu device poll failed: {e}"))?;
    let map_res = rx
        .recv()
        .map_err(|e| format!("Failed to receive staging buffer map status: {e}"))?;
    map_res.map_err(|e| format!("Failed to map staging buffer: {e:?}"))?;

    let result = {
        let view = slice.get_mapped_range();
        f(&view)
    };
    staging.unmap();
    Ok(result)
}

/// Non-blocking staging buffer readback for shared `eframe` GPU devices.
/// Strictly uses `PollType::Poll` (never `PollType::Wait`) so UI rendering on the shared
/// device is never blocked while waiting for compute readbacks.
fn read_mapped_buffer_nonblocking<T>(
    device: &wgpu::Device,
    staging: &wgpu::Buffer,
    f: impl FnOnce(&[u8]) -> T,
) -> Result<T, String> {
    let slice = staging.slice(..);
    let (tx, rx) = mpsc::channel();
    slice.map_async(wgpu::MapMode::Read, move |res| {
        let _ = tx.send(res);
    });
    let deadline = Instant::now() + Duration::from_secs(30);
    let map_res = loop {
        let _ = device.poll(wgpu::PollType::Poll);
        match rx.recv_timeout(Duration::from_millis(1)) {
            Ok(res) => break res,
            Err(mpsc::RecvTimeoutError::Timeout) => {
                if Instant::now() >= deadline {
                    return Err("Timed out waiting for shared GPU staging buffer map".to_string());
                }
            }
            Err(mpsc::RecvTimeoutError::Disconnected) => {
                return Err(
                    "Failed to receive staging buffer map status: channel disconnected".to_string(),
                );
            }
        }
    };
    map_res.map_err(|e| format!("Failed to map staging buffer: {e:?}"))?;

    let result = {
        let view = slice.get_mapped_range();
        f(&view)
    };
    staging.unmap();
    Ok(result)
}

const PREPROCESS_BL_WGSL: &str = r#"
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
    nk_g2: f32,
};

@group(0) @binding(0) var<uniform> params: Params;
@group(0) @binding(2) var<storage, read> raw_packed: array<u32>;
@group(0) @binding(3) var<storage, read_write> buf_h_lin: array<f32>;
@group(0) @binding(4) var<storage, read_write> buf_b0: array<f32>;
@group(0) @binding(5) var<storage, read_write> buf_b1: array<f32>;
@group(0) @binding(7) var<storage, read_write> buf_flags: array<u32>;
@group(0) @binding(11) var<uniform> bl_thresholds: vec4<u32>;

const FLAG_CLIP_RAW: u32 = 1u;

fn read_raw_bl(x: u32, y: u32) -> u32 {
    let idx = y * params.width + x;
    let word = raw_packed[idx >> 1u];
    let shift = (idx & 1u) * 16u;
    var v = (word >> shift) & 0xFFFFu;
    let q = ((y & 1u) << 1u) | (x & 1u);
    let t = bl_thresholds[q];
    if (t > 0u && v <= t) {
        v = min(v + 1u, 65535u);
    }
    return v;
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
    let raw = f32(read_raw_bl(ux, uy));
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
fn cs_preprocess_bl(@builtin(global_invocation_id) gid: vec3<u32>) {
    let hx = gid.x;
    let hy = gid.y;
    if (hx >= params.half_w || hy >= params.half_h) {
        return;
    }

    let x0 = hx * 2u;
    let y0 = hy * 2u;
    let idx = hy * params.half_w + hx;

    let s00 = f32(read_raw_bl(x0, y0));
    let s01 = f32(read_raw_bl(x0 + 1u, y0));
    let s10 = f32(read_raw_bl(x0, y0 + 1u));
    let s11 = f32(read_raw_bl(x0 + 1u, y0 + 1u));

    let clipped = (s00 >= params.post_thresh_00)
        || (s01 >= params.post_thresh_01)
        || (s10 >= params.post_thresh_10)
        || (s11 >= params.post_thresh_11);
    buf_flags[idx] = select(0u, FLAG_CLIP_RAW, clipped);

    let g1 = f32(read_raw_bl(x0 + params.g1x, y0 + params.g1y)) - params.black_g1;
    let g2 = (f32(read_raw_bl(x0 + params.g2x, y0 + params.g2y)) - params.black_g2) * params.g2_scale;
    let hl = 0.5 * (g1 + g2);
    buf_h_lin[idx] = hl;

    let inner = max(params.a_half * hl + params.anscombe_offset, 0.0);
    buf_b1[idx] = params.inv_a_half_x2 * sqrt(inner);

    let e_g1 = b0_g_site(x0 + params.g1x, y0 + params.g1y);
    let e_g2 = b0_g_site(x0 + params.g2x, y0 + params.g2y);
    buf_b0[idx] = 0.5 * (e_g1 + e_g2);
}
"#;

/// Cache key identifying a resident RAW image slot in GPU VRAM.
#[derive(Debug, Clone, PartialEq, Eq, Hash)]
pub struct RawSlotKey {
    pub path: PathBuf,
    pub black_level_fix: bool,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum SlotAction {
    Reuse(usize),
    PushNew,
    Evict(usize),
}

fn choose_raw_slot_action(
    slots: &[(Option<&RawSlotKey>, u64)],
    max_slots: usize,
    target_key: Option<&RawSlotKey>,
    pinned_key: Option<&RawSlotKey>,
) -> SlotAction {
    if let Some(target) = target_key {
        if let Some(idx) = slots.iter().position(|(k, _)| *k == Some(target)) {
            return SlotAction::Reuse(idx);
        }
    } else if let Some(idx) = slots.iter().position(|(k, _)| k.is_none()) {
        return SlotAction::Reuse(idx);
    }

    if slots.len() < max_slots {
        return SlotAction::PushNew;
    }

    if let Some((idx, _)) = slots
        .iter()
        .enumerate()
        .filter(|(_, (k, _))| pinned_key.is_none() || *k != pinned_key)
        .min_by_key(|(_, (_, seq))| *seq)
    {
        return SlotAction::Evict(idx);
    }

    let idx = slots
        .iter()
        .enumerate()
        .min_by_key(|(_, (_, seq))| *seq)
        .map(|(i, _)| i)
        .unwrap_or(0);
    SlotAction::Evict(idx)
}

struct ResidentRawSlot {
    key: Option<RawSlotKey>,
    width: usize,
    height: usize,
    raw_byte_size: u64,
    raw_buf: wgpu::Buffer,
    develop_params: Option<RawDevelopParams>,
    last_used_seq: u64,
    bg_develop_raw: Option<(u64, wgpu::BindGroup)>,
}

struct DevelopScratch {
    dev_rgba_byte_size: u64,
    buf_dev_rgba: wgpu::Buffer,
    buf_dev_readback: wgpu::Buffer,
}

struct FocusScratch {
    width: usize,
    height: usize,
    grid_w: usize,
    grid_h: usize,
    buf_h_lin: wgpu::Buffer,
    buf_b0: wgpu::Buffer,
    buf_b1: wgpu::Buffer,
    buf_flags: wgpu::Buffer,
    cells_out_buf: wgpu::Buffer,
    cells_staging_buf: wgpu::Buffer,
    bg_dilate_clip: wgpu::BindGroup,
    bg_gate_conv_x: wgpu::BindGroup,
    bg_gate_conv_y_edge: wgpu::BindGroup,
    bg_dilate_edge: wgpu::BindGroup,
    bg_b12_conv_x: wgpu::BindGroup,
    bg_b12_conv_y: wgpu::BindGroup,
    bg_cell_reduce: wgpu::BindGroup,
}

pub struct FocusGpuEngine {
    device: wgpu::Device,
    queue: wgpu::Queue,
    is_shared_device: bool,
    adapter_name: String,
    adapter_backend: wgpu::Backend,
    adapter_device_type: wgpu::DeviceType,
    max_buffer_size: u64,
    max_storage_buffer_binding_size: u64,

    params_buf: wgpu::Buffer,
    bl_thresholds_buf: wgpu::Buffer,
    dev_params_buf: wgpu::Buffer,
    kernels_buf: wgpu::Buffer,
    buf_look_table: wgpu::Buffer,
    look_table_cap_floats: usize,
    buf_tone_curve: wgpu::Buffer,
    tone_curve_is_identity: bool,
    dcp_profile: Option<Arc<crate::dcp::DcpProfile>>,
    buf_cube_lut: wgpu::Buffer,
    cube_lut_cap_floats: usize,
    cube_lut: Option<Arc<crate::cube_lut::CubeLut>>,

    bgl_preprocess: wgpu::BindGroupLayout,
    bgl_preprocess_bl: wgpu::BindGroupLayout,
    bgl_dilate_clip: wgpu::BindGroupLayout,
    bgl_gate_conv_x: wgpu::BindGroupLayout,
    bgl_gate_conv_y_edge: wgpu::BindGroupLayout,
    bgl_dilate_edge: wgpu::BindGroupLayout,
    bgl_b12_conv_x: wgpu::BindGroupLayout,
    bgl_b12_conv_y: wgpu::BindGroupLayout,
    bgl_cell_reduce: wgpu::BindGroupLayout,
    bgl_develop_raw: wgpu::BindGroupLayout,

    pipe_preprocess: wgpu::ComputePipeline,
    pipe_preprocess_bl: wgpu::ComputePipeline,
    pipe_dilate_clip_x: wgpu::ComputePipeline,
    pipe_dilate_clip_y: wgpu::ComputePipeline,
    pipe_gate_conv_x: wgpu::ComputePipeline,
    pipe_gate_conv_y_edge: wgpu::ComputePipeline,
    pipe_dilate_edge_x: wgpu::ComputePipeline,
    pipe_dilate_edge_y: wgpu::ComputePipeline,
    pipe_b12_conv_x: wgpu::ComputePipeline,
    pipe_b12_conv_y: wgpu::ComputePipeline,
    pipe_cell_reduce: wgpu::ComputePipeline,
    pipe_develop_raw: wgpu::ComputePipeline,

    raw_slots: Vec<ResidentRawSlot>,
    max_raw_slots: usize,
    active_slot_idx: Option<usize>,
    pinned_key: Option<RawSlotKey>,
    slot_use_seq: u64,
    dev_scratch: Option<DevelopScratch>,
    dev_bindings_gen: u64,
    focus_scratch: Option<FocusScratch>,
}

impl FocusGpuEngine {
    pub fn new() -> Result<Self, String> {
        let instance = wgpu::Instance::new(&wgpu::InstanceDescriptor {
            backends: wgpu::Backends::all(),
            ..Default::default()
        });

        let adapters = instance.enumerate_adapters(wgpu::Backends::all());
        if adapters.is_empty() {
            return Err("No wgpu adapters found".to_string());
        }

        let mut ranked: Vec<(usize, (u8, u8))> = adapters
            .iter()
            .enumerate()
            .map(|(idx, a)| {
                let info = a.get_info();
                (
                    idx,
                    (
                        device_type_rank(info.device_type),
                        backend_rank(info.backend),
                    ),
                )
            })
            .collect();
        ranked.sort_by_key(|&(_, key)| key);

        let mut chosen = None;
        let mut limit_errors = Vec::new();
        for &(idx, _) in &ranked {
            let adapter = &adapters[idx];
            let info = adapter.get_info();
            let limits = adapter.limits();
            let max_buf = limits.max_buffer_size;
            let max_bind = limits.max_storage_buffer_binding_size as u64;
            if max_buf >= MIN_REQUIRED_BUFFER_BYTES
                && max_bind >= MIN_REQUIRED_BUFFER_BYTES
                && limits.max_storage_buffers_per_shader_stage >= 7
            {
                chosen = Some((adapter, info, limits));
                break;
            }
            limit_errors.push(format!(
                "{} ({:?}): max_buffer_size={}, max_storage_buffer_binding_size={}, max_storage_buffers={}",
                info.name, info.backend, max_buf, max_bind, limits.max_storage_buffers_per_shader_stage
            ));
        }

        let (adapter, adapter_info, adapter_limits) = chosen.ok_or_else(|| {
            format!(
                "No wgpu adapter meets 128 MB buffer limits ({})",
                limit_errors.join("; ")
            )
        })?;

        let mut required_limits = wgpu::Limits::default();
        required_limits.max_buffer_size = adapter_limits.max_buffer_size;
        required_limits.max_storage_buffer_binding_size =
            adapter_limits.max_storage_buffer_binding_size;

        let (device, queue) =
            pollster::block_on(adapter.request_device(&wgpu::DeviceDescriptor {
                label: Some("rawpicker-focus-gpu-device"),
                required_features: wgpu::Features::empty(),
                required_limits,
                experimental_features: wgpu::ExperimentalFeatures::disabled(),
                memory_hints: wgpu::MemoryHints::Performance,
                trace: wgpu::Trace::Off,
            }))
            .map_err(|e| format!("Failed to request wgpu device: {e}"))?;

        let device_limits = device.limits();
        Self::init_with_device(device, queue, adapter_info, device_limits, false)
    }

    /// Creates a `FocusGpuEngine` sharing `eframe`'s `wgpu::Device` and `wgpu::Queue`.
    /// All staging readbacks on a shared engine strictly use non-blocking `PollType::Poll`.
    pub fn from_shared(
        device: wgpu::Device,
        queue: wgpu::Queue,
        adapter: &wgpu::Adapter,
    ) -> Result<Self, String> {
        let adapter_info = adapter.get_info();
        let device_limits = device.limits();
        if device_limits.max_buffer_size < MIN_REQUIRED_BUFFER_BYTES
            || (device_limits.max_storage_buffer_binding_size as u64) < MIN_REQUIRED_BUFFER_BYTES
        {
            return Err(format!(
                "Shared wgpu device {} ({:?}) does not meet 128 MB buffer limits (max_buffer_size={}, max_storage_buffer_binding_size={})",
                adapter_info.name,
                adapter_info.backend,
                device_limits.max_buffer_size,
                device_limits.max_storage_buffer_binding_size
            ));
        }
        Self::init_with_device(device, queue, adapter_info, device_limits, true)
    }

    fn init_with_device(
        device: wgpu::Device,
        queue: wgpu::Queue,
        adapter_info: wgpu::AdapterInfo,
        adapter_limits: wgpu::Limits,
        is_shared_device: bool,
    ) -> Result<Self, String> {
        if adapter_limits.max_storage_buffers_per_shader_stage < 7 {
            return Err(format!(
                "wgpu device {} ({:?}) supports only {} storage buffers per shader stage (need >= 7)",
                adapter_info.name,
                adapter_info.backend,
                adapter_limits.max_storage_buffers_per_shader_stage
            ));
        }
        let shader = device.create_shader_module(wgpu::ShaderModuleDescriptor {
            label: Some("focus_v12_shader"),
            source: wgpu::ShaderSource::Wgsl(include_str!("focus_v12.wgsl").into()),
        });
        let shader_bl = device.create_shader_module(wgpu::ShaderModuleDescriptor {
            label: Some("focus_preprocess_bl_shader"),
            source: wgpu::ShaderSource::Wgsl(PREPROCESS_BL_WGSL.into()),
        });

        let ty_u = wgpu::BufferBindingType::Uniform;
        let ty_ro = wgpu::BufferBindingType::Storage { read_only: true };
        let ty_rw = wgpu::BufferBindingType::Storage { read_only: false };

        let (bgl_preprocess, pipe_preprocess) = create_bgl_and_pipeline(
            &device,
            &shader,
            "preprocess",
            "cs_preprocess",
            &[
                bgl_entry(0, ty_u),
                bgl_entry(2, ty_ro),
                bgl_entry(3, ty_rw),
                bgl_entry(4, ty_rw),
                bgl_entry(5, ty_rw),
                bgl_entry(7, ty_rw),
            ],
        );

        let (bgl_preprocess_bl, pipe_preprocess_bl) = create_bgl_and_pipeline(
            &device,
            &shader_bl,
            "preprocess_bl",
            "cs_preprocess_bl",
            &[
                bgl_entry(0, ty_u),
                bgl_entry(2, ty_ro),
                bgl_entry(3, ty_rw),
                bgl_entry(4, ty_rw),
                bgl_entry(5, ty_rw),
                bgl_entry(7, ty_rw),
                bgl_entry(11, ty_u),
            ],
        );

        let (bgl_dilate_clip, pipe_dilate_clip_x) = create_bgl_and_pipeline(
            &device,
            &shader,
            "dilate_clip_x",
            "cs_dilate_clip_x",
            &[bgl_entry(0, ty_u), bgl_entry(6, ty_rw), bgl_entry(7, ty_rw)],
        );
        let pipe_dilate_clip_y = create_pipeline_with_bgl(
            &device,
            &shader,
            "dilate_clip_y",
            "cs_dilate_clip_y",
            &bgl_dilate_clip,
        );

        let (bgl_gate_conv_x, pipe_gate_conv_x) = create_bgl_and_pipeline(
            &device,
            &shader,
            "gate_conv_x",
            "cs_gate_conv_x",
            &[
                bgl_entry(0, ty_u),
                bgl_entry(1, ty_ro),
                bgl_entry(5, ty_rw),
                bgl_entry(8, ty_rw),
            ],
        );

        let (bgl_gate_conv_y_edge, pipe_gate_conv_y_edge) = create_bgl_and_pipeline(
            &device,
            &shader,
            "gate_conv_y_edge",
            "cs_gate_conv_y_edge",
            &[
                bgl_entry(0, ty_u),
                bgl_entry(1, ty_ro),
                bgl_entry(7, ty_rw),
                bgl_entry(8, ty_rw),
            ],
        );

        let (bgl_dilate_edge, pipe_dilate_edge_x) = create_bgl_and_pipeline(
            &device,
            &shader,
            "dilate_edge_x",
            "cs_dilate_edge_x",
            &[bgl_entry(0, ty_u), bgl_entry(7, ty_rw), bgl_entry(8, ty_rw)],
        );
        let pipe_dilate_edge_y = create_pipeline_with_bgl(
            &device,
            &shader,
            "dilate_edge_y",
            "cs_dilate_edge_y",
            &bgl_dilate_edge,
        );

        let (bgl_b12_conv_x, pipe_b12_conv_x) = create_bgl_and_pipeline(
            &device,
            &shader,
            "b12_conv_x",
            "cs_b12_conv_x",
            &[
                bgl_entry(0, ty_u),
                bgl_entry(1, ty_ro),
                bgl_entry(3, ty_rw),
                bgl_entry(8, ty_rw),
                bgl_entry(9, ty_rw),
                bgl_entry(12, ty_rw),
                bgl_entry(13, ty_rw),
            ],
        );

        let (bgl_b12_conv_y, pipe_b12_conv_y) = create_bgl_and_pipeline(
            &device,
            &shader,
            "b12_conv_y",
            "cs_b12_conv_y",
            &[
                bgl_entry(0, ty_u),
                bgl_entry(1, ty_ro),
                bgl_entry(5, ty_rw),
                bgl_entry(6, ty_rw),
                bgl_entry(8, ty_rw),
                bgl_entry(9, ty_rw),
                bgl_entry(12, ty_rw),
                bgl_entry(13, ty_rw),
            ],
        );

        let (bgl_cell_reduce, pipe_cell_reduce) = create_bgl_and_pipeline(
            &device,
            &shader,
            "cell_reduce",
            "cs_cell_reduce",
            &[
                bgl_entry(0, ty_u),
                bgl_entry(3, ty_rw),
                bgl_entry(4, ty_rw),
                bgl_entry(5, ty_rw),
                bgl_entry(6, ty_rw),
                bgl_entry(7, ty_rw),
                bgl_entry(10, ty_rw),
            ],
        );

        let (bgl_develop_raw, pipe_develop_raw) = create_bgl_and_pipeline(
            &device,
            &shader,
            "develop_raw",
            "cs_develop_raw",
            &[
                bgl_entry(0, ty_u),
                bgl_entry(1, ty_ro),
                bgl_entry(2, ty_rw),
                bgl_entry(3, ty_ro),
                bgl_entry(4, ty_ro),
                bgl_entry(5, ty_ro),
            ],
        );

        let params_buf = device.create_buffer(&wgpu::BufferDescriptor {
            label: Some("focus_params_uniform"),
            size: size_of::<GpuParams>() as u64,
            usage: wgpu::BufferUsages::UNIFORM | wgpu::BufferUsages::COPY_DST,
            mapped_at_creation: false,
        });

        let dev_params_buf = device.create_buffer(&wgpu::BufferDescriptor {
            label: Some("develop_params_uniform"),
            size: size_of::<GpuDevelopParams>() as u64,
            usage: wgpu::BufferUsages::UNIFORM | wgpu::BufferUsages::COPY_DST,
            mapped_at_creation: false,
        });

        let kernels_buf = device.create_buffer(&wgpu::BufferDescriptor {
            label: Some("focus_kernels_storage"),
            size: (KERNEL_BUF_CAP_FLOATS * size_of::<f32>()) as u64,
            usage: wgpu::BufferUsages::STORAGE | wgpu::BufferUsages::COPY_DST,
            mapped_at_creation: false,
        });

        let look_table_cap_floats = 4usize;
        let buf_look_table = device.create_buffer(&wgpu::BufferDescriptor {
            label: Some("dcp_look_table_storage"),
            size: (look_table_cap_floats * size_of::<f32>()) as u64,
            usage: wgpu::BufferUsages::STORAGE | wgpu::BufferUsages::COPY_DST,
            mapped_at_creation: false,
        });
        let dummy_look = [0.0f32; 4];
        queue.write_buffer(&buf_look_table, 0, bytemuck::cast_slice(&dummy_look));

        const TONE_CURVE_LEN: usize = 1024;
        let buf_tone_curve = device.create_buffer(&wgpu::BufferDescriptor {
            label: Some("dcp_tone_curve_storage"),
            size: (TONE_CURVE_LEN * size_of::<f32>()) as u64,
            usage: wgpu::BufferUsages::STORAGE | wgpu::BufferUsages::COPY_DST,
            mapped_at_creation: false,
        });
        let identity_tc: Vec<f32> = (0..TONE_CURVE_LEN)
            .map(|i| i as f32 / (TONE_CURVE_LEN - 1) as f32)
            .collect();
        queue.write_buffer(&buf_tone_curve, 0, bytemuck::cast_slice(&identity_tc));

        let cube_lut_cap_floats = 32usize;
        let buf_cube_lut = device.create_buffer(&wgpu::BufferDescriptor {
            label: Some("cube_lut_storage"),
            size: (cube_lut_cap_floats * size_of::<f32>()) as u64,
            usage: wgpu::BufferUsages::STORAGE | wgpu::BufferUsages::COPY_DST,
            mapped_at_creation: false,
        });
        let dummy_cube = [0.0f32; 32];
        queue.write_buffer(&buf_cube_lut, 0, bytemuck::cast_slice(&dummy_cube));

        let bl_thresholds_buf = device.create_buffer(&wgpu::BufferDescriptor {
            label: Some("focus_bl_thresholds_uniform"),
            size: size_of::<[u32; 4]>() as u64,
            usage: wgpu::BufferUsages::UNIFORM | wgpu::BufferUsages::COPY_DST,
            mapped_at_creation: false,
        });
        queue.write_buffer(&bl_thresholds_buf, 0, bytemuck::bytes_of(&[0u32; 4]));

        let max_raw_slots = match adapter_info.device_type {
            wgpu::DeviceType::DiscreteGpu => 3,
            _ => 2,
        };

        Ok(Self {
            device,
            queue,
            is_shared_device,
            adapter_name: adapter_info.name,
            adapter_backend: adapter_info.backend,
            adapter_device_type: adapter_info.device_type,
            max_buffer_size: adapter_limits.max_buffer_size,
            max_storage_buffer_binding_size: adapter_limits.max_storage_buffer_binding_size as u64,
            params_buf,
            bl_thresholds_buf,
            dev_params_buf,
            kernels_buf,
            buf_look_table,
            look_table_cap_floats,
            buf_tone_curve,
            tone_curve_is_identity: true,
            dcp_profile: None,
            buf_cube_lut,
            cube_lut_cap_floats,
            cube_lut: None,
            bgl_preprocess,
            bgl_preprocess_bl,
            bgl_dilate_clip,
            bgl_gate_conv_x,
            bgl_gate_conv_y_edge,
            bgl_dilate_edge,
            bgl_b12_conv_x,
            bgl_b12_conv_y,
            bgl_cell_reduce,
            bgl_develop_raw,
            pipe_preprocess,
            pipe_preprocess_bl,
            pipe_dilate_clip_x,
            pipe_dilate_clip_y,
            pipe_gate_conv_x,
            pipe_gate_conv_y_edge,
            pipe_dilate_edge_x,
            pipe_dilate_edge_y,
            pipe_b12_conv_x,
            pipe_b12_conv_y,
            pipe_cell_reduce,
            pipe_develop_raw,
            raw_slots: Vec::with_capacity(max_raw_slots),
            max_raw_slots,
            active_slot_idx: None,
            pinned_key: None,
            slot_use_seq: 0,
            dev_scratch: None,
            dev_bindings_gen: 1,
            focus_scratch: None,
        })
    }

    pub fn is_shared_device(&self) -> bool {
        self.is_shared_device
    }

    fn read_staging_buffer<T>(
        &self,
        staging: &wgpu::Buffer,
        f: impl FnOnce(&[u8]) -> T,
    ) -> Result<T, String> {
        if self.is_shared_device {
            read_mapped_buffer_nonblocking(&self.device, staging, f)
        } else {
            read_mapped_buffer(&self.device, staging, f)
        }
    }

    pub fn adapter_info(&self) -> String {
        format!(
            "{} ({:?}, {:?})",
            self.adapter_name, self.adapter_backend, self.adapter_device_type
        )
    }

    pub fn max_raw_slots(&self) -> usize {
        self.max_raw_slots
    }

    pub fn pin_raw_key(&mut self, key: Option<RawSlotKey>) {
        self.pinned_key = key;
    }

    pub fn has_cached_raw(&self, key: &RawSlotKey) -> bool {
        self.raw_slots
            .iter()
            .any(|slot| slot.key.as_ref() == Some(key))
    }

    pub fn select_cached_raw(&mut self, key: &RawSlotKey) -> bool {
        let Some(idx) = self
            .raw_slots
            .iter()
            .position(|slot| slot.key.as_ref() == Some(key))
        else {
            return false;
        };
        let seq = self.next_use_seq();
        self.raw_slots[idx].last_used_seq = seq;
        self.active_slot_idx = Some(idx);
        true
    }

    fn next_use_seq(&mut self) -> u64 {
        self.slot_use_seq = self.slot_use_seq.saturating_add(1);
        self.slot_use_seq
    }

    fn check_buffer_limits(&self, needed_bytes: u64) -> Result<(), String> {
        if needed_bytes > self.max_buffer_size {
            return Err(format!(
                "Buffer size {needed_bytes} bytes exceeds adapter max_buffer_size {}",
                self.max_buffer_size
            ));
        }
        if needed_bytes > self.max_storage_buffer_binding_size {
            return Err(format!(
                "Buffer size {needed_bytes} bytes exceeds adapter max_storage_buffer_binding_size {}",
                self.max_storage_buffer_binding_size
            ));
        }
        Ok(())
    }

    fn ensure_dev_scratch(&mut self, width: usize, height: usize) -> Result<(), String> {
        let pixel_count = width
            .checked_mul(height)
            .ok_or_else(|| "Image dimensions overflow pixel count".to_string())?;
        let dev_limit_bytes = (self
            .max_storage_buffer_binding_size
            .min(self.max_buffer_size)
            .min(MIN_REQUIRED_BUFFER_BYTES))
            & !3u64;
        let full_rgba_bytes = (pixel_count as u64)
            .checked_mul(4)
            .ok_or_else(|| "Full RGBA output size overflow".to_string())?;
        let needed_bytes = full_rgba_bytes.min(dev_limit_bytes).max(4);

        if let Some(ref dev) = self.dev_scratch {
            if dev.dev_rgba_byte_size >= needed_bytes {
                return Ok(());
            }
        }

        // Drop old develop buffers first so VRAM can be reclaimed before growing.
        self.dev_scratch = None;

        let buf_dev_rgba = self.device.create_buffer(&wgpu::BufferDescriptor {
            label: Some("develop_raw_rgba"),
            size: needed_bytes,
            usage: wgpu::BufferUsages::STORAGE | wgpu::BufferUsages::COPY_SRC,
            mapped_at_creation: false,
        });
        let buf_dev_readback = self.device.create_buffer(&wgpu::BufferDescriptor {
            label: Some("develop_raw_readback"),
            size: needed_bytes,
            usage: wgpu::BufferUsages::MAP_READ | wgpu::BufferUsages::COPY_DST,
            mapped_at_creation: false,
        });

        self.dev_scratch = Some(DevelopScratch {
            dev_rgba_byte_size: needed_bytes,
            buf_dev_rgba,
            buf_dev_readback,
        });
        self.dev_bindings_gen = self.dev_bindings_gen.wrapping_add(1);
        Ok(())
    }

    fn ensure_focus_scratch(
        &mut self,
        width: usize,
        height: usize,
        grid_w: usize,
        grid_h: usize,
    ) -> Result<(), String> {
        if let Some(ref s) = self.focus_scratch {
            if s.width == width && s.height == height && s.grid_w == grid_w && s.grid_h == grid_h {
                return Ok(());
            }
        }

        let half_w = width / 2;
        let half_h = height / 2;
        let n_hr = half_w
            .checked_mul(half_h)
            .ok_or_else(|| "Half-res image dimensions overflow".to_string())?;
        let hr_byte_size = (n_hr
            .checked_mul(size_of::<u32>())
            .ok_or_else(|| "Half-res buffer byte size overflow".to_string())?
            as u64)
            .max(4);

        let n_cells = grid_w
            .checked_mul(grid_h)
            .ok_or_else(|| "Focus grid dimensions overflow".to_string())?;
        let cells_byte_size = (n_cells
            .checked_mul(size_of::<GpuCellOut>())
            .ok_or_else(|| "Focus cell buffer byte size overflow".to_string())?
            as u64)
            .max(size_of::<GpuCellOut>() as u64);

        self.check_buffer_limits(hr_byte_size.max(cells_byte_size))?;

        // Drop old focus scratch first so VRAM can be reclaimed before allocating new buffers.
        self.focus_scratch = None;

        let make_hr = |label: &str| {
            self.device.create_buffer(&wgpu::BufferDescriptor {
                label: Some(label),
                size: hr_byte_size,
                usage: wgpu::BufferUsages::STORAGE,
                mapped_at_creation: false,
            })
        };

        let buf_h_lin = make_hr("focus_h_lin");
        let buf_b0 = make_hr("focus_b0");
        let buf_b1 = make_hr("focus_b1");
        let buf_b2 = make_hr("focus_b2");
        let buf_flags = make_hr("focus_flags");
        let buf_tmp1 = make_hr("focus_tmp1");
        let buf_tmp2 = make_hr("focus_tmp2");
        let buf_tmp3 = make_hr("focus_tmp3");
        let buf_tmp4 = make_hr("focus_tmp4");

        let cells_out_buf = self.device.create_buffer(&wgpu::BufferDescriptor {
            label: Some("focus_cells_out"),
            size: cells_byte_size,
            usage: wgpu::BufferUsages::STORAGE | wgpu::BufferUsages::COPY_SRC,
            mapped_at_creation: false,
        });
        let cells_staging_buf = self.device.create_buffer(&wgpu::BufferDescriptor {
            label: Some("focus_cells_staging"),
            size: cells_byte_size,
            usage: wgpu::BufferUsages::MAP_READ | wgpu::BufferUsages::COPY_DST,
            mapped_at_creation: false,
        });

        let bg_dilate_clip = self.device.create_bind_group(&wgpu::BindGroupDescriptor {
            label: Some("bg_dilate_clip"),
            layout: &self.bgl_dilate_clip,
            entries: &[
                wgpu::BindGroupEntry {
                    binding: 0,
                    resource: self.params_buf.as_entire_binding(),
                },
                wgpu::BindGroupEntry {
                    binding: 6,
                    resource: buf_b2.as_entire_binding(),
                },
                wgpu::BindGroupEntry {
                    binding: 7,
                    resource: buf_flags.as_entire_binding(),
                },
            ],
        });

        let bg_gate_conv_x = self.device.create_bind_group(&wgpu::BindGroupDescriptor {
            label: Some("bg_gate_conv_x"),
            layout: &self.bgl_gate_conv_x,
            entries: &[
                wgpu::BindGroupEntry {
                    binding: 0,
                    resource: self.params_buf.as_entire_binding(),
                },
                wgpu::BindGroupEntry {
                    binding: 1,
                    resource: self.kernels_buf.as_entire_binding(),
                },
                wgpu::BindGroupEntry {
                    binding: 5,
                    resource: buf_b1.as_entire_binding(),
                },
                wgpu::BindGroupEntry {
                    binding: 8,
                    resource: buf_tmp1.as_entire_binding(),
                },
            ],
        });

        let bg_gate_conv_y_edge = self.device.create_bind_group(&wgpu::BindGroupDescriptor {
            label: Some("bg_gate_conv_y_edge"),
            layout: &self.bgl_gate_conv_y_edge,
            entries: &[
                wgpu::BindGroupEntry {
                    binding: 0,
                    resource: self.params_buf.as_entire_binding(),
                },
                wgpu::BindGroupEntry {
                    binding: 1,
                    resource: self.kernels_buf.as_entire_binding(),
                },
                wgpu::BindGroupEntry {
                    binding: 7,
                    resource: buf_flags.as_entire_binding(),
                },
                wgpu::BindGroupEntry {
                    binding: 8,
                    resource: buf_tmp1.as_entire_binding(),
                },
            ],
        });

        let bg_dilate_edge = self.device.create_bind_group(&wgpu::BindGroupDescriptor {
            label: Some("bg_dilate_edge"),
            layout: &self.bgl_dilate_edge,
            entries: &[
                wgpu::BindGroupEntry {
                    binding: 0,
                    resource: self.params_buf.as_entire_binding(),
                },
                wgpu::BindGroupEntry {
                    binding: 7,
                    resource: buf_flags.as_entire_binding(),
                },
                wgpu::BindGroupEntry {
                    binding: 8,
                    resource: buf_tmp1.as_entire_binding(),
                },
            ],
        });

        let bg_b12_conv_x = self.device.create_bind_group(&wgpu::BindGroupDescriptor {
            label: Some("bg_b12_conv_x"),
            layout: &self.bgl_b12_conv_x,
            entries: &[
                wgpu::BindGroupEntry {
                    binding: 0,
                    resource: self.params_buf.as_entire_binding(),
                },
                wgpu::BindGroupEntry {
                    binding: 1,
                    resource: self.kernels_buf.as_entire_binding(),
                },
                wgpu::BindGroupEntry {
                    binding: 3,
                    resource: buf_h_lin.as_entire_binding(),
                },
                wgpu::BindGroupEntry {
                    binding: 8,
                    resource: buf_tmp1.as_entire_binding(),
                },
                wgpu::BindGroupEntry {
                    binding: 9,
                    resource: buf_tmp2.as_entire_binding(),
                },
                wgpu::BindGroupEntry {
                    binding: 12,
                    resource: buf_tmp3.as_entire_binding(),
                },
                wgpu::BindGroupEntry {
                    binding: 13,
                    resource: buf_tmp4.as_entire_binding(),
                },
            ],
        });

        let bg_b12_conv_y = self.device.create_bind_group(&wgpu::BindGroupDescriptor {
            label: Some("bg_b12_conv_y"),
            layout: &self.bgl_b12_conv_y,
            entries: &[
                wgpu::BindGroupEntry {
                    binding: 0,
                    resource: self.params_buf.as_entire_binding(),
                },
                wgpu::BindGroupEntry {
                    binding: 1,
                    resource: self.kernels_buf.as_entire_binding(),
                },
                wgpu::BindGroupEntry {
                    binding: 5,
                    resource: buf_b1.as_entire_binding(),
                },
                wgpu::BindGroupEntry {
                    binding: 6,
                    resource: buf_b2.as_entire_binding(),
                },
                wgpu::BindGroupEntry {
                    binding: 8,
                    resource: buf_tmp1.as_entire_binding(),
                },
                wgpu::BindGroupEntry {
                    binding: 9,
                    resource: buf_tmp2.as_entire_binding(),
                },
                wgpu::BindGroupEntry {
                    binding: 12,
                    resource: buf_tmp3.as_entire_binding(),
                },
                wgpu::BindGroupEntry {
                    binding: 13,
                    resource: buf_tmp4.as_entire_binding(),
                },
            ],
        });

        let bg_cell_reduce = self.device.create_bind_group(&wgpu::BindGroupDescriptor {
            label: Some("bg_cell_reduce"),
            layout: &self.bgl_cell_reduce,
            entries: &[
                wgpu::BindGroupEntry {
                    binding: 0,
                    resource: self.params_buf.as_entire_binding(),
                },
                wgpu::BindGroupEntry {
                    binding: 3,
                    resource: buf_h_lin.as_entire_binding(),
                },
                wgpu::BindGroupEntry {
                    binding: 4,
                    resource: buf_b0.as_entire_binding(),
                },
                wgpu::BindGroupEntry {
                    binding: 5,
                    resource: buf_b1.as_entire_binding(),
                },
                wgpu::BindGroupEntry {
                    binding: 6,
                    resource: buf_b2.as_entire_binding(),
                },
                wgpu::BindGroupEntry {
                    binding: 7,
                    resource: buf_flags.as_entire_binding(),
                },
                wgpu::BindGroupEntry {
                    binding: 10,
                    resource: cells_out_buf.as_entire_binding(),
                },
            ],
        });

        self.focus_scratch = Some(FocusScratch {
            width,
            height,
            grid_w,
            grid_h,
            buf_h_lin,
            buf_b0,
            buf_b1,
            buf_flags,
            cells_out_buf,
            cells_staging_buf,
            bg_dilate_clip,
            bg_gate_conv_x,
            bg_gate_conv_y_edge,
            bg_dilate_edge,
            bg_b12_conv_x,
            bg_b12_conv_y,
            bg_cell_reduce,
        });

        Ok(())
    }

    fn upload_raw_into_slot(
        &mut self,
        key: Option<RawSlotKey>,
        data: &[u16],
        width: usize,
        height: usize,
        dev_params: Option<RawDevelopParams>,
        pin: bool,
    ) -> Result<Option<RawSlotKey>, String> {
        if width < 2 || height < 2 {
            return Err(format!("Image too small for RAW upload: {width}x{height}"));
        }
        let pixel_count = width
            .checked_mul(height)
            .ok_or_else(|| "Image dimensions overflow pixel count".to_string())?;
        if data.len() < pixel_count {
            return Err(format!(
                "RAW buffer length {} is smaller than {}x{} ({})",
                data.len(),
                width,
                height,
                pixel_count
            ));
        }

        let raw_words = pixel_count.div_ceil(2);
        let raw_byte_size = (raw_words
            .checked_mul(size_of::<u32>())
            .ok_or_else(|| "RAW buffer byte size overflow".to_string())?)
            as u64;
        self.check_buffer_limits(raw_byte_size)?;
        if dev_params.is_some() {
            self.ensure_dev_scratch(width, height)?;
        }

        let raw_slice = &data[..pixel_count];
        let padded_storage: Vec<u16>;
        let raw_bytes: &[u8] = if raw_slice.len() % 2 == 0 {
            bytemuck::cast_slice(raw_slice)
        } else {
            padded_storage = {
                let mut v = Vec::with_capacity(raw_slice.len() + 1);
                v.extend_from_slice(raw_slice);
                v.push(0);
                v
            };
            bytemuck::cast_slice(&padded_storage)
        };

        let slot_meta: Vec<(Option<&RawSlotKey>, u64)> = self
            .raw_slots
            .iter()
            .map(|s| (s.key.as_ref(), s.last_used_seq))
            .collect();
        let action = choose_raw_slot_action(
            &slot_meta,
            self.max_raw_slots,
            key.as_ref(),
            self.pinned_key.as_ref(),
        );

        let seq = self.next_use_seq();
        let mut evicted_key: Option<RawSlotKey> = None;
        let slot_idx = match action {
            SlotAction::PushNew => {
                let raw_buf = self.device.create_buffer(&wgpu::BufferDescriptor {
                    label: Some("focus_raw_packed"),
                    size: raw_byte_size,
                    usage: wgpu::BufferUsages::STORAGE
                        | wgpu::BufferUsages::COPY_DST
                        | wgpu::BufferUsages::COPY_SRC,
                    mapped_at_creation: false,
                });
                self.queue.write_buffer(&raw_buf, 0, raw_bytes);
                self.raw_slots.push(ResidentRawSlot {
                    key: key.clone(),
                    width,
                    height,
                    raw_byte_size,
                    raw_buf,
                    develop_params: dev_params,
                    last_used_seq: seq,
                    bg_develop_raw: None,
                });
                self.raw_slots.len() - 1
            }
            SlotAction::Reuse(idx) | SlotAction::Evict(idx) => {
                if matches!(action, SlotAction::Evict(_)) {
                    evicted_key = self.raw_slots[idx].key.take();
                }
                let can_reuse_buf = self.raw_slots[idx].raw_byte_size >= raw_byte_size
                    && self.raw_slots[idx].raw_byte_size <= raw_byte_size.saturating_mul(2);
                if !can_reuse_buf {
                    let new_buf = self.device.create_buffer(&wgpu::BufferDescriptor {
                        label: Some("focus_raw_packed"),
                        size: raw_byte_size,
                        usage: wgpu::BufferUsages::STORAGE
                            | wgpu::BufferUsages::COPY_DST
                            | wgpu::BufferUsages::COPY_SRC,
                        mapped_at_creation: false,
                    });
                    self.raw_slots[idx].raw_buf = new_buf;
                    self.raw_slots[idx].raw_byte_size = raw_byte_size;
                    self.raw_slots[idx].bg_develop_raw = None;
                }
                self.queue
                    .write_buffer(&self.raw_slots[idx].raw_buf, 0, raw_bytes);
                self.raw_slots[idx].key = key.clone();
                self.raw_slots[idx].width = width;
                self.raw_slots[idx].height = height;
                self.raw_slots[idx].develop_params = dev_params;
                self.raw_slots[idx].last_used_seq = seq;
                idx
            }
        };

        self.active_slot_idx = Some(slot_idx);
        if pin {
            self.pinned_key = key;
        }

        Ok(evicted_key)
    }

    #[allow(clippy::too_many_arguments)]
    fn run_focus_on_active_slot(
        &mut self,
        noise_fit: NoiseFitResult,
        mismatch: MismatchResult,
        noise_fit_ms: f64,
        upload_ms: f64,
        layout: BayerLayout,
        black_bayer: [f64; 4],
        white_bayer: [f64; 4],
        crop_rect: Option<CropRect>,
        af_box: Option<AfBoxInput>,
        ref_stats: &ReferenceStats,
        params: &FocusParams,
    ) -> Result<(FocusAnalysis, FocusGpuTiming), String> {
        let slot_idx = self
            .active_slot_idx
            .ok_or_else(|| "No RAW image resident in GPU VRAM".to_string())?;
        let width = self.raw_slots[slot_idx].width;
        let height = self.raw_slots[slot_idx].height;
        self.run_focus_on_buffer(
            None,
            width,
            height,
            [0; 4],
            noise_fit,
            mismatch,
            noise_fit_ms,
            upload_ms,
            layout,
            black_bayer,
            white_bayer,
            crop_rect,
            af_box,
            ref_stats,
            params,
        )
    }

    #[allow(clippy::too_many_arguments)]
    fn run_focus_on_buffer(
        &mut self,
        external_raw_buf: Option<&wgpu::Buffer>,
        width: usize,
        height: usize,
        bl_thresholds: [u32; 4],
        noise_fit: NoiseFitResult,
        mismatch: MismatchResult,
        noise_fit_ms: f64,
        upload_ms: f64,
        layout: BayerLayout,
        black_bayer: [f64; 4],
        white_bayer: [f64; 4],
        crop_rect: Option<CropRect>,
        af_box: Option<AfBoxInput>,
        ref_stats: &ReferenceStats,
        params: &FocusParams,
    ) -> Result<(FocusAnalysis, FocusGpuTiming), String> {
        let half_w = width / 2;
        let half_h = height / 2;
        let cell_sz = params.cell_size_half_res;
        let grid_w = half_w.div_ceil(cell_sz);
        let grid_h = half_h.div_ceil(cell_sz);

        self.ensure_focus_scratch(width, height, grid_w, grid_h)?;

        let (gate_g, gate_r) = gaussian_kernel_f64(params.gate_sigma);
        let (b1_g, b1_gd, b1_r) = grad_kernels_f64(params.b1_sigma);
        let (b2_g, b2_gd, b2_r) = grad_kernels_f64(params.b2_sigma);

        let mut kernels: Vec<f32> = Vec::with_capacity(
            gate_g.len() + b1_g.len() + b1_gd.len() + b2_g.len() + b2_gd.len(),
        );
        let gate_g_off = kernels.len() as u32;
        kernels.extend(gate_g.iter().map(|&v| v as f32));
        let b1_g_off = kernels.len() as u32;
        kernels.extend(b1_g.iter().map(|&v| v as f32));
        let b1_gd_off = kernels.len() as u32;
        kernels.extend(b1_gd.iter().map(|&v| v as f32));
        let b2_g_off = kernels.len() as u32;
        kernels.extend(b2_g.iter().map(|&v| v as f32));
        let b2_gd_off = kernels.len() as u32;
        kernels.extend(b2_gd.iter().map(|&v| v as f32));

        if kernels.len() > KERNEL_BUF_CAP_FLOATS {
            return Err(format!(
                "Convolution kernel table {} floats exceeds GPU capacity {}",
                kernels.len(),
                KERNEL_BUF_CAP_FLOATS
            ));
        }

        let (g1x, g1y) = layout.g1;
        let (g2x, g2y) = layout.g2;
        let black_g1 = black_bayer[g1y * 2 + g1x];
        let black_g2 = black_bayer[g2y * 2 + g2x];
        let g2_scale = if mismatch.equalized {
            1.0 + mismatch.eps
        } else {
            1.0
        };

        let a_half_f64 = noise_fit.a.max(1e-6) * 0.5;
        let b_half_f64 = noise_fit.b * 0.5;
        let inv_a_half_x2_f64 = 2.0 / a_half_f64;
        let anscombe_offset_f64 = 0.375 * a_half_f64 * a_half_f64 + b_half_f64;

        let clip_thresh = |idx: usize| -> f32 {
            (white_bayer[idx]
                - params.clip_margin_sigma
                    * (noise_fit.a * (white_bayer[idx] - black_bayer[idx]).max(0.0)
                        + noise_fit.b.max(0.0))
                    .sqrt()) as f32
        };

        let order_g = Order::G.idx();
        let gpu_params = GpuParams {
            width: width as u32,
            height: height as u32,
            half_w: half_w as u32,
            half_h: half_h as u32,
            grid_w: grid_w as u32,
            grid_h: grid_h as u32,
            cell_size: cell_sz as u32,
            g1x: g1x as u32,
            g1y: g1y as u32,
            g2x: g2x as u32,
            g2y: g2y as u32,
            r_max: params.r_max as u32,
            gate_dilate_r: params.gate_dilate_r as u32,
            gate_r: gate_r as u32,
            gate_g_off,
            b1_r: b1_r as u32,
            b1_g_off,
            b1_gd_off,
            b2_r: b2_r as u32,
            b2_g_off,
            b2_gd_off,
            _pad0: 0,
            _pad1: 0,
            _pad2: 0,
            black_g1: black_g1 as f32,
            black_g2: black_g2 as f32,
            g2_scale: g2_scale as f32,
            noise_a: noise_fit.a as f32,
            noise_b: noise_fit.b as f32,
            a_half: a_half_f64 as f32,
            inv_a_half_x2: inv_a_half_x2_f64 as f32,
            anscombe_offset: anscombe_offset_f64 as f32,
            post_thresh_00: clip_thresh(0),
            post_thresh_01: clip_thresh(1),
            post_thresh_10: clip_thresh(2),
            post_thresh_11: clip_thresh(3),
            edge_thresh: (params.gate_k * ref_stats.s_analytic) as f32,
            nk_g0: ref_stats.n_k[order_g][0] as f32,
            nk_g1: ref_stats.n_k[order_g][1] as f32,
            nk_g2: ref_stats.n_k[order_g][2] as f32,
        };

        let scratch = self
            .focus_scratch
            .as_ref()
            .ok_or_else(|| "GPU focus scratch buffers missing after allocation".to_string())?;
        let raw_buf = match external_raw_buf {
            Some(buf) => buf,
            None => {
                let slot_idx = self
                    .active_slot_idx
                    .ok_or_else(|| "No RAW image resident in GPU VRAM".to_string())?;
                &self.raw_slots[slot_idx].raw_buf
            }
        };

        let use_bl = bl_thresholds.iter().any(|&t| t > 0);
        let bg_preprocess = if use_bl {
            self.queue.write_buffer(
                &self.bl_thresholds_buf,
                0,
                bytemuck::bytes_of(&bl_thresholds),
            );
            self.device.create_bind_group(&wgpu::BindGroupDescriptor {
                label: Some("bg_preprocess_bl"),
                layout: &self.bgl_preprocess_bl,
                entries: &[
                    wgpu::BindGroupEntry {
                        binding: 0,
                        resource: self.params_buf.as_entire_binding(),
                    },
                    wgpu::BindGroupEntry {
                        binding: 2,
                        resource: raw_buf.as_entire_binding(),
                    },
                    wgpu::BindGroupEntry {
                        binding: 3,
                        resource: scratch.buf_h_lin.as_entire_binding(),
                    },
                    wgpu::BindGroupEntry {
                        binding: 4,
                        resource: scratch.buf_b0.as_entire_binding(),
                    },
                    wgpu::BindGroupEntry {
                        binding: 5,
                        resource: scratch.buf_b1.as_entire_binding(),
                    },
                    wgpu::BindGroupEntry {
                        binding: 7,
                        resource: scratch.buf_flags.as_entire_binding(),
                    },
                    wgpu::BindGroupEntry {
                        binding: 11,
                        resource: self.bl_thresholds_buf.as_entire_binding(),
                    },
                ],
            })
        } else {
            self.device.create_bind_group(&wgpu::BindGroupDescriptor {
                label: Some("bg_preprocess"),
                layout: &self.bgl_preprocess,
                entries: &[
                    wgpu::BindGroupEntry {
                        binding: 0,
                        resource: self.params_buf.as_entire_binding(),
                    },
                    wgpu::BindGroupEntry {
                        binding: 2,
                        resource: raw_buf.as_entire_binding(),
                    },
                    wgpu::BindGroupEntry {
                        binding: 3,
                        resource: scratch.buf_h_lin.as_entire_binding(),
                    },
                    wgpu::BindGroupEntry {
                        binding: 4,
                        resource: scratch.buf_b0.as_entire_binding(),
                    },
                    wgpu::BindGroupEntry {
                        binding: 5,
                        resource: scratch.buf_b1.as_entire_binding(),
                    },
                    wgpu::BindGroupEntry {
                        binding: 7,
                        resource: scratch.buf_flags.as_entire_binding(),
                    },
                ],
            })
        };

        self.queue
            .write_buffer(&self.params_buf, 0, bytemuck::bytes_of(&gpu_params));
        self.queue
            .write_buffer(&self.kernels_buf, 0, bytemuck::cast_slice(&kernels));

        let wg_hr_x = (half_w as u32).div_ceil(16);
        let wg_hr_y = (half_h as u32).div_ceil(16);

        let t_compute = Instant::now();
        let mut encoder = self
            .device
            .create_command_encoder(&wgpu::CommandEncoderDescriptor {
                label: Some("focus_v12_compute_encoder"),
            });

        let dispatch_hr = |encoder: &mut wgpu::CommandEncoder,
                           label: &str,
                           pipeline: &wgpu::ComputePipeline,
                           bg: &wgpu::BindGroup| {
            let mut pass = encoder.begin_compute_pass(&wgpu::ComputePassDescriptor {
                label: Some(label),
                timestamp_writes: None,
            });
            pass.set_pipeline(pipeline);
            pass.set_bind_group(0, bg, &[]);
            pass.dispatch_workgroups(wg_hr_x, wg_hr_y, 1);
        };

        if use_bl {
            dispatch_hr(
                &mut encoder,
                "pass_preprocess_bl",
                &self.pipe_preprocess_bl,
                &bg_preprocess,
            );
        } else {
            dispatch_hr(
                &mut encoder,
                "pass_preprocess",
                &self.pipe_preprocess,
                &bg_preprocess,
            );
        }
        dispatch_hr(&mut encoder, "pass_dilate_clip_x", &self.pipe_dilate_clip_x, &scratch.bg_dilate_clip);
        dispatch_hr(&mut encoder, "pass_dilate_clip_y", &self.pipe_dilate_clip_y, &scratch.bg_dilate_clip);
        dispatch_hr(&mut encoder, "pass_gate_conv_x", &self.pipe_gate_conv_x, &scratch.bg_gate_conv_x);
        dispatch_hr(&mut encoder, "pass_gate_conv_y_edge", &self.pipe_gate_conv_y_edge, &scratch.bg_gate_conv_y_edge);
        dispatch_hr(&mut encoder, "pass_dilate_edge_x", &self.pipe_dilate_edge_x, &scratch.bg_dilate_edge);
        dispatch_hr(&mut encoder, "pass_dilate_edge_y", &self.pipe_dilate_edge_y, &scratch.bg_dilate_edge);
        dispatch_hr(&mut encoder, "pass_b12_conv_x", &self.pipe_b12_conv_x, &scratch.bg_b12_conv_x);
        dispatch_hr(&mut encoder, "pass_b12_conv_y", &self.pipe_b12_conv_y, &scratch.bg_b12_conv_y);

        {
            let mut pass = encoder.begin_compute_pass(&wgpu::ComputePassDescriptor {
                label: Some("pass_cell_reduce"),
                timestamp_writes: None,
            });
            pass.set_pipeline(&self.pipe_cell_reduce);
            pass.set_bind_group(0, &scratch.bg_cell_reduce, &[]);
            pass.dispatch_workgroups(grid_w as u32, grid_h as u32, 1);
        }

        let n_cells = grid_w * grid_h;
        let cells_byte_size = (n_cells * size_of::<GpuCellOut>()) as u64;
        encoder.copy_buffer_to_buffer(
            &scratch.cells_out_buf,
            0,
            &scratch.cells_staging_buf,
            0,
            cells_byte_size,
        );
        self.queue.submit(Some(encoder.finish()));

        let t_readback = Instant::now();
        let gpu_cells: Vec<GpuCellAccum> =
            self.read_staging_buffer(&scratch.cells_staging_buf, |bytes| {
                let raw_cells: &[GpuCellOut] = bytemuck::cast_slice(bytes);
                raw_cells
                    .iter()
                    .take(n_cells)
                    .map(|c| GpuCellAccum {
                        n_r: c.n_r,
                        clip_px: c.clip_px,
                        edge_px: c.edge_px,
                        s_g_b0: c.s_g_b0 as f64,
                        s_g_half: c.s_g_half as f64,
                        s_e: [c.s_e0 as f64, c.s_e1 as f64, c.s_e2 as f64],
                        raw_var: [c.raw_var0 as f64, c.raw_var1 as f64, c.raw_var2 as f64],
                    })
                    .collect()
            })?;
        let readback_ms = t_readback.elapsed().as_secs_f64() * 1000.0;
        let compute_ms = (t_compute.elapsed().as_secs_f64() * 1000.0 - readback_ms).max(0.0);

        let t_finalize = Instant::now();
        let analysis = finalize_gpu_order_g_analysis(
            width,
            height,
            grid_w,
            grid_h,
            noise_fit,
            mismatch,
            &gpu_cells,
            crop_rect,
            af_box,
            ref_stats,
            params,
        );
        let finalize_ms = t_finalize.elapsed().as_secs_f64() * 1000.0;

        Ok((
            analysis,
            FocusGpuTiming {
                upload_ms,
                compute_ms,
                readback_ms,
                noise_fit_ms,
                finalize_ms,
            },
        ))
    }

    #[allow(clippy::too_many_arguments)]
    pub fn analyze_image_u16(
        &mut self,
        data: &[u16],
        width: usize,
        height: usize,
        layout: BayerLayout,
        black_bayer: [f64; 4],
        white_bayer: [f64; 4],
        crop_rect: Option<CropRect>,
        af_box: Option<AfBoxInput>,
        ref_stats: &ReferenceStats,
        params: &FocusParams,
    ) -> Result<(FocusAnalysis, FocusGpuTiming), String> {
        let t_noise = Instant::now();
        let (noise_fit, mismatch) = fit_noise_for_external(
            data,
            width,
            height,
            layout,
            black_bayer,
            white_bayer,
            params,
        )?;
        let noise_fit_ms = t_noise.elapsed().as_secs_f64() * 1000.0;

        let t_upload = Instant::now();
        self.upload_raw_into_slot(None, data, width, height, None, false)?;
        let upload_ms = t_upload.elapsed().as_secs_f64() * 1000.0;

        self.run_focus_on_active_slot(
            noise_fit,
            mismatch,
            noise_fit_ms,
            upload_ms,
            layout,
            black_bayer,
            white_bayer,
            crop_rect,
            af_box,
            ref_stats,
            params,
        )
    }

    /// Runs Focus Analysis directly on the currently active GPU-resident RAW slot.
    ///
    /// Lazily allocates Focus scratch buffers on first call. If `data_hint` is `Some`, uses it
    /// for CPU noise fitting; otherwise reads back the active slot's packed RAW buffer via the
    /// existing develop readback staging buffer (avoiding disk I/O and RAW re-decoding).
    pub fn analyze_resident_raw(
        &mut self,
        data_hint: Option<&[u16]>,
        af_box: Option<AfBoxInput>,
        ref_stats: &ReferenceStats,
        params: &FocusParams,
    ) -> Result<(FocusAnalysis, FocusGpuTiming), String> {
        let slot_idx = self
            .active_slot_idx
            .ok_or_else(|| "No RAW image resident in GPU VRAM".to_string())?;
        let slot = self
            .raw_slots
            .get(slot_idx)
            .ok_or_else(|| "Active RAW GPU slot index out of bounds".to_string())?;
        let width = slot.width;
        let height = slot.height;
        let dev_params = slot
            .develop_params
            .ok_or_else(|| "Resident RAW image missing develop parameters".to_string())?;
        let pixel_count = width
            .checked_mul(height)
            .ok_or_else(|| "Image dimensions overflow pixel count".to_string())?;
        let needed_u16_bytes = pixel_count
            .checked_mul(size_of::<u16>())
            .ok_or_else(|| "RAW byte size overflow".to_string())?;
        let copy_byte_size = (pixel_count
            .div_ceil(2)
            .checked_mul(size_of::<u32>())
            .ok_or_else(|| "RAW readback byte size overflow".to_string())?)
            as u64;

        let t_noise = Instant::now();
        let (noise_fit, mismatch) = if let Some(data) = data_hint {
            fit_noise_for_external(
                data,
                width,
                height,
                dev_params.layout,
                dev_params.black_bayer,
                dev_params.white_bayer,
                params,
            )?
        } else {
            let mut encoder =
                self.device
                    .create_command_encoder(&wgpu::CommandEncoderDescriptor {
                        label: Some("focus_raw_readback_encoder"),
                    });
            let can_reuse_dev_staging = self
                .dev_scratch
                .as_ref()
                .is_some_and(|dev| copy_byte_size <= dev.dev_rgba_byte_size);
            let fit_from_mapped = |bytes: &[u8]| -> Result<(NoiseFitResult, MismatchResult), String> {
                let slice_bytes = bytes
                    .get(..needed_u16_bytes)
                    .ok_or_else(|| "Readback staging buffer shorter than expected RAW size".to_string())?;
                if let Ok(u16_slice) = bytemuck::try_cast_slice::<u8, u16>(slice_bytes) {
                    fit_noise_for_external(
                        u16_slice,
                        width,
                        height,
                        dev_params.layout,
                        dev_params.black_bayer,
                        dev_params.white_bayer,
                        params,
                    )
                } else {
                    let tmp: Vec<u16> = slice_bytes
                        .chunks_exact(2)
                        .map(|c| u16::from_ne_bytes([c[0], c[1]]))
                        .collect();
                    fit_noise_for_external(
                        &tmp,
                        width,
                        height,
                        dev_params.layout,
                        dev_params.black_bayer,
                        dev_params.white_bayer,
                        params,
                    )
                }
            };
            if can_reuse_dev_staging {
                let dev = self
                    .dev_scratch
                    .as_ref()
                    .ok_or_else(|| "GPU develop scratch missing".to_string())?;
                encoder.copy_buffer_to_buffer(
                    &self.raw_slots[slot_idx].raw_buf,
                    0,
                    &dev.buf_dev_readback,
                    0,
                    copy_byte_size,
                );
                self.queue.submit(Some(encoder.finish()));
                self.read_staging_buffer(&dev.buf_dev_readback, fit_from_mapped)??
            } else {
                let temp_staging = self.device.create_buffer(&wgpu::BufferDescriptor {
                    label: Some("focus_raw_temp_staging"),
                    size: copy_byte_size,
                    usage: wgpu::BufferUsages::MAP_READ | wgpu::BufferUsages::COPY_DST,
                    mapped_at_creation: false,
                });
                encoder.copy_buffer_to_buffer(
                    &self.raw_slots[slot_idx].raw_buf,
                    0,
                    &temp_staging,
                    0,
                    copy_byte_size,
                );
                self.queue.submit(Some(encoder.finish()));
                self.read_staging_buffer(&temp_staging, fit_from_mapped)??
            }
        };
        let noise_fit_ms = t_noise.elapsed().as_secs_f64() * 1000.0;

        self.run_focus_on_active_slot(
            noise_fit,
            mismatch,
            noise_fit_ms,
            0.0,
            dev_params.layout,
            dev_params.black_bayer,
            dev_params.white_bayer,
            dev_params.crop_rect,
            af_box,
            ref_stats,
            params,
        )
    }

    /// Runs Order-G Focus Analysis directly on an external GPU-resident packed Bayer `u16` buffer
    /// (e.g., a `GpuRawShared` slot on the shared `eframe` device) with zero duplicate VRAM upload
    /// and on-the-fly black-level notch thresholds.
    #[allow(clippy::too_many_arguments)]
    pub fn analyze_external_raw_buf(
        &mut self,
        raw_buf: &wgpu::Buffer,
        width: u32,
        height: u32,
        dev_params: &RawDevelopParams,
        raw_pixels_cpu: Option<&[u16]>,
        bl_thresholds: [u32; 4],
        af_box: Option<AfBoxInput>,
        ref_stats: &ReferenceStats,
        params: &FocusParams,
    ) -> Result<(FocusAnalysis, FocusGpuTiming), String> {
        let width = width as usize;
        let height = height as usize;
        if width < 2 || height < 2 {
            return Err(format!("RAW dimensions {width}x{height} too small"));
        }
        dev_params.layout.validate()?;
        let pixel_count = width
            .checked_mul(height)
            .ok_or_else(|| "Image dimensions overflow pixel count".to_string())?;
        let needed_u16_bytes = pixel_count
            .checked_mul(size_of::<u16>())
            .ok_or_else(|| "RAW byte size overflow".to_string())?;
        let copy_byte_size = (pixel_count
            .div_ceil(2)
            .checked_mul(size_of::<u32>())
            .ok_or_else(|| "RAW readback byte size overflow".to_string())?)
            as u64;

        let t_noise = Instant::now();
        let (noise_fit, mismatch) = if let Some(data) = raw_pixels_cpu {
            fit_noise_for_external(
                data,
                width,
                height,
                dev_params.layout,
                dev_params.black_bayer,
                dev_params.white_bayer,
                params,
            )?
        } else {
            let temp_staging = self.device.create_buffer(&wgpu::BufferDescriptor {
                label: Some("focus_ext_raw_temp_staging"),
                size: copy_byte_size,
                usage: wgpu::BufferUsages::MAP_READ | wgpu::BufferUsages::COPY_DST,
                mapped_at_creation: false,
            });
            let mut encoder =
                self.device
                    .create_command_encoder(&wgpu::CommandEncoderDescriptor {
                        label: Some("focus_ext_raw_readback_encoder"),
                    });
            encoder.copy_buffer_to_buffer(raw_buf, 0, &temp_staging, 0, copy_byte_size);
            self.queue.submit(Some(encoder.finish()));

            let needs_bl = bl_thresholds.iter().any(|&t| t > 0);
            self.read_staging_buffer(&temp_staging, |bytes| {
                let slice_bytes = bytes.get(..needed_u16_bytes).ok_or_else(|| {
                    "Readback staging buffer shorter than expected RAW size".to_string()
                })?;
                if !needs_bl {
                    if let Ok(u16_slice) = bytemuck::try_cast_slice::<u8, u16>(slice_bytes) {
                        return fit_noise_for_external(
                            u16_slice,
                            width,
                            height,
                            dev_params.layout,
                            dev_params.black_bayer,
                            dev_params.white_bayer,
                            params,
                        );
                    }
                }
                let mut tmp: Vec<u16> = if let Ok(u16_slice) =
                    bytemuck::try_cast_slice::<u8, u16>(slice_bytes)
                {
                    u16_slice.to_vec()
                } else {
                    slice_bytes
                        .chunks_exact(2)
                        .map(|c| u16::from_ne_bytes([c[0], c[1]]))
                        .collect()
                };
                if needs_bl {
                    apply_bl_thresholds_in_place(&mut tmp, width, height, bl_thresholds);
                }
                fit_noise_for_external(
                    &tmp,
                    width,
                    height,
                    dev_params.layout,
                    dev_params.black_bayer,
                    dev_params.white_bayer,
                    params,
                )
            })??
        };
        let noise_fit_ms = t_noise.elapsed().as_secs_f64() * 1000.0;

        self.run_focus_on_buffer(
            Some(raw_buf),
            width,
            height,
            bl_thresholds,
            noise_fit,
            mismatch,
            noise_fit_ms,
            0.0,
            dev_params.layout,
            dev_params.black_bayer,
            dev_params.white_bayer,
            dev_params.crop_rect,
            af_box,
            ref_stats,
            params,
        )
    }

    pub fn release_focus_scratch(&mut self) {
        self.focus_scratch = None;
    }

    pub fn set_last_develop_params(&mut self, dev_params: RawDevelopParams) {
        if let Some(slot_idx) = self.active_slot_idx {
            if let Some(slot) = self.raw_slots.get_mut(slot_idx) {
                slot.develop_params = Some(dev_params);
            }
        }
    }

    /// Uploads a RAW frame into the multi-slot LRU VRAM cache without allocating Focus scratch
    /// buffers or blocking on `device.poll`. Returns the evicted slot key, if any.
    pub fn upload_raw_for_develop_cached(
        &mut self,
        key: RawSlotKey,
        data: &[u16],
        width: usize,
        height: usize,
        dev_params: RawDevelopParams,
        pin: bool,
    ) -> Result<Option<RawSlotKey>, String> {
        self.upload_raw_into_slot(Some(key), data, width, height, Some(dev_params), pin)
    }

    pub fn upload_raw_for_develop(
        &mut self,
        data: &[u16],
        width: usize,
        height: usize,
        dev_params: RawDevelopParams,
    ) -> Result<(), String> {
        let _ = self.upload_raw_into_slot(None, data, width, height, Some(dev_params), false)?;
        Ok(())
    }

    pub fn set_dcp_profile_arc(&mut self, profile: Option<Arc<crate::dcp::DcpProfile>>) {
        match (&self.dcp_profile, &profile) {
            (None, None) => return,
            (Some(a), Some(b)) if Arc::ptr_eq(a, b) => return,
            _ => {}
        }

        const TONE_CURVE_LEN: usize = 1024;
        if let Some(ref p) = profile {
            let needed_floats = p.look_table_data.len();
            if needed_floats > 0 {
                let needed_bytes = (needed_floats * size_of::<f32>()) as u64;
                let fits_limits = needed_bytes <= self.max_buffer_size
                    && needed_bytes <= self.max_storage_buffer_binding_size;
                if fits_limits {
                    if needed_floats > self.look_table_cap_floats {
                        let new_cap = needed_floats.next_power_of_two().max(4);
                        let new_bytes = (new_cap * size_of::<f32>()) as u64;
                        let cap_bytes = if new_bytes <= self.max_buffer_size
                            && new_bytes <= self.max_storage_buffer_binding_size
                        {
                            new_cap
                        } else {
                            needed_floats
                        };
                        self.buf_look_table = self.device.create_buffer(&wgpu::BufferDescriptor {
                            label: Some("dcp_look_table_storage"),
                            size: (cap_bytes * size_of::<f32>()) as u64,
                            usage: wgpu::BufferUsages::STORAGE | wgpu::BufferUsages::COPY_DST,
                            mapped_at_creation: false,
                        });
                        self.look_table_cap_floats = cap_bytes;
                        self.dev_bindings_gen = self.dev_bindings_gen.wrapping_add(1);
                    }
                    self.queue.write_buffer(
                        &self.buf_look_table,
                        0,
                        bytemuck::cast_slice(&p.look_table_data),
                    );
                }
            }

            if p.has_tone_curve && p.tone_curve_lut.len() == TONE_CURVE_LEN {
                self.queue.write_buffer(
                    &self.buf_tone_curve,
                    0,
                    bytemuck::cast_slice(&p.tone_curve_lut),
                );
                self.tone_curve_is_identity = false;
            } else if !self.tone_curve_is_identity {
                let identity_tc: Vec<f32> = (0..TONE_CURVE_LEN)
                    .map(|i| i as f32 / (TONE_CURVE_LEN - 1) as f32)
                    .collect();
                self.queue
                    .write_buffer(&self.buf_tone_curve, 0, bytemuck::cast_slice(&identity_tc));
                self.tone_curve_is_identity = true;
            }
        } else if !self.tone_curve_is_identity {
            let identity_tc: Vec<f32> = (0..TONE_CURVE_LEN)
                .map(|i| i as f32 / (TONE_CURVE_LEN - 1) as f32)
                .collect();
            self.queue
                .write_buffer(&self.buf_tone_curve, 0, bytemuck::cast_slice(&identity_tc));
            self.tone_curve_is_identity = true;
        }

        self.dcp_profile = profile;
    }

    pub fn set_dcp_profile(&mut self, profile: Option<crate::dcp::DcpProfile>) {
        if self.dcp_profile.as_deref() == profile.as_ref() {
            return;
        }
        self.set_dcp_profile_arc(profile.map(Arc::new));
    }

    pub fn set_cube_lut_arc(&mut self, lut: Option<Arc<crate::cube_lut::CubeLut>>) {
        match (&self.cube_lut, &lut) {
            (None, None) => return,
            (Some(a), Some(b)) if Arc::ptr_eq(a, b) => return,
            _ => {}
        }

        if let Some(ref l) = lut {
            let needed_floats = l.data_rgba.len();
            if needed_floats > 0 {
                let needed_bytes = (needed_floats * size_of::<f32>()) as u64;
                let fits_limits = needed_bytes <= self.max_buffer_size
                    && needed_bytes <= self.max_storage_buffer_binding_size;
                if fits_limits {
                    if needed_floats > self.cube_lut_cap_floats {
                        let new_cap = needed_floats.next_power_of_two().max(32);
                        let new_bytes = (new_cap * size_of::<f32>()) as u64;
                        let cap_floats = if new_bytes <= self.max_buffer_size
                            && new_bytes <= self.max_storage_buffer_binding_size
                        {
                            new_cap
                        } else {
                            needed_floats
                        };
                        self.buf_cube_lut = self.device.create_buffer(&wgpu::BufferDescriptor {
                            label: Some("cube_lut_storage"),
                            size: (cap_floats * size_of::<f32>()) as u64,
                            usage: wgpu::BufferUsages::STORAGE | wgpu::BufferUsages::COPY_DST,
                            mapped_at_creation: false,
                        });
                        self.cube_lut_cap_floats = cap_floats;
                        self.dev_bindings_gen = self.dev_bindings_gen.wrapping_add(1);
                    }
                    self.queue.write_buffer(
                        &self.buf_cube_lut,
                        0,
                        bytemuck::cast_slice(&l.data_rgba),
                    );
                }
            }
        }

        self.cube_lut = lut;
    }

    pub fn set_cube_lut(&mut self, lut: Option<crate::cube_lut::CubeLut>) {
        if self.cube_lut.as_deref() == lut.as_ref() {
            return;
        }
        self.set_cube_lut_arc(lut.map(Arc::new));
    }

    pub fn develop_resident_raw(
        &mut self,
        exposure_ev: f32,
        dst_color_space: ColorSpace,
        show_clip: bool,
        color_mode: DevelopColorMode,
    ) -> Result<RawDevelopOutput, String> {
        self.develop_resident_raw_with_tone(
            exposure_ev,
            ToneAdjustments::default(),
            None,
            dst_color_space,
            show_clip,
            color_mode,
        )
    }

    pub fn develop_resident_raw_with_tone(
        &mut self,
        exposure_ev: f32,
        tone: ToneAdjustments,
        wb_temp_kelvin: Option<f32>,
        dst_color_space: ColorSpace,
        show_clip: bool,
        color_mode: DevelopColorMode,
    ) -> Result<RawDevelopOutput, String> {
        let tone = tone.clamped();
        let t0 = Instant::now();
        let slot_idx = self
            .active_slot_idx
            .ok_or_else(|| "No RAW image resident in GPU VRAM".to_string())?;
        let width = self.raw_slots[slot_idx].width;
        let height = self.raw_slots[slot_idx].height;
        let dev_params = self.raw_slots[slot_idx]
            .develop_params
            .ok_or_else(|| "Resident RAW image missing develop parameters".to_string())?;
        dev_params.layout.validate()?;

        self.ensure_dev_scratch(width, height)?;
        let dev_gen = self.dev_bindings_gen;
        let needs_bg = self.raw_slots[slot_idx]
            .bg_develop_raw
            .as_ref()
            .is_none_or(|(g, _)| *g != dev_gen);
        if needs_bg {
            let dev_scratch = self
                .dev_scratch
                .as_ref()
                .ok_or_else(|| "GPU develop scratch buffers missing".to_string())?;
            let bg = self.device.create_bind_group(&wgpu::BindGroupDescriptor {
                label: Some("bg_develop_raw"),
                layout: &self.bgl_develop_raw,
                entries: &[
                    wgpu::BindGroupEntry {
                        binding: 0,
                        resource: self.dev_params_buf.as_entire_binding(),
                    },
                    wgpu::BindGroupEntry {
                        binding: 1,
                        resource: self.raw_slots[slot_idx].raw_buf.as_entire_binding(),
                    },
                    wgpu::BindGroupEntry {
                        binding: 2,
                        resource: dev_scratch.buf_dev_rgba.as_entire_binding(),
                    },
                    wgpu::BindGroupEntry {
                        binding: 3,
                        resource: self.buf_look_table.as_entire_binding(),
                    },
                    wgpu::BindGroupEntry {
                        binding: 4,
                        resource: self.buf_tone_curve.as_entire_binding(),
                    },
                    wgpu::BindGroupEntry {
                        binding: 5,
                        resource: self.buf_cube_lut.as_entire_binding(),
                    },
                ],
            });
            self.raw_slots[slot_idx].bg_develop_raw = Some((dev_gen, bg));
        }

        let dev_scratch = self
            .dev_scratch
            .as_ref()
            .ok_or_else(|| "GPU develop scratch buffers missing".to_string())?;
        let bg_develop_raw = self.raw_slots[slot_idx]
            .bg_develop_raw
            .as_ref()
            .map(|(_, bg)| bg)
            .ok_or_else(|| "GPU develop bind group missing".to_string())?;

        let (crop_x, crop_y, crop_w, crop_h) = dev_params.crop_rect.unwrap_or((0, 0, width, height));
        let avail_w = width.saturating_sub(crop_x);
        let avail_h = height.saturating_sub(crop_y);
        let out_w = crop_w.min(avail_w);
        let out_h = crop_h.min(avail_h);
        if out_w == 0 || out_h == 0 || out_w > width || out_h > height {
            return Err(format!(
                "Invalid RAW develop output dimensions {out_w}x{out_h} for {width}x{height}"
            ));
        }

        let dev_limit_bytes = (self
            .max_storage_buffer_binding_size
            .min(self.max_buffer_size)
            .min(MIN_REQUIRED_BUFFER_BYTES))
            & !3u64;
        let strip_rows = compute_develop_strip_rows(
            out_w,
            out_h,
            dev_scratch.dev_rgba_byte_size.min(dev_limit_bytes),
        )?;

        let r_idx = dev_params.layout.r.1 * 2 + dev_params.layout.r.0;
        let g1_idx = dev_params.layout.g1.1 * 2 + dev_params.layout.g1.0;
        let g2_idx = dev_params.layout.g2.1 * 2 + dev_params.layout.g2.0;
        let b_idx = dev_params.layout.b.1 * 2 + dev_params.layout.b.0;

        let black_r = dev_params.black_bayer[r_idx] as f32;
        let black_g1 = dev_params.black_bayer[g1_idx] as f32;
        let black_g2 = dev_params.black_bayer[g2_idx] as f32;
        let black_b = dev_params.black_bayer[b_idx] as f32;
        let black_g = 0.5 * (black_g1 + black_g2);

        let white_r = dev_params.white_bayer[r_idx] as f32;
        let white_g =
            0.5 * (dev_params.white_bayer[g1_idx] + dev_params.white_bayer[g2_idx]) as f32;
        let white_b = dev_params.white_bayer[b_idx] as f32;

        let inv_range_r = 1.0 / (white_r - black_r).max(1.0);
        let inv_range_g = 1.0 / (white_g - black_g).max(1.0);
        let inv_range_b = 1.0 / (white_b - black_b).max(1.0);

        let effective_wb = crate::wb::wb_coeffs_for_kelvin(
            dev_params.wb_coeffs,
            dev_params.xyz_to_cam,
            wb_temp_kelvin,
        );
        let wb_g_norm = if effective_wb[1].is_finite() && effective_wb[1] > 0.0 {
            effective_wb[1]
        } else {
            1.0
        };
        let wb_r = if effective_wb[0].is_finite() && effective_wb[0] > 0.0 {
            effective_wb[0] / wb_g_norm
        } else {
            1.0
        };
        let wb_g = 1.0f32;
        let wb_b = if effective_wb[2].is_finite() && effective_wb[2] > 0.0 {
            effective_wb[2] / wb_g_norm
        } else {
            1.0
        };

        let min_white = dev_params
            .white_bayer
            .iter()
            .copied()
            .filter(|v| v.is_finite() && *v > 0.0)
            .fold(f64::INFINITY, f64::min);
        let clip_thresh = if min_white.is_finite() {
            (min_white * 0.99).floor().max(1.0) as f32
        } else {
            16383.0
        };

        let base_ev = if exposure_ev.is_finite() {
            exposure_ev
        } else {
            0.0
        };

        let oetf_mode = match dst_color_space {
            ColorSpace::AdobeRgb => 1u32,
            ColorSpace::Srgb | ColorSpace::DisplayP3 => 0u32,
        };

        let valid_cube = self.cube_lut.as_deref().filter(|l| {
            l.size >= 2
                && l.shaper_gamma.is_finite()
                && l.shaper_gamma > 0.0
                && l.data_rgba.len() == (l.size as usize).pow(3) * 4
                && l.data_rgba.len() <= self.cube_lut_cap_floats
        });

        let use_cube_opt = match color_mode {
            DevelopColorMode::Auto | DevelopColorMode::CubeLut => valid_cube,
            DevelopColorMode::Dcp | DevelopColorMode::Linear => None,
        };
        let dcp_opt = if use_cube_opt.is_none()
            && matches!(color_mode, DevelopColorMode::Auto | DevelopColorMode::Dcp)
        {
            self.dcp_profile.as_deref()
        } else {
            None
        };

        let (
            active_mode,
            exposure_scale,
            m0,
            m1,
            m2,
            use_dcp_u32,
            look_h_divs,
            look_s_divs,
            look_v_divs,
            look_encoding,
            has_tone_curve,
            use_cube_lut,
            cube_size,
            dst_is_srgb,
            cube_shaper_inv_gamma,
            p0,
            p1,
            p2,
            s2d0,
            s2d1,
            s2d2,
        ) = if let Some(cube) = use_cube_opt {
            let ev = base_ev.clamp(-10.0, 10.0);
            let exp_scale = 2.0f32.powf(ev);
            let s2d = srgb_to_dst_matrix(dst_color_space);
            (
                DevelopColorMode::CubeLut,
                exp_scale,
                [1.0, 0.0, 0.0, 0.0],
                [0.0, 1.0, 0.0, 0.0],
                [0.0, 0.0, 1.0, 0.0],
                0u32,
                0u32,
                0u32,
                0u32,
                0u32,
                0u32,
                1u32,
                cube.size,
                u32::from(dst_color_space == ColorSpace::Srgb),
                1.0 / cube.shaper_gamma,
                [1.0, 0.0, 0.0, 0.0],
                [0.0, 1.0, 0.0, 0.0],
                [0.0, 0.0, 1.0, 0.0],
                [s2d[0][0], s2d[0][1], s2d[0][2], 0.0],
                [s2d[1][0], s2d[1][1], s2d[1][2], 0.0],
                [s2d[2][0], s2d[2][1], s2d[2][2], 0.0],
            )
        } else if let Some(dcp) = dcp_opt {
            let resolved = dcp.compute_dcp_matrices(effective_wb, dst_color_space);
            let offset_ev = if dcp.baseline_exposure_offset.is_finite() {
                dcp.baseline_exposure_offset
            } else {
                0.0
            };
            let ev = (base_ev + offset_ev).clamp(-10.0, 10.0);
            let exp_scale = 2.0f32.powf(ev);

            let has_look = !dcp.look_table_data.is_empty()
                && dcp.look_table_dims[0] > 0
                && dcp.look_table_dims[1] > 0
                && dcp.look_table_dims[2] > 0
                && dcp.look_table_data.len() <= self.look_table_cap_floats;
            let [lh, ls, lv] = if has_look {
                dcp.look_table_dims
            } else {
                [0, 0, 0]
            };
            let has_tc = u32::from(dcp.has_tone_curve && dcp.tone_curve_lut.len() == 1024);
            let cm = resolved.cam_to_prophoto;
            let pm = resolved.prophoto_to_dst;
            (
                DevelopColorMode::Dcp,
                exp_scale,
                [cm[0][0], cm[0][1], cm[0][2], 0.0],
                [cm[1][0], cm[1][1], cm[1][2], 0.0],
                [cm[2][0], cm[2][1], cm[2][2], 0.0],
                1u32,
                lh,
                ls,
                lv,
                dcp.look_table_encoding,
                has_tc,
                0u32,
                0u32,
                0u32,
                0.0f32,
                [pm[0][0], pm[0][1], pm[0][2], 0.0],
                [pm[1][0], pm[1][1], pm[1][2], 0.0],
                [pm[2][0], pm[2][1], pm[2][2], 0.0],
                [1.0, 0.0, 0.0, 0.0],
                [0.0, 1.0, 0.0, 0.0],
                [0.0, 0.0, 1.0, 0.0],
            )
        } else {
            let ev = base_ev.clamp(-10.0, 10.0);
            let exp_scale = 2.0f32.powf(ev);
            let mat = cam_to_dst_rgb_matrix(dev_params.cam_to_xyz_norm, dst_color_space);
            (
                DevelopColorMode::Linear,
                exp_scale,
                [mat[0][0], mat[0][1], mat[0][2], 0.0],
                [mat[1][0], mat[1][1], mat[1][2], 0.0],
                [mat[2][0], mat[2][1], mat[2][2], 0.0],
                0u32,
                0u32,
                0u32,
                0u32,
                0u32,
                0u32,
                0u32,
                0u32,
                0u32,
                0.0f32,
                [1.0, 0.0, 0.0, 0.0],
                [0.0, 1.0, 0.0, 0.0],
                [0.0, 0.0, 1.0, 0.0],
                [1.0, 0.0, 0.0, 0.0],
                [0.0, 1.0, 0.0, 0.0],
                [0.0, 0.0, 1.0, 0.0],
            )
        };

        let encode_pos = |p: (usize, usize)| -> u32 { (p.0 as u32) | ((p.1 as u32) << 1) };

        let mut gpu_dev_params = GpuDevelopParams {
            width: width as u32,
            height: height as u32,
            out_w: out_w as u32,
            out_h: out_h as u32,
            crop_x: crop_x as u32,
            crop_y: crop_y as u32,
            r_pos: encode_pos(dev_params.layout.r),
            g1_pos: encode_pos(dev_params.layout.g1),
            g2_pos: encode_pos(dev_params.layout.g2),
            b_pos: encode_pos(dev_params.layout.b),
            oetf_mode,
            show_clip: u32::from(show_clip),
            black_r,
            black_g1,
            black_g2,
            black_b,
            inv_range_r,
            inv_range_g,
            inv_range_b,
            exposure_scale,
            wb_r,
            wb_g,
            wb_b,
            clip_thresh,
            m0,
            m1,
            m2,
            use_dcp: use_dcp_u32,
            look_h_divs,
            look_s_divs,
            look_v_divs,
            look_encoding,
            has_tone_curve,
            row_offset: 0,
            strip_h: 0,
            use_cube_lut,
            cube_size,
            dst_is_srgb,
            cube_shaper_inv_gamma,
            p0,
            p1,
            p2,
            s2d0,
            s2d1,
            s2d2,
            tone_contrast: tone.contrast,
            tone_highlights: tone.highlights,
            tone_shadows: tone.shadows,
            tone_whites: tone.whites,
            tone_blacks: tone.blacks,
            tone_pad0: 0,
            tone_pad1: 0,
            tone_pad2: 0,
        };

        let total_out_bytes = out_w
            .checked_mul(out_h)
            .and_then(|px| px.checked_mul(4))
            .ok_or_else(|| "RAW develop output size overflow".to_string())?;
        let mut rgba = vec![0u8; total_out_bytes];
        let mut row_offset = 0usize;
        while row_offset < out_h {
            let strip_h = (out_h - row_offset).min(strip_rows);
            gpu_dev_params.row_offset = row_offset as u32;
            gpu_dev_params.strip_h = strip_h as u32;
            self.queue
                .write_buffer(&self.dev_params_buf, 0, bytemuck::bytes_of(&gpu_dev_params));

            let strip_byte_size = (strip_h * out_w * 4) as u64;
            let mut encoder = self
                .device
                .create_command_encoder(&wgpu::CommandEncoderDescriptor {
                    label: Some("develop_raw_encoder"),
                });
            {
                let mut pass = encoder.begin_compute_pass(&wgpu::ComputePassDescriptor {
                    label: Some("pass_develop_raw"),
                    timestamp_writes: None,
                });
                pass.set_pipeline(&self.pipe_develop_raw);
                pass.set_bind_group(0, bg_develop_raw, &[]);
                pass.dispatch_workgroups(
                    (out_w as u32).div_ceil(16),
                    (strip_h as u32).div_ceil(16),
                    1,
                );
            }
            encoder.copy_buffer_to_buffer(
                &dev_scratch.buf_dev_rgba,
                0,
                &dev_scratch.buf_dev_readback,
                0,
                strip_byte_size,
            );
            self.queue.submit(Some(encoder.finish()));

            let dst_start = row_offset * out_w * 4;
            let dst_len = strip_byte_size as usize;
            self.read_staging_buffer(&dev_scratch.buf_dev_readback, |bytes| {
                let n = dst_len.min(bytes.len());
                rgba[dst_start..dst_start + n].copy_from_slice(&bytes[..n]);
            })?;

            row_offset += strip_h;
        }
        let develop_ms = t0.elapsed().as_secs_f64() * 1000.0;

        Ok(RawDevelopOutput {
            width: out_w,
            height: out_h,
            rgba,
            develop_ms,
            active_mode,
        })
    }
}

fn compute_develop_strip_rows(
    out_w: usize,
    out_h: usize,
    max_buffer_bytes: u64,
) -> Result<usize, String> {
    let row_bytes = (out_w as u64)
        .checked_mul(4)
        .ok_or_else(|| "Output row byte size overflow".to_string())?;
    if row_bytes == 0 || out_h == 0 {
        return Err("Invalid zero output dimension for RAW develop".to_string());
    }
    let max_rows = (max_buffer_bytes / row_bytes) as usize;
    if max_rows == 0 {
        return Err(format!(
            "Output row size {row_bytes} bytes exceeds develop buffer limit {max_buffer_bytes}"
        ));
    }
    Ok(max_rows.min(out_h))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn tone_adjustments_clamped_limits_and_sanitizes() {
        let t = ToneAdjustments {
            contrast: 250.0,
            highlights: -250.0,
            shadows: f32::NAN,
            whites: f32::INFINITY,
            blacks: f32::NEG_INFINITY,
        }
        .clamped();
        assert_eq!(t.contrast, 100.0);
        assert_eq!(t.highlights, -100.0);
        assert_eq!(t.shadows, 0.0);
        assert_eq!(t.whites, 0.0);
        assert_eq!(t.blacks, 0.0);

        let keep = ToneAdjustments {
            contrast: 12.5,
            highlights: -40.0,
            shadows: 100.0,
            whites: -100.0,
            blacks: 0.5,
        };
        assert_eq!(keep.clamped(), keep);
    }

    #[test]
    fn tone_adjustments_is_identity() {
        assert!(ToneAdjustments::default().is_identity());
        assert!(ToneAdjustments {
            contrast: 1e-7,
            highlights: -1e-7,
            shadows: f32::NAN,
            whites: f32::INFINITY,
            blacks: 0.0,
        }
        .is_identity());
        assert!(!ToneAdjustments {
            blacks: 0.01,
            ..ToneAdjustments::default()
        }
        .is_identity());
        assert!(!ToneAdjustments {
            contrast: -100.0,
            ..ToneAdjustments::default()
        }
        .is_identity());
    }

    #[test]
    fn gpu_develop_params_size_is_320() {
        assert_eq!(size_of::<GpuDevelopParams>(), 320);
        assert_eq!(size_of::<GpuDevelopParams>() % 16, 0);
    }

    fn reflect_dev_idx_cpu(i: isize, len: usize) -> usize {
        if len <= 1 {
            return 0;
        }
        if len == 2 {
            return (i & 1) as usize;
        }
        let max_i = (len - 1) as isize;
        let mut idx = i;
        if idx < 0 {
            idx = -idx;
        }
        if idx > max_i {
            idx = 2 * max_i - idx;
        }
        idx.clamp(0, max_i) as usize
    }

    fn mhc_demosaic_site_cpu(
        raw: &[u16],
        width: usize,
        height: usize,
        layout: BayerLayout,
        black_bayer: [f32; 4],
        sx: usize,
        sy: usize,
    ) -> [f32; 3] {
        let r_pos = layout.r.0 | (layout.r.1 << 1);
        let g1_pos = layout.g1.0 | (layout.g1.1 << 1);
        let g2_pos = layout.g2.0 | (layout.g2.1 << 1);
        let b_pos = layout.b.0 | (layout.b.1 << 1);

        let sample_bs = |ix: isize, iy: isize| -> f32 {
            let ux = reflect_dev_idx_cpu(ix, width);
            let uy = reflect_dev_idx_cpu(iy, height);
            let v = raw[uy * width + ux] as f32;
            let phase = (ux & 1) | ((uy & 1) << 1);
            let blk = if phase == r_pos {
                black_bayer[r_pos]
            } else if phase == g1_pos {
                black_bayer[g1_pos]
            } else if phase == g2_pos {
                black_bayer[g2_pos]
            } else {
                black_bayer[b_pos]
            };
            (v - blk).max(0.0)
        };

        let ix = sx as isize;
        let iy = sy as isize;
        let phase = (sx & 1) | ((sy & 1) << 1);
        let c00 = sample_bs(ix, iy);
        let l1 = sample_bs(ix - 1, iy);
        let r1 = sample_bs(ix + 1, iy);
        let u1 = sample_bs(ix, iy - 1);
        let d1 = sample_bs(ix, iy + 1);
        let ul = sample_bs(ix - 1, iy - 1);
        let ur = sample_bs(ix + 1, iy - 1);
        let dl = sample_bs(ix - 1, iy + 1);
        let dr = sample_bs(ix + 1, iy + 1);
        let l2 = sample_bs(ix - 2, iy);
        let r2 = sample_bs(ix + 2, iy);
        let u2 = sample_bs(ix, iy - 2);
        let d2 = sample_bs(ix, iy + 2);

        let axial1_sum = l1 + r1 + u1 + d1;
        let diag1_sum = ul + ur + dl + dr;
        let axial2_sum = l2 + r2 + u2 + d2;

        if phase == r_pos {
            let g = (4.0 * c00 + 2.0 * axial1_sum - axial2_sum) * 0.125;
            let b = (12.0 * c00 + 4.0 * diag1_sum - 3.0 * axial2_sum) * 0.0625;
            [c00, g, b]
        } else if phase == b_pos {
            let g = (4.0 * c00 + 2.0 * axial1_sum - axial2_sum) * 0.125;
            let r = (12.0 * c00 + 4.0 * diag1_sum - 3.0 * axial2_sum) * 0.0625;
            [r, g, c00]
        } else {
            let in_r_row = (sy & 1) == layout.r.1;
            let h = (10.0 * c00 + 8.0 * (l1 + r1) - 2.0 * (diag1_sum + l2 + r2) + (u2 + d2))
                * 0.0625;
            let v = (10.0 * c00 + 8.0 * (u1 + d1) - 2.0 * (diag1_sum + u2 + d2) + (l2 + r2))
                * 0.0625;
            if in_r_row {
                [h, c00, v]
            } else {
                [v, c00, h]
            }
        }
    }

    #[test]
    fn test_compute_develop_strip_rows_z8() {
        let limit = 128 * 1024 * 1024;
        let strip_rows = compute_develop_strip_rows(8256, 5504, limit).unwrap();
        assert_eq!(strip_rows, 4064);
        assert!((strip_rows as u64) * 8256 * 4 <= limit);
        assert_eq!(compute_develop_strip_rows(4288, 2848, limit).unwrap(), 2848);
    }

    #[test]
    fn test_mhc_demosaic_flat_and_border_reflection() {
        let layout = BayerLayout {
            r: (0, 0),
            g1: (1, 0),
            g2: (0, 1),
            b: (1, 1),
        };
        let black = [100.0, 102.0, 104.0, 106.0];
        let w = 8;
        let h = 8;
        let mut raw = vec![0u16; w * h];
        for y in 0..h {
            for x in 0..w {
                let p = (x & 1) | ((y & 1) << 1);
                let val = match p {
                    0 => 100 + 500,
                    1 => 102 + 800,
                    2 => 104 + 800,
                    _ => 106 + 300,
                };
                raw[y * w + x] = val;
            }
        }
        // Check all sites including borders (0,0) and (7,7) and odd crop offsets
        for sy in 0..h {
            for sx in 0..w {
                let rgb = mhc_demosaic_site_cpu(&raw, w, h, layout, black, sx, sy);
                assert!((rgb[0] - 500.0).abs() < 1e-4);
                assert!((rgb[1] - 800.0).abs() < 1e-4);
                assert!((rgb[2] - 300.0).abs() < 1e-4);
            }
        }
    }

    fn gamut_compress_channel_cpu(ach: f32, c: f32, th: f32) -> f32 {
        let d = (ach - c) / ach;
        if d > th {
            let pwr = 1.2_f32;
            let s = 1.0 - th;
            let x = d - th;
            let dc = th + x / (1.0 + (x / s).powf(pwr)).powf(1.0 / pwr);
            ach * (1.0 - dc)
        } else {
            c
        }
    }

    fn gamut_compress_dst_cpu(rgb: [f32; 3]) -> [f32; 3] {
        let ach = rgb[0].max(rgb[1].max(rgb[2]));
        if ach <= 1e-6 {
            return [rgb[0].max(0.0), rgb[1].max(0.0), rgb[2].max(0.0)];
        }
        [
            gamut_compress_channel_cpu(ach, rgb[0], 0.85),
            gamut_compress_channel_cpu(ach, rgb[1], 0.93),
            gamut_compress_channel_cpu(ach, rgb[2], 0.93),
        ]
    }

    #[test]
    fn test_gamut_compress_neutral_and_in_gamut_unchanged() {
        let grays = [[0.01, 0.01, 0.01], [0.5, 0.5, 0.5], [1.0, 1.0, 1.0]];
        for g in grays {
            let out = gamut_compress_dst_cpu(g);
            assert_eq!(out, g);
        }

        // In-gamut saturated colors where d <= th for each channel
        let in_gamut = [
            [0.2, 0.5, 0.8],   // d_r = 0.75 <= 0.85, d_g = 0.375 <= 0.93
            [0.15, 0.07, 1.0], // exact thresholds d_r = 0.85, d_g = 0.93
            [0.9, 0.3, 0.08],  // d_g = 0.667, d_b = 0.911 <= 0.93
        ];
        for c in in_gamut {
            let out = gamut_compress_dst_cpu(c);
            for i in 0..3 {
                assert!((out[i] - c[i]).abs() < 1e-6);
            }
        }
    }

    #[test]
    fn test_gamut_compress_negative_r_blue_highlight() {
        let out = gamut_compress_dst_cpu([-0.12, 0.19, 1.09]);
        assert!(out.iter().all(|v| v.is_finite()));
        assert!(out[0] > 0.0, "expected compressed r > 0.0, got {}", out[0]);
        assert!(
            (out[1] - 0.19).abs() < 1e-6,
            "expected g preserved, got {}",
            out[1]
        );
        assert_eq!(out[2], 1.09);
    }

    #[test]
    fn test_gamut_compress_zero_and_negative_inputs() {
        for inp in [
            [0.0, 0.0, 0.0],
            [-0.1, -0.2, -0.3],
            [1e-7, -0.5, 0.0],
        ] {
            let out = gamut_compress_dst_cpu(inp);
            for v in out {
                assert!(v.is_finite());
                assert!(v >= 0.0);
            }
        }
        assert_eq!(gamut_compress_dst_cpu([0.0, 0.0, 0.0]), [0.0, 0.0, 0.0]);
        assert_eq!(gamut_compress_dst_cpu([-0.1, -0.2, -0.3]), [0.0, 0.0, 0.0]);
    }

    #[test]
    fn test_gamut_compress_continuity_and_monotonicity() {
        let eps = 1e-4_f32;
        for (channel_idx, th) in [(0usize, 0.85_f32), (1usize, 0.93_f32), (2usize, 0.93_f32)] {
            let ach = 1.0_f32;
            let c_th = ach * (1.0 - th);

            let make_rgb = |c: f32| -> [f32; 3] {
                let mut rgb = [ach; 3];
                rgb[channel_idx] = c;
                rgb
            };

            let out_at = gamut_compress_dst_cpu(make_rgb(c_th))[channel_idx];
            let out_above = gamut_compress_dst_cpu(make_rgb(c_th + eps))[channel_idx];
            let out_below = gamut_compress_dst_cpu(make_rgb(c_th - eps))[channel_idx];

            // C0 and C1 slope continuity at d = th
            assert!((out_above - out_at).abs() < 2.0 * eps);
            assert!((out_at - out_below).abs() < 2.0 * eps);
            let slope_below = (out_at - out_below) / eps;
            assert!(
                (slope_below - 1.0).abs() < 1e-2,
                "expected C1 slope ~1.0 at threshold, got {}",
                slope_below
            );

            // Strict monotonicity as input decreases below ach * (1.0 - th)
            let mut prev = out_at;
            for step in 1..=20 {
                let c = c_th - (step as f32) * 0.05;
                let curr = gamut_compress_dst_cpu(make_rgb(c))[channel_idx];
                assert!(curr.is_finite());
                assert!(curr > 0.0);
                assert!(
                    curr < prev,
                    "expected strict monotonicity at step {}: curr={} >= prev={}",
                    step,
                    curr,
                    prev
                );
                prev = curr;
            }
        }
    }

    fn soft_cap_cpu(x: f32, knee: f32, limit: f32) -> f32 {
        if x <= knee {
            return x;
        }
        let span = limit - knee;
        let d = x - knee;
        knee + span * d / (d + span)
    }

    #[test]
    fn test_soft_cap_below_or_equal_knee_unchanged() {
        for (knee, limit) in [(1.05_f32, 1.20_f32), (1.02_f32, 1.06_f32)] {
            for x in [0.0_f32, 0.5, 1.0, knee] {
                assert_eq!(soft_cap_cpu(x, knee, limit), x);
            }
        }
    }

    #[test]
    fn test_soft_cap_continuity_and_derivative_at_knee() {
        let eps = 1e-4_f32;
        for (knee, limit) in [(1.05_f32, 1.20_f32), (1.02_f32, 1.06_f32)] {
            let y_at = soft_cap_cpu(knee, knee, limit);
            let y_below = soft_cap_cpu(knee - eps, knee, limit);
            let y_above = soft_cap_cpu(knee + eps, knee, limit);

            assert!((y_at - knee).abs() < 1e-7);
            assert!((y_at - y_below).abs() < 2.0 * eps);
            assert!((y_above - y_at).abs() < 2.0 * eps);

            let left_slope = (y_at - y_below) / eps;
            let right_slope = (y_above - y_at) / eps;
            assert!((left_slope - 1.0).abs() < 1e-2);
            assert!((right_slope - 1.0).abs() < 1e-2);
        }
    }

    #[test]
    fn test_soft_cap_monotonic_and_bounded_for_z8_dcp_spikes() {
        // Extreme Nikon Z 8 Camera Standard DCP dS values with (1.05, 1.20)
        let ds_samples = [1.05_f32, 1.20, 1.60, 2.30, 3.10];
        let mut prev_ds = soft_cap_cpu(0.9_f32, 1.05, 1.20);
        for &ds in &ds_samples {
            let capped = soft_cap_cpu(ds, 1.05, 1.20);
            assert!(capped.is_finite());
            assert!(capped > prev_ds);
            assert!(capped < 1.20);
            prev_ds = capped;
        }
        assert!(soft_cap_cpu(2.30, 1.05, 1.20) < 1.20);
        assert!(soft_cap_cpu(3.10, 1.05, 1.20) < 1.20);

        // Extreme Nikon Z 8 Camera Standard DCP dV values with (1.02, 1.06)
        let dv_samples = [1.02_f32, 1.10, 1.20, 1.28, 1.47];
        let mut prev_dv = soft_cap_cpu(0.9_f32, 1.02, 1.06);
        for &dv in &dv_samples {
            let capped = soft_cap_cpu(dv, 1.02, 1.06);
            assert!(capped.is_finite());
            assert!(capped > prev_dv);
            assert!(capped < 1.06);
            prev_dv = capped;
        }
        assert!(soft_cap_cpu(1.28, 1.02, 1.06) < 1.06);
        assert!(soft_cap_cpu(1.47, 1.02, 1.06) < 1.06);
    }

    #[test]
    fn test_choose_raw_slot_action_respects_pin_and_lru() {
        let a = RawSlotKey {
            path: PathBuf::from("DSC_0001.NEF"),
            black_level_fix: true,
        };
        let b = RawSlotKey {
            path: PathBuf::from("DSC_0002.NEF"),
            black_level_fix: true,
        };
        let c = RawSlotKey {
            path: PathBuf::from("DSC_0003.NEF"),
            black_level_fix: true,
        };

        // Under capacity pushes a new slot.
        assert_eq!(
            choose_raw_slot_action(&[(Some(&a), 1)], 2, Some(&b), Some(&a)),
            SlotAction::PushNew
        );

        // Matching key reuses existing slot.
        assert_eq!(
            choose_raw_slot_action(&[(Some(&a), 1), (Some(&b), 2)], 2, Some(&a), Some(&a)),
            SlotAction::Reuse(0)
        );

        // At capacity (2 slots), pinned slot `a` (even with oldest seq=1) must NEVER be evicted.
        assert_eq!(
            choose_raw_slot_action(&[(Some(&a), 1), (Some(&b), 2)], 2, Some(&c), Some(&a)),
            SlotAction::Evict(1)
        );

        // At capacity (3 slots), evicts LRU unpinned slot (`b`, seq=2) over newer (`c`, seq=3) and pinned (`a`, seq=1).
        let d = RawSlotKey {
            path: PathBuf::from("DSC_0004.NEF"),
            black_level_fix: true,
        };
        assert_eq!(
            choose_raw_slot_action(
                &[(Some(&a), 1), (Some(&b), 2), (Some(&c), 3)],
                3,
                Some(&d),
                Some(&a),
            ),
            SlotAction::Evict(1)
        );

        // Anonymous upload reuses existing anonymous slot.
        assert_eq!(
            choose_raw_slot_action(&[(Some(&a), 1), (None, 2)], 2, None, Some(&a)),
            SlotAction::Reuse(1)
        );
    }

    #[test]
    fn apply_bl_thresholds_matches_shader_quadrant_rule() {
        let mut pixels = vec![
            1006, 1006, 1008, 1005, // row 0: q0, q1, q0, q1
            1007, 1007, 1006, 65535, // row 1: q2, q3, q2, q3
        ];
        apply_bl_thresholds_in_place(&mut pixels, 4, 2, [1007, 0, 1006, 65535]);
        assert_eq!(
            pixels,
            vec![
                1007, 1006, 1008, 1005, // q0: 1006<=1007 -> 1007, 1008 unchanged; q1=0 unchanged
                1007, 1008, 1007, 65535, // q2: 1007>1006 unchanged, 1006<=1006 -> 1007; q3: 1007->1008, 65535 saturates
            ]
        );
    }

    #[test]
    fn focus_v12_wgsl_parses_and_validates_with_naga() {
        let module = wgpu::naga::front::wgsl::parse_str(include_str!("focus_v12.wgsl"))
            .expect("focus_v12.wgsl failed WGSL parsing");
        let mut validator = wgpu::naga::valid::Validator::new(
            wgpu::naga::valid::ValidationFlags::all(),
            wgpu::naga::valid::Capabilities::empty(),
        );
        validator
            .validate(&module)
            .expect("focus_v12.wgsl failed naga validation");
    }

    #[test]
    fn gpu_focus_merged_passes_match_cpu_reference() {
        // Headless Windows CI only exposes Microsoft Basic Render Driver (WARP),
        // which crashes with STATUS_ACCESS_VIOLATION on compute pipeline tests.
        if cfg!(windows) && std::env::var_os("CI").is_some() {
            return;
        }
        let Ok(mut gpu) = FocusGpuEngine::new() else {
            return;
        };
        let mut params = FocusParams::default();
        params.noise_override = Some((0.5, 25.0));
        let ref_stats =
            crate::focus::compute_reference_stats(&params).expect("compute reference stats");
        let layout = BayerLayout {
            r: (0, 0),
            g1: (1, 0),
            g2: (0, 1),
            b: (1, 1),
        };
        let (w, h) = (512usize, 512usize);
        let mut raw = vec![0u16; w * h];
        // Synthetic textured Bayer scene with sharp high-contrast regions + deterministic noise
        let mut rng: u64 = 0x5EED_CAFE_1234_5678;
        for y in 0..h {
            for x in 0..w {
                rng = rng.wrapping_mul(6364136223846793005).wrapping_add(1442695040888963407);
                let noise = ((rng >> 54) as i32) - 512;
                let base = if (x / 24 + y / 24) % 2 == 0 {
                    3000i32
                } else {
                    8500i32
                };
                raw[y * w + x] = (base + (noise / 8)).clamp(1000, 15000) as u16;
            }
        }
        let black = [1000.0; 4];
        let white = [16383.0; 4];

        let cpu = crate::focus::analyze_image(
            &raw,
            w,
            h,
            layout,
            black,
            white,
            None,
            None,
            &ref_stats,
            &params,
        )
        .expect("CPU focus analysis");
        let (gpu_res, _timing) = gpu
            .analyze_image_u16(
                &raw, w, h, layout, black, white, None, None, &ref_stats, &params,
            )
            .expect("GPU focus analysis");

        assert_eq!(cpu.grid_w, gpu_res.grid_w);
        assert_eq!(cpu.grid_h, gpu_res.grid_h);
        assert_eq!(cpu.cells.len(), gpu_res.cells.len());
        assert!(
            cpu.cells.iter().any(|c| c.n_r > 0),
            "expected synthetic scene to produce non-empty valid cells"
        );
        let order_g = crate::focus::Order::G.idx();
        for (idx, (cc, gc)) in cpu.cells.iter().zip(gpu_res.cells.iter()).enumerate() {
            assert_eq!(
                cc.n_r, gc.n_r,
                "cell {idx} n_r mismatch: cpu={}, gpu={}",
                cc.n_r, gc.n_r
            );
            assert_eq!(
                cc.clip_px, gc.clip_px,
                "cell {idx} clip_px mismatch: cpu={}, gpu={}",
                cc.clip_px, gc.clip_px
            );
            // CPU CellData.clumps counts 8-connected BFS edge clumps, while GPU stores
            // per-cell edge_px; every clump touching a cell contributes >= 1 edge pixel.
            assert_eq!(
                cc.clumps > 0,
                gc.clumps > 0,
                "cell {idx} edge presence mismatch: cpu_clumps={}, gpu_edge_px={}",
                cc.clumps,
                gc.clumps
            );
            assert!(
                gc.clumps >= cc.clumps,
                "cell {idx} expected gpu_edge_px >= cpu_clumps: cpu_clumps={}, gpu_edge_px={}",
                cc.clumps,
                gc.clumps
            );
            let sg_tol = cc.s_g.abs() * 1e-4 + 1e-2;
            assert!(
                (cc.s_g - gc.s_g).abs() <= sg_tol,
                "cell {idx} s_g mismatch: cpu={}, gpu={}, tol={sg_tol}",
                cc.s_g,
                gc.s_g
            );
            for b in 0..3 {
                let c_se = cc.bands[order_g][b].s_e;
                let g_se = gc.bands[order_g][b].s_e;
                let tol = c_se.abs() * 1e-4 + 1e-2;
                assert!(
                    (c_se - g_se).abs() <= tol,
                    "cell {idx} band {b} s_e mismatch: cpu={c_se}, gpu={g_se}, tol={tol}"
                );
            }
        }
    }

    #[ignore]
    #[test]
    fn windows_uma_cache_and_focus_readback_benchmark() {
        use crate::cache_policy::{
            detect_total_system_ram_bytes, estimate_gpu_slot_bytes, prefetch_plan,
            CacheBudgetPolicy, DEFAULT_TYPICAL_GPU_SLOT_BYTES,
        };
        use crate::decode::{decode_raw_file, prefetch_candidates};
        use crate::focus::compute_reference_stats;
        use crate::gpu_raw::{decide_slot_ring_evictions, SlotRingPlan};
        use std::path::Path;

        fn collect_raw_files(dir: &std::path::Path) -> Vec<(PathBuf, u64)> {
            let exts = [
                "nef", "nrw", "arw", "cr2", "cr3", "orf", "dng", "raf", "rw2",
            ];
            let Ok(rd) = std::fs::read_dir(dir) else {
                return Vec::new();
            };
            let mut files = Vec::new();
            for entry in rd.flatten() {
                let path = entry.path();
                if !path.is_file() {
                    continue;
                }
                let ok_ext = path
                    .extension()
                    .and_then(|e| e.to_str())
                    .is_some_and(|e| exts.iter().any(|k| k.eq_ignore_ascii_case(e)));
                if ok_ext {
                    let size = entry.metadata().map(|m| m.len()).unwrap_or(0);
                    files.push((path, size));
                }
            }
            files.sort_by(|a, b| b.1.cmp(&a.1).then_with(|| a.0.cmp(&b.0)));
            files
        }

        fn summarize_metrics(an: &FocusAnalysis) -> (f64, f64, f64) {
            let oi = Order::G.idx();
            let af_median = an.af[oi].aggregate.ln_r.unwrap_or(0.0);
            let mut vals: Vec<f64> = an.frame[oi]
                .cell_frame_ln_r
                .iter()
                .flatten()
                .copied()
                .filter(|v| v.is_finite())
                .collect();
            vals.sort_by(|a, b| b.total_cmp(a));
            let top10_median = if vals.is_empty() {
                0.0
            } else {
                let n = (vals.len() / 10).max(1);
                let top = &vals[..n];
                if top.len() % 2 == 1 {
                    top[top.len() / 2]
                } else {
                    0.5 * (top[top.len() / 2 - 1] + top[top.len() / 2])
                }
            };
            let valid_cells = an.frame[oi].cell_frame_ln_r.iter().flatten().count().max(1);
            let sharp_fraction = an.frame[oi].in_focus_cells as f64 / valid_cells as f64;
            (top10_median, af_median, sharp_fraction)
        }

        #[derive(Clone)]
        struct SimPhoto {
            path: PathBuf,
            cpu_bytes: u64,
            gpu_bytes: u64,
        }

        #[derive(Debug)]
        struct SimStats {
            label: &'static str,
            gpu_hits: usize,
            cpu_hits: usize,
            disk_decodes: usize,
            peak_combined_bytes: u64,
            orphan_ui_entries: usize,
        }

        impl SimStats {
            fn gpu_hit_rate(&self, steps: usize) -> f64 {
                self.gpu_hits as f64 / steps.max(1) as f64
            }
            fn cpu_hit_rate(&self, steps: usize) -> f64 {
                self.cpu_hits as f64 / steps.max(1) as f64
            }
        }

        fn simulate_culling_trace(
            label: &'static str,
            photos: &[SimPhoto],
            trace: &[usize],
            policy: CacheBudgetPolicy,
            ui_cap: usize,
            use_new_prefetch: bool,
        ) -> SimStats {
            struct GpuSlotSim {
                path: PathBuf,
                seq: u64,
                bytes: u64,
            }
            struct CpuEntrySim {
                path: PathBuf,
                seq: u64,
                bytes: u64,
            }
            struct UiEntrySim {
                idx: usize,
                path: PathBuf,
            }

            let mut gpu_slots: Vec<GpuSlotSim> = Vec::new();
            let mut cpu_entries: Vec<CpuEntrySim> = Vec::new();
            let mut ui_entries: Vec<UiEntrySim> = Vec::new();
            let mut seq: u64 = 1;
            let mut gpu_hits = 0usize;
            let mut cpu_hits = 0usize;
            let mut disk_decodes = 0usize;
            let mut peak_combined_bytes = 0u64;
            let mut orphan_ui_entries = 0usize;
            let mut prev_pos: Option<usize> = None;
            let mut last_dir: i8 = 1;

            let mut record_peak = |g: &[GpuSlotSim], c: &[CpuEntrySim]| {
                let gb: u64 = g.iter().map(|s| s.bytes).sum();
                let cb: u64 = c.iter().map(|e| e.bytes).sum();
                peak_combined_bytes = peak_combined_bytes.max(gb + cb);
            };

            let touch_ui = |ui: &mut Vec<UiEntrySim>,
                            gpu: &[GpuSlotSim],
                            cur: usize,
                            target_idx: usize,
                            path: &Path| {
                if !ui.iter().any(|u| u.path == path) {
                    if ui.len() >= ui_cap {
                        if let Some((v_idx, _)) = ui.iter().enumerate().max_by_key(|(_, u)| {
                            let in_gpu = gpu.iter().any(|g| g.path == u.path);
                            (u8::from(!in_gpu), u.idx.abs_diff(cur))
                        }) {
                            ui.remove(v_idx);
                        }
                    }
                    ui.push(UiEntrySim {
                        idx: target_idx,
                        path: path.to_path_buf(),
                    });
                }
            };

            let insert_cpu = |cpu: &mut Vec<CpuEntrySim>,
                              seq: &mut u64,
                              path: &Path,
                              bytes: u64,
                              pinned: Option<&Path>| {
                *seq += 1;
                if let Some(e) = cpu.iter_mut().find(|e| e.path == path) {
                    e.seq = *seq;
                    e.bytes = bytes;
                    return;
                }
                while cpu.len() >= policy.cpu_max_entries.max(1)
                    || (cpu.iter().map(|e| e.bytes).sum::<u64>() + bytes > policy.cpu_max_bytes
                        && !cpu.is_empty())
                {
                    let victim = cpu
                        .iter()
                        .enumerate()
                        .filter(|(_, e)| pinned != Some(e.path.as_path()))
                        .min_by_key(|(_, e)| e.seq)
                        .map(|(i, _)| i);
                    let Some(v) = victim else {
                        break;
                    };
                    cpu.remove(v);
                }
                if cpu.len() < policy.cpu_max_entries.max(1)
                    && (cpu.iter().map(|e| e.bytes).sum::<u64>() + bytes <= policy.cpu_max_bytes
                        || cpu.is_empty())
                {
                    cpu.push(CpuEntrySim {
                        path: path.to_path_buf(),
                        seq: *seq,
                        bytes,
                    });
                }
            };

            let insert_gpu = |gpu: &mut Vec<GpuSlotSim>,
                              cpu: &mut Vec<CpuEntrySim>,
                              seq: &mut u64,
                              path: &Path,
                              bytes: u64,
                              pinned: Option<&Path>,
                              pin_incoming: bool| {
                *seq += 1;
                let meta: Vec<(&Path, u64, u64)> = gpu
                    .iter()
                    .map(|s| (s.path.as_path(), s.seq, s.bytes))
                    .collect();
                match decide_slot_ring_evictions(
                    &meta,
                    &policy,
                    path,
                    bytes,
                    pinned,
                    pin_incoming,
                ) {
                    SlotRingPlan::SkipPinned => {}
                    SlotRingPlan::Replace {
                        replace_idx,
                        mut extra_evict_indices,
                    } => {
                        gpu[replace_idx].seq = *seq;
                        gpu[replace_idx].bytes = bytes;
                        extra_evict_indices.sort_unstable_by(|a, b| b.cmp(a));
                        extra_evict_indices.dedup();
                        for idx in extra_evict_indices {
                            if idx != replace_idx && idx < gpu.len() {
                                gpu.remove(idx);
                            }
                        }
                        if policy.dedup_cpu_on_gpu_upload {
                            cpu.retain(|e| e.path != path);
                        }
                    }
                    SlotRingPlan::Insert { mut evict_indices } => {
                        evict_indices.sort_unstable_by(|a, b| b.cmp(a));
                        evict_indices.dedup();
                        for idx in evict_indices {
                            gpu.remove(idx);
                        }
                        gpu.push(GpuSlotSim {
                            path: path.to_path_buf(),
                            seq: *seq,
                            bytes,
                        });
                        if policy.dedup_cpu_on_gpu_upload {
                            cpu.retain(|e| e.path != path);
                        }
                    }
                }
            };

            for &pos in trace {
                if let Some(prev) = prev_pos {
                    if pos > prev {
                        last_dir = 1;
                    } else if pos < prev {
                        last_dir = -1;
                    }
                }
                prev_pos = Some(pos);
                let cur_photo = &photos[pos];
                touch_ui(&mut ui_entries, &gpu_slots, pos, pos, &cur_photo.path);

                // 1. Access active photo
                if let Some(slot) = gpu_slots.iter_mut().find(|s| s.path == cur_photo.path) {
                    seq += 1;
                    slot.seq = seq;
                    gpu_hits += 1;
                } else if let Some(c_idx) =
                    cpu_entries.iter().position(|e| e.path == cur_photo.path)
                {
                    cpu_hits += 1;
                    seq += 1;
                    cpu_entries[c_idx].seq = seq;
                    insert_gpu(
                        &mut gpu_slots,
                        &mut cpu_entries,
                        &mut seq,
                        &cur_photo.path,
                        cur_photo.gpu_bytes,
                        Some(&cur_photo.path),
                        true,
                    );
                } else {
                    disk_decodes += 1;
                    insert_cpu(
                        &mut cpu_entries,
                        &mut seq,
                        &cur_photo.path,
                        cur_photo.cpu_bytes,
                        Some(&cur_photo.path),
                    );
                    insert_gpu(
                        &mut gpu_slots,
                        &mut cpu_entries,
                        &mut seq,
                        &cur_photo.path,
                        cur_photo.gpu_bytes,
                        Some(&cur_photo.path),
                        true,
                    );
                }
                record_peak(&gpu_slots, &cpu_entries);

                // 2. Run prefetch plan
                let targets: Vec<(usize, bool)> = if use_new_prefetch {
                    let eff = policy.effective_gpu_slots(cur_photo.gpu_bytes);
                    prefetch_plan(pos, photos.len(), last_dir, eff)
                        .into_iter()
                        .map(|t| (t.index, t.want_gpu))
                        .collect()
                } else {
                    let gpu_neighbor_budget = policy.gpu_max_slots.saturating_sub(1);
                    prefetch_candidates(pos, photos.len(), last_dir)
                        .into_iter()
                        .enumerate()
                        .map(|(rank, idx)| (idx, rank < gpu_neighbor_budget))
                        .collect()
                };

                for (t_idx, want_gpu) in targets {
                    let tp = &photos[t_idx];
                    touch_ui(&mut ui_entries, &gpu_slots, pos, t_idx, &tp.path);
                    let in_gpu = gpu_slots.iter().any(|s| s.path == tp.path);
                    let in_cpu = cpu_entries.iter().any(|e| e.path == tp.path);
                    if in_gpu {
                        continue;
                    }
                    if !in_cpu {
                        disk_decodes += 1;
                        insert_cpu(
                            &mut cpu_entries,
                            &mut seq,
                            &tp.path,
                            tp.cpu_bytes,
                            Some(&cur_photo.path),
                        );
                    }
                    if want_gpu {
                        insert_gpu(
                            &mut gpu_slots,
                            &mut cpu_entries,
                            &mut seq,
                            &tp.path,
                            tp.gpu_bytes,
                            Some(&cur_photo.path),
                            false,
                        );
                    }
                    record_peak(&gpu_slots, &cpu_entries);
                }

                for g in &gpu_slots {
                    if !ui_entries.iter().any(|u| u.path == g.path) {
                        orphan_ui_entries += 1;
                    }
                }
            }

            SimStats {
                label,
                gpu_hits,
                cpu_hits,
                disk_decodes,
                peak_combined_bytes,
                orphan_ui_entries,
            }
        }

        let total_ram = detect_total_system_ram_bytes();
        let default_dir = if cfg!(windows) {
            r"E:\rawpicker\sample_raw"
        } else {
            "/mnt/e/rawpicker/sample_raw"
        };
        let bench_dir = std::env::var_os("RAWPICKER_BENCH_DIR")
            .map(PathBuf::from)
            .unwrap_or_else(|| PathBuf::from(default_dir));

        println!("=== UMA Cache & Focus Readback Benchmark ===");
        println!(
            "Detected System RAM: {} bytes ({:.2} GiB)",
            total_ram,
            total_ram as f64 / (1024.0 * 1024.0 * 1024.0)
        );

        let raw_files = collect_raw_files(&bench_dir);
        let mut sample_dims: Vec<(u64, u64)> = Vec::new();

        if let Ok(mut engine) = FocusGpuEngine::new() {
            let policy = CacheBudgetPolicy::for_adapter(engine.adapter_device_type, total_ram);
            println!("Active wgpu Adapter: {}", engine.adapter_info());
            println!("Resolved Policy: {:?}", policy);

            if !raw_files.is_empty() {
                let ref_stats = compute_reference_stats(&FocusParams::default())
                    .expect("compute_reference_stats");
                let focus_params = FocusParams::default();
                for (path, size) in raw_files.iter().take(3) {
                    let dec = decode_raw_file(path)
                        .unwrap_or_else(|e| panic!("failed to decode {}: {e}", path.display()));
                    let pixel_count = dec.width * dec.height;
                    let cpu_bytes = (pixel_count as u64) * 2;
                    let gpu_bytes = estimate_gpu_slot_bytes(
                        dec.width as u32,
                        dec.height as u32,
                        dec.crop_rect.2 as u32,
                        dec.crop_rect.3 as u32,
                        5,
                    );
                    sample_dims.push((cpu_bytes, gpu_bytes));

                    let raw_u32_words = pixel_count.div_ceil(2);
                    let raw_byte_size = (raw_u32_words * size_of::<u32>()) as u64;
                    let raw_buf = engine.device.create_buffer(&wgpu::BufferDescriptor {
                        label: Some("bench_external_raw_buf"),
                        size: raw_byte_size,
                        usage: wgpu::BufferUsages::STORAGE
                            | wgpu::BufferUsages::COPY_DST
                            | wgpu::BufferUsages::COPY_SRC,
                        mapped_at_creation: false,
                    });
                    if pixel_count % 2 == 0 {
                        engine
                            .queue
                            .write_buffer(&raw_buf, 0, bytemuck::cast_slice(&dec.pixels));
                    } else {
                        let mut padded = Vec::with_capacity(pixel_count + 1);
                        padded.extend_from_slice(&dec.pixels);
                        padded.push(0);
                        engine
                            .queue
                            .write_buffer(&raw_buf, 0, bytemuck::cast_slice(&padded));
                    }

                    for bl_on in [false, true] {
                        let bl_thresholds = dec.effective_bl_thresholds(bl_on);
                        let bl_active = bl_thresholds.iter().any(|&t| t > 0);
                        let mut cpu_bl_buf;
                        let cpu_slice: &[u16] = if bl_active {
                            cpu_bl_buf = (*dec.pixels).clone();
                            apply_bl_thresholds_in_place(
                                &mut cpu_bl_buf,
                                dec.width,
                                dec.height,
                                bl_thresholds,
                            );
                            &cpu_bl_buf
                        } else {
                            &dec.pixels
                        };

                        let t_some = Instant::now();
                        let (an_some, tm_some) = engine
                            .analyze_external_raw_buf(
                                &raw_buf,
                                dec.width as u32,
                                dec.height as u32,
                                &dec.dev_params,
                                Some(cpu_slice),
                                bl_thresholds,
                                None,
                                &ref_stats,
                                &focus_params,
                            )
                            .expect("analyze_external_raw_buf(Some)");
                        let ms_some = t_some.elapsed().as_secs_f64() * 1000.0;

                        let t_none = Instant::now();
                        let (an_none, tm_none) = engine
                            .analyze_external_raw_buf(
                                &raw_buf,
                                dec.width as u32,
                                dec.height as u32,
                                &dec.dev_params,
                                None,
                                bl_thresholds,
                                None,
                                &ref_stats,
                                &focus_params,
                            )
                            .expect("analyze_external_raw_buf(None)");
                        let ms_none = t_none.elapsed().as_secs_f64() * 1000.0;

                        let (t10_s, af_s, sh_s) = summarize_metrics(&an_some);
                        let (t10_n, af_n, sh_n) = summarize_metrics(&an_none);
                        assert!(
                            (t10_s - t10_n).abs() <= 1e-5,
                            "top10_median mismatch: some={t10_s} none={t10_n}"
                        );
                        assert!(
                            (af_s - af_n).abs() <= 1e-5,
                            "af_median mismatch: some={af_s} none={af_n}"
                        );
                        assert!(
                            (sh_s - sh_n).abs() <= 1e-5,
                            "sharp_fraction mismatch: some={sh_s} none={sh_n}"
                        );

                        println!(
                            "RAW {} ({} KB, {}x{}, BL-Fix={}): Some(cpu)={:.2}ms (noise={:.2}ms) | None(readback)={:.2}ms (noise={:.2}ms) | top10={:.4} af={:.4} sharp={:.4}",
                            path.file_name().unwrap_or_default().to_string_lossy(),
                            size / 1024,
                            dec.width,
                            dec.height,
                            if bl_on { "ON" } else { "OFF" },
                            ms_some,
                            tm_some.noise_fit_ms,
                            ms_none,
                            tm_none.noise_fit_ms,
                            t10_n,
                            af_n,
                            sh_n,
                        );
                    }
                }
            } else {
                println!(
                    "No RAW files found in {} — skipping live GPU readback timing; running 20-step policy trace simulation.",
                    bench_dir.display()
                );
            }
        } else {
            println!("No suitable wgpu adapter — running 20-step policy trace simulation only.");
        }

        if sample_dims.is_empty() {
            // Fall back to 45.7 MP sensor footprint (~91 MB CPU, ~202 MB GPU slot)
            sample_dims.push((90_882_048, DEFAULT_TYPICAL_GPU_SLOT_BYTES));
        }

        let photos: Vec<SimPhoto> = (0..20)
            .map(|i| {
                let (cpu_bytes, gpu_bytes) = sample_dims[i % sample_dims.len()];
                SimPhoto {
                    path: PathBuf::from(format!("SIM_{i:04}.NEF")),
                    cpu_bytes,
                    gpu_bytes,
                }
            })
            .collect();
        let trace = [
            0, 1, 2, 3, 4, 5, 6, 5, 6, 7, 6, 5, 4, 5, 6, 7, 8, 15, 14, 15,
        ];
        assert_eq!(trace.len(), 20);

        let gib = 1024 * 1024 * 1024;
        let mib = 1024 * 1024;
        let old_uma = CacheBudgetPolicy {
            gpu_max_bytes: u64::MAX,
            gpu_min_slots: 2,
            gpu_max_slots: 2,
            cpu_max_bytes: u64::MAX,
            cpu_max_entries: 4,
            dedup_cpu_on_gpu_upload: false,
        };
        let old_dgpu = CacheBudgetPolicy {
            gpu_max_bytes: u64::MAX,
            gpu_min_slots: 4,
            gpu_max_slots: 4,
            cpu_max_bytes: u64::MAX,
            cpu_max_entries: 4,
            dedup_cpu_on_gpu_upload: false,
        };
        let new_uma_8 = CacheBudgetPolicy::for_adapter(wgpu::DeviceType::IntegratedGpu, 8 * gib);
        let new_uma_16 = CacheBudgetPolicy::for_adapter(wgpu::DeviceType::IntegratedGpu, 16 * gib);
        let new_uma_32 = CacheBudgetPolicy::for_adapter(wgpu::DeviceType::IntegratedGpu, 32 * gib);
        let new_dgpu = CacheBudgetPolicy::for_adapter(wgpu::DeviceType::DiscreteGpu, 16 * gib);

        let res_old_uma = simulate_culling_trace("Old UMA (2 slots)", &photos, &trace, old_uma, 8, false);
        let res_old_dgpu = simulate_culling_trace("Old dGPU (4 slots)", &photos, &trace, old_dgpu, 8, false);
        let res_new_8 = simulate_culling_trace(
            "New UMA 8 GiB",
            &photos,
            &trace,
            new_uma_8,
            new_uma_8.ui_cache_capacity(),
            true,
        );
        let res_new_16 = simulate_culling_trace(
            "New UMA 16 GiB",
            &photos,
            &trace,
            new_uma_16,
            new_uma_16.ui_cache_capacity(),
            true,
        );
        let res_new_32 = simulate_culling_trace(
            "New UMA 32 GiB",
            &photos,
            &trace,
            new_uma_32,
            new_uma_32.ui_cache_capacity(),
            true,
        );
        let res_new_dgpu = simulate_culling_trace(
            "New dGPU 16 GiB",
            &photos,
            &trace,
            new_dgpu,
            new_dgpu.ui_cache_capacity(),
            true,
        );

        for r in [
            &res_old_uma,
            &res_old_dgpu,
            &res_new_8,
            &res_new_16,
            &res_new_32,
            &res_new_dgpu,
        ] {
            println!(
                "{:<18} | GPU hit={:.1}% ({}/{}) | CPU hit={:.1}% ({}/{}) | disk_decodes={} | peak_bytes={:.1} MiB | orphan_ui={}",
                r.label,
                r.gpu_hit_rate(trace.len()) * 100.0,
                r.gpu_hits,
                trace.len(),
                r.cpu_hit_rate(trace.len()) * 100.0,
                r.cpu_hits,
                trace.len(),
                r.disk_decodes,
                r.peak_combined_bytes as f64 / mib as f64,
                r.orphan_ui_entries,
            );
            assert_eq!(r.orphan_ui_entries, 0, "{} produced orphan UI cache entries", r.label);
        }

        assert!(
            res_new_16.gpu_hits > res_old_uma.gpu_hits,
            "expected New UMA 16 GiB GPU hits ({}) > Old UMA 2-slot ({})",
            res_new_16.gpu_hits,
            res_old_uma.gpu_hits
        );
        assert!(
            res_new_32.gpu_hits > res_old_uma.gpu_hits,
            "expected New UMA 32 GiB GPU hits ({}) > Old UMA 2-slot ({})",
            res_new_32.gpu_hits,
            res_old_uma.gpu_hits
        );
    }
}

fn apply_bl_thresholds_in_place(
    pixels: &mut [u16],
    width: usize,
    height: usize,
    bl_thresholds: [u32; 4],
) {
    if !bl_thresholds.iter().any(|&t| t > 0) {
        return;
    }
    let total = match width.checked_mul(height) {
        Some(n) if n <= pixels.len() => n,
        _ => return,
    };
    let slice = &mut pixels[..total];
    for y in 0..height {
        let q_row = (y & 1) << 1;
        let t_even = bl_thresholds[q_row];
        let t_odd = bl_thresholds[q_row | 1];
        if t_even == 0 && t_odd == 0 {
            continue;
        }
        let row = &mut slice[y * width..(y + 1) * width];
        for (x, p) in row.iter_mut().enumerate() {
            let t = if (x & 1) == 0 { t_even } else { t_odd };
            if t > 0 && (*p as u32) <= t {
                *p = p.saturating_add(1);
            }
        }
    }
}
