//! Single-photo focus measurement (`focus_map` v1) CPU reference pipeline.

use std::collections::{BTreeMap, BTreeSet, VecDeque};
use std::path::Path;

use rayon::prelude::*;

use crate::sharpness::{BayerSample, CellRect};
use crate::synth::Pcg32;

/// Rayleigh 25th-percentile divisor: sqrt(-2 * ln(1 - 0.25)) = 0.7585276138...
pub const RAYLEIGH_P25_DIVISOR: f64 = 0.758_527_613_847_755;

/// Gaussian support truncation radius in sigmas (3 * sigma).
pub const GAUSSIAN_TRUNCATION_SIGMA: f64 = 3.0;

/// Step 4 G1/G2 equalization threshold multiplier: |eps| > 3 * SE(eps).
pub const MISMATCH_EQUALIZE_SE_MULT: f64 = 3.0;

/// Step 12 multi-file tie-group threshold multiplier: |Delta lnR| < 3 * SE_comb.
pub const TIE_GROUP_SE_MULT: f64 = 3.0;

/// Minimum variance floor factor for covariance-adjusted SE(lnR): 0.25 * (rel_k^2 + rel_{k+1}^2).
pub const SE_LNR_COV_FLOOR_FACTOR: f64 = 0.25;

/// Minimum number of AF cells with `n_r > 0` required for leave-one-cell-out jackknife.
pub const JACKKNIFE_MIN_CELLS: usize = 4;

/// Default cross-photo magnification/scale uncertainty `sigma_scale` for v1.1 group ranking.
pub const DEFAULT_SIGMA_SCALE: f64 = 0.07;

/// Precision gate threshold on per-cell `se_lnr_cov` for frame map and `af_p75_lnR`.
pub const FRAME_IN_FOCUS_SE_MAX: f64 = 0.08;

/// Fallback precision gate threshold on per-cell `se_lnr_cov` when too few cells pass `FRAME_IN_FOCUS_SE_MAX`.
pub const FRAME_IN_FOCUS_SE_FALLBACK: f64 = 0.15;

/// AF clipped-pixel fraction threshold above which `af_clipped_warn` is flagged.
pub const AF_CLIPPED_WARN_FRAC: f64 = 0.02;

/// Derivative order used for multi-band energy computation.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Order {
    /// Second-derivative bands: quincunx diagonal Laplacian (B0) and LoG (B1, B2).
    L,
    /// First-derivative bands: diagonal gradient (B0) and Gaussian gradient (B1, B2).
    G,
}

impl Order {
    pub const ALL: [Order; 2] = [Order::L, Order::G];

    #[inline]
    pub fn idx(self) -> usize {
        match self {
            Order::L => 0,
            Order::G => 1,
        }
    }

    #[inline]
    pub fn other(self) -> Self {
        match self {
            Order::L => Order::G,
            Order::G => Order::L,
        }
    }

    #[inline]
    pub fn label(self) -> &'static str {
        match self {
            Order::L => "L",
            Order::G => "G",
        }
    }
}

/// Positions `(dx, dy)` in `{0, 1} x {0, 1}` of the 2x2 Bayer cell channels.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct BayerLayout {
    pub r: (usize, usize),
    pub g1: (usize, usize),
    pub g2: (usize, usize),
    pub b: (usize, usize),
}

impl BayerLayout {
    /// Standard RGGB layout: R=(0,0), G1=(1,0), G2=(0,1), B=(1,1).
    pub const fn rggb() -> Self {
        Self {
            r: (0, 0),
            g1: (1, 0),
            g2: (0, 1),
            b: (1, 1),
        }
    }

    /// Validate that positions are distinct inside 2x2 and G1/G2 lie on a diagonal.
    pub fn validate(&self) -> Result<(), String> {
        let positions = [self.r, self.g1, self.g2, self.b];
        for (i, &(dx, dy)) in positions.iter().enumerate() {
            if dx >= 2 || dy >= 2 {
                return Err(format!(
                    "Invalid Bayer offset ({dx}, {dy}): expected coordinates in 0..2"
                ));
            }
            for (j, &(ox, oy)) in positions.iter().enumerate() {
                if i != j && dx == ox && dy == oy {
                    return Err(format!("Duplicate Bayer offset ({dx}, {dy}) in layout"));
                }
            }
        }
        if self.g1.0 == self.g2.0 || self.g1.1 == self.g2.1 {
            return Err(format!(
                "Non-diagonal green positions {:?} and {:?}: expected Bayer diagonal greens",
                self.g1, self.g2
            ));
        }
        Ok(())
    }
}

/// Tunable parameters for `focus_map` v1.
#[derive(Debug, Clone, Copy)]
pub struct FocusParams {
    /// Noise tile side length in 2x2 Bayer cells (64 => 128x128 sensor px).
    pub tile_cells: usize,
    /// Analysis cell side length in half-res pixels (32 => 64x64 sensor px).
    pub cell_size_half_res: usize,
    /// Pre-noise-fit clip margin in DN below white level.
    pub pre_fit_clip_margin: f64,
    /// Post-noise-fit clip margin multiplier (margin = sigma_mult * sqrt(a*(white-black)+b)).
    pub clip_margin_sigma: f64,
    /// Gaussian smoothing sigma (half-res px) for Band 1.
    pub b1_sigma: f64,
    /// Gaussian smoothing sigma (half-res px) for Band 2 (largest band).
    pub b2_sigma: f64,
    /// Clip dilation radius on half-res grid (ceil(3 * b2_sigma) = 6).
    pub r_max: usize,
    /// Gaussian smoothing sigma (half-res px) for gate coarse gradient E_c.
    pub gate_sigma: f64,
    /// Edge-gate threshold multiplier k: E_c > k * s_analytic.
    pub gate_k: f64,
    /// Minimum number of 8-connected clumps touching a cell to be textured.
    pub gate_n_min: u32,
    /// Dilation radius (half-res px) around edge pixels forming region R.
    pub gate_dilate_r: usize,
    /// Force G1/G2 equalization regardless of |eps| / SE(eps).
    pub force_equalize: bool,
    /// Default derivative order reported in main columns.
    pub default_order: Order,
    /// Number of Monte Carlo noise images for c_k and n_k calibration.
    pub mc_images: usize,
    /// Half-res side length of Monte Carlo noise images (512 => 512x512).
    pub mc_size: usize,
    /// Significance threshold for z-scores (z >= 3.0).
    pub z_thresh: f64,
    /// Minimum valid cells required to select frame band pair k_f.
    pub frame_min_valid_cells: usize,
    /// Whether per-image steps may use internal rayon parallelism.
    pub parallel_inner: bool,
    /// Fixed noise model `(a, b)`; skips the noise fit (SE = 0, eps = 0, not equalized).
    /// For tests and diagnostics only.
    pub noise_override: Option<(f64, f64)>,
    /// Low-SNR threshold on AF coarse-band `z_{k+1}` (`0.0` = not set).
    pub z_low: f64,
}

impl Default for FocusParams {
    fn default() -> Self {
        let b2_sigma = 2.0;
        Self {
            tile_cells: 64,
            cell_size_half_res: 32,
            pre_fit_clip_margin: 64.0,
            clip_margin_sigma: 3.0,
            b1_sigma: 1.0,
            b2_sigma,
            r_max: (GAUSSIAN_TRUNCATION_SIGMA * b2_sigma).ceil() as usize,
            gate_sigma: 2.0,
            gate_k: 5.5,
            gate_n_min: 2,
            gate_dilate_r: 3,
            force_equalize: false,
            default_order: Order::L,
            mc_images: 20,
            mc_size: 512,
            z_thresh: 3.0,
            frame_min_valid_cells: 20,
            parallel_inner: true,
            noise_override: None,
            z_low: 0.0,
        }
    }
}

/// Startup Monte Carlo calibration constants (n_k, c_k, rho0_k, s_analytic).
#[derive(Debug, Clone, Copy)]
pub struct ReferenceStats {
    /// Numeric noise gains n_k[order][band] for unit-variance white noise.
    pub n_k: [[f64; 3]; 2],
    /// Analytic noise gains from squared discrete kernel weights.
    pub n_k_analytic: [[f64; 3]; 2],
    /// Cell-sum correlation factors c_k[order][band] from MC noise images.
    pub c_k: [[f64; 3]; 2],
    /// Noise-only adjacent-band cell-sum correlations `rho0_k[order][pair]` for pairs `(0,1)` and `(1,2)`.
    pub rho0_k: [[f64; 2]; 2],
    /// Gate noise scale s_analytic = p25(E_c) / 0.7585 on unit-variance white noise.
    pub s_analytic: f64,
}

/// AF box in AF-image coordinates: center `(cx, cy)` and size `(w, h)`.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct AfBox {
    pub cx: f64,
    pub cy: f64,
    pub w: f64,
    pub h: f64,
}

/// Crop rectangle `(x, y, w, h)` in sensor coordinates.
pub type CropRect = (usize, usize, usize, usize);

/// AF box input in AF-image coordinates.
pub type AfBoxInput = AfBox;

/// Per-cell (`32x32` half-res) Order G accumulators exported from GPU reduction.
///
/// On the GPU path, `clumps` and `textured` intentionally approximate 8-connected edge
/// clumps using per-cell `edge_px` rather than performing a 45 MB flag readback plus an
/// 11.4M-pixel CPU BFS, because `textured` is purely informational and does not affect
/// `lnR`, `SE`, `in_focus`, `af_p75_lnR`, or ranking.
#[derive(Debug, Clone, Copy, Default)]
pub struct GpuCellAccum {
    pub n_r: u32,
    pub clip_px: u32,
    /// Per-cell edge pixel count used to approximate 8-connected `clumps` on the GPU path.
    pub edge_px: u32,
    pub s_g_b0: f64,
    pub s_g_half: f64,
    pub s_e: [f64; 3],
    pub raw_var: [f64; 3],
}

/// Noise model fit strategy used for an image.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum NoiseFitKind {
    Flat,
    Envelope,
    /// Fixed `(a, b)` from `FocusParams::noise_override` (tests and diagnostics only).
    Override,
}

impl NoiseFitKind {
    pub fn label(self) -> &'static str {
        match self {
            NoiseFitKind::Flat => "flat",
            NoiseFitKind::Envelope => "envelope",
            NoiseFitKind::Override => "override",
        }
    }
}

/// Fitted linear shot+read noise model `v = a * mu + b` in DN units.
#[derive(Debug, Clone, Copy)]
pub struct NoiseFitResult {
    pub kind: NoiseFitKind,
    pub a: f64,
    pub b: f64,
    pub se_a: f64,
    pub se_b: f64,
    pub b_clamped_zero: bool,
    pub unconstrained_b_z: Option<f64>,
    pub n_tiles: usize,
    pub n_bins: usize,
}

/// G1/G2 gain mismatch estimation and equalization status.
#[derive(Debug, Clone, Copy)]
pub struct MismatchResult {
    pub eps: f64,
    pub se_eps: f64,
    pub equalized: bool,
}

/// Gate noise-model verification diagnostics.
#[derive(Debug, Clone, Copy)]
pub struct GateResult {
    pub s_emp: Option<f64>,
    pub s_analytic: f64,
    pub s_ratio: Option<f64>,
    pub noise_model_suspect: bool,
}

/// Band energy / signal statistics inside a cell or region.
#[derive(Debug, Clone, Copy, Default)]
pub struct BandCellStats {
    pub s_e: f64,
    pub p: f64,
    pub var_sum: f64,
    pub se: f64,
    pub z: f64,
}

/// Detection state for a band pair `(k, k+1)` in a cell or region.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum RegionState {
    NoTexture,
    NotDetected,
    Detected,
}

impl RegionState {
    pub fn label(self) -> &'static str {
        match self {
            RegionState::NoTexture => "no texture",
            RegionState::NotDetected => "not detected",
            RegionState::Detected => "value",
        }
    }
}

/// Ratio statistics for pair `(k, k+1)`.
#[derive(Debug, Clone, Copy)]
pub struct RatioStats {
    pub valid: bool,
    pub detected: bool,
    pub ln_r: Option<f64>,
    pub se: Option<f64>,
    pub se_lnr_cov: Option<f64>,
    pub se_lnr_indep: Option<f64>,
    pub se_cov_clamped: bool,
}

impl Default for RatioStats {
    fn default() -> Self {
        Self {
            valid: false,
            detected: false,
            ln_r: None,
            se: None,
            se_lnr_cov: None,
            se_lnr_indep: None,
            se_cov_clamped: false,
        }
    }
}

/// Per-cell (32x32 half-res px = 64x64 sensor px) summary.
#[derive(Debug, Clone)]
pub struct CellData {
    pub cx: usize,
    pub cy: usize,
    /// Top-left sensor x coordinate.
    pub x0: usize,
    /// Top-left sensor y coordinate.
    pub y0: usize,
    /// Half-res width of this cell (<= 32).
    pub w_hr: usize,
    /// Half-res height of this cell (<= 32).
    pub h_hr: usize,
    pub textured: bool,
    pub clumps: u32,
    pub clip_px: usize,
    pub n_r: usize,
    pub s_g: f64,
    pub bands: [[BandCellStats; 3]; 2],
    pub ratios: [[RatioStats; 2]; 2],
}

/// Per-region aggregated focus metrics (Step 9).
#[derive(Debug, Clone, Copy)]
pub struct RegionSummary {
    pub pair: Option<usize>,
    pub state: RegionState,
    pub ln_r: Option<f64>,
    pub se: Option<f64>,
    pub se_lnr_cov: Option<f64>,
    pub se_lnr_indep: Option<f64>,
    pub se_cov_clamped: bool,
    pub z_k: Option<f64>,
    pub z_k1: Option<f64>,
    pub textured_cells: usize,
    pub clipped_frac: f64,
    pub n_r: usize,
    pub s_g: f64,
}

impl RegionSummary {
    /// Construct a `NoTexture` summary with zeroed counts.
    pub fn no_texture() -> Self {
        Self {
            pair: None,
            state: RegionState::NoTexture,
            ln_r: None,
            se: None,
            se_lnr_cov: None,
            se_lnr_indep: None,
            se_cov_clamped: false,
            z_k: None,
            z_k1: None,
            textured_cells: 0,
            clipped_frac: 0.0,
            n_r: 0,
            s_g: 0.0,
        }
    }

    /// True when the coarse band of the pair is significant (`z_{k+1} >= z_thresh`).
    #[inline]
    pub fn is_valid(&self) -> bool {
        self.state != RegionState::NoTexture
    }

    /// True when both coarse and fine bands are significant (`state == RegionState::Detected`).
    #[inline]
    pub fn is_detected(&self) -> bool {
        self.state == RegionState::Detected
    }
}

/// AF region summary (Step 10) for one derivative order.
#[derive(Debug, Clone, Copy)]
pub struct AfSummary {
    pub aggregate: RegionSummary,
    pub p75_ln_r: Option<f64>,
    pub p75_state: RegionState,
    pub detected_frac: f64,
    pub n_valid_cells: usize,
    pub af_cell_rect: Option<CellRect>,
    /// Leave-one-cell-out jackknife standard error `sigma_jk` across AF cells with `n_r > 0`.
    pub sigma_jk: Option<f64>,
    /// True when AF jackknife could not be computed (`< 4` cells with `n_r > 0` or invalid LOO ratio).
    pub jk_insufficient: bool,
    /// Total single-photo SE: `sqrt(se_lnr_cov^2 + sigma_jk^2)`.
    pub se_tot_photo: Option<f64>,
    /// Mean black-subtracted `H_lin` (DN) over AF `R` pixels.
    pub mean_level_dn: Option<f64>,
    /// Coarse-band `z_{k+1}` of the selected AF pair.
    pub z_k1: Option<f64>,
    /// True when `z_low > 0.0` and `z_{k+1} < z_low`.
    pub low_snr: bool,
    /// True when AF clipped fraction exceeds `AF_CLIPPED_WARN_FRAC` (`0.02`).
    pub af_clipped_warn: bool,
}

/// Frame map summary (Step 11) for one derivative order.
#[derive(Debug, Clone)]
pub struct FrameMapSummary {
    pub frame_pair: Option<usize>,
    pub peak_ln_r: Option<f64>,
    pub se_peak: Option<f64>,
    pub in_focus_cells: usize,
    /// Bounding box `(x0, y0, w, h)` in sensor px.
    pub in_focus_bbox: Option<(usize, usize, usize, usize)>,
    /// Centroid `(cx, cy)` in sensor px.
    pub in_focus_centroid: Option<(f64, f64)>,
    pub af_overlap: bool,
    pub cell_in_focus: Vec<bool>,
    pub cell_frame_ln_r: Vec<Option<f64>>,
    pub cell_frame_se: Vec<Option<f64>>,
    pub cell_frame_state: Vec<RegionState>,
}

/// Complete single-photo analysis output.
#[derive(Debug, Clone)]
pub struct FocusAnalysis {
    pub width: usize,
    pub height: usize,
    pub half_w: usize,
    pub half_h: usize,
    pub grid_w: usize,
    pub grid_h: usize,
    pub z_thresh: f64,
    pub rho0_k: [[f64; 2]; 2],
    pub noise_fit: NoiseFitResult,
    pub mismatch: MismatchResult,
    pub gate: GateResult,
    pub cells: Vec<CellData>,
    pub af: [AfSummary; 2],
    pub frame: [FrameMapSummary; 2],
}

/// Multi-file comparison entry for one file (Step 12).
#[derive(Debug, Clone, Copy)]
pub struct FileComparisonEntry {
    pub af_ln_r: Option<f64>,
    pub af_se: Option<f64>,
    pub af_p75_ln_r: Option<f64>,
    pub state: RegionState,
    pub rank: Option<usize>,
    pub tie_group: Option<usize>,
}

/// Multi-file comparison result across all valid files (Step 12).
#[derive(Debug, Clone)]
pub struct MultiFileComparison {
    pub common_pair: Option<usize>,
    pub entries: Vec<Option<FileComparisonEntry>>,
}

/// Parsed row from a `--groups <tsv>` file (keyed by file basename).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct GroupFileEntry {
    pub file: String,
    pub fnumber: String,
    pub eye: bool,
}

/// Reason a photo was not ranked in group comparison.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum RankReason {
    NoGroupsFile,
    NotInGroupsFile,
    NotEye,
    JkInsufficient,
    SingleInGroup,
    NoCommonPair,
    AnalysisError,
}

impl RankReason {
    pub fn label(self) -> &'static str {
        match self {
            RankReason::NoGroupsFile => "no groups file",
            RankReason::NotInGroupsFile => "not in groups file",
            RankReason::NotEye => "not eye",
            RankReason::JkInsufficient => "jk_insufficient",
            RankReason::SingleInGroup => "single in f-number group",
            RankReason::NoCommonPair => "no common pair",
            RankReason::AnalysisError => "analysis error",
        }
    }
}

/// Group-ranking result for a single input photo.
#[derive(Debug, Clone)]
pub struct GroupFileResult {
    pub group: Option<String>,
    pub common_pair: Option<usize>,
    pub state: RegionState,
    pub common_ln_r: Option<f64>,
    pub common_se_indep: Option<f64>,
    pub common_se_cov: Option<f64>,
    pub common_sigma_jk: Option<f64>,
    pub common_se_tot: Option<f64>,
    pub common_p75_ln_r: Option<f64>,
    pub rank: Option<usize>,
    pub tie_group: Option<usize>,
    pub grp_tie_label: Option<String>,
    pub rank_reason: Option<RankReason>,
}

impl GroupFileResult {
    fn unranked(group: Option<String>, reason: RankReason) -> Self {
        Self {
            group,
            common_pair: None,
            state: RegionState::NoTexture,
            common_ln_r: None,
            common_se_indep: None,
            common_se_cov: None,
            common_sigma_jk: None,
            common_se_tot: None,
            common_p75_ln_r: None,
            rank: None,
            tie_group: None,
            grp_tie_label: None,
            rank_reason: Some(reason),
        }
    }
}

/// Pairwise comparison row within a ranked FNumber group (`pairs.tsv`).
#[derive(Debug, Clone)]
pub struct PairwiseComparisonRow {
    pub group: String,
    pub file_i: String,
    pub file_j: String,
    pub ln_r_i: Option<f64>,
    pub ln_r_j: Option<f64>,
    pub dln_r: Option<f64>,
    pub se_tot_pair: Option<f64>,
    pub label: String,
}

/// Complete v1.1 group-ranking output across all input files.
#[derive(Debug, Clone)]
pub struct GroupRankingResult {
    pub files: Vec<GroupFileResult>,
    pub pairs: Vec<PairwiseComparisonRow>,
}

/// Intermediate per-pixel gate & clip buffers for fast `(k, n_min)` threshold sweeps (T2).
#[derive(Debug, Clone)]
pub struct GateSweepData {
    pub half_w: usize,
    pub half_h: usize,
    pub grid_w: usize,
    pub grid_h: usize,
    pub e_c: Vec<f64>,
    pub dilated_clip: Vec<bool>,
    pub s_analytic: f64,
}

#[inline]
fn quantile_sorted(sorted: &[f64], q: f64) -> f64 {
    if sorted.is_empty() {
        return 0.0;
    }
    if sorted.len() == 1 {
        return sorted[0];
    }
    let idx = q.clamp(0.0, 1.0) * (sorted.len() - 1) as f64;
    let lo = idx.floor() as usize;
    let hi = idx.ceil() as usize;
    let frac = idx - lo as f64;
    sorted[lo] * (1.0 - frac) + sorted[hi] * frac
}

/// Normalized 1D Gaussian kernel of radius `ceil(3 * sigma)`.
pub fn gaussian_kernel_f64(sigma: f64) -> (Vec<f64>, usize) {
    let radius = (GAUSSIAN_TRUNCATION_SIGMA * sigma).ceil().max(1.0) as usize;
    let len = 2 * radius + 1;
    let mut k = vec![0.0_f64; len];
    // g[d] = exp(-d^2 / (2 * sigma^2)), normalized to unit sum.
    let inv_2s2 = 0.5 / (sigma * sigma);
    let mut sum = 0.0_f64;
    for (i, slot) in k.iter_mut().enumerate() {
        let d = i as f64 - radius as f64;
        let v = (-d * d * inv_2s2).exp();
        *slot = v;
        sum += v;
    }
    let inv_sum = 1.0 / sum;
    for v in &mut k {
        *v *= inv_sum;
    }
    (k, radius)
}

/// Separable 1D kernels `(g, g_dd, radius)` for LoG `G_xx + G_yy`.
pub fn log_kernels_f64(sigma: f64) -> (Vec<f64>, Vec<f64>, usize) {
    let (g, radius) = gaussian_kernel_f64(sigma);
    let s2 = sigma * sigma;
    let s4 = s2 * s2;
    let mut g_dd = vec![0.0_f64; g.len()];
    let mut sum = 0.0_f64;
    for (i, &gi) in g.iter().enumerate() {
        let d = i as f64 - radius as f64;
        // g_dd[d] = ((d^2 - sigma^2) / sigma^4) * g[d], zero-meaned for flat-field exactness.
        let val = ((d * d - s2) / s4) * gi;
        g_dd[i] = val;
        sum += val;
    }
    let mean = sum / g_dd.len() as f64;
    for v in &mut g_dd {
        *v -= mean;
    }
    (g, g_dd, radius)
}

/// Separable 1D kernels `(g, g_d, radius)` for Gaussian first derivative `dG/dx`.
pub fn grad_kernels_f64(sigma: f64) -> (Vec<f64>, Vec<f64>, usize) {
    let (g, radius) = gaussian_kernel_f64(sigma);
    let s2 = sigma * sigma;
    let mut g_d = vec![0.0_f64; g.len()];
    let mut sum = 0.0_f64;
    for (i, &gi) in g.iter().enumerate() {
        let d = i as f64 - radius as f64;
        // g_d[d] = (-d / sigma^2) * g[d], zero-meaned for flat-field exactness.
        let val = (-d / s2) * gi;
        g_d[i] = val;
        sum += val;
    }
    let mean = sum / g_d.len() as f64;
    for v in &mut g_d {
        *v -= mean;
    }
    (g, g_d, radius)
}

