//! Independent headless per-batch GPU `Export JPG` engine.
//!
//! Creates its own `wgpu::Device` / `wgpu::Queue` for the duration of a single batch
//! export (completely isolated from `eframe`'s shared UI device), runs:
//! - Downscale path (`dst <= L1 half-res` and `half-res <= max_texture_dim`):
//!   Bayer u16 (+ on-the-fly BL-Fix) -> L1..L5 `Rgba16Float` mipmap chain ->
//!   4-tap exact box filter + EXIF orientation + NX 3D LUT / DCP / Linear grading -> RGBA8.
//! - Original / light-downscale path (`dst > L1` or fallback):
//!   Strip-based 5x5 MHC demosaic (+ exact area-box when `scale < 1.0`) +
//!   EXIF orientation + color grading -> RGBA8.
//! - Optional GPU 3x3 binomial USM screen sharpening (`18x18` shared-memory tile,
//!   strip-boundary padded so multi-strip exports are seamless).
//!
//! Dropping [`GpuExportEngine`] at the end of a batch automatically releases all VRAM.

use std::mem::size_of;
use std::sync::{mpsc, Arc};

use crate::color::ColorSpace;
use crate::cube_lut::CubeLut;
use crate::dcp::DcpProfile;
use crate::export_jpg::{compute_export_dimensions, ResizeLongEdge};
use crate::focus_gpu::{DevelopColorMode, RawDevelopParams, ToneAdjustments};

use super::{
    build_demosaic_uniform, choose_mip_level, compute_mip_sizes, f32_to_f16_bits,
    resolve_color_params, validate_device_limits, DemosaicUniform, MipDownsampleUniform,
    MAX_MIP_LEVELS, TONE_CURVE_LEN,
};

const EXPORT_SHADER_SOURCE: &str = include_str!("export.wgsl");
const EXPORT_MAX_STRIP_BYTES: u64 = 128 * 1024 * 1024;
const MIN_EXPORT_STORAGE_BUFFERS: u32 = 4;

#[repr(C)]
#[derive(Copy, Clone, Debug, bytemuck::Pod, bytemuck::Zeroable)]
pub(crate) struct ExportGradeUniform {
    pub out_w: u32,
    pub out_h: u32,
    pub dst_w: u32,
    pub dst_h: u32,

    pub orientation: u32,
    pub strip_y0: u32,
    pub strip_h: u32,
    pub is_exact_1to1: u32,

    pub mip_level: u32,
    pub mip_w: u32,
    pub mip_h: u32,
    pub _pad_mip: u32,

    pub exposure_scale: f32,
    pub cube_shaper_inv_gamma: f32,
    pub wb_r: f32,
    pub wb_g: f32,

    pub wb_b: f32,
    pub _pad_wb0: f32,
    pub _pad_wb1: f32,
    pub _pad_wb2: f32,

    pub m0: [f32; 4],
    pub m1: [f32; 4],
    pub m2: [f32; 4],

    pub p0: [f32; 4],
    pub p1: [f32; 4],
    pub p2: [f32; 4],

    pub s2d0: [f32; 4],
    pub s2d1: [f32; 4],
    pub s2d2: [f32; 4],

    pub cube_domain_min: [f32; 4],
    pub cube_domain_inv_span: [f32; 4],

    pub use_cube_lut: u32,
    pub cube_size: u32,
    pub dst_is_srgb: u32,
    pub oetf_mode: u32,

    pub use_dcp: u32,
    pub look_h_divs: u32,
    pub look_s_divs: u32,
    pub look_v_divs: u32,

    pub look_encoding: u32,
    pub has_tone_curve: u32,
    pub _pad_flags0: u32,
    pub _pad_flags1: u32,

    pub tone_contrast: f32,
    pub tone_highlights: f32,
    pub tone_shadows: f32,
    pub tone_whites: f32,

    pub tone_blacks: f32,
    pub _pad0: f32,
    pub _pad1: f32,
    pub _pad2: f32,
}

const _: () = assert!(size_of::<ExportGradeUniform>() == 336);

#[repr(C)]
#[derive(Copy, Clone, Debug, bytemuck::Pod, bytemuck::Zeroable)]
pub(crate) struct ExportUsmUniform {
    pub dst_w: u32,
    pub dst_h: u32,
    pub strip_y0: u32,
    pub strip_h: u32,

    pub pad_y0: u32,
    pub pad_h: u32,
    pub _pad0: u32,
    pub _pad1: u32,
}

const _: () = assert!(size_of::<ExportUsmUniform>() == 32);

/// Per-photo input payload for [`GpuExportEngine::export_photo`].
pub struct GpuExportRequest<'a> {
    pub raw_pixels: &'a [u16],
    pub width: usize,
    pub height: usize,
    pub orientation: u16,
    pub dev_params: RawDevelopParams,
    pub bl_thresholds: [u32; 4],
    pub exposure_ev: f32,
    pub tone: ToneAdjustments,
    pub wb_temp_kelvin: Option<f32>,
    pub dst_color_space: ColorSpace,
    pub color_mode: DevelopColorMode,
    pub cube_lut: Option<Arc<CubeLut>>,
    pub dcp_profile: Option<Arc<DcpProfile>>,
    pub long_edge: ResizeLongEdge,
    pub sharpen_for_screen: bool,
}

/// Oriented, resized, color-graded (and optionally sharpened) RGBA8 output ready for JPEG encoding.
pub struct GpuExportOutput {
    pub width: usize,
    pub height: usize,
    pub rgba: Vec<u8>,
}

/// Returns oriented `(width, height)` for an unrotated crop `(out_w, out_h)` and EXIF orientation.
pub fn oriented_crop_dimensions(out_w: u32, out_h: u32, orientation: u16) -> (u32, u32) {
    if matches!(orientation, 5 | 6 | 7 | 8) {
        (out_h, out_w)
    } else {
        (out_w, out_h)
    }
}

/// Decides whether the fast L1..L5 mipmap downscale path should be used.
///
/// Requires the half-resolution texture to fit within `max_texture_dim` and both target
/// output axes to be `<=` the oriented L1 half-resolution dimensions (never upscaling L1).
pub fn should_use_mip_export_path(
    dst_w: u32,
    dst_h: u32,
    half_w: u32,
    half_h: u32,
    orientation: u16,
    max_texture_dim: u32,
) -> bool {
    if half_w == 0
        || half_h == 0
        || half_w > max_texture_dim
        || half_h > max_texture_dim
    {
        return false;
    }
    let (half_oriented_w, half_oriented_h) = oriented_crop_dimensions(half_w, half_h, orientation);
    dst_w <= half_oriented_w && dst_h <= half_oriented_h
}

/// Computes the number of output rows per strip that fits within `max_buf_bytes`.
///
/// When `needs_usm` is true and multi-strip splitting is required, reserves 2 extra rows
/// for the top/bottom 1-pixel USM halo so strip boundaries remain seamless.
pub fn compute_export_strip_rows(
    dst_w: u32,
    dst_h: u32,
    max_buf_bytes: u64,
    needs_usm: bool,
) -> Result<u32, String> {
    if dst_w == 0 || dst_h == 0 {
        return Err(format!("Invalid export dimensions {dst_w}x{dst_h}"));
    }
    let row_bytes = (dst_w as u64)
        .checked_mul(4)
        .ok_or_else(|| "Export row byte size overflow".to_string())?;
    let max_buf_rows = (max_buf_bytes / row_bytes).min(u32::MAX as u64) as u32;
    if dst_h <= max_buf_rows {
        return Ok(dst_h);
    }
    if needs_usm {
        if max_buf_rows < 3 {
            return Err(format!(
                "Export strip buffer ({max_buf_bytes} bytes) too small for {dst_w}px wide USM strip"
            ));
        }
        Ok(max_buf_rows - 2)
    } else {
        if max_buf_rows < 1 {
            return Err(format!(
                "Export strip buffer ({max_buf_bytes} bytes) too small for {dst_w}px wide strip"
            ));
        }
        Ok(max_buf_rows)
    }
}

