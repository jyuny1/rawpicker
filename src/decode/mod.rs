//! Isolated background RAW decode pool, Tier 2 CPU decoded-RAW LRU cache, and
//! direction-adaptive prefetch scheduling.
//!
//! Design goals:
//! - Keep RAW decoding completely isolated from the thumbnail pool and from the UI thread.
//! - Guarantee High-priority (active photo) decodes preempt Low-priority (prefetch) decodes
//!   with at least one worker thread always available for High-priority work.
//! - Decode Bayer `u16` pixels once without mutating them, running non-mutating 4-bin
//!   black-level notch detection (`black_level_fix::detect_black_level_4bin`) on supported
//!   Nikon Z8/Z9 bodies so toggling BL-Fix ON/OFF never re-decodes from disk.

pub mod fast_arw;
pub mod fast_cr2;
pub mod fast_cr3;
pub mod fast_ljpeg;
pub mod fast_nef;
pub mod nikon_he;
pub mod fast_orf;

pub use fast_nef::DecodeCancel;

use std::collections::{HashMap, HashSet, VecDeque};
use std::fs;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{mpsc, Arc, Condvar, Mutex};
use std::thread::{self, JoinHandle};
use std::time::{Duration, Instant};

use rawler::decoders::{FormatHint, RawDecodeParams};
use rawler::rawsource::RawSource;
use rawler::RawImageData;

use crate::black_level_fix::{self, BlackLevelFixResult};
use crate::focus::BayerLayout;
use crate::focus_gpu::RawDevelopParams;
use crate::meta::{self, quirks, NikonExifSummary};
use crate::wb;

/// Decoded, unmutated 16-bit Bayer RAW frame and associated metadata.
/// Safe to share via `Arc` between Tier 2 CPU LRU, GPU uploader, and on-demand Focus Analysis.
#[derive(Clone)]
pub struct DecodedRawData {
    pub path: PathBuf,
    pub pixels: Arc<Vec<u16>>,
    pub width: usize,
    pub height: usize,
    pub crop_rect: (usize, usize, usize, usize),
    pub dev_params: RawDevelopParams,
    pub exif: NikonExifSummary,
    pub black_level: u16,
    pub bl_fix: Option<BlackLevelFixResult>,
    pub bl_fix_ms: Option<f64>,
    pub as_shot_kelvin: Option<f32>,
    pub orientation: u16,
    pub decode_ms: f64,
}

impl DecodedRawData {
    /// Returns per-quadrant black-level notch thresholds to pass to GPU shaders when
    /// `bl_fix_enabled` is true, or `[0; 4]` when disabled / not triggered.
    pub fn effective_bl_thresholds(&self, bl_fix_enabled: bool) -> [u32; 4] {
        if !bl_fix_enabled {
            return [0; 4];
        }
        match self.bl_fix.as_ref() {
            Some(res) if res.applied => [
                res.thresholds[0] as u32,
                res.thresholds[1] as u32,
                res.thresholds[2] as u32,
                res.thresholds[3] as u32,
            ],
            _ => [0; 4],
        }
    }
}

/// Default Tier 2 CPU decoded-RAW LRU capacity based on GPU device type.
/// Matches or exceeds Tier 1 GPU slot capacity (up to 4 on discrete GPUs) so on-demand
/// Focus Analysis on any resident slot avoids a GPU raw-buffer readback.
pub fn default_cpu_lru_capacity(device_type: wgpu::DeviceType) -> usize {
    match device_type {
        wgpu::DeviceType::DiscreteGpu => 4,
        _ => 4,
    }
}

/// Direction-adaptive prefetch candidate indices (up to 3 neighbors).
/// - `last_dir >= 0` (forward / initial): `[+1, +2, -1]`
/// - `last_dir < 0` (backward): `[-1, -2, +1]`
pub fn prefetch_candidates(current_pos: usize, len: usize, last_dir: i8) -> Vec<usize> {
    if len <= 1 || current_pos >= len {
        return Vec::new();
    }
    let offsets: [isize; 3] = if last_dir >= 0 {
        [1, 2, -1]
    } else {
        [-1, -2, 1]
    };
    let mut out = Vec::with_capacity(3);
    for off in offsets {
        let candidate = current_pos as isize + off;
        if candidate >= 0 && (candidate as usize) < len {
            let idx = candidate as usize;
            if idx != current_pos && !out.contains(&idx) {
                out.push(idx);
            }
        }
    }
    out
}

/// Tier 2 CPU decoded-RAW LRU cache keyed by file path (independent of BL-Fix toggle).
pub struct DecodedRawLru {
    max_entries: usize,
    max_bytes: u64,
    total_bytes: u64,
    entries: Vec<(PathBuf, Arc<DecodedRawData>, u64)>,
    pinned: Option<PathBuf>,
    seq: u64,
}

impl DecodedRawLru {
    fn entry_bytes(data: &DecodedRawData) -> u64 {
        (data.pixels.len() as u64).saturating_mul(2)
    }

    pub fn new(capacity: usize) -> Self {
        Self::new_with_budget(capacity, u64::MAX)
    }

    pub fn new_with_budget(max_entries: usize, max_bytes: u64) -> Self {
        let cap = max_entries.max(1);
        Self {
            max_entries: cap,
            max_bytes,
            total_bytes: 0,
            entries: Vec::with_capacity(cap),
            pinned: None,
            seq: 1,
        }
    }

    pub fn capacity(&self) -> usize {
        self.max_entries
    }

    pub fn max_bytes(&self) -> u64 {
        self.max_bytes
    }

    pub fn total_bytes(&self) -> u64 {
        self.total_bytes
    }

    pub fn len(&self) -> usize {
        self.entries.len()
    }

    pub fn is_empty(&self) -> bool {
        self.entries.is_empty()
    }

    pub fn pin(&mut self, path: Option<PathBuf>) {
        self.pinned = path.clone();
        if let Some(ref p) = path {
            let next_seq = self.seq.wrapping_add(1);
            self.seq = next_seq;
            if let Some(entry) = self.entries.iter_mut().find(|(ep, _, _)| ep == p) {
                entry.2 = next_seq;
            }
        }
    }

    pub fn contains(&self, path: &Path) -> bool {
        self.entries.iter().any(|(p, _, _)| p == path)
    }

    pub fn get(&mut self, path: &Path) -> Option<Arc<DecodedRawData>> {
        let next_seq = self.seq.wrapping_add(1);
        self.seq = next_seq;
        let entry = self.entries.iter_mut().find(|(p, _, _)| p == path)?;
        entry.2 = next_seq;
        Some(Arc::clone(&entry.1))
    }