/// Analytic noise gain (sum of squared 2D kernel weights) for each linear band kernel.
pub fn analytic_noise_gains(b1_sigma: f64, b2_sigma: f64) -> [[f64; 3]; 2] {
    // Order L, B0: (4g - (tl+tr+bl+br))/4 -> 1^2 + 4*(1/4)^2 = 1.25.
    let n_l0 = 1.25_f64;
    // Order G, B0: 0.5 * ((g(x+1,y+1)-g)^2 + (g(x+1,y-1)-g)^2) -> 0.5*(2 + 2) = 2.0.
    let n_g0 = 2.0_f64;

    let log_gain = |sigma: f64| -> f64 {
        let (g, g_dd, _) = log_kernels_f64(sigma);
        let len = g.len();
        let mut sum_sq = 0.0_f64;
        for dy in 0..len {
            for dx in 0..len {
                let w = g_dd[dx] * g[dy] + g[dx] * g_dd[dy];
                sum_sq += w * w;
            }
        }
        sum_sq
    };

    let grad_gain = |sigma: f64| -> f64 {
        let (g, g_d, _) = grad_kernels_f64(sigma);
        let sum_g2: f64 = g.iter().map(|v| v * v).sum();
        let sum_gd2: f64 = g_d.iter().map(|v| v * v).sum();
        // E[gx^2 + gy^2] = 2 * sum(g_d^2) * sum(g^2).
        2.0 * sum_gd2 * sum_g2
    };

    [
        [n_l0, log_gain(b1_sigma), log_gain(b2_sigma)],
        [n_g0, grad_gain(b1_sigma), grad_gain(b2_sigma)],
    ]
}

fn convolve_x(src: &[f64], w: usize, h: usize, kernel: &[f64], radius: usize, parallel: bool) -> Vec<f64> {
    let mut dst = vec![0.0_f64; w * h];
    let r = radius as isize;
    let max_x = (w - 1) as isize;

    let row_fn = |(y, out_row): (usize, &mut [f64])| {
        let in_row = &src[y * w..(y + 1) * w];
        for (x, out) in out_row.iter_mut().enumerate() {
            let xi = x as isize;
            let mut acc = 0.0_f64;
            for (ki, &kv) in kernel.iter().enumerate() {
                let sx = (xi + ki as isize - r).clamp(0, max_x) as usize;
                acc += kv * in_row[sx];
            }
            *out = acc;
        }
    };

    if parallel {
        dst.par_chunks_exact_mut(w).enumerate().for_each(row_fn);
    } else {
        dst.chunks_exact_mut(w).enumerate().for_each(row_fn);
    }
    dst
}

fn convolve_y(src: &[f64], w: usize, h: usize, kernel: &[f64], radius: usize, parallel: bool) -> Vec<f64> {
    let mut dst = vec![0.0_f64; w * h];
    let r = radius as isize;
    let max_y = (h - 1) as isize;

    let row_fn = |(y, out_row): (usize, &mut [f64])| {
        let yi = y as isize;
        for (ki, &kv) in kernel.iter().enumerate() {
            let sy = (yi + ki as isize - r).clamp(0, max_y) as usize;
            let in_row = &src[sy * w..(sy + 1) * w];
            for x in 0..w {
                out_row[x] += kv * in_row[x];
            }
        }
    };

    if parallel {
        dst.par_chunks_exact_mut(w).enumerate().for_each(row_fn);
    } else {
        dst.chunks_exact_mut(w).enumerate().for_each(row_fn);
    }
    dst
}

/// Square Chebyshev dilation of `mask` by `radius` on a `w x h` grid (separable O(w*h)).
pub fn dilate_mask(mask: &[bool], w: usize, h: usize, radius: usize) -> Vec<bool> {
    if radius == 0 || w == 0 || h == 0 {
        return mask.to_vec();
    }
    let mut horiz = vec![false; w * h];
    for y in 0..h {
        let row = &mask[y * w..(y + 1) * w];
        let out = &mut horiz[y * w..(y + 1) * w];
        let mut count = 0usize;
        let init_end = radius.min(w - 1);
        for &v in &row[..=init_end] {
            if v {
                count += 1;
            }
        }
        for x in 0..w {
            out[x] = count > 0;
            let add_x = x + radius + 1;
            if add_x < w && row[add_x] {
                count += 1;
            }
            if x >= radius && row[x - radius] {
                count -= 1;
            }
        }
    }

    let mut out = vec![false; w * h];
    for x in 0..w {
        let mut count = 0usize;
        let init_end = radius.min(h - 1);
        for y in 0..=init_end {
            if horiz[y * w + x] {
                count += 1;
            }
        }
        for y in 0..h {
            out[y * w + x] = count > 0;
            let add_y = y + radius + 1;
            if add_y < h && horiz[add_y * w + x] {
                count += 1;
            }
            if y >= radius && horiz[(y - radius) * w + x] {
                count -= 1;
            }
        }
    }
    out
}

/// Compute `E_c = |grad(G_{sigma2} * H)|` on a half-res plane.
fn compute_coarse_gradient_mag(src: &[f64], w: usize, h: usize, sigma2: f64, parallel: bool) -> Vec<f64> {
    let (k, r) = gaussian_kernel_f64(sigma2);
    let tmp = convolve_x(src, w, h, &k, r, parallel);
    let smooth = convolve_y(&tmp, w, h, &k, r, parallel);

    let mut ec = vec![0.0_f64; w * h];
    let row_fn = |(y, ec_row): (usize, &mut [f64])| {
        let ym = y.saturating_sub(1);
        let yp = (y + 1).min(h - 1);
        let row_m = &smooth[ym * w..(ym + 1) * w];
        let row_c = &smooth[y * w..(y + 1) * w];
        let row_p = &smooth[yp * w..(yp + 1) * w];
        for x in 0..w {
            let xm = x.saturating_sub(1);
            let xp = (x + 1).min(w - 1);
            // Central differences with clamp-to-edge borders.
            let gx = 0.5 * (row_c[xp] - row_c[xm]);
            let gy = 0.5 * (row_p[x] - row_m[x]);
            ec_row[x] = (gx * gx + gy * gy).sqrt();
        }
    };

    if parallel {
        ec.par_chunks_exact_mut(w).enumerate().for_each(row_fn);
    } else {
        ec.chunks_exact_mut(w).enumerate().for_each(row_fn);
    }
    ec
}

/// LoG squared energy `(L_xx + L_yy)^2` on half-res `h_lin`.
fn compute_log_energy(src: &[f64], w: usize, h: usize, sigma: f64, parallel: bool) -> Vec<f64> {
    let (g, g_dd, r) = log_kernels_f64(sigma);
    let tx = convolve_x(src, w, h, &g_dd, r, parallel);
    let lxx = convolve_y(&tx, w, h, &g, r, parallel);
    let ty = convolve_x(src, w, h, &g, r, parallel);
    let lyy = convolve_y(&ty, w, h, &g_dd, r, parallel);

    let mut out = vec![0.0_f64; w * h];
    if parallel {
        out.par_iter_mut()
            .zip(lxx.par_iter().zip(lyy.par_iter()))
            .for_each(|(o, (&xx, &yy))| {
                let s = xx + yy;
                *o = s * s;
            });
    } else {
        for ((o, &xx), &yy) in out.iter_mut().zip(lxx.iter()).zip(lyy.iter()) {
            let s = xx + yy;
            *o = s * s;
        }
    }
    out
}

/// Gaussian-derivative gradient energy `gx^2 + gy^2` on half-res `h_lin`.
fn compute_grad_energy(src: &[f64], w: usize, h: usize, sigma: f64, parallel: bool) -> Vec<f64> {
    let (g, g_d, r) = grad_kernels_f64(sigma);
    let tx = convolve_x(src, w, h, &g_d, r, parallel);
    let gx = convolve_y(&tx, w, h, &g, r, parallel);
    let ty = convolve_x(src, w, h, &g, r, parallel);
    let gy = convolve_y(&ty, w, h, &g_d, r, parallel);

    let mut out = vec![0.0_f64; w * h];
    if parallel {
        out.par_iter_mut()
            .zip(gx.par_iter().zip(gy.par_iter()))
            .for_each(|(o, (&x, &y))| {
                *o = x * x + y * y;
            });
    } else {
        for ((o, &x), &y) in out.iter_mut().zip(gx.iter()).zip(gy.iter()) {
            *o = x * x + y * y;
        }
    }
    out
}

#[inline]
fn reflect_idx(i: isize, len: usize) -> usize {
    if i < 0 {
        1.min(len - 1)
    } else if i >= len as isize {
        len.saturating_sub(2)
    } else {
        i as usize
    }
}

/// Band 0 energy at half-res pixels for `(Order::L, Order::G)` directly from raw Bayer data.
fn compute_b0_energies<T: BayerSample>(
    data: &[T],
    width: usize,
    height: usize,
    layout: BayerLayout,
    black_g1: f64,
    black_g2: f64,
    g2_scale: f64,
    parallel: bool,
) -> (Vec<f64>, Vec<f64>) {
    let half_w = width / 2;
    let half_h = height / 2;
    let (g1x, g1y) = layout.g1;
    let (g2x, g2y) = layout.g2;

    // Access black-subtracted, equalized green sample at `(sx, sy)` (or nearest reflected parity).
    let green_at = |sx: isize, sy: isize| -> f64 {
        let ux = reflect_idx(sx, width);
        let uy = reflect_idx(sy, height);
        let raw = data[uy * width + ux].to_f32() as f64;
        if (ux & 1) == g1x && (uy & 1) == g1y {
            raw - black_g1
        } else {
            (raw - black_g2) * g2_scale
        }
    };

    let site_energies = |sx: usize, sy: usize| -> (f64, f64) {
        let ix = sx as isize;
        let iy = sy as isize;
        let gc = green_at(ix, iy);
        let tl = green_at(ix - 1, iy - 1);
        let tr = green_at(ix + 1, iy - 1);
        let bl = green_at(ix - 1, iy + 1);
        let br = green_at(ix + 1, iy + 1);
        // Order L B0: ((4g - (tl+tr+bl+br))/4)^2
        let lap = (4.0 * gc - (tl + tr + bl + br)) * 0.25;
        let e_l = lap * lap;
        // Order G B0: 0.5 * ((g(x+1,y+1) - g)^2 + (g(x+1,y-1) - g)^2)
        let d1 = br - gc;
        let d2 = tr - gc;
        let e_g = 0.5 * (d1 * d1 + d2 * d2);
        (e_l, e_g)
    };

    let mut e_b0_l = vec![0.0_f64; half_w * half_h];
    let mut e_b0_g = vec![0.0_f64; half_w * half_h];

    let row_fn = |(hy, (row_l, row_g)): (usize, (&mut [f64], &mut [f64]))| {
        let by = hy * 2;
        for hx in 0..half_w {
            let bx = hx * 2;
            let (l1, g1) = site_energies(bx + g1x, by + g1y);
            let (l2, g2) = site_energies(bx + g2x, by + g2y);
            // Half-res pixel energy = mean over its two green sites.
            row_l[hx] = 0.5 * (l1 + l2);
            row_g[hx] = 0.5 * (g1 + g2);
        }
    };

    if parallel {
        e_b0_l
            .par_chunks_exact_mut(half_w)
            .zip(e_b0_g.par_chunks_exact_mut(half_w))
            .enumerate()
            .for_each(row_fn);
    } else {
        e_b0_l
            .chunks_exact_mut(half_w)
            .zip(e_b0_g.chunks_exact_mut(half_w))
            .enumerate()
            .for_each(row_fn);
    }

    (e_b0_l, e_b0_g)
}

/// Compute startup Monte Carlo constants (`n_k`, `c_k`, `s_analytic`) on >= 20 noise images of 512^2.
pub fn compute_reference_stats(params: &FocusParams) -> Result<ReferenceStats, String> {
    if params.mc_images < 20 {
        return Err(format!(
            "mc_images ({}) must be >= 20 per spec",
            params.mc_images
        ));
    }
    if params.mc_size < 128 || params.mc_size % params.cell_size_half_res != 0 {
        return Err(format!(
            "mc_size ({}) must be >= 128 and divisible by cell_size_half_res ({})",
            params.mc_size, params.cell_size_half_res
        ));
    }

    let half_w = params.mc_size;
    let half_h = params.mc_size;
    let full_w = half_w * 2;
    let full_h = half_h * 2;
    let cell_sz = params.cell_size_half_res;
    let grid_w = half_w / cell_sz;
    let grid_h = half_h / cell_sz;
    let cell_px = (cell_sz * cell_sz) as f64;
    let border_hr = params.r_max.max(4);
    let layout = BayerLayout::rggb();

    // Parallelize across MC images.
    struct ImageAccum {
        n_sum: [[f64; 3]; 2],
        n_cnt: usize,
        cell_sums: [[Vec<f64>; 3]; 2],
        ec_samples: Vec<f64>,
    }

    let per_img: Vec<ImageAccum> = (0..params.mc_images)
        .into_par_iter()
        .map(|img_idx| {
            let mut rng = Pcg32::new(0xF0C5_0001_u64.wrapping_add((img_idx as u64) * 0x9E37_79B9));
            // Unit-variance N(0, 1) green samples on full-res grid for B0.
            let mut full_noise = vec![0.0_f32; full_w * full_h];
            for v in &mut full_noise {
                *v = rng.next_normal() as f32;
            }
            let (b0_l, b0_g) = compute_b0_energies(&full_noise, full_w, full_h, layout, 0.0, 0.0, 1.0, false);

            // Derive unit-variance N(0, 1) half-res plane from the same green samples:
            // (G1 + G2) / sqrt(2) preserves the shared-sample noise coupling between B0 and B1/B2.
            let (g1x, g1y) = layout.g1;
            let (g2x, g2y) = layout.g2;
            let inv_sqrt2 = std::f64::consts::FRAC_1_SQRT_2;
            let mut half_noise = vec![0.0_f64; half_w * half_h];
            for hy in 0..half_h {
                let y0 = hy * 2;
                let row0 = &full_noise[y0 * full_w..(y0 + 1) * full_w];
                let row1 = &full_noise[(y0 + 1) * full_w..(y0 + 2) * full_w];
                let rows = [row0, row1];
                for hx in 0..half_w {
                    let x0 = hx * 2;
                    let g1 = rows[g1y][x0 + g1x] as f64;
                    let g2 = rows[g2y][x0 + g2x] as f64;
                    half_noise[hy * half_w + hx] = (g1 + g2) * inv_sqrt2;
                }
            }

            let b1_l = compute_log_energy(&half_noise, half_w, half_h, params.b1_sigma, false);
            let b2_l = compute_log_energy(&half_noise, half_w, half_h, params.b2_sigma, false);
            let b1_g = compute_grad_energy(&half_noise, half_w, half_h, params.b1_sigma, false);
            let b2_g = compute_grad_energy(&half_noise, half_w, half_h, params.b2_sigma, false);

            let mut ec_samples = Vec::new();
            if img_idx < 6 {
                let ec = compute_coarse_gradient_mag(&half_noise, half_w, half_h, params.gate_sigma, false);
                for y in border_hr..(half_h - border_hr) {
                    for x in border_hr..(half_w - border_hr) {
                        ec_samples.push(ec[y * half_w + x]);
                    }
                }
            }

            let planes: [[&[f64]; 3]; 2] = [
                [&b0_l, &b1_l, &b2_l],
                [&b0_g, &b1_g, &b2_g],
            ];

            let mut n_sum = [[0.0_f64; 3]; 2];
            let mut n_cnt = 0usize;
            for y in border_hr..(half_h - border_hr) {
                for x in border_hr..(half_w - border_hr) {
                    let idx = y * half_w + x;
                    for o in 0..2 {
                        for k in 0..3 {
                            n_sum[o][k] += planes[o][k][idx];
                        }
                    }
                    n_cnt += 1;
                }
            }

            let mut cell_sums: [[Vec<f64>; 3]; 2] = Default::default();
            // Skip outer 1-cell border so clamp-to-edge does not bias cell variance.
            for cy in 1..(grid_h - 1) {
                for cx in 1..(grid_w - 1) {
                    let y0 = cy * cell_sz;
                    let x0 = cx * cell_sz;
                    for o in 0..2 {
                        for k in 0..3 {
                            let mut s = 0.0_f64;
                            let p = planes[o][k];
                            for dy in 0..cell_sz {
                                let row = &p[(y0 + dy) * half_w + x0..(y0 + dy) * half_w + x0 + cell_sz];
                                for &v in row {
                                    s += v;
                                }
                            }
                            cell_sums[o][k].push(s);
                        }
                    }
                }
            }

            ImageAccum {
                n_sum,
                n_cnt,
                cell_sums,
                ec_samples,
            }
        })
        .collect();

    let mut total_sum = [[0.0_f64; 3]; 2];
    let mut total_cnt = 0usize;
    let mut all_cell_sums: [[Vec<f64>; 3]; 2] = Default::default();
    let mut all_ec = Vec::new();

    for mut acc in per_img {
        total_cnt += acc.n_cnt;
        for o in 0..2 {
            for k in 0..3 {
                total_sum[o][k] += acc.n_sum[o][k];
                all_cell_sums[o][k].extend(std::mem::take(&mut acc.cell_sums[o][k]));
            }
        }
        all_ec.extend(acc.ec_samples);
    }

    if total_cnt == 0 || all_ec.is_empty() {
        return Err("Failed to accumulate reference MC samples".to_string());
    }

    let mut n_k = [[0.0_f64; 3]; 2];
    let mut c_k = [[0.0_f64; 3]; 2];
    let mut rho0_k = [[0.0_f64; 2]; 2];

    for o in 0..2 {
        for k in 0..3 {
            let nk = total_sum[o][k] / total_cnt as f64;
            n_k[o][k] = nk;

            let sums = &all_cell_sums[o][k];
            let m = sums.len();
            if m < 2 {
                return Err("Insufficient interior cells for c_k MC estimate".to_string());
            }
            let mean = sums.iter().sum::<f64>() / m as f64;
            let var_emp = sums.iter().map(|&v| (v - mean) * (v - mean)).sum::<f64>() / (m - 1) as f64;
            // Independent-pixel formula on unit-variance input: sum_p 2 * (n_k * 1)^2 = cell_px * 2 * n_k^2.
            let var_indep = cell_px * 2.0 * nk * nk;
            c_k[o][k] = var_emp / var_indep;
        }

        for k in 0..2 {
            let sk = &all_cell_sums[o][k];
            let sk1 = &all_cell_sums[o][k + 1];
            let m = sk.len();
            let mean_k = sk.iter().sum::<f64>() / m as f64;
            let mean_k1 = sk1.iter().sum::<f64>() / m as f64;
            let mut var_k = 0.0_f64;
            let mut var_k1 = 0.0_f64;
            let mut cov = 0.0_f64;
            for (&vk, &vk1) in sk.iter().zip(sk1.iter()) {
                let dk = vk - mean_k;
                let dk1 = vk1 - mean_k1;
                var_k += dk * dk;
                var_k1 += dk1 * dk1;
                cov += dk * dk1;
            }
            let denom = (var_k * var_k1).sqrt();
            rho0_k[o][k] = if denom > 0.0 {
                (cov / denom).clamp(-1.0, 1.0)
            } else {
                0.0
            };
        }
    }

    all_ec.sort_unstable_by(f64::total_cmp);
    let s_analytic = quantile_sorted(&all_ec, 0.25) / RAYLEIGH_P25_DIVISOR;

    Ok(ReferenceStats {
        n_k,
        n_k_analytic: analytic_noise_gains(params.b1_sigma, params.b2_sigma),
        c_k,
        rho0_k,
        s_analytic,
    })
}

/// Brightness bin index: `floor(log2(max(mu, 1.0)))`.
#[inline]
fn brightness_bin(mu: f64) -> i32 {
    mu.max(1.0).log2().floor() as i32
}

struct TileStat {
    mu: f64,
    v: f64,
    mean_d: f64,
    is_flat: bool,
    bin: i32,
    hx0: usize,
    hy0: usize,
    hx1: usize,
    hy1: usize,
}

struct WlsFit {
    a: f64,
    b: f64,
    se_a: f64,
    se_b: f64,
    b_clamped_zero: bool,
    unconstrained_b_z: Option<f64>,
}

/// Huber IRLS WLS fit of `y = slope * x + intercept` with weights `1 / v_pred^2` and `b >= 0`.
fn fit_wls_huber(points: &[(f64, f64)], default_s2: f64) -> Result<WlsFit, String> {
    let n = points.len();
    if n < 2 {
        return Err("noise model failed".to_string());
    }

    // Initial OLS fit.
    let n_f = n as f64;
    let mx = points.iter().map(|&(x, _)| x).sum::<f64>() / n_f;
    let my = points.iter().map(|&(_, y)| y).sum::<f64>() / n_f;
    let mut sxx = 0.0_f64;
    let mut sxy = 0.0_f64;
    for &(x, y) in points {
        let dx = x - mx;
        sxx += dx * dx;
        sxy += dx * (y - my);
    }
    if sxx <= 1e-12 {
        return Err("noise model failed".to_string());
    }
    let mut a = sxy / sxx;
    let mut b = my - a * mx;

    // v_floor = 0.5 * min_i(y_i) over y_i > 0. It replaces the 1e-6 floor on v_pred, so a
    // negative OLS intercept cannot give weights 1/v_pred^2 ~ 1e12 to the lowest-mu tiles.
    let y_min = points
        .iter()
        .map(|&(_, y)| y)
        .filter(|&y| y.is_finite() && y > 0.0)
        .fold(f64::INFINITY, f64::min);
    if !y_min.is_finite() {
        return Err("noise model failed".to_string());
    }
    let v_floor = 0.5 * y_min;

    let mut weights = vec![1.0_f64; n];
    let mut resids = vec![0.0_f64; n];
    let mut abs_resids = vec![0.0_f64; n];

    // 3 IRLS iterations with base weight 1 / v_pred^2 and Huber loss (k = 1.345).
    // Iteration 0 takes v_pred from the observed values (w_i = 1 / y_i^2), not from the OLS fit.
    for iter in 0..3 {
        for (i, &(x, y)) in points.iter().enumerate() {
            let v_pred = (a * x + b).max(v_floor);
            resids[i] = (y - v_pred) / v_pred;
            abs_resids[i] = resids[i].abs();
        }
        let scale = if n >= 4 {
            abs_resids.sort_unstable_by(f64::total_cmp);
            (1.4826 * quantile_sorted(&abs_resids, 0.5)).max(1e-6)
        } else {
            1.0
        };

        let mut sw = 0.0_f64;
        let mut swx = 0.0_f64;
        let mut swy = 0.0_f64;
        let mut swxx = 0.0_f64;
        let mut swxy = 0.0_f64;

        for (i, &(x, y)) in points.iter().enumerate() {
            // iter 0: v_w = max(y, v_floor); later: v_w = max(a*x + b, v_floor). w_base = 1 / v_w^2.
            let v_w = if iter == 0 {
                y.max(v_floor)
            } else {
                (a * x + b).max(v_floor)
            };
            let w_base = 1.0 / (v_w * v_w);
            let w_huber = if n >= 4 {
                let u = (resids[i] / scale).abs();
                if u <= 1.345 {
                    1.0
                } else {
                    1.345 / u
                }
            } else {
                1.0
            };
            let w = w_base * w_huber;
            weights[i] = w;
            sw += w;
            swx += w * x;
            swy += w * y;
            swxx += w * x * x;
            swxy += w * x * y;
        }

        let det = sw * swxx - swx * swx;
        if !det.is_finite() || det.abs() <= 1e-18 {
            return Err("noise model failed".to_string());
        }
        a = (sw * swxy - swx * swy) / det;
        b = (swxx * swy - swx * swxy) / det;
    }

    if !a.is_finite() || !b.is_finite() {
        return Err("noise model failed".to_string());
    }

    // Final unconstrained covariance: Cov = s^2 * (X^T W X)^{-1}.
    let mut sw = 0.0_f64;
    let mut swx = 0.0_f64;
    let mut swxx = 0.0_f64;
    let mut rss_w = 0.0_f64;
    for (i, &(x, y)) in points.iter().enumerate() {
        let w = weights[i];
        let r = y - (a * x + b);
        sw += w;
        swx += w * x;
        swxx += w * x * x;
        rss_w += w * r * r;
    }
    let det = sw * swxx - swx * swx;
    if !det.is_finite() || det <= 1e-18 {
        return Err("noise model failed".to_string());
    }
    let s2 = if n > 2 {
        rss_w / (n - 2) as f64
    } else {
        default_s2
    };
    let se_a_unconstrained = (s2 * sw / det).max(0.0).sqrt();
    let se_b_unconstrained = (s2 * swxx / det).max(0.0).sqrt();
    if !se_a_unconstrained.is_finite() || !se_b_unconstrained.is_finite() {
        return Err("noise model failed".to_string());
    }
    let unconstrained_b_z = if se_b_unconstrained > 0.0 {
        Some(b / se_b_unconstrained)
    } else if b < 0.0 {
        Some(f64::NEG_INFINITY)
    } else {
        None
    };

    if b < 0.0 {
        if !swxx.is_finite() || swxx <= 1e-18 {
            return Err("noise model failed".to_string());
        }
        let mut swxy = 0.0_f64;
        for (i, &(x, y)) in points.iter().enumerate() {
            swxy += weights[i] * x * y;
        }
        let a_refit = swxy / swxx;
        if !a_refit.is_finite() || a_refit <= 0.0 {
            return Err("noise model failed".to_string());
        }
        let mut rss_refit = 0.0_f64;
        for (i, &(x, y)) in points.iter().enumerate() {
            let r = y - a_refit * x;
            rss_refit += weights[i] * r * r;
        }
        let s2_refit = if n > 1 {
            rss_refit / (n - 1) as f64
        } else {
            default_s2
        };
        let se_a_refit = (s2_refit / swxx).max(0.0).sqrt();
        if !se_a_refit.is_finite() {
            return Err("noise model failed".to_string());
        }
        return Ok(WlsFit {
            a: a_refit,
            b: 0.0,
            se_a: se_a_refit,
            se_b: 0.0,
            b_clamped_zero: true,
            unconstrained_b_z,
        });
    }

    if a <= 0.0 {
        return Err("noise model failed".to_string());
    }

    Ok(WlsFit {
        a,
        b,
        se_a: se_a_unconstrained,
        se_b: se_b_unconstrained,
        b_clamped_zero: false,
        unconstrained_b_z,
    })
}