fn validate_export_device_limits(limits: &wgpu::Limits) -> Result<(), String> {
    validate_device_limits(limits)?;
    if limits.max_storage_buffers_per_shader_stage < MIN_EXPORT_STORAGE_BUFFERS {
        return Err(format!(
            "max_storage_buffers_per_shader_stage={} < {}",
            limits.max_storage_buffers_per_shader_stage, MIN_EXPORT_STORAGE_BUFFERS
        ));
    }
    Ok(())
}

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

struct ExportMipCache {
    half_w: u32,
    half_h: u32,
    _tex: wgpu::Texture,
    full_view: wgpu::TextureView,
    level_views: Vec<wgpu::TextureView>,
    mip_sizes: Vec<(u32, u32)>,
}

struct ExportCubeCache {
    source: Arc<CubeLut>,
    _tex: wgpu::Texture,
    view: wgpu::TextureView,
    size: u32,
}

struct ExportDcpCache {
    source: Arc<DcpProfile>,
    look_buf: Option<wgpu::Buffer>,
    look_cap_floats: usize,
    tone_curve_buf: Option<wgpu::Buffer>,
    has_tone_curve: bool,
}

/// Standalone headless GPU engine allocated per batch export and dropped when finished.
pub struct GpuExportEngine {
    device: wgpu::Device,
    queue: wgpu::Queue,
    max_texture_dim: u32,
    max_texture_dim_3d: u32,
    max_buffer_size: u64,
    max_storage_buffer_binding_size: u64,

    bgl_demosaic: wgpu::BindGroupLayout,
    pipe_bayer_to_half: wgpu::ComputePipeline,

    bgl_mip: wgpu::BindGroupLayout,
    pipe_mip_downsample: wgpu::ComputePipeline,

    bgl_grade_mip: wgpu::BindGroupLayout,
    pipe_grade_mip: wgpu::ComputePipeline,

    bgl_grade_direct: wgpu::BindGroupLayout,
    pipe_grade_direct: wgpu::ComputePipeline,

    bgl_usm: wgpu::BindGroupLayout,
    pipe_usm: wgpu::ComputePipeline,

    lin_sampler: wgpu::Sampler,

    dm_uniform_buf: wgpu::Buffer,
    mip_uniform_bufs: Vec<wgpu::Buffer>,
    grade_uniform_buf: wgpu::Buffer,
    usm_uniform_buf: wgpu::Buffer,

    _dummy_cube_tex: wgpu::Texture,
    dummy_cube_view: wgpu::TextureView,
    dummy_look_buf: wgpu::Buffer,
    identity_tone_curve_buf: wgpu::Buffer,

    raw_buf: Option<wgpu::Buffer>,
    raw_cap_bytes: u64,
    mip_cache: Option<ExportMipCache>,
    out_buf: Option<wgpu::Buffer>,
    out_cap_bytes: u64,
    usm_buf: Option<wgpu::Buffer>,
    usm_cap_bytes: u64,
    readback_buf: Option<wgpu::Buffer>,
    readback_cap_bytes: u64,

    cube_cache: Option<ExportCubeCache>,
    dcp_cache: Option<ExportDcpCache>,
}