    pub fn insert(&mut self, path: PathBuf, data: Arc<DecodedRawData>) {
        let next_seq = self.seq.wrapping_add(1);
        self.seq = next_seq;
        let incoming_bytes = Self::entry_bytes(&data);

        if let Some(idx) = self.entries.iter().position(|(p, _, _)| *p == path) {
            let old_bytes = Self::entry_bytes(&self.entries[idx].1);
            self.entries[idx].1 = data;
            self.entries[idx].2 = next_seq;
            self.total_bytes = self
                .total_bytes
                .saturating_sub(old_bytes)
                .saturating_add(incoming_bytes);
            while self.entries.len() > self.max_entries
                || (self.total_bytes > self.max_bytes && self.entries.len() > 1)
            {
                let victim = self
                    .entries
                    .iter()
                    .enumerate()
                    .filter(|(_, (p, _, _))| p != &path && self.pinned.as_ref() != Some(p))
                    .min_by_key(|(_, (_, _, s))| *s)
                    .map(|(i, _)| i);
                let Some(v_idx) = victim else {
                    break;
                };
                let removed = self.entries.remove(v_idx);
                self.total_bytes = self.total_bytes.saturating_sub(Self::entry_bytes(&removed.1));
            }
            return;
        }

        while self.entries.len() >= self.max_entries
            || (self.total_bytes.saturating_add(incoming_bytes) > self.max_bytes
                && !self.entries.is_empty())
        {
            let victim = self
                .entries
                .iter()
                .enumerate()
                .filter(|(_, (p, _, _))| self.pinned.as_ref() != Some(p))
                .min_by_key(|(_, (_, _, s))| *s)
                .map(|(i, _)| i);
            if let Some(v_idx) = victim {
                let removed = self.entries.remove(v_idx);
                self.total_bytes = self.total_bytes.saturating_sub(Self::entry_bytes(&removed.1));
            } else if self.pinned.as_ref() == Some(&path) && !self.entries.is_empty() {
                if let Some(v_idx) = self
                    .entries
                    .iter()
                    .enumerate()
                    .min_by_key(|(_, (_, _, s))| *s)
                    .map(|(i, _)| i)
                {
                    let removed = self.entries.remove(v_idx);
                    self.total_bytes =
                        self.total_bytes.saturating_sub(Self::entry_bytes(&removed.1));
                } else {
                    break;
                }
            } else {
                break;
            }
        }

        let fits_entries = self.entries.len() < self.max_entries;
        let fits_bytes = self.total_bytes.saturating_add(incoming_bytes) <= self.max_bytes
            || self.entries.is_empty();
        if fits_entries && (fits_bytes || self.pinned.as_ref() == Some(&path)) {
            self.total_bytes = self.total_bytes.saturating_add(incoming_bytes);
            self.entries.push((path, data, next_seq));
        }
    }

    pub fn remove(&mut self, path: &Path) {
        while let Some(idx) = self.entries.iter().position(|(p, _, _)| p == path) {
            let removed = self.entries.remove(idx);
            self.total_bytes = self.total_bytes.saturating_sub(Self::entry_bytes(&removed.1));
        }
        if self.pinned.as_deref() == Some(path) {
            self.pinned = None;
        }
    }

    pub fn clear(&mut self) {
        self.entries.clear();
        self.total_bytes = 0;
        self.pinned = None;
    }
}

pub fn flat_matrix_to_3x3(flat: &[f32]) -> Option<[[f32; 3]; 3]> {
    if flat.len() < 9 || !flat[..9].iter().all(|v| v.is_finite()) {
        return None;
    }
    Some([
        [flat[0], flat[1], flat[2]],
        [flat[3], flat[4], flat[5]],
        [flat[6], flat[7], flat[8]],
    ])
}

pub fn extract_xyz_to_cam(raw: &rawler::RawImage) -> [[f32; 3]; 3] {
    use rawler::imgop::xyz::Illuminant;
    if let Some((_, mat)) = raw.color_matrix_find_first([
        Illuminant::D65,
        Illuminant::D55,
        Illuminant::D50,
        Illuminant::Daylight,
        Illuminant::FineWeather,
        Illuminant::A,
    ]) {
        if let Some(m) = flat_matrix_to_3x3(&mat) {
            return m;
        }
    }
    if let Some(m) = raw
        .color_matrix
        .values()
        .find_map(|mat| flat_matrix_to_3x3(mat))
    {
        return m;
    }
    [raw.xyz_to_cam[0], raw.xyz_to_cam[1], raw.xyz_to_cam[2]]
}

pub fn detect_bayer_layout(cfa: &rawler::cfa::CFA) -> Result<BayerLayout, String> {
    if cfa.width != 2 || cfa.height != 2 {
        return Err(format!(
            "Unsupported CFA dimensions {}x{} (expected 2x2 Bayer)",
            cfa.width, cfa.height
        ));
    }

    let mut r = None;
    let mut b = None;
    let mut g = Vec::with_capacity(2);

    for dy in 0..2 {
        for dx in 0..2 {
            match cfa.color_at(dy, dx) {
                0 => r = Some((dx, dy)),
                1 => g.push((dx, dy)),
                2 => b = Some((dx, dy)),
                other => {
                    return Err(format!(
                        "Unsupported CFA color index {other} at ({dx},{dy}) in '{cfa}'"
                    ));
                }
            }
        }
    }

    let r = r.ok_or_else(|| format!("CFA '{cfa}' is missing Red channel"))?;
    let b = b.ok_or_else(|| format!("CFA '{cfa}' is missing Blue channel"))?;
    if g.len() != 2 {
        return Err(format!(
            "CFA '{cfa}' expected 2 Green pixels, found {}",
            g.len()
        ));
    }

    let layout = BayerLayout {
        r,
        g1: g[0],
        g2: g[1],
        b,
    };
    layout.validate()?;
    Ok(layout)
}

pub fn open_raw_source(path: &Path) -> Result<RawSource, String> {
    match RawSource::new(path) {
        Ok(src) => Ok(src),
        Err(_) => {
            let bytes = fs::read(path).map_err(|e| format!("Read error: {e}"))?;
            Ok(RawSource::new_from_shared_vec(Arc::new(bytes)).with_path(path))
        }
    }
}

/// Error from [`decode_raw_pixels_from_source`].
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum DecodeSourceError {
    /// Decode was aborted early because the caller's generation advanced.
    Cancelled,
    /// Non-cancellation decode failure with a user-facing diagnostic message.
    Failed(String),
}

impl DecodeSourceError {
    pub fn into_message(self) -> String {
        match self {
            Self::Cancelled => "RAW decode cancelled".to_string(),
            Self::Failed(msg) => msg,
        }
    }
}

/// Decoded, unmutated 16-bit Bayer pixels and color/black-level metadata from a [`RawSource`].
pub struct DecodedRawPixels {
    pub pixels: Vec<u16>,
    pub width: usize,
    pub height: usize,
    pub crop_area: Option<(usize, usize, usize, usize)>,
    pub dev_params: RawDevelopParams,
    pub black_level: u16,
    pub bl_fix: Option<BlackLevelFixResult>,
    pub bl_fix_ms: Option<f64>,
}

