//! Shared-device GPU RAW pipeline integrated directly with `eframe`'s `wgpu::Device`.
//!
//! Architecture:
//! - Tier 1 GPU VRAM Slot Ring (`GpuRawSlot`): holds packed 16-bit Bayer RAW buffer +
//!   precomputed `Rgba16Float` linear camera-RGB mipmap chain (`L1..L5`).
//! - On-demand `cs_demosaic_roi` (`Pass B`): computes 1:1 5x5 MHC demosaic only for the
//!   currently visible sensor ROI when zoomed above `roi_min_zoom`, with spatial hysteresis
//!   caching so panning within margin and dragging grading sliders skip demosaic entirely.
//! - Real-time `fs_viewport_grade` (`egui_wgpu::CallbackTrait`): samples `roi_linear_tex`
//!   or `linear_mip_tex` with an exact 4-tap hardware bilinear fractional-area box filter,
//!   applies WB/Exposure/CubeLut/DCP/Gamut/OETF/Tone/Clipping, and outputs directly to the
//!   swapchain with ZERO CPU readback and ZERO `device.poll(PollType::Wait)`.

use std::mem::size_of;
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex};
use std::time::Instant;

use eframe::egui;
use eframe::egui_wgpu;

use crate::black_level_fix::BlackLevelFixResult;
use crate::cache_policy::{detect_total_system_ram_bytes, CacheBudgetPolicy};
use crate::color::{cam_to_dst_rgb_matrix, ColorSpace};
use crate::cube_lut::{CubeInputSpace, CubeLut};
use crate::dcp::DcpProfile;
use crate::focus_gpu::{srgb_to_dst_matrix, DevelopColorMode, RawDevelopParams, ToneAdjustments};
use crate::wb;

pub mod export;

const SHADER_SOURCE: &str = include_str!("shaders.wgsl");
pub(crate) const MAX_MIP_LEVELS: usize = 5;
pub(crate) const TONE_CURVE_LEN: usize = 1024;
const ROI_MARGIN_PX: u32 = 64;
const MIN_GPU_RAW_BUFFER_BYTES: u64 = 128 * 1024 * 1024;
const MIN_GPU_RAW_WORKGROUP_STORAGE_BYTES: u32 = 6400;

/// Validates that the shared `wgpu::Device` limits support all compute, storage, and texture
/// bindings required by the GPU-direct RAW pipeline. Returns `Err` on constrained / GL fallback
/// adapters so callers degrade cleanly to Embedded JPEG without panicking.
pub fn validate_device_limits(limits: &wgpu::Limits) -> Result<(), String> {
    if limits.max_storage_buffers_per_shader_stage < 2 {
        return Err(format!(
            "max_storage_buffers_per_shader_stage={} < 2",
            limits.max_storage_buffers_per_shader_stage
        ));
    }
    if limits.max_storage_textures_per_shader_stage < 1 {
        return Err(format!(
            "max_storage_textures_per_shader_stage={} < 1",
            limits.max_storage_textures_per_shader_stage
        ));
    }
    if limits.max_sampled_textures_per_shader_stage < 3 {
        return Err(format!(
            "max_sampled_textures_per_shader_stage={} < 3",
            limits.max_sampled_textures_per_shader_stage
        ));
    }
    if limits.max_compute_workgroups_per_dimension < 1 {
        return Err(format!(
            "max_compute_workgroups_per_dimension={} < 1",
            limits.max_compute_workgroups_per_dimension
        ));
    }
    if limits.max_compute_invocations_per_workgroup < 256
        || limits.max_compute_workgroup_size_x < 16
        || limits.max_compute_workgroup_size_y < 16
    {
        return Err(format!(
            "compute workgroup limits too small (invocations={}, size={}x{})",
            limits.max_compute_invocations_per_workgroup,
            limits.max_compute_workgroup_size_x,
            limits.max_compute_workgroup_size_y
        ));
    }
    if limits.max_compute_workgroup_storage_size < MIN_GPU_RAW_WORKGROUP_STORAGE_BYTES {
        return Err(format!(
            "max_compute_workgroup_storage_size={} < {}",
            limits.max_compute_workgroup_storage_size, MIN_GPU_RAW_WORKGROUP_STORAGE_BYTES
        ));
    }
    if limits.max_buffer_size < MIN_GPU_RAW_BUFFER_BYTES {
        return Err(format!(
            "max_buffer_size={} < {} MiB",
            limits.max_buffer_size,
            MIN_GPU_RAW_BUFFER_BYTES / (1024 * 1024)
        ));
    }
    if (limits.max_storage_buffer_binding_size as u64) < MIN_GPU_RAW_BUFFER_BYTES {
        return Err(format!(
            "max_storage_buffer_binding_size={} < {} MiB",
            limits.max_storage_buffer_binding_size,
            MIN_GPU_RAW_BUFFER_BYTES / (1024 * 1024)
        ));
    }
    if limits.max_texture_dimension_2d < 2048 {
        return Err(format!(
            "max_texture_dimension_2d={} < 2048",
            limits.max_texture_dimension_2d
        ));
    }
    if limits.max_texture_dimension_3d < 64 {
        return Err(format!(
            "max_texture_dimension_3d={} < 64",
            limits.max_texture_dimension_3d
        ));
    }
    Ok(())
}

/// Guards an incoming upload's pin request against a newer active photo already pinned on the UI
/// thread. If `current_pinned` already points to a different path, a stale upload must neither
/// evict that active photo nor overwrite `pinned_path`.
pub fn effective_upload_pin(
    requested_pin: bool,
    incoming_path: &Path,
    current_pinned: Option<&Path>,
) -> bool {
    requested_pin && (current_pinned.is_none() || current_pinned == Some(incoming_path))
}
const ROI_FILTER_PAD_PX: u32 = 2;

#[repr(C)]
#[derive(Copy, Clone, Debug, bytemuck::Pod, bytemuck::Zeroable)]
pub struct DemosaicUniform {
    pub width: u32,
    pub height: u32,
    pub crop_x: u32,
    pub crop_y: u32,

    pub out_w: u32,
    pub out_h: u32,
    pub roi_x: u32,
    pub roi_y: u32,

    pub roi_w: u32,
    pub roi_h: u32,
    pub r_pos: u32,
    pub g1_pos: u32,

    pub g2_pos: u32,
    pub b_pos: u32,
    pub _pad0: u32,
    pub _pad1: u32,

    pub bl_thresholds: [u32; 4],

    pub black_r: f32,
    pub black_g1: f32,
    pub black_g2: f32,
    pub black_b: f32,

    pub inv_range_r: f32,
    pub inv_range_g: f32,
    pub inv_range_b: f32,
    pub clip_thresh: f32,
}

const _: () = assert!(size_of::<DemosaicUniform>() == 112);

#[repr(C)]
#[derive(Copy, Clone, Debug, bytemuck::Pod, bytemuck::Zeroable)]
pub struct MipDownsampleUniform {
    pub src_w: u32,
    pub src_h: u32,
    pub dst_w: u32,
    pub dst_h: u32,
}

const _: () = assert!(size_of::<MipDownsampleUniform>() == 16);

#[repr(C)]
#[derive(Copy, Clone, Debug, bytemuck::Pod, bytemuck::Zeroable)]
pub struct GradeUniform {
    pub uv_origin: [f32; 2],
    pub uv_scale: [f32; 2],

    pub out_w: u32,
    pub out_h: u32,
    pub orientation: u32,
    pub use_roi: u32,

    pub roi_x: u32,
    pub roi_y: u32,
    pub roi_w: u32,
    pub roi_h: u32,

    pub roi_tex_w: u32,
    pub roi_tex_h: u32,
    pub mip_level: u32,
    pub target_is_srgb: u32,

    pub mip_w: u32,
    pub mip_h: u32,
    pub _pad_dim0: u32,
    pub _pad_dim1: u32,

    pub zoom_phys: f32,
    pub exposure_scale: f32,
    pub cube_shaper_inv_gamma: f32,
    pub _pad_z: f32,

    pub wb_r: f32,
    pub wb_g: f32,
    pub wb_b: f32,
    pub _pad_wb: f32,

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
    pub show_clip: u32,
    pub _pad_flags: u32,

    pub tone_contrast: f32,
    pub tone_highlights: f32,
    pub tone_shadows: f32,
    pub tone_whites: f32,

    pub tone_blacks: f32,
    pub _pad0: f32,
    pub _pad1: f32,
    pub _pad2: f32,
}

const _: () = assert!(size_of::<GradeUniform>() == 368);

/// Rectangle in unrotated crop-space pixel coordinates (`0..out_w`, `0..out_h`).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct RoiRect {
    pub x: u32,
    pub y: u32,
    pub w: u32,
    pub h: u32,
}

impl RoiRect {
    pub fn contains(&self, inner: RoiRect) -> bool {
        inner.x >= self.x
            && inner.y >= self.y
            && inner.x.saturating_add(inner.w) <= self.x.saturating_add(self.w)
            && inner.y.saturating_add(inner.h) <= self.y.saturating_add(self.h)
    }
}

/// Converts a finite IEEE-754 `f32` to IEEE-754 binary16 (`f16`) bits (round-to-nearest-even).
/// Used to upload `.cube` 3D LUTs into universally filterable `Rgba16Float` 3D textures.
pub fn f32_to_f16_bits(val: f32) -> u16 {
    let bits = val.to_bits();
    let sign = ((bits >> 16) & 0x8000) as u16;
    let exp = ((bits >> 23) & 0xFF) as i32;
    let frac = bits & 0x007F_FFFF;

    if exp == 0xFF {
        // NaN or Inf
        if frac != 0 {
            return sign | 0x7E00;
        }
        return sign | 0x7C00;
    }

    let unbiased = exp - 127;
    if unbiased > 15 {
        // Overflow -> clamp to max finite f16 (65504.0) to avoid Inf in LUT sampling
        return sign | 0x7BFF;
    }

    if unbiased < -14 {
        // Subnormal or underflow to zero
        if unbiased < -24 {
            return sign;
        }
        let shift = (-14 - unbiased) as u32;
        let mant = 0x0080_0000u32 | frac;
        let round_bit = 1u32 << (shift + 12);
        let mask = (1u32 << (shift + 13)) - 1;
        let mut h_mant = mant >> (shift + 13);
        let rem = mant & mask;
        if rem > round_bit || (rem == round_bit && (h_mant & 1) != 0) {
            h_mant += 1;
        }
        return sign | (h_mant as u16);
    }

    let h_exp = ((unbiased + 15) as u32) << 10;
    let mut h_mant = frac >> 13;
    let rem = frac & 0x1FFF;
    if rem > 0x1000 || (rem == 0x1000 && (h_mant & 1) != 0) {
        h_mant += 1;
        if h_mant == 0x0400 {
            let next_exp = h_exp + 0x0400;
            if next_exp >= 0x7C00 {
                return sign | 0x7BFF;
            }
            return sign | (next_exp as u16);
        }
    }
    sign | ((h_exp | h_mant) as u16)
}

/// Default Tier 1 GPU VRAM slot ring capacity based on adapter type and max buffer size.
pub fn default_slot_capacity(device_type: wgpu::DeviceType, max_buffer_size: u64) -> usize {
    match device_type {
        wgpu::DeviceType::DiscreteGpu => {
            if max_buffer_size >= 1024 * 1024 * 1024 {
                4
            } else {
                3
            }
        }
        _ => 2,
    }
}

/// Computes the dynamic zoom threshold above which 1:1 sensor ROI demosaic activates.
/// Ensures the visible sensor span fits comfortably within `max_texture_dim - 8`.
pub fn compute_roi_min_zoom(
    viewport_phys_w: f32,
    viewport_phys_h: f32,
    max_texture_dim: u32,
) -> f32 {
    let safe_dim = max_texture_dim.saturating_sub(8).max(1) as f32;
    let min_w = viewport_phys_w.max(0.0) / safe_dim;
    let min_h = viewport_phys_h.max(0.0) / safe_dim;
    0.5_f32.max(min_w).max(min_h).min(1.0)
}

/// Selects the coarsest mip level `k` in `0..mip_count` where level `0` is `L1` (half-res)
/// such that 1 screen pixel covers `[1.0, 2.0)` texels on mip level `k`.
pub fn choose_mip_level(zoom_phys: f32, mip_count: usize) -> u32 {
    if mip_count <= 1 || !zoom_phys.is_finite() || zoom_phys <= 0.0 {
        return 0;
    }
    let ratio = 0.5 / zoom_phys;
    if ratio <= 1.0 {
        return 0;
    }
    let lvl = ratio.log2().floor().max(0.0) as usize;
    lvl.min(mip_count - 1) as u32
}

/// Maps an oriented UV coordinate in `[0, 1]^2` back to unrotated crop UV in `[0, 1]^2`.
pub fn unorient_uv_cpu(u: f32, v: f32, orientation: u16) -> (f32, f32) {
    match orientation {
        2 => (1.0 - u, v),
        3 => (1.0 - u, 1.0 - v),
        4 => (u, 1.0 - v),
        5 => (v, u),
        6 => (v, 1.0 - u),
        7 => (1.0 - v, 1.0 - u),
        8 => (1.0 - v, u),
        _ => (u, v),
    }
}