impl GpuExportEngine {
    pub fn new() -> Result<Self, String> {
        let instance = wgpu::Instance::new(&wgpu::InstanceDescriptor {
            backends: wgpu::Backends::all(),
            ..Default::default()
        });

        let adapters = instance.enumerate_adapters(wgpu::Backends::all());
        if adapters.is_empty() {
            return Err("No wgpu adapters found for GPU export".to_string());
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
            match validate_export_device_limits(&limits) {
                Ok(()) => {
                    chosen = Some((adapter, limits));
                    break;
                }
                Err(reason) => {
                    limit_errors.push(format!("{} ({:?}): {reason}", info.name, info.backend));
                }
            }
        }

        let (adapter, adapter_limits) = chosen.ok_or_else(|| {
            format!(
                "No wgpu adapter meets GPU export limits ({})",
                limit_errors.join("; ")
            )
        })?;

        let mut required_limits = wgpu::Limits::default();
        required_limits.max_buffer_size = adapter_limits.max_buffer_size;
        required_limits.max_storage_buffer_binding_size =
            adapter_limits.max_storage_buffer_binding_size;
        required_limits.max_texture_dimension_2d = adapter_limits.max_texture_dimension_2d;
        required_limits.max_texture_dimension_3d = adapter_limits.max_texture_dimension_3d;
        required_limits.max_storage_textures_per_shader_stage =
            adapter_limits.max_storage_textures_per_shader_stage;
        required_limits.max_sampled_textures_per_shader_stage =
            adapter_limits.max_sampled_textures_per_shader_stage;
        required_limits.max_storage_buffers_per_shader_stage =
            adapter_limits.max_storage_buffers_per_shader_stage;
        required_limits.max_compute_workgroup_storage_size =
            adapter_limits.max_compute_workgroup_storage_size;

        let (device, queue) =
            pollster::block_on(adapter.request_device(&wgpu::DeviceDescriptor {
                label: Some("rawpicker-gpu-export-device"),
                required_features: wgpu::Features::empty(),
                required_limits,
                experimental_features: wgpu::ExperimentalFeatures::disabled(),
                memory_hints: wgpu::MemoryHints::Performance,
                trace: wgpu::Trace::Off,
            }))
            .map_err(|e| format!("Failed to request GPU export device: {e}"))?;

        let limits = device.limits();
        validate_export_device_limits(&limits)?;

        let shader = device.create_shader_module(wgpu::ShaderModuleDescriptor {
            label: Some("gpu_export_shaders"),
            source: wgpu::ShaderSource::Wgsl(EXPORT_SHADER_SOURCE.into()),
        });

        let ty_u = wgpu::BufferBindingType::Uniform;
        let ty_ro = wgpu::BufferBindingType::Storage { read_only: true };
        let ty_rw = wgpu::BufferBindingType::Storage { read_only: false };

        let buf_entry = |binding: u32, ty: wgpu::BufferBindingType| wgpu::BindGroupLayoutEntry {
            binding,
            visibility: wgpu::ShaderStages::COMPUTE,
            ty: wgpu::BindingType::Buffer {
                ty,
                has_dynamic_offset: false,
                min_binding_size: None,
            },
            count: None,
        };
        let tex2d_entry = |binding: u32| wgpu::BindGroupLayoutEntry {
            binding,
            visibility: wgpu::ShaderStages::COMPUTE,
            ty: wgpu::BindingType::Texture {
                sample_type: wgpu::TextureSampleType::Float { filterable: true },
                view_dimension: wgpu::TextureViewDimension::D2,
                multisampled: false,
            },
            count: None,
        };
        let tex3d_entry = |binding: u32| wgpu::BindGroupLayoutEntry {
            binding,
            visibility: wgpu::ShaderStages::COMPUTE,
            ty: wgpu::BindingType::Texture {
                sample_type: wgpu::TextureSampleType::Float { filterable: true },
                view_dimension: wgpu::TextureViewDimension::D3,
                multisampled: false,
            },
            count: None,
        };
        let stex_wo_entry = |binding: u32| wgpu::BindGroupLayoutEntry {
            binding,
            visibility: wgpu::ShaderStages::COMPUTE,
            ty: wgpu::BindingType::StorageTexture {
                access: wgpu::StorageTextureAccess::WriteOnly,
                format: wgpu::TextureFormat::Rgba16Float,
                view_dimension: wgpu::TextureViewDimension::D2,
            },
            count: None,
        };
        let sampler_entry = |binding: u32| wgpu::BindGroupLayoutEntry {
            binding,
            visibility: wgpu::ShaderStages::COMPUTE,
            ty: wgpu::BindingType::Sampler(wgpu::SamplerBindingType::Filtering),
            count: None,
        };

        let make_pipe = |label: &str, entry_point: &str, entries: &[wgpu::BindGroupLayoutEntry]| {
            let bgl = device.create_bind_group_layout(&wgpu::BindGroupLayoutDescriptor {
                label: Some(&format!("gpu_export_bgl_{label}")),
                entries,
            });
            let pl = device.create_pipeline_layout(&wgpu::PipelineLayoutDescriptor {
                label: Some(&format!("gpu_export_pl_{label}")),
                bind_group_layouts: &[&bgl],
                push_constant_ranges: &[],
            });
            let pipe = device.create_compute_pipeline(&wgpu::ComputePipelineDescriptor {
                label: Some(&format!("gpu_export_pipe_{label}")),
                layout: Some(&pl),
                module: &shader,
                entry_point: Some(entry_point),
                compilation_options: Default::default(),
                cache: None,
            });
            (bgl, pipe)
        };

        let (bgl_demosaic, pipe_bayer_to_half) = make_pipe(
            "demosaic",
            "cs_bayer_to_half_linear",
            &[buf_entry(0, ty_u), buf_entry(1, ty_ro), stex_wo_entry(2)],
        );

        let (bgl_mip, pipe_mip_downsample) = make_pipe(
            "mip",
            "cs_mip_downsample",
            &[buf_entry(3, ty_u), tex2d_entry(4), stex_wo_entry(5)],
        );

        let (bgl_grade_mip, pipe_grade_mip) = make_pipe(
            "grade_mip",
            "cs_export_grade_from_mip",
            &[
                buf_entry(6, ty_u),
                tex2d_entry(7),
                sampler_entry(8),
                tex3d_entry(9),
                buf_entry(10, ty_ro),
                buf_entry(11, ty_ro),
                buf_entry(12, ty_rw),
            ],
        );

        let (bgl_grade_direct, pipe_grade_direct) = make_pipe(
            "grade_direct",
            "cs_export_grade_direct",
            &[
                buf_entry(0, ty_u),
                buf_entry(1, ty_ro),
                buf_entry(6, ty_u),
                sampler_entry(8),
                tex3d_entry(9),
                buf_entry(10, ty_ro),
                buf_entry(11, ty_ro),
                buf_entry(12, ty_rw),
            ],
        );

        let (bgl_usm, pipe_usm) = make_pipe(
            "usm",
            "cs_export_usm_sharpen",
            &[
                buf_entry(13, ty_u),
                buf_entry(14, ty_ro),
                buf_entry(15, ty_rw),
            ],
        );

        let lin_sampler = device.create_sampler(&wgpu::SamplerDescriptor {
            label: Some("gpu_export_lin_sampler"),
            address_mode_u: wgpu::AddressMode::ClampToEdge,
            address_mode_v: wgpu::AddressMode::ClampToEdge,
            address_mode_w: wgpu::AddressMode::ClampToEdge,
            mag_filter: wgpu::FilterMode::Linear,
            min_filter: wgpu::FilterMode::Linear,
            mipmap_filter: wgpu::FilterMode::Nearest,
            ..Default::default()
        });

        let dm_uniform_buf = device.create_buffer(&wgpu::BufferDescriptor {
            label: Some("gpu_export_dm_uniform"),
            size: size_of::<DemosaicUniform>() as u64,
            usage: wgpu::BufferUsages::UNIFORM | wgpu::BufferUsages::COPY_DST,
            mapped_at_creation: false,
        });
        let mip_uniform_bufs: Vec<wgpu::Buffer> = (0..MAX_MIP_LEVELS)
            .map(|_| {
                device.create_buffer(&wgpu::BufferDescriptor {
                    label: Some("gpu_export_mip_uniform"),
                    size: size_of::<MipDownsampleUniform>() as u64,
                    usage: wgpu::BufferUsages::UNIFORM | wgpu::BufferUsages::COPY_DST,
                    mapped_at_creation: false,
                })
            })
            .collect();
        let grade_uniform_buf = device.create_buffer(&wgpu::BufferDescriptor {
            label: Some("gpu_export_grade_uniform"),
            size: size_of::<ExportGradeUniform>() as u64,
            usage: wgpu::BufferUsages::UNIFORM | wgpu::BufferUsages::COPY_DST,
            mapped_at_creation: false,
        });
        let usm_uniform_buf = device.create_buffer(&wgpu::BufferDescriptor {
            label: Some("gpu_export_usm_uniform"),
            size: size_of::<ExportUsmUniform>() as u64,
            usage: wgpu::BufferUsages::UNIFORM | wgpu::BufferUsages::COPY_DST,
            mapped_at_creation: false,
        });

        // 2x2x2 identity Rgba16Float 3D texture fallback
        let dummy_cube_tex = device.create_texture(&wgpu::TextureDescriptor {
            label: Some("gpu_export_dummy_cube_tex"),
            size: wgpu::Extent3d {
                width: 2,
                height: 2,
                depth_or_array_layers: 2,
            },
            mip_level_count: 1,
            sample_count: 1,
            dimension: wgpu::TextureDimension::D3,
            format: wgpu::TextureFormat::Rgba16Float,
            usage: wgpu::TextureUsages::TEXTURE_BINDING | wgpu::TextureUsages::COPY_DST,
            view_formats: &[],
        });
        let dummy_cube_f16: Vec<u16> = {
            let zero = f32_to_f16_bits(0.0);
            let one = f32_to_f16_bits(1.0);
            let mut v = Vec::with_capacity(2 * 2 * 2 * 4);
            for b in 0..2 {
                for g in 0..2 {
                    for r in 0..2 {
                        v.push(if r == 1 { one } else { zero });
                        v.push(if g == 1 { one } else { zero });
                        v.push(if b == 1 { one } else { zero });
                        v.push(one);
                    }
                }
            }
            v
        };
        queue.write_texture(
            wgpu::TexelCopyTextureInfo {
                texture: &dummy_cube_tex,
                mip_level: 0,
                origin: wgpu::Origin3d::ZERO,
                aspect: wgpu::TextureAspect::All,
            },
            bytemuck::cast_slice(&dummy_cube_f16),
            wgpu::TexelCopyBufferLayout {
                offset: 0,
                bytes_per_row: Some(2 * 8),
                rows_per_image: Some(2),
            },
            wgpu::Extent3d {
                width: 2,
                height: 2,
                depth_or_array_layers: 2,
            },
        );
        let dummy_cube_view = dummy_cube_tex.create_view(&wgpu::TextureViewDescriptor {
            label: Some("gpu_export_dummy_cube_view"),
            dimension: Some(wgpu::TextureViewDimension::D3),
            ..Default::default()
        });

        let dummy_look_buf = device.create_buffer(&wgpu::BufferDescriptor {
            label: Some("gpu_export_dummy_look_buf"),
            size: (4 * size_of::<f32>()) as u64,
            usage: wgpu::BufferUsages::STORAGE | wgpu::BufferUsages::COPY_DST,
            mapped_at_creation: false,
        });
        queue.write_buffer(&dummy_look_buf, 0, bytemuck::cast_slice(&[0.0f32; 4]));

        let identity_tone_curve_buf = device.create_buffer(&wgpu::BufferDescriptor {
            label: Some("gpu_export_identity_tc_buf"),
            size: (TONE_CURVE_LEN * size_of::<f32>()) as u64,
            usage: wgpu::BufferUsages::STORAGE | wgpu::BufferUsages::COPY_DST,
            mapped_at_creation: false,
        });
        let identity_tc: Vec<f32> = (0..TONE_CURVE_LEN)
            .map(|i| i as f32 / (TONE_CURVE_LEN - 1) as f32)
            .collect();
        queue.write_buffer(
            &identity_tone_curve_buf,
            0,
            bytemuck::cast_slice(&identity_tc),
        );

        Ok(Self {
            device,
            queue,
            max_texture_dim: limits.max_texture_dimension_2d,
            max_texture_dim_3d: limits.max_texture_dimension_3d,
            max_buffer_size: limits.max_buffer_size,
            max_storage_buffer_binding_size: limits.max_storage_buffer_binding_size as u64,
            bgl_demosaic,
            pipe_bayer_to_half,
            bgl_mip,
            pipe_mip_downsample,
            bgl_grade_mip,
            pipe_grade_mip,
            bgl_grade_direct,
            pipe_grade_direct,
            bgl_usm,
            pipe_usm,
            lin_sampler,
            dm_uniform_buf,
            mip_uniform_bufs,
            grade_uniform_buf,
            usm_uniform_buf,
            _dummy_cube_tex: dummy_cube_tex,
            dummy_cube_view,
            dummy_look_buf,
            identity_tone_curve_buf,
            raw_buf: None,
            raw_cap_bytes: 0,
            mip_cache: None,
            out_buf: None,
            out_cap_bytes: 0,
            usm_buf: None,
            usm_cap_bytes: 0,
            readback_buf: None,
            readback_cap_bytes: 0,
            cube_cache: None,
            dcp_cache: None,
        })
    }