/// Shared RAW decode core used by both [`DecodePool`] and direct export paths.
///
/// Dispatches by `decoder.format_hint()` to pure-Rust fast paths:
/// - `FormatHint::NEF` -> [`fast_nef::try_decode_nikon_lossless`] (single/multi-strip lossless
///   with fused 4-bin BL-fix counting, plus lossy curve `v0 == 0x44`)
/// - `FormatHint::CR2` -> [`fast_cr2::try_decode_cr2_lossless`] (LJPEG + fused vertical-slice write)
/// - `FormatHint::CR3` -> [`fast_cr3::try_decode_cr3_lossless`] (lossless CRX `levels == 0`,
///   zero-per-row-alloc 64-bit Rice parallel decoder)
/// - `FormatHint::ARW` -> [`fast_arw::try_decode_arw_fast`] (Lossless Tiled LJPEG, Uncompressed, ARW2)
/// - `FormatHint::ORF` -> [`fast_orf::try_decode_orf_fast`] (Olympus compressed 12/14-bit &
///   Rayon parallel 12-bit msb32)
///
/// Falls back seamlessly to `rawler` for all other formats or unsupported variants, and never
/// re-runs `detect_black_level_4bin` when the NEF fast path already computed it.
pub fn decode_raw_pixels_from_source(
    rawfile: &RawSource,
    detect_bl_fix: bool,
    cancel: Option<DecodeCancel<'_>>,
) -> Result<DecodedRawPixels, DecodeSourceError> {
    if cancel.is_some_and(DecodeCancel::is_cancelled) {
        return Err(DecodeSourceError::Cancelled);
    }

    let decoder = rawler::get_decoder(rawfile)
        .map_err(|e| DecodeSourceError::Failed(format!("RAW decoder init failed: {e}")))?;

    let fast_decoded = match decoder.format_hint() {
        FormatHint::NEF => match fast_nef::try_decode_nikon_lossless(
            rawfile,
            decoder.as_ref(),
            detect_bl_fix,
            cancel,
        ) {
            Ok(Some(fast_out)) => Some((fast_out.raw_image, fast_out.pixels, fast_out.bl_fix, true)),
            Err(fast_nef::FastNefError::Cancelled) => {
                return Err(DecodeSourceError::Cancelled);
            }
            Ok(None) | Err(fast_nef::FastNefError::Fallback(_)) => None,
        },
        FormatHint::CR2 => match fast_cr2::try_decode_cr2_lossless(
            rawfile,
            decoder.as_ref(),
            cancel,
        ) {
            Ok(Some(fast_out)) => Some((fast_out.raw_image, fast_out.pixels, None, false)),
            Err(fast_cr2::FastCr2Error::Cancelled) => {
                return Err(DecodeSourceError::Cancelled);
            }
            Ok(None) | Err(fast_cr2::FastCr2Error::Fallback(_)) => None,
        },
        FormatHint::CR3 => match fast_cr3::try_decode_cr3_lossless(
            rawfile,
            decoder.as_ref(),
            cancel,
        ) {
            Ok(Some(fast_out)) => Some((fast_out.raw_image, fast_out.pixels, None, false)),
            Err(fast_cr3::FastCr3Error::Cancelled) => {
                return Err(DecodeSourceError::Cancelled);
            }
            Ok(None) | Err(fast_cr3::FastCr3Error::Fallback(_)) => None,
        },
        FormatHint::ARW => match fast_arw::try_decode_arw_fast(
            rawfile,
            decoder.as_ref(),
            cancel,
        ) {
            Ok(Some(fast_out)) => Some((fast_out.raw_image, fast_out.pixels, None, false)),
            Err(fast_arw::FastArwError::Cancelled) => {
                return Err(DecodeSourceError::Cancelled);
            }
            Ok(None) | Err(fast_arw::FastArwError::Fallback(_)) => None,
        },
        FormatHint::ORF => match fast_orf::try_decode_orf_fast(
            rawfile,
            decoder.as_ref(),
            cancel,
        ) {
            Ok(Some(fast_out)) => Some((fast_out.raw_image, fast_out.pixels, None, false)),
            Err(fast_orf::FastOrfError::Cancelled) => {
                return Err(DecodeSourceError::Cancelled);
            }
            Ok(None) | Err(fast_orf::FastOrfError::Fallback(_)) => None,
        },
        _ => None,
    };

    let (raw, pixels, fused_bl_fix, fused_bl_computed) = match fast_decoded {
        Some(decoded) => decoded,
        None => {
            if cancel.is_some_and(DecodeCancel::is_cancelled) {
                return Err(DecodeSourceError::Cancelled);
            }
            let mut raw = decoder
                .raw_image(rawfile, &RawDecodeParams::default(), false)
                .map_err(|e| DecodeSourceError::Failed(format!("RAW decode failed: {e}")))?;
            let pixels = match std::mem::replace(
                &mut raw.data,
                RawImageData::Integer(Vec::new()),
            ) {
                RawImageData::Integer(buf) => buf,
                RawImageData::Float(_) => {
                    return Err(DecodeSourceError::Failed(
                        "Expected RawImageData::Integer(u16), got Float".to_string(),
                    ));
                }
            };
            (raw, pixels, None, false)
        }
    };

    let cam_to_xyz_norm = raw.cam_to_xyz_normalized();
    let xyz_to_cam = extract_xyz_to_cam(&raw);
    let wb_coeffs = raw.wb_coeffs;
    let width = raw.width;
    let height = raw.height;
    let cpp = raw.cpp;
    if cpp != 1 {
        return Err(DecodeSourceError::Failed(format!(
            "Unsupported RAW channel layout (cpp={cpp}); showing embedded JPEG"
        )));
    }
    let clean_make = raw.camera.clean_make.clone();
    let clean_model = raw.camera.clean_model.clone();
    let layout = detect_bayer_layout(&raw.camera.cfa).map_err(DecodeSourceError::Failed)?;
    let black_opt = (!raw.blacklevel.levels.is_empty()).then(|| raw.blacklevel.as_bayer_array());
    let black_f32 = black_opt.unwrap_or([0.0; 4]);
    if raw.whitelevel.0.is_empty() {
        return Err(DecodeSourceError::Failed(
            "RAW metadata missing whitelevel".to_string(),
        ));
    }
    let white_f32 = raw.whitelevel.as_bayer_array();
    let crop_area = raw.crop_area.map(|r| (r.p.x, r.p.y, r.d.w, r.d.h));

    let black_level =
        black_level_fix::green_black_level_or_default(black_opt, layout.g1, layout.g2);
    let (bl_fix, bl_fix_ms) = if fused_bl_computed {
        let ms = fused_bl_fix.as_ref().map(|_| 0.0);
        (fused_bl_fix, ms)
    } else if detect_bl_fix
        && quirks::quirks_for(&clean_make, &clean_model).black_level_notch_fix
    {
        let t_bl = Instant::now();
        let res = black_level_fix::detect_black_level_4bin(&pixels, width, height, black_level);
        let ms = t_bl.elapsed().as_secs_f64() * 1000.0;
        (Some(res), Some(ms))
    } else {
        (None, None)
    };

    let black = [
        black_f32[0] as f64,
        black_f32[1] as f64,
        black_f32[2] as f64,
        black_f32[3] as f64,
    ];
    let white = [
        white_f32[0] as f64,
        white_f32[1] as f64,
        white_f32[2] as f64,
        white_f32[3] as f64,
    ];
    let dev_params = RawDevelopParams {
        cam_to_xyz_norm,
        xyz_to_cam,
        wb_coeffs,
        black_bayer: black,
        white_bayer: white,
        crop_rect: crop_area,
        layout,
    };

    Ok(DecodedRawPixels {
        pixels,
        width,
        height,
        crop_area,
        dev_params,
        black_level,
        bl_fix,
        bl_fix_ms,
    })
}