/// Computes `(tight_padded_visible_rect, expanded_margin_roi_rect)` in unrotated crop-space
/// pixel coordinates for the current viewport. Returns `None` if the visible crop region is
/// empty or exceeds `max_texture_dim`.
pub fn compute_roi_rects(
    uv_origin: [f32; 2],
    uv_scale: [f32; 2],
    orientation: u16,
    out_w: u32,
    out_h: u32,
    margin_px: u32,
    max_texture_dim: u32,
) -> Option<(RoiRect, RoiRect)> {
    if out_w == 0 || out_h == 0 || max_texture_dim == 0 {
        return None;
    }
    let u0 = uv_origin[0].min(uv_origin[0] + uv_scale[0]).clamp(0.0, 1.0);
    let u1 = uv_origin[0].max(uv_origin[0] + uv_scale[0]).clamp(0.0, 1.0);
    let v0 = uv_origin[1].min(uv_origin[1] + uv_scale[1]).clamp(0.0, 1.0);
    let v1 = uv_origin[1].max(uv_origin[1] + uv_scale[1]).clamp(0.0, 1.0);
    if u1 <= u0 + 1e-6 || v1 <= v0 + 1e-6 {
        return None;
    }

    let corners = [
        unorient_uv_cpu(u0, v0, orientation),
        unorient_uv_cpu(u1, v0, orientation),
        unorient_uv_cpu(u0, v1, orientation),
        unorient_uv_cpu(u1, v1, orientation),
    ];
    let su_min = corners.iter().map(|c| c.0).fold(1.0_f32, f32::min).clamp(0.0, 1.0);
    let su_max = corners.iter().map(|c| c.0).fold(0.0_f32, f32::max).clamp(0.0, 1.0);
    let sv_min = corners.iter().map(|c| c.1).fold(1.0_f32, f32::min).clamp(0.0, 1.0);
    let sv_max = corners.iter().map(|c| c.1).fold(0.0_f32, f32::max).clamp(0.0, 1.0);

    let tight_x0 = ((su_min * out_w as f32).floor() as u32).saturating_sub(ROI_FILTER_PAD_PX);
    let tight_y0 = ((sv_min * out_h as f32).floor() as u32).saturating_sub(ROI_FILTER_PAD_PX);
    let tight_x1 = ((su_max * out_w as f32).ceil() as u32)
        .saturating_add(ROI_FILTER_PAD_PX)
        .min(out_w);
    let tight_y1 = ((sv_max * out_h as f32).ceil() as u32)
        .saturating_add(ROI_FILTER_PAD_PX)
        .min(out_h);

    let tight_w = tight_x1.saturating_sub(tight_x0).max(1);
    let tight_h = tight_y1.saturating_sub(tight_y0).max(1);
    if tight_w > max_texture_dim || tight_h > max_texture_dim {
        return None;
    }
    let tight = RoiRect {
        x: tight_x0,
        y: tight_y0,
        w: tight_w,
        h: tight_h,
    };

    // Expand by margin_px (even-aligned) while keeping w, h <= max_texture_dim
    let max_extra_x = max_texture_dim.saturating_sub(tight_w) / 2;
    let max_extra_y = max_texture_dim.saturating_sub(tight_h) / 2;
    let mx = margin_px.min(max_extra_x);
    let my = margin_px.min(max_extra_y);

    let exp_x0 = tight_x0.saturating_sub(mx) & !1u32;
    let exp_y0 = tight_y0.saturating_sub(my) & !1u32;
    let exp_x1 = tight_x1.saturating_add(mx).min(out_w);
    let exp_y1 = tight_y1.saturating_add(my).min(out_h);

    let mut exp_w = exp_x1.saturating_sub(exp_x0).max(1);
    let mut exp_h = exp_y1.saturating_sub(exp_y0).max(1);
    if exp_w > max_texture_dim {
        exp_w = max_texture_dim;
    }
    if exp_h > max_texture_dim {
        exp_h = max_texture_dim;
    }

    let expanded = RoiRect {
        x: exp_x0,
        y: exp_y0,
        w: exp_w,
        h: exp_h,
    };

    if expanded.contains(tight) {
        Some((tight, expanded))
    } else {
        Some((tight, tight))
    }
}

/// Slot ring insertion/eviction decision (pure function for unit testing).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum SlotRingAction {
    /// Replace existing slot at index.
    Replace(usize),
    /// Append new slot (under capacity).
    PushNew,
    /// Evict unpinned LRU slot at index and insert there.
    Evict(usize),
    /// Skip insertion because all slots are pinned and incoming request is non-pinned.
    SkipPinned,
}

pub fn decide_slot_ring_action(
    slots: &[(&Path, u64)],
    max_slots: usize,
    incoming_path: &Path,
    pinned_path: Option<&Path>,
    pin_incoming: bool,
) -> SlotRingAction {
    if let Some(pos) = slots.iter().position(|(p, _)| *p == incoming_path) {
        return SlotRingAction::Replace(pos);
    }
    if slots.len() < max_slots.max(1) {
        return SlotRingAction::PushNew;
    }
    let victim = slots
        .iter()
        .enumerate()
        .filter(|(_, (p, _))| pinned_path != Some(*p))
        .min_by_key(|(_, (_, seq))| *seq)
        .map(|(i, _)| i);
    if let Some(idx) = victim {
        SlotRingAction::Evict(idx)
    } else if pin_incoming {
        // Incoming active photo replaces the previous pinned slot when max_slots == 1.
        let oldest = slots
            .iter()
            .enumerate()
            .min_by_key(|(_, (_, seq))| *seq)
            .map(|(i, _)| i)
            .unwrap_or(0);
        SlotRingAction::Evict(oldest)
    } else {
        SlotRingAction::SkipPinned
    }
}

/// Byte-budgeted slot ring insertion/multi-eviction plan (pure function for unit testing).
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum SlotRingPlan {
    /// Replace existing slot at `replace_idx`, plus any additional unpinned slots to trim.
    Replace {
        replace_idx: usize,
        extra_evict_indices: Vec<usize>,
    },
    /// Evict listed unpinned victim indices (oldest first) and append the incoming slot.
    Insert { evict_indices: Vec<usize> },
    /// Skip insertion because pinned slot(s) prevent fitting an incoming non-pinned slot.
    SkipPinned,
}

pub fn decide_slot_ring_evictions(
    slots: &[(&Path, u64, u64)],
    policy: &CacheBudgetPolicy,
    target_path: &Path,
    incoming_bytes: u64,
    pinned_path: Option<&Path>,
    pin_incoming: bool,
) -> SlotRingPlan {
    let max_slots = policy.gpu_max_slots.max(1);
    let min_slots = policy.gpu_min_slots.min(max_slots).max(1);

    if let Some(replace_idx) = slots.iter().position(|(p, _, _)| *p == target_path) {
        let mut remaining_slots = slots.len();
        let old_bytes = slots[replace_idx].2;
        let mut remaining_bytes = slots
            .iter()
            .map(|(_, _, b)| *b)
            .sum::<u64>()
            .saturating_sub(old_bytes)
            .saturating_add(incoming_bytes);
        let mut extra_evict_indices = Vec::new();
        while remaining_slots > max_slots
            || (remaining_bytes > policy.gpu_max_bytes && remaining_slots > min_slots)
        {
            let victim = slots
                .iter()
                .enumerate()
                .filter(|(idx, (p, _, _))| {
                    *idx != replace_idx
                        && pinned_path != Some(*p)
                        && !extra_evict_indices.contains(idx)
                })
                .min_by_key(|(_, (_, seq, _))| *seq)
                .map(|(i, _)| i);
            let Some(v_idx) = victim else {
                break;
            };
            extra_evict_indices.push(v_idx);
            remaining_slots = remaining_slots.saturating_sub(1);
            remaining_bytes = remaining_bytes.saturating_sub(slots[v_idx].2);
        }
        return SlotRingPlan::Replace {
            replace_idx,
            extra_evict_indices,
        };
    }

    let mut remaining_slots = slots.len();
    let mut remaining_bytes: u64 = slots.iter().map(|(_, _, b)| *b).sum();
    let mut evict_indices = Vec::new();

    while (remaining_slots + 1) > max_slots
        || (remaining_bytes.saturating_add(incoming_bytes) > policy.gpu_max_bytes
            && (remaining_slots + 1) > min_slots)
    {
        let victim = slots
            .iter()
            .enumerate()
            .filter(|(idx, (p, _, _))| pinned_path != Some(*p) && !evict_indices.contains(idx))
            .min_by_key(|(_, (_, seq, _))| *seq)
            .map(|(i, _)| i);
        let Some(v_idx) = victim else {
            break;
        };
        evict_indices.push(v_idx);
        remaining_slots = remaining_slots.saturating_sub(1);
        remaining_bytes = remaining_bytes.saturating_sub(slots[v_idx].2);
    }

    if (remaining_slots + 1) > max_slots {
        if pin_incoming {
            if let Some(oldest) = slots
                .iter()
                .enumerate()
                .filter(|(idx, _)| !evict_indices.contains(idx))
                .min_by_key(|(_, (_, seq, _))| *seq)
                .map(|(i, _)| i)
            {
                evict_indices.push(oldest);
            }
            return SlotRingPlan::Insert { evict_indices };
        }
        return SlotRingPlan::SkipPinned;
    }

    SlotRingPlan::Insert { evict_indices }
}

pub(crate) fn compute_mip_sizes(half_w: u32, half_h: u32) -> Vec<(u32, u32)> {
    let mut sizes = Vec::with_capacity(MAX_MIP_LEVELS);
    let mut w = half_w.max(1);
    let mut h = half_h.max(1);
    sizes.push((w, h));
    while sizes.len() < MAX_MIP_LEVELS && (w > 1 || h > 1) {
        w = (w / 2).max(1);
        h = (h / 2).max(1);
        sizes.push((w, h));
    }
    sizes
}

pub(crate) struct ResolvedColorParams {
    pub wb_r: f32,
    pub wb_g: f32,
    pub wb_b: f32,
    pub exposure_scale: f32,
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
    pub cube_shaper_inv_gamma: f32,
    pub use_dcp: u32,
    pub look_h_divs: u32,
    pub look_s_divs: u32,
    pub look_v_divs: u32,
    pub look_encoding: u32,
    pub has_tone_curve: u32,
}

fn cube_domain_params(cube: &CubeLut) -> ([f32; 4], [f32; 4]) {
    let mut min_v = [0.0f32; 4];
    let mut inv_span = [1.0f32, 1.0, 1.0, 0.0];
    for i in 0..3 {
        let lo = cube.domain_min[i];
        let hi = cube.domain_max[i];
        if lo.is_finite() && hi.is_finite() && hi > lo {
            min_v[i] = lo;
            inv_span[i] = 1.0 / (hi - lo);
        }
    }
    (min_v, inv_span)
}