    fn sync_cube_lut(&mut self, cube: Option<&Arc<CubeLut>>) {
        let Some(cube_arc) = cube else {
            return;
        };
        if self
            .cube_cache
            .as_ref()
            .is_some_and(|c| Arc::ptr_eq(&c.source, cube_arc))
        {
            return;
        }
        let sz = cube_arc.size;
        if sz < 2
            || sz > self.max_texture_dim_3d
            || !cube_arc.shaper_gamma.is_finite()
            || cube_arc.shaper_gamma <= 0.0
            || cube_arc.data_rgba.len() != (sz as usize).pow(3) * 4
        {
            return;
        }
        let mut f16_data = Vec::with_capacity(cube_arc.data_rgba.len());
        for &f in &cube_arc.data_rgba {
            f16_data.push(f32_to_f16_bits(if f.is_finite() { f } else { 0.0 }));
        }
        let tex = self.device.create_texture(&wgpu::TextureDescriptor {
            label: Some("gpu_export_cube_lut_3d"),
            size: wgpu::Extent3d {
                width: sz,
                height: sz,
                depth_or_array_layers: sz,
            },
            mip_level_count: 1,
            sample_count: 1,
            dimension: wgpu::TextureDimension::D3,
            format: wgpu::TextureFormat::Rgba16Float,
            usage: wgpu::TextureUsages::TEXTURE_BINDING | wgpu::TextureUsages::COPY_DST,
            view_formats: &[],
        });
        self.queue.write_texture(
            wgpu::TexelCopyTextureInfo {
                texture: &tex,
                mip_level: 0,
                origin: wgpu::Origin3d::ZERO,
                aspect: wgpu::TextureAspect::All,
            },
            bytemuck::cast_slice(&f16_data),
            wgpu::TexelCopyBufferLayout {
                offset: 0,
                bytes_per_row: Some(sz * 8),
                rows_per_image: Some(sz),
            },
            wgpu::Extent3d {
                width: sz,
                height: sz,
                depth_or_array_layers: sz,
            },
        );
        let view = tex.create_view(&wgpu::TextureViewDescriptor {
            label: Some("gpu_export_cube_lut_3d_view"),
            dimension: Some(wgpu::TextureViewDimension::D3),
            ..Default::default()
        });
        self.cube_cache = Some(ExportCubeCache {
            source: Arc::clone(cube_arc),
            _tex: tex,
            view,
            size: sz,
        });
    }

    fn sync_dcp_profile(&mut self, dcp: Option<&Arc<DcpProfile>>) {
        let Some(dcp_arc) = dcp else {
            return;
        };
        if self
            .dcp_cache
            .as_ref()
            .is_some_and(|c| Arc::ptr_eq(&c.source, dcp_arc))
        {
            return;
        }

        let mut look_buf = None;
        let mut look_cap_floats = 0usize;
        let needed_floats = dcp_arc.look_table_data.len();
        if needed_floats > 0 {
            let needed_bytes = (needed_floats * size_of::<f32>()) as u64;
            if needed_bytes <= self.max_buffer_size
                && needed_bytes <= self.max_storage_buffer_binding_size
            {
                let buf = self.device.create_buffer(&wgpu::BufferDescriptor {
                    label: Some("gpu_export_dcp_look_table"),
                    size: needed_bytes,
                    usage: wgpu::BufferUsages::STORAGE | wgpu::BufferUsages::COPY_DST,
                    mapped_at_creation: false,
                });
                self.queue
                    .write_buffer(&buf, 0, bytemuck::cast_slice(&dcp_arc.look_table_data));
                look_buf = Some(buf);
                look_cap_floats = needed_floats;
            }
        }

        let mut tone_curve_buf = None;
        let has_tone_curve =
            dcp_arc.has_tone_curve && dcp_arc.tone_curve_lut.len() == TONE_CURVE_LEN;
        if has_tone_curve {
            let buf = self.device.create_buffer(&wgpu::BufferDescriptor {
                label: Some("gpu_export_dcp_tone_curve"),
                size: (TONE_CURVE_LEN * size_of::<f32>()) as u64,
                usage: wgpu::BufferUsages::STORAGE | wgpu::BufferUsages::COPY_DST,
                mapped_at_creation: false,
            });
            self.queue
                .write_buffer(&buf, 0, bytemuck::cast_slice(&dcp_arc.tone_curve_lut));
            tone_curve_buf = Some(buf);
        }

        self.dcp_cache = Some(ExportDcpCache {
            source: Arc::clone(dcp_arc),
            look_buf,
            look_cap_floats,
            tone_curve_buf,
            has_tone_curve,
        });
    }

    fn ensure_raw_buf(&mut self, needed_bytes: u64) -> Result<(), String> {
        if needed_bytes > self.max_buffer_size
            || needed_bytes > self.max_storage_buffer_binding_size
        {
            return Err(format!(
                "RAW buffer ({needed_bytes} bytes) exceeds GPU export buffer limits"
            ));
        }
        if self.raw_buf.is_none() || needed_bytes > self.raw_cap_bytes {
            self.raw_buf = None;
            let buf = self.device.create_buffer(&wgpu::BufferDescriptor {
                label: Some("gpu_export_raw_packed"),
                size: needed_bytes.max(4),
                usage: wgpu::BufferUsages::STORAGE | wgpu::BufferUsages::COPY_DST,
                mapped_at_creation: false,
            });
            self.raw_buf = Some(buf);
            self.raw_cap_bytes = needed_bytes.max(4);
        }
        Ok(())
    }

    fn ensure_mip_cache(&mut self, half_w: u32, half_h: u32) {
        if self
            .mip_cache
            .as_ref()
            .is_some_and(|c| c.half_w == half_w && c.half_h == half_h)
        {
            return;
        }
        self.mip_cache = None;
        let mip_sizes = compute_mip_sizes(half_w, half_h);
        let mip_level_count = mip_sizes.len() as u32;
        let tex = self.device.create_texture(&wgpu::TextureDescriptor {
            label: Some("gpu_export_linear_mip_tex"),
            size: wgpu::Extent3d {
                width: half_w,
                height: half_h,
                depth_or_array_layers: 1,
            },
            mip_level_count,
            sample_count: 1,
            dimension: wgpu::TextureDimension::D2,
            format: wgpu::TextureFormat::Rgba16Float,
            usage: wgpu::TextureUsages::TEXTURE_BINDING | wgpu::TextureUsages::STORAGE_BINDING,
            view_formats: &[],
        });
        let full_view = tex.create_view(&wgpu::TextureViewDescriptor {
            label: Some("gpu_export_linear_mip_full_view"),
            base_mip_level: 0,
            mip_level_count: Some(mip_level_count),
            ..Default::default()
        });
        let level_views: Vec<wgpu::TextureView> = (0..mip_level_count)
            .map(|lvl| {
                tex.create_view(&wgpu::TextureViewDescriptor {
                    label: Some("gpu_export_linear_mip_lvl_view"),
                    base_mip_level: lvl,
                    mip_level_count: Some(1),
                    ..Default::default()
                })
            })
            .collect();
        self.mip_cache = Some(ExportMipCache {
            half_w,
            half_h,
            _tex: tex,
            full_view,
            level_views,
            mip_sizes,
        });
    }