/// Restores optical-black-area (`blackareas`) black-level calculation that `rawler`'s
/// `RawImage::new(..., dummy = true)` skips (`rawler-0.8.0/src/rawimage.rs:361-371`).
///
/// Called by fast RAW decoders (`fast_cr2`, `fast_arw`) after decoding pixels so cameras
/// relying on masked optical black areas (e.g. older Canon bodies with `invalid_blacklevel`
/// or no embedded black level) obtain the exact same `RawImage::blacklevel` as `rawler`.
pub(crate) fn recompute_black_level_from_areas(
    raw_image: &mut rawler::RawImage,
    pixels: &[u16],
) {
    if raw_image.camera.blacklevel.is_none()
        && raw_image.blacklevel == rawler::rawimage::BlackLevel::default()
        && !raw_image.blackareas.is_empty()
        && !pixels.is_empty()
        && raw_image.camera.cfa.width * raw_image.camera.cfa.height == 4
        && raw_image.width.checked_mul(raw_image.height) == Some(pixels.len())
    {
        let areas_in_bounds = raw_image.blackareas.iter().all(|area| {
            area.p
                .x
                .checked_add(area.d.w)
                .is_some_and(|x_end| x_end <= raw_image.width)
                && area
                    .p
                    .y
                    .checked_add(area.d.h)
                    .is_some_and(|y_end| y_end <= raw_image.height)
        });
        if areas_in_bounds {
            if let Some(bl) = rawler::RawImage::calc_black_levels::<u16>(
                &raw_image.camera.cfa,
                &raw_image.blackareas,
                raw_image.width,
                raw_image.height,
                pixels,
            ) {
                raw_image.blacklevel = bl;
            }
        }
    }
}

fn decode_raw_file_with_cancel(
    path: &Path,
    cancel: Option<fast_nef::DecodeCancel<'_>>,
) -> Result<DecodedRawData, DecodeSourceError> {
    if cancel.is_some_and(fast_nef::DecodeCancel::is_cancelled) {
        return Err(DecodeSourceError::Cancelled);
    }
    let t0 = Instant::now();
    let rawfile = open_raw_source(path).map_err(DecodeSourceError::Failed)?;
    if cancel.is_some_and(fast_nef::DecodeCancel::is_cancelled) {
        return Err(DecodeSourceError::Cancelled);
    }
    let exif = meta::parse_nikon_metadata(rawfile.buf()).map_err(DecodeSourceError::Failed)?;
    let decoded = decode_raw_pixels_from_source(&rawfile, true, cancel)?;

    let crop_rect = decoded
        .crop_area
        .unwrap_or((0, 0, decoded.width, decoded.height));
    let as_shot_kelvin =
        wb::as_shot_kelvin(decoded.dev_params.wb_coeffs, decoded.dev_params.xyz_to_cam);
    let orientation = exif.orientation;
    let decode_ms = t0.elapsed().as_secs_f64() * 1000.0;

    Ok(DecodedRawData {
        path: path.to_path_buf(),
        pixels: Arc::new(decoded.pixels),
        width: decoded.width,
        height: decoded.height,
        crop_rect,
        dev_params: decoded.dev_params,
        exif,
        black_level: decoded.black_level,
        bl_fix: decoded.bl_fix,
        bl_fix_ms: decoded.bl_fix_ms,
        as_shot_kelvin,
        orientation,
        decode_ms,
    })
}

/// Decodes a RAW file from disk without mutating its 16-bit Bayer pixels.
/// Uses the pure-Rust Nikon Lossless NEF fast path (with fused 4-bin black-level notch
/// detection on Nikon Z8/Z9 bodies) when eligible, falling back seamlessly to `rawler`.
pub fn decode_raw_file(path: &Path) -> Result<DecodedRawData, String> {
    decode_raw_file_with_cancel(path, None).map_err(DecodeSourceError::into_message)
}

/// Priority level for [`DecodePool`] jobs.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum DecodePriority {
    /// Active photo selected by user — always preempts `Low` jobs.
    High,
    /// Background prefetch — concurrency-capped and cancelled on generation bump.
    Low,
}

#[derive(Debug, Clone)]
struct DecodeJob {
    path: PathBuf,
    priority: DecodePriority,
    generation: u64,
    tag: u64,
}

/// Completed decode result delivered from [`DecodePool`] workers.
pub struct DecodeOutcome {
    pub path: PathBuf,
    pub priority: DecodePriority,
    pub generation: u64,
    pub tag: u64,
    pub from_cpu_lru: bool,
    pub result: Result<Arc<DecodedRawData>, String>,
}

struct QueueState {
    high_queue: VecDeque<DecodeJob>,
    low_queue: VecDeque<DecodeJob>,
    low_in_flight: usize,
    in_flight_paths: HashMap<PathBuf, usize>,
    shutdown: bool,
}