/// WLS slope of `mean_d = eps * mu + c0` with weights `1 / v_pred`.
fn fit_mismatch_wls(
    tiles: &[&TileStat],
    a: f64,
    b: f64,
    tile_cells: usize,
) -> Result<MismatchResult, String> {
    let n = tiles.len();
    if n < 2 {
        return Ok(MismatchResult {
            eps: 0.0,
            se_eps: 0.0,
            equalized: false,
        });
    }

    let mut sw = 0.0_f64;
    let mut swx = 0.0_f64;
    let mut swy = 0.0_f64;
    let mut swxx = 0.0_f64;
    let mut swxy = 0.0_f64;

    for t in tiles {
        let v_pred = (a * t.mu + b).max(1e-6);
        // Var(mean(d)) = 2 * v_pred / N => weight proportional to 1 / v_pred.
        let w = 1.0 / v_pred;
        sw += w;
        swx += w * t.mu;
        swy += w * t.mean_d;
        swxx += w * t.mu * t.mu;
        swxy += w * t.mu * t.mean_d;
    }

    let det = sw * swxx - swx * swx;
    if !det.is_finite() || det.abs() <= 1e-18 {
        return Ok(MismatchResult {
            eps: 0.0,
            se_eps: 0.0,
            equalized: false,
        });
    }
    let eps = (sw * swxy - swx * swy) / det;
    let c0 = (swxx * swy - swx * swxy) / det;

    let mut rss_w = 0.0_f64;
    for t in tiles {
        let v_pred = (a * t.mu + b).max(1e-6);
        let w = 1.0 / v_pred;
        let r = t.mean_d - (eps * t.mu + c0);
        rss_w += w * r * r;
    }
    let tile_px = (tile_cells * tile_cells) as f64;
    let s2 = if n > 2 {
        rss_w / (n - 2) as f64
    } else {
        2.0 / tile_px
    };
    let se_eps = (s2 * sw / det).max(0.0).sqrt();

    Ok(MismatchResult {
        eps,
        se_eps,
        equalized: false,
    })
}

/// Robust G1/G2 gain mismatch fit that avoids extrapolating a multiplicative slope from
/// dark-only flat tiles (e.g., black-background underwater macro shots) and gates
/// equalization with a bit-depth-independent noise-relative magnitude test.
fn fit_mismatch_robust(
    primary_tiles: &[&TileStat],
    all_unclipped: &[TileStat],
    a: f64,
    b: f64,
    tile_cells: usize,
    force_equalize: bool,
) -> Result<MismatchResult, String> {
    let stats_of = |tiles: &[&TileStat]| -> (f64, f64, usize) {
        let mut lo = f64::INFINITY;
        let mut hi = f64::NEG_INFINITY;
        let mut bins = BTreeSet::new();
        for t in tiles {
            if t.mu < lo {
                lo = t.mu;
            }
            if t.mu > hi {
                hi = t.mu;
            }
            bins.insert(t.bin);
        }
        if lo.is_finite() && hi.is_finite() {
            (lo, hi, bins.len())
        } else {
            (0.0, 0.0, 0)
        }
    };

    let mut all_mus: Vec<f64> = all_unclipped.iter().map(|t| t.mu.max(0.0)).collect();
    all_mus.sort_unstable_by(f64::total_cmp);
    let max_all_mu = all_mus.last().copied().unwrap_or(0.0);
    let mu_p90 = if all_mus.is_empty() {
        0.0
    } else {
        quantile_sorted(&all_mus, 0.90)
    };

    let (p_lo, p_hi, p_bins) = stats_of(primary_tiles);
    let primary_span_ok = p_bins >= 2
        && p_hi / p_lo.max(1.0) >= 8.0
        && p_hi >= 0.25 * max_all_mu;

    let (mut mismatch, used_lo, used_hi, used_bins) = if primary_span_ok {
        (
            fit_mismatch_wls(primary_tiles, a, b, tile_cells)?,
            p_lo,
            p_hi,
            p_bins,
        )
    } else {
        // Fall back to low-variance tiles sampled across all unclipped brightness bins.
        let mut bins: BTreeMap<i32, Vec<&TileStat>> = BTreeMap::new();
        for t in all_unclipped {
            bins.entry(t.bin).or_default().push(t);
        }
        let mut pooled: Vec<&TileStat> = Vec::new();
        for (_bin, mut group) in bins {
            if group.len() < 8 {
                continue;
            }
            group.sort_unstable_by(|x, y| x.v.total_cmp(&y.v));
            let keep = ((group.len() as f64) * 0.25).ceil().max(2.0) as usize;
            pooled.extend_from_slice(&group[..keep.min(group.len())]);
        }
        let (u_lo, u_hi, u_bins) = stats_of(&pooled);
        if pooled.len() >= 4 && u_bins >= 2 && u_hi / u_lo.max(1.0) >= 8.0 {
            (
                fit_mismatch_wls(&pooled, a, b, tile_cells)?,
                u_lo,
                u_hi,
                u_bins,
            )
        } else {
            (
                fit_mismatch_wls(primary_tiles, a, b, tile_cells)?,
                p_lo,
                p_hi,
                p_bins,
            )
        }
    };

    let span_ok = used_bins >= 2 && used_hi / used_lo.max(1.0) >= 8.0;
    let sigma_p90 = (a * mu_p90 + b).max(1e-6).sqrt();
    let practical_magnitude_ok = mismatch.eps.abs() * mu_p90 > 0.5 * sigma_p90;
    mismatch.equalized = force_equalize
        || (span_ok
            && mismatch.eps.abs() > MISMATCH_EQUALIZE_SE_MULT * mismatch.se_eps
            && practical_magnitude_ok);
    Ok(mismatch)
}

/// Step 2 + Step 3 + Step 4: Clip check, noise fit (`v = a*mu + b`), and G1/G2 mismatch fit.
fn fit_noise_and_mismatch<T: BayerSample>(
    data: &[T],
    width: usize,
    height: usize,
    layout: BayerLayout,
    black_bayer: [f64; 4],
    white_bayer: [f64; 4],
    params: &FocusParams,
) -> Result<(NoiseFitResult, MismatchResult, Vec<TileStat>), String> {
    let half_w = width / 2;
    let half_h = height / 2;
    let tile_cells = params.tile_cells;
    let tiles_x = half_w / tile_cells;
    let tiles_y = half_h / tile_cells;
    if tiles_x == 0 || tiles_y == 0 {
        return Err("noise model failed".to_string());
    }

    let (g1x, g1y) = layout.g1;
    let (g2x, g2y) = layout.g2;
    let black_g1 = black_bayer[g1y * 2 + g1x];
    let black_g2 = black_bayer[g2y * 2 + g2x];
    let pre_thresh = [
        white_bayer[0] - params.pre_fit_clip_margin,
        white_bayer[1] - params.pre_fit_clip_margin,
        white_bayer[2] - params.pre_fit_clip_margin,
        white_bayer[3] - params.pre_fit_clip_margin,
    ];
    let n_cells = tile_cells * tile_cells;

    let compute_tile = |tile_idx: usize| -> Option<TileStat> {
        let tx = tile_idx % tiles_x;
        let ty = tile_idx / tiles_x;
        let hx0 = tx * tile_cells;
        let hy0 = ty * tile_cells;
        let hx1 = hx0 + tile_cells;
        let hy1 = hy0 + tile_cells;

        let mut d_vals = Vec::with_capacity(n_cells);
        let mut h_vals = Vec::with_capacity(n_cells);
        let mut sum_mu = 0.0_f64;

        for hy in hy0..hy1 {
            let y0 = hy * 2;
            let row0 = &data[y0 * width..(y0 + 1) * width];
            let row1 = &data[(y0 + 1) * width..(y0 + 2) * width];
            for hx in hx0..hx1 {
                let x0 = hx * 2;
                let s00 = row0[x0].to_f32() as f64;
                let s01 = row0[x0 + 1].to_f32() as f64;
                let s10 = row1[x0].to_f32() as f64;
                let s11 = row1[x0 + 1].to_f32() as f64;
                if s00 >= pre_thresh[0]
                    || s01 >= pre_thresh[1]
                    || s10 >= pre_thresh[2]
                    || s11 >= pre_thresh[3]
                {
                    return None;
                }

                let rows = [row0, row1];
                let g1 = rows[g1y][x0 + g1x].to_f32() as f64 - black_g1;
                let g2 = rows[g2y][x0 + g2x].to_f32() as f64 - black_g2;
                let d = g1 - g2;
                let h = 0.5 * (g1 + g2);
                d_vals.push(d);
                h_vals.push(h);
                sum_mu += h;
            }
        }

        let mu = sum_mu / n_cells as f64;
        let mut var_h = 0.0_f64;
        for &h in &h_vals {
            let dh = h - mu;
            var_h += dh * dh;
        }
        let std_h = (var_h / (n_cells - 1) as f64).sqrt();

        // Iterative 4-sigma clipping on d (3 iterations).
        let mut active = vec![true; n_cells];
        for _ in 0..3 {
            let mut cnt = 0usize;
            let mut sum = 0.0_f64;
            for (i, &is_act) in active.iter().enumerate() {
                if is_act {
                    sum += d_vals[i];
                    cnt += 1;
                }
            }
            if cnt < 16 {
                return None;
            }
            let mean = sum / cnt as f64;
            let mut ss = 0.0_f64;
            for (i, &is_act) in active.iter().enumerate() {
                if is_act {
                    let dd = d_vals[i] - mean;
                    ss += dd * dd;
                }
            }
            let thresh = 4.0 * (ss / (cnt - 1) as f64).sqrt();
            if !thresh.is_finite() || thresh <= 0.0 {
                return None;
            }
            for (i, is_act) in active.iter_mut().enumerate() {
                if *is_act && (d_vals[i] - mean).abs() > thresh {
                    *is_act = false;
                }
            }
        }

        let mut cnt = 0usize;
        let mut sum_d = 0.0_f64;
        for (i, &is_act) in active.iter().enumerate() {
            if is_act {
                sum_d += d_vals[i];
                cnt += 1;
            }
        }
        if cnt < 16 {
            return None;
        }
        let mean_d_clipped = sum_d / cnt as f64;
        let mut ss_d = 0.0_f64;
        for (i, &is_act) in active.iter().enumerate() {
            if is_act {
                let dd = d_vals[i] - mean_d_clipped;
                ss_d += dd * dd;
            }
        }
        // v = 0.5 * Var(d) because Var(G1 - G2) = 2 * Var(G).
        let v = 0.5 * (ss_d / (cnt - 1) as f64);
        if !v.is_finite() || v <= 0.0 {
            return None;
        }

        let mean_d_all = d_vals.iter().sum::<f64>() / n_cells as f64;

        // Lag-1 autocorrelation of d along x.
        let mut num = 0.0_f64;
        let mut den_x = 0.0_f64;
        let mut den_y = 0.0_f64;
        for row in 0..tile_cells {
            let base = row * tile_cells;
            for col in 0..(tile_cells - 1) {
                let a_val = d_vals[base + col] - mean_d_all;
                let b_val = d_vals[base + col + 1] - mean_d_all;
                num += a_val * b_val;
                den_x += a_val * a_val;
                den_y += b_val * b_val;
            }
        }
        let r1 = if den_x > 0.0 && den_y > 0.0 {
            num / (den_x * den_y).sqrt()
        } else {
            1.0
        };

        // Flat tile iff std((G1+G2)/2) < 1.15 * sqrt(v/2) AND |lag-1 autocorr| < 0.05.
        let is_flat = std_h < 1.15 * (v * 0.5).sqrt() && r1.abs() < 0.05;

        Some(TileStat {
            mu,
            v,
            mean_d: mean_d_all,
            is_flat,
            bin: brightness_bin(mu),
            hx0,
            hy0,
            hx1,
            hy1,
        })
    };

    let unclipped_tiles: Vec<TileStat> = if params.parallel_inner {
        (0..(tiles_x * tiles_y))
            .into_par_iter()
            .filter_map(compute_tile)
            .collect()
    } else {
        (0..(tiles_x * tiles_y)).filter_map(compute_tile).collect()
    };

    // Test/diagnostic override: use the given (a, b) with SE = 0, eps = 0, not equalized.
    if let Some((a, b)) = params.noise_override {
        if !a.is_finite() || !b.is_finite() || a <= 0.0 || b < 0.0 {
            return Err("noise model failed: invalid noise_override".to_string());
        }
        let fit = NoiseFitResult {
            kind: NoiseFitKind::Override,
            a,
            b,
            se_a: 0.0,
            se_b: 0.0,
            b_clamped_zero: false,
            unconstrained_b_z: None,
            n_tiles: 0,
            n_bins: 0,
        };
        let mismatch = MismatchResult {
            eps: 0.0,
            se_eps: 0.0,
            equalized: false,
        };
        return Ok((fit, mismatch, unclipped_tiles));
    }

    let flat_tiles: Vec<&TileStat> = unclipped_tiles.iter().filter(|t| t.is_flat).collect();
    let flat_bins: BTreeSet<i32> = flat_tiles.iter().map(|t| t.bin).collect();

    let default_s2 = 2.0 / (n_cells - 1) as f64;
    if flat_tiles.len() >= 8 && flat_bins.len() >= 2 {
        let pts: Vec<(f64, f64)> = flat_tiles.iter().map(|t| (t.mu, t.v)).collect();
        if let Ok(wls) = fit_wls_huber(&pts, default_s2) {
            let mismatch = fit_mismatch_robust(
                &flat_tiles,
                &unclipped_tiles,
                wls.a,
                wls.b,
                tile_cells,
                params.force_equalize,
            )?;
            let fit = NoiseFitResult {
                kind: NoiseFitKind::Flat,
                a: wls.a,
                b: wls.b,
                se_a: wls.se_a,
                se_b: wls.se_b,
                b_clamped_zero: wls.b_clamped_zero,
                unconstrained_b_z: wls.unconstrained_b_z,
                n_tiles: flat_tiles.len(),
                n_bins: flat_bins.len(),
            };
            return Ok((fit, mismatch, unclipped_tiles));
        }
    }

    // Fallback "envelope": bin all unclipped tiles by log2(mu); in bins with >= 10 tiles, take 10th percentile of v.
    let mut bins: BTreeMap<i32, Vec<&TileStat>> = BTreeMap::new();
    for t in &unclipped_tiles {
        bins.entry(t.bin).or_default().push(t);
    }

    let mut env_pts = Vec::new();
    let mut env_tiles = Vec::new();
    for (_bin, mut group) in bins {
        if group.len() < 10 {
            continue;
        }
        group.sort_unstable_by(|x, y| x.v.total_cmp(&y.v));
        let vs: Vec<f64> = group.iter().map(|t| t.v).collect();
        let v_p10 = quantile_sorted(&vs, 0.10);
        // Representative mu from the lowest-20% variance tiles in the bin.
        let low_k = ((group.len() as f64) * 0.20).ceil().max(2.0) as usize;
        let low_k = low_k.min(group.len());
        let mu_rep = group[..low_k].iter().map(|t| t.mu).sum::<f64>() / low_k as f64;
        env_pts.push((mu_rep, v_p10));
        env_tiles.extend_from_slice(&group[..low_k]);
    }

    if env_pts.len() < 2 {
        return Err("noise model failed".to_string());
    }

    let wls = fit_wls_huber(&env_pts, default_s2)?;
    let mismatch = fit_mismatch_robust(
        &env_tiles,
        &unclipped_tiles,
        wls.a,
        wls.b,
        tile_cells,
        params.force_equalize,
    )?;
    let fit = NoiseFitResult {
        kind: NoiseFitKind::Envelope,
        a: wls.a,
        b: wls.b,
        se_a: wls.se_a,
        se_b: wls.se_b,
        b_clamped_zero: wls.b_clamped_zero,
        unconstrained_b_z: wls.unconstrained_b_z,
        n_tiles: env_pts.len(),
        n_bins: env_pts.len(),
    };
    Ok((fit, mismatch, unclipped_tiles))
}

/// Shared noise-model and G1/G2 mismatch fitting entry point for external (e.g., GPU) callers.
pub fn fit_noise_for_external<T: BayerSample>(
    data: &[T],
    width: usize,
    height: usize,
    layout: BayerLayout,
    black_bayer: [f64; 4],
    white_bayer: [f64; 4],
    params: &FocusParams,
) -> Result<(NoiseFitResult, MismatchResult), String> {
    validate_image_and_params(data, width, height, layout, params)?;
    let (noise_fit, mismatch, _) =
        fit_noise_and_mismatch(data, width, height, layout, black_bayer, white_bayer, params)?;
    Ok((noise_fit, mismatch))
}

/// Count 8-connected edge clumps touching each cell (`32x32` half-res) and return textured flags.
pub fn count_clumps_per_cell(
    e_c: &[f64],
    dilated_clip: &[bool],
    half_w: usize,
    half_h: usize,
    cell_size: usize,
    thresh: f64,
) -> (Vec<bool>, Vec<u32>) {
    let n_px = half_w * half_h;
    let mut edge = vec![false; n_px];
    for i in 0..n_px {
        if !dilated_clip[i] && e_c[i] > thresh {
            edge[i] = true;
        }
    }

    let grid_w = half_w.div_ceil(cell_size);
    let grid_h = half_h.div_ceil(cell_size);
    let n_cells = grid_w * grid_h;
    let mut clumps_per_cell = vec![0u32; n_cells];
    let mut cell_last_clump = vec![0u32; n_cells];
    let mut visited = vec![false; n_px];
    let mut queue = VecDeque::new();
    let mut clump_id = 0u32;

    for sy in 0..half_h {
        for sx in 0..half_w {
            let start = sy * half_w + sx;
            if !edge[start] || visited[start] {
                continue;
            }
            clump_id += 1;
            visited[start] = true;
            queue.push_back((sx, sy));

            while let Some((x, y)) = queue.pop_front() {
                let c_idx = (y / cell_size) * grid_w + (x / cell_size);
                if cell_last_clump[c_idx] != clump_id {
                    cell_last_clump[c_idx] = clump_id;
                    clumps_per_cell[c_idx] += 1;
                }

                let y0 = y.saturating_sub(1);
                let y1 = (y + 1).min(half_h - 1);
                let x0 = x.saturating_sub(1);
                let x1 = (x + 1).min(half_w - 1);
                for ny in y0..=y1 {
                    for nx in x0..=x1 {
                        let n_idx = ny * half_w + nx;
                        if edge[n_idx] && !visited[n_idx] {
                            visited[n_idx] = true;
                            queue.push_back((nx, ny));
                        }
                    }
                }
            }
        }
    }

    (edge, clumps_per_cell)
}

/// Validate Bayer dimensions, parameter bounds, layout, and buffer length before indexing.
fn validate_image_and_params<T>(
    data: &[T],
    width: usize,
    height: usize,
    layout: BayerLayout,
    params: &FocusParams,
) -> Result<(), String> {
    layout.validate()?;
    if width < 128 || height < 128 {
        return Err(format!(
            "Image dimensions {width}x{height} too small (minimum 128x128)"
        ));
    }
    if params.tile_cells < 2 {
        return Err(format!(
            "tile_cells ({}) must be >= 2",
            params.tile_cells
        ));
    }
    if params.cell_size_half_res < 1 {
        return Err(format!(
            "cell_size_half_res ({}) must be >= 1",
            params.cell_size_half_res
        ));
    }
    let required = width
        .checked_mul(height)
        .ok_or_else(|| "Image dimensions overflow buffer size".to_string())?;
    if data.len() < required {
        return Err(format!(
            "Bayer buffer too small: len {} < {} ({width}x{height})",
            data.len(),
            required
        ));
    }
    Ok(())
}

/// Run Steps 1-5 up to `E_c` and `dilated_clip` for fast T2 `(k, n_min)` threshold sweeping.
pub fn compute_gate_sweep_data<T: BayerSample>(
    data: &[T],
    width: usize,
    height: usize,
    layout: BayerLayout,
    black_bayer: [f64; 4],
    white_bayer: [f64; 4],
    ref_stats: &ReferenceStats,
    params: &FocusParams,
) -> Result<GateSweepData, String> {
    validate_image_and_params(data, width, height, layout, params)?;
    let half_w = width / 2;
    let half_h = height / 2;
    let (noise_fit, mismatch, _) =
        fit_noise_and_mismatch(data, width, height, layout, black_bayer, white_bayer, params)?;

    let (g1x, g1y) = layout.g1;
    let (g2x, g2y) = layout.g2;
    let black_g1 = black_bayer[g1y * 2 + g1x];
    let black_g2 = black_bayer[g2y * 2 + g2x];
    let g2_scale = if mismatch.equalized {
        1.0 + mismatch.eps
    } else {
        1.0
    };

    let post_thresh = [
        white_bayer[0]
            - params.clip_margin_sigma
                * (noise_fit.a * (white_bayer[0] - black_bayer[0]).max(0.0) + noise_fit.b.max(0.0))
                    .sqrt(),
        white_bayer[1]
            - params.clip_margin_sigma
                * (noise_fit.a * (white_bayer[1] - black_bayer[1]).max(0.0) + noise_fit.b.max(0.0))
                    .sqrt(),
        white_bayer[2]
            - params.clip_margin_sigma
                * (noise_fit.a * (white_bayer[2] - black_bayer[2]).max(0.0) + noise_fit.b.max(0.0))
                    .sqrt(),
        white_bayer[3]
            - params.clip_margin_sigma
                * (noise_fit.a * (white_bayer[3] - black_bayer[3]).max(0.0) + noise_fit.b.max(0.0))
                    .sqrt(),
    ];

    let mut raw_clip = vec![false; half_w * half_h];
    let mut anscombe_h = vec![0.0_f64; half_w * half_h];
    let a_half = noise_fit.a.max(1e-6) * 0.5;
    let b_half = noise_fit.b * 0.5;

    for hy in 0..half_h {
        let y0 = hy * 2;
        let row0 = &data[y0 * width..(y0 + 1) * width];
        let row1 = &data[(y0 + 1) * width..(y0 + 2) * width];
        let rows = [row0, row1];
        for hx in 0..half_w {
            let x0 = hx * 2;
            let idx = hy * half_w + hx;
            let s00 = row0[x0].to_f32() as f64;
            let s01 = row0[x0 + 1].to_f32() as f64;
            let s10 = row1[x0].to_f32() as f64;
            let s11 = row1[x0 + 1].to_f32() as f64;
            raw_clip[idx] = s00 >= post_thresh[0]
                || s01 >= post_thresh[1]
                || s10 >= post_thresh[2]
                || s11 >= post_thresh[3];

            let g1 = rows[g1y][x0 + g1x].to_f32() as f64 - black_g1;
            let g2 = (rows[g2y][x0 + g2x].to_f32() as f64 - black_g2) * g2_scale;
            let h_lin = 0.5 * (g1 + g2);
            // Generalized Anscombe transform on H_lin with a' = a/2, b' = b/2.
            anscombe_h[idx] = (2.0 / a_half)
                * (a_half * h_lin + 0.375 * a_half * a_half + b_half)
                    .max(0.0)
                    .sqrt();
        }
    }

    let dilated_clip = dilate_mask(&raw_clip, half_w, half_h, params.r_max);
    let e_c = compute_coarse_gradient_mag(
        &anscombe_h,
        half_w,
        half_h,
        params.gate_sigma,
        params.parallel_inner,
    );

    Ok(GateSweepData {
        half_w,
        half_h,
        grid_w: half_w.div_ceil(params.cell_size_half_res),
        grid_h: half_h.div_ceil(params.cell_size_half_res),
        e_c,
        dilated_clip,
        s_analytic: ref_stats.s_analytic,
    })
}