    fn ensure_strip_buffers(
        &mut self,
        grade_bytes: u64,
        readback_bytes: u64,
        needs_usm: bool,
    ) -> Result<(), String> {
        let grade_alloc = grade_bytes.max(4);
        let rb_alloc = readback_bytes.max(4);
        if grade_alloc > self.max_buffer_size
            || grade_alloc > self.max_storage_buffer_binding_size
            || rb_alloc > self.max_buffer_size
            || rb_alloc > self.max_storage_buffer_binding_size
        {
            return Err(format!(
                "Export strip buffers ({grade_alloc}/{rb_alloc} bytes) exceed GPU limits"
            ));
        }
        if self.out_buf.is_none() || grade_alloc > self.out_cap_bytes {
            self.out_buf = None;
            self.out_buf = Some(self.device.create_buffer(&wgpu::BufferDescriptor {
                label: Some("gpu_export_out_rgba"),
                size: grade_alloc,
                usage: wgpu::BufferUsages::STORAGE | wgpu::BufferUsages::COPY_SRC,
                mapped_at_creation: false,
            }));
            self.out_cap_bytes = grade_alloc;
        }
        if needs_usm && (self.usm_buf.is_none() || rb_alloc > self.usm_cap_bytes) {
            self.usm_buf = None;
            self.usm_buf = Some(self.device.create_buffer(&wgpu::BufferDescriptor {
                label: Some("gpu_export_usm_rgba"),
                size: rb_alloc,
                usage: wgpu::BufferUsages::STORAGE | wgpu::BufferUsages::COPY_SRC,
                mapped_at_creation: false,
            }));
            self.usm_cap_bytes = rb_alloc;
        }
        if self.readback_buf.is_none() || rb_alloc > self.readback_cap_bytes {
            self.readback_buf = None;
            self.readback_buf = Some(self.device.create_buffer(&wgpu::BufferDescriptor {
                label: Some("gpu_export_readback"),
                size: rb_alloc,
                usage: wgpu::BufferUsages::MAP_READ | wgpu::BufferUsages::COPY_DST,
                mapped_at_creation: false,
            }));
            self.readback_cap_bytes = rb_alloc;
        }
        Ok(())
    }

    fn read_mapped_staging(
        device: &wgpu::Device,
        staging: &wgpu::Buffer,
        byte_len: usize,
        out: &mut Vec<u8>,
    ) -> Result<(), String> {
        let slice = staging.slice(..byte_len as u64);
        let (tx, rx) = mpsc::channel();
        slice.map_async(wgpu::MapMode::Read, move |res| {
            let _ = tx.send(res);
        });
        device
            .poll(wgpu::PollType::wait_indefinitely())
            .map_err(|e| format!("GPU export device poll failed: {e}"))?;
        let map_res = rx
            .recv()
            .map_err(|e| format!("GPU export staging map channel error: {e}"))?;
        map_res.map_err(|e| format!("GPU export staging map failed: {e:?}"))?;
        {
            let view = slice.get_mapped_range();
            out.extend_from_slice(&view[..byte_len]);
        }
        staging.unmap();
        Ok(())
    }