type DecoderFn = Arc<dyn Fn(&Path) -> Result<DecodedRawData, String> + Send + Sync>;
type CancellableDecoderFn = Arc<
    dyn Fn(&Path, Option<fast_nef::DecodeCancel<'_>>) -> Result<DecodedRawData, DecodeSourceError>
        + Send
        + Sync,
>;

/// Dedicated background RAW decode thread pool (2–4 threads) with strict High > Low
/// priority, generation-based cancellation, Low concurrency throttling, and Tier 2 CPU LRU.
pub struct DecodePool {
    queue: Arc<(Mutex<QueueState>, Condvar)>,
    cpu_lru: Arc<Mutex<DecodedRawLru>>,
    active_gen: Arc<AtomicU64>,
    prefetch_gen: Arc<AtomicU64>,
    max_low_concurrency: usize,
    decoder: CancellableDecoderFn,
    workers: Vec<JoinHandle<()>>,
}

impl DecodePool {
    /// Creates a new isolated `DecodePool` using the default [`decode_raw_file`] decoder
    /// with mid-decode atomic generation cancellation.
    pub fn new(
        cpu_lru_capacity: usize,
        out_tx: mpsc::Sender<DecodeOutcome>,
        wake_fn: Arc<dyn Fn() + Send + Sync>,
    ) -> Self {
        Self::new_with_budget(cpu_lru_capacity, u64::MAX, out_tx, wake_fn)
    }

    /// Creates a new isolated `DecodePool` with both entry-count and byte-budget limits
    /// on the Tier 2 CPU decoded-RAW LRU cache.
    pub fn new_with_budget(
        max_entries: usize,
        max_bytes: u64,
        out_tx: mpsc::Sender<DecodeOutcome>,
        wake_fn: Arc<dyn Fn() + Send + Sync>,
    ) -> Self {
        let num_threads = thread::available_parallelism()
            .map(|n| n.get().clamp(2, 4))
            .unwrap_or(2);
        Self::with_cancellable_decoder(
            num_threads,
            max_entries,
            max_bytes,
            out_tx,
            wake_fn,
            Arc::new(decode_raw_file_with_cancel),
        )
    }

    /// Creates a `DecodePool` with explicit thread count and custom decoder (also used in tests).
    pub fn with_decoder(
        num_threads: usize,
        cpu_lru_capacity: usize,
        out_tx: mpsc::Sender<DecodeOutcome>,
        wake_fn: Arc<dyn Fn() + Send + Sync>,
        decoder: DecoderFn,
    ) -> Self {
        let wrapped: CancellableDecoderFn =
            Arc::new(move |p, _cancel| decoder(p).map_err(DecodeSourceError::Failed));
        Self::with_cancellable_decoder(
            num_threads,
            cpu_lru_capacity,
            u64::MAX,
            out_tx,
            wake_fn,
            wrapped,
        )
    }

    fn with_cancellable_decoder(
        num_threads: usize,
        cpu_lru_capacity: usize,
        cpu_lru_max_bytes: u64,
        out_tx: mpsc::Sender<DecodeOutcome>,
        wake_fn: Arc<dyn Fn() + Send + Sync>,
        decoder: CancellableDecoderFn,
    ) -> Self {
        let num_threads = num_threads.clamp(2, 4);
        // Reserve at least 1 thread strictly for High-priority active decodes.
        let max_low_concurrency = (num_threads - 1).clamp(1, 2);

        let queue = Arc::new((
            Mutex::new(QueueState {
                high_queue: VecDeque::new(),
                low_queue: VecDeque::new(),
                low_in_flight: 0,
                in_flight_paths: HashMap::new(),
                shutdown: false,
            }),
            Condvar::new(),
        ));
        let cpu_lru = Arc::new(Mutex::new(DecodedRawLru::new_with_budget(
            cpu_lru_capacity,
            cpu_lru_max_bytes,
        )));
        let active_gen = Arc::new(AtomicU64::new(1));
        let prefetch_gen = Arc::new(AtomicU64::new(1));

        let mut workers = Vec::with_capacity(num_threads);
        for idx in 0..num_threads {
            let q = Arc::clone(&queue);
            let lru = Arc::clone(&cpu_lru);
            let a_gen = Arc::clone(&active_gen);
            let p_gen = Arc::clone(&prefetch_gen);
            let tx = out_tx.clone();
            let wake = Arc::clone(&wake_fn);
            let dec = Arc::clone(&decoder);

            let handle = thread::Builder::new()
                .name(format!("rawpicker-decode-{idx}"))
                .spawn(move || {
                    decode_worker_loop(q, lru, a_gen, p_gen, max_low_concurrency, tx, wake, dec);
                })
                .expect("failed to spawn decode worker thread");
            workers.push(handle);
        }

        Self {
            queue,
            cpu_lru,
            active_gen,
            prefetch_gen,
            max_low_concurrency,
            decoder,
            workers,
        }
    }

    pub fn max_low_concurrency(&self) -> usize {
        self.max_low_concurrency
    }

    pub fn active_gen(&self) -> u64 {
        self.active_gen.load(Ordering::Acquire)
    }

    pub fn prefetch_gen(&self) -> u64 {
        self.prefetch_gen.load(Ordering::Acquire)
    }

    /// Bumps the active generation, immediately invalidating any queued stale High jobs.
    pub fn bump_active_gen(&self) -> u64 {
        let next = self.active_gen.fetch_add(1, Ordering::AcqRel).wrapping_add(1);
        if let Ok(mut qs) = self.queue.0.lock() {
            qs.high_queue.clear();
        }
        next
    }

    /// Bumps the prefetch generation, clearing any queued Low jobs.
    pub fn bump_prefetch_gen(&self) -> u64 {
        let next = self.prefetch_gen.fetch_add(1, Ordering::AcqRel).wrapping_add(1);
        if let Ok(mut qs) = self.queue.0.lock() {
            qs.low_queue.clear();
        }
        next
    }

    pub fn pin_cpu_lru(&self, path: Option<PathBuf>) {
        if let Ok(mut lru) = self.cpu_lru.lock() {
            lru.pin(path);
        }
    }

    pub fn clear_cpu_lru(&self) {
        if let Ok(mut lru) = self.cpu_lru.lock() {
            lru.clear();
        }
    }

    pub fn has_cached_cpu(&self, path: &Path) -> bool {
        self.cpu_lru
            .lock()
            .map(|lru| lru.contains(path))
            .unwrap_or(false)
    }

    pub fn get_cached_cpu(&self, path: &Path) -> Option<Arc<DecodedRawData>> {
        self.cpu_lru.lock().ok()?.get(path)
    }

    pub fn remove_cached_cpu(&self, path: &Path) {
        if let Ok(mut lru) = self.cpu_lru.lock() {
            lru.remove(path);
        }
    }

    pub fn cpu_lru_bytes(&self) -> u64 {
        self.cpu_lru
            .lock()
            .map(|lru| lru.total_bytes())
            .unwrap_or(0)
    }

    /// Synchronously retrieves a decoded frame from Tier 2 CPU LRU or decodes it on demand.
    pub fn get_or_decode_sync(&self, path: &Path) -> Result<Arc<DecodedRawData>, String> {
        if let Some(hit) = self.get_cached_cpu(path) {
            return Ok(hit);
        }
        let decoded = Arc::new(
            (self.decoder)(path, None).map_err(DecodeSourceError::into_message)?,
        );
        if let Ok(mut lru) = self.cpu_lru.lock() {
            lru.insert(path.to_path_buf(), Arc::clone(&decoded));
        }
        Ok(decoded)
    }

    /// Enqueues a High-priority active photo decode (clears superseded High jobs).
    pub fn submit_high(&self, path: PathBuf, generation: u64, tag: u64) {
        let (lock, cv) = &*self.queue;
        if let Ok(mut qs) = lock.lock() {
            qs.high_queue.retain(|j| j.generation == generation);
            qs.high_queue.push_back(DecodeJob {
                path,
                priority: DecodePriority::High,
                generation,
                tag,
            });
            cv.notify_one();
        }
    }

    /// Enqueues a Low-priority background prefetch decode.
    /// Returns `false` if already queued or in flight.
    pub fn submit_low(&self, path: PathBuf, generation: u64, tag: u64) -> bool {
        let (lock, cv) = &*self.queue;
        let Ok(mut qs) = lock.lock() else {
            return false;
        };
        if qs.in_flight_paths.contains_key(&path)
            || qs.low_queue.iter().any(|j| j.path == path)
            || qs.high_queue.iter().any(|j| j.path == path)
        {
            return false;
        }
        qs.low_queue.push_back(DecodeJob {
            path,
            priority: DecodePriority::Low,
            generation,
            tag,
        });
        cv.notify_one();
        true
    }

    /// Removes `paths` from queued High/Low jobs and evicts them from the Tier 2 CPU LRU.
    pub fn cancel_and_remove_paths(&self, paths: &HashSet<PathBuf>) {
        if paths.is_empty() {
            return;
        }
        if let Ok(mut qs) = self.queue.0.lock() {
            qs.high_queue.retain(|j| !paths.contains(&j.path));
            qs.low_queue.retain(|j| !paths.contains(&j.path));
        }
        if let Ok(mut lru) = self.cpu_lru.lock() {
            for p in paths {
                lru.remove(p);
            }
        }
    }

    /// Waits up to `timeout` until none of `paths` remain active in `in_flight_paths`.
    /// Returns `true` if all target paths are idle, `false` on timeout or lock failure.
    pub fn wait_until_paths_idle(&self, paths: &HashSet<PathBuf>, timeout: Duration) -> bool {
        if paths.is_empty() {
            return true;
        }
        let (lock, cv) = &*self.queue;
        let Ok(mut qs) = lock.lock() else {
            return false;
        };
        let deadline = Instant::now() + timeout;
        loop {
            let any_in_flight = paths.iter().any(|p| qs.in_flight_paths.contains_key(p));
            if !any_in_flight {
                return true;
            }
            if qs.shutdown {
                return false;
            }
            let now = Instant::now();
            if now >= deadline {
                return false;
            }
            let remaining = deadline.saturating_duration_since(now);
            match cv.wait_timeout(qs, remaining) {
                Ok((guard, wait_res)) => {
                    qs = guard;
                    if wait_res.timed_out() {
                        return !paths.iter().any(|p| qs.in_flight_paths.contains_key(p));
                    }
                }
                Err(_) => return false,
            }
        }
    }
}

impl Drop for DecodePool {
    fn drop(&mut self) {
        let (lock, cv) = &*self.queue;
        if let Ok(mut qs) = lock.lock() {
            qs.shutdown = true;
            qs.high_queue.clear();
            qs.low_queue.clear();
            cv.notify_all();
        }
        for handle in self.workers.drain(..) {
            let _ = handle.join();
        }
    }
}

#[allow(clippy::too_many_arguments)]
fn decode_worker_loop(
    queue: Arc<(Mutex<QueueState>, Condvar)>,
    cpu_lru: Arc<Mutex<DecodedRawLru>>,
    active_gen: Arc<AtomicU64>,
    prefetch_gen: Arc<AtomicU64>,
    max_low_concurrency: usize,
    out_tx: mpsc::Sender<DecodeOutcome>,
    wake_fn: Arc<dyn Fn() + Send + Sync>,
    decoder: CancellableDecoderFn,
) {
    let (lock, cv) = &*queue;
    loop {
        let job = {
            let Ok(mut qs) = lock.lock() else {
                return;
            };
            loop {
                if qs.shutdown {
                    return;
                }
                // Drop stale queued jobs before picking next work
                let cur_a = active_gen.load(Ordering::Acquire);
                while let Some(front) = qs.high_queue.front() {
                    if front.generation != cur_a {
                        qs.high_queue.pop_front();
                    } else {
                        break;
                    }
                }
                if let Some(high_job) = qs.high_queue.pop_front() {
                    *qs.in_flight_paths.entry(high_job.path.clone()).or_insert(0) += 1;
                    break high_job;
                }

                let cur_p = prefetch_gen.load(Ordering::Acquire);
                while let Some(front) = qs.low_queue.front() {
                    if front.generation != cur_p {
                        qs.low_queue.pop_front();
                    } else {
                        break;
                    }
                }
                if qs.low_in_flight < max_low_concurrency {
                    if let Some(low_job) = qs.low_queue.pop_front() {
                        qs.low_in_flight += 1;
                        *qs.in_flight_paths.entry(low_job.path.clone()).or_insert(0) += 1;
                        break low_job;
                    }
                }

                qs = match cv.wait(qs) {
                    Ok(g) => g,
                    Err(_) => return,
                };
            }
        };

        let cached = cpu_lru.lock().ok().and_then(|mut lru| lru.get(&job.path));
        let (from_cpu_lru, result) = if let Some(hit) = cached {
            (true, Ok(hit))
        } else {
            // Re-check staleness right before disk I/O and pass cancellation token into fast decode.
            let cancel = match job.priority {
                DecodePriority::High => fast_nef::DecodeCancel {
                    current_gen: &active_gen,
                    expected_gen: job.generation,
                },
                DecodePriority::Low => fast_nef::DecodeCancel {
                    current_gen: &prefetch_gen,
                    expected_gen: job.generation,
                },
            };
            if cancel.is_cancelled() {
                finish_in_flight(&queue, &job);
                continue;
            }
            match decoder(&job.path, Some(cancel)) {
                Ok(decoded) => {
                    let arc = Arc::new(decoded);
                    if let Ok(mut lru) = cpu_lru.lock() {
                        lru.insert(job.path.clone(), Arc::clone(&arc));
                    }
                    (false, Ok(arc))
                }
                Err(DecodeSourceError::Cancelled) => {
                    finish_in_flight(&queue, &job);
                    continue;
                }
                Err(DecodeSourceError::Failed(e)) => (false, Err(e)),
            }
        };

        finish_in_flight(&queue, &job);

        let still_valid = match job.priority {
            DecodePriority::High => active_gen.load(Ordering::Acquire) == job.generation,
            DecodePriority::Low => prefetch_gen.load(Ordering::Acquire) == job.generation,
        };
        if still_valid {
            let _ = out_tx.send(DecodeOutcome {
                path: job.path,
                priority: job.priority,
                generation: job.generation,
                tag: job.tag,
                from_cpu_lru,
                result,
            });
            wake_fn();
        }
    }
}

fn finish_in_flight(queue: &Arc<(Mutex<QueueState>, Condvar)>, job: &DecodeJob) {
    let (lock, cv) = &**queue;
    if let Ok(mut qs) = lock.lock() {
        let mut updated = false;
        if let Some(cnt) = qs.in_flight_paths.get_mut(&job.path) {
            if *cnt <= 1 {
                qs.in_flight_paths.remove(&job.path);
            } else {
                *cnt -= 1;
            }
            updated = true;
        }
        if job.priority == DecodePriority::Low {
            qs.low_in_flight = qs.low_in_flight.saturating_sub(1);
            updated = true;
        }
        if updated {
            cv.notify_all();
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::atomic::AtomicUsize;

    fn make_stub_decoded(path: &Path) -> DecodedRawData {
        DecodedRawData {
            path: path.to_path_buf(),
            pixels: Arc::new(vec![1008u16; 16]),
            width: 4,
            height: 4,
            crop_rect: (0, 0, 4, 4),
            dev_params: RawDevelopParams {
                cam_to_xyz_norm: [
                    [1.0, 0.0, 0.0, 0.0],
                    [0.0, 1.0, 0.0, 0.0],
                    [0.0, 0.0, 1.0, 0.0],
                ],
                xyz_to_cam: [[1.0, 0.0, 0.0], [0.0, 1.0, 0.0], [0.0, 0.0, 1.0]],
                wb_coeffs: [1.0, 1.0, 1.0, 1.0],
                black_bayer: [0.0; 4],
                white_bayer: [16383.0; 4],
                crop_rect: None,
                layout: BayerLayout::rggb(),
            },
            exif: NikonExifSummary::default(),
            black_level: 1008,
            bl_fix: None,
            bl_fix_ms: None,
            as_shot_kelvin: Some(5500.0),
            orientation: 1,
            decode_ms: 1.0,
        }
    }

    #[test]
    fn prefetch_candidates_follow_navigation_direction_and_bounds() {
        // Forward from middle -> [+1, +2, -1]
        assert_eq!(prefetch_candidates(5, 10, 1), vec![6, 7, 4]);
        assert_eq!(prefetch_candidates(5, 10, 0), vec![6, 7, 4]);
        // Backward from middle -> [-1, -2, +1]
        assert_eq!(prefetch_candidates(5, 10, -1), vec![4, 3, 6]);
        // Boundaries
        assert_eq!(prefetch_candidates(0, 10, 1), vec![1, 2]);
        assert_eq!(prefetch_candidates(0, 10, -1), vec![1]);
        assert_eq!(prefetch_candidates(9, 10, 1), vec![8]);
        assert_eq!(prefetch_candidates(9, 10, -1), vec![8, 7]);
        assert_eq!(prefetch_candidates(0, 1, 1), Vec::<usize>::new());
        assert_eq!(prefetch_candidates(0, 0, 1), Vec::<usize>::new());
    }

    #[test]
    fn cpu_lru_evicts_oldest_unpinned_and_protects_pinned() {
        let mut lru = DecodedRawLru::new(2);
        let a = PathBuf::from("a.NEF");
        let b = PathBuf::from("b.NEF");
        let c = PathBuf::from("c.NEF");

        lru.insert(a.clone(), Arc::new(make_stub_decoded(&a)));
        lru.pin(Some(a.clone()));
        lru.insert(b.clone(), Arc::new(make_stub_decoded(&b)));
        // `a` is older than `b`, but `a` is pinned so inserting `c` must evict `b`.
        lru.insert(c.clone(), Arc::new(make_stub_decoded(&c)));
        assert!(lru.contains(&a));
        assert!(!lru.contains(&b));
        assert!(lru.contains(&c));
    }

    #[test]
    fn decode_pool_serves_high_priority_and_hits_cpu_lru_without_redecode() {
        let decode_calls = Arc::new(AtomicUsize::new(0));
        let calls_clone = Arc::clone(&decode_calls);
        let (tx, rx) = mpsc::channel();

        let pool = DecodePool::with_decoder(
            2,
            3,
            tx,
            Arc::new(|| {}),
            Arc::new(move |p: &Path| {
                calls_clone.fetch_add(1, Ordering::SeqCst);
                Ok(make_stub_decoded(p))
            }),
        );

        let p1 = PathBuf::from("DSC_0001.NEF");
        let g1 = pool.active_gen();
        pool.submit_high(p1.clone(), g1, 10);
        let out1 = rx.recv_timeout(Duration::from_secs(2)).expect("first decode");
        assert_eq!(out1.tag, 10);
        assert!(!out1.from_cpu_lru);
        assert!(out1.result.is_ok());
        assert_eq!(decode_calls.load(Ordering::SeqCst), 1);

        // Second request for the same path hits Tier 2 CPU LRU with 0 extra decodes.
        let g2 = pool.bump_active_gen();
        pool.submit_high(p1.clone(), g2, 11);
        let out2 = rx.recv_timeout(Duration::from_secs(2)).expect("lru hit");
        assert_eq!(out2.tag, 11);
        assert!(out2.from_cpu_lru);
        assert_eq!(decode_calls.load(Ordering::SeqCst), 1);
    }

    #[test]
    fn decode_pool_cancels_stale_high_and_caps_low_concurrency() {
        let active_low = Arc::new(AtomicUsize::new(0));
        let peak_low = Arc::new(AtomicUsize::new(0));
        let active_low_c = Arc::clone(&active_low);
        let peak_low_c = Arc::clone(&peak_low);
        let (tx, rx) = mpsc::channel();

        let pool = DecodePool::with_decoder(
            2, // max_low_concurrency == 1
            4,
            tx,
            Arc::new(|| {}),
            Arc::new(move |p: &Path| {
                let is_low = p.to_string_lossy().starts_with("low_");
                if is_low {
                    let cur = active_low_c.fetch_add(1, Ordering::SeqCst) + 1;
                    peak_low_c.fetch_max(cur, Ordering::SeqCst);
                    thread::sleep(Duration::from_millis(25));
                    active_low_c.fetch_sub(1, Ordering::SeqCst);
                }
                Ok(make_stub_decoded(p))
            }),
        );

        let pg = pool.prefetch_gen();
        assert!(pool.submit_low(PathBuf::from("low_1.NEF"), pg, 1));
        assert!(pool.submit_low(PathBuf::from("low_2.NEF"), pg, 2));

        // Submit High while Low is running — reserved High thread must finish immediately!
        let ag = pool.bump_active_gen();
        pool.submit_high(PathBuf::from("high_active.NEF"), ag, 99);

        let mut got_high = false;
        let mut received = 0;
        let deadline = Instant::now() + Duration::from_secs(2);
        while received < 3 && Instant::now() < deadline {
            if let Ok(out) = rx.recv_timeout(Duration::from_millis(200)) {
                if out.tag == 99 {
                    got_high = true;
                }
                received += 1;
            }
        }
        assert!(got_high);
        assert!(
            peak_low.load(Ordering::SeqCst) <= pool.max_low_concurrency(),
            "peak_low={} exceeded cap={}",
            peak_low.load(Ordering::SeqCst),
            pool.max_low_concurrency()
        );
    }

    #[test]
    fn default_cpu_lru_capacity_matches_device_types() {
        assert_eq!(default_cpu_lru_capacity(wgpu::DeviceType::DiscreteGpu), 4);
        assert_eq!(default_cpu_lru_capacity(wgpu::DeviceType::IntegratedGpu), 4);
    }

    #[test]
    fn cancel_and_remove_paths_purges_queues_and_cpu_lru() {
        let (tx, rx) = mpsc::channel();
        let (started_tx, started_rx) = mpsc::channel();
        let gate = Arc::new((Mutex::new(false), Condvar::new()));
        let gate_c = Arc::clone(&gate);
        let cancelled_calls = Arc::new(AtomicUsize::new(0));
        let cancelled_calls_c = Arc::clone(&cancelled_calls);

        let pool = DecodePool::with_decoder(
            2,
            4,
            tx,
            Arc::new(|| {}),
            Arc::new(move |p: &Path| {
                let name = p.file_name().and_then(|s| s.to_str()).unwrap_or("");
                if name.starts_with("hold_") {
                    let _ = started_tx.send(()); // Ignore if test already dropped receiver.
                    let (lk, cv) = &*gate_c;
                    let mut open = lk.lock().unwrap();
                    while !*open {
                        open = cv.wait(open).unwrap();
                    }
                } else if name.starts_with("cancel_") {
                    cancelled_calls_c.fetch_add(1, Ordering::SeqCst);
                }
                Ok(make_stub_decoded(p))
            }),
        );

        let cached_path = PathBuf::from("cached.NEF");
        let ag = pool.active_gen();
        pool.submit_high(cached_path.clone(), ag, 1);
        let out = rx.recv_timeout(Duration::from_secs(2)).expect("cached decode");
        assert_eq!(out.tag, 1);
        assert!(pool.has_cached_cpu(&cached_path));

        // Occupy both worker threads with High jobs held at the gate.
        pool.submit_high(PathBuf::from("hold_1.NEF"), ag, 2);
        pool.submit_high(PathBuf::from("hold_2.NEF"), ag, 3);
        started_rx
            .recv_timeout(Duration::from_secs(2))
            .expect("first hold started");
        started_rx
            .recv_timeout(Duration::from_secs(2))
            .expect("second hold started");

        // Enqueue target paths into High and Low queues while workers are busy.
        let target_high = PathBuf::from("cancel_high.NEF");
        let target_low = PathBuf::from("cancel_low.NEF");
        let keep_q = PathBuf::from("keep_me.NEF");
        pool.submit_high(target_high.clone(), ag, 4);
        let pg = pool.prefetch_gen();
        assert!(pool.submit_low(target_low.clone(), pg, 5));
        assert!(pool.submit_low(keep_q.clone(), pg, 6));

        let mut remove_set = HashSet::new();
        remove_set.insert(cached_path.clone());
        remove_set.insert(target_high);
        remove_set.insert(target_low);
        pool.cancel_and_remove_paths(&remove_set);

        assert!(!pool.has_cached_cpu(&cached_path));

        // Release workers and wait for remaining queued jobs to finish.
        {
            let (lk, cv) = &*gate;
            let mut open = lk.lock().unwrap();
            *open = true;
            cv.notify_all();
        }

        let mut saw_keep = false;
        let deadline = Instant::now() + Duration::from_secs(2);
        while Instant::now() < deadline {
            if let Ok(item) = rx.recv_timeout(Duration::from_millis(100)) {
                if item.path == keep_q {
                    saw_keep = true;
                    break;
                }
            }
        }
        assert!(saw_keep);
        assert_eq!(cancelled_calls.load(Ordering::SeqCst), 0);
    }

    #[test]
    fn wait_until_paths_idle_waits_for_high_in_flight_and_respects_timeout() {
        let (tx, _rx) = mpsc::channel();
        let (started_tx, started_rx) = mpsc::channel();
        let gate = Arc::new((Mutex::new(false), Condvar::new()));
        let gate_c = Arc::clone(&gate);

        let pool = DecodePool::with_decoder(
            2,
            2,
            tx,
            Arc::new(|| {}),
            Arc::new(move |p: &Path| {
                let _ = started_tx.send(()); // Ignore if test finished.
                let (lk, cv) = &*gate_c;
                let mut open = lk.lock().unwrap();
                while !*open {
                    open = cv.wait(open).unwrap();
                }
                Ok(make_stub_decoded(p))
            }),
        );

        let target = PathBuf::from("in_flight_high.NEF");
        let mut target_set = HashSet::new();
        target_set.insert(target.clone());

        let ag = pool.active_gen();
        pool.submit_high(target, ag, 1);
        started_rx
            .recv_timeout(Duration::from_secs(2))
            .expect("worker entered decoder");

        // While High job is active, short timeout must return false.
        assert!(!pool.wait_until_paths_idle(&target_set, Duration::from_millis(15)));

        // Spawn a releaser thread to verify wait_until_paths_idle wakes on High finish.
        let gate_rel = Arc::clone(&gate);
        thread::spawn(move || {
            thread::sleep(Duration::from_millis(25));
            let (lk, cv) = &*gate_rel;
            let mut open = lk.lock().unwrap();
            *open = true;
            cv.notify_all();
        });

        assert!(pool.wait_until_paths_idle(&target_set, Duration::from_secs(2)));
    }

    fn make_stub_decoded_with_len(path: &Path, pixel_len: usize) -> DecodedRawData {
        let mut stub = make_stub_decoded(path);
        stub.pixels = Arc::new(vec![1008u16; pixel_len]);
        stub
    }

    #[test]
    fn cpu_lru_byte_budget_multi_evicts_and_tracks_total_bytes() {
        // 4 entries max, 100 bytes max (each u16 = 2 bytes).
        let mut lru = DecodedRawLru::new_with_budget(4, 100);
        assert_eq!(lru.total_bytes(), 0);

        let a = PathBuf::from("a.NEF");
        let b = PathBuf::from("b.NEF");
        let c = PathBuf::from("c.NEF");
        let d = PathBuf::from("d.NEF");

        // a = 30 bytes, b = 30 bytes, c = 30 bytes -> total 90 bytes
        lru.insert(a.clone(), Arc::new(make_stub_decoded_with_len(&a, 15)));
        lru.pin(Some(a.clone()));
        lru.insert(b.clone(), Arc::new(make_stub_decoded_with_len(&b, 15)));
        lru.insert(c.clone(), Arc::new(make_stub_decoded_with_len(&c, 15)));
        assert_eq!(lru.total_bytes(), 90);
        assert_eq!(lru.len(), 3);

        // Insert d = 60 bytes -> 90 + 60 = 150 > 100, must evict both unpinned b and c while keeping pinned a!
        lru.insert(d.clone(), Arc::new(make_stub_decoded_with_len(&d, 30)));
        assert!(lru.contains(&a));
        assert!(!lru.contains(&b));
        assert!(!lru.contains(&c));
        assert!(lru.contains(&d));
        assert_eq!(lru.total_bytes(), 90); // 30 + 60
        assert_eq!(lru.len(), 2);

        // Replace d with 40 bytes -> total_bytes updates to 30 + 40 = 70
        lru.insert(d.clone(), Arc::new(make_stub_decoded_with_len(&d, 20)));
        assert_eq!(lru.total_bytes(), 70);

        // Remove d -> total_bytes updates to 30
        lru.remove(&d);
        assert!(!lru.contains(&d));
        assert_eq!(lru.total_bytes(), 30);

        // Clear resets total_bytes to 0
        lru.clear();
        assert!(lru.is_empty());
        assert_eq!(lru.total_bytes(), 0);
    }

    #[test]
    fn decode_pool_remove_cached_cpu_frees_entry_and_bytes() {
        let (tx, rx) = mpsc::channel();
        let pool = DecodePool::with_decoder(
            2,
            4,
            tx,
            Arc::new(|| {}),
            Arc::new(|p: &Path| Ok(make_stub_decoded_with_len(p, 64))),
        );

        let p1 = PathBuf::from("dedup_1.NEF");
        let ag = pool.active_gen();
        pool.submit_high(p1.clone(), ag, 1);
        let out = rx.recv_timeout(Duration::from_secs(2)).expect("decode");
        assert!(out.result.is_ok());
        assert!(pool.has_cached_cpu(&p1));
        assert_eq!(pool.cpu_lru_bytes(), 128);

        pool.remove_cached_cpu(&p1);
        assert!(!pool.has_cached_cpu(&p1));
        assert_eq!(pool.cpu_lru_bytes(), 0);
    }
}