struct RegionAccum {
    p: [f64; 3],
    se: [f64; 3],
    z: [f64; 3],
    textured_cells: usize,
    clipped_frac: f64,
    n_r: usize,
    s_g: f64,
}

fn accumulate_region_bands(
    analysis: &FocusAnalysis,
    rect: CellRect,
    order: Order,
) -> RegionAccum {
    let o = order.idx();
    let x1 = rect.x.saturating_add(rect.w).min(analysis.grid_w);
    let y1 = rect.y.saturating_add(rect.h).min(analysis.grid_h);

    let mut var_sum = [0.0_f64; 3];
    let mut p_sum = [0.0_f64; 3];
    let mut s_g = 0.0_f64;
    let mut n_r = 0usize;
    let mut textured_cells = 0usize;
    let mut clip_px = 0usize;
    let mut total_px = 0usize;

    for cy in rect.y.min(analysis.grid_h)..y1 {
        for cx in rect.x.min(analysis.grid_w)..x1 {
            let cell = &analysis.cells[cy * analysis.grid_w + cx];
            total_px += cell.w_hr * cell.h_hr;
            clip_px += cell.clip_px;
            if cell.textured {
                textured_cells += 1;
            }
            n_r += cell.n_r;
            s_g += cell.s_g;
            for k in 0..3 {
                p_sum[k] += cell.bands[o][k].p;
                var_sum[k] += cell.bands[o][k].var_sum;
            }
        }
    }

    let clipped_frac = if total_px > 0 {
        clip_px as f64 / total_px as f64
    } else {
        0.0
    };

    // Recompute SE_k and z_k from summed cell P_k and var_sum_k (Step 9).
    let mut p = [0.0_f64; 3];
    let mut se = [0.0_f64; 3];
    let mut z = [0.0_f64; 3];
    for k in 0..3 {
        p[k] = p_sum[k];
        se[k] = var_sum[k].sqrt();
        z[k] = if se[k] > 0.0 { p[k] / se[k] } else { 0.0 };
    }

    RegionAccum {
        p,
        se,
        z,
        textured_cells,
        clipped_frac,
        n_r,
        s_g,
    }
}

/// Compute covariance-adjusted SE(lnR) and independent SE(lnR) from relative errors
/// `rel_k = SE_k / P_k` and `rel_k1 = SE_{k+1} / P_{k+1}`, plus noise-only correlation `rho0`.
///
/// Returns `(se_lnr_cov, se_lnr_indep, clamped)` where `se_lnr_cov` is clamped at
/// `sqrt(0.25 * (rel_k^2 + rel_k1^2))`.
#[inline]
pub fn se_lnr_with_cov(rel_k: f64, rel_k1: f64, rho0: f64) -> (f64, f64, bool) {
    let indep_var = rel_k * rel_k + rel_k1 * rel_k1;
    let cov_var = indep_var - 2.0 * rho0 * rel_k * rel_k1;
    let floor_var = SE_LNR_COV_FLOOR_FACTOR * indep_var;
    let clamped = cov_var < floor_var;
    let se_cov = cov_var.max(floor_var).sqrt();
    let se_indep = indep_var.sqrt();
    (se_cov, se_indep, clamped)
}

/// Total single-photo standard error `sqrt(se_lnr_cov^2 + sigma_jk^2)`.
#[inline]
pub fn se_tot_photo(se_lnr_cov: f64, sigma_jk: f64) -> f64 {
    (se_lnr_cov * se_lnr_cov + sigma_jk * sigma_jk).sqrt()
}

/// Leave-one-cell-out jackknife standard error `sigma_jk` of aggregate `lnR` on `pair`
/// across cells in `rect` with `n_r > 0`.
///
/// Returns `None` if `pair >= 2`, fewer than 4 cells have `n_r > 0`, or any leave-one-out
/// `P_k` / `P_{k+1}` sum is non-positive.
pub fn jackknife_sigma_for_rect(
    cells: &[CellData],
    grid_w: usize,
    grid_h: usize,
    rect: CellRect,
    order: Order,
    pair: usize,
) -> Option<f64> {
    if pair >= 2 || grid_w == 0 || grid_h == 0 {
        return None;
    }
    let o = order.idx();
    let y0 = rect.y.min(grid_h);
    let x0 = rect.x.min(grid_w);
    let y1 = rect.y.saturating_add(rect.h).min(grid_h);
    let x1 = rect.x.saturating_add(rect.w).min(grid_w);

    let mut cell_ps: Vec<(f64, f64)> = Vec::new();
    let mut p_k_tot = 0.0_f64;
    let mut p_k1_tot = 0.0_f64;

    for cy in y0..y1 {
        for cx in x0..x1 {
            let idx = cy * grid_w + cx;
            if idx >= cells.len() {
                continue;
            }
            let c = &cells[idx];
            if c.n_r > 0 {
                let pk = c.bands[o][pair].p;
                let pk1 = c.bands[o][pair + 1].p;
                p_k_tot += pk;
                p_k1_tot += pk1;
                cell_ps.push((pk, pk1));
            }
        }
    }

    let n = cell_ps.len();
    if n < JACKKNIFE_MIN_CELLS {
        return None;
    }

    let mut lnr_loo = Vec::with_capacity(n);
    for (pk, pk1) in cell_ps {
        let pk_minus = p_k_tot - pk;
        let pk1_minus = p_k1_tot - pk1;
        if pk_minus <= 0.0 || pk1_minus <= 0.0 {
            return None;
        }
        let v = (pk_minus / pk1_minus).ln();
        if !v.is_finite() {
            return None;
        }
        lnr_loo.push(v);
    }

    let n_f = n as f64;
    let mean = lnr_loo.iter().sum::<f64>() / n_f;
    let ss = lnr_loo.iter().map(|&v| (v - mean) * (v - mean)).sum::<f64>();
    let sigma_jk = (((n - 1) as f64 / n_f) * ss).sqrt();
    if sigma_jk.is_finite() {
        Some(sigma_jk)
    } else {
        None
    }
}

/// Leave-one-cell-out jackknife standard error `sigma_jk` for the AF region on a given `pair`.
pub fn af_jackknife_sigma(analysis: &FocusAnalysis, order: Order, pair: usize) -> Option<f64> {
    let rect = analysis.af[order.idx()].af_cell_rect?;
    jackknife_sigma_for_rect(
        &analysis.cells,
        analysis.grid_w,
        analysis.grid_h,
        rect,
        order,
        pair,
    )
}

fn summarize_region_pair(
    acc: &RegionAccum,
    pair: usize,
    z_thresh: f64,
    rho0: f64,
) -> RegionSummary {
    if pair >= 2 {
        return RegionSummary {
            pair: None,
            state: RegionState::NoTexture,
            ln_r: None,
            se: None,
            se_lnr_cov: None,
            se_lnr_indep: None,
            se_cov_clamped: false,
            z_k: None,
            z_k1: None,
            textured_cells: acc.textured_cells,
            clipped_frac: acc.clipped_frac,
            n_r: acc.n_r,
            s_g: acc.s_g,
        };
    }

    let valid = acc.z[pair + 1] >= z_thresh;
    if !valid {
        return RegionSummary {
            pair: Some(pair),
            state: RegionState::NoTexture,
            ln_r: None,
            se: None,
            se_lnr_cov: None,
            se_lnr_indep: None,
            se_cov_clamped: false,
            z_k: Some(acc.z[pair]),
            z_k1: Some(acc.z[pair + 1]),
            textured_cells: acc.textured_cells,
            clipped_frac: acc.clipped_frac,
            n_r: acc.n_r,
            s_g: acc.s_g,
        };
    }

    if acc.z[pair] >= z_thresh && acc.p[pair] > 0.0 && acc.p[pair + 1] > 0.0 {
        let ln_r = (acc.p[pair] / acc.p[pair + 1]).ln();
        let rel_k = acc.se[pair] / acc.p[pair];
        let rel_k1 = acc.se[pair + 1] / acc.p[pair + 1];
        let (se_cov, se_indep, clamped) = se_lnr_with_cov(rel_k, rel_k1, rho0);
        RegionSummary {
            pair: Some(pair),
            state: RegionState::Detected,
            ln_r: Some(ln_r),
            se: Some(se_cov),
            se_lnr_cov: Some(se_cov),
            se_lnr_indep: Some(se_indep),
            se_cov_clamped: clamped,
            z_k: Some(acc.z[pair]),
            z_k1: Some(acc.z[pair + 1]),
            textured_cells: acc.textured_cells,
            clipped_frac: acc.clipped_frac,
            n_r: acc.n_r,
            s_g: acc.s_g,
        }
    } else {
        RegionSummary {
            pair: Some(pair),
            state: RegionState::NotDetected,
            ln_r: None,
            se: None,
            se_lnr_cov: None,
            se_lnr_indep: None,
            se_cov_clamped: false,
            z_k: Some(acc.z[pair]),
            z_k1: Some(acc.z[pair + 1]),
            textured_cells: acc.textured_cells,
            clipped_frac: acc.clipped_frac,
            n_r: acc.n_r,
            s_g: acc.s_g,
        }
    }
}

/// Aggregate region statistics (Step 9) for a specific band pair `pair` in `{0, 1}`,
/// independent of which pair is the finest valid pair.
pub fn region_stats_for_pair(
    analysis: &FocusAnalysis,
    rect: CellRect,
    order: Order,
    pair: usize,
) -> RegionSummary {
    let acc = accumulate_region_bands(analysis, rect, order);
    let rho0 = if pair < 2 {
        analysis.rho0_k[order.idx()][pair]
    } else {
        0.0
    };
    summarize_region_pair(&acc, pair, analysis.z_thresh, rho0)
}

/// Aggregate region statistics (Step 9) over any rectangular set of cells.
pub fn region_stats(analysis: &FocusAnalysis, rect: CellRect, order: Order) -> RegionSummary {
    let acc = accumulate_region_bands(analysis, rect, order);
    let z_thresh = analysis.z_thresh;
    let o = order.idx();

    // Finest pair k in {0, 1} that is valid (z_{k+1} >= z_thresh).
    if acc.z[1] >= z_thresh {
        summarize_region_pair(&acc, 0, z_thresh, analysis.rho0_k[o][0])
    } else if acc.z[2] >= z_thresh {
        summarize_region_pair(&acc, 1, z_thresh, analysis.rho0_k[o][1])
    } else {
        RegionSummary {
            pair: None,
            state: RegionState::NoTexture,
            ln_r: None,
            se: None,
            se_lnr_cov: None,
            se_lnr_indep: None,
            se_cov_clamped: false,
            z_k: None,
            z_k1: None,
            textured_cells: acc.textured_cells,
            clipped_frac: acc.clipped_frac,
            n_r: acc.n_r,
            s_g: acc.s_g,
        }
    }
}

/// Compute AF cell rect (overlapping cells + 1-cell margin) and sensor rect `(x0, y0, x1, y1)`.
fn compute_af_rects(
    af_box: Option<AfBox>,
    crop_area: Option<(usize, usize, usize, usize)>,
    width: usize,
    height: usize,
    grid_w: usize,
    grid_h: usize,
    cell_sensor_px: usize,
) -> (Option<(f64, f64, f64, f64)>, Option<CellRect>) {
    let Some(ab) = af_box else {
        return (None, None);
    };
    if !ab.cx.is_finite()
        || !ab.cy.is_finite()
        || !ab.w.is_finite()
        || !ab.h.is_finite()
        || ab.w <= 0.0
        || ab.h <= 0.0
    {
        return (None, None);
    }

    let (crop_x, crop_y) = crop_area.map(|(x, y, _, _)| (x as f64, y as f64)).unwrap_or((0.0, 0.0));
    let x0 = (ab.cx - 0.5 * ab.w + crop_x).clamp(0.0, width as f64);
    let y0 = (ab.cy - 0.5 * ab.h + crop_y).clamp(0.0, height as f64);
    let x1 = (ab.cx + 0.5 * ab.w + crop_x).clamp(0.0, width as f64);
    let y1 = (ab.cy + 0.5 * ab.h + crop_y).clamp(0.0, height as f64);
    if x1 <= x0 || y1 <= y0 {
        return (None, None);
    }

    let cx0 = (x0.floor() as usize / cell_sensor_px).min(grid_w.saturating_sub(1));
    let cy0 = (y0.floor() as usize / cell_sensor_px).min(grid_h.saturating_sub(1));
    let cx1 = (((x1.ceil() as usize).saturating_sub(1)) / cell_sensor_px).min(grid_w.saturating_sub(1));
    let cy1 = (((y1.ceil() as usize).saturating_sub(1)) / cell_sensor_px).min(grid_h.saturating_sub(1));

    let overlap = CellRect::new(cx0, cy0, cx1 - cx0 + 1, cy1 - cy0 + 1);
    let with_margin = overlap.expand(1, grid_w, grid_h);
    (Some((x0, y0, x1, y1)), Some(with_margin))
}

/// Compute precision-gated `af_p75_lnR` for a cell rect on pair `pair`:
/// restrict detected cells to `se_lnr_cov <= 0.08` (fallback `<= 0.15`, then all valid),
/// while keeping `not_detected` valid cells ranked lowest.
fn compute_af_p75(
    cells: &[CellData],
    grid_w: usize,
    grid_h: usize,
    rect: CellRect,
    order: Order,
    pair: usize,
) -> (Option<f64>, RegionState, f64, usize) {
    let o = order.idx();
    let x1 = rect.x.saturating_add(rect.w).min(grid_w);
    let y1 = rect.y.saturating_add(rect.h).min(grid_h);

    let mut n_not_detected = 0usize;
    let mut detected_cells: Vec<(f64, Option<f64>)> = Vec::new();
    for cy in rect.y.min(grid_h)..y1 {
        for cx in rect.x.min(grid_w)..x1 {
            let r = &cells[cy * grid_w + cx].ratios[o][pair];
            if r.valid {
                if let Some(ln_r) = r.ln_r {
                    detected_cells.push((ln_r, r.se_lnr_cov.or(r.se)));
                } else {
                    n_not_detected += 1;
                }
            }
        }
    }

    let n_valid = n_not_detected + detected_cells.len();
    if n_valid == 0 {
        return (None, RegionState::NoTexture, 0.0, 0);
    }

    let detected_frac = detected_cells.len() as f64 / n_valid as f64;

    let mut contrib_vals: Vec<f64> = detected_cells
        .iter()
        .filter(|&&(_, se)| se.is_some_and(|s| s <= FRAME_IN_FOCUS_SE_MAX))
        .map(|&(ln_r, _)| ln_r)
        .collect();
    if contrib_vals.is_empty() {
        contrib_vals = detected_cells
            .iter()
            .filter(|&&(_, se)| se.is_some_and(|s| s <= FRAME_IN_FOCUS_SE_FALLBACK))
            .map(|&(ln_r, _)| ln_r)
            .collect();
    }
    if contrib_vals.is_empty() {
        contrib_vals = detected_cells.iter().map(|&(ln_r, _)| ln_r).collect();
    }

    let n_contrib = n_not_detected + contrib_vals.len();
    contrib_vals.sort_unstable_by(f64::total_cmp);
    let idx = 0.75 * (n_contrib - 1) as f64;
    let lo = idx.floor() as usize;
    let hi = idx.ceil() as usize;

    let (p75_ln_r, p75_state) = if lo < n_not_detected {
        (None, RegionState::NotDetected)
    } else {
        let frac = idx - lo as f64;
        let v_lo = contrib_vals[lo - n_not_detected];
        let v_hi = contrib_vals[hi - n_not_detected];
        (Some(v_lo * (1.0 - frac) + v_hi * frac), RegionState::Detected)
    };

    (p75_ln_r, p75_state, detected_frac, n_valid)
}

/// Step 10: AF aggregate + AF p75 over cells overlapping AF box (+1-cell margin).
fn compute_af_summary(
    cells: &[CellData],
    grid_w: usize,
    grid_h: usize,
    noise_a: f64,
    noise_b: f64,
    n_k: &[[f64; 3]; 2],
    rho0_k: &[[f64; 2]; 2],
    af_cell_rect: Option<CellRect>,
    z_thresh: f64,
    z_low: f64,
    order: Order,
) -> AfSummary {
    let Some(rect) = af_cell_rect else {
        return AfSummary {
            aggregate: RegionSummary::no_texture(),
            p75_ln_r: None,
            p75_state: RegionState::NoTexture,
            detected_frac: 0.0,
            n_valid_cells: 0,
            af_cell_rect: None,
            sigma_jk: None,
            jk_insufficient: false,
            se_tot_photo: None,
            mean_level_dn: None,
            z_k1: None,
            low_snr: false,
            af_clipped_warn: false,
        };
    };

    let o = order.idx();
    let x1 = rect.x.saturating_add(rect.w).min(grid_w);
    let y1 = rect.y.saturating_add(rect.h).min(grid_h);

    let mut s_g = 0.0_f64;
    let mut n_r = 0usize;
    let mut textured_cells = 0usize;
    let mut clip_px = 0usize;
    let mut total_px = 0usize;
    let mut s_e = [0.0_f64; 3];
    let mut var_sum = [0.0_f64; 3];

    for cy in rect.y.min(grid_h)..y1 {
        for cx in rect.x.min(grid_w)..x1 {
            let c = &cells[cy * grid_w + cx];
            total_px += c.w_hr * c.h_hr;
            clip_px += c.clip_px;
            if c.textured {
                textured_cells += 1;
            }
            n_r += c.n_r;
            s_g += c.s_g;
            for k in 0..3 {
                s_e[k] += c.bands[o][k].s_e;
                var_sum[k] += c.bands[o][k].var_sum;
            }
        }
    }

    let clipped_frac = if total_px > 0 {
        clip_px as f64 / total_px as f64
    } else {
        0.0
    };
    let af_clipped_warn = clipped_frac > AF_CLIPPED_WARN_FRAC;
    let mean_level_dn = if n_r > 0 {
        Some(s_g / n_r as f64)
    } else {
        None
    };

    let mut p = [0.0_f64; 3];
    let mut se = [0.0_f64; 3];
    let mut z = [0.0_f64; 3];
    for k in 0..3 {
        let scale = if k == 0 { 1.0 } else { 0.5 };
        let noise_exp = n_k[o][k] * scale * (noise_a * s_g + noise_b * n_r as f64);
        p[k] = s_e[k] - noise_exp;
        se[k] = var_sum[k].sqrt();
        z[k] = if se[k] > 0.0 { p[k] / se[k] } else { 0.0 };
    }

    let selected_pair = if z[1] >= z_thresh {
        Some(0)
    } else if z[2] >= z_thresh {
        Some(1)
    } else {
        None
    };

    let aggregate = match selected_pair {
        None => RegionSummary {
            pair: None,
            state: RegionState::NoTexture,
            ln_r: None,
            se: None,
            se_lnr_cov: None,
            se_lnr_indep: None,
            se_cov_clamped: false,
            z_k: None,
            z_k1: None,
            textured_cells,
            clipped_frac,
            n_r,
            s_g,
        },
        Some(k) => {
            if z[k] >= z_thresh && p[k] > 0.0 && p[k + 1] > 0.0 {
                let ln_r = (p[k] / p[k + 1]).ln();
                let rk = se[k] / p[k];
                let rk1 = se[k + 1] / p[k + 1];
                let (se_cov, se_indep, clamped) = se_lnr_with_cov(rk, rk1, rho0_k[o][k]);
                RegionSummary {
                    pair: Some(k),
                    state: RegionState::Detected,
                    ln_r: Some(ln_r),
                    se: Some(se_cov),
                    se_lnr_cov: Some(se_cov),
                    se_lnr_indep: Some(se_indep),
                    se_cov_clamped: clamped,
                    z_k: Some(z[k]),
                    z_k1: Some(z[k + 1]),
                    textured_cells,
                    clipped_frac,
                    n_r,
                    s_g,
                }
            } else {
                RegionSummary {
                    pair: Some(k),
                    state: RegionState::NotDetected,
                    ln_r: None,
                    se: None,
                    se_lnr_cov: None,
                    se_lnr_indep: None,
                    se_cov_clamped: false,
                    z_k: Some(z[k]),
                    z_k1: Some(z[k + 1]),
                    textured_cells,
                    clipped_frac,
                    n_r,
                    s_g,
                }
            }
        }
    };

    let z_k1 = aggregate.z_k1;
    let low_snr = z_low > 0.0 && z_k1.is_some_and(|zv| zv < z_low);

    let (sigma_jk, jk_insufficient, se_tot_photo) =
        if let (Some(k), Some(se_cov)) = (aggregate.pair, aggregate.se_lnr_cov) {
            let sjk = jackknife_sigma_for_rect(cells, grid_w, grid_h, rect, order, k);
            let insuff = sjk.is_none();
            let tot = sjk.map(|s| se_tot_photo(se_cov, s));
            (sjk, insuff, tot)
        } else {
            (None, false, None)
        };

    // AF statistic 2 (p75): precision-gated per-cell lnR on the AF pair k.
    let Some(k) = aggregate.pair else {
        return AfSummary {
            aggregate,
            p75_ln_r: None,
            p75_state: RegionState::NoTexture,
            detected_frac: 0.0,
            n_valid_cells: 0,
            af_cell_rect: Some(rect),
            sigma_jk,
            jk_insufficient,
            se_tot_photo,
            mean_level_dn,
            z_k1,
            low_snr,
            af_clipped_warn,
        };
    };

    let (p75_ln_r, p75_state, detected_frac, n_valid) =
        compute_af_p75(cells, grid_w, grid_h, rect, order, k);

    AfSummary {
        aggregate,
        p75_ln_r,
        p75_state,
        detected_frac,
        n_valid_cells: n_valid,
        af_cell_rect: Some(rect),
        sigma_jk,
        jk_insufficient,
        se_tot_photo,
        mean_level_dn,
        z_k1,
        low_snr,
        af_clipped_warn,
    }
}