    /// Runs the complete GPU develop + orientation + resize + optional USM sharpen pipeline
    /// for a single RAW photo and returns RGBA8 pixels ready for JPEG encoding.
    pub fn export_photo(&mut self, req: &GpuExportRequest<'_>) -> Result<GpuExportOutput, String> {
        if req.width < 2 || req.height < 2 {
            return Err(format!(
                "RAW dimensions {}x{} too small for export",
                req.width, req.height
            ));
        }
        req.dev_params.layout.validate()?;
        let pixel_count = req
            .width
            .checked_mul(req.height)
            .ok_or_else(|| "RAW dimensions overflow pixel count".to_string())?;
        if req.raw_pixels.len() < pixel_count {
            return Err(format!(
                "RAW pixel slice too short: {} < {pixel_count}",
                req.raw_pixels.len()
            ));
        }

        let (crop_x, crop_y, crop_w, crop_h) = req
            .dev_params
            .crop_rect
            .unwrap_or((0, 0, req.width, req.height));
        let out_w = crop_w.min(req.width.saturating_sub(crop_x));
        let out_h = crop_h.min(req.height.saturating_sub(crop_y));
        if out_w == 0 || out_h == 0 || out_w > req.width || out_h > req.height {
            return Err(format!(
                "Invalid RAW crop output dimensions {out_w}x{out_h} for {}x{}",
                req.width, req.height
            ));
        }

        let out_w_u32 = out_w as u32;
        let out_h_u32 = out_h as u32;
        let (oriented_w, oriented_h) =
            oriented_crop_dimensions(out_w_u32, out_h_u32, req.orientation);
        let (dst_w, dst_h) =
            compute_export_dimensions(oriented_w as usize, oriented_h as usize, req.long_edge);
        if dst_w == 0 || dst_h == 0 || dst_w > u16::MAX as usize || dst_h > u16::MAX as usize {
            return Err(format!(
                "Export dimensions {dst_w}x{dst_h} outside JPEG limits"
            ));
        }
        let dst_w_u32 = dst_w as u32;
        let dst_h_u32 = dst_h as u32;

        // Upload packed 16-bit Bayer RAW
        let raw_u32_words = pixel_count.div_ceil(2);
        let raw_byte_size = (raw_u32_words
            .checked_mul(size_of::<u32>())
            .ok_or_else(|| "RAW buffer byte size overflow".to_string())?)
            as u64;
        self.ensure_raw_buf(raw_byte_size)?;
        let src_slice = &req.raw_pixels[..pixel_count];
        if let Some(ref raw_buf) = self.raw_buf {
            if pixel_count % 2 == 0 {
                self.queue
                    .write_buffer(raw_buf, 0, bytemuck::cast_slice(src_slice));
            } else {
                let mut padded = Vec::with_capacity(pixel_count + 1);
                padded.extend_from_slice(src_slice);
                padded.push(0);
                self.queue
                    .write_buffer(raw_buf, 0, bytemuck::cast_slice(&padded));
            }
        }

        // Sync LUT / DCP GPU resources (pointer-equality cached across the batch)
        self.sync_cube_lut(req.cube_lut.as_ref());
        self.sync_dcp_profile(req.dcp_profile.as_ref());

        let valid_cube = req.cube_lut.as_ref().and_then(|arc| {
            self.cube_cache
                .as_ref()
                .filter(|c| Arc::ptr_eq(&c.source, arc) && c.size >= 2)
                .map(|c| (arc.as_ref(), c.size))
        });
        let valid_dcp = req.dcp_profile.as_ref().and_then(|arc| {
            self.dcp_cache
                .as_ref()
                .filter(|c| Arc::ptr_eq(&c.source, arc))
                .map(|c| (arc.as_ref(), c.look_cap_floats, c.has_tone_curve))
        });
        let color = resolve_color_params(
            &req.dev_params,
            req.wb_temp_kelvin,
            req.exposure_ev,
            req.dst_color_space,
            req.color_mode,
            valid_cube,
            valid_dcp,
        );

        let half_w = out_w.div_ceil(2) as u32;
        let half_h = out_h.div_ceil(2) as u32;
        let use_mip = should_use_mip_export_path(
            dst_w_u32,
            dst_h_u32,
            half_w,
            half_h,
            req.orientation,
            self.max_texture_dim,
        );

        let (mip_level, mip_w, mip_h) = if use_mip {
            self.ensure_mip_cache(half_w, half_h);
            let dm_half = build_demosaic_uniform(
                req.width as u32,
                req.height as u32,
                crop_x as u32,
                crop_y as u32,
                out_w_u32,
                out_h_u32,
                0,
                0,
                half_w,
                half_h,
                &req.dev_params,
                req.bl_thresholds,
            );
            self.queue
                .write_buffer(&self.dm_uniform_buf, 0, bytemuck::bytes_of(&dm_half));
            let mip_sizes = self
                .mip_cache
                .as_ref()
                .map(|m| m.mip_sizes.clone())
                .unwrap_or_default();
            for lvl in 0..mip_sizes.len().saturating_sub(1) {
                let (src_w, src_h) = mip_sizes[lvl];
                let (dw, dh) = mip_sizes[lvl + 1];
                let mu = MipDownsampleUniform {
                    src_w,
                    src_h,
                    dst_w: dw,
                    dst_h: dh,
                };
                self.queue
                    .write_buffer(&self.mip_uniform_bufs[lvl], 0, bytemuck::bytes_of(&mu));
            }
            let scale = (dst_w_u32 as f32 / oriented_w.max(1) as f32)
                .min(dst_h_u32 as f32 / oriented_h.max(1) as f32);
            let ml = choose_mip_level(scale, mip_sizes.len());
            let (mw, mh) = mip_sizes.get(ml as usize).copied().unwrap_or((1, 1));
            (ml, mw, mh)
        } else {
            let dm_direct = build_demosaic_uniform(
                req.width as u32,
                req.height as u32,
                crop_x as u32,
                crop_y as u32,
                out_w_u32,
                out_h_u32,
                0,
                0,
                out_w_u32,
                out_h_u32,
                &req.dev_params,
                req.bl_thresholds,
            );
            self.queue
                .write_buffer(&self.dm_uniform_buf, 0, bytemuck::bytes_of(&dm_direct));
            (0u32, 1u32, 1u32)
        };

        let needs_usm = req.sharpen_for_screen && dst_w >= 3 && dst_h >= 3;
        let strip_cap_bytes = self
            .max_buffer_size
            .min(self.max_storage_buffer_binding_size)
            .min(EXPORT_MAX_STRIP_BYTES)
            & !3u64;
        let strip_out_rows =
            compute_export_strip_rows(dst_w_u32, dst_h_u32, strip_cap_bytes, needs_usm)?;
        let max_pad_rows = if needs_usm && strip_out_rows < dst_h_u32 {
            strip_out_rows.saturating_add(2)
        } else {
            strip_out_rows
        };
        let row_bytes = (dst_w as u64)
            .checked_mul(4)
            .ok_or_else(|| "Export row byte size overflow".to_string())?;
        let max_grade_bytes = (max_pad_rows as u64)
            .checked_mul(row_bytes)
            .ok_or_else(|| "Export grade strip byte size overflow".to_string())?;
        let max_rb_bytes = (strip_out_rows as u64)
            .checked_mul(row_bytes)
            .ok_or_else(|| "Export readback strip byte size overflow".to_string())?;

        self.ensure_strip_buffers(max_grade_bytes, max_rb_bytes, needs_usm)?;

        let raw_buf = self
            .raw_buf
            .as_ref()
            .ok_or_else(|| "GPU export RAW buffer missing".to_string())?;
        let out_buf = self
            .out_buf
            .as_ref()
            .ok_or_else(|| "GPU export output buffer missing".to_string())?;
        let readback_buf = self
            .readback_buf
            .as_ref()
            .ok_or_else(|| "GPU export readback buffer missing".to_string())?;

        let cube_view = if color.use_cube_lut != 0 {
            self.cube_cache
                .as_ref()
                .map(|c| &c.view)
                .unwrap_or(&self.dummy_cube_view)
        } else {
            &self.dummy_cube_view
        };
        let look_buf = if color.use_dcp != 0 {
            self.dcp_cache
                .as_ref()
                .and_then(|c| c.look_buf.as_ref())
                .unwrap_or(&self.dummy_look_buf)
        } else {
            &self.dummy_look_buf
        };
        let tc_buf = if color.use_dcp != 0 && color.has_tone_curve != 0 {
            self.dcp_cache
                .as_ref()
                .and_then(|c| c.tone_curve_buf.as_ref())
                .unwrap_or(&self.identity_tone_curve_buf)
        } else {
            &self.identity_tone_curve_buf
        };

        let bg_grade = if use_mip {
            let mip_view = &self
                .mip_cache
                .as_ref()
                .ok_or_else(|| "GPU export mip cache missing".to_string())?
                .full_view;
            self.device.create_bind_group(&wgpu::BindGroupDescriptor {
                label: Some("gpu_export_bg_grade_mip"),
                layout: &self.bgl_grade_mip,
                entries: &[
                    wgpu::BindGroupEntry {
                        binding: 6,
                        resource: self.grade_uniform_buf.as_entire_binding(),
                    },
                    wgpu::BindGroupEntry {
                        binding: 7,
                        resource: wgpu::BindingResource::TextureView(mip_view),
                    },
                    wgpu::BindGroupEntry {
                        binding: 8,
                        resource: wgpu::BindingResource::Sampler(&self.lin_sampler),
                    },
                    wgpu::BindGroupEntry {
                        binding: 9,
                        resource: wgpu::BindingResource::TextureView(cube_view),
                    },
                    wgpu::BindGroupEntry {
                        binding: 10,
                        resource: look_buf.as_entire_binding(),
                    },
                    wgpu::BindGroupEntry {
                        binding: 11,
                        resource: tc_buf.as_entire_binding(),
                    },
                    wgpu::BindGroupEntry {
                        binding: 12,
                        resource: out_buf.as_entire_binding(),
                    },
                ],
            })
        } else {
            self.device.create_bind_group(&wgpu::BindGroupDescriptor {
                label: Some("gpu_export_bg_grade_direct"),
                layout: &self.bgl_grade_direct,
                entries: &[
                    wgpu::BindGroupEntry {
                        binding: 0,
                        resource: self.dm_uniform_buf.as_entire_binding(),
                    },
                    wgpu::BindGroupEntry {
                        binding: 1,
                        resource: raw_buf.as_entire_binding(),
                    },
                    wgpu::BindGroupEntry {
                        binding: 6,
                        resource: self.grade_uniform_buf.as_entire_binding(),
                    },
                    wgpu::BindGroupEntry {
                        binding: 8,
                        resource: wgpu::BindingResource::Sampler(&self.lin_sampler),
                    },
                    wgpu::BindGroupEntry {
                        binding: 9,
                        resource: wgpu::BindingResource::TextureView(cube_view),
                    },
                    wgpu::BindGroupEntry {
                        binding: 10,
                        resource: look_buf.as_entire_binding(),
                    },
                    wgpu::BindGroupEntry {
                        binding: 11,
                        resource: tc_buf.as_entire_binding(),
                    },
                    wgpu::BindGroupEntry {
                        binding: 12,
                        resource: out_buf.as_entire_binding(),
                    },
                ],
            })
        };

        let bg_usm = if needs_usm {
            let usm_buf = self
                .usm_buf
                .as_ref()
                .ok_or_else(|| "GPU export USM buffer missing".to_string())?;
            Some(self.device.create_bind_group(&wgpu::BindGroupDescriptor {
                label: Some("gpu_export_bg_usm"),
                layout: &self.bgl_usm,
                entries: &[
                    wgpu::BindGroupEntry {
                        binding: 13,
                        resource: self.usm_uniform_buf.as_entire_binding(),
                    },
                    wgpu::BindGroupEntry {
                        binding: 14,
                        resource: out_buf.as_entire_binding(),
                    },
                    wgpu::BindGroupEntry {
                        binding: 15,
                        resource: usm_buf.as_entire_binding(),
                    },
                ],
            }))
        } else {
            None
        };

        let is_exact_1to1 = u32::from(dst_w_u32 == oriented_w && dst_h_u32 == oriented_h);
        let tone = req.tone.clamped();
        let total_out_bytes = dst_w
            .checked_mul(dst_h)
            .and_then(|n| n.checked_mul(4))
            .ok_or_else(|| "Export RGBA byte size overflow".to_string())?;
        let mut out_rgba = Vec::with_capacity(total_out_bytes);

        let mut mip_dispatched = false;
        let mut y0 = 0u32;
        while y0 < dst_h_u32 {
            let out_rows = (dst_h_u32 - y0).min(strip_out_rows);
            let pad_y0 = if needs_usm { y0.saturating_sub(1) } else { y0 };
            let pad_y1 = if needs_usm {
                (y0 + out_rows + 1).min(dst_h_u32)
            } else {
                y0 + out_rows
            };
            let pad_h = pad_y1 - pad_y0;

            let grade_u = ExportGradeUniform {
                out_w: out_w_u32,
                out_h: out_h_u32,
                dst_w: dst_w_u32,
                dst_h: dst_h_u32,
                orientation: req.orientation as u32,
                strip_y0: pad_y0,
                strip_h: pad_h,
                is_exact_1to1,
                mip_level,
                mip_w,
                mip_h,
                _pad_mip: 0,
                exposure_scale: color.exposure_scale,
                cube_shaper_inv_gamma: color.cube_shaper_inv_gamma,
                wb_r: color.wb_r,
                wb_g: color.wb_g,
                wb_b: color.wb_b,
                _pad_wb0: 0.0,
                _pad_wb1: 0.0,
                _pad_wb2: 0.0,
                m0: color.m0,
                m1: color.m1,
                m2: color.m2,
                p0: color.p0,
                p1: color.p1,
                p2: color.p2,
                s2d0: color.s2d0,
                s2d1: color.s2d1,
                s2d2: color.s2d2,
                cube_domain_min: color.cube_domain_min,
                cube_domain_inv_span: color.cube_domain_inv_span,
                use_cube_lut: color.use_cube_lut,
                cube_size: color.cube_size,
                dst_is_srgb: color.dst_is_srgb,
                oetf_mode: color.oetf_mode,
                use_dcp: color.use_dcp,
                look_h_divs: color.look_h_divs,
                look_s_divs: color.look_s_divs,
                look_v_divs: color.look_v_divs,
                look_encoding: color.look_encoding,
                has_tone_curve: color.has_tone_curve,
                _pad_flags0: 0,
                _pad_flags1: 0,
                tone_contrast: tone.contrast,
                tone_highlights: tone.highlights,
                tone_shadows: tone.shadows,
                tone_whites: tone.whites,
                tone_blacks: tone.blacks,
                _pad0: 0.0,
                _pad1: 0.0,
                _pad2: 0.0,
            };
            self.queue
                .write_buffer(&self.grade_uniform_buf, 0, bytemuck::bytes_of(&grade_u));

            if needs_usm {
                let usm_u = ExportUsmUniform {
                    dst_w: dst_w_u32,
                    dst_h: dst_h_u32,
                    strip_y0: y0,
                    strip_h: out_rows,
                    pad_y0,
                    pad_h,
                    _pad0: 0,
                    _pad1: 0,
                };
                self.queue
                    .write_buffer(&self.usm_uniform_buf, 0, bytemuck::bytes_of(&usm_u));
            }

            let mut encoder =
                self.device
                    .create_command_encoder(&wgpu::CommandEncoderDescriptor {
                        label: Some("gpu_export_strip_encoder"),
                    });

            // Build L1..L5 mip chain once in the first strip's command buffer.
            if use_mip && !mip_dispatched {
                mip_dispatched = true;
                if let Some(ref mip_cache) = self.mip_cache {
                    let bg_half = self.device.create_bind_group(&wgpu::BindGroupDescriptor {
                        label: Some("gpu_export_bg_half"),
                        layout: &self.bgl_demosaic,
                        entries: &[
                            wgpu::BindGroupEntry {
                                binding: 0,
                                resource: self.dm_uniform_buf.as_entire_binding(),
                            },
                            wgpu::BindGroupEntry {
                                binding: 1,
                                resource: raw_buf.as_entire_binding(),
                            },
                            wgpu::BindGroupEntry {
                                binding: 2,
                                resource: wgpu::BindingResource::TextureView(
                                    &mip_cache.level_views[0],
                                ),
                            },
                        ],
                    });
                    {
                        let mut pass = encoder.begin_compute_pass(&wgpu::ComputePassDescriptor {
                            label: Some("gpu_export_pass_bayer_to_half"),
                            timestamp_writes: None,
                        });
                        pass.set_pipeline(&self.pipe_bayer_to_half);
                        pass.set_bind_group(0, &bg_half, &[]);
                        pass.dispatch_workgroups(half_w.div_ceil(8), half_h.div_ceil(8), 1);
                    }
                    for lvl in 0..mip_cache.mip_sizes.len().saturating_sub(1) {
                        let (dw, dh) = mip_cache.mip_sizes[lvl + 1];
                        let bg_mip = self.device.create_bind_group(&wgpu::BindGroupDescriptor {
                            label: Some("gpu_export_bg_mip"),
                            layout: &self.bgl_mip,
                            entries: &[
                                wgpu::BindGroupEntry {
                                    binding: 3,
                                    resource: self.mip_uniform_bufs[lvl].as_entire_binding(),
                                },
                                wgpu::BindGroupEntry {
                                    binding: 4,
                                    resource: wgpu::BindingResource::TextureView(
                                        &mip_cache.level_views[lvl],
                                    ),
                                },
                                wgpu::BindGroupEntry {
                                    binding: 5,
                                    resource: wgpu::BindingResource::TextureView(
                                        &mip_cache.level_views[lvl + 1],
                                    ),
                                },
                            ],
                        });
                        let mut pass = encoder.begin_compute_pass(&wgpu::ComputePassDescriptor {
                            label: Some("gpu_export_pass_mip_downsample"),
                            timestamp_writes: None,
                        });
                        pass.set_pipeline(&self.pipe_mip_downsample);
                        pass.set_bind_group(0, &bg_mip, &[]);
                        pass.dispatch_workgroups(dw.div_ceil(16), dh.div_ceil(16), 1);
                    }
                }
            }

            // Grade pass
            {
                let mut pass = encoder.begin_compute_pass(&wgpu::ComputePassDescriptor {
                    label: Some(if use_mip {
                        "gpu_export_pass_grade_mip"
                    } else {
                        "gpu_export_pass_grade_direct"
                    }),
                    timestamp_writes: None,
                });
                pass.set_pipeline(if use_mip {
                    &self.pipe_grade_mip
                } else {
                    &self.pipe_grade_direct
                });
                pass.set_bind_group(0, &bg_grade, &[]);
                pass.dispatch_workgroups(dst_w_u32.div_ceil(16), pad_h.div_ceil(16), 1);
            }

            let strip_bytes = (out_rows as usize) * dst_w * 4;
            if let (true, Some(ref bg_u), Some(ref usm_buf)) = (needs_usm, &bg_usm, &self.usm_buf) {
                {
                    let mut pass = encoder.begin_compute_pass(&wgpu::ComputePassDescriptor {
                        label: Some("gpu_export_pass_usm"),
                        timestamp_writes: None,
                    });
                    pass.set_pipeline(&self.pipe_usm);
                    pass.set_bind_group(0, bg_u, &[]);
                    pass.dispatch_workgroups(dst_w_u32.div_ceil(16), out_rows.div_ceil(16), 1);
                }
                encoder.copy_buffer_to_buffer(usm_buf, 0, readback_buf, 0, strip_bytes as u64);
            } else {
                encoder.copy_buffer_to_buffer(out_buf, 0, readback_buf, 0, strip_bytes as u64);
            }

            self.queue.submit(Some(encoder.finish()));
            Self::read_mapped_staging(&self.device, readback_buf, strip_bytes, &mut out_rgba)?;

            y0 = y0.saturating_add(out_rows);
        }

        Ok(GpuExportOutput {
            width: dst_w,
            height: dst_h,
            rgba: out_rgba,
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn export_uniform_sizes_are_16_byte_aligned() {
        assert_eq!(size_of::<ExportGradeUniform>(), 336);
        assert_eq!(size_of::<ExportGradeUniform>() % 16, 0);
        assert_eq!(size_of::<ExportUsmUniform>(), 32);
        assert_eq!(size_of::<ExportUsmUniform>() % 16, 0);
    }

    #[test]
    fn export_wgsl_parses_and_validates_with_naga() {
        let module = wgpu::naga::front::wgsl::parse_str(EXPORT_SHADER_SOURCE)
            .expect("export.wgsl failed WGSL parsing");
        let mut validator = wgpu::naga::valid::Validator::new(
            wgpu::naga::valid::ValidationFlags::all(),
            wgpu::naga::valid::Capabilities::empty(),
        );
        validator
            .validate(&module)
            .expect("export.wgsl failed naga validation");
    }

    #[test]
    fn oriented_crop_dimensions_swaps_axes_for_rotations_5_to_8() {
        for orient in [1u16, 2, 3, 4] {
            assert_eq!(oriented_crop_dimensions(8256, 5504, orient), (8256, 5504));
        }
        for orient in [5u16, 6, 7, 8] {
            assert_eq!(oriented_crop_dimensions(8256, 5504, orient), (5504, 8256));
        }
    }

    #[test]
    fn should_use_mip_export_path_selects_downscale_vs_direct() {
        // 45MP Z8 (8256x5504 -> half 4128x2752) on 8192 max_texture_dim:
        // Original -> direct MHC
        assert!(!should_use_mip_export_path(8256, 5504, 4128, 2752, 1, 8192));
        // 3840 & 2048 -> mip path
        assert!(should_use_mip_export_path(3840, 2560, 4128, 2752, 1, 8192));
        assert!(should_use_mip_export_path(2048, 1365, 4128, 2752, 1, 8192));
        // Portrait orientation 6 (oriented half 2752x4128): 1365x2048 -> mip path
        assert!(should_use_mip_export_path(1365, 2048, 4128, 2752, 6, 8192));
        // 24MP (6000x4000 -> half 3000x2000) exported to 3840x2560 -> direct (never upscale L1)
        assert!(!should_use_mip_export_path(3840, 2560, 3000, 2000, 1, 8192));
        // Constrained GPU (max_texture_dim=2048) with 4128x2752 half -> fallback direct
        assert!(!should_use_mip_export_path(2048, 1365, 4128, 2752, 1, 2048));
    }

    #[test]
    fn compute_export_strip_rows_handles_single_and_multi_strip_usm() {
        let cap = 128 * 1024 * 1024;
        // 2048x1365 fits in single strip (11.2 MB)
        assert_eq!(compute_export_strip_rows(2048, 1365, cap, true).unwrap(), 1365);
        // 8256x5504 (181.8 MB) splits into strips; USM reserves 2 halo rows
        let rows_no_usm = compute_export_strip_rows(8256, 5504, cap, false).unwrap();
        let rows_usm = compute_export_strip_rows(8256, 5504, cap, true).unwrap();
        assert_eq!(rows_no_usm, (cap / (8256 * 4)) as u32);
        assert_eq!(rows_usm, rows_no_usm - 2);
        assert!(((rows_usm + 2) as u64) * 8256 * 4 <= cap);
        // Reject zero dimensions
        assert!(compute_export_strip_rows(0, 100, cap, false).is_err());
        assert!(compute_export_strip_rows(100, 0, cap, true).is_err());
    }

    #[test]
    fn gpu_export_synthetic_orient_resize_and_usm_smoke() {
        // Headless Windows CI only exposes Microsoft Basic Render Driver (WARP),
        // which crashes with STATUS_ACCESS_VIOLATION on compute pipeline tests.
        if cfg!(windows) && std::env::var_os("CI").is_some() {
            return;
        }
        let Ok(mut gpu) = GpuExportEngine::new() else {
            return;
        };
        let (w, h) = (64usize, 48usize);
        let mut raw = vec![0u16; w * h];
        // Left half dark gray, right half bright gray to exercise USM step-edge sharpening & orient
        for y in 0..h {
            for x in 0..w {
                let sig = if x < w / 2 { 2500u16 } else { 9000u16 };
                raw[y * w + x] = 1000 + sig;
            }
        }
        let dev_params = RawDevelopParams {
            cam_to_xyz_norm: [
                [0.4124, 0.3576, 0.1805, 0.0],
                [0.2126, 0.7152, 0.0722, 0.0],
                [0.0193, 0.1192, 0.9505, 0.0],
            ],
            xyz_to_cam: [
                [3.2406, -1.5372, -0.4986],
                [-0.9689, 1.8758, 0.0415],
                [0.0557, -0.2040, 1.0570],
            ],
            wb_coeffs: [1.0, 1.0, 1.0, 1.0],
            black_bayer: [1000.0; 4],
            white_bayer: [16383.0; 4],
            crop_rect: None,
            layout: crate::focus::BayerLayout {
                r: (0, 0),
                g1: (1, 0),
                g2: (0, 1),
                b: (1, 1),
            },
        };

        // 1) Direct 1:1 with orientation=6 (90 deg CW -> 48x64, top dark / bottom bright)
        let out_direct = gpu
            .export_photo(&GpuExportRequest {
                raw_pixels: &raw,
                width: w,
                height: h,
                orientation: 6,
                dev_params,
                bl_thresholds: [0; 4],
                exposure_ev: 0.0,
                tone: ToneAdjustments::default(),
                wb_temp_kelvin: None,
                dst_color_space: ColorSpace::Srgb,
                color_mode: DevelopColorMode::Linear,
                cube_lut: None,
                dcp_profile: None,
                long_edge: ResizeLongEdge::Original,
                sharpen_for_screen: false,
            })
            .expect("direct orient=6 export");
        assert_eq!((out_direct.width, out_direct.height), (48, 64));
        assert_eq!(out_direct.rgba.len(), 48 * 64 * 4);
        let top_r = out_direct.rgba[(8 * 48 + 24) * 4];
        let bot_r = out_direct.rgba[(56 * 48 + 24) * 4];
        assert!(
            bot_r > top_r + 30,
            "orient=6 should map bright right half to bottom: top={top_r}, bot={bot_r}"
        );

        // 2) Mip downscale path (long_edge=32 -> 32x24) with & without GPU USM sharpen
        let out_mip_plain = gpu
            .export_photo(&GpuExportRequest {
                raw_pixels: &raw,
                width: w,
                height: h,
                orientation: 1,
                dev_params,
                bl_thresholds: [0; 4],
                exposure_ev: 0.0,
                tone: ToneAdjustments::default(),
                wb_temp_kelvin: None,
                dst_color_space: ColorSpace::Srgb,
                color_mode: DevelopColorMode::Linear,
                cube_lut: None,
                dcp_profile: None,
                long_edge: ResizeLongEdge::Custom(32),
                sharpen_for_screen: false,
            })
            .expect("mip downscale plain export");
        assert_eq!((out_mip_plain.width, out_mip_plain.height), (32, 24));

        let out_mip_usm = gpu
            .export_photo(&GpuExportRequest {
                raw_pixels: &raw,
                width: w,
                height: h,
                orientation: 1,
                dev_params,
                bl_thresholds: [0; 4],
                exposure_ev: 0.0,
                tone: ToneAdjustments::default(),
                wb_temp_kelvin: None,
                dst_color_space: ColorSpace::Srgb,
                color_mode: DevelopColorMode::Linear,
                cube_lut: None,
                dcp_profile: None,
                long_edge: ResizeLongEdge::Custom(32),
                sharpen_for_screen: true,
            })
            .expect("mip downscale USM export");
        assert_eq!((out_mip_usm.width, out_mip_usm.height), (32, 24));
        // Border pixel untouched
        assert_eq!(&out_mip_usm.rgba[0..4], &out_mip_plain.rgba[0..4]);
        // Step edge around x=15/16 is accentuated by USM
        let plain_l = out_mip_plain.rgba[(12 * 32 + 15) * 4];
        let plain_r = out_mip_plain.rgba[(12 * 32 + 16) * 4];
        let usm_l = out_mip_usm.rgba[(12 * 32 + 15) * 4];
        let usm_r = out_mip_usm.rgba[(12 * 32 + 16) * 4];
        assert!(
            (usm_r as i32 - usm_l as i32) > (plain_r as i32 - plain_l as i32),
            "expected USM to increase step contrast: plain=({plain_l},{plain_r}), usm=({usm_l},{usm_r})"
        );

        // 3) Stage 2 standard sRGB 3D LUT (swap R and B channels) applied over Stage 1 Linear Matrix
        let swap_rb_cube = crate::cube_lut::parse_cube(
            "TITLE \"SwapRB\"\nLUT_3D_SIZE 2\n\
             0 0 0\n0 0 1\n0 1 0\n0 1 1\n1 0 0\n1 0 1\n1 1 0\n1 1 1\n",
        )
        .unwrap();
        let mut red_raw = vec![1000u16; w * h];
        for y in 0..h {
            for x in 0..w {
                if x % 2 == 0 && y % 2 == 0 {
                    // R channel high, G/B near black
                    red_raw[y * w + x] = 10000;
                }
            }
        }
        let out_srgb_lut = gpu
            .export_photo(&GpuExportRequest {
                raw_pixels: &red_raw,
                width: w,
                height: h,
                orientation: 1,
                dev_params,
                bl_thresholds: [0; 4],
                exposure_ev: 0.0,
                tone: ToneAdjustments::default(),
                wb_temp_kelvin: None,
                dst_color_space: ColorSpace::Srgb,
                color_mode: DevelopColorMode::CubeLut,
                cube_lut: Some(Arc::new(swap_rb_cube)),
                dcp_profile: None,
                long_edge: ResizeLongEdge::Custom(32),
                sharpen_for_screen: false,
            })
            .expect("srgb 3D LUT export");
        let center_px = &out_srgb_lut.rgba[(12 * 32 + 16) * 4..][..4];
        assert!(
            center_px[2] > center_px[0] + 60,
            "sRGB swap-RB LUT should map red input to blue output: got {:?}",
            center_px
        );
    }
}