#[allow(clippy::too_many_arguments)]
pub(crate) fn resolve_color_params(
    dev_params: &RawDevelopParams,
    wb_temp_kelvin: Option<f32>,
    exposure_ev: f32,
    dst_color_space: ColorSpace,
    color_mode: DevelopColorMode,
    valid_cube: Option<(&CubeLut, u32)>,
    valid_dcp: Option<(&DcpProfile, usize, bool)>,
) -> ResolvedColorParams {
    let effective_wb = wb::wb_coeffs_for_kelvin(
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

    let base_ev = if exposure_ev.is_finite() {
        exposure_ev
    } else {
        0.0
    };
    let oetf_mode = match dst_color_space {
        ColorSpace::AdobeRgb => 1u32,
        ColorSpace::Srgb | ColorSpace::DisplayP3 => 0u32,
    };

    let active_cube = match color_mode {
        DevelopColorMode::Auto | DevelopColorMode::CubeLut => valid_cube,
        DevelopColorMode::Dcp | DevelopColorMode::Linear => None,
    };

    // Camera-calibrated RAW LUT bypasses Stage 1 (DCP / Linear Matrix).
    if let Some((cube, c_size)) =
        active_cube.filter(|(c, _)| c.input_space == CubeInputSpace::CameraRaw)
    {
        let ev = base_ev.clamp(-10.0, 10.0);
        let exposure_scale = 2.0f32.powf(ev);
        let s2d = srgb_to_dst_matrix(dst_color_space);
        let (cube_domain_min, cube_domain_inv_span) = cube_domain_params(cube);
        return ResolvedColorParams {
            wb_r,
            wb_g,
            wb_b,
            exposure_scale,
            m0: [1.0, 0.0, 0.0, 0.0],
            m1: [0.0, 1.0, 0.0, 0.0],
            m2: [0.0, 0.0, 1.0, 0.0],
            p0: [1.0, 0.0, 0.0, 0.0],
            p1: [0.0, 1.0, 0.0, 0.0],
            p2: [0.0, 0.0, 1.0, 0.0],
            s2d0: [s2d[0][0], s2d[0][1], s2d[0][2], 0.0],
            s2d1: [s2d[1][0], s2d[1][1], s2d[1][2], 0.0],
            s2d2: [s2d[2][0], s2d[2][1], s2d[2][2], 0.0],
            cube_domain_min,
            cube_domain_inv_span,
            use_cube_lut: 1u32,
            cube_size: c_size,
            dst_is_srgb: u32::from(dst_color_space == ColorSpace::Srgb),
            oetf_mode,
            cube_shaper_inv_gamma: 1.0 / cube.shaper_gamma,
            use_dcp: 0u32,
            look_h_divs: 0u32,
            look_s_divs: 0u32,
            look_v_divs: 0u32,
            look_encoding: 0u32,
            has_tone_curve: 0u32,
        };
    }

    // Stage 2 (optional): Standard sRGB 3D LUT stacked after Stage 1 (DCP or Linear Matrix).
    let srgb_cube = active_cube.filter(|(c, _)| c.input_space == CubeInputSpace::Srgb);
    let stage1_target = if srgb_cube.is_some() {
        ColorSpace::Srgb
    } else {
        dst_color_space
    };
    let (use_cube_lut, cube_size, dst_is_srgb, s2d, cube_domain_min, cube_domain_inv_span) =
        if let Some((cube, c_size)) = srgb_cube {
            let (dmin, dinv) = cube_domain_params(cube);
            (
                2u32,
                c_size,
                u32::from(dst_color_space == ColorSpace::Srgb),
                srgb_to_dst_matrix(dst_color_space),
                dmin,
                dinv,
            )
        } else {
            (
                0u32,
                0u32,
                0u32,
                [[1.0, 0.0, 0.0], [0.0, 1.0, 0.0], [0.0, 0.0, 1.0]],
                [0.0; 4],
                [1.0, 1.0, 1.0, 0.0],
            )
        };

    // Stage 1: DCP (when enabled by color_mode and available) or Linear Matrix fallback.
    let dcp_opt = if matches!(color_mode, DevelopColorMode::Auto | DevelopColorMode::Dcp) {
        valid_dcp
    } else {
        None
    };

    if let Some((dcp, look_cap, has_tc_buf)) = dcp_opt {
        let resolved = dcp.compute_dcp_matrices(effective_wb, stage1_target);
        let offset_ev = if dcp.baseline_exposure_offset.is_finite() {
            dcp.baseline_exposure_offset
        } else {
            0.0
        };
        let ev = (base_ev + offset_ev).clamp(-10.0, 10.0);
        let exposure_scale = 2.0f32.powf(ev);

        let has_look = !dcp.look_table_data.is_empty()
            && dcp.look_table_dims[0] > 0
            && dcp.look_table_dims[1] > 0
            && dcp.look_table_dims[2] > 0
            && dcp.look_table_data.len() <= look_cap;
        let [look_h_divs, look_s_divs, look_v_divs] = if has_look {
            dcp.look_table_dims
        } else {
            [0, 0, 0]
        };
        let cm = resolved.cam_to_prophoto;
        let pm = resolved.prophoto_to_dst;
        ResolvedColorParams {
            wb_r,
            wb_g,
            wb_b,
            exposure_scale,
            m0: [cm[0][0], cm[0][1], cm[0][2], 0.0],
            m1: [cm[1][0], cm[1][1], cm[1][2], 0.0],
            m2: [cm[2][0], cm[2][1], cm[2][2], 0.0],
            p0: [pm[0][0], pm[0][1], pm[0][2], 0.0],
            p1: [pm[1][0], pm[1][1], pm[1][2], 0.0],
            p2: [pm[2][0], pm[2][1], pm[2][2], 0.0],
            s2d0: [s2d[0][0], s2d[0][1], s2d[0][2], 0.0],
            s2d1: [s2d[1][0], s2d[1][1], s2d[1][2], 0.0],
            s2d2: [s2d[2][0], s2d[2][1], s2d[2][2], 0.0],
            cube_domain_min,
            cube_domain_inv_span,
            use_cube_lut,
            cube_size,
            dst_is_srgb,
            oetf_mode,
            cube_shaper_inv_gamma: 0.0f32,
            use_dcp: 1u32,
            look_h_divs,
            look_s_divs,
            look_v_divs,
            look_encoding: dcp.look_table_encoding,
            has_tone_curve: u32::from(has_tc_buf),
        }
    } else {
        let ev = base_ev.clamp(-10.0, 10.0);
        let exposure_scale = 2.0f32.powf(ev);
        let mat = cam_to_dst_rgb_matrix(dev_params.cam_to_xyz_norm, stage1_target);
        ResolvedColorParams {
            wb_r,
            wb_g,
            wb_b,
            exposure_scale,
            m0: [mat[0][0], mat[0][1], mat[0][2], 0.0],
            m1: [mat[1][0], mat[1][1], mat[1][2], 0.0],
            m2: [mat[2][0], mat[2][1], mat[2][2], 0.0],
            p0: [1.0, 0.0, 0.0, 0.0],
            p1: [0.0, 1.0, 0.0, 0.0],
            p2: [0.0, 0.0, 1.0, 0.0],
            s2d0: [s2d[0][0], s2d[0][1], s2d[0][2], 0.0],
            s2d1: [s2d[1][0], s2d[1][1], s2d[1][2], 0.0],
            s2d2: [s2d[2][0], s2d[2][1], s2d[2][2], 0.0],
            cube_domain_min,
            cube_domain_inv_span,
            use_cube_lut,
            cube_size,
            dst_is_srgb,
            oetf_mode,
            cube_shaper_inv_gamma: 0.0f32,
            use_dcp: 0u32,
            look_h_divs: 0u32,
            look_s_divs: 0u32,
            look_v_divs: 0u32,
            look_encoding: 0u32,
            has_tone_curve: 0u32,
        }
    }
}

#[allow(clippy::too_many_arguments)]
pub(crate) fn build_demosaic_uniform(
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
    dev_params: &RawDevelopParams,
    bl_thresholds: [u32; 4],
) -> DemosaicUniform {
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
    let white_g = 0.5 * (dev_params.white_bayer[g1_idx] + dev_params.white_bayer[g2_idx]) as f32;
    let white_b = dev_params.white_bayer[b_idx] as f32;

    let inv_range_r = 1.0 / (white_r - black_r).max(1.0);
    let inv_range_g = 1.0 / (white_g - black_g).max(1.0);
    let inv_range_b = 1.0 / (white_b - black_b).max(1.0);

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

    let encode_pos = |p: (usize, usize)| -> u32 { (p.0 as u32) | ((p.1 as u32) << 1) };

    DemosaicUniform {
        width,
        height,
        crop_x,
        crop_y,
        out_w,
        out_h,
        roi_x,
        roi_y,
        roi_w,
        roi_h,
        r_pos: encode_pos(dev_params.layout.r),
        g1_pos: encode_pos(dev_params.layout.g1),
        g2_pos: encode_pos(dev_params.layout.g2),
        b_pos: encode_pos(dev_params.layout.b),
        _pad0: 0,
        _pad1: 0,
        bl_thresholds,
        black_r,
        black_g1,
        black_g2,
        black_b,
        inv_range_r,
        inv_range_g,
        inv_range_b,
        clip_thresh,
    }
}

/// Immutable pipelines, layouts, and dummy fallback resources shared lock-free across threads.
pub struct GpuRawPipelines {
    pub device: wgpu::Device,
    pub queue: wgpu::Queue,
    pub device_type: wgpu::DeviceType,
    pub max_texture_dim: u32,
    pub max_texture_dim_3d: u32,
    pub max_buffer_size: u64,
    pub max_storage_buffer_binding_size: u64,
    pub target_format: wgpu::TextureFormat,

    bgl_demosaic: wgpu::BindGroupLayout,
    pipe_bayer_to_half: wgpu::ComputePipeline,
    pipe_demosaic_roi: wgpu::ComputePipeline,

    bgl_mip: wgpu::BindGroupLayout,
    pipe_mip_downsample: wgpu::ComputePipeline,

    bgl_grade: wgpu::BindGroupLayout,
    pub pipe_grade: wgpu::RenderPipeline,
    lin_sampler: wgpu::Sampler,

    _dummy_cube_tex: wgpu::Texture,
    dummy_cube_view: wgpu::TextureView,
    dummy_look_buf: wgpu::Buffer,
    identity_tone_curve_buf: wgpu::Buffer,
    _dummy_roi_tex: wgpu::Texture,
    dummy_roi_view: wgpu::TextureView,
}

impl GpuRawPipelines {
    pub fn new(
        device: wgpu::Device,
        queue: wgpu::Queue,
        adapter: &wgpu::Adapter,
        target_format: wgpu::TextureFormat,
    ) -> Result<Self, String> {
        let limits = device.limits();
        validate_device_limits(&limits)?;
        let device_type = adapter.get_info().device_type;
        let max_texture_dim = limits.max_texture_dimension_2d;
        let max_texture_dim_3d = limits.max_texture_dimension_3d;
        let max_buffer_size = limits.max_buffer_size;
        let max_storage_buffer_binding_size = limits.max_storage_buffer_binding_size as u64;

        let shader = device.create_shader_module(wgpu::ShaderModuleDescriptor {
            label: Some("gpu_raw_shaders"),
            source: wgpu::ShaderSource::Wgsl(SHADER_SOURCE.into()),
        });

        let bgl_demosaic = device.create_bind_group_layout(&wgpu::BindGroupLayoutDescriptor {
            label: Some("gpu_raw_bgl_demosaic"),
            entries: &[
                wgpu::BindGroupLayoutEntry {
                    binding: 0,
                    visibility: wgpu::ShaderStages::COMPUTE,
                    ty: wgpu::BindingType::Buffer {
                        ty: wgpu::BufferBindingType::Uniform,
                        has_dynamic_offset: false,
                        min_binding_size: None,
                    },
                    count: None,
                },
                wgpu::BindGroupLayoutEntry {
                    binding: 1,
                    visibility: wgpu::ShaderStages::COMPUTE,
                    ty: wgpu::BindingType::Buffer {
                        ty: wgpu::BufferBindingType::Storage { read_only: true },
                        has_dynamic_offset: false,
                        min_binding_size: None,
                    },
                    count: None,
                },
                wgpu::BindGroupLayoutEntry {
                    binding: 2,
                    visibility: wgpu::ShaderStages::COMPUTE,
                    ty: wgpu::BindingType::StorageTexture {
                        access: wgpu::StorageTextureAccess::WriteOnly,
                        format: wgpu::TextureFormat::Rgba16Float,
                        view_dimension: wgpu::TextureViewDimension::D2,
                    },
                    count: None,
                },
            ],
        });

        let pl_demosaic = device.create_pipeline_layout(&wgpu::PipelineLayoutDescriptor {
            label: Some("gpu_raw_pl_demosaic"),
            bind_group_layouts: &[&bgl_demosaic],
            push_constant_ranges: &[],
        });

        let pipe_bayer_to_half = device.create_compute_pipeline(&wgpu::ComputePipelineDescriptor {
            label: Some("gpu_raw_pipe_bayer_to_half"),
            layout: Some(&pl_demosaic),
            module: &shader,
            entry_point: Some("cs_bayer_to_half_linear"),
            compilation_options: Default::default(),
            cache: None,
        });

        let pipe_demosaic_roi = device.create_compute_pipeline(&wgpu::ComputePipelineDescriptor {
            label: Some("gpu_raw_pipe_demosaic_roi"),
            layout: Some(&pl_demosaic),
            module: &shader,
            entry_point: Some("cs_demosaic_roi"),
            compilation_options: Default::default(),
            cache: None,
        });

        let bgl_mip = device.create_bind_group_layout(&wgpu::BindGroupLayoutDescriptor {
            label: Some("gpu_raw_bgl_mip"),
            entries: &[
                wgpu::BindGroupLayoutEntry {
                    binding: 3,
                    visibility: wgpu::ShaderStages::COMPUTE,
                    ty: wgpu::BindingType::Buffer {
                        ty: wgpu::BufferBindingType::Uniform,
                        has_dynamic_offset: false,
                        min_binding_size: None,
                    },
                    count: None,
                },
                wgpu::BindGroupLayoutEntry {
                    binding: 4,
                    visibility: wgpu::ShaderStages::COMPUTE,
                    ty: wgpu::BindingType::Texture {
                        sample_type: wgpu::TextureSampleType::Float { filterable: true },
                        view_dimension: wgpu::TextureViewDimension::D2,
                        multisampled: false,
                    },
                    count: None,
                },
                wgpu::BindGroupLayoutEntry {
                    binding: 5,
                    visibility: wgpu::ShaderStages::COMPUTE,
                    ty: wgpu::BindingType::StorageTexture {
                        access: wgpu::StorageTextureAccess::WriteOnly,
                        format: wgpu::TextureFormat::Rgba16Float,
                        view_dimension: wgpu::TextureViewDimension::D2,
                    },
                    count: None,
                },
            ],
        });

        let pl_mip = device.create_pipeline_layout(&wgpu::PipelineLayoutDescriptor {
            label: Some("gpu_raw_pl_mip"),
            bind_group_layouts: &[&bgl_mip],
            push_constant_ranges: &[],
        });

        let pipe_mip_downsample = device.create_compute_pipeline(&wgpu::ComputePipelineDescriptor {
            label: Some("gpu_raw_pipe_mip_downsample"),
            layout: Some(&pl_mip),
            module: &shader,
            entry_point: Some("cs_mip_downsample"),
            compilation_options: Default::default(),
            cache: None,
        });

        let bgl_grade = device.create_bind_group_layout(&wgpu::BindGroupLayoutDescriptor {
            label: Some("gpu_raw_bgl_grade"),
            entries: &[
                wgpu::BindGroupLayoutEntry {
                    binding: 6,
                    visibility: wgpu::ShaderStages::FRAGMENT,
                    ty: wgpu::BindingType::Buffer {
                        ty: wgpu::BufferBindingType::Uniform,
                        has_dynamic_offset: false,
                        min_binding_size: None,
                    },
                    count: None,
                },
                wgpu::BindGroupLayoutEntry {
                    binding: 7,
                    visibility: wgpu::ShaderStages::FRAGMENT,
                    ty: wgpu::BindingType::Texture {
                        sample_type: wgpu::TextureSampleType::Float { filterable: true },
                        view_dimension: wgpu::TextureViewDimension::D2,
                        multisampled: false,
                    },
                    count: None,
                },
                wgpu::BindGroupLayoutEntry {
                    binding: 8,
                    visibility: wgpu::ShaderStages::FRAGMENT,
                    ty: wgpu::BindingType::Texture {
                        sample_type: wgpu::TextureSampleType::Float { filterable: true },
                        view_dimension: wgpu::TextureViewDimension::D2,
                        multisampled: false,
                    },
                    count: None,
                },
                wgpu::BindGroupLayoutEntry {
                    binding: 9,
                    visibility: wgpu::ShaderStages::FRAGMENT,
                    ty: wgpu::BindingType::Sampler(wgpu::SamplerBindingType::Filtering),
                    count: None,
                },
                wgpu::BindGroupLayoutEntry {
                    binding: 10,
                    visibility: wgpu::ShaderStages::FRAGMENT,
                    ty: wgpu::BindingType::Texture {
                        sample_type: wgpu::TextureSampleType::Float { filterable: true },
                        view_dimension: wgpu::TextureViewDimension::D3,
                        multisampled: false,
                    },
                    count: None,
                },
                wgpu::BindGroupLayoutEntry {
                    binding: 11,
                    visibility: wgpu::ShaderStages::FRAGMENT,
                    ty: wgpu::BindingType::Buffer {
                        ty: wgpu::BufferBindingType::Storage { read_only: true },
                        has_dynamic_offset: false,
                        min_binding_size: None,
                    },
                    count: None,
                },
                wgpu::BindGroupLayoutEntry {
                    binding: 12,
                    visibility: wgpu::ShaderStages::FRAGMENT,
                    ty: wgpu::BindingType::Buffer {
                        ty: wgpu::BufferBindingType::Storage { read_only: true },
                        has_dynamic_offset: false,
                        min_binding_size: None,
                    },
                    count: None,
                },
            ],
        });

        let pl_grade = device.create_pipeline_layout(&wgpu::PipelineLayoutDescriptor {
            label: Some("gpu_raw_pl_grade"),
            bind_group_layouts: &[&bgl_grade],
            push_constant_ranges: &[],
        });

        let pipe_grade = device.create_render_pipeline(&wgpu::RenderPipelineDescriptor {
            label: Some("gpu_raw_pipe_grade"),
            layout: Some(&pl_grade),
            vertex: wgpu::VertexState {
                module: &shader,
                entry_point: Some("vs_fullscreen"),
                compilation_options: Default::default(),
                buffers: &[],
            },
            fragment: Some(wgpu::FragmentState {
                module: &shader,
                entry_point: Some("fs_viewport_grade"),
                compilation_options: Default::default(),
                targets: &[Some(wgpu::ColorTargetState {
                    format: target_format,
                    blend: Some(wgpu::BlendState::REPLACE),
                    write_mask: wgpu::ColorWrites::ALL,
                })],
            }),
            primitive: wgpu::PrimitiveState {
                topology: wgpu::PrimitiveTopology::TriangleList,
                strip_index_format: None,
                front_face: wgpu::FrontFace::Ccw,
                cull_mode: None,
                unclipped_depth: false,
                polygon_mode: wgpu::PolygonMode::Fill,
                conservative: false,
            },
            depth_stencil: None,
            multisample: wgpu::MultisampleState::default(),
            multiview: None,
            cache: None,
        });

        let lin_sampler = device.create_sampler(&wgpu::SamplerDescriptor {
            label: Some("gpu_raw_lin_sampler"),
            address_mode_u: wgpu::AddressMode::ClampToEdge,
            address_mode_v: wgpu::AddressMode::ClampToEdge,
            address_mode_w: wgpu::AddressMode::ClampToEdge,
            mag_filter: wgpu::FilterMode::Linear,
            min_filter: wgpu::FilterMode::Linear,
            mipmap_filter: wgpu::FilterMode::Nearest,
            ..Default::default()
        });

        // 2x2x2 identity Rgba16Float 3D texture fallback
        let dummy_cube_tex = device.create_texture(&wgpu::TextureDescriptor {
            label: Some("gpu_raw_dummy_cube_tex"),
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
            label: Some("gpu_raw_dummy_cube_view"),
            dimension: Some(wgpu::TextureViewDimension::D3),
            ..Default::default()
        });

        let dummy_look_buf = device.create_buffer(&wgpu::BufferDescriptor {
            label: Some("gpu_raw_dummy_look_buf"),
            size: (4 * size_of::<f32>()) as u64,
            usage: wgpu::BufferUsages::STORAGE | wgpu::BufferUsages::COPY_DST,
            mapped_at_creation: false,
        });
        queue.write_buffer(&dummy_look_buf, 0, bytemuck::cast_slice(&[0.0f32; 4]));

        let identity_tone_curve_buf = device.create_buffer(&wgpu::BufferDescriptor {
            label: Some("gpu_raw_identity_tc_buf"),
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

        let dummy_roi_tex = device.create_texture(&wgpu::TextureDescriptor {
            label: Some("gpu_raw_dummy_roi_tex"),
            size: wgpu::Extent3d {
                width: 2,
                height: 2,
                depth_or_array_layers: 1,
            },
            mip_level_count: 1,
            sample_count: 1,
            dimension: wgpu::TextureDimension::D2,
            format: wgpu::TextureFormat::Rgba16Float,
            usage: wgpu::TextureUsages::TEXTURE_BINDING | wgpu::TextureUsages::STORAGE_BINDING,
            view_formats: &[],
        });
        let dummy_roi_view = dummy_roi_tex.create_view(&wgpu::TextureViewDescriptor::default());

        Ok(Self {
            device,
            queue,
            device_type,
            max_texture_dim,
            max_texture_dim_3d,
            max_buffer_size,
            max_storage_buffer_binding_size,
            target_format,
            bgl_demosaic,
            pipe_bayer_to_half,
            pipe_demosaic_roi,
            bgl_mip,
            pipe_mip_downsample,
            bgl_grade,
            pipe_grade,
            lin_sampler,
            _dummy_cube_tex: dummy_cube_tex,
            dummy_cube_view,
            dummy_look_buf,
            identity_tone_curve_buf,
            _dummy_roi_tex: dummy_roi_tex,
            dummy_roi_view,
        })
    }

    /// Dispatches Pass A1 (`cs_bayer_to_half_linear`) + Pass A2 (`cs_mip_downsample` L1..L5)
    /// into a fresh command buffer and submits it non-blockingly (`queue.submit`, NO `poll`).
    fn dispatch_half_and_mips(
        &self,
        raw_buf: &wgpu::Buffer,
        dm_uniform: &DemosaicUniform,
        mip_level_views: &[wgpu::TextureView],
        mip_sizes: &[(u32, u32)],
    ) {
        if mip_level_views.is_empty() || mip_sizes.is_empty() {
            return;
        }
        let dm_buf = self.device.create_buffer(&wgpu::BufferDescriptor {
            label: Some("gpu_raw_half_dm_uniform"),
            size: size_of::<DemosaicUniform>() as u64,
            usage: wgpu::BufferUsages::UNIFORM | wgpu::BufferUsages::COPY_DST,
            mapped_at_creation: false,
        });
        self.queue
            .write_buffer(&dm_buf, 0, bytemuck::bytes_of(dm_uniform));

        let bg_half = self.device.create_bind_group(&wgpu::BindGroupDescriptor {
            label: Some("gpu_raw_bg_half"),
            layout: &self.bgl_demosaic,
            entries: &[
                wgpu::BindGroupEntry {
                    binding: 0,
                    resource: dm_buf.as_entire_binding(),
                },
                wgpu::BindGroupEntry {
                    binding: 1,
                    resource: raw_buf.as_entire_binding(),
                },
                wgpu::BindGroupEntry {
                    binding: 2,
                    resource: wgpu::BindingResource::TextureView(&mip_level_views[0]),
                },
            ],
        });

        let mut mip_bgs = Vec::with_capacity(mip_sizes.len().saturating_sub(1));
        for lvl in 0..mip_sizes.len().saturating_sub(1) {
            let (src_w, src_h) = mip_sizes[lvl];
            let (dst_w, dst_h) = mip_sizes[lvl + 1];
            let mip_u = MipDownsampleUniform {
                src_w,
                src_h,
                dst_w,
                dst_h,
            };
            let u_buf = self.device.create_buffer(&wgpu::BufferDescriptor {
                label: Some("gpu_raw_mip_uniform"),
                size: size_of::<MipDownsampleUniform>() as u64,
                usage: wgpu::BufferUsages::UNIFORM | wgpu::BufferUsages::COPY_DST,
                mapped_at_creation: false,
            });
            self.queue.write_buffer(&u_buf, 0, bytemuck::bytes_of(&mip_u));
            let bg = self.device.create_bind_group(&wgpu::BindGroupDescriptor {
                label: Some("gpu_raw_bg_mip"),
                layout: &self.bgl_mip,
                entries: &[
                    wgpu::BindGroupEntry {
                        binding: 3,
                        resource: u_buf.as_entire_binding(),
                    },
                    wgpu::BindGroupEntry {
                        binding: 4,
                        resource: wgpu::BindingResource::TextureView(&mip_level_views[lvl]),
                    },
                    wgpu::BindGroupEntry {
                        binding: 5,
                        resource: wgpu::BindingResource::TextureView(&mip_level_views[lvl + 1]),
                    },
                ],
            });
            mip_bgs.push((bg, dst_w, dst_h));
        }

        let mut encoder = self
            .device
            .create_command_encoder(&wgpu::CommandEncoderDescriptor {
                label: Some("gpu_raw_half_and_mips_encoder"),
            });

        {
            let mut pass = encoder.begin_compute_pass(&wgpu::ComputePassDescriptor {
                label: Some("pass_bayer_to_half_linear"),
                timestamp_writes: None,
            });
            pass.set_pipeline(&self.pipe_bayer_to_half);
            pass.set_bind_group(0, &bg_half, &[]);
            pass.dispatch_workgroups(dm_uniform.roi_w.div_ceil(8), dm_uniform.roi_h.div_ceil(8), 1);
        }

        for (bg, dst_w, dst_h) in &mip_bgs {
            let mut pass = encoder.begin_compute_pass(&wgpu::ComputePassDescriptor {
                label: Some("pass_mip_downsample"),
                timestamp_writes: None,
            });
            pass.set_pipeline(&self.pipe_mip_downsample);
            pass.set_bind_group(0, bg, &[]);
            pass.dispatch_workgroups(dst_w.div_ceil(16), dst_h.div_ceil(16), 1);
        }

        self.queue.submit(Some(encoder.finish()));
    }
}

/// One GPU-resident RAW photo slot in the Tier 1 VRAM slot ring.
pub struct GpuRawSlot {
    pub slot_id: u64,
    pub path: PathBuf,
    pub width: u32,
    pub height: u32,
    pub crop_x: u32,
    pub crop_y: u32,
    pub out_w: u32,
    pub out_h: u32,
    pub orientation: u16,
    pub dev_params: RawDevelopParams,
    pub bl_fix_result: Option<BlackLevelFixResult>,
    pub bl_thresholds_applied: [u32; 4],
    pub gpu_bytes: u64,
    pub raw_buf: Arc<wgpu::Buffer>,
    pub linear_mip_tex: wgpu::Texture,
    pub linear_mip_full_view: wgpu::TextureView,
    pub linear_mip_level_views: Vec<wgpu::TextureView>,
    pub mip_sizes: Vec<(u32, u32)>,
    pub last_used_seq: u64,
}

/// Snapshot handle to a slot's GPU RAW buffer for lock-free Focus Analysis sharing.
#[derive(Clone)]
pub struct SlotRawRef {
    pub raw_buf: Arc<wgpu::Buffer>,
    pub width: u32,
    pub height: u32,
    pub dev_params: RawDevelopParams,
    pub bl_fix_result: Option<BlackLevelFixResult>,
    pub bl_thresholds_applied: [u32; 4],
}

/// Outcome returned by [`GpuRawShared::upload_slot`].
#[derive(Debug, Clone)]
pub struct UploadSlotOutcome {
    pub slot_id: u64,
    pub upload_ms: f64,
    pub out_w: u32,
    pub out_h: u32,
    pub evicted_path: Option<PathBuf>,
    pub evicted_paths: Vec<PathBuf>,
    pub skipped_pinned: bool,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
struct RoiCacheKey {
    slot_id: u64,
    bl_thresholds: [u32; 4],
    rect: RoiRect,
}

struct RoiResources {
    _tex: wgpu::Texture,
    view: wgpu::TextureView,
    tex_w: u32,
    tex_h: u32,
}

struct CubeGpuCache {
    source: Arc<CubeLut>,
    _tex: wgpu::Texture,
    view: wgpu::TextureView,
    size: u32,
}

struct DcpGpuCache {
    source: Arc<DcpProfile>,
    look_buf: Option<wgpu::Buffer>,
    look_cap_floats: usize,
    tone_curve_buf: Option<wgpu::Buffer>,
    has_tone_curve: bool,
}

struct GpuRawMutable {
    slots: Vec<GpuRawSlot>,
    max_slots: usize,
    policy: CacheBudgetPolicy,
    pinned_path: Option<PathBuf>,
    next_slot_id: u64,
    lru_seq: u64,

    // Shared viewport ROI & grading GPU buffers
    roi_demosaic_buf: wgpu::Buffer,
    grade_uniform_buf: wgpu::Buffer,
    roi_res: Option<RoiResources>,
    roi_cache: Option<RoiCacheKey>,

    // Cached LUT / DCP GPU resources (pointer-equality checked)
    cube_cache: Option<CubeGpuCache>,
    dcp_cache: Option<DcpGpuCache>,

    // Prepared bind group for the current frame's paint callback
    prepared_bg: Option<wgpu::BindGroup>,
}

/// Thread-safe shared handle registered in `egui_wgpu::CallbackResources` and shared
/// between UI, background decode/upload workers, and on-demand Focus Analysis.
pub struct GpuRawShared {
    pub pipelines: Arc<GpuRawPipelines>,
    inner: Mutex<GpuRawMutable>,
}

impl GpuRawShared {
    pub fn new(
        device: wgpu::Device,
        queue: wgpu::Queue,
        adapter: &wgpu::Adapter,
        target_format: wgpu::TextureFormat,
    ) -> Result<Arc<Self>, String> {
        let device_type = adapter.get_info().device_type;
        let policy = CacheBudgetPolicy::for_adapter(device_type, detect_total_system_ram_bytes());
        Self::new_with_policy(device, queue, adapter, target_format, policy)
    }

    pub fn new_with_policy(
        device: wgpu::Device,
        queue: wgpu::Queue,
        adapter: &wgpu::Adapter,
        target_format: wgpu::TextureFormat,
        policy: CacheBudgetPolicy,
    ) -> Result<Arc<Self>, String> {
        let pipelines = Arc::new(GpuRawPipelines::new(device, queue, adapter, target_format)?);
        let max_slots = policy.gpu_max_slots.max(1);

        let roi_demosaic_buf = pipelines.device.create_buffer(&wgpu::BufferDescriptor {
            label: Some("gpu_raw_roi_demosaic_uniform"),
            size: size_of::<DemosaicUniform>() as u64,
            usage: wgpu::BufferUsages::UNIFORM | wgpu::BufferUsages::COPY_DST,
            mapped_at_creation: false,
        });
        let grade_uniform_buf = pipelines.device.create_buffer(&wgpu::BufferDescriptor {
            label: Some("gpu_raw_grade_uniform"),
            size: size_of::<GradeUniform>() as u64,
            usage: wgpu::BufferUsages::UNIFORM | wgpu::BufferUsages::COPY_DST,
            mapped_at_creation: false,
        });

        Ok(Arc::new(Self {
            pipelines,
            inner: Mutex::new(GpuRawMutable {
                slots: Vec::with_capacity(max_slots),
                max_slots,
                policy,
                pinned_path: None,
                next_slot_id: 1,
                lru_seq: 1,
                roi_demosaic_buf,
                grade_uniform_buf,
                roi_res: None,
                roi_cache: None,
                cube_cache: None,
                dcp_cache: None,
                prepared_bg: None,
            }),
        }))
    }

    pub fn policy(&self) -> CacheBudgetPolicy {
        self.inner.lock().map(|g| g.policy).unwrap_or_else(|_| {
            CacheBudgetPolicy::for_adapter(
                self.pipelines.device_type,
                crate::cache_policy::DEFAULT_FALLBACK_RAM_BYTES,
            )
        })
    }

    pub fn effective_slot_capacity(&self, estimated_slot_bytes: u64) -> usize {
        self.policy().effective_gpu_slots(estimated_slot_bytes)
    }

    pub fn total_gpu_bytes(&self) -> u64 {
        self.inner
            .lock()
            .map(|g| g.slots.iter().map(|s| s.gpu_bytes).sum())
            .unwrap_or(0)
    }

    pub fn slot_bytes_for_path(&self, path: &Path) -> Option<u64> {
        let g = self.inner.lock().ok()?;
        g.slots.iter().find(|s| s.path == path).map(|s| s.gpu_bytes)
    }

    pub fn max_slots(&self) -> usize {
        self.inner.lock().map(|g| g.max_slots).unwrap_or(1)
    }

    pub fn slot_count(&self) -> usize {
        self.inner.lock().map(|g| g.slots.len()).unwrap_or(0)
    }

    pub fn has_slot(&self, path: &Path) -> bool {
        self.inner
            .lock()
            .map(|g| g.slots.iter().any(|s| s.path == path))
            .unwrap_or(false)
    }

    pub fn pin_active(&self, path: Option<&Path>) {
        if let Ok(mut g) = self.inner.lock() {
            g.pinned_path = path.map(Path::to_path_buf);
            if let Some(p) = path {
                let seq = g.lru_seq.wrapping_add(1);
                g.lru_seq = seq;
                if let Some(slot) = g.slots.iter_mut().find(|s| s.path == p) {
                    slot.last_used_seq = seq;
                }
            }
        }
    }

    pub fn clear_slots(&self) {
        let dropped = if let Ok(mut g) = self.inner.lock() {
            let old = std::mem::take(&mut g.slots);
            g.pinned_path = None;
            g.roi_cache = None;
            g.prepared_bg = None;
            old
        } else {
            Vec::new()
        };
        drop(dropped);
    }

    /// Returns a lock-free `Arc<wgpu::Buffer>` snapshot of a resident slot for Focus Analysis.
    pub fn get_slot_raw_buffer(&self, path: &Path) -> Option<SlotRawRef> {
        let g = self.inner.lock().ok()?;
        let slot = g.slots.iter().find(|s| s.path == path)?;
        Some(SlotRawRef {
            raw_buf: Arc::clone(&slot.raw_buf),
            width: slot.width,
            height: slot.height,
            dev_params: slot.dev_params,
            bl_fix_result: slot.bl_fix_result.clone(),
            bl_thresholds_applied: slot.bl_thresholds_applied,
        })
    }

    /// Uploads a decoded Bayer RAW frame into the Tier 1 GPU VRAM slot ring and dispatches
    /// Pass A1 (`cs_bayer_to_half_linear`) + Pass A2 (`cs_mip_downsample`) completely lock-free.
    /// Never calls `device.poll`.
    #[allow(clippy::too_many_arguments)]
    pub fn upload_slot(
        &self,
        path: PathBuf,
        raw_pixels: &[u16],
        width: usize,
        height: usize,
        orientation: u16,
        dev_params: RawDevelopParams,
        bl_fix_result: Option<BlackLevelFixResult>,
        bl_thresholds: [u32; 4],
        pin: bool,
    ) -> Result<UploadSlotOutcome, String> {
        let t0 = Instant::now();
        if width < 2 || height < 2 {
            return Err(format!("RAW dimensions {width}x{height} too small"));
        }
        dev_params.layout.validate()?;
        let pixel_count = width
            .checked_mul(height)
            .ok_or_else(|| "RAW dimensions overflow pixel count".to_string())?;
        if raw_pixels.len() < pixel_count {
            return Err(format!(
                "RAW pixel slice too short: {} < {pixel_count}",
                raw_pixels.len()
            ));
        }

        let (crop_x, crop_y, crop_w, crop_h) = dev_params.crop_rect.unwrap_or((0, 0, width, height));
        let out_w = crop_w.min(width.saturating_sub(crop_x));
        let out_h = crop_h.min(height.saturating_sub(crop_y));
        if out_w == 0 || out_h == 0 || out_w > width || out_h > height {
            return Err(format!(
                "Invalid RAW crop output dimensions {out_w}x{out_h} for {width}x{height}"
            ));
        }

        let half_w = (out_w.div_ceil(2)) as u32;
        let half_h = (out_h.div_ceil(2)) as u32;
        if half_w > self.pipelines.max_texture_dim || half_h > self.pipelines.max_texture_dim {
            return Err(format!(
                "Half-resolution RAW texture {half_w}x{half_h} exceeds GPU limit {}",
                self.pipelines.max_texture_dim
            ));
        }

        let raw_u32_words = pixel_count.div_ceil(2);
        let raw_byte_size = (raw_u32_words
            .checked_mul(size_of::<u32>())
            .ok_or_else(|| "RAW buffer byte size overflow".to_string())?)
            as u64;
        if raw_byte_size > self.pipelines.max_buffer_size
            || raw_byte_size > self.pipelines.max_storage_buffer_binding_size
        {
            return Err(format!(
                "RAW buffer ({raw_byte_size} bytes) exceeds GPU buffer limits"
            ));
        }

        let mip_sizes = compute_mip_sizes(half_w, half_h);
        let mip_bytes: u64 = mip_sizes
            .iter()
            .map(|&(w, h)| (w as u64).saturating_mul(h as u64).saturating_mul(8))
            .sum();
        let gpu_bytes = raw_byte_size.saturating_add(mip_bytes);

        // Guardrail 1 & 2: Check pin/replace/evict plan under short lock, and pre-evict excess
        // unpinned slots (dropping GPU objects OUTSIDE the mutex before allocating new buffers),
        // while NEVER pre-evicting on `Replace` or `SkipPinned`.
        let mut all_evicted_paths = Vec::new();
        let pre_evicted_slots: Vec<GpuRawSlot> = {
            let mut g = self
                .inner
                .lock()
                .map_err(|_| "GpuRawShared mutex poisoned".to_string())?;
            let effective_pin = effective_upload_pin(pin, &path, g.pinned_path.as_deref());
            let meta: Vec<(&Path, u64, u64)> = g
                .slots
                .iter()
                .map(|s| (s.path.as_path(), s.last_used_seq, s.gpu_bytes))
                .collect();
            match decide_slot_ring_evictions(
                &meta,
                &g.policy,
                &path,
                gpu_bytes,
                g.pinned_path.as_deref(),
                effective_pin,
            ) {
                SlotRingPlan::SkipPinned => {
                    return Ok(UploadSlotOutcome {
                        slot_id: 0,
                        upload_ms: 0.0,
                        out_w: out_w as u32,
                        out_h: out_h as u32,
                        evicted_path: None,
                        evicted_paths: Vec::new(),
                        skipped_pinned: true,
                    });
                }
                SlotRingPlan::Replace { .. } => Vec::new(),
                SlotRingPlan::Insert { mut evict_indices } => {
                    evict_indices.sort_unstable_by(|a, b| b.cmp(a));
                    evict_indices.dedup();
                    let mut evicted = Vec::with_capacity(evict_indices.len());
                    for idx in evict_indices {
                        let old = g.slots.remove(idx);
                        if g.roi_cache.is_some_and(|c| c.slot_id == old.slot_id) {
                            g.roi_cache = None;
                        }
                        all_evicted_paths.push(old.path.clone());
                        evicted.push(old);
                    }
                    evicted
                }
            }
        };
        drop(pre_evicted_slots);

        // Allocate & upload RAW buffer OUTSIDE the mutex so UI paint never stalls on memcpy.
        let raw_buf = Arc::new(self.pipelines.device.create_buffer(&wgpu::BufferDescriptor {
            label: Some("gpu_raw_slot_packed"),
            size: raw_byte_size,
            usage: wgpu::BufferUsages::STORAGE
                | wgpu::BufferUsages::COPY_DST
                | wgpu::BufferUsages::COPY_SRC,
            mapped_at_creation: false,
        }));

        let src_slice = &raw_pixels[..pixel_count];
        if pixel_count % 2 == 0 {
            self.pipelines
                .queue
                .write_buffer(&raw_buf, 0, bytemuck::cast_slice(src_slice));
        } else {
            let mut padded = Vec::with_capacity(pixel_count + 1);
            padded.extend_from_slice(src_slice);
            padded.push(0);
            self.pipelines
                .queue
                .write_buffer(&raw_buf, 0, bytemuck::cast_slice(&padded));
        }

        let mip_level_count = mip_sizes.len() as u32;
        let linear_mip_tex = self.pipelines.device.create_texture(&wgpu::TextureDescriptor {
            label: Some("gpu_raw_linear_mip_tex"),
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
        let linear_mip_full_view = linear_mip_tex.create_view(&wgpu::TextureViewDescriptor {
            label: Some("gpu_raw_linear_mip_full_view"),
            base_mip_level: 0,
            mip_level_count: Some(mip_level_count),
            ..Default::default()
        });
        let linear_mip_level_views: Vec<wgpu::TextureView> = (0..mip_level_count)
            .map(|lvl| {
                linear_mip_tex.create_view(&wgpu::TextureViewDescriptor {
                    label: Some("gpu_raw_linear_mip_lvl_view"),
                    base_mip_level: lvl,
                    mip_level_count: Some(1),
                    ..Default::default()
                })
            })
            .collect();

        let dm_uniform = build_demosaic_uniform(
            width as u32,
            height as u32,
            crop_x as u32,
            crop_y as u32,
            out_w as u32,
            out_h as u32,
            0,
            0,
            half_w,
            half_h,
            &dev_params,
            bl_thresholds,
        );
        self.pipelines.dispatch_half_and_mips(
            &raw_buf,
            &dm_uniform,
            &linear_mip_level_views,
            &mip_sizes,
        );

        let upload_ms = t0.elapsed().as_secs_f64() * 1000.0;

        // Guardrail 3: Re-acquire mutex briefly to re-verify pin & budget on commit, dropping
        // any displaced/aborted GPU slots OUTSIDE the mutex.
        let mut commit_evicted_slots: Vec<GpuRawSlot> = Vec::new();
        let mut aborted_new_slot: Option<GpuRawSlot> = None;
        let mut skipped_pinned = false;
        let mut committed_slot_id: u64 = 0;
        {
            let mut g = self
                .inner
                .lock()
                .map_err(|_| "GpuRawShared mutex poisoned".to_string())?;
            let slot_id = g.next_slot_id;
            g.next_slot_id = g.next_slot_id.wrapping_add(1).max(1);
            let seq = g.lru_seq.wrapping_add(1);
            g.lru_seq = seq;

            let effective_pin = effective_upload_pin(pin, &path, g.pinned_path.as_deref());
            let meta: Vec<(&Path, u64, u64)> = g
                .slots
                .iter()
                .map(|s| (s.path.as_path(), s.last_used_seq, s.gpu_bytes))
                .collect();
            let plan = decide_slot_ring_evictions(
                &meta,
                &g.policy,
                &path,
                gpu_bytes,
                g.pinned_path.as_deref(),
                effective_pin,
            );

            let new_slot = GpuRawSlot {
                slot_id,
                path: path.clone(),
                width: width as u32,
                height: height as u32,
                crop_x: crop_x as u32,
                crop_y: crop_y as u32,
                out_w: out_w as u32,
                out_h: out_h as u32,
                orientation,
                dev_params,
                bl_fix_result,
                bl_thresholds_applied: bl_thresholds,
                gpu_bytes,
                raw_buf,
                linear_mip_tex,
                linear_mip_full_view,
                linear_mip_level_views,
                mip_sizes,
                last_used_seq: seq,
            };

            match plan {
                SlotRingPlan::Replace {
                    replace_idx,
                    mut extra_evict_indices,
                } => {
                    committed_slot_id = slot_id;
                    let old = std::mem::replace(&mut g.slots[replace_idx], new_slot);
                    if g.roi_cache.is_some_and(|c| c.slot_id == old.slot_id) {
                        g.roi_cache = None;
                    }
                    commit_evicted_slots.push(old);
                    extra_evict_indices.sort_unstable_by(|a, b| b.cmp(a));
                    extra_evict_indices.dedup();
                    for idx in extra_evict_indices {
                        if idx != replace_idx && idx < g.slots.len() {
                            let extra = g.slots.remove(idx);
                            if g.roi_cache.is_some_and(|c| c.slot_id == extra.slot_id) {
                                g.roi_cache = None;
                            }
                            all_evicted_paths.push(extra.path.clone());
                            commit_evicted_slots.push(extra);
                        }
                    }
                }
                SlotRingPlan::Insert { mut evict_indices } => {
                    committed_slot_id = slot_id;
                    evict_indices.sort_unstable_by(|a, b| b.cmp(a));
                    evict_indices.dedup();
                    for idx in evict_indices {
                        let old = g.slots.remove(idx);
                        if g.roi_cache.is_some_and(|c| c.slot_id == old.slot_id) {
                            g.roi_cache = None;
                        }
                        all_evicted_paths.push(old.path.clone());
                        commit_evicted_slots.push(old);
                    }
                    g.slots.push(new_slot);
                }
                SlotRingPlan::SkipPinned => {
                    skipped_pinned = true;
                    aborted_new_slot = Some(new_slot);
                }
            }

            if effective_pin && !skipped_pinned {
                g.pinned_path = Some(path);
            }
        }
        drop(commit_evicted_slots);
        drop(aborted_new_slot);

        let evicted_path = all_evicted_paths.first().cloned();
        Ok(UploadSlotOutcome {
            slot_id: committed_slot_id,
            upload_ms,
            out_w: out_w as u32,
            out_h: out_h as u32,
            evicted_path,
            evicted_paths: all_evicted_paths,
            skipped_pinned,
        })
    }

    /// Re-runs Pass A1 + A2 on a GPU-resident slot with updated black-level thresholds
    /// (0 disk I/O, 0 CPU decode, 0 `device.poll`) and invalidates the ROI cache.
    pub fn recompute_slot_mips_for_bl_fix(
        &self,
        path: &Path,
        bl_thresholds: [u32; 4],
    ) -> Result<bool, String> {
        let dispatch_data = {
            let mut g = self
                .inner
                .lock()
                .map_err(|_| "GpuRawShared mutex poisoned".to_string())?;
            let Some(slot) = g.slots.iter_mut().find(|s| s.path == path) else {
                return Ok(false);
            };
            if slot.bl_thresholds_applied == bl_thresholds {
                return Ok(true);
            }
            slot.bl_thresholds_applied = bl_thresholds;
            let (half_w, half_h) = slot.mip_sizes.first().copied().unwrap_or((1, 1));
            let dm_uniform = build_demosaic_uniform(
                slot.width,
                slot.height,
                slot.crop_x,
                slot.crop_y,
                slot.out_w,
                slot.out_h,
                0,
                0,
                half_w,
                half_h,
                &slot.dev_params,
                bl_thresholds,
            );
            let raw_buf = Arc::clone(&slot.raw_buf);
            let views = slot.linear_mip_level_views.clone();
            let sizes = slot.mip_sizes.clone();
            let slot_id = slot.slot_id;
            if g.roi_cache.is_some_and(|c| c.slot_id == slot_id) {
                g.roi_cache = None;
            }
            (raw_buf, dm_uniform, views, sizes)
        };

        self.pipelines.dispatch_half_and_mips(
            &dispatch_data.0,
            &dispatch_data.1,
            &dispatch_data.2,
            &dispatch_data.3,
        );
        Ok(true)
    }

    fn sync_cube_lut_locked(&self, g: &mut GpuRawMutable, cube: Option<&Arc<CubeLut>>) {
        let Some(cube_arc) = cube else {
            return;
        };
        if g.cube_cache
            .as_ref()
            .is_some_and(|c| Arc::ptr_eq(&c.source, cube_arc))
        {
            return;
        }
        let sz = cube_arc.size;
        if sz < 2
            || sz > self.pipelines.max_texture_dim_3d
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
        let tex = self.pipelines.device.create_texture(&wgpu::TextureDescriptor {
            label: Some("gpu_raw_cube_lut_3d"),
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
        self.pipelines.queue.write_texture(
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
            label: Some("gpu_raw_cube_lut_3d_view"),
            dimension: Some(wgpu::TextureViewDimension::D3),
            ..Default::default()
        });
        g.cube_cache = Some(CubeGpuCache {
            source: Arc::clone(cube_arc),
            _tex: tex,
            view,
            size: sz,
        });
    }

    fn sync_dcp_profile_locked(&self, g: &mut GpuRawMutable, dcp: Option<&Arc<DcpProfile>>) {
        let Some(dcp_arc) = dcp else {
            return;
        };
        if g.dcp_cache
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
            if needed_bytes <= self.pipelines.max_buffer_size
                && needed_bytes <= self.pipelines.max_storage_buffer_binding_size
            {
                let buf = self.pipelines.device.create_buffer(&wgpu::BufferDescriptor {
                    label: Some("gpu_raw_dcp_look_table"),
                    size: needed_bytes,
                    usage: wgpu::BufferUsages::STORAGE | wgpu::BufferUsages::COPY_DST,
                    mapped_at_creation: false,
                });
                self.pipelines
                    .queue
                    .write_buffer(&buf, 0, bytemuck::cast_slice(&dcp_arc.look_table_data));
                look_buf = Some(buf);
                look_cap_floats = needed_floats;
            }
        }

        let mut tone_curve_buf = None;
        let has_tone_curve =
            dcp_arc.has_tone_curve && dcp_arc.tone_curve_lut.len() == TONE_CURVE_LEN;
        if has_tone_curve {
            let buf = self.pipelines.device.create_buffer(&wgpu::BufferDescriptor {
                label: Some("gpu_raw_dcp_tone_curve"),
                size: (TONE_CURVE_LEN * size_of::<f32>()) as u64,
                usage: wgpu::BufferUsages::STORAGE | wgpu::BufferUsages::COPY_DST,
                mapped_at_creation: false,
            });
            self.pipelines
                .queue
                .write_buffer(&buf, 0, bytemuck::cast_slice(&dcp_arc.tone_curve_lut));
            tone_curve_buf = Some(buf);
        }

        g.dcp_cache = Some(DcpGpuCache {
            source: Arc::clone(dcp_arc),
            look_buf,
            look_cap_floats,
            tone_curve_buf,
            has_tone_curve,
        });
    }
}

/// Per-frame `egui_wgpu::CallbackTrait` payload submitted by the GUI viewport.
pub struct GpuRawPaintCallback {
    pub path: PathBuf,
    pub uv_origin: [f32; 2],
    pub uv_scale: [f32; 2],
    pub viewport_phys_w: f32,
    pub viewport_phys_h: f32,
    pub zoom_phys: f32,
    pub exposure_ev: f32,
    pub tone: ToneAdjustments,
    pub wb_temp_kelvin: Option<f32>,
    pub dst_color_space: ColorSpace,
    pub show_clip: bool,
    pub color_mode: DevelopColorMode,
    pub cube_lut: Option<Arc<CubeLut>>,
    pub dcp_profile: Option<Arc<DcpProfile>>,
}

impl egui_wgpu::CallbackTrait for GpuRawPaintCallback {
    fn prepare(
        &self,
        device: &wgpu::Device,
        queue: &wgpu::Queue,
        _screen_descriptor: &egui_wgpu::ScreenDescriptor,
        _egui_encoder: &mut wgpu::CommandEncoder,
        callback_resources: &mut egui_wgpu::CallbackResources,
    ) -> Vec<wgpu::CommandBuffer> {
        let Some(gpu_raw) = callback_resources.get::<Arc<GpuRawShared>>() else {
            return Vec::new();
        };
        let Ok(mut g) = gpu_raw.inner.lock() else {
            return Vec::new();
        };

        g.prepared_bg = None;

        // Sync LUT / DCP GPU resources if needed (Arc::ptr_eq fast path)
        gpu_raw.sync_cube_lut_locked(&mut g, self.cube_lut.as_ref());
        gpu_raw.sync_dcp_profile_locked(&mut g, self.dcp_profile.as_ref());

        let Some(slot_idx) = g.slots.iter().position(|s| s.path == self.path) else {
            return Vec::new();
        };
        let seq = g.lru_seq.wrapping_add(1);
        g.lru_seq = seq;
        g.slots[slot_idx].last_used_seq = seq;

        let slot_id = g.slots[slot_idx].slot_id;
        let width = g.slots[slot_idx].width;
        let height = g.slots[slot_idx].height;
        let crop_x = g.slots[slot_idx].crop_x;
        let crop_y = g.slots[slot_idx].crop_y;
        let out_w = g.slots[slot_idx].out_w;
        let out_h = g.slots[slot_idx].out_h;
        let orientation = g.slots[slot_idx].orientation;
        let dev_params = g.slots[slot_idx].dev_params;
        let bl_thresholds = g.slots[slot_idx].bl_thresholds_applied;
        let mip_sizes = g.slots[slot_idx].mip_sizes.clone();
        let raw_buf = Arc::clone(&g.slots[slot_idx].raw_buf);

        let mut cmd_bufs = Vec::new();

        // Decide whether 1:1 sensor ROI demosaic is active
        let roi_min_zoom = compute_roi_min_zoom(
            self.viewport_phys_w,
            self.viewport_phys_h,
            gpu_raw.pipelines.max_texture_dim,
        );
        let mut active_roi_rect: Option<RoiRect> = None;

        if self.zoom_phys > roi_min_zoom {
            if let Some((tight, expanded)) = compute_roi_rects(
                self.uv_origin,
                self.uv_scale,
                orientation,
                out_w,
                out_h,
                ROI_MARGIN_PX,
                gpu_raw.pipelines.max_texture_dim,
            ) {
                let cache_hit = g.roi_cache.as_ref().is_some_and(|c| {
                    c.slot_id == slot_id
                        && c.bl_thresholds == bl_thresholds
                        && c.rect.contains(tight)
                }) && g.roi_res.is_some();

                if cache_hit {
                    active_roi_rect = g.roi_cache.map(|c| c.rect);
                } else {
                    // Reallocate roi_linear_tex only when larger dimensions are needed
                    let needs_alloc = g.roi_res.as_ref().is_none_or(|r| {
                        expanded.w > r.tex_w || expanded.h > r.tex_h
                    });
                    if needs_alloc {
                        let prev_w = g.roi_res.as_ref().map(|r| r.tex_w).unwrap_or(0);
                        let prev_h = g.roi_res.as_ref().map(|r| r.tex_h).unwrap_or(0);
                        let alloc_w = expanded
                            .w
                            .max(prev_w)
                            .min(gpu_raw.pipelines.max_texture_dim)
                            .max(1);
                        let alloc_h = expanded
                            .h
                            .max(prev_h)
                            .min(gpu_raw.pipelines.max_texture_dim)
                            .max(1);
                        let tex = device.create_texture(&wgpu::TextureDescriptor {
                            label: Some("gpu_raw_roi_linear_tex"),
                            size: wgpu::Extent3d {
                                width: alloc_w,
                                height: alloc_h,
                                depth_or_array_layers: 1,
                            },
                            mip_level_count: 1,
                            sample_count: 1,
                            dimension: wgpu::TextureDimension::D2,
                            format: wgpu::TextureFormat::Rgba16Float,
                            usage: wgpu::TextureUsages::TEXTURE_BINDING
                                | wgpu::TextureUsages::STORAGE_BINDING,
                            view_formats: &[],
                        });
                        let view = tex.create_view(&wgpu::TextureViewDescriptor::default());
                        g.roi_res = Some(RoiResources {
                            _tex: tex,
                            view,
                            tex_w: alloc_w,
                            tex_h: alloc_h,
                        });
                    }

                    if let Some(ref roi_res) = g.roi_res {
                        let dm_uniform = build_demosaic_uniform(
                            width,
                            height,
                            crop_x,
                            crop_y,
                            out_w,
                            out_h,
                            expanded.x,
                            expanded.y,
                            expanded.w,
                            expanded.h,
                            &dev_params,
                            bl_thresholds,
                        );
                        queue.write_buffer(&g.roi_demosaic_buf, 0, bytemuck::bytes_of(&dm_uniform));

                        let bg_roi = device.create_bind_group(&wgpu::BindGroupDescriptor {
                            label: Some("gpu_raw_bg_roi"),
                            layout: &gpu_raw.pipelines.bgl_demosaic,
                            entries: &[
                                wgpu::BindGroupEntry {
                                    binding: 0,
                                    resource: g.roi_demosaic_buf.as_entire_binding(),
                                },
                                wgpu::BindGroupEntry {
                                    binding: 1,
                                    resource: raw_buf.as_entire_binding(),
                                },
                                wgpu::BindGroupEntry {
                                    binding: 2,
                                    resource: wgpu::BindingResource::TextureView(&roi_res.view),
                                },
                            ],
                        });

                        let mut enc =
                            device.create_command_encoder(&wgpu::CommandEncoderDescriptor {
                                label: Some("gpu_raw_roi_encoder"),
                            });
                        {
                            let mut pass = enc.begin_compute_pass(&wgpu::ComputePassDescriptor {
                                label: Some("pass_demosaic_roi"),
                                timestamp_writes: None,
                            });
                            pass.set_pipeline(&gpu_raw.pipelines.pipe_demosaic_roi);
                            pass.set_bind_group(0, &bg_roi, &[]);
                            pass.dispatch_workgroups(
                                expanded.w.div_ceil(16),
                                expanded.h.div_ceil(16),
                                1,
                            );
                        }
                        cmd_bufs.push(enc.finish());
                        g.roi_cache = Some(RoiCacheKey {
                            slot_id,
                            bl_thresholds,
                            rect: expanded,
                        });
                        active_roi_rect = Some(expanded);
                    }
                }
            }
        }

        // Compute WB, Exposure, and Color Mode matrices (shared with GPU export)
        let valid_cube = self.cube_lut.as_ref().and_then(|arc| {
            g.cube_cache
                .as_ref()
                .filter(|c| Arc::ptr_eq(&c.source, arc) && c.size >= 2)
                .map(|c| (arc.as_ref(), c.size))
        });
        let valid_dcp = self.dcp_profile.as_ref().and_then(|arc| {
            g.dcp_cache
                .as_ref()
                .filter(|c| Arc::ptr_eq(&c.source, arc))
                .map(|c| (arc.as_ref(), c.look_cap_floats, c.has_tone_curve))
        });
        let color = resolve_color_params(
            &dev_params,
            self.wb_temp_kelvin,
            self.exposure_ev,
            self.dst_color_space,
            self.color_mode,
            valid_cube,
            valid_dcp,
        );

        let mip_level = choose_mip_level(self.zoom_phys, mip_sizes.len());
        let (mip_w, mip_h) = mip_sizes
            .get(mip_level as usize)
            .copied()
            .unwrap_or((1, 1));

        let (use_roi, roi_x, roi_y, roi_w, roi_h, roi_tex_w, roi_tex_h) =
            if let (Some(r), Some(ref res)) = (active_roi_rect, &g.roi_res) {
                (1u32, r.x, r.y, r.w, r.h, res.tex_w, res.tex_h)
            } else {
                (0u32, 0u32, 0u32, 1u32, 1u32, 2u32, 2u32)
            };

        let tone = self.tone.clamped();
        let grade_u = GradeUniform {
            uv_origin: self.uv_origin,
            uv_scale: self.uv_scale,
            out_w,
            out_h,
            orientation: orientation as u32,
            use_roi,
            roi_x,
            roi_y,
            roi_w,
            roi_h,
            roi_tex_w,
            roi_tex_h,
            mip_level,
            target_is_srgb: u32::from(gpu_raw.pipelines.target_format.is_srgb()),
            mip_w,
            mip_h,
            _pad_dim0: 0,
            _pad_dim1: 0,
            zoom_phys: self.zoom_phys,
            exposure_scale: color.exposure_scale,
            cube_shaper_inv_gamma: color.cube_shaper_inv_gamma,
            _pad_z: 0.0,
            wb_r: color.wb_r,
            wb_g: color.wb_g,
            wb_b: color.wb_b,
            _pad_wb: 0.0,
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
            show_clip: u32::from(self.show_clip),
            _pad_flags: 0,
            tone_contrast: tone.contrast,
            tone_highlights: tone.highlights,
            tone_shadows: tone.shadows,
            tone_whites: tone.whites,
            tone_blacks: tone.blacks,
            _pad0: 0.0,
            _pad1: 0.0,
            _pad2: 0.0,
        };
        queue.write_buffer(&g.grade_uniform_buf, 0, bytemuck::bytes_of(&grade_u));

        let mip_view = &g.slots[slot_idx].linear_mip_full_view;
        let roi_view = g
            .roi_res
            .as_ref()
            .map(|r| &r.view)
            .unwrap_or(&gpu_raw.pipelines.dummy_roi_view);
        let cube_view = if color.use_cube_lut != 0 {
            g.cube_cache
                .as_ref()
                .map(|c| &c.view)
                .unwrap_or(&gpu_raw.pipelines.dummy_cube_view)
        } else {
            &gpu_raw.pipelines.dummy_cube_view
        };
        let look_buf = if color.use_dcp != 0 {
            g.dcp_cache
                .as_ref()
                .and_then(|c| c.look_buf.as_ref())
                .unwrap_or(&gpu_raw.pipelines.dummy_look_buf)
        } else {
            &gpu_raw.pipelines.dummy_look_buf
        };
        let tc_buf = if color.use_dcp != 0 && color.has_tone_curve != 0 {
            g.dcp_cache
                .as_ref()
                .and_then(|c| c.tone_curve_buf.as_ref())
                .unwrap_or(&gpu_raw.pipelines.identity_tone_curve_buf)
        } else {
            &gpu_raw.pipelines.identity_tone_curve_buf
        };

        let bg = device.create_bind_group(&wgpu::BindGroupDescriptor {
            label: Some("gpu_raw_bg_grade"),
            layout: &gpu_raw.pipelines.bgl_grade,
            entries: &[
                wgpu::BindGroupEntry {
                    binding: 6,
                    resource: g.grade_uniform_buf.as_entire_binding(),
                },
                wgpu::BindGroupEntry {
                    binding: 7,
                    resource: wgpu::BindingResource::TextureView(mip_view),
                },
                wgpu::BindGroupEntry {
                    binding: 8,
                    resource: wgpu::BindingResource::TextureView(roi_view),
                },
                wgpu::BindGroupEntry {
                    binding: 9,
                    resource: wgpu::BindingResource::Sampler(&gpu_raw.pipelines.lin_sampler),
                },
                wgpu::BindGroupEntry {
                    binding: 10,
                    resource: wgpu::BindingResource::TextureView(cube_view),
                },
                wgpu::BindGroupEntry {
                    binding: 11,
                    resource: look_buf.as_entire_binding(),
                },
                wgpu::BindGroupEntry {
                    binding: 12,
                    resource: tc_buf.as_entire_binding(),
                },
            ],
        });
        g.prepared_bg = Some(bg);

        cmd_bufs
    }

    fn paint(
        &self,
        _info: egui::PaintCallbackInfo,
        render_pass: &mut wgpu::RenderPass<'static>,
        callback_resources: &egui_wgpu::CallbackResources,
    ) {
        let Some(gpu_raw) = callback_resources.get::<Arc<GpuRawShared>>() else {
            return;
        };
        let Ok(g) = gpu_raw.inner.lock() else {
            return;
        };
        if let Some(ref bg) = g.prepared_bg {
            render_pass.set_pipeline(&gpu_raw.pipelines.pipe_grade);
            render_pass.set_bind_group(0, bg, &[]);
            render_pass.draw(0..3, 0..1);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn f16_bits_to_f32(h: u16) -> f32 {
        let sign = ((h as u32) & 0x8000) << 16;
        let exp = ((h >> 10) & 0x1F) as i32;
        let frac = (h & 0x03FF) as u32;
        if exp == 0 {
            if frac == 0 {
                return f32::from_bits(sign);
            }
            let val = (frac as f32) * 2.0f32.powi(-24);
            return if sign != 0 { -val } else { val };
        }
        if exp == 31 {
            return f32::from_bits(sign | 0x7F80_0000 | (frac << 13));
        }
        let f_exp = ((exp - 15 + 127) as u32) << 23;
        f32::from_bits(sign | f_exp | (frac << 13))
    }

    #[test]
    fn uniform_struct_sizes_are_16_byte_aligned() {
        assert_eq!(size_of::<DemosaicUniform>(), 112);
        assert_eq!(size_of::<DemosaicUniform>() % 16, 0);
        assert_eq!(size_of::<MipDownsampleUniform>(), 16);
        assert_eq!(size_of::<GradeUniform>(), 368);
        assert_eq!(size_of::<GradeUniform>() % 16, 0);
    }

    #[test]
    fn resolve_color_params_dual_space_lut_and_dcp_stacking() {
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
            black_bayer: [0.0; 4],
            white_bayer: [16383.0; 4],
            crop_rect: None,
            layout: crate::focus::BayerLayout {
                r: (0, 0),
                g1: (1, 0),
                g2: (0, 1),
                b: (1, 1),
            },
        };
        let dcp = DcpProfile {
            profile_name: "Test DCP".to_string(),
            color_matrix_1: [[1.0, 0.0, 0.0], [0.0, 1.0, 0.0], [0.0, 0.0, 1.0]],
            color_matrix_2: Some([[1.0, 0.0, 0.0], [0.0, 1.0, 0.0], [0.0, 0.0, 1.0]]),
            forward_matrix_1: None,
            forward_matrix_2: None,
            illuminant_1: 17,
            illuminant_2: Some(21),
            baseline_exposure_offset: 0.5,
            look_table_dims: [0; 3],
            look_table_data: Vec::new(),
            look_table_encoding: 0,
            tone_curve_lut: Vec::new(),
            has_tone_curve: false,
        };
        let srgb_lut = CubeLut {
            title: "Film".to_string(),
            size: 17,
            shaper_gamma: 2.2,
            input_space: CubeInputSpace::Srgb,
            domain_min: [0.1, 0.2, 0.0],
            domain_max: [0.9, 0.7, 1.0],
            camera_model: None,
            data_rgba: Vec::new(),
        };
        let raw_lut = CubeLut {
            title: "Z8 NX".to_string(),
            size: 33,
            shaper_gamma: 2.2,
            input_space: CubeInputSpace::CameraRaw,
            domain_min: [0.0; 3],
            domain_max: [1.0; 3],
            camera_model: Some("Nikon Z 8".to_string()),
            data_rgba: Vec::new(),
        };

        // 1. Auto + DCP + Srgb LUT -> Stage 1 DCP (targeting sRGB) + Stage 2 Srgb LUT (use_cube_lut = 2)
        let stacked = resolve_color_params(
            &dev_params,
            None,
            0.0,
            ColorSpace::DisplayP3,
            DevelopColorMode::Auto,
            Some((&srgb_lut, 17)),
            Some((&dcp, 0, false)),
        );
        assert_eq!(stacked.use_cube_lut, 2);
        assert_eq!(stacked.use_dcp, 1);
        assert_eq!(stacked.cube_size, 17);
        assert_eq!(stacked.dst_is_srgb, 0);
        assert!((stacked.cube_domain_min[0] - 0.1).abs() < 1e-6);
        assert!((stacked.cube_domain_inv_span[0] - 1.25).abs() < 1e-6);
        assert!((stacked.cube_domain_inv_span[1] - 2.0).abs() < 1e-6);
        assert!((stacked.exposure_scale - 2.0f32.powf(0.5)).abs() < 1e-5);

        // 2. Auto + DCP + CameraRaw LUT -> bypasses DCP (use_cube_lut = 1, use_dcp = 0)
        let raw_only = resolve_color_params(
            &dev_params,
            None,
            0.0,
            ColorSpace::Srgb,
            DevelopColorMode::Auto,
            Some((&raw_lut, 33)),
            Some((&dcp, 0, false)),
        );
        assert_eq!(raw_only.use_cube_lut, 1);
        assert_eq!(raw_only.use_dcp, 0);
        assert_eq!(raw_only.dst_is_srgb, 1);
        assert!((raw_only.cube_shaper_inv_gamma - (1.0 / 2.2)).abs() < 1e-6);
        assert!((raw_only.exposure_scale - 1.0).abs() < 1e-6);

        // 3. CubeLut mode + Srgb LUT -> Stage 1 Linear Matrix (use_dcp = 0) + Stage 2 Srgb LUT (use_cube_lut = 2)
        let lin_lut = resolve_color_params(
            &dev_params,
            None,
            0.0,
            ColorSpace::AdobeRgb,
            DevelopColorMode::CubeLut,
            Some((&srgb_lut, 17)),
            Some((&dcp, 0, false)),
        );
        assert_eq!(lin_lut.use_cube_lut, 2);
        assert_eq!(lin_lut.use_dcp, 0);
        assert_eq!(lin_lut.dst_is_srgb, 0);
        assert_eq!(lin_lut.oetf_mode, 1);

        // 4. Dcp mode ignores LUT even when valid_cube is passed
        let dcp_only = resolve_color_params(
            &dev_params,
            None,
            0.0,
            ColorSpace::Srgb,
            DevelopColorMode::Dcp,
            Some((&srgb_lut, 17)),
            Some((&dcp, 0, false)),
        );
        assert_eq!(dcp_only.use_cube_lut, 0);
        assert_eq!(dcp_only.use_dcp, 1);
    }

    #[test]
    fn f32_to_f16_bits_roundtrip_normal_subnormal_and_clamped() {
        for &v in &[0.0_f32, -0.0, 1.0, 0.5, 0.125, 0.75, 1.0 / 3.0, 1e-5, 123.5] {
            let h = f32_to_f16_bits(v);
            let back = f16_bits_to_f32(h);
            let tol = v.abs() * 1e-3 + 1e-6;
            assert!(
                (back - v).abs() <= tol,
                "v={v}, h=0x{h:04X}, back={back}"
            );
        }
        // Large overflow clamps to finite 65504.0 rather than Inf
        assert_eq!(f16_bits_to_f32(f32_to_f16_bits(100_000.0)), 65504.0);
        assert_eq!(f16_bits_to_f32(f32_to_f16_bits(-100_000.0)), -65504.0);
    }

    #[test]
    fn dynamic_roi_min_zoom_scales_for_4k_5k_and_8k_displays() {
        // 4K (3840x2160) on 8192 max texture -> 3840 / 8184 < 0.5 => stays 0.5
        assert_eq!(compute_roi_min_zoom(3840.0, 2160.0, 8192), 0.5);
        // 5K (5120x2880) on 8192 max texture -> 5120 / 8184 ~= 0.6256
        let z5k = compute_roi_min_zoom(5120.0, 2880.0, 8192);
        assert!((z5k - 5120.0 / 8184.0).abs() < 1e-5);
        assert!(z5k > 0.5 && z5k < 1.0);
        // 16384 max texture allows 5K at 0.5
        assert_eq!(compute_roi_min_zoom(5120.0, 2880.0, 16384), 0.5);
        // Extreme display capped at 1.0
        assert_eq!(compute_roi_min_zoom(10000.0, 6000.0, 8192), 1.0);
    }

    #[test]
    fn choose_mip_level_tracks_zoom_octaves() {
        assert_eq!(choose_mip_level(1.0, 5), 0);
        assert_eq!(choose_mip_level(0.5, 5), 0);
        assert_eq!(choose_mip_level(0.35, 5), 0);
        assert_eq!(choose_mip_level(0.25, 5), 1);
        assert_eq!(choose_mip_level(0.125, 5), 2);
        assert_eq!(choose_mip_level(0.0625, 5), 3);
        assert_eq!(choose_mip_level(0.03125, 5), 4);
        assert_eq!(choose_mip_level(0.01, 5), 4);
    }

    #[test]
    fn compute_roi_rects_handles_rotations_and_margin_containment() {
        // Orientation 1: center crop of 8256x5504
        let (tight, exp) =
            compute_roi_rects([0.25, 0.25], [0.2, 0.2], 1, 8256, 5504, 64, 8192).unwrap();
        assert!(exp.contains(tight));
        assert!(exp.w <= 8192 && exp.h <= 8192);
        assert_eq!(exp.x % 2, 0);
        assert_eq!(exp.y % 2, 0);

        // Orientation 6 (90 deg CW): uv_origin/scale in portrait swaps axes properly
        let (tight6, exp6) =
            compute_roi_rects([0.1, 0.2], [0.2, 0.15], 6, 8256, 5504, 64, 8192).unwrap();
        assert!(exp6.contains(tight6));
        assert!(exp6.x + exp6.w <= 8256);
        assert!(exp6.y + exp6.h <= 5504);

        // Exceeding max_texture_dim returns None so caller falls back cleanly to mip L1
        assert!(compute_roi_rects([0.0, 0.0], [1.0, 1.0], 1, 9504, 6336, 64, 4096).is_none());
    }

    #[test]
    fn slot_ring_eviction_never_evicts_pinned_slot() {
        let a = Path::new("DSC_0001.NEF");
        let b = Path::new("DSC_0002.NEF");
        let c = Path::new("DSC_0003.NEF");

        // Under capacity pushes new
        assert_eq!(
            decide_slot_ring_action(&[(a, 1)], 2, b, Some(a), false),
            SlotRingAction::PushNew
        );
        // Existing path replaces in place
        assert_eq!(
            decide_slot_ring_action(&[(a, 1), (b, 2)], 2, a, Some(a), true),
            SlotRingAction::Replace(0)
        );
        // At capacity 2 with pinned oldest slot `a`, prefetch `c` evicts `b`
        assert_eq!(
            decide_slot_ring_action(&[(a, 1), (b, 2)], 2, c, Some(a), false),
            SlotRingAction::Evict(1)
        );
        // At capacity 1 with pinned slot `a`, non-pinned prefetch `c` skips
        assert_eq!(
            decide_slot_ring_action(&[(a, 1)], 1, c, Some(a), false),
            SlotRingAction::SkipPinned
        );
        // At capacity 1 with pinned slot `a`, pinned active `c` replaces `a`
        assert_eq!(
            decide_slot_ring_action(&[(a, 1)], 1, c, Some(a), true),
            SlotRingAction::Evict(0)
        );
    }

    #[test]
    fn default_slot_capacity_respects_device_type_and_vram_limit() {
        assert_eq!(
            default_slot_capacity(wgpu::DeviceType::DiscreteGpu, 2 * 1024 * 1024 * 1024),
            4
        );
        assert_eq!(
            default_slot_capacity(wgpu::DeviceType::DiscreteGpu, 512 * 1024 * 1024),
            3
        );
        assert_eq!(
            default_slot_capacity(wgpu::DeviceType::IntegratedGpu, 2 * 1024 * 1024 * 1024),
            2
        );
    }

    fn eval_linear_1d(tex: &[f32], pos: f32) -> f32 {
        let n = tex.len() as isize;
        let x = (pos - 0.5).clamp(0.0, (n - 1) as f32);
        let i0 = x.floor() as usize;
        let i1 = (i0 + 1).min(tex.len() - 1);
        let t = x - i0 as f32;
        tex[i0] * (1.0 - t) + tex[i1] * t
    }

    fn box_filter_1d_cpu(tex: &[f32], center: f32, width: f32) -> f32 {
        let w = width.clamp(1e-4, 2.0);
        let a = center - 0.5 * w;
        let b = center + 0.5 * w;
        let i0 = a.floor();
        let l0 = ((b.min(i0 + 1.0)) - a).max(0.0);
        let l1 = (b - (i0 + 1.0)).clamp(0.0, 1.0);
        let l2 = (b - (i0 + 2.0)).max(0.0);
        let l1a = 0.5 * l1;
        let l1b = 0.5 * l1;
        let w0 = l0 + l1a;
        let w1 = l1b + l2;
        let max_p = (tex.len() as f32 - 0.5).max(0.5);
        let p0 = if w0 > 1e-6 { i0 + 0.5 + l1a / w0 } else { i0 + 0.5 }.clamp(0.5, max_p);
        let p1 = if w1 > 1e-6 { i0 + 1.5 + l2 / w1 } else { i0 + 1.5 }.clamp(0.5, max_p);
        let inv_sum = 1.0 / (w0 + w1).max(1e-6);
        let nw0 = w0 * inv_sum;
        let nw1 = 1.0 - nw0;
        nw0 * eval_linear_1d(tex, p0) + nw1 * eval_linear_1d(tex, p1)
    }

    #[test]
    fn box_filter_2tap_matches_exact_continuous_integral() {
        let tex = [0.1f32, 0.9, 0.25, 0.8, 0.05, 0.7, 0.4, 0.95, 0.3, 0.6];
        for width in [1.05_f32, 1.25, 1.5, 1.73, 2.0] {
            for step in 0..40 {
                let center = 2.0 + step as f32 * 0.13;
                let got = box_filter_1d_cpu(&tex, center, width);
                // Exact continuous box integral over [a, b]
                let a = center - 0.5 * width;
                let b = center + 0.5 * width;
                let mut expected = 0.0f32;
                for (i, &val) in tex.iter().enumerate() {
                    let lo = a.max(i as f32);
                    let hi = b.min((i + 1) as f32);
                    if hi > lo {
                        expected += (hi - lo) * val;
                    }
                }
                expected /= width;
                assert!(
                    (got - expected).abs() < 1e-5,
                    "center={center}, width={width}: got={got}, expected={expected}"
                );
            }
        }
    }

    #[test]
    fn stale_upload_does_not_clobber_newer_pinned_active_photo() {
        let a = Path::new("A.NEF");
        let b = Path::new("B.NEF");
        // User navigated back to cached photo B (`pinned_path = Some(B)`), then stale upload A
        // finishes with `pin = true`.
        let eff_pin = effective_upload_pin(true, a, Some(b));
        assert!(!eff_pin);
        // With max_slots = 1 holding pinned B, stale upload A must NOT evict B.
        assert_eq!(
            decide_slot_ring_action(&[(b, 5)], 1, a, Some(b), eff_pin),
            SlotRingAction::SkipPinned
        );
        // Uploading the currently pinned photo (or when nothing is pinned) still honors pin=true.
        assert!(effective_upload_pin(true, b, Some(b)));
        assert!(effective_upload_pin(true, a, None));
        assert!(!effective_upload_pin(false, a, None));
    }

    #[test]
    fn validate_device_limits_rejects_webgl2_and_accepts_desktop_defaults() {
        assert!(validate_device_limits(&wgpu::Limits::downlevel_webgl2_defaults()).is_err());

        let mut desktop = wgpu::Limits::default();
        desktop.max_buffer_size = 256 * 1024 * 1024;
        desktop.max_storage_buffer_binding_size = 256 * 1024 * 1024;
        assert!(validate_device_limits(&desktop).is_ok());

        let mut tiny_storage = desktop.clone();
        tiny_storage.max_storage_textures_per_shader_stage = 0;
        assert!(validate_device_limits(&tiny_storage).is_err());

        let mut tiny_wg = desktop;
        tiny_wg.max_compute_workgroup_storage_size = 4096;
        assert!(validate_device_limits(&tiny_wg).is_err());
    }

    #[test]
    fn shaders_wgsl_parses_and_validates_with_naga() {
        let module = wgpu::naga::front::wgsl::parse_str(SHADER_SOURCE)
            .expect("shaders.wgsl failed WGSL parsing");
        let mut validator = wgpu::naga::valid::Validator::new(
            wgpu::naga::valid::ValidationFlags::all(),
            wgpu::naga::valid::Capabilities::empty(),
        );
        validator
            .validate(&module)
            .expect("shaders.wgsl failed naga validation");
    }

    #[test]
    fn slot_ring_evictions_multi_evicts_by_byte_budget_and_respects_pinned() {
        let a = Path::new("A.NEF");
        let b = Path::new("B.NEF");
        let c = Path::new("C.NEF");
        let d = Path::new("D.NEF");
        let e = Path::new("E.NEF");
        let mib = 1024 * 1024;
        let policy = CacheBudgetPolicy::for_adapter(
            wgpu::DeviceType::IntegratedGpu,
            8 * 1024 * 1024 * 1024,
        );
        // 8 GiB UMA: gpu_max_bytes = 650 MiB, min=2, max=4
        // Slots: A(pinned, 150 MiB), B(seq 2, 200 MiB), C(seq 3, 200 MiB). Incoming D(310 MiB).
        // Total with D = 860 MiB > 650 MiB; evicting B alone leaves 660 MiB > 650 MiB,
        // so both B (seq 2) and C (seq 3) must be evicted to fit A + D = 460 MiB <= 650 MiB,
        // skipping pinned A even though seq(A)=1 is oldest.
        let plan = decide_slot_ring_evictions(
            &[(a, 1, 150 * mib), (b, 2, 200 * mib), (c, 3, 200 * mib)],
            &policy,
            d,
            310 * mib,
            Some(a),
            false,
        );
        assert_eq!(
            plan,
            SlotRingPlan::Insert {
                evict_indices: vec![1, 2],
            }
        );

        // When under both slot cap (4) and byte cap (650 MiB), no eviction occurs.
        let plan_under = decide_slot_ring_evictions(
            &[(a, 1, 100 * mib), (b, 2, 100 * mib)],
            &policy,
            e,
            100 * mib,
            Some(a),
            false,
        );
        assert_eq!(
            plan_under,
            SlotRingPlan::Insert {
                evict_indices: Vec::new(),
            }
        );
    }

    #[test]
    fn slot_ring_evictions_honors_min_slots_floor_and_max_slots_cap() {
        let a = Path::new("A.NEF");
        let b = Path::new("B.NEF");
        let c = Path::new("C.NEF");
        let d = Path::new("D.NEF");
        let e = Path::new("E.NEF");
        let mib = 1024 * 1024;
        let policy = CacheBudgetPolicy::for_adapter(
            wgpu::DeviceType::IntegratedGpu,
            8 * 1024 * 1024 * 1024,
        );
        // 100 MP (~475 MiB/slot) on 8 GiB UMA (650 MiB, min=2, max=4):
        // With A(475 MiB) resident, inserting B(475 MiB) yields 950 MiB > 650 MiB,
        // but remaining_slots + 1 == 2 == gpu_min_slots, so A is NOT evicted (keeps 2 slots).
        assert_eq!(
            decide_slot_ring_evictions(
                &[(a, 1, 475 * mib)],
                &policy,
                b,
                475 * mib,
                Some(a),
                false,
            ),
            SlotRingPlan::Insert {
                evict_indices: Vec::new(),
            }
        );
        // Inserting C(475 MiB) when A and B are resident brings remaining_slots + 1 == 3 > min=2,
        // so oldest unpinned slot B is evicted, keeping 2 slots (A and C).
        assert_eq!(
            decide_slot_ring_evictions(
                &[(a, 1, 475 * mib), (b, 2, 475 * mib)],
                &policy,
                c,
                475 * mib,
                Some(a),
                false,
            ),
            SlotRingPlan::Insert {
                evict_indices: vec![1],
            }
        );

        // Tiny 24 MP or small slots still stop at gpu_max_slots = 4.
        assert_eq!(
            decide_slot_ring_evictions(
                &[
                    (a, 1, 50 * mib),
                    (b, 2, 50 * mib),
                    (c, 3, 50 * mib),
                    (d, 4, 50 * mib),
                ],
                &policy,
                e,
                50 * mib,
                Some(d),
                false,
            ),
            SlotRingPlan::Insert {
                evict_indices: vec![0],
            }
        );
    }

    #[test]
    fn slot_ring_evictions_handles_pinned_at_cap_one_and_replace_in_place() {
        let a = Path::new("A.NEF");
        let b = Path::new("B.NEF");
        let c = Path::new("C.NEF");
        let mib = 1024 * 1024;
        let single_slot_policy = CacheBudgetPolicy {
            gpu_max_bytes: 512 * mib,
            gpu_min_slots: 1,
            gpu_max_slots: 1,
            cpu_max_bytes: 256 * mib,
            cpu_max_entries: 4,
            dedup_cpu_on_gpu_upload: false,
        };
        // Non-pinned incoming with max_slots = 1 holding pinned A must SkipPinned.
        assert_eq!(
            decide_slot_ring_evictions(
                &[(a, 1, 100 * mib)],
                &single_slot_policy,
                b,
                100 * mib,
                Some(a),
                false,
            ),
            SlotRingPlan::SkipPinned
        );
        // Pinned incoming with max_slots = 1 replaces pinned A.
        assert_eq!(
            decide_slot_ring_evictions(
                &[(a, 1, 100 * mib)],
                &single_slot_policy,
                b,
                100 * mib,
                Some(a),
                true,
            ),
            SlotRingPlan::Insert {
                evict_indices: vec![0],
            }
        );

        // Replace preserves target slot in place and only trims extra unpinned slots if over budget.
        let p8 = CacheBudgetPolicy::for_adapter(
            wgpu::DeviceType::IntegratedGpu,
            8 * 1024 * 1024 * 1024,
        );
        assert_eq!(
            decide_slot_ring_evictions(
                &[(a, 1, 200 * mib), (b, 2, 200 * mib), (c, 3, 200 * mib)],
                &p8,
                b,
                200 * mib,
                Some(b),
                true,
            ),
            SlotRingPlan::Replace {
                replace_idx: 1,
                extra_evict_indices: Vec::new(),
            }
        );
        assert_eq!(
            decide_slot_ring_evictions(
                &[(a, 1, 200 * mib), (b, 2, 200 * mib), (c, 3, 200 * mib)],
                &p8,
                b,
                300 * mib,
                Some(b),
                true,
            ),
            SlotRingPlan::Replace {
                replace_idx: 1,
                extra_evict_indices: vec![0],
            }
        );
    }
}