/// Step 11: Frame map and in-focus area for one derivative order.
#[allow(clippy::too_many_arguments)]
fn compute_frame_map(
    cells: &[CellData],
    grid_w: usize,
    grid_h: usize,
    width: usize,
    height: usize,
    crop_area: Option<(usize, usize, usize, usize)>,
    af_sensor_rect: Option<(f64, f64, f64, f64)>,
    params: &FocusParams,
    order: Order,
) -> FrameMapSummary {
    let o = order.idx();
    let n_cells = cells.len();

    let cell_in_crop = |c: &CellData| -> bool {
        let Some((cx0, cy0, cw, ch)) = crop_area else {
            return true;
        };
        let cx1 = cx0.saturating_add(cw);
        let cy1 = cy0.saturating_add(ch);
        let mid_x = c.x0 + c.w_hr;
        let mid_y = c.y0 + c.h_hr;
        mid_x >= cx0 && mid_x < cx1 && mid_y >= cy0 && mid_y < cy1
    };

    let valid_count = |k: usize| -> usize {
        cells
            .iter()
            .filter(|c| cell_in_crop(c) && c.ratios[o][k].valid)
            .count()
    };

    // Data-driven diffraction/OLPF detector: inspect the cells pair 1 rates sharpest
    // (top 10% lnR1 with n_r >= 256). Switch to pair 1 if B0 has lost resolution on the
    // sharpest content (median lnR0 < -0.40 or pair-0 coverage < 0.30).
    let pair0_diffraction_attenuated = {
        let mut p1_sharp: Vec<(f64, Option<f64>)> = cells
            .iter()
            .filter_map(|c| {
                if !cell_in_crop(c) || c.n_r < 256 {
                    return None;
                }
                let r1 = c.ratios[o][1];
                if r1.detected && r1.se_lnr_cov.or(r1.se).is_some_and(|s| s <= FRAME_IN_FOCUS_SE_FALLBACK) {
                    let lr1 = r1.ln_r?;
                    let r0 = c.ratios[o][0];
                    let lr0 = if r0.detected && r0.se_lnr_cov.or(r0.se).is_some_and(|s| s <= 0.30) {
                        r0.ln_r
                    } else {
                        None
                    };
                    Some((lr1, lr0))
                } else {
                    None
                }
            })
            .collect();
        if p1_sharp.len() >= 20 {
            p1_sharp.sort_by(|a, b| b.0.total_cmp(&a.0));
            let top_k = (p1_sharp.len() / 10).max(10).min(p1_sharp.len());
            let top = &p1_sharp[..top_k];
            let mut r0s: Vec<f64> = top.iter().filter_map(|&(_, lr0)| lr0).collect();
            let cov = r0s.len() as f64 / top.len() as f64;
            if cov < 0.30 {
                true
            } else {
                r0s.sort_unstable_by(f64::total_cmp);
                quantile_sorted(&r0s, 0.50) < -0.40
            }
        } else {
            false
        }
    };

    let frame_pair = if valid_count(0) >= params.frame_min_valid_cells
        && !(pair0_diffraction_attenuated && valid_count(1) >= params.frame_min_valid_cells)
    {
        Some(0)
    } else if valid_count(1) >= params.frame_min_valid_cells {
        Some(1)
    } else {
        None
    };

    let mut cell_in_focus = vec![false; n_cells];
    let mut cell_frame_ln_r = vec![None; n_cells];
    let mut cell_frame_se = vec![None; n_cells];
    let mut cell_frame_state = vec![RegionState::NoTexture; n_cells];

    let Some(kf) = frame_pair else {
        return FrameMapSummary {
            frame_pair: None,
            peak_ln_r: None,
            se_peak: None,
            in_focus_cells: 0,
            in_focus_bbox: None,
            in_focus_centroid: None,
            af_overlap: false,
            cell_in_focus,
            cell_frame_ln_r,
            cell_frame_se,
            cell_frame_state,
        };
    };

    // Compute reference coarse-band edge energy (p98) over in-crop cells so smooth/blurry
    // cells and impulse-speck cells (low n_r) do not hijack peak_ln_r or paint sharp.
    let mut coarse_ps: Vec<f64> = cells
        .iter()
        .filter_map(|c| {
            if !cell_in_crop(c) {
                return None;
            }
            let r = &c.ratios[o][kf];
            let p_coarse = c.bands[o][kf + 1].p;
            if r.valid
                && r.se_lnr_cov.or(r.se).is_some_and(|s| s <= 0.30)
                && p_coarse.is_finite()
                && p_coarse > 0.0
            {
                Some(p_coarse)
            } else {
                None
            }
        })
        .collect();
    coarse_ps.sort_unstable_by(f64::total_cmp);
    let p_coarse_ref = if coarse_ps.len() >= 10 {
        quantile_sorted(&coarse_ps, 0.98)
    } else {
        0.0
    };
    let min_coarse_p = 0.015 * p_coarse_ref;

    let mut det_items: Vec<(usize, f64, f64)> = Vec::new();
    for (idx, c) in cells.iter().enumerate() {
        if !cell_in_crop(c) {
            cell_frame_state[idx] = RegionState::NoTexture;
            continue;
        }
        let r = &c.ratios[o][kf];
        let b_coarse = c.bands[o][kf + 1];
        let low_nr_speck = p_coarse_ref > 0.0 && c.w_hr * c.h_hr >= 512 && c.n_r < 256;
        let weak_smooth_cell = p_coarse_ref > 0.0 && b_coarse.p < min_coarse_p && b_coarse.z < 30.0;
        if !r.valid || low_nr_speck || weak_smooth_cell {
            cell_frame_state[idx] = RegionState::NoTexture;
        } else if let (Some(ln_r), Some(se_cov)) = (r.ln_r, r.se_lnr_cov.or(r.se)) {
            cell_frame_state[idx] = RegionState::Detected;
            cell_frame_ln_r[idx] = Some(ln_r);
            cell_frame_se[idx] = Some(se_cov);
            det_items.push((idx, ln_r, se_cov));
        } else {
            cell_frame_state[idx] = RegionState::NotDetected;
        }
    }

    if det_items.is_empty() {
        return FrameMapSummary {
            frame_pair: Some(kf),
            peak_ln_r: None,
            se_peak: None,
            in_focus_cells: 0,
            in_focus_bbox: None,
            in_focus_centroid: None,
            af_overlap: false,
            cell_in_focus,
            cell_frame_ln_r,
            cell_frame_se,
            cell_frame_state,
        };
    }

    let mut eligible: Vec<(usize, f64, f64)> = det_items
        .iter()
        .copied()
        .filter(|&(_, _, se_cov)| se_cov <= FRAME_IN_FOCUS_SE_MAX)
        .collect();
    if eligible.len() < params.frame_min_valid_cells {
        eligible = det_items
            .iter()
            .copied()
            .filter(|&(_, _, se_cov)| se_cov <= FRAME_IN_FOCUS_SE_FALLBACK)
            .collect();
    }

    if eligible.is_empty() {
        return FrameMapSummary {
            frame_pair: Some(kf),
            peak_ln_r: None,
            se_peak: None,
            in_focus_cells: 0,
            in_focus_bbox: None,
            in_focus_centroid: None,
            af_overlap: false,
            cell_in_focus,
            cell_frame_ln_r,
            cell_frame_se,
            cell_frame_state,
        };
    }

    let mut ln_r_sorted: Vec<f64> = eligible.iter().map(|&(_, v, _)| v).collect();
    ln_r_sorted.sort_unstable_by(f64::total_cmp);
    let peak_ln_r = quantile_sorted(&ln_r_sorted, 0.95);
    let p90_thresh = quantile_sorted(&ln_r_sorted, 0.90);

    let mut se_above_p90: Vec<f64> = eligible
        .iter()
        .filter(|&&(_, v, _)| v >= p90_thresh)
        .map(|&(_, _, se_cov)| se_cov)
        .collect();
    se_above_p90.sort_unstable_by(f64::total_cmp);
    let se_peak = quantile_sorted(&se_above_p90, 0.50);

    let mut init_in_focus = vec![false; n_cells];
    // For pair 1 (b1/b2 under heavy diffraction), allow a calibrated tolerance (delta = 0.45)
    // to accommodate texture-spectrum differences between fine substrate and periodic macro
    // structures (e.g., nudibranch rhinophores) while still excluding blurry OOF regions.
    let delta_floor = if kf == 1 { 0.45 } else { 0.0 };
    let in_focus_thresh = peak_ln_r - (2.0 * se_peak).max(delta_floor);
    for &(idx, ln_r, _) in &eligible {
        if ln_r >= in_focus_thresh {
            init_in_focus[idx] = true;
        }
    }

    let mut in_focus_count = 0usize;
    let mut min_x = usize::MAX;
    let mut min_y = usize::MAX;
    let mut max_x = 0usize;
    let mut max_y = 0usize;
    let mut sum_cx = 0.0_f64;
    let mut sum_cy = 0.0_f64;
    let mut af_overlap = false;

    if grid_w > 0 && grid_h > 0 && n_cells == grid_w * grid_h {
        for idx in 0..n_cells {
            if !init_in_focus[idx] {
                continue;
            }
            let cx = idx % grid_w;
            let cy = idx / grid_w;
            let x0_n = cx.saturating_sub(1);
            let x1_n = (cx + 1).min(grid_w - 1);
            let y0_n = cy.saturating_sub(1);
            let y1_n = (cy + 1).min(grid_h - 1);
            let mut has_neighbor = false;
            'nbr: for ny in y0_n..=y1_n {
                for nx in x0_n..=x1_n {
                    if nx == cx && ny == cy {
                        continue;
                    }
                    if init_in_focus[ny * grid_w + nx] {
                        has_neighbor = true;
                        break 'nbr;
                    }
                }
            }
            if !has_neighbor {
                continue;
            }

            cell_in_focus[idx] = true;
            in_focus_count += 1;

            let c = &cells[idx];
            let x0 = c.x0;
            let y0 = c.y0;
            let x1 = (x0 + c.w_hr * 2).min(width);
            let y1 = (y0 + c.h_hr * 2).min(height);
            min_x = min_x.min(x0);
            min_y = min_y.min(y0);
            max_x = max_x.max(x1);
            max_y = max_y.max(y1);
            sum_cx += 0.5 * (x0 + x1) as f64;
            sum_cy += 0.5 * (y0 + y1) as f64;

            if let Some((ax0, ay0, ax1, ay1)) = af_sensor_rect {
                if (x0 as f64) < ax1 && (x1 as f64) > ax0 && (y0 as f64) < ay1 && (y1 as f64) > ay0 {
                    af_overlap = true;
                }
            }
        }
    }

    let in_focus_bbox = if in_focus_count > 0 {
        Some((min_x, min_y, max_x - min_x, max_y - min_y))
    } else {
        None
    };
    let in_focus_centroid = if in_focus_count > 0 {
        Some((sum_cx / in_focus_count as f64, sum_cy / in_focus_count as f64))
    } else {
        None
    };

    FrameMapSummary {
        frame_pair: Some(kf),
        peak_ln_r: Some(peak_ln_r),
        se_peak: Some(se_peak),
        in_focus_cells: in_focus_count,
        in_focus_bbox,
        in_focus_centroid,
        af_overlap,
        cell_in_focus,
        cell_frame_ln_r,
        cell_frame_se,
        cell_frame_state,
    }
}

fn compute_noise_model_suspect(noise_fit: &NoiseFitResult, s_ratio: Option<f64>) -> bool {
    match noise_fit.kind {
        NoiseFitKind::Envelope => {
            s_ratio.is_some_and(|r| !(0.9..=1.1).contains(&r))
                || (noise_fit.a > 0.0 && noise_fit.se_a / noise_fit.a > 0.25)
                || noise_fit.unconstrained_b_z.is_some_and(|z| z < -2.0)
        }
        NoiseFitKind::Flat | NoiseFitKind::Override => {
            s_ratio.map_or(true, |r| !(0.9..=1.1).contains(&r))
        }
    }
}

/// Run the full `focus_map` v1 pipeline on a single Bayer RAW image.
pub fn analyze_image<T: BayerSample>(
    data: &[T],
    width: usize,
    height: usize,
    layout: BayerLayout,
    black_bayer: [f64; 4],
    white_bayer: [f64; 4],
    crop_area: Option<(usize, usize, usize, usize)>,
    af_box: Option<AfBox>,
    ref_stats: &ReferenceStats,
    params: &FocusParams,
) -> Result<FocusAnalysis, String> {
    validate_image_and_params(data, width, height, layout, params)?;

    let half_w = width / 2;
    let half_h = height / 2;
    let cell_sz = params.cell_size_half_res;
    let grid_w = half_w.div_ceil(cell_sz);
    let grid_h = half_h.div_ceil(cell_sz);

    // Steps 2 (pre-fit), 3 (noise fit), 4 (G1/G2 gain mismatch).
    let (noise_fit, mismatch, unclipped_tiles) =
        fit_noise_and_mismatch(data, width, height, layout, black_bayer, white_bayer, params)?;

    let (g1x, g1y) = layout.g1;
    let (g2x, g2y) = layout.g2;
    let black_g1 = black_bayer[g1y * 2 + g1x];
    let black_g2 = black_bayer[g2y * 2 + g2x];
    let g2_scale = if mismatch.equalized {
        1.0 + mismatch.eps
    } else {
        1.0
    };

    // Post-fit clip thresholds: white - 3 * sqrt(a * (white - black) + b).
    let post_thresh = [
        white_bayer[0]
            - params.clip_margin_sigma
                * (noise_fit.a * (white_bayer[0] - black_bayer[0]).max(0.0) + noise_fit.b.max(0.0))
                    .sqrt(),
        white_bayer[1]
            - params.clip_margin_sigma
                * (noise_fit.a * (white_bayer[1] - black_bayer[1]).max(0.0) + noise_fit.b.max(0.0))
                    .sqrt(),
        white_bayer[2]
            - params.clip_margin_sigma
                * (noise_fit.a * (white_bayer[2] - black_bayer[2]).max(0.0) + noise_fit.b.max(0.0))
                    .sqrt(),
        white_bayer[3]
            - params.clip_margin_sigma
                * (noise_fit.a * (white_bayer[3] - black_bayer[3]).max(0.0) + noise_fit.b.max(0.0))
                    .sqrt(),
    ];

    let n_hr = half_w * half_h;
    let mut raw_clip = vec![false; n_hr];
    let mut h_lin = vec![0.0_f64; n_hr];
    let mut anscombe_h = vec![0.0_f64; n_hr];
    let a_half = noise_fit.a.max(1e-6) * 0.5;
    let b_half = noise_fit.b * 0.5;

    for hy in 0..half_h {
        let y0 = hy * 2;
        let row0 = &data[y0 * width..(y0 + 1) * width];
        let row1 = &data[(y0 + 1) * width..(y0 + 2) * width];
        let rows = [row0, row1];
        for hx in 0..half_w {
            let x0 = hx * 2;
            let idx = hy * half_w + hx;
            let s00 = row0[x0].to_f32() as f64;
            let s01 = row0[x0 + 1].to_f32() as f64;
            let s10 = row1[x0].to_f32() as f64;
            let s11 = row1[x0 + 1].to_f32() as f64;
            raw_clip[idx] = s00 >= post_thresh[0]
                || s01 >= post_thresh[1]
                || s10 >= post_thresh[2]
                || s11 >= post_thresh[3];

            let g1 = rows[g1y][x0 + g1x].to_f32() as f64 - black_g1;
            let g2 = (rows[g2y][x0 + g2x].to_f32() as f64 - black_g2) * g2_scale;
            let hl = 0.5 * (g1 + g2);
            h_lin[idx] = hl;
            // H = (2/a') * sqrt(max(a'*x + 3a'^2/8 + b', 0))
            anscombe_h[idx] = (2.0 / a_half)
                * (a_half * hl + 0.375 * a_half * a_half + b_half)
                    .max(0.0)
                    .sqrt();
        }
    }

    let dilated_clip = dilate_mask(&raw_clip, half_w, half_h, params.r_max);

    // Step 5: Gate (texture detector).
    let e_c = compute_coarse_gradient_mag(
        &anscombe_h,
        half_w,
        half_h,
        params.gate_sigma,
        params.parallel_inner,
    );
    drop(anscombe_h);

    let mut flat_ec = Vec::new();
    for t in &unclipped_tiles {
        if !t.is_flat {
            continue;
        }
        let y_start = t.hy0.max(params.r_max);
        let y_end = t.hy1.min(half_h.saturating_sub(params.r_max));
        let x_start = t.hx0.max(params.r_max);
        let x_end = t.hx1.min(half_w.saturating_sub(params.r_max));
        for hy in y_start..y_end {
            for hx in x_start..x_end {
                let idx = hy * half_w + hx;
                if !dilated_clip[idx] {
                    flat_ec.push(e_c[idx]);
                }
            }
        }
    }

    let (s_emp, s_ratio) = if flat_ec.is_empty() {
        (None, None)
    } else {
        flat_ec.sort_unstable_by(f64::total_cmp);
        let se = quantile_sorted(&flat_ec, 0.25) / RAYLEIGH_P25_DIVISOR;
        let sr = se / ref_stats.s_analytic;
        (Some(se), Some(sr))
    };
    let noise_model_suspect = compute_noise_model_suspect(&noise_fit, s_ratio);

    let gate = GateResult {
        s_emp,
        s_analytic: ref_stats.s_analytic,
        s_ratio,
        noise_model_suspect,
    };

    let edge_thresh = params.gate_k * ref_stats.s_analytic;
    let (edge_mask, clumps_per_cell) =
        count_clumps_per_cell(&e_c, &dilated_clip, half_w, half_h, cell_sz, edge_thresh);
    drop(e_c);

    let dilated_edge = dilate_mask(&edge_mask, half_w, half_h, params.gate_dilate_r);
    drop(edge_mask);
    let mut region_r = vec![false; n_hr];
    for i in 0..n_hr {
        region_r[i] = dilated_edge[i] && !dilated_clip[i];
    }
    drop(dilated_edge);

    // Step 6: Bands (linear equalized data).
    let (b0_l, b0_g) = compute_b0_energies(
        data,
        width,
        height,
        layout,
        black_g1,
        black_g2,
        g2_scale,
        params.parallel_inner,
    );
    let b1_l = compute_log_energy(&h_lin, half_w, half_h, params.b1_sigma, params.parallel_inner);
    let b2_l = compute_log_energy(&h_lin, half_w, half_h, params.b2_sigma, params.parallel_inner);
    let b1_g = compute_grad_energy(&h_lin, half_w, half_h, params.b1_sigma, params.parallel_inner);
    let b2_g = compute_grad_energy(&h_lin, half_w, half_h, params.b2_sigma, params.parallel_inner);

    // Step 7 & 8: Per-cell sums and band-pair ratios.
    let n_k = &ref_stats.n_k;
    let a = noise_fit.a;
    let b = noise_fit.b;

    let build_cell = |cell_idx: usize| -> CellData {
        let cx = cell_idx % grid_w;
        let cy = cell_idx / grid_w;
        let hx0 = cx * cell_sz;
        let hy0 = cy * cell_sz;
        let hx1 = (hx0 + cell_sz).min(half_w);
        let hy1 = (hy0 + cell_sz).min(half_h);
        let w_hr = hx1 - hx0;
        let h_hr = hy1 - hy0;

        let clumps = clumps_per_cell[cell_idx];
        let textured = clumps >= params.gate_n_min;
        let mut clip_px = 0usize;
        let mut n_r = 0usize;
        let mut s_g = 0.0_f64;

        let mut s_e = [[0.0_f64; 3]; 2];
        let mut raw_var_sum = [[0.0_f64; 3]; 2];

        for hy in hy0..hy1 {
            let row_off = hy * half_w;
            for hx in hx0..hx1 {
                let p = row_off + hx;
                if dilated_clip[p] {
                    clip_px += 1;
                    continue;
                }
                if !region_r[p] {
                    continue;
                }
                n_r += 1;
                let g_p = h_lin[p];
                s_g += g_p;

                // Local green variance v0_p = max(a*g_p + b, 1e-6); halved for B1/B2 on H_lin.
                let v0_p = (a * g_p + b).max(1e-6);
                let v12_p = 0.5 * v0_p;

                let e_vals = [
                    [b0_l[p], b1_l[p], b2_l[p]],
                    [b0_g[p], b1_g[p], b2_g[p]],
                ];

                for o in 0..2 {
                    for k in 0..3 {
                        let e_p = e_vals[o][k];
                        let nk = n_k[o][k];
                        let vp = if k == 0 { v0_p } else { v12_p };
                        let nv = nk * vp;
                        s_e[o][k] += e_p;
                        // Independent-pixel variance term: 2*(n_k*v_p)^2 + 4*max(e_p - n_k*v_p, 0)*n_k*v_p.
                        raw_var_sum[o][k] += 2.0 * nv * nv + 4.0 * (e_p - nv).max(0.0) * nv;
                    }
                }
            }
        }

        let mut bands = [[BandCellStats::default(); 3]; 2];
        let mut ratios = [[RatioStats::default(); 2]; 2];

        for o in 0..2 {
            let (b_o, r_o) = finalize_order_cell(
                o,
                n_r,
                s_g,
                s_g,
                &s_e[o],
                &raw_var_sum[o],
                a,
                b,
                ref_stats,
                params.z_thresh,
            );
            bands[o] = b_o;
            ratios[o] = r_o;
        }

        CellData {
            cx,
            cy,
            x0: hx0 * 2,
            y0: hy0 * 2,
            w_hr,
            h_hr,
            textured,
            clumps,
            clip_px,
            n_r,
            s_g,
            bands,
            ratios,
        }
    };

    let n_cells = grid_w * grid_h;
    let cells: Vec<CellData> = if params.parallel_inner {
        (0..n_cells).into_par_iter().map(build_cell).collect()
    } else {
        (0..n_cells).map(build_cell).collect()
    };

    let (af_sensor_rect, af_cell_rect) = compute_af_rects(
        af_box,
        crop_area,
        width,
        height,
        grid_w,
        grid_h,
        cell_sz * 2,
    );

    let af_l = compute_af_summary(
        &cells,
        grid_w,
        grid_h,
        a,
        b,
        n_k,
        &ref_stats.rho0_k,
        af_cell_rect,
        params.z_thresh,
        params.z_low,
        Order::L,
    );
    let af_g = compute_af_summary(
        &cells,
        grid_w,
        grid_h,
        a,
        b,
        n_k,
        &ref_stats.rho0_k,
        af_cell_rect,
        params.z_thresh,
        params.z_low,
        Order::G,
    );

    let frame_l = compute_frame_map(
        &cells,
        grid_w,
        grid_h,
        width,
        height,
        crop_area,
        af_sensor_rect,
        params,
        Order::L,
    );
    let frame_g = compute_frame_map(
        &cells,
        grid_w,
        grid_h,
        width,
        height,
        crop_area,
        af_sensor_rect,
        params,
        Order::G,
    );

    Ok(FocusAnalysis {
        width,
        height,
        half_w,
        half_h,
        grid_w,
        grid_h,
        z_thresh: params.z_thresh,
        rho0_k: ref_stats.rho0_k,
        noise_fit,
        mismatch,
        gate,
        cells,
        af: [af_l, af_g],
        frame: [frame_l, frame_g],
    })
}

fn finalize_order_cell(
    o: usize,
    n_r: usize,
    s_g_b0: f64,
    s_g_half: f64,
    s_e: &[f64; 3],
    raw_var: &[f64; 3],
    noise_a: f64,
    noise_b: f64,
    ref_stats: &ReferenceStats,
    z_thresh: f64,
) -> ([BandCellStats; 3], [RatioStats; 2]) {
    let mut bands = [BandCellStats::default(); 3];
    let mut ratios = [RatioStats::default(); 2];
    let n_k = &ref_stats.n_k[o];
    let c_k = &ref_stats.c_k[o];

    for k in 0..3 {
        let scale = if k == 0 { 1.0 } else { 0.5 };
        let s_g_band = if k == 0 { s_g_b0 } else { s_g_half };
        let noise_exp = n_k[k] * scale * (noise_a * s_g_band + noise_b * n_r as f64);
        let p_k = s_e[k] - noise_exp;
        let vsum = c_k[k] * raw_var[k];
        let se_k = vsum.sqrt();
        let z_k = if se_k > 0.0 { p_k / se_k } else { 0.0 };
        bands[k] = BandCellStats {
            s_e: s_e[k],
            p: p_k,
            var_sum: vsum,
            se: se_k,
            z: z_k,
        };
    }

    for k in 0..2 {
        let valid = bands[k + 1].z >= z_thresh;
        let detected = valid && bands[k].z >= z_thresh;
        let (ln_r, se, se_lnr_cov, se_lnr_indep, se_cov_clamped) =
            if detected && bands[k].p > 0.0 && bands[k + 1].p > 0.0 {
                let lr = (bands[k].p / bands[k + 1].p).ln();
                let rk = bands[k].se / bands[k].p;
                let rk1 = bands[k + 1].se / bands[k + 1].p;
                let (se_cov, se_indep, clamped) =
                    se_lnr_with_cov(rk, rk1, ref_stats.rho0_k[o][k]);
                (
                    Some(lr),
                    Some(se_cov),
                    Some(se_cov),
                    Some(se_indep),
                    clamped,
                )
            } else {
                (None, None, None, None, false)
            };
        ratios[k] = RatioStats {
            valid,
            detected,
            ln_r,
            se,
            se_lnr_cov,
            se_lnr_indep,
            se_cov_clamped,
        };
    }

    (bands, ratios)
}

/// Finalize Order G `FocusAnalysis` on CPU from GPU-reduced per-cell accumulators.
///
/// Note: `clumps` and `textured` intentionally approximate 8-connected edge clumps using
/// per-cell `edge_px` (`textured = gc.edge_px >= params.gate_n_min`). This avoids a 45 MB
/// flag readback and 11.4M-pixel CPU BFS, and is safe because `textured` is purely
/// informational and does not affect `lnR`, `SE`, `in_focus`, `af_p75_lnR`, or ranking.
pub fn finalize_gpu_order_g_analysis(
    width: usize,
    height: usize,
    grid_w: usize,
    grid_h: usize,
    noise_fit: NoiseFitResult,
    mismatch: MismatchResult,
    gpu_cells: &[GpuCellAccum],
    crop_rect: Option<CropRect>,
    af_box: Option<AfBoxInput>,
    ref_stats: &ReferenceStats,
    params: &FocusParams,
) -> FocusAnalysis {
    let half_w = width / 2;
    let half_h = height / 2;
    let cell_sz = params.cell_size_half_res;
    let n_cells = grid_w * grid_h;
    let order_g = Order::G.idx();

    let build_cell = |cell_idx: usize| -> CellData {
        let cx = cell_idx % grid_w;
        let cy = cell_idx / grid_w;
        let hx0 = cx * cell_sz;
        let hy0 = cy * cell_sz;
        let hx1 = (hx0 + cell_sz).min(half_w);
        let hy1 = (hy0 + cell_sz).min(half_h);
        let w_hr = hx1.saturating_sub(hx0);
        let h_hr = hy1.saturating_sub(hy0);

        let gc = gpu_cells.get(cell_idx).copied().unwrap_or_default();
        let n_r = gc.n_r as usize;
        let clip_px = gc.clip_px as usize;
        // Intentional GPU approximation: use per-cell `edge_px` in place of 8-connected
        // CPU BFS clumps (avoids 45 MB readback + 11.4M-px BFS; `textured` is purely
        // informational and does not affect lnR, SE, in_focus, af_p75_lnR, or ranking).
        let clumps = gc.edge_px;
        let textured = gc.edge_px >= params.gate_n_min;

        let mut bands = [[BandCellStats::default(); 3]; 2];
        let mut ratios = [[RatioStats::default(); 2]; 2];
        let (b_g, r_g) = finalize_order_cell(
            order_g,
            n_r,
            gc.s_g_b0,
            gc.s_g_half,
            &gc.s_e,
            &gc.raw_var,
            noise_fit.a,
            noise_fit.b,
            ref_stats,
            params.z_thresh,
        );
        bands[order_g] = b_g;
        ratios[order_g] = r_g;

        CellData {
            cx,
            cy,
            x0: hx0 * 2,
            y0: hy0 * 2,
            w_hr,
            h_hr,
            textured,
            clumps,
            clip_px,
            n_r,
            s_g: gc.s_g_half,
            bands,
            ratios,
        }
    };

    let cells: Vec<CellData> = if params.parallel_inner {
        (0..n_cells).into_par_iter().map(build_cell).collect()
    } else {
        (0..n_cells).map(build_cell).collect()
    };

    let (af_sensor_rect, af_cell_rect) = compute_af_rects(
        af_box,
        crop_rect,
        width,
        height,
        grid_w,
        grid_h,
        cell_sz * 2,
    );

    let af_l = compute_af_summary(
        &cells,
        grid_w,
        grid_h,
        noise_fit.a,
        noise_fit.b,
        &ref_stats.n_k,
        &ref_stats.rho0_k,
        af_cell_rect,
        params.z_thresh,
        params.z_low,
        Order::L,
    );
    let af_g = compute_af_summary(
        &cells,
        grid_w,
        grid_h,
        noise_fit.a,
        noise_fit.b,
        &ref_stats.n_k,
        &ref_stats.rho0_k,
        af_cell_rect,
        params.z_thresh,
        params.z_low,
        Order::G,
    );

    let frame_l = compute_frame_map(
        &cells,
        grid_w,
        grid_h,
        width,
        height,
        crop_rect,
        af_sensor_rect,
        params,
        Order::L,
    );
    let frame_g = compute_frame_map(
        &cells,
        grid_w,
        grid_h,
        width,
        height,
        crop_rect,
        af_sensor_rect,
        params,
        Order::G,
    );

    let noise_model_suspect = match noise_fit.kind {
        NoiseFitKind::Envelope => {
            (noise_fit.a > 0.0 && noise_fit.se_a / noise_fit.a > 0.25)
                || noise_fit.unconstrained_b_z.is_some_and(|z| z < -2.0)
        }
        NoiseFitKind::Flat | NoiseFitKind::Override => false,
    };
    let gate = GateResult {
        s_emp: None,
        s_analytic: ref_stats.s_analytic,
        s_ratio: None,
        noise_model_suspect,
    };

    FocusAnalysis {
        width,
        height,
        half_w,
        half_h,
        grid_w,
        grid_h,
        z_thresh: params.z_thresh,
        rho0_k: ref_stats.rho0_k,
        noise_fit,
        mismatch,
        gate,
        cells,
        af: [af_l, af_g],
        frame: [frame_l, frame_g],
    }
}

/// Assign tie-group IDs (`1, 2, ...` in descending rank order) to `(lnR, SE)` items
/// with cross-photo scale uncertainty `sigma_scale` using recursive vs-leader peeling.
///
/// Starting from the highest-ranked remaining item (leader), every remaining item `i` with
/// `|lnR_leader - lnR_i| < 3 * sqrt(SE_leader^2 + SE_i^2 + sigma_scale^2)` joins the current tier.
/// Assigned items are removed and the next tier peels from the remaining items.
pub fn assign_tie_groups_with_scale(items: &[(f64, f64)], sigma_scale: f64) -> Vec<usize> {
    let n = items.len();
    if n == 0 {
        return Vec::new();
    }
    let mut remaining: Vec<usize> = (0..n).collect();
    remaining.sort_by(|&i, &j| items[j].0.total_cmp(&items[i].0));

    let mut group_id = vec![0usize; n];
    let mut tier = 0usize;

    while !remaining.is_empty() {
        tier += 1;
        let leader = remaining[0];
        let (l_lead, s_lead) = items[leader];
        group_id[leader] = tier;

        let mut next_remaining = Vec::with_capacity(remaining.len().saturating_sub(1));
        for &idx in &remaining[1..] {
            let (l_i, s_i) = items[idx];
            let thresh = TIE_GROUP_SE_MULT * se_tot_pair(s_lead, s_i, sigma_scale);
            if (l_lead - l_i).abs() < thresh {
                group_id[idx] = tier;
            } else {
                next_remaining.push(idx);
            }
        }
        remaining = next_remaining;
    }

    group_id
}

/// Assign tie-group IDs (`1, 2, ...` in descending rank order) to `(lnR, SE)` items.
///
/// Uses recursive vs-leader peeling with `sigma_scale = 0.0`.
pub fn assign_tie_groups(items: &[(f64, f64)]) -> Vec<usize> {
    assign_tie_groups_with_scale(items, 0.0)
}

/// Pairwise total SE: `sqrt(se_tot_i^2 + se_tot_j^2 + sigma_scale^2)`.
#[inline]
pub fn se_tot_pair(se_tot_i: f64, se_tot_j: f64, sigma_scale: f64) -> f64 {
    (se_tot_i * se_tot_i + se_tot_j * se_tot_j + sigma_scale * sigma_scale).sqrt()
}

/// Pairwise comparison label with `(provisional)` suffix:
/// `"different (provisional)"` iff `|lnR_i - lnR_j| >= 3 * se_tot_pair_val`,
/// else `"tie (provisional)"`.
#[inline]
pub fn pairwise_label_provisional(
    ln_r_i: f64,
    ln_r_j: f64,
    se_tot_pair_val: f64,
) -> &'static str {
    if (ln_r_i - ln_r_j).abs() >= TIE_GROUP_SE_MULT * se_tot_pair_val {
        "different (provisional)"
    } else {
        "tie (provisional)"
    }
}

fn file_basename(path: &str) -> &str {
    Path::new(path.trim())
        .file_name()
        .and_then(|s| s.to_str())
        .unwrap_or_else(|| path.trim())
}

/// Parse a `--groups <tsv>` table with columns `file`, `fnumber`, `eye` (`1`/`0`),
/// keyed by file basename.
pub fn parse_groups_tsv(content: &str) -> Result<BTreeMap<String, GroupFileEntry>, String> {
    let mut lines = content
        .lines()
        .enumerate()
        .filter(|(_, l)| {
            let t = l.trim();
            !t.is_empty() && !t.starts_with('#')
        });

    let (_, header_line) = lines
        .next()
        .ok_or_else(|| "Groups file is empty".to_string())?;
    let headers: Vec<&str> = header_line.split('\t').map(|s| s.trim()).collect();

    let find_col = |name: &str| -> Result<usize, String> {
        headers
            .iter()
            .position(|&h| h == name)
            .ok_or_else(|| format!("Groups file missing required column '{name}'"))
    };

    let idx_file = find_col("file")?;
    let idx_fnumber = find_col("fnumber")?;
    let idx_eye = find_col("eye")?;

    let mut map = BTreeMap::new();
    for (line_idx, line) in lines {
        let fields: Vec<&str> = line.split('\t').collect();
        if fields.len() < headers.len() {
            return Err(format!(
                "Groups line {} has {} columns, expected {}",
                line_idx + 1,
                fields.len(),
                headers.len()
            ));
        }

        let raw_file = fields[idx_file].trim();
        if raw_file.is_empty() {
            return Err(format!("Groups line {} has empty 'file' column", line_idx + 1));
        }
        let basename = file_basename(raw_file).to_string();

        let eye = match fields[idx_eye].trim() {
            "1" => true,
            "0" => false,
            other => {
                return Err(format!(
                    "Groups line {} has invalid eye '{other}': expected 1 or 0",
                    line_idx + 1
                ));
            }
        };

        let fnumber = fields[idx_fnumber].trim().to_string();
        if eye && fnumber.is_empty() {
            return Err(format!(
                "Groups line {} has empty 'fnumber' for eye=1 file '{}'",
                line_idx + 1,
                basename
            ));
        }

        if map.contains_key(&basename) {
            return Err(format!("Duplicate file '{basename}' in groups file"));
        }

        map.insert(
            basename.clone(),
            GroupFileEntry {
                file: basename,
                fnumber,
                eye,
            },
        );
    }

    Ok(map)
}

/// Rank photos within `(eye=1, FNumber)` groups using covariance+jackknife SE (`se_tot`)
/// and cross-photo scale uncertainty `sigma_scale`.
pub fn rank_groups(
    file_names: &[String],
    analyses: &[Option<&FocusAnalysis>],
    groups: Option<&BTreeMap<String, GroupFileEntry>>,
    order: Order,
    sigma_scale: f64,
) -> GroupRankingResult {
    let o = order.idx();
    let n = file_names.len();
    let mut file_results: Vec<GroupFileResult> = Vec::with_capacity(n);

    let Some(gmap) = groups else {
        for _ in 0..n {
            file_results.push(GroupFileResult::unranked(None, RankReason::NoGroupsFile));
        }
        return GroupRankingResult {
            files: file_results,
            pairs: Vec::new(),
        };
    };

    let mut fnumber_groups: BTreeMap<String, Vec<usize>> = BTreeMap::new();
    for i in 0..n {
        let base = file_basename(&file_names[i]);
        let Some(g_entry) = gmap.get(base) else {
            file_results.push(GroupFileResult::unranked(None, RankReason::NotInGroupsFile));
            continue;
        };
        if !g_entry.eye {
            file_results.push(GroupFileResult::unranked(None, RankReason::NotEye));
            continue;
        }
        let group_key = g_entry.fnumber.clone();
        let Some(an) = analyses.get(i).copied().flatten() else {
            file_results.push(GroupFileResult::unranked(
                Some(group_key),
                RankReason::AnalysisError,
            ));
            continue;
        };
        if an.af[o].jk_insufficient {
            file_results.push(GroupFileResult::unranked(
                Some(group_key),
                RankReason::JkInsufficient,
            ));
            continue;
        }
        file_results.push(GroupFileResult::unranked(
            Some(group_key.clone()),
            RankReason::NoCommonPair,
        ));
        fnumber_groups.entry(group_key).or_default().push(i);
    }

    let mut pairs = Vec::new();

    for (group_key, mut member_indices) in fnumber_groups {
        loop {
            if member_indices.len() < 2 {
                for &idx in &member_indices {
                    file_results[idx].rank_reason = Some(RankReason::SingleInGroup);
                }
                break;
            }

            let is_common = |k: usize| -> bool {
                member_indices.iter().all(|&idx| {
                    let Some(an) = analyses[idx] else {
                        return false;
                    };
                    let Some(rect) = an.af[o].af_cell_rect else {
                        return false;
                    };
                    let x1 = rect.x.saturating_add(rect.w).min(an.grid_w);
                    let y1 = rect.y.saturating_add(rect.h).min(an.grid_h);
                    let mut p1 = 0.0_f64;
                    let mut var1 = 0.0_f64;
                    for cy in rect.y.min(an.grid_h)..y1 {
                        for cx in rect.x.min(an.grid_w)..x1 {
                            let c = &an.cells[cy * an.grid_w + cx];
                            p1 += c.bands[o][k + 1].p;
                            var1 += c.bands[o][k + 1].var_sum;
                        }
                    }
                    let se1 = var1.sqrt();
                    se1 > 0.0 && (p1 / se1) >= an.z_thresh
                })
            };

            let common_pair = if is_common(0) {
                Some(0)
            } else if is_common(1) {
                Some(1)
            } else {
                None
            };

            let Some(kc) = common_pair else {
                for &idx in &member_indices {
                    file_results[idx].rank_reason = Some(RankReason::NoCommonPair);
                }
                break;
            };

            struct DetectedEval {
                file_idx: usize,
                ln_r: f64,
                se_indep: f64,
                se_cov: f64,
                sigma_jk: f64,
                se_tot: f64,
                p75_ln_r: Option<f64>,
            }

            let mut detected_evals: Vec<DetectedEval> = Vec::with_capacity(member_indices.len());
            let mut not_detected_evals: Vec<(usize, Option<f64>)> = Vec::new();
            let mut removed_jk: Vec<usize> = Vec::new();

            for &idx in &member_indices {
                let Some(an) = analyses[idx] else {
                    continue;
                };
                let Some(rect) = an.af[o].af_cell_rect else {
                    continue;
                };
                let x1 = rect.x.saturating_add(rect.w).min(an.grid_w);
                let y1 = rect.y.saturating_add(rect.h).min(an.grid_h);

                let mut p0 = 0.0_f64;
                let mut p1 = 0.0_f64;
                let mut var0 = 0.0_f64;
                let mut var1 = 0.0_f64;

                for cy in rect.y.min(an.grid_h)..y1 {
                    for cx in rect.x.min(an.grid_w)..x1 {
                        let c = &an.cells[cy * an.grid_w + cx];
                        p0 += c.bands[o][kc].p;
                        p1 += c.bands[o][kc + 1].p;
                        var0 += c.bands[o][kc].var_sum;
                        var1 += c.bands[o][kc + 1].var_sum;
                    }
                }

                let se0 = var0.sqrt();
                let z0 = if se0 > 0.0 { p0 / se0 } else { 0.0 };

                let (af_p75, _, _, _) =
                    compute_af_p75(&an.cells, an.grid_w, an.grid_h, rect, order, kc);

                if z0 >= an.z_thresh && p0 > 0.0 && p1 > 0.0 {
                    let se1 = var1.sqrt();
                    let ln_r = (p0 / p1).ln();
                    let rk0 = se0 / p0;
                    let rk1 = se1 / p1;
                    let (se_cov, se_indep, _) =
                        se_lnr_with_cov(rk0, rk1, an.rho0_k[o][kc]);
                    let sigma_jk = if an.af[o].aggregate.pair == Some(kc) {
                        an.af[o].sigma_jk
                    } else {
                        af_jackknife_sigma(an, order, kc)
                    };
                    let Some(sjk) = sigma_jk else {
                        removed_jk.push(idx);
                        continue;
                    };
                    let se_tot = se_tot_photo(se_cov, sjk);
                    detected_evals.push(DetectedEval {
                        file_idx: idx,
                        ln_r,
                        se_indep,
                        se_cov,
                        sigma_jk: sjk,
                        se_tot,
                        p75_ln_r: af_p75,
                    });
                } else {
                    not_detected_evals.push((idx, af_p75));
                }
            }

            if !removed_jk.is_empty() {
                for &idx in &removed_jk {
                    file_results[idx].rank_reason = Some(RankReason::JkInsufficient);
                }
                member_indices.retain(|idx| !removed_jk.contains(idx));
                continue;
            }

            detected_evals.sort_by(|a, b| b.ln_r.total_cmp(&a.ln_r));

            let tie_items: Vec<(f64, f64)> = detected_evals
                .iter()
                .map(|e| (e.ln_r, e.se_tot))
                .collect();
            let tie_groups = assign_tie_groups_with_scale(&tie_items, sigma_scale);
            let max_group = tie_groups.iter().copied().max().unwrap_or(0);

            for (rank_idx, ev) in detected_evals.iter().enumerate() {
                let tg = tie_groups[rank_idx];
                let res = &mut file_results[ev.file_idx];
                res.common_pair = Some(kc);
                res.state = RegionState::Detected;
                res.common_ln_r = Some(ev.ln_r);
                res.common_se_indep = Some(ev.se_indep);
                res.common_se_cov = Some(ev.se_cov);
                res.common_sigma_jk = Some(ev.sigma_jk);
                res.common_se_tot = Some(ev.se_tot);
                res.common_p75_ln_r = ev.p75_ln_r;
                res.rank = Some(rank_idx + 1);
                res.tie_group = Some(tg);
                res.grp_tie_label = Some(format!("tie_group {tg} (provisional)"));
                res.rank_reason = None;
            }

            let lowest_rank = detected_evals.len() + 1;
            let nd_tie_group = max_group + 1;
            for &(file_idx, p75_ln_r) in &not_detected_evals {
                let res = &mut file_results[file_idx];
                res.common_pair = Some(kc);
                res.state = RegionState::NotDetected;
                res.common_ln_r = None;
                res.common_se_indep = None;
                res.common_se_cov = None;
                res.common_sigma_jk = None;
                res.common_se_tot = None;
                res.common_p75_ln_r = p75_ln_r;
                res.rank = Some(lowest_rank);
                res.tie_group = Some(nd_tie_group);
                res.grp_tie_label = Some("not detected (provisional)".to_string());
                res.rank_reason = None;
            }

            let mut ordered: Vec<(usize, Option<f64>, Option<f64>)> =
                Vec::with_capacity(detected_evals.len() + not_detected_evals.len());
            for e in &detected_evals {
                ordered.push((e.file_idx, Some(e.ln_r), Some(e.se_tot)));
            }
            for &(file_idx, _) in &not_detected_evals {
                ordered.push((file_idx, None, None));
            }

            for a in 0..ordered.len() {
                for b in (a + 1)..ordered.len() {
                    let (file_idx_a, ln_r_a, se_tot_a) = ordered[a];
                    let (file_idx_b, ln_r_b, se_tot_b) = ordered[b];
                    let fa = file_basename(&file_names[file_idx_a]).to_string();
                    let fb = file_basename(&file_names[file_idx_b]).to_string();
                    match (ln_r_a, se_tot_a, ln_r_b, se_tot_b) {
                        (Some(la), Some(sa), Some(lb), Some(sb)) => {
                            let se_pair = se_tot_pair(sa, sb, sigma_scale);
                            let label = pairwise_label_provisional(la, lb, se_pair).to_string();
                            pairs.push(PairwiseComparisonRow {
                                group: group_key.clone(),
                                file_i: fa,
                                file_j: fb,
                                ln_r_i: Some(la),
                                ln_r_j: Some(lb),
                                dln_r: Some(la - lb),
                                se_tot_pair: Some(se_pair),
                                label,
                            });
                        }
                        _ => {
                            pairs.push(PairwiseComparisonRow {
                                group: group_key.clone(),
                                file_i: fa,
                                file_j: fb,
                                ln_r_i: ln_r_a,
                                ln_r_j: ln_r_b,
                                dln_r: None,
                                se_tot_pair: None,
                                label: "not detected (provisional)".to_string(),
                            });
                        }
                    }
                }
            }

            break;
        }
    }

    GroupRankingResult {
        files: file_results,
        pairs,
    }
}

/// Step 12: Multi-file comparison on common pair `k_c` for one derivative order.
pub fn compare_files(analyses: &[Option<&FocusAnalysis>], order: Order) -> MultiFileComparison {
    let o = order.idx();
    let valid_analyses: Vec<(usize, &FocusAnalysis)> = analyses
        .iter()
        .enumerate()
        .filter_map(|(i, a)| a.map(|an| (i, an)))
        .collect();

    if valid_analyses.is_empty() {
        return MultiFileComparison {
            common_pair: None,
            entries: vec![None; analyses.len()],
        };
    }

    let is_common = |k: usize| -> bool {
        valid_analyses.iter().all(|&(_, an)| {
            let Some(rect) = an.af[o].af_cell_rect else {
                return false;
            };
            let x1 = rect.x.saturating_add(rect.w).min(an.grid_w);
            let y1 = rect.y.saturating_add(rect.h).min(an.grid_h);
            let mut p1 = 0.0_f64;
            let mut var1 = 0.0_f64;
            for cy in rect.y.min(an.grid_h)..y1 {
                for cx in rect.x.min(an.grid_w)..x1 {
                    let c = &an.cells[cy * an.grid_w + cx];
                    p1 += c.bands[o][k + 1].p;
                    var1 += c.bands[o][k + 1].var_sum;
                }
            }
            let se1 = var1.sqrt();
            se1 > 0.0 && (p1 / se1) >= an.z_thresh
        })
    };

    let common_pair = if is_common(0) {
        Some(0)
    } else if is_common(1) {
        Some(1)
    } else {
        None
    };

    let Some(kc) = common_pair else {
        return MultiFileComparison {
            common_pair: None,
            entries: vec![None; analyses.len()],
        };
    };

    let mut entries: Vec<Option<FileComparisonEntry>> = vec![None; analyses.len()];
    let mut detected_list: Vec<(usize, f64, f64)> = Vec::new();
    let mut not_detected_indices: Vec<usize> = Vec::new();

    for &(file_idx, an) in &valid_analyses {
        let Some(rect) = an.af[o].af_cell_rect else {
            continue;
        };
        let x1 = rect.x.saturating_add(rect.w).min(an.grid_w);
        let y1 = rect.y.saturating_add(rect.h).min(an.grid_h);

        let mut p0 = 0.0_f64;
        let mut p1 = 0.0_f64;
        let mut var0 = 0.0_f64;
        let mut var1 = 0.0_f64;

        for cy in rect.y.min(an.grid_h)..y1 {
            for cx in rect.x.min(an.grid_w)..x1 {
                let c = &an.cells[cy * an.grid_w + cx];
                p0 += c.bands[o][kc].p;
                p1 += c.bands[o][kc + 1].p;
                var0 += c.bands[o][kc].var_sum;
                var1 += c.bands[o][kc + 1].var_sum;
            }
        }

        let se0 = var0.sqrt();
        let se1 = var1.sqrt();
        let z0 = if se0 > 0.0 { p0 / se0 } else { 0.0 };

        let (af_p75, _, _, _) =
            compute_af_p75(&an.cells, an.grid_w, an.grid_h, rect, order, kc);

        if z0 >= an.z_thresh && p0 > 0.0 && p1 > 0.0 {
            let ln_r = (p0 / p1).ln();
            let rk0 = se0 / p0;
            let rk1 = se1 / p1;
            let (se_ln_r, _, _) = se_lnr_with_cov(rk0, rk1, an.rho0_k[o][kc]);
            detected_list.push((file_idx, ln_r, se_ln_r));
            entries[file_idx] = Some(FileComparisonEntry {
                af_ln_r: Some(ln_r),
                af_se: Some(se_ln_r),
                af_p75_ln_r: af_p75,
                state: RegionState::Detected,
                rank: None,
                tie_group: None,
            });
        } else {
            not_detected_indices.push(file_idx);
            entries[file_idx] = Some(FileComparisonEntry {
                af_ln_r: None,
                af_se: None,
                af_p75_ln_r: af_p75,
                state: RegionState::NotDetected,
                rank: None,
                tie_group: None,
            });
        }
    }

    // Rank detected files descending by AF aggregate lnR.
    detected_list.sort_by(|a, b| b.1.total_cmp(&a.1));
    let tie_items: Vec<(f64, f64)> = detected_list.iter().map(|&(_, l, s)| (l, s)).collect();
    let tie_groups = assign_tie_groups(&tie_items);
    let max_group = tie_groups.iter().copied().max().unwrap_or(0);

    for (rank_idx, &(file_idx, _, _)) in detected_list.iter().enumerate() {
        if let Some(ref mut e) = entries[file_idx] {
            e.rank = Some(rank_idx + 1);
            e.tie_group = Some(tie_groups[rank_idx]);
        }
    }

    let base_rank = detected_list.len() + 1;
    for file_idx in not_detected_indices {
        if let Some(ref mut e) = entries[file_idx] {
            e.rank = Some(base_rank);
            e.tie_group = Some(max_group + 1);
        }
    }

    MultiFileComparison {
        common_pair: Some(kc),
        entries,
    }
}

/// Coarse sharpness grade derived from a sharpness percentage.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum SharpnessGrade {
    Sharp,
    Soft,
    Oof,
}

/// 6-tier Focus Sharpness spectrum aligned with Obsidian Studio Section C.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum SharpnessTier {
    Peak,
    Optimal,
    Acceptable,
    Soft,
    DiffractionSoft,
    Oof,
}

impl SharpnessTier {
    #[inline]
    pub fn subtitle(self) -> &'static str {
        match self {
            Self::Peak => "Peak contrast",
            Self::Optimal => "Balanced acuity",
            Self::Acceptable => "Moderate acuity",
            Self::Soft => "Reduced contrast",
            Self::DiffractionSoft => "Low micro-contrast",
            Self::Oof => "Severe OOF",
        }
    }
}

/// Maps a sharpness percentage to the 6-tier spectrum (`90 / 75 / 60 / 45 / 30`).
pub fn sharpness_tier_from_percent(pct: u8) -> SharpnessTier {
    match pct {
        90.. => SharpnessTier::Peak,
        75.. => SharpnessTier::Optimal,
        60.. => SharpnessTier::Acceptable,
        45.. => SharpnessTier::Soft,
        30.. => SharpnessTier::DiffractionSoft,
        _ => SharpnessTier::Oof,
    }
}

/// Maps an AF `ln(r)` value to a sharpness percentage in `0..=100`.
///
/// Non-finite input maps to `0`. Values `>= 0.0` map to `100`; `<= -1.0` map to `0`.
pub fn sharpness_percent_from_ln_r(af_ln_r: f32) -> u8 {
    if !af_ln_r.is_finite() {
        return 0;
    }
    ((1.0 + af_ln_r) * 100.0).clamp(0.0, 100.0).round() as u8
}

/// Maps a frame-heatmap `ln(r)` value to a sharpness percentage in `0..=100` according to
/// the active `frame_pair`: pair 0 (`b0/b1`) maps `[-1.0, 0.0] -> [0, 100]`, whereas pair 1
/// (`b1/b2`, calibrated via synthetic blur ladder) maps `[0.15, 0.85] -> [0, 100]`.
pub fn sharpness_percent_for_pair(ln_r: f32, frame_pair: Option<usize>) -> u8 {
    if !ln_r.is_finite() {
        return 0;
    }
    match frame_pair {
        Some(1) => (((ln_r - 0.15) / 0.70) * 100.0).clamp(0.0, 100.0).round() as u8,
        _ => sharpness_percent_from_ln_r(ln_r),
    }
}

/// Maps a sharpness percentage to a grade: `>= 80` Sharp, `>= 55` Soft, else Oof.
pub fn sharpness_grade_from_percent(pct: u8) -> SharpnessGrade {
    match pct {
        80.. => SharpnessGrade::Sharp,
        55.. => SharpnessGrade::Soft,
        _ => SharpnessGrade::Oof,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn sharpness_percent_known_values() {
        assert_eq!(sharpness_percent_from_ln_r(-0.06), 94);
        assert_eq!(sharpness_percent_from_ln_r(-0.20), 80);
        assert_eq!(sharpness_percent_from_ln_r(-0.62), 38);
    }

    #[test]
    fn sharpness_percent_bounds_and_non_finite() {
        assert_eq!(sharpness_percent_from_ln_r(0.0), 100);
        assert_eq!(sharpness_percent_from_ln_r(0.5), 100);
        assert_eq!(sharpness_percent_from_ln_r(-1.0), 0);
        assert_eq!(sharpness_percent_from_ln_r(-5.0), 0);
        assert_eq!(sharpness_percent_from_ln_r(f32::NAN), 0);
        assert_eq!(sharpness_percent_from_ln_r(f32::INFINITY), 0);
        assert_eq!(sharpness_percent_from_ln_r(f32::NEG_INFINITY), 0);
    }

    #[test]
    fn sharpness_grade_boundaries() {
        assert_eq!(sharpness_grade_from_percent(100), SharpnessGrade::Sharp);
        assert_eq!(sharpness_grade_from_percent(80), SharpnessGrade::Sharp);
        assert_eq!(sharpness_grade_from_percent(79), SharpnessGrade::Soft);
        assert_eq!(sharpness_grade_from_percent(55), SharpnessGrade::Soft);
        assert_eq!(sharpness_grade_from_percent(54), SharpnessGrade::Oof);
        assert_eq!(sharpness_grade_from_percent(0), SharpnessGrade::Oof);
    }

    #[test]
    fn sharpness_tier_boundaries() {
        assert_eq!(sharpness_tier_from_percent(100), SharpnessTier::Peak);
        assert_eq!(sharpness_tier_from_percent(90), SharpnessTier::Peak);
        assert_eq!(sharpness_tier_from_percent(89), SharpnessTier::Optimal);
        assert_eq!(sharpness_tier_from_percent(75), SharpnessTier::Optimal);
        assert_eq!(sharpness_tier_from_percent(74), SharpnessTier::Acceptable);
        assert_eq!(sharpness_tier_from_percent(60), SharpnessTier::Acceptable);
        assert_eq!(sharpness_tier_from_percent(59), SharpnessTier::Soft);
        assert_eq!(sharpness_tier_from_percent(45), SharpnessTier::Soft);
        assert_eq!(
            sharpness_tier_from_percent(44),
            SharpnessTier::DiffractionSoft
        );
        assert_eq!(
            sharpness_tier_from_percent(30),
            SharpnessTier::DiffractionSoft
        );
        assert_eq!(sharpness_tier_from_percent(29), SharpnessTier::Oof);
        assert_eq!(sharpness_tier_from_percent(0), SharpnessTier::Oof);
    }
    use crate::synth::{
        add_sensor_noise, blur_separable, generate_multilevel_flat, Iso, BLACK_LEVEL, HEIGHT,
        MAX_DN, WIDTH,
    };

    #[test]
    fn noise_gains_match_analytic_within_one_percent() {
        let params = FocusParams::default();
        let ref_stats = compute_reference_stats(&params).expect("ref stats");
        for o in 0..2 {
            for k in 0..3 {
                let num = ref_stats.n_k[o][k];
                let ana = ref_stats.n_k_analytic[o][k];
                let rel_err = (num - ana).abs() / ana;
                assert!(
                    rel_err < 0.01,
                    "Order {} B{}: numeric n_k={num:.6} vs analytic={ana:.6} (rel_err={rel_err:.4})",
                    if o == 0 { "L" } else { "G" },
                    k
                );
            }
        }
    }

    #[test]
    fn wls_noise_fit_recovers_a_and_b_for_both_isos() {
        let params = FocusParams::default();
        let layout = BayerLayout::rggb();
        let black = [BLACK_LEVEL as f64; 4];
        let white = [MAX_DN as f64; 4];

        for (iso, seed) in [(Iso::Iso64, 11u64), (Iso::Iso500, 29u64)] {
            let img = generate_multilevel_flat(iso, seed);
            let (fit, _, _) =
                fit_noise_and_mismatch(&img, WIDTH, HEIGHT, layout, black, white, &params)
                    .expect("noise fit");
            let a_true = iso.a() as f64;
            // Integer DN rounding adds 1/12 DN^2 per sample: Var(d) gains 2/12, v = Var(d)/2 gains 1/12,
            // so b_eff = b + 1/12.
            let b_true = iso.b() as f64 + 1.0 / 12.0;
            assert_eq!(fit.kind, NoiseFitKind::Flat);
            assert!(
                (fit.a - a_true).abs() / a_true < 0.05,
                "{:?}: fitted a={:.4} vs true={a_true:.4}",
                iso,
                fit.a
            );
            assert!(
                (fit.b - b_true).abs() <= 1.96 * fit.se_b,
                "{:?}: b_true={b_true:.3} outside 95% CI [{:.3}, {:.3}] (b={:.3}, se_b={:.3})",
                iso,
                fit.b - 1.96 * fit.se_b,
                fit.b + 1.96 * fit.se_b,
                fit.b,
                fit.se_b
            );
        }
    }

    #[test]
    fn clip_mask_removes_dilated_neighborhood_from_sums() {
        let params = FocusParams::default();
        let ref_stats = compute_reference_stats(&params).expect("ref stats");
        let layout = BayerLayout::rggb();
        let black = [BLACK_LEVEL as f64; 4];
        let white = [MAX_DN as f64; 4];

        // Multi-level flat left 256 px, slanted-like step on right with one clipped Bayer cell.
        let mut rad = vec![0.0_f32; WIDTH * HEIGHT];
        for y in 0..HEIGHT {
            let band = (y / 256).min(3);
            let cal = crate::synth::CALIB_LEVELS[band];
            for x in 0..256 {
                rad[y * WIDTH + x] = cal;
            }
            for x in 672..WIDTH {
                rad[y * WIDTH + x] = 4800.0;
            }
        }
        let mut img = add_sensor_noise(&rad, Iso::Iso64, 7);
        // Place one clipped sample in cell (cx=10, cy=8) => sensor (672, 544) (inside edge!).
        let clip_x = 672usize;
        let clip_y = 544usize;
        img[clip_y * WIDTH + clip_x] = MAX_DN as u16;

        let analysis = analyze_image(
            &img,
            WIDTH,
            HEIGHT,
            layout,
            black,
            white,
            None,
            None,
            &ref_stats,
            &params,
        )
        .expect("analysis");

        // Cell (cx=10, cy=8) starts at sensor (640, 512), half-res (320, 256).
        // Clipped pixel at half-res (336, 272) dilated by r_max=6 covers 13x13 = 169 px inside this cell!
        let cell = &analysis.cells[8 * analysis.grid_w + 10];
        assert_eq!(cell.clip_px, 169);
        assert!(cell.n_r <= 32 * 32 - 169);
    }

    #[test]
    fn ratio_monotonicity_on_noiseless_edge_both_orders() {
        let mut params = FocusParams::default();
        params.parallel_inner = false;
        // Right side is noiseless (integer rounding only): var = 1/12 DN^2 per sample, so (a, b) = (1e-6, 1/12).
        params.noise_override = Some((1e-6, 1.0 / 12.0));
        let ref_stats = compute_reference_stats(&params).expect("ref stats");
        let layout = BayerLayout::rggb();
        let black = [BLACK_LEVEL as f64; 4];
        let white = [MAX_DN as f64; 4];

        let blurs = [0.6_f32, 0.9, 1.2, 1.6, 2.0];
        let mut l_vals = Vec::new();
        let mut g_vals = Vec::new();

        for &sigma in &blurs {
            // Slanted 5-deg edge on right half + tiny deterministic noise on calibration bands so noise fit works.
            let mut rad = vec![0.0_f32; WIDTH * HEIGHT];
            let angle = 5.0_f64.to_radians();
            let cos_a = angle.cos();
            let sin_a = angle.sin();
            for y in 0..HEIGHT {
                for x in 320..WIDTH {
                    let d = (x as f64 - 672.0) * cos_a + (y as f64 - 512.0) * sin_a;
                    if d >= 0.0 {
                        rad[y * WIDTH + x] = 4800.0;
                    }
                }
            }
            let mut blurred = blur_separable(&rad, WIDTH, HEIGHT, sigma);
            // Put calibration bands in x < 256 with known ISO64 noise, keep right side noiseless.
            let cal_img = generate_multilevel_flat(Iso::Iso64, 42);
            let mut img = vec![0u16; WIDTH * HEIGHT];
            for y in 0..HEIGHT {
                for x in 0..256 {
                    img[y * WIDTH + x] = cal_img[y * WIDTH + x];
                }
                for x in 256..WIDTH {
                    blurred[y * WIDTH + x] = blurred[y * WIDTH + x].max(0.0);
                    img[y * WIDTH + x] = (blurred[y * WIDTH + x] + BLACK_LEVEL).round() as u16;
                }
            }

            let an = analyze_image(
                &img,
                WIDTH,
                HEIGHT,
                layout,
                black,
                white,
                None,
                None,
                &ref_stats,
                &params,
            )
            .expect("analysis");

            let rect = CellRect::new(6, 1, 9, 14);
            let rl = region_stats(&an, rect, Order::L);
            let rg = region_stats(&an, rect, Order::G);
            l_vals.push(rl.ln_r.expect("L detected"));
            g_vals.push(rg.ln_r.expect("G detected"));
        }

        for w in l_vals.windows(2) {
            assert!(w[1] < w[0], "Order L not monotonic: {:?}", l_vals);
        }
        for w in g_vals.windows(2) {
            assert!(w[1] < w[0], "Order G not monotonic: {:?}", g_vals);
        }
    }

    #[test]
    fn tie_groups_vs_leader_peeling_breaks_chains() {
        // Items sorted descending by lnR:
        // 1: (5.00, 0.10) -> Tier 1 leader (A)
        // 5: (4.70, 0.10) -> |5.00 - 4.70| = 0.30 < 3*sqrt(0.02)=0.424 -> Tier 1 (B ties A)
        // 3: (4.35, 0.10) -> |5.00 - 4.35| = 0.65 >= 0.424 -> NOT Tier 1 even though B ties C (|4.70-4.35|=0.35 < 0.424)
        //                   -> becomes Tier 2 leader (C)
        // 0: (3.00, 0.05) -> Tier 3 leader
        // 4: (2.90, 0.05) -> |3.00 - 2.90| = 0.10 < 3*sqrt(0.005)=0.212 -> Tier 3
        // 2: (1.00, 0.05) -> Tier 4
        let items = vec![
            (3.00, 0.05),
            (5.00, 0.10),
            (1.00, 0.05),
            (4.35, 0.10),
            (2.90, 0.05),
            (4.70, 0.10),
        ];
        let groups = assign_tie_groups(&items);
        assert_eq!(groups[1], 1);
        assert_eq!(groups[5], 1);
        assert_eq!(groups[3], 2);
        assert_eq!(groups[0], 3);
        assert_eq!(groups[4], 3);
        assert_eq!(groups[2], 4);
    }

    #[test]
    fn compute_gate_sweep_data_validates_inputs() {
        let params = FocusParams::default();
        let ref_stats = compute_reference_stats(&params).expect("ref stats");
        let layout = BayerLayout::rggb();
        let black = [BLACK_LEVEL as f64; 4];
        let white = [MAX_DN as f64; 4];
        let buf = vec![BLACK_LEVEL as u16; 128 * 128];

        assert!(compute_gate_sweep_data(&buf, 64, 128, layout, black, white, &ref_stats, &params).is_err());
        assert!(compute_gate_sweep_data(&buf, 128, 64, layout, black, white, &ref_stats, &params).is_err());
        assert!(compute_gate_sweep_data(&buf[..100], 128, 128, layout, black, white, &ref_stats, &params).is_err());

        let mut bad_tile = params;
        bad_tile.tile_cells = 1;
        assert!(compute_gate_sweep_data(&buf, 128, 128, layout, black, white, &ref_stats, &bad_tile).is_err());

        let mut bad_cell = params;
        bad_cell.cell_size_half_res = 0;
        assert!(compute_gate_sweep_data(&buf, 128, 128, layout, black, white, &ref_stats, &bad_cell).is_err());
    }

    #[test]
    fn region_stats_for_pair_and_z_thresh_propagate() {
        let mut params = FocusParams::default();
        params.parallel_inner = false;
        let ref_stats = compute_reference_stats(&params).expect("ref stats");
        let layout = BayerLayout::rggb();
        let black = [BLACK_LEVEL as f64; 4];
        let white = [MAX_DN as f64; 4];

        let mut rad = vec![0.0_f32; WIDTH * HEIGHT];
        let angle = 5.0_f64.to_radians();
        let cos_a = angle.cos();
        let sin_a = angle.sin();
        for y in 0..HEIGHT {
            for x in 320..WIDTH {
                let d = (x as f64 - 672.0) * cos_a + (y as f64 - 512.0) * sin_a;
                if d >= 0.0 {
                    rad[y * WIDTH + x] = 4800.0;
                }
            }
        }
        let blurred = blur_separable(&rad, WIDTH, HEIGHT, 0.85);
        let cal_img = generate_multilevel_flat(Iso::Iso64, 55);
        let mut img = vec![0u16; WIDTH * HEIGHT];
        for y in 0..HEIGHT {
            for x in 0..256 {
                img[y * WIDTH + x] = cal_img[y * WIDTH + x];
            }
            for x in 256..WIDTH {
                img[y * WIDTH + x] = (blurred[y * WIDTH + x].max(0.0) + BLACK_LEVEL).round() as u16;
            }
        }

        let af_box = Some(AfBox {
            cx: 672.0,
            cy: 512.0,
            w: 256.0,
            h: 256.0,
        });
        let an = analyze_image(&img, WIDTH, HEIGHT, layout, black, white, None, af_box, &ref_stats, &params)
            .expect("analysis");

        let rect = CellRect::new(6, 1, 9, 14);
        let p0 = region_stats_for_pair(&an, rect, Order::L, 0);
        let p1 = region_stats_for_pair(&an, rect, Order::L, 1);
        let p2 = region_stats_for_pair(&an, rect, Order::L, 2);
        assert_eq!(p0.pair, Some(0));
        assert_eq!(p1.pair, Some(1));
        assert!(p0.is_detected());
        assert!(p1.is_detected());
        assert_ne!(p0.ln_r, p1.ln_r);
        assert!(!p2.is_valid());

        // Very high z_thresh must suppress detection in region_stats, AF summary, and compare_files.
        let mut high_z = params;
        high_z.z_thresh = 1e12;
        let an_hi = analyze_image(&img, WIDTH, HEIGHT, layout, black, white, None, af_box, &ref_stats, &high_z)
            .expect("analysis high z");
        assert_eq!(region_stats(&an_hi, rect, Order::L).state, RegionState::NoTexture);
        assert_eq!(an_hi.af[0].aggregate.state, RegionState::NoTexture);
        let cmp = compare_files(&[Some(&an_hi)], Order::L);
        assert_eq!(cmp.common_pair, None);
    }

    fn make_test_cell(cx: usize, cy: usize, n_r: usize, p0: f64, p1: f64, p2: f64) -> CellData {
        let mut bands = [[BandCellStats::default(); 3]; 2];
        bands[0][0].p = p0;
        bands[0][1].p = p1;
        bands[0][2].p = p2;
        CellData {
            cx,
            cy,
            x0: cx * 64,
            y0: cy * 64,
            w_hr: 32,
            h_hr: 32,
            textured: n_r > 0,
            clumps: if n_r > 0 { 2 } else { 0 },
            clip_px: 0,
            n_r,
            s_g: n_r as f64 * 100.0,
            bands,
            ratios: [[RatioStats::default(); 2]; 2],
        }
    }

    #[test]
    fn jackknife_sigma_known_answer_and_insufficient_cells() {
        // 4 cells with n_r > 0 in a 3x2 grid (2 cells have n_r == 0 and must be skipped):
        // P0 = [200, 400, 200, 400] (sum 1200), P1 = [100, 100, 100, 100] (sum 400).
        // LOO ratios: 1000/300 = 10/3 (x2) and 800/300 = 8/3 (x2).
        // Mean = 0.5*(ln(10/3) + ln(8/3)), deviations = +-0.5*ln(1.25).
        // sigma_jk = sqrt(3/4 * 4 * (0.5*ln(1.25))^2) = sqrt(0.75) * ln(1.25).
        let cells = vec![
            make_test_cell(0, 0, 10, 200.0, 100.0, 50.0),
            make_test_cell(1, 0, 10, 400.0, 100.0, 50.0),
            make_test_cell(2, 0, 0, 0.0, 0.0, 0.0),
            make_test_cell(0, 1, 10, 200.0, 100.0, 50.0),
            make_test_cell(1, 1, 10, 400.0, 100.0, 50.0),
            make_test_cell(2, 1, 0, 0.0, 0.0, 0.0),
        ];
        let rect = CellRect::new(0, 0, 3, 2);
        let sjk = jackknife_sigma_for_rect(&cells, 3, 2, rect, Order::L, 0)
            .expect("jackknife with 4 active cells");
        let expected = 0.75_f64.sqrt() * 1.25_f64.ln();
        assert!(
            (sjk - expected).abs() < 1e-12,
            "sigma_jk={sjk:.12} vs expected={expected:.12}"
        );

        let tot = se_tot_photo(0.03, sjk);
        assert!((tot - (0.03_f64 * 0.03 + expected * expected).sqrt()).abs() < 1e-12);

        // Fewer than 4 cells with n_r > 0 (even with a 4th n_r==0 cell) must return None.
        let sub_rect = CellRect::new(0, 0, 2, 2);
        let mut three_cells = cells.clone();
        three_cells[4].n_r = 0; // (cx=1, cy=1) now has n_r == 0 -> only 3 active cells in 2x2
        assert!(jackknife_sigma_for_rect(&three_cells, 3, 2, sub_rect, Order::L, 0).is_none());
        assert!(jackknife_sigma_for_rect(&cells, 3, 2, rect, Order::L, 2).is_none());
    }

    #[test]
    fn se_lnr_cov_le_indep_and_clamp_floor() {
        let (se_cov0, se_indep0, clamped0) = se_lnr_with_cov(0.04, 0.03, 0.0);
        assert!(!clamped0);
        assert!((se_indep0 - 0.05).abs() < 1e-12);
        assert!((se_cov0 - 0.05).abs() < 1e-12);

        let (se_cov1, se_indep1, clamped1) = se_lnr_with_cov(0.04, 0.03, 0.4);
        assert!(!clamped1);
        assert!(se_cov1 <= se_indep1);
        let expected1 = (0.04_f64 * 0.04 + 0.03 * 0.03 - 2.0 * 0.4 * 0.04 * 0.03).sqrt();
        assert!((se_cov1 - expected1).abs() < 1e-12);

        // Strong positive correlation hits the 0.25 variance floor -> se_cov = 0.5 * se_indep.
        let (se_cov2, se_indep2, clamped2) = se_lnr_with_cov(0.04, 0.04, 0.95);
        assert!(clamped2);
        assert!(se_cov2 <= se_indep2);
        assert!((se_cov2 - 0.5 * se_indep2).abs() < 1e-12);
    }

    #[test]
    fn rho0_k_in_unit_interval_for_default_params() {
        let params = FocusParams::default();
        let ref_stats = compute_reference_stats(&params).expect("ref stats");
        for o in 0..2 {
            for k in 0..2 {
                let rho = ref_stats.rho0_k[o][k];
                assert!(
                    rho > 0.0 && rho < 1.0,
                    "Order {} pair ({}, {}): rho0_k={rho} not in (0, 1)",
                    if o == 0 { "L" } else { "G" },
                    k,
                    k + 1
                );
            }
        }
    }

    #[test]
    fn af_mean_level_and_low_snr_flag() {
        let mut params = FocusParams::default();
        params.parallel_inner = false;
        let ref_stats = compute_reference_stats(&params).expect("ref stats");
        let layout = BayerLayout::rggb();
        let black = [BLACK_LEVEL as f64; 4];
        let white = [MAX_DN as f64; 4];

        let mut rad = vec![0.0_f32; WIDTH * HEIGHT];
        let angle = 5.0_f64.to_radians();
        let cos_a = angle.cos();
        let sin_a = angle.sin();
        for y in 0..HEIGHT {
            for x in 320..WIDTH {
                let d = (x as f64 - 672.0) * cos_a + (y as f64 - 512.0) * sin_a;
                if d >= 0.0 {
                    rad[y * WIDTH + x] = 4800.0;
                }
            }
        }
        let blurred = blur_separable(&rad, WIDTH, HEIGHT, 0.85);
        let cal_img = generate_multilevel_flat(Iso::Iso64, 77);
        let mut img = vec![0u16; WIDTH * HEIGHT];
        for y in 0..HEIGHT {
            for x in 0..256 {
                img[y * WIDTH + x] = cal_img[y * WIDTH + x];
            }
            for x in 256..WIDTH {
                img[y * WIDTH + x] = (blurred[y * WIDTH + x].max(0.0) + BLACK_LEVEL).round() as u16;
            }
        }
        let af_box = Some(AfBox {
            cx: 672.0,
            cy: 512.0,
            w: 256.0,
            h: 256.0,
        });

        let an_default = analyze_image(&img, WIDTH, HEIGHT, layout, black, white, None, af_box, &ref_stats, &params)
            .expect("analysis default z_low");
        let af = &an_default.af[0];
        assert!(!af.low_snr);
        assert_eq!(af.z_k1, af.aggregate.z_k1);
        assert!(af.mean_level_dn.expect("mean_level_dn") > 1000.0);
        assert!(!af.jk_insufficient);
        assert!(af.sigma_jk.is_some());
        assert!(af.se_tot_photo.is_some());
        assert!(af.aggregate.se_lnr_cov.unwrap() <= af.aggregate.se_lnr_indep.unwrap());

        params.z_low = 1e9;
        let an_low = analyze_image(&img, WIDTH, HEIGHT, layout, black, white, None, af_box, &ref_stats, &params)
            .expect("analysis high z_low");
        assert!(an_low.af[0].low_snr);
    }

    fn make_group_test_analysis(
        cell_specs: &[(usize, f64, f64, f64)],
        var_per_band: [f64; 3],
    ) -> FocusAnalysis {
        let grid_w = cell_specs.len().max(1);
        let grid_h = 1usize;
        let z_thresh = 3.0;
        let rho0_k = [[0.2, 0.2], [0.2, 0.2]];
        let n_k = [[1.0; 3]; 2];

        let mut cells = Vec::with_capacity(grid_w);
        for (cx, &(n_r, p0, p1, p2)) in cell_specs.iter().enumerate() {
            let ps = [p0, p1, p2];
            let mut bands = [[BandCellStats::default(); 3]; 2];
            let mut ratios = [[RatioStats::default(); 2]; 2];
            for k in 0..3 {
                let se = var_per_band[k].sqrt();
                let z = if se > 0.0 { ps[k] / se } else { 0.0 };
                bands[0][k] = BandCellStats {
                    s_e: ps[k],
                    p: ps[k],
                    var_sum: var_per_band[k],
                    se,
                    z,
                };
            }
            for k in 0..2 {
                let valid = bands[0][k + 1].z >= z_thresh;
                let detected = valid && bands[0][k].z >= z_thresh && ps[k] > 0.0 && ps[k + 1] > 0.0;
                ratios[0][k] = RatioStats {
                    valid,
                    detected,
                    ln_r: if detected { Some((ps[k] / ps[k + 1]).ln()) } else { None },
                    se: None,
                    se_lnr_cov: None,
                    se_lnr_indep: None,
                    se_cov_clamped: false,
                };
            }
            cells.push(CellData {
                cx,
                cy: 0,
                x0: cx * 64,
                y0: 0,
                w_hr: 32,
                h_hr: 32,
                textured: n_r > 0,
                clumps: if n_r > 0 { 2 } else { 0 },
                clip_px: 0,
                n_r,
                s_g: n_r as f64 * 100.0,
                bands,
                ratios,
            });
        }

        let rect = Some(CellRect::new(0, 0, grid_w, grid_h));
        let af_l = compute_af_summary(
            &cells,
            grid_w,
            grid_h,
            0.0,
            0.0,
            &n_k,
            &rho0_k,
            rect,
            z_thresh,
            0.0,
            Order::L,
        );
        let af_g = compute_af_summary(
            &cells,
            grid_w,
            grid_h,
            0.0,
            0.0,
            &n_k,
            &rho0_k,
            None,
            z_thresh,
            0.0,
            Order::G,
        );
        let empty_frame = FrameMapSummary {
            frame_pair: None,
            peak_ln_r: None,
            se_peak: None,
            in_focus_cells: 0,
            in_focus_bbox: None,
            in_focus_centroid: None,
            af_overlap: false,
            cell_in_focus: vec![false; grid_w],
            cell_frame_ln_r: vec![None; grid_w],
            cell_frame_se: vec![None; grid_w],
            cell_frame_state: vec![RegionState::NoTexture; grid_w],
        };

        FocusAnalysis {
            width: grid_w * 64,
            height: 64,
            half_w: grid_w * 32,
            half_h: 32,
            grid_w,
            grid_h,
            z_thresh,
            rho0_k,
            noise_fit: NoiseFitResult {
                kind: NoiseFitKind::Override,
                a: 0.0,
                b: 0.0,
                se_a: 0.0,
                se_b: 0.0,
                b_clamped_zero: false,
                unconstrained_b_z: None,
                n_tiles: 0,
                n_bins: 0,
            },
            mismatch: MismatchResult {
                eps: 0.0,
                se_eps: 0.0,
                equalized: false,
            },
            gate: GateResult {
                s_emp: None,
                s_analytic: 1.0,
                s_ratio: None,
                noise_model_suspect: false,
            },
            cells,
            af: [af_l, af_g],
            frame: [empty_frame.clone(), empty_frame],
        }
    }

    #[test]
    fn pairwise_label_and_tie_groups_with_sigma_scale() {
        let se_i = 0.03_f64;
        let se_j = 0.04_f64;
        let sigma_scale = DEFAULT_SIGMA_SCALE; // 0.07

        // SE_tot_pair = sqrt(0.03^2 + 0.04^2 + 0.07^2) = sqrt(0.0074) ~ 0.086023
        let pair_se = se_tot_pair(se_i, se_j, sigma_scale);
        let expected_se = (0.03_f64 * 0.03 + 0.04 * 0.04 + 0.07 * 0.07).sqrt();
        assert!((pair_se - expected_se).abs() < 1e-12);

        // |dlnR| = 0.20 < 3 * 0.086023 = 0.25807 -> tie (with sigma_scale=0.07),
        // even though without sigma_scale 3 * 0.05 = 0.15 <= 0.20 would be different.
        assert_eq!(pairwise_label_provisional(1.20, 1.00, pair_se), "tie (provisional)");
        assert_eq!(
            pairwise_label_provisional(1.20, 1.00, se_tot_pair(se_i, se_j, 0.0)),
            "different (provisional)"
        );

        // |dlnR| = 0.30 >= 3 * 0.086023 -> different (provisional)
        assert_eq!(
            pairwise_label_provisional(1.30, 1.00, pair_se),
            "different (provisional)"
        );

        // Tie groups respect sigma_scale: 1.20 and 1.00 tie together (group 1), 0.70 is separate (group 2).
        let items = vec![(1.00, se_j), (1.20, se_i), (0.70, se_j)];
        let tg = assign_tie_groups_with_scale(&items, sigma_scale);
        assert_eq!(tg[1], 1);
        assert_eq!(tg[0], 1);
        assert_eq!(tg[2], 2);
    }

    #[test]
    fn group_parsing_and_assembly_exclusions() {
        let tsv = "\
file\tfnumber\teye
/shoot/_DBJ0001.NEF\t2.8\t1
_DBJ0002.NEF\t2.8\t1
_DBJ0003.NEF\t2.8\t0
_DBJ0004.NEF\t2.8\t1
_DBJ0005.NEF\t4.0\t1
";
        let gmap = parse_groups_tsv(tsv).expect("parse groups");
        assert_eq!(gmap.len(), 5);
        assert_eq!(gmap["_DBJ0001.NEF"].fnumber, "2.8");
        assert!(gmap["_DBJ0001.NEF"].eye);
        assert!(!gmap["_DBJ0003.NEF"].eye);

        // Invalid groups files must error cleanly.
        assert!(parse_groups_tsv("file\teye\na.NEF\t1\n").is_err());
        assert!(parse_groups_tsv("file\tfnumber\teye\na.NEF\t2.8\t2\n").is_err());

        // Build 6 analyses:
        // 0: _DBJ0001 (2.8, eye=1, higher lnR)
        // 1: _DBJ0002 (2.8, eye=1, lower lnR)
        // 2: _DBJ0003 (2.8, eye=0 -> not eye)
        // 3: _DBJ0004 (2.8, eye=1, only 3 cells -> jk_insufficient, removed before common pair)
        // 4: _DBJ0005 (4.0, eye=1, single in f-number group)
        // 5: _DBJ0006 (not in groups file)
        let an_hi = make_group_test_analysis(&[(10, 400.0, 100.0, 40.0); 4], [1.0, 1.0, 1.0]);
        let an_lo = make_group_test_analysis(&[(10, 200.0, 100.0, 40.0); 4], [1.0, 1.0, 1.0]);
        let an_eye0 = make_group_test_analysis(&[(10, 500.0, 100.0, 40.0); 4], [1.0, 1.0, 1.0]);
        let an_jk = make_group_test_analysis(&[(10, 300.0, 100.0, 40.0); 3], [1.0, 1.0, 1.0]);
        assert!(an_jk.af[0].jk_insufficient);
        let an_single = make_group_test_analysis(&[(10, 300.0, 100.0, 40.0); 4], [1.0, 1.0, 1.0]);
        let an_unlisted = make_group_test_analysis(&[(10, 300.0, 100.0, 40.0); 4], [1.0, 1.0, 1.0]);

        let names = vec![
            "/dir/_DBJ0001.NEF".to_string(),
            "/dir/_DBJ0002.NEF".to_string(),
            "/dir/_DBJ0003.NEF".to_string(),
            "/dir/_DBJ0004.NEF".to_string(),
            "/dir/_DBJ0005.NEF".to_string(),
            "/dir/_DBJ0006.NEF".to_string(),
        ];
        let ans = vec![
            Some(&an_hi),
            Some(&an_lo),
            Some(&an_eye0),
            Some(&an_jk),
            Some(&an_single),
            Some(&an_unlisted),
        ];

        let res = rank_groups(&names, &ans, Some(&gmap), Order::L, DEFAULT_SIGMA_SCALE);
        assert_eq!(res.files[0].rank, Some(1));
        assert_eq!(res.files[0].group.as_deref(), Some("2.8"));
        assert_eq!(res.files[0].rank_reason, None);

        assert_eq!(res.files[1].rank, Some(2));
        assert_eq!(res.files[1].group.as_deref(), Some("2.8"));
        assert_eq!(res.files[1].rank_reason, None);

        assert_eq!(res.files[2].rank, None);
        assert_eq!(res.files[2].rank_reason, Some(RankReason::NotEye));

        assert_eq!(res.files[3].rank, None);
        assert_eq!(res.files[3].rank_reason, Some(RankReason::JkInsufficient));

        assert_eq!(res.files[4].rank, None);
        assert_eq!(res.files[4].group.as_deref(), Some("4.0"));
        assert_eq!(res.files[4].rank_reason, Some(RankReason::SingleInGroup));

        assert_eq!(res.files[5].rank, None);
        assert_eq!(res.files[5].rank_reason, Some(RankReason::NotInGroupsFile));

        assert_eq!(res.pairs.len(), 1);
        assert_eq!(res.pairs[0].group, "2.8");
        assert_eq!(res.pairs[0].file_i, "_DBJ0001.NEF");
        assert_eq!(res.pairs[0].file_j, "_DBJ0002.NEF");
        assert_eq!(res.pairs[0].label, "different (provisional)");

        // Without --groups, nobody is ranked and reason is "no groups file".
        let no_grp = rank_groups(&names, &ans, None, Order::L, DEFAULT_SIGMA_SCALE);
        assert!(no_grp.pairs.is_empty());
        assert!(no_grp
            .files
            .iter()
            .all(|f| f.rank.is_none() && f.rank_reason == Some(RankReason::NoGroupsFile)));
    }

    #[test]
    fn not_detected_member_ranked_last_and_recomputes_common_pair() {
        let tsv = "\
file\tfnumber\teye
hi.NEF\t5.6\t1
lo.NEF\t5.6\t1
nd.NEF\t5.6\t1
";
        let gmap = parse_groups_tsv(tsv).expect("parse groups");

        // hi: pair 0 & pair 1 detected (lnR_1 = ln(100/25) = ln(4))
        // lo: pair 0 & pair 1 detected (lnR_1 = ln(50/25) = ln(2))
        // nd: pair 0 invalid (z1 < 3), pair 1 valid (z2 >= 3) & not detected (z1 < 3)
        //   -> common_pair for group "5.6" falls back to pair 1; hi & lo recompute on pair 1;
        //      nd stays in group and is ranked last!
        let an_hi = make_group_test_analysis(&[(10, 400.0, 100.0, 25.0); 4], [1.0, 1.0, 1.0]);
        let an_lo = make_group_test_analysis(&[(10, 200.0, 50.0, 25.0); 4], [1.0, 1.0, 1.0]);
        let an_nd = make_group_test_analysis(&[(10, 1.0, 1.0, 25.0); 4], [1.0, 100.0, 1.0]);

        let names = vec![
            "nd.NEF".to_string(),
            "lo.NEF".to_string(),
            "hi.NEF".to_string(),
        ];
        let ans = vec![Some(&an_nd), Some(&an_lo), Some(&an_hi)];

        let res = rank_groups(&names, &ans, Some(&gmap), Order::L, DEFAULT_SIGMA_SCALE);
        // hi is rank 1, common_pair = 1, lnR recomputed on pair 1 = ln(4)
        assert_eq!(res.files[2].common_pair, Some(1));
        assert_eq!(res.files[2].rank, Some(1));
        assert!((res.files[2].common_ln_r.unwrap() - 4.0_f64.ln()).abs() < 1e-12);

        // lo is rank 2, common_pair = 1, lnR recomputed on pair 1 = ln(2)
        assert_eq!(res.files[1].common_pair, Some(1));
        assert_eq!(res.files[1].rank, Some(2));
        assert!((res.files[1].common_ln_r.unwrap() - 2.0_f64.ln()).abs() < 1e-12);

        // nd stays in group and gets lowest rank (3) with "not detected (provisional)"
        assert_eq!(res.files[0].common_pair, Some(1));
        assert_eq!(res.files[0].rank, Some(3));
        assert_eq!(res.files[0].state, RegionState::NotDetected);
        assert_eq!(
            res.files[0].grp_tie_label.as_deref(),
            Some("not detected (provisional)")
        );

        assert_eq!(res.pairs.len(), 3);
        let nd_pairs: Vec<&PairwiseComparisonRow> = res
            .pairs
            .iter()
            .filter(|p| p.file_i == "nd.NEF" || p.file_j == "nd.NEF")
            .collect();
        assert_eq!(nd_pairs.len(), 2);
        assert!(nd_pairs.iter().all(|p| p.label == "not detected (provisional)"));
    }

    fn make_frame_cell(
        cx: usize,
        cy: usize,
        ln_r: Option<f64>,
        se_cov: Option<f64>,
        valid: bool,
    ) -> CellData {
        let mut ratios = [[RatioStats::default(); 2]; 2];
        ratios[0][0] = RatioStats {
            valid,
            detected: valid && ln_r.is_some(),
            ln_r,
            se: se_cov,
            se_lnr_cov: se_cov,
            se_lnr_indep: se_cov,
            se_cov_clamped: false,
        };
        CellData {
            cx,
            cy,
            x0: cx * 64,
            y0: cy * 64,
            w_hr: 32,
            h_hr: 32,
            textured: valid,
            clumps: if valid { 2 } else { 0 },
            clip_px: 0,
            n_r: if valid { 100 } else { 0 },
            s_g: if valid { 10000.0 } else { 0.0 },
            bands: [[BandCellStats::default(); 3]; 2],
            ratios,
        }
    }

    #[test]
    fn frame_map_excludes_high_se_cov_and_isolated_speckle() {
        let mut params = FocusParams::default();
        params.frame_min_valid_cells = 4;

        // 4x4 grid of valid cells:
        // - Cluster: (1,1) and (2,1) with ln_r=1.00, se_cov=0.04 -> in_focus
        // - Isolated 1-cell speckle: (0,3) with ln_r=1.00, se_cov=0.04 -> excluded by speckle pruning
        // - Noisy cell adjacent to cluster: (3,1) with ln_r=1.50, se_cov=0.20 -> excluded by se_cov <= 0.08
        // - Background valid cells: ln_r=0.20, se_cov=0.04 -> below peak - 2*se_peak
        let mut cells = Vec::with_capacity(16);
        for cy in 0..4 {
            for cx in 0..4 {
                let (ln_r, se_cov) = match (cx, cy) {
                    (1, 1) | (2, 1) => (Some(1.00), Some(0.04)),
                    (0, 3) => (Some(1.00), Some(0.04)),
                    (3, 1) => (Some(1.50), Some(0.20)),
                    _ => (Some(0.20), Some(0.04)),
                };
                cells.push(make_frame_cell(cx, cy, ln_r, se_cov, true));
            }
        }

        let fr = compute_frame_map(&cells, 4, 4, 256, 256, None, None, &params, Order::L);
        assert_eq!(fr.frame_pair, Some(0));
        // peak_ln_r must come only from eligible cells (max 1.00, not 1.50 from noisy (3,1)).
        assert!(fr.peak_ln_r.unwrap() <= 1.00 + 1e-12);
        assert_eq!(fr.in_focus_cells, 2);
        assert!(fr.cell_in_focus[1 * 4 + 1]);
        assert!(fr.cell_in_focus[1 * 4 + 2]);
        assert!(!fr.cell_in_focus[3 * 4 + 0], "isolated 1-cell speckle must be excluded");
        assert!(!fr.cell_in_focus[1 * 4 + 3], "noisy high-se_cov cell must be excluded");
        assert_eq!(fr.in_focus_bbox, Some((64, 64, 128, 64)));

        // If all detected cells have se_cov > 0.15, mark 0 in_focus cells.
        let mut all_noisy = Vec::with_capacity(16);
        for cy in 0..4 {
            for cx in 0..4 {
                all_noisy.push(make_frame_cell(cx, cy, Some(1.0), Some(0.20), true));
            }
        }
        let fr_noisy = compute_frame_map(&all_noisy, 4, 4, 256, 256, None, None, &params, Order::L);
        assert_eq!(fr_noisy.in_focus_cells, 0);
        assert!(fr_noisy.peak_ln_r.is_none());
    }

    #[test]
    fn wls_clamps_negative_b_refits_a_and_envelope_suspect_logic() {
        // Points following y ~ 2.0*x - 80.0 (unconstrained b < 0).
        let pts = vec![
            (100.0, 120.0),
            (200.0, 320.0),
            (400.0, 725.0),
            (800.0, 1515.0),
            (1200.0, 2325.0),
        ];
        let fit = fit_wls_huber(&pts, 0.1).expect("fit_wls_huber");
        assert_eq!(fit.b, 0.0);
        assert_eq!(fit.se_b, 0.0);
        assert!(fit.b_clamped_zero);
        assert!(fit.a > 0.0 && fit.se_a > 0.0);
        assert!(
            fit.unconstrained_b_z.is_some_and(|z| z < -2.0),
            "expected negative unconstrained_b_z, got {:?}",
            fit.unconstrained_b_z
        );

        // Flat noise model flags missing flat_ec or s_ratio outside [0.9, 1.1].
        let flat_fit = NoiseFitResult {
            kind: NoiseFitKind::Flat,
            a: 1.0,
            b: 10.0,
            se_a: 0.05,
            se_b: 1.0,
            b_clamped_zero: false,
            unconstrained_b_z: Some(5.0),
            n_tiles: 10,
            n_bins: 3,
        };
        assert!(compute_noise_model_suspect(&flat_fit, None));
        assert!(!compute_noise_model_suspect(&flat_fit, Some(1.0)));
        assert!(compute_noise_model_suspect(&flat_fit, Some(1.15)));

        // Envelope noise model does NOT flag solely for missing flat_ec,
        // and flags on bad s_ratio, se_a/a > 0.25, or unconstrained_b_z < -2.0.
        let env_ok = NoiseFitResult {
            kind: NoiseFitKind::Envelope,
            a: 1.0,
            b: 0.0,
            se_a: 0.10,
            se_b: 0.0,
            b_clamped_zero: true,
            unconstrained_b_z: Some(-1.5),
            n_tiles: 4,
            n_bins: 4,
        };
        assert!(!compute_noise_model_suspect(&env_ok, None));
        assert!(!compute_noise_model_suspect(&env_ok, Some(1.0)));
        assert!(compute_noise_model_suspect(&env_ok, Some(0.85)));

        let mut env_high_sea = env_ok;
        env_high_sea.se_a = 0.26;
        assert!(compute_noise_model_suspect(&env_high_sea, None));

        let mut env_neg_bz = env_ok;
        env_neg_bz.unconstrained_b_z = Some(-2.1);
        assert!(compute_noise_model_suspect(&env_neg_bz, None));
    }

    #[test]
    fn af_clipped_warn_and_precision_gated_p75() {
        let mut cells = vec![
            make_frame_cell(0, 0, Some(1.0), Some(0.04), true),
            make_frame_cell(1, 0, Some(2.0), Some(0.05), true),
            make_frame_cell(2, 0, Some(10.0), Some(0.25), true), // noisy cell excluded from p75
            make_frame_cell(3, 0, None, None, true),             // not_detected stays lowest
        ];
        // Populate band energies so aggregate selects pair 0.
        for c in &mut cells {
            c.bands[0][0] = BandCellStats {
                s_e: 400.0,
                p: 400.0,
                var_sum: 100.0,
                se: 10.0,
                z: 40.0,
            };
            c.bands[0][1] = BandCellStats {
                s_e: 100.0,
                p: 100.0,
                var_sum: 25.0,
                se: 5.0,
                z: 20.0,
            };
        }
        // Total px = 4 * 1024 = 4096; 80 clip_px -> 0.0195 <= 0.02 (warn=false)
        cells[0].clip_px = 80;
        let rect = CellRect::new(0, 0, 4, 1);
        let n_k = [[1.0; 3]; 2];
        let rho0_k = [[0.2; 2]; 2];

        let af_ok = compute_af_summary(
            &cells,
            4,
            1,
            0.0,
            0.0,
            &n_k,
            &rho0_k,
            Some(rect),
            3.0,
            0.0,
            Order::L,
        );
        assert!(!af_ok.af_clipped_warn);
        assert_eq!(af_ok.p75_state, RegionState::Detected);
        // Contributing cells for p75: [not_detected, 1.0, 2.0] -> idx = 0.75 * 2 = 1.5 -> 1.5 (noisy 10.0 excluded!)
        assert!((af_ok.p75_ln_r.unwrap() - 1.5).abs() < 1e-12);

        // 85 clip_px -> 85 / 4096 = 0.02075 > 0.02 (warn=true)
        cells[0].clip_px = 85;
        let af_warn = compute_af_summary(
            &cells,
            4,
            1,
            0.0,
            0.0,
            &n_k,
            &rho0_k,
            Some(rect),
            3.0,
            0.0,
            Order::L,
        );
        assert!(af_warn.af_clipped_warn);
    }
}
