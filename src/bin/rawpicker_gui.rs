#![cfg_attr(not(debug_assertions), windows_subsystem = "windows")]

#[path = "../ui/mod.rs"]
mod ui;

use std::cmp::Ordering as CmpOrdering;
use std::collections::{HashMap, HashSet, VecDeque};
use std::env;
use std::fs;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::{mpsc, Arc, Mutex};
use std::thread;
use std::time::{Duration, Instant};

use eframe::egui;
use rawler::decoders::RawDecodeParams;
use rawler::rawsource::RawSource;
use rawler::RawImageData;
use rayon::prelude::*;
use zune_jpeg::zune_core::bytestream::ZCursor;
use zune_jpeg::zune_core::colorspace::ColorSpace as JpegColorSpace;
use zune_jpeg::JpegDecoder;

use rawpicker::black_level_fix::{self, BlackLevelFixResult};
use rawpicker::color::{self, ColorSpace};
use rawpicker::cube_lut::{self, CubeLut};
use rawpicker::dcp::{self, DcpProfile};
use rawpicker::export_jpg::{self, ExportJpgOptions, ResizeLongEdge};
use rawpicker::focus::{self, BayerLayout, FocusParams, Order, ReferenceStats};
use rawpicker::focus_gpu::{
    DevelopColorMode, FocusGpuEngine, RawDevelopParams, RawSlotKey, ToneAdjustments,
};
use rawpicker::gdrive::{
    execute_backup_plan, import_client_secret_file, load_client_config, load_saved_account_status,
    run_installed_app_oauth, run_preflight, AccountStatus, BackupPlan, BackupPlanRequest,
    BackupRunSummary, BackupScope, GDriveClient, GDriveWorkerEvent,
};
use rawpicker::nef_writer::{self, NefExportReport};
use rawpicker::optics::{self, Medium as OpticsMedium};
use rawpicker::triage::{
    load_folder_triage, save_folder_triage, FolderTriageState, TriageMark,
};
use rawpicker::viewer;
use rawpicker::wb;
use rawpicker::meta::{
    self, caps_for_vendor_model, frame as meta_frame, vendor_from_make, AfAreaMode, AfPrecision,
    AfRegion, CameraCaps, FocusMode, FocusResult, NikonExifSummary, NormRect, Vendor,
};

const CACHE_CAPACITY: usize = 8;
const SIDE_PANEL_WIDTH: f32 = ui::theme::INSPECTOR_WIDTH;
const BOTTOM_PANEL_HEIGHT: f32 = ui::theme::FILMSTRIP_HEIGHT;
const DEFAULT_HEATMAP_OPACITY: f32 = 0.45;
const HEATMAP_SE_GATED: f64 = 0.08;
const HEATMAP_SE_KEEP: f64 = 0.15;

const THUMB_MAX_W: usize = 240;
const THUMB_MAX_H: usize = 180;
const FILMSTRIP_CARD_W: f32 = 134.0;
const FILMSTRIP_CARD_H: f32 = 102.0;
const FILMSTRIP_IMG_W: f32 = 128.0;
const FILMSTRIP_IMG_H: f32 = 86.0;
const GRID_CARD_W: f32 = 224.0;
const GRID_CARD_H: f32 = 204.0;
const GRID_IMG_W: f32 = 212.0;
const GRID_IMG_H: f32 = 142.0;
const GRID_SPACING: f32 = 12.0;
const GRID_COL_STEP_W: f32 = GRID_CARD_W + GRID_SPACING;
const CYAN_BORDER: egui::Color32 = egui::Color32::from_rgb(0, 210, 240);
const PICK_FG: egui::Color32 = egui::Color32::from_rgb(35, 240, 130);
const PICK_BG: egui::Color32 = egui::Color32::from_rgba_premultiplied(9, 56, 30, 225);
const REJECT_FG: egui::Color32 = egui::Color32::from_rgb(255, 85, 85);
const REJECT_BG: egui::Color32 = egui::Color32::from_rgba_premultiplied(64, 16, 16, 225);

#[derive(Clone, Copy, PartialEq, Eq)]
enum ViewMode {
    Single,
    Grid,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum DisplaySource {
    EmbeddedJpeg,
    GpuRaw,
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum TriageFilter {
    All,
    Picked,
    Rejected,
    Unmarked,
    BlIssue,
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum SortMode {
    CaptureTime,
    Filename,
}

impl SortMode {
    fn label(self) -> &'static str {
        match self {
            SortMode::CaptureTime => "Capture Time",
            SortMode::Filename => "Filename",
        }
    }
}

#[derive(Clone, Debug)]
struct HeaderRawTags {
    is_manual: bool,
    is_oof: bool,
    af_mode_short: Option<&'static str>,
    exif_line: String,
}

#[derive(Clone, Copy, Debug, Default)]
struct PhotoBadge {
    bl_fix_applied: bool,
    is_manual: bool,
}

struct ThumbBatchRequest {
    batch_gen: u64,
    paths: Vec<PathBuf>,
}

struct ThumbSource {
    size: [usize; 2],
    rgba: Vec<u8>,
    color_space: ColorSpace,
}

enum ThumbEvent {
    FolderSize {
        batch_gen: u64,
        total_bytes: u64,
    },
    Ready {
        batch_gen: u64,
        index: usize,
        source: Option<ThumbSource>,
        exif: Option<NikonExifSummary>,
    },
}

enum WorkerCmd {
    LoadPhoto {
        job_id: u64,
        path: PathBuf,
        display_source: DisplaySource,
        exposure_ev: f32,
        tone: ToneAdjustments,
        wb_temp_kelvin: Option<f32>,
        dst_color_space: ColorSpace,
        show_clip: bool,
        color_mode: DevelopColorMode,
        dcp_choices: HashMap<String, Option<PathBuf>>,
        black_level_fix_enabled: bool,
        eager_full_res: bool,
        need_focus: bool,
    },
    ComputeFocusHeatmap {
        job_id: u64,
        path: PathBuf,
        black_level_fix_enabled: bool,
    },
    ReDevelopRaw {
        job_id: u64,
        path: PathBuf,
        exposure_ev: f32,
        tone: ToneAdjustments,
        wb_temp_kelvin: Option<f32>,
        dst_color_space: ColorSpace,
        show_clip: bool,
        color_mode: DevelopColorMode,
        dcp_choices: HashMap<String, Option<PathBuf>>,
        black_level_fix_enabled: bool,
        eager_full_res: bool,
    },
    LoadEmbeddedJpeg {
        job_id: u64,
        path: PathBuf,
        eager_full_res: bool,
    },
    RequestPyramidLevels {
        job_id: u64,
        path: PathBuf,
        display_source: DisplaySource,
        min_level: usize,
        exposure_ev: f32,
        tone: ToneAdjustments,
        wb_temp_kelvin: Option<f32>,
        dst_color_space: ColorSpace,
        show_clip: bool,
        color_mode: DevelopColorMode,
        dcp_choices: HashMap<String, Option<PathBuf>>,
        black_level_fix_enabled: bool,
    },
    BuildExactScale {
        job_id: u64,
        key: ExactScaleKey,
        source_level: usize,
        dcp_choices: HashMap<String, Option<PathBuf>>,
    },
    PrefetchRaw {
        job_id: u64,
        path: PathBuf,
        exposure_ev: f32,
        tone: ToneAdjustments,
        wb_temp_kelvin: Option<f32>,
        dst_color_space: ColorSpace,
        show_clip: bool,
        color_mode: DevelopColorMode,
        dcp_choices: HashMap<String, Option<PathBuf>>,
        black_level_fix_enabled: bool,
    },
}

#[derive(Clone)]
struct HeatmapCell {
    x0: usize,
    y0: usize,
    w_px: usize,
    h_px: usize,
    in_focus: bool,
    ln_r: f64,
    se_cov: f64,
}

#[derive(Clone)]
struct AnalysisMetrics {
    #[allow(dead_code)]
    af_ln_r: Option<f64>,
    #[allow(dead_code)]
    af_clipped_warn: bool,
    #[allow(dead_code)]
    low_snr: bool,
    pub used_gpu: bool,
    black_level: u16,
    black_level_fix_enabled: bool,
    black_level_fix: Option<BlackLevelFixResult>,
    black_level_fix_ms: Option<f64>,
    as_shot_kelvin: Option<f32>,
    crop_rect: (usize, usize, usize, usize),
    focus_computed: bool,
    focus_attempted: bool,
    cells: Vec<HeatmapCell>,
}

struct PyramidLevelData {
    level: usize,
    size: [usize; 2],
    rgba: Vec<u8>,
}

struct PyramidBundle {
    levels: Vec<PyramidLevelData>,
    all_sizes: [[usize; 2]; viewer::pyramid::PYRAMID_LEVELS],
    min_gpu_level: usize,
    reduced_resolution: bool,
    fallback: Option<([usize; 2], Vec<u8>)>,
}

#[derive(Clone, Copy, PartialEq, Eq, Hash, Debug)]
enum ToneInputField {
    Temp,
    Exposure,
    Contrast,
    Highlights,
    Shadows,
    Whites,
    Blacks,
}

fn opt_f32_bits(v: Option<f32>) -> Option<u32> {
    v.map(f32::to_bits)
}

fn parse_tone_input(field: ToneInputField, raw: &str) -> Option<f32> {
    let mut s = raw.trim();
    if s.is_empty() {
        return None;
    }
    match field {
        ToneInputField::Temp => {
            if let Some(stripped) = s.strip_suffix('K').or_else(|| s.strip_suffix('k')) {
                s = stripped.trim();
            }
        }
        ToneInputField::Exposure => {
            if let Some(stripped) = s
                .strip_suffix("EV")
                .or_else(|| s.strip_suffix("ev"))
                .or_else(|| s.strip_suffix("Ev"))
                .or_else(|| s.strip_suffix("eV"))
            {
                s = stripped.trim();
            }
        }
        ToneInputField::Contrast
        | ToneInputField::Highlights
        | ToneInputField::Shadows
        | ToneInputField::Whites
        | ToneInputField::Blacks => {}
    }
    if s.is_empty() {
        return None;
    }
    let val: f32 = s.parse().ok()?;
    if !val.is_finite() {
        return None;
    }
    let out = match field {
        ToneInputField::Temp => val.clamp(wb::WB_TEMP_MIN_K, wb::WB_TEMP_MAX_K).round(),
        ToneInputField::Exposure => {
            let r = (val.clamp(-5.0, 5.0) * 100.0).round() / 100.0;
            if r.abs() < 1e-6 { 0.0 } else { r }
        }
        ToneInputField::Contrast
        | ToneInputField::Highlights
        | ToneInputField::Shadows
        | ToneInputField::Whites
        | ToneInputField::Blacks => {
            let r = val.clamp(-100.0, 100.0).round();
            if r.abs() < 1e-6 { 0.0 } else { r }
        }
    };
    Some(out)
}

fn tone_bits(t: ToneAdjustments) -> [u32; 5] {
    [
        t.contrast.to_bits(),
        t.highlights.to_bits(),
        t.shadows.to_bits(),
        t.whites.to_bits(),
        t.blacks.to_bits(),
    ]
}

fn tone_from_bits(b: [u32; 5]) -> ToneAdjustments {
    ToneAdjustments {
        contrast: f32::from_bits(b[0]),
        highlights: f32::from_bits(b[1]),
        shadows: f32::from_bits(b[2]),
        whites: f32::from_bits(b[3]),
        blacks: f32::from_bits(b[4]),
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
struct ExactScaleKey {
    path: PathBuf,
    display_source: DisplaySource,
    target_w: usize,
    target_h: usize,
    color_space: ColorSpace,
    exposure_ev_bits: u32,
    tone_bits: [u32; 5],
    wb_temp_kelvin_bits: Option<u32>,
    show_clip: bool,
    color_mode: DevelopColorMode,
    dcp_override: Option<PathBuf>,
    black_level_fix_enabled: bool,
}

struct ExactScaleCached {
    key: ExactScaleKey,
    tex: egui::TextureHandle,
    size: [usize; 2],
}

struct ExactScaleState {
    active_key: Option<ExactScaleKey>,
    requested_key: Option<ExactScaleKey>,
    last_changed_at: Instant,
    cached: Option<ExactScaleCached>,
}

impl Default for ExactScaleState {
    fn default() -> Self {
        Self {
            active_key: None,
            requested_key: None,
            last_changed_at: Instant::now(),
            cached: None,
        }
    }
}

struct PreviewPayload {
    job_id: u64,
    path: PathBuf,
    exif: NikonExifSummary,
    pyramid: PyramidBundle,
    orig_w: usize,
    orig_h: usize,
    oriented_w: usize,
    oriented_h: usize,
}

struct AnalysisPayload {
    job_id: u64,
    path: PathBuf,
    black_level_fix_enabled: bool,
    metrics: AnalysisMetrics,
}

struct RawDirectPayload {
    job_id: u64,
    path: PathBuf,
    exif: NikonExifSummary,
    pyramid: PyramidBundle,
    develop_ms: f64,
    exposure_ev: f32,
    tone: ToneAdjustments,
    wb_temp_kelvin: Option<f32>,
    color_space: ColorSpace,
    show_clip: bool,
    requested_color_mode: DevelopColorMode,
    active_color_mode: DevelopColorMode,
    dcp_override: Option<PathBuf>,
    black_level_fix_enabled: bool,
    cube_lut_name: Option<String>,
    dcp_profile_name: Option<String>,
    dcp_error: Option<String>,
    orig_w: usize,
    orig_h: usize,
    oriented_w: usize,
    oriented_h: usize,
    analysis: AnalysisMetrics,
}

enum WorkerEvent {
    PreviewReady(Box<PreviewPayload>),
    RawDirectReady(Box<RawDirectPayload>),
    RawPreviewReady {
        job_id: u64,
        path: PathBuf,
        pyramid: PyramidBundle,
        develop_ms: f64,
        exposure_ev: f32,
        tone: ToneAdjustments,
        wb_temp_kelvin: Option<f32>,
        as_shot_kelvin: Option<f32>,
        color_space: ColorSpace,
        show_clip: bool,
        requested_color_mode: DevelopColorMode,
        active_color_mode: DevelopColorMode,
        dcp_override: Option<PathBuf>,
        black_level_fix_enabled: bool,
        cube_lut_name: Option<String>,
        dcp_profile_name: Option<String>,
        dcp_error: Option<String>,
    },
    PyramidLevelsReady {
        job_id: u64,
        path: PathBuf,
        display_source: DisplaySource,
        color_space: ColorSpace,
        exposure_ev: f32,
        tone: ToneAdjustments,
        wb_temp_kelvin: Option<f32>,
        show_clip: bool,
        requested_color_mode: DevelopColorMode,
        dcp_override: Option<PathBuf>,
        black_level_fix_enabled: bool,
        levels: Vec<PyramidLevelData>,
    },
    ExactScaleReady {
        job_id: u64,
        key: ExactScaleKey,
        size: [usize; 2],
        rgba: Vec<u8>,
    },
    AnalysisReady(Box<AnalysisPayload>),
    FocusHeatmapReady {
        job_id: u64,
        path: PathBuf,
        black_level_fix_enabled: bool,
        af_ln_r: Option<f64>,
        af_clipped_warn: bool,
        low_snr: bool,
        cells: Vec<HeatmapCell>,
    },
    FocusHeatmapError {
        job_id: u64,
        path: PathBuf,
        message: String,
    },
    PreviewError {
        job_id: u64,
        path: PathBuf,
        message: String,
    },
    AnalysisError {
        job_id: u64,
        path: PathBuf,
        message: String,
    },
    PrefetchReady(Box<RawDirectPayload>),
    PrefetchAborted {
        job_id: u64,
        path: PathBuf,
    },
    PrefetchFailed {
        job_id: u64,
        path: PathBuf,
    },
}

enum ExportStatus {
    Running,
    Success(String),
    Error(String),
}

enum ExportEvent {
    Finished(Result<NefExportReport, String>),
}

/// Default Drive folder name for the backup root.
const GDRIVE_DEFAULT_ROOT_NAME: &str = "rawpicker-backup";

/// UI state for the "Backup to Google Drive" window.
struct GDriveDialogState {
    open: bool,
    root_name: String,
    scope: BackupScope,
    account_status: Option<AccountStatus>,
    client_secret_present: bool,
    busy_label: Option<String>,
    progress: Option<(usize, usize, String)>,
    plan: Option<BackupPlan>,
    last_summary: Option<BackupRunSummary>,
    error_message: Option<String>,
    info_message: Option<String>,
    cancel_flag: Arc<AtomicBool>,
    rx: Option<mpsc::Receiver<GDriveWorkerEvent>>,
    /// `true` while a background account-status load or client JSON import is running.
    account_loading: bool,
}

impl Default for GDriveDialogState {
    fn default() -> Self {
        Self {
            open: false,
            root_name: GDRIVE_DEFAULT_ROOT_NAME.to_string(),
            scope: BackupScope::AllInFolder,
            account_status: None,
            client_secret_present: false,
            busy_label: None,
            progress: None,
            plan: None,
            last_summary: None,
            error_message: None,
            info_message: None,
            cancel_flag: Arc::new(AtomicBool::new(false)),
            rx: None,
            account_loading: false,
        }
    }
}

/// Sends `evt` to the GUI and always wakes the egui event loop.
fn send_gdrive_event(
    tx: &mpsc::Sender<GDriveWorkerEvent>,
    ctx: &egui::Context,
    evt: GDriveWorkerEvent,
) {
    let _ = tx.send(evt); // Receiver dropped: the app is closing or a newer task replaced it.
    ctx.request_repaint();
}

fn gdrive_sign_in_blocking(cancel: &AtomicBool) -> Result<AccountStatus, String> {
    let config = load_client_config(None)?;
    let client = GDriveClient::new();
    run_installed_app_oauth(client.agent(), &config, cancel)?;
    load_saved_account_status()
}

struct GDrivePreflightInput {
    account_sub: String,
    root_name: String,
    files: Vec<PathBuf>,
    triage: FolderTriageState,
    scope: BackupScope,
}

fn gdrive_preflight_blocking(
    input: &GDrivePreflightInput,
    cancel: &AtomicBool,
    tx: &mpsc::Sender<GDriveWorkerEvent>,
    ctx: &egui::Context,
) -> Result<BackupPlan, String> {
    let req = BackupPlanRequest {
        root_name: &input.root_name,
        files: &input.files,
        triage: &input.triage,
        scope: input.scope,
    };
    run_preflight(&req, &input.account_sub, cancel, |hashed, total| {
        send_gdrive_event(
            tx,
            ctx,
            GDriveWorkerEvent::PreflightProgress { hashed, total },
        );
    })
}

fn format_gdrive_size(bytes: u64) -> String {
    const MB: f64 = 1024.0 * 1024.0;
    const GB: f64 = MB * 1024.0;
    let b = bytes as f64;
    if b >= GB {
        format!("{:.2} GB", b / GB)
    } else {
        format!("{:.1} MB", b / MB)
    }
}

struct PyramidTextures {
    levels: [Option<egui::TextureHandle>; viewer::pyramid::PYRAMID_LEVELS],
    sizes: [[usize; 2]; viewer::pyramid::PYRAMID_LEVELS],
    min_gpu_level: usize,
    fallback_tex: Option<egui::TextureHandle>,
}

impl PyramidTextures {
    fn from_bundle(
        ctx: &egui::Context,
        name_prefix: &str,
        bundle: PyramidBundle,
        src_cs: ColorSpace,
        dst_cs: ColorSpace,
    ) -> Self {
        let mut levels: [Option<egui::TextureHandle>; viewer::pyramid::PYRAMID_LEVELS] =
            Default::default();
        for lvl in bundle.levels {
            if lvl.level < viewer::pyramid::PYRAMID_LEVELS {
                let img = build_color_image_from_rgba(lvl.size, &lvl.rgba, src_cs, dst_cs);
                let tex = ctx.load_texture(
                    format!("{name_prefix}_L{}", lvl.level),
                    img,
                    egui::TextureOptions::LINEAR,
                );
                levels[lvl.level] = Some(tex);
            }
        }
        let fallback_tex = bundle.fallback.map(|(size, rgba)| {
            let img = build_color_image_from_rgba(size, &rgba, src_cs, dst_cs);
            ctx.load_texture(
                format!("{name_prefix}_fallback"),
                img,
                egui::TextureOptions::LINEAR,
            )
        });
        Self {
            levels,
            sizes: bundle.all_sizes,
            min_gpu_level: bundle.min_gpu_level,
            fallback_tex,
        }
    }

    fn insert_levels(
        &mut self,
        ctx: &egui::Context,
        name_prefix: &str,
        new_levels: Vec<PyramidLevelData>,
        src_cs: ColorSpace,
        dst_cs: ColorSpace,
    ) {
        for lvl in new_levels {
            if lvl.level < viewer::pyramid::PYRAMID_LEVELS && self.levels[lvl.level].is_none() {
                self.sizes[lvl.level] = lvl.size;
                let img = build_color_image_from_rgba(lvl.size, &lvl.rgba, src_cs, dst_cs);
                let tex = ctx.load_texture(
                    format!("{name_prefix}_L{}", lvl.level),
                    img,
                    egui::TextureOptions::LINEAR,
                );
                self.levels[lvl.level] = Some(tex);
            }
        }
    }

    fn best_texture_for_level(&self, desired_level: usize) -> Option<egui::TextureId> {
        let start = desired_level.min(viewer::pyramid::MAX_PYRAMID_LEVEL);
        for lvl in start..viewer::pyramid::PYRAMID_LEVELS {
            if let Some(ref tex) = self.levels[lvl] {
                return Some(tex.id());
            }
        }
        for lvl in (0..start).rev() {
            if let Some(ref tex) = self.levels[lvl] {
                return Some(tex.id());
            }
        }
        self.fallback_tex.as_ref().map(|t| t.id())
    }

    fn evict_over(&mut self, max_side: usize) {
        for i in 0..self.levels.len() {
            let [w, h] = self.sizes[i];
            if w > max_side || h > max_side {
                self.levels[i] = None;
            }
        }
    }
}

struct JpegPreview {
    pyramid: PyramidTextures,
    color_space: ColorSpace,
    reduced_resolution: bool,
}

struct RawPreview {
    pyramid: PyramidTextures,
    develop_ms: f64,
    exposure_ev: f32,
    tone: ToneAdjustments,
    wb_temp_kelvin: Option<f32>,
    color_space: ColorSpace,
    show_clip: bool,
    requested_color_mode: DevelopColorMode,
    active_color_mode: DevelopColorMode,
    dcp_override: Option<PathBuf>,
    black_level_fix_enabled: bool,
    reduced_resolution: bool,
}

struct CachedPhoto {
    path: PathBuf,
    exif: NikonExifSummary,
    jpeg_preview: Option<JpegPreview>,
    raw_preview: Option<RawPreview>,
    cube_lut_name: Option<String>,
    dcp_profile_name: Option<String>,
    dcp_error: Option<String>,
    orig_w: usize,
    orig_h: usize,
    oriented_w: usize,
    oriented_h: usize,
    as_shot_kelvin: Option<f32>,
    analysis: Option<AnalysisMetrics>,
    analysis_error: Option<String>,
}

struct ViewportState {
    fit_mode: bool,
    zoom_phys: f32,
    pan_center_norm: egui::Pos2,
}

impl Default for ViewportState {
    fn default() -> Self {
        Self {
            fit_mode: true,
            zoom_phys: 1.0,
            pan_center_norm: egui::pos2(0.5, 0.5),
        }
    }
}

struct RawPickerApp {
    folder: Option<PathBuf>,
    files: Vec<PathBuf>,
    selected_idx: Option<usize>,
    view_mode: ViewMode,
    scroll_filmstrip_to_selected: bool,
    scroll_grid_to_selected: bool,
    grid_cols: usize,

    cache: VecDeque<CachedPhoto>,
    active_job_id: u64,
    latest_job_id: Arc<AtomicU64>,
    in_flight_path: Option<PathBuf>,
    last_nav_at: Instant,
    prefetch_in_flight: Option<PathBuf>,
    prefetch_job_id: u64,
    prefetch_failed: HashSet<PathBuf>,
    req_tx: mpsc::Sender<WorkerCmd>,
    evt_rx: mpsc::Receiver<WorkerEvent>,

    thumbs: Vec<Option<egui::TextureHandle>>,
    thumb_sources: Vec<Option<ThumbSource>>,
    thumb_dirty: Vec<bool>,
    thumbs_done: usize,
    active_thumb_gen: u64,
    thumb_gen: Arc<AtomicU64>,
    thumb_req_tx: mpsc::Sender<ThumbBatchRequest>,
    thumb_evt_rx: mpsc::Receiver<ThumbEvent>,
    header_tags: Vec<Option<HeaderRawTags>>,
    file_caps: Vec<Option<CameraCaps>>,
    analyzed_badges: HashMap<PathBuf, PhotoBadge>,

    triage_state: FolderTriageState,
    triage_filter: TriageFilter,
    sort_mode: SortMode,
    grid_visible_indices: Vec<usize>,
    grid_cache_dirty: bool,
    grid_counts: (usize, usize, usize, usize),
    folder_total_bytes: u64,
    bl_issue_count: usize,
    bl_fixed_count: usize,
    file_capture_raw: Vec<Option<String>>,
    auto_advance: bool,

    loading_preview: bool,
    loading_analysis: bool,
    status_error: Option<String>,

    display_source: DisplaySource,
    raw_exposure_ev: f32,
    raw_tone: ToneAdjustments,
    raw_wb_temp_by_path: HashMap<PathBuf, f32>,
    tone_input_edit: Option<(ToneInputField, String, String)>,
    raw_show_clip: bool,
    raw_use_dcp: bool,
    raw_use_cube_lut: bool,
    dcp_library_available: bool,
    dcp_choice_by_model: HashMap<String, Option<PathBuf>>,
    dcp_list_cache: HashMap<(String, String), Vec<PathBuf>>,
    black_level_fix_enabled: bool,
    display_color_space: ColorSpace,
    wet_lens: optics::WetLensDiopter,
    color_tex_seq: u64,
    show_af_box: bool,
    show_heatmap: bool,
    heatmap_in_flight: Option<(u64, PathBuf, bool)>,
    heatmap_opacity: f32,
    viewport: ViewportState,
    last_fit_zoom_phys: Option<f32>,
    max_texture_side: usize,
    level_req_key: Option<(u64, PathBuf, DisplaySource, usize)>,
    exact_state: ExactScaleState,

    export_in_progress: bool,
    export_status: Option<ExportStatus>,
    export_evt_tx: mpsc::Sender<ExportEvent>,
    export_evt_rx: mpsc::Receiver<ExportEvent>,

    bl_export_dialog: BatchBlExportDialogState,
    jpg_export_dialog: ExportJpgDialogState,
    gdrive: GDriveDialogState,
    overflow_popover_open: bool,
    #[cfg(feature = "mcp")]
    mcp: Option<McpIntegration>,
}

#[cfg(feature = "mcp")]
struct McpIntegration {
    rt: tokio::runtime::Runtime,
    client: egui_mcp_client::McpClient,
    screenshot_in_flight: bool,
}

#[cfg(feature = "mcp")]
impl McpIntegration {
    fn start() -> Option<Self> {
        use tracing_subscriber::layer::SubscriberExt;
        use tracing_subscriber::util::SubscriberInitExt;

        let rt = match tokio::runtime::Builder::new_multi_thread()
            .worker_threads(2)
            .enable_all()
            .build()
        {
            Ok(rt) => rt,
            Err(err) => {
                eprintln!("Failed to initialize MCP tokio runtime: {err}");
                return None;
            }
        };
        let (log_layer, log_buffer) = egui_mcp_client::McpLogLayer::new(1000);
        let client = egui_mcp_client::McpClient::new().with_log_buffer_sync(log_buffer);
        // Ignore error if a global tracing subscriber was already installed.
        let _ = tracing_subscriber::Registry::default()
            .with(log_layer)
            .try_init();
        {
            let _guard = rt.enter();
            let _server_handle = client.start_server();
        }
        Some(Self {
            rt,
            client,
            screenshot_in_flight: false,
        })
    }

    fn raw_input_hook(&mut self, ctx: &egui::Context, raw_input: &mut egui::RawInput) {
        let inputs = self.rt.block_on(self.client.take_pending_inputs());
        if !inputs.is_empty() {
            egui_mcp_client::inject_inputs(ctx, raw_input, inputs);
        }
    }

    fn post_update(&mut self, ctx: &egui::Context) {
        self.rt.block_on(self.client.record_frame_auto());

        let highlights = self.rt.block_on(self.client.get_highlights());
        if !highlights.is_empty() {
            egui_mcp_client::draw_highlights(ctx, &highlights);
        }

        let captured = ctx.input(|i| {
            i.events.iter().find_map(|ev| match ev {
                egui::Event::Screenshot { image, .. } => Some(Arc::clone(image)),
                _ => None,
            })
        });
        if let Some(image) = captured {
            let png_bytes = encode_color_image_png(&image);
            self.rt.block_on(self.client.set_screenshot(png_bytes));
            self.screenshot_in_flight = false;
        }

        if !self.screenshot_in_flight && self.rt.block_on(self.client.take_screenshot_request()) {
            self.screenshot_in_flight = true;
            ctx.send_viewport_cmd(egui::ViewportCommand::Screenshot(egui::UserData::default()));
        }

        ctx.request_repaint_after(Duration::from_millis(100));
    }
}

#[cfg(feature = "mcp")]
fn encode_color_image_png(image: &egui::ColorImage) -> Vec<u8> {
    // `egui-mcp-protocol` caps IPC messages at 1 MB (base64-encoded in JSON),
    // so keep the PNG comfortably under ~700 KB by stripping alpha (RGB) and
    // stepping down resolution only when needed.
    const MAX_PNG_BYTES: usize = 680 * 1024;
    let [w, h] = image.size;
    let src = image.as_raw();
    let start_step = if w > 1600 { 2 } else { 1 };

    let mut last_buf = Vec::new();
    for step in [start_step, start_step * 2, start_step * 3] {
        let dw = (w / step).max(1);
        let dh = (h / step).max(1);
        let mut rgb = Vec::with_capacity(dw * dh * 3);
        for y in 0..dh {
            let sy = y * step;
            for x in 0..dw {
                let si = (sy * w + x * step) * 4;
                rgb.push(src[si]);
                rgb.push(src[si + 1]);
                rgb.push(src[si + 2]);
            }
        }
        let mut buf = Vec::new();
        let mut encoder = png::Encoder::new(&mut buf, dw as u32, dh as u32);
        encoder.set_color(png::ColorType::Rgb);
        encoder.set_depth(png::BitDepth::Eight);
        encoder.set_compression(png::Compression::Fast);
        if let Ok(mut writer) = encoder.write_header() {
            if let Err(err) = writer.write_image_data(&rgb) {
                eprintln!("MCP screenshot PNG write failed: {err}");
            }
        }
        if buf.len() <= MAX_PNG_BYTES {
            return buf;
        }
        last_buf = buf;
    }
    last_buf
}

impl RawPickerApp {
    fn new(
        cc: &eframe::CreationContext<'_>,
        initial_folder: Option<PathBuf>,
        initial_file: Option<PathBuf>,
    ) -> Self {
        ui::theme::apply_obsidian_theme(&cc.egui_ctx);
        cc.egui_ctx.options_mut(|o| o.zoom_with_keyboard = false);

        let max_texture_side = cc
            .wgpu_render_state
            .as_ref()
            .map(|rs| rs.device.limits().max_texture_dimension_2d as usize)
            .filter(|&v| v > 0)
            .unwrap_or(8192);

        let latest_job_id = Arc::new(AtomicU64::new(0));
        let (req_tx, req_rx) = mpsc::channel::<WorkerCmd>();
        let (evt_tx, evt_rx) = mpsc::channel::<WorkerEvent>();

        let worker_ctx = cc.egui_ctx.clone();
        let worker_job_id = Arc::clone(&latest_job_id);
        thread::spawn(move || {
            worker_loop(req_rx, evt_tx, worker_job_id, worker_ctx, max_texture_side)
        });

        let thumb_gen = Arc::new(AtomicU64::new(0));
        let (thumb_req_tx, thumb_req_rx) = mpsc::channel::<ThumbBatchRequest>();
        let (thumb_evt_tx, thumb_evt_rx) = mpsc::channel::<ThumbEvent>();
        let thumb_ctx = cc.egui_ctx.clone();
        let thumb_worker_gen = Arc::clone(&thumb_gen);
        thread::spawn(move || {
            thumb_worker_loop(thumb_req_rx, thumb_evt_tx, thumb_worker_gen, thumb_ctx)
        });

        let (export_evt_tx, export_evt_rx) = mpsc::channel::<ExportEvent>();

        let mut app = Self {
            folder: None,
            files: Vec::new(),
            selected_idx: None,
            view_mode: ViewMode::Single,
            scroll_filmstrip_to_selected: false,
            scroll_grid_to_selected: false,
            grid_cols: 1,
            cache: VecDeque::with_capacity(CACHE_CAPACITY),
            active_job_id: 0,
            latest_job_id,
            in_flight_path: None,
            last_nav_at: Instant::now(),
            prefetch_in_flight: None,
            prefetch_job_id: 0,
            prefetch_failed: HashSet::new(),
            req_tx,
            evt_rx,
            thumbs: Vec::new(),
            thumb_sources: Vec::new(),
            thumb_dirty: Vec::new(),
            thumbs_done: 0,
            active_thumb_gen: 0,
            thumb_gen,
            thumb_req_tx,
            thumb_evt_rx,
            header_tags: Vec::new(),
            file_caps: Vec::new(),
            analyzed_badges: HashMap::new(),
            triage_state: FolderTriageState::default(),
            triage_filter: TriageFilter::All,
            sort_mode: SortMode::CaptureTime,
            grid_visible_indices: Vec::new(),
            grid_cache_dirty: true,
            grid_counts: (0, 0, 0, 0),
            folder_total_bytes: 0,
            bl_issue_count: 0,
            bl_fixed_count: 0,
            file_capture_raw: Vec::new(),
            auto_advance: false,
            loading_preview: false,
            loading_analysis: false,
            status_error: None,
            display_source: DisplaySource::GpuRaw,
            raw_exposure_ev: 0.0,
            raw_tone: ToneAdjustments::default(),
            raw_wb_temp_by_path: HashMap::new(),
            tone_input_edit: None,
            raw_show_clip: false,
            raw_use_dcp: false,
            raw_use_cube_lut: true,
            dcp_library_available: dcp::library_available(&dcp::dcp_library_root()),
            dcp_choice_by_model: HashMap::new(),
            dcp_list_cache: HashMap::new(),
            black_level_fix_enabled: true,
            display_color_space: ColorSpace::Srgb,
            wet_lens: optics::WetLensDiopter::None,
            color_tex_seq: 0,
            show_af_box: true,
            show_heatmap: false,
            heatmap_in_flight: None,
            heatmap_opacity: DEFAULT_HEATMAP_OPACITY,
            viewport: ViewportState::default(),
            last_fit_zoom_phys: None,
            max_texture_side,
            level_req_key: None,
            exact_state: ExactScaleState::default(),
            export_in_progress: false,
            export_status: None,
            export_evt_tx,
            export_evt_rx,
            bl_export_dialog: BatchBlExportDialogState::default(),
            jpg_export_dialog: ExportJpgDialogState::default(),
            gdrive: GDriveDialogState::default(),
            overflow_popover_open: false,
            #[cfg(feature = "mcp")]
            mcp: McpIntegration::start(),
        };

        if let Some(folder) = initial_folder {
            app.load_folder(folder, initial_file.as_deref());
        } else if let Some(file) = initial_file {
            app.status_error = Some(format!("Path not found: {}", file.display()));
        }

        app
    }

    fn load_folder(&mut self, folder: PathBuf, select_file: Option<&Path>) {
        self.status_error = None;
        if self.folder.is_some() {
            self.save_current_triage();
        }
        self.folder_total_bytes = 0;
        match scan_raw_files(&folder) {
            Ok(files) => {
                let restored_triage = load_folder_triage(&folder);
                self.folder = Some(folder);
                self.folder_total_bytes = 0;
                self.files = files;
                self.triage_state = restored_triage;
                self.triage_filter = TriageFilter::All;
                self.grid_cache_dirty = true;
                self.gdrive.plan = None;
                self.cache.clear();
                self.analyzed_badges.clear();
                self.raw_wb_temp_by_path.clear();
                self.tone_input_edit = None;
                self.viewport = ViewportState::default();
                self.last_fit_zoom_phys = None;
                self.level_req_key = None;
                self.exact_state = ExactScaleState::default();
                self.view_mode = if select_file.is_some() {
                    ViewMode::Single
                } else {
                    ViewMode::Grid
                };

                self.active_job_id = self.active_job_id.saturating_add(1);
                self.latest_job_id
                    .store(self.active_job_id, Ordering::Relaxed);
                self.in_flight_path = None;
                self.heatmap_in_flight = None;
                self.prefetch_in_flight = None;
                self.prefetch_job_id = self.prefetch_job_id.saturating_add(1);
                self.prefetch_failed.clear();
                self.loading_preview = false;
                self.loading_analysis = false;

                self.active_thumb_gen = self
                    .thumb_gen
                    .fetch_add(1, Ordering::Relaxed)
                    .saturating_add(1);
                self.thumbs = vec![None; self.files.len()];
                self.thumb_sources = (0..self.files.len()).map(|_| None).collect();
                self.thumb_dirty = vec![false; self.files.len()];
                self.header_tags = vec![None; self.files.len()];
                self.file_caps = vec![None; self.files.len()];
                self.file_capture_raw = vec![None; self.files.len()];
                self.thumbs_done = 0;
                self.grid_cache_dirty = true;
                self.refresh_grid_cache();

                if self.files.is_empty() {
                    self.selected_idx = None;
                    self.last_nav_at = Instant::now();
                    self.status_error = Some(
                        "No supported RAW (.NEF / .ARW / .CR2 / .CR3 / .ORF) files found in folder."
                            .to_string(),
                    );
                    return;
                }

                let _ = self.thumb_req_tx.send(ThumbBatchRequest {
                    batch_gen: self.active_thumb_gen,
                    paths: self.files.clone(),
                });

                let idx = if let Some(target) = select_file {
                    find_matching_file(&self.files, target).unwrap_or(0)
                } else if let Some(ref last_name) = self.triage_state.last_selected_file {
                    self.files
                        .iter()
                        .position(|p| file_basename(p).as_deref() == Some(last_name.as_str()))
                        .unwrap_or(0)
                } else {
                    0
                };
                if self.view_mode == ViewMode::Single {
                    self.select_index(idx);
                } else {
                    self.selected_idx = Some(idx);
                    self.triage_state.last_selected_file =
                        self.files.get(idx).and_then(|p| file_basename(p));
                    self.last_nav_at = Instant::now();
                    self.scroll_grid_to_selected = true;
                }
            }
            Err(err) => {
                self.status_error = Some(err);
            }
        }
    }

    fn mark_for_path(&self, path: &Path) -> TriageMark {
        file_basename(path)
            .and_then(|name| self.triage_state.marks.get(&name).copied())
            .unwrap_or(TriageMark::Unmarked)
    }

    fn mark_for_idx(&self, idx: usize) -> TriageMark {
        self.files
            .get(idx)
            .map(|p| self.mark_for_path(p))
            .unwrap_or(TriageMark::Unmarked)
    }

    fn is_bl_fixed_path(&self, path: &Path) -> bool {
        file_basename(path).is_some_and(|name| self.triage_state.bl_fixed_files.contains(&name))
    }

    fn has_bl_issue_path(&self, path: &Path) -> bool {
        self.analyzed_badges
            .get(path)
            .is_some_and(|b| b.bl_fix_applied)
            && !self.is_bl_fixed_path(path)
    }

    /// Recomputes the filtered + sorted index list and summary counts when dirty.
    fn refresh_grid_cache(&mut self) {
        if !self.grid_cache_dirty {
            return;
        }
        self.grid_cache_dirty = false;

        let all = self.files.len();
        let mut picked = 0usize;
        let mut rejected = 0usize;
        let mut bl_issue = 0usize;
        let mut bl_fixed = 0usize;
        for path in &self.files {
            match self.mark_for_path(path) {
                TriageMark::Picked => picked += 1,
                TriageMark::Rejected => rejected += 1,
                TriageMark::Unmarked => {}
            }
            if self.has_bl_issue_path(path) {
                bl_issue += 1;
            }
            if self.is_bl_fixed_path(path) {
                bl_fixed += 1;
            }
        }
        self.grid_counts = (all, picked, rejected, all.saturating_sub(picked + rejected));
        self.bl_issue_count = bl_issue;
        self.bl_fixed_count = bl_fixed;

        let mut visible: Vec<usize> = self
            .files
            .iter()
            .enumerate()
            .filter(|(_, path)| match self.triage_filter {
                TriageFilter::All => true,
                TriageFilter::Picked => self.mark_for_path(path) == TriageMark::Picked,
                TriageFilter::Rejected => self.mark_for_path(path) == TriageMark::Rejected,
                TriageFilter::Unmarked => self.mark_for_path(path) == TriageMark::Unmarked,
                TriageFilter::BlIssue => self.has_bl_issue_path(path),
            })
            .map(|(i, _)| i)
            .collect();

        let file_name_key = |idx: usize| -> &str {
            self.files[idx]
                .file_name()
                .and_then(|s| s.to_str())
                .unwrap_or("")
        };
        match self.sort_mode {
            SortMode::Filename => {
                visible.sort_by(|&a, &b| file_name_key(a).cmp(file_name_key(b)).then(a.cmp(&b)));
            }
            SortMode::CaptureTime => {
                visible.sort_by(|&a, &b| {
                    let da = self.file_capture_raw.get(a).and_then(|d| d.as_deref());
                    let db = self.file_capture_raw.get(b).and_then(|d| d.as_deref());
                    let by_date = match (da, db) {
                        (Some(x), Some(y)) => x.cmp(y),
                        (Some(_), None) => CmpOrdering::Less,
                        (None, Some(_)) => CmpOrdering::Greater,
                        (None, None) => CmpOrdering::Equal,
                    };
                    by_date
                        .then_with(|| file_name_key(a).cmp(file_name_key(b)))
                        .then(a.cmp(&b))
                });
            }
        }
        self.grid_visible_indices = visible;
    }

    /// Returns the cached filtered + sorted indices. Callers that mutate state
    /// must call `refresh_grid_cache` first (done by every mutator and per frame).
    fn visible_indices(&self) -> Vec<usize> {
        self.grid_visible_indices.clone()
    }

    fn triage_counts(&self) -> (usize, usize, usize, usize) {
        self.grid_counts
    }

    fn save_current_triage(&mut self) {
        let Some(ref folder) = self.folder else {
            return;
        };
        if let Some(idx) = self.selected_idx {
            if let Some(path) = self.files.get(idx) {
                self.triage_state.last_selected_file = file_basename(path);
            }
        }
        if let Err(err) = save_folder_triage(folder, &self.triage_state) {
            self.status_error = Some(err);
        }
    }

    fn set_mark_for_selected(&mut self, next_mark: TriageMark, advance_if_enabled: bool) {
        let Some(idx) = self.selected_idx else {
            return;
        };
        let Some(path) = self.files.get(idx) else {
            return;
        };
        let Some(name) = file_basename(path) else {
            return;
        };
        let prev_visible = self.visible_indices();
        if self.view_mode == ViewMode::Grid && !prev_visible.contains(&idx) {
            return;
        }
        match next_mark {
            TriageMark::Unmarked => {
                self.triage_state.marks.remove(&name);
            }
            TriageMark::Picked | TriageMark::Rejected => {
                self.triage_state.marks.insert(name, next_mark);
            }
        }
        self.save_current_triage();
        self.grid_cache_dirty = true;
        self.refresh_grid_cache();

        let new_visible = self.visible_indices();
        let still_visible = new_visible.contains(&idx);
        let should_advance = !still_visible
            || (advance_if_enabled && self.auto_advance && next_mark != TriageMark::Unmarked);
        if should_advance {
            if new_visible.is_empty() {
                if self.view_mode == ViewMode::Grid {
                    self.selected_idx = None;
                }
                return;
            }
            let next_idx = new_visible
                .iter()
                .copied()
                .find(|&vi| vi > idx)
                .or_else(|| {
                    prev_visible
                        .iter()
                        .position(|&vi| vi == idx)
                        .and_then(|pos| prev_visible.get(pos + 1).copied())
                        .filter(|vi| new_visible.contains(vi))
                })
                .or_else(|| {
                    if !still_visible {
                        new_visible
                            .iter()
                            .copied()
                            .rfind(|&vi| vi < idx)
                            .or_else(|| new_visible.last().copied())
                    } else {
                        None
                    }
                });
            if let Some(target_idx) = next_idx {
                if target_idx != idx {
                    if self.view_mode == ViewMode::Single {
                        self.select_index(target_idx);
                    } else {
                        self.selected_idx = Some(target_idx);
                        self.triage_state.last_selected_file =
                            self.files.get(target_idx).and_then(|p| file_basename(p));
                        self.last_nav_at = Instant::now();
                        self.scroll_grid_to_selected = true;
                    }
                }
            }
        }
    }

    fn toggle_pick_selected(&mut self) {
        let Some(idx) = self.selected_idx else {
            return;
        };
        let next = if self.mark_for_idx(idx) == TriageMark::Picked {
            TriageMark::Unmarked
        } else {
            TriageMark::Picked
        };
        self.set_mark_for_selected(next, true);
    }

    fn toggle_reject_selected(&mut self) {
        let Some(idx) = self.selected_idx else {
            return;
        };
        let next = if self.mark_for_idx(idx) == TriageMark::Rejected {
            TriageMark::Unmarked
        } else {
            TriageMark::Rejected
        };
        self.set_mark_for_selected(next, true);
    }

    fn clear_mark_selected(&mut self) {
        self.set_mark_for_selected(TriageMark::Unmarked, false);
    }

    fn set_triage_filter(&mut self, filter: TriageFilter) {
        if self.triage_filter == filter {
            return;
        }
        self.triage_filter = filter;
        self.grid_cache_dirty = true;
        self.refresh_grid_cache();
        let visible = self.visible_indices();
        if visible.is_empty() {
            if self.view_mode == ViewMode::Grid {
                self.selected_idx = None;
            }
            return;
        }
        if let Some(sel) = self.selected_idx {
            if visible.contains(&sel) {
                if self.view_mode == ViewMode::Grid {
                    self.scroll_grid_to_selected = true;
                } else {
                    self.scroll_filmstrip_to_selected = true;
                }
                return;
            }
        }
        let target = visible[0];
        if self.view_mode == ViewMode::Single {
            self.select_index(target);
        } else {
            self.selected_idx = Some(target);
            self.triage_state.last_selected_file =
                self.files.get(target).and_then(|p| file_basename(p));
            self.scroll_grid_to_selected = true;
        }
    }

    fn wb_temp_kelvin_for_path(&self, path: &Path) -> Option<f32> {
        self.raw_wb_temp_by_path.get(path).copied()
    }

    fn evict_farthest_if_full(&mut self) {
        while self.cache.len() >= CACHE_CAPACITY {
            let sel = self.selected_idx;
            let victim_pos = self
                .cache
                .iter()
                .enumerate()
                .max_by_key(|(cache_pos, entry)| {
                    let file_idx = self.files.iter().position(|p| p == &entry.path);
                    match (file_idx, sel) {
                        (None, _) => (true, true, usize::MAX, *cache_pos),
                        (Some(e_idx), Some(s_idx)) => {
                            let diff = e_idx as isize - s_idx as isize;
                            let is_protected = (-1..=2).contains(&diff);
                            (false, !is_protected, diff.unsigned_abs(), *cache_pos)
                        }
                        (Some(_), None) => (false, true, 0, *cache_pos),
                    }
                })
                .map(|(pos, _)| pos);
            if let Some(pos) = victim_pos {
                self.cache.remove(pos);
            } else {
                break;
            }
        }
    }

    fn evict_non_current_oversized(&mut self) {
        let current_path = if self.view_mode == ViewMode::Single {
            self.selected_idx.and_then(|i| self.files.get(i)).cloned()
        } else {
            None
        };
        for entry in &mut self.cache {
            if current_path.as_ref() == Some(&entry.path) {
                continue;
            }
            if let Some(ref mut jp) = entry.jpeg_preview {
                jp.pyramid.evict_over(4096);
            }
            if let Some(ref mut rp) = entry.raw_preview {
                rp.pyramid.evict_over(4096);
            }
        }
        if self
            .exact_state
            .active_key
            .as_ref()
            .is_some_and(|k| current_path.as_ref() != Some(&k.path))
        {
            self.exact_state.active_key = None;
            self.exact_state.requested_key = None;
        }
        if self
            .exact_state
            .cached
            .as_ref()
            .is_some_and(|c| current_path.as_ref() != Some(&c.key.path))
        {
            self.exact_state.cached = None;
            self.exact_state.active_key = None;
            self.exact_state.requested_key = None;
        }
        if current_path.is_none() {
            self.level_req_key = None;
        }
    }

    fn eager_full_res(&self) -> bool {
        !self.viewport.fit_mode && self.viewport.zoom_phys > 0.5
    }

    fn toggle_view_mode(&mut self) {
        match self.view_mode {
            ViewMode::Single => {
                self.view_mode = ViewMode::Grid;
                self.scroll_grid_to_selected = true;
                self.evict_non_current_oversized();
            }
            ViewMode::Grid => {
                self.open_selected_in_single_view();
            }
        }
    }

    fn open_selected_in_single_view(&mut self) {
        let visible = self.visible_indices();
        let Some(sel) = self.selected_idx else {
            return;
        };
        if !visible.contains(&sel) {
            return;
        }
        self.view_mode = ViewMode::Single;
        self.last_nav_at = Instant::now();
        self.load_selected();
    }

    fn load_selected(&mut self) {
        if self.files.is_empty() {
            return;
        }
        let idx = self.selected_idx.unwrap_or(0).min(self.files.len() - 1);
        let path = &self.files[idx];
        let in_flight = self.in_flight_path.as_ref() == Some(path)
            && (self.loading_preview || self.loading_analysis);
        if in_flight {
            self.selected_idx = Some(idx);
            self.scroll_filmstrip_to_selected = true;
            return;
        }
        self.select_index(idx);
    }

    fn move_grid_selection(&mut self, delta: isize) {
        let visible = self.visible_indices();
        if visible.is_empty() {
            return;
        }
        let next = match self
            .selected_idx
            .and_then(|sel| visible.iter().position(|&i| i == sel))
        {
            Some(pos) => {
                let npos = (pos as isize + delta).clamp(0, visible.len() as isize - 1) as usize;
                visible[npos]
            }
            None => {
                if delta < 0 {
                    visible[visible.len() - 1]
                } else {
                    visible[0]
                }
            }
        };
        if Some(next) != self.selected_idx {
            self.selected_idx = Some(next);
            self.triage_state.last_selected_file =
                self.files.get(next).and_then(|p| file_basename(p));
            self.last_nav_at = Instant::now();
        }
        self.scroll_grid_to_selected = true;
    }

    fn select_index(&mut self, idx: usize) {
        if idx >= self.files.len() {
            return;
        }
        let path = self.files[idx].clone();
        let already_loading_this = self.selected_idx == Some(idx)
            && self.in_flight_path.as_ref() == Some(&path)
            && (self.loading_preview || self.loading_analysis);
        if already_loading_this {
            self.scroll_filmstrip_to_selected = true;
            return;
        }

        self.active_job_id = self.active_job_id.saturating_add(1);
        let job_id = self.active_job_id;
        self.latest_job_id.store(job_id, Ordering::Relaxed);
        self.in_flight_path = None;
        self.heatmap_in_flight = None;
        self.loading_preview = false;
        self.loading_analysis = false;

        self.selected_idx = Some(idx);
        self.triage_state.last_selected_file = file_basename(&path);
        self.last_nav_at = Instant::now();
        self.scroll_filmstrip_to_selected = true;
        self.status_error = None;
        self.tone_input_edit = None;
        self.viewport = ViewportState::default();
        self.last_fit_zoom_phys = None;
        self.level_req_key = None;
        self.exact_state = ExactScaleState::default();
        if !self.export_in_progress {
            self.export_status = None;
        }

        let eager_full_res = self.eager_full_res();
        let desired_wb_temp = self.wb_temp_kelvin_for_path(&path);

        if let Some(pos) = self.cache.iter().position(|c| c.path == path) {
            if let Some(mut item) = self.cache.remove(pos) {
                if item
                    .analysis
                    .as_ref()
                    .is_some_and(|a| a.black_level_fix_enabled != self.black_level_fix_enabled)
                {
                    item.analysis = None;
                    item.analysis_error = None;
                    item.raw_preview = None;
                }
                let needs_analysis = item.analysis.is_none() && item.analysis_error.is_none();
                let needs_focus_heatmap = self.show_heatmap
                    && item.analysis.as_ref().is_some_and(|a| !a.focus_computed);
                let needs_jpeg = self.display_source == DisplaySource::EmbeddedJpeg
                    && !item
                        .jpeg_preview
                        .as_ref()
                        .is_some_and(|jp| jp.color_space == self.display_color_space);
                let desired_dcp_override =
                    self.current_dcp_override_for_model(item.exif.camera_model.as_deref());
                let desired_color_mode = self.effective_color_mode();
                let needs_redevelop = self.display_source == DisplaySource::GpuRaw
                    && item.analysis.as_ref().is_some_and(|a| a.used_gpu)
                    && !item.raw_preview.as_ref().is_some_and(|rp| {
                        (rp.exposure_ev - self.raw_exposure_ev).abs() <= 1e-4
                            && tone_bits(rp.tone) == tone_bits(self.raw_tone)
                            && opt_f32_bits(rp.wb_temp_kelvin) == opt_f32_bits(desired_wb_temp)
                            && rp.color_space == self.display_color_space
                            && rp.show_clip == self.raw_show_clip
                            && rp.requested_color_mode == desired_color_mode
                            && rp.dcp_override == desired_dcp_override
                            && rp.black_level_fix_enabled == self.black_level_fix_enabled
                    });
                self.cache.push_front(item);
                self.evict_non_current_oversized();
                if !needs_analysis {
                    self.loading_preview = false;
                    self.loading_analysis = false;
                    self.in_flight_path = None;
                    if needs_jpeg {
                        self.request_load_embedded_jpeg();
                    } else if needs_redevelop {
                        self.request_redevelop_raw();
                    }
                    if needs_focus_heatmap {
                        self.request_compute_focus_heatmap();
                    }
                    return;
                }
            }
        } else {
            self.evict_non_current_oversized();
        }

        self.in_flight_path = Some(path.clone());
        self.loading_preview = !self.has_cached_preview(&path);
        self.loading_analysis = true;

        if self
            .req_tx
            .send(WorkerCmd::LoadPhoto {
                job_id,
                path,
                display_source: self.display_source,
                exposure_ev: self.raw_exposure_ev,
                tone: self.raw_tone,
                wb_temp_kelvin: desired_wb_temp,
                dst_color_space: self.display_color_space,
                show_clip: self.raw_show_clip,
                color_mode: self.effective_color_mode(),
                dcp_choices: self.dcp_choice_by_model.clone(),
                black_level_fix_enabled: self.black_level_fix_enabled,
                eager_full_res,
                need_focus: self.show_heatmap,
            })
            .is_err()
        {
            self.in_flight_path = None;
            self.loading_preview = false;
            self.loading_analysis = false;
            self.status_error = Some("Background worker channel disconnected.".to_string());
        }
    }

    fn effective_color_mode(&self) -> DevelopColorMode {
        match (self.raw_use_cube_lut, self.raw_use_dcp) {
            (true, true) => DevelopColorMode::Auto,
            (true, false) => DevelopColorMode::CubeLut,
            (false, true) => DevelopColorMode::Dcp,
            (false, false) => DevelopColorMode::Linear,
        }
    }

    fn current_dcp_override_for_model(&self, camera_model: Option<&str>) -> Option<PathBuf> {
        camera_model
            .map(str::trim)
            .filter(|m| !m.is_empty())
            .and_then(|m| self.dcp_choice_by_model.get(m).cloned().flatten())
    }

    fn on_black_level_fix_toggled(&mut self) {
        self.grid_cache_dirty = true;
        self.active_job_id = self.active_job_id.saturating_add(1);
        let job_id = self.active_job_id;
        self.latest_job_id.store(job_id, Ordering::Relaxed);

        for entry in &mut self.cache {
            entry.analysis = None;
            entry.analysis_error = None;
            entry.raw_preview = None;
        }
        for badge in self.analyzed_badges.values_mut() {
            badge.bl_fix_applied = false;
        }
        self.in_flight_path = None;
        self.heatmap_in_flight = None;
        self.prefetch_in_flight = None;
        self.prefetch_job_id = self.prefetch_job_id.saturating_add(1);
        self.prefetch_failed.clear();
        self.loading_preview = false;
        self.loading_analysis = false;
        self.level_req_key = None;
        self.exact_state.cached = None;
        self.exact_state.requested_key = None;
        if self.view_mode != ViewMode::Single {
            return;
        }
        let Some(idx) = self.selected_idx else {
            return;
        };
        let Some(path) = self.files.get(idx).cloned() else {
            return;
        };

        self.in_flight_path = Some(path.clone());
        self.loading_preview = !self.has_cached_preview(&path);
        self.loading_analysis = true;
        let desired_wb_temp = self.wb_temp_kelvin_for_path(&path);

        if self
            .req_tx
            .send(WorkerCmd::LoadPhoto {
                job_id,
                path,
                display_source: self.display_source,
                exposure_ev: self.raw_exposure_ev,
                tone: self.raw_tone,
                wb_temp_kelvin: desired_wb_temp,
                dst_color_space: self.display_color_space,
                show_clip: self.raw_show_clip,
                color_mode: self.effective_color_mode(),
                dcp_choices: self.dcp_choice_by_model.clone(),
                black_level_fix_enabled: self.black_level_fix_enabled,
                eager_full_res: self.eager_full_res(),
                need_focus: self.show_heatmap,
            })
            .is_err()
        {
            self.in_flight_path = None;
            self.loading_preview = false;
            self.loading_analysis = false;
            self.status_error = Some("Background worker channel disconnected.".to_string());
        }
    }

    fn toggle_heatmap(&mut self) {
        self.show_heatmap = !self.show_heatmap;
        if self.show_heatmap {
            self.request_compute_focus_heatmap();
        }
    }

    fn request_compute_focus_heatmap(&mut self) {
        if !self.show_heatmap || self.view_mode != ViewMode::Single {
            return;
        }
        let Some(idx) = self.selected_idx else {
            return;
        };
        let Some(path) = self.files.get(idx).cloned() else {
            return;
        };
        if let Some(photo) = self.cache.iter().find(|c| c.path == path) {
            if photo
                .analysis
                .as_ref()
                .is_some_and(|a| a.focus_computed && a.black_level_fix_enabled == self.black_level_fix_enabled)
            {
                return;
            }
        }
        let req_key = (self.active_job_id, path.clone(), self.black_level_fix_enabled);
        if self.heatmap_in_flight.as_ref() == Some(&req_key) {
            return;
        }
        self.heatmap_in_flight = Some(req_key);
        let _ = self.req_tx.send(WorkerCmd::ComputeFocusHeatmap {
            job_id: self.active_job_id,
            path,
            black_level_fix_enabled: self.black_level_fix_enabled,
        });
    }

    fn request_redevelop_raw(&mut self) {
        let Some(idx) = self.selected_idx else {
            return;
        };
        let Some(path) = self.files.get(idx).cloned() else {
            return;
        };
        self.level_req_key = None;
        self.exact_state.cached = None;
        self.exact_state.requested_key = None;
        let job_id = self.active_job_id;
        let wb_temp_kelvin = self.wb_temp_kelvin_for_path(&path);
        let _ = self.req_tx.send(WorkerCmd::ReDevelopRaw {
            job_id,
            path,
            exposure_ev: self.raw_exposure_ev,
            tone: self.raw_tone,
            wb_temp_kelvin,
            dst_color_space: self.display_color_space,
            show_clip: self.raw_show_clip,
            color_mode: self.effective_color_mode(),
            dcp_choices: self.dcp_choice_by_model.clone(),
            black_level_fix_enabled: self.black_level_fix_enabled,
            eager_full_res: self.eager_full_res(),
        });
    }

    fn request_load_embedded_jpeg(&mut self) {
        let Some(idx) = self.selected_idx else {
            return;
        };
        let Some(path) = self.files.get(idx).cloned() else {
            return;
        };
        self.level_req_key = None;
        self.exact_state.cached = None;
        self.exact_state.requested_key = None;
        let job_id = self.active_job_id;
        self.loading_preview = true;
        let _ = self.req_tx.send(WorkerCmd::LoadEmbeddedJpeg {
            job_id,
            path,
            eager_full_res: self.eager_full_res(),
        });
    }

    fn toggle_display_source(&mut self) {
        self.display_source = match self.display_source {
            DisplaySource::EmbeddedJpeg => DisplaySource::GpuRaw,
            DisplaySource::GpuRaw => DisplaySource::EmbeddedJpeg,
        };
        self.level_req_key = None;
        self.exact_state.cached = None;
        self.exact_state.requested_key = None;
        match self.display_source {
            DisplaySource::GpuRaw => {
                let desired_color_mode = self.effective_color_mode();
                let needs_redevelop = self.current_photo().is_some_and(|photo| {
                    let desired_dcp_override =
                        self.current_dcp_override_for_model(photo.exif.camera_model.as_deref());
                    let desired_wb_temp = self.wb_temp_kelvin_for_path(&photo.path);
                    photo.analysis.as_ref().is_some_and(|a| a.used_gpu)
                        && !photo.raw_preview.as_ref().is_some_and(|rp| {
                            (rp.exposure_ev - self.raw_exposure_ev).abs() <= 1e-4
                                && tone_bits(rp.tone) == tone_bits(self.raw_tone)
                                && opt_f32_bits(rp.wb_temp_kelvin) == opt_f32_bits(desired_wb_temp)
                                && rp.color_space == self.display_color_space
                                && rp.show_clip == self.raw_show_clip
                                && rp.requested_color_mode == desired_color_mode
                                && rp.dcp_override == desired_dcp_override
                                && rp.black_level_fix_enabled == self.black_level_fix_enabled
                        })
                });
                if needs_redevelop {
                    self.request_redevelop_raw();
                }
            }
            DisplaySource::EmbeddedJpeg => {
                let needs_jpeg = self.current_photo().is_some_and(|photo| {
                    !photo
                        .jpeg_preview
                        .as_ref()
                        .is_some_and(|jp| jp.color_space == self.display_color_space)
                });
                if needs_jpeg {
                    self.request_load_embedded_jpeg();
                }
            }
        }
    }

    fn has_cached_preview(&self, path: &Path) -> bool {
        self.cache.iter().any(|c| c.path == path)
    }

    fn current_photo(&self) -> Option<&CachedPhoto> {
        let idx = self.selected_idx?;
        let path = self.files.get(idx)?;
        self.cache.iter().find(|c| &c.path == path)
    }

    fn step_selection(&mut self, delta: isize) {
        let visible = self.visible_indices();
        if visible.is_empty() {
            return;
        }
        let next = match self
            .selected_idx
            .and_then(|sel| visible.iter().position(|&i| i == sel))
        {
            Some(pos) => {
                let npos = (pos as isize + delta).clamp(0, visible.len() as isize - 1) as usize;
                visible[npos]
            }
            None => {
                if delta < 0 {
                    visible[visible.len() - 1]
                } else {
                    visible[0]
                }
            }
        };
        if Some(next) != self.selected_idx {
            self.select_index(next);
        }
    }

    fn record_exif_caps(&mut self, idx: usize, exif: &NikonExifSummary) -> bool {
        let mut capture_changed = false;
        if idx < self.file_capture_raw.len()
            && self.file_capture_raw[idx].is_none()
            && exif.capture_datetime_raw.is_some()
        {
            self.file_capture_raw[idx] = exif.capture_datetime_raw.clone();
            capture_changed = true;
        }
        if idx < self.file_caps.len() && self.file_caps[idx].is_none() {
            let caps = caps_for_vendor_model(
                exif.vendor,
                exif.camera_model.as_deref().unwrap_or(""),
            );
            self.file_caps[idx] = Some(caps);
        }
        capture_changed
    }

    fn folder_has_bl_fix_camera(&self) -> bool {
        self.file_caps
            .iter()
            .flatten()
            .any(|c| c.black_level_notch_fix)
    }

    fn current_caps(&self) -> Option<CameraCaps> {
        if let Some(photo) = self.current_photo() {
            return Some(caps_for_vendor_model(
                photo.exif.vendor,
                photo.exif.camera_model.as_deref().unwrap_or(""),
            ));
        }
        self.selected_idx
            .and_then(|i| self.file_caps.get(i).copied().flatten())
    }

    fn drain_thumb_events(&mut self, ctx: &egui::Context) {
        let mut any_capture_changed = false;
        while let Ok(evt) = self.thumb_evt_rx.try_recv() {
            match evt {
                ThumbEvent::FolderSize {
                    batch_gen,
                    total_bytes,
                } => {
                    if batch_gen != self.active_thumb_gen {
                        continue;
                    }
                    self.folder_total_bytes = total_bytes;
                }
                ThumbEvent::Ready {
                    batch_gen,
                    index,
                    source,
                    exif,
                } => {
                    if batch_gen != self.active_thumb_gen {
                        continue;
                    }
                    self.thumbs_done = (self.thumbs_done + 1).min(self.files.len());
                    if index < self.thumb_sources.len() {
                        self.thumb_dirty[index] = source.is_some();
                        self.thumb_sources[index] = source;
                    }
                    if let Some(ref ex) = exif {
                        if index < self.header_tags.len() {
                            self.header_tags[index] = Some(header_tags_from_exif(ex));
                        }
                        if self.record_exif_caps(index, ex) {
                            any_capture_changed = true;
                        }
                    }
                }
            }
        }
        if any_capture_changed && self.sort_mode == SortMode::CaptureTime {
            self.grid_cache_dirty = true;
        }
        self.upload_dirty_thumbs(ctx);
    }

    fn upload_dirty_thumbs(&mut self, ctx: &egui::Context) {
        const MAX_UPLOADS_PER_FRAME: usize = 64;
        let mut uploaded = 0usize;
        let mut more_dirty = false;
        let dst = self.display_color_space;
        let batch_gen = self.active_thumb_gen;

        for index in 0..self.thumb_dirty.len() {
            if !self.thumb_dirty[index] {
                continue;
            }
            if uploaded >= MAX_UPLOADS_PER_FRAME {
                more_dirty = true;
                break;
            }
            self.thumb_dirty[index] = false;
            if let Some(ref src) = self.thumb_sources[index] {
                let img = build_color_image_from_rgba(src.size, &src.rgba, src.color_space, dst);
                let seq = self.color_tex_seq;
                self.color_tex_seq = self.color_tex_seq.saturating_add(1);
                let tex = ctx.load_texture(
                    format!("thumb_{batch_gen}_{index}_{seq}"),
                    img,
                    egui::TextureOptions::LINEAR,
                );
                if index < self.thumbs.len() {
                    self.thumbs[index] = Some(tex);
                }
                uploaded += 1;
            }
        }

        if more_dirty {
            ctx.request_repaint();
        }
    }

    fn on_display_color_space_changed(&mut self, ctx: &egui::Context) {
        let dst = self.display_color_space;
        self.exact_state.cached = None;
        self.exact_state.requested_key = None;
        self.level_req_key = None;

        for entry in &mut self.cache {
            if entry
                .jpeg_preview
                .as_ref()
                .is_some_and(|jp| jp.color_space != dst)
            {
                entry.jpeg_preview = None;
            }
        }
        for i in 0..self.thumb_sources.len() {
            if self.thumb_sources[i].is_some() {
                self.thumb_dirty[i] = true;
            }
        }
        self.upload_dirty_thumbs(ctx);
        if self.display_source == DisplaySource::GpuRaw {
            let needs_jpeg_fallback = self
                .current_photo()
                .is_some_and(|p| p.analysis.is_none() && p.analysis_error.is_some());
            if needs_jpeg_fallback {
                self.request_load_embedded_jpeg();
            } else {
                self.request_redevelop_raw();
            }
        } else if self.view_mode == ViewMode::Single {
            self.request_load_embedded_jpeg();
        }
    }

    fn drain_worker_events(&mut self, ctx: &egui::Context) {
        while let Ok(evt) = self.evt_rx.try_recv() {
            match evt {
                WorkerEvent::PreviewReady(payload) => {
                    let is_manual = payload.exif.focus_mode == FocusMode::Manual;
                    let badge = self
                        .analyzed_badges
                        .entry(payload.path.clone())
                        .or_insert_with(|| PhotoBadge {
                            is_manual,
                            ..Default::default()
                        });
                    badge.is_manual = is_manual;
                    if let Some(idx) = self.files.iter().position(|p| p == &payload.path) {
                        if idx < self.header_tags.len() && self.header_tags[idx].is_none() {
                            self.header_tags[idx] = Some(header_tags_from_exif(&payload.exif));
                        }
                        if self.record_exif_caps(idx, &payload.exif)
                            && self.sort_mode == SortMode::CaptureTime
                        {
                            self.grid_cache_dirty = true;
                        }
                    }

                    let seq = self.color_tex_seq;
                    self.color_tex_seq = self.color_tex_seq.saturating_add(1);
                    let reduced_resolution = payload.pyramid.reduced_resolution;
                    let name_prefix = format!("photo_{}_{seq}", payload.job_id);
                    let pyramid = PyramidTextures::from_bundle(
                        ctx,
                        &name_prefix,
                        payload.pyramid,
                        payload.exif.color_space,
                        self.display_color_space,
                    );

                    let jpeg_preview = JpegPreview {
                        pyramid,
                        color_space: self.display_color_space,
                        reduced_resolution,
                    };

                    let is_current_photo = self
                        .selected_idx
                        .and_then(|i| self.files.get(i))
                        .is_some_and(|p| p == &payload.path);

                    if let Some(entry) = self.cache.iter_mut().find(|c| c.path == payload.path) {
                        entry.jpeg_preview = Some(jpeg_preview);
                        entry.orig_w = payload.orig_w;
                        entry.orig_h = payload.orig_h;
                        entry.oriented_w = payload.oriented_w;
                        entry.oriented_h = payload.oriented_h;
                    } else {
                        self.evict_farthest_if_full();
                        self.cache.push_front(CachedPhoto {
                            path: payload.path,
                            exif: payload.exif,
                            jpeg_preview: Some(jpeg_preview),
                            raw_preview: None,
                            cube_lut_name: None,
                            dcp_profile_name: None,
                            dcp_error: None,
                            orig_w: payload.orig_w,
                            orig_h: payload.orig_h,
                            oriented_w: payload.oriented_w,
                            oriented_h: payload.oriented_h,
                            as_shot_kelvin: None,
                            analysis: None,
                            analysis_error: None,
                        });
                    }

                    self.evict_non_current_oversized();
                    if is_current_photo {
                        self.level_req_key = None;
                    }
                    if payload.job_id == self.active_job_id {
                        self.loading_preview = false;
                        if !self.loading_analysis {
                            ctx.request_repaint_after(Duration::from_millis(260));
                        }
                    }
                }
                WorkerEvent::RawDirectReady(payload) => {
                    if payload.black_level_fix_enabled != self.black_level_fix_enabled {
                        continue;
                    }
                    let is_current_photo = self
                        .selected_idx
                        .and_then(|i| self.files.get(i))
                        .is_some_and(|p| p == &payload.path);
                    let job_id = payload.job_id;
                    let focus_computed = payload.analysis.focus_computed;
                    let focus_attempted = payload.analysis.focus_attempted;
                    if (focus_computed || focus_attempted)
                        && self
                            .heatmap_in_flight
                            .as_ref()
                            .is_some_and(|(jid, p, bl)| {
                                *jid == job_id
                                    && p == &payload.path
                                    && *bl == payload.black_level_fix_enabled
                            })
                    {
                        self.heatmap_in_flight = None;
                    }
                    self.insert_raw_direct_payload(ctx, *payload, "photo_raw_direct", true);
                    self.evict_non_current_oversized();
                    if is_current_photo {
                        self.level_req_key = None;
                    }
                    if job_id == self.active_job_id {
                        self.loading_preview = false;
                        self.loading_analysis = false;
                        self.in_flight_path = None;
                        if is_current_photo
                            && self.show_heatmap
                            && !focus_computed
                            && !focus_attempted
                        {
                            self.request_compute_focus_heatmap();
                        }
                        ctx.request_repaint_after(Duration::from_millis(260));
                    }
                }
                WorkerEvent::RawPreviewReady {
                    job_id,
                    path,
                    pyramid: bundle,
                    develop_ms,
                    exposure_ev,
                    tone,
                    wb_temp_kelvin,
                    as_shot_kelvin,
                    color_space,
                    show_clip,
                    requested_color_mode,
                    active_color_mode,
                    dcp_override,
                    black_level_fix_enabled,
                    cube_lut_name,
                    dcp_profile_name,
                    dcp_error,
                } => {
                    let is_current_photo = self
                        .selected_idx
                        .and_then(|i| self.files.get(i))
                        .is_some_and(|p| p == &path);
                    if black_level_fix_enabled != self.black_level_fix_enabled
                        || job_id != self.active_job_id
                        || !is_current_photo
                    {
                        continue;
                    }
                    if let Some(entry) = self.cache.iter_mut().find(|c| c.path == path) {
                        let seq = self.color_tex_seq;
                        self.color_tex_seq = self.color_tex_seq.saturating_add(1);
                        let reduced_resolution = bundle.reduced_resolution;
                        let name_prefix = format!("photo_raw_{job_id}_{seq}");
                        let pyramid = PyramidTextures::from_bundle(
                            ctx,
                            &name_prefix,
                            bundle,
                            color_space,
                            color_space,
                        );
                        entry.raw_preview = Some(RawPreview {
                            pyramid,
                            develop_ms,
                            exposure_ev,
                            tone,
                            wb_temp_kelvin,
                            color_space,
                            show_clip,
                            requested_color_mode,
                            active_color_mode,
                            dcp_override,
                            black_level_fix_enabled,
                            reduced_resolution,
                        });
                        if as_shot_kelvin.is_some() {
                            entry.as_shot_kelvin = as_shot_kelvin;
                        }
                        entry.cube_lut_name = cube_lut_name;
                        entry.dcp_profile_name = dcp_profile_name;
                        entry.dcp_error = dcp_error;
                        self.level_req_key = None;
                    }
                    self.evict_non_current_oversized();
                }
                WorkerEvent::PyramidLevelsReady {
                    job_id,
                    path,
                    display_source,
                    color_space,
                    exposure_ev,
                    tone,
                    wb_temp_kelvin,
                    show_clip,
                    requested_color_mode,
                    dcp_override,
                    black_level_fix_enabled,
                    levels,
                } => {
                    let is_current_photo = self
                        .selected_idx
                        .and_then(|i| self.files.get(i))
                        .is_some_and(|p| p == &path);
                    if self.view_mode != ViewMode::Single
                        || job_id != self.active_job_id
                        || !is_current_photo
                    {
                        continue;
                    }
                    let dst_cs = self.display_color_space;
                    let desired_color_mode = self.effective_color_mode();
                    let seq = self.color_tex_seq;
                    self.color_tex_seq = self.color_tex_seq.saturating_add(1);
                    let mut inserted = false;
                    if let Some(entry) = self.cache.iter_mut().find(|c| c.path == path) {
                        match display_source {
                            DisplaySource::EmbeddedJpeg => {
                                if let Some(ref mut jp) = entry.jpeg_preview {
                                    if jp.color_space == dst_cs {
                                        jp.pyramid.insert_levels(
                                            ctx,
                                            &format!("photo_lvl_{job_id}_{seq}"),
                                            levels,
                                            entry.exif.color_space,
                                            dst_cs,
                                        );
                                        inserted = true;
                                    }
                                }
                            }
                            DisplaySource::GpuRaw => {
                                if black_level_fix_enabled == self.black_level_fix_enabled {
                                    if let Some(ref mut rp) = entry.raw_preview {
                                        if (rp.exposure_ev - exposure_ev).abs() <= 1e-4
                                            && tone_bits(rp.tone) == tone_bits(tone)
                                            && opt_f32_bits(rp.wb_temp_kelvin)
                                                == opt_f32_bits(wb_temp_kelvin)
                                            && rp.color_space == color_space
                                            && rp.show_clip == show_clip
                                            && rp.requested_color_mode == requested_color_mode
                                            && requested_color_mode == desired_color_mode
                                            && rp.dcp_override == dcp_override
                                        {
                                            rp.pyramid.insert_levels(
                                                ctx,
                                                &format!("photo_raw_lvl_{job_id}_{seq}"),
                                                levels,
                                                color_space,
                                                color_space,
                                            );
                                            inserted = true;
                                        }
                                    }
                                }
                            }
                        }
                    }
                    if !inserted {
                        self.level_req_key = None;
                    }
                    self.evict_non_current_oversized();
                }
                WorkerEvent::ExactScaleReady {
                    job_id,
                    key,
                    size,
                    rgba,
                } => {
                    let is_current_photo = self
                        .selected_idx
                        .and_then(|i| self.files.get(i))
                        .is_some_and(|p| p == &key.path);
                    if self.view_mode != ViewMode::Single
                        || job_id != self.active_job_id
                        || !is_current_photo
                        || self.exact_state.active_key.as_ref() != Some(&key)
                    {
                        continue;
                    }
                    let seq = self.color_tex_seq;
                    self.color_tex_seq = self.color_tex_seq.saturating_add(1);
                    let img = egui::ColorImage::from_rgba_unmultiplied(size, &rgba);
                    let tex = ctx.load_texture(
                        format!("photo_exact_{job_id}_{seq}"),
                        img,
                        egui::TextureOptions::LINEAR,
                    );
                    self.exact_state.cached = Some(ExactScaleCached { key, tex, size });
                }
                WorkerEvent::AnalysisReady(payload) => {
                    if payload.black_level_fix_enabled != self.black_level_fix_enabled {
                        continue;
                    }
                    let is_current_photo = self
                        .selected_idx
                        .and_then(|i| self.files.get(i))
                        .is_some_and(|p| p == &payload.path);
                    let is_manual = self
                        .cache
                        .iter()
                        .find(|c| c.path == payload.path)
                        .is_some_and(|c| c.exif.focus_mode == FocusMode::Manual)
                        || self
                            .analyzed_badges
                            .get(&payload.path)
                            .is_some_and(|b| b.is_manual);
                    let prev_bl = self
                        .analyzed_badges
                        .get(&payload.path)
                        .is_some_and(|b| b.bl_fix_applied);
                    let new_badge = badge_from_metrics(&payload.metrics, is_manual);
                    if prev_bl != new_badge.bl_fix_applied {
                        self.grid_cache_dirty = true;
                    }
                    self.analyzed_badges.insert(payload.path.clone(), new_badge);
                    let focus_computed = payload.metrics.focus_computed;
                    let focus_attempted = payload.metrics.focus_attempted;
                    if (focus_computed || focus_attempted)
                        && self
                            .heatmap_in_flight
                            .as_ref()
                            .is_some_and(|(jid, p, bl)| {
                                *jid == payload.job_id
                                    && p == &payload.path
                                    && *bl == payload.black_level_fix_enabled
                            })
                    {
                        self.heatmap_in_flight = None;
                    }
                    if let Some(entry) = self.cache.iter_mut().find(|c| c.path == payload.path) {
                        if payload.metrics.as_shot_kelvin.is_some() {
                            entry.as_shot_kelvin = payload.metrics.as_shot_kelvin;
                        }
                        entry.analysis = Some(payload.metrics);
                        entry.analysis_error = None;
                    }
                    if payload.job_id == self.active_job_id {
                        self.loading_analysis = false;
                        self.in_flight_path = None;
                        if is_current_photo
                            && self.show_heatmap
                            && !focus_computed
                            && !focus_attempted
                        {
                            self.request_compute_focus_heatmap();
                        }
                        if !self.loading_preview {
                            ctx.request_repaint_after(Duration::from_millis(260));
                        }
                    }
                }
                WorkerEvent::FocusHeatmapReady {
                    job_id,
                    path,
                    black_level_fix_enabled,
                    af_ln_r,
                    af_clipped_warn,
                    low_snr,
                    cells,
                } => {
                    if self
                        .heatmap_in_flight
                        .as_ref()
                        .is_some_and(|(jid, p, bl)| {
                            *jid == job_id && p == &path && *bl == black_level_fix_enabled
                        })
                    {
                        self.heatmap_in_flight = None;
                    }
                    if black_level_fix_enabled != self.black_level_fix_enabled {
                        continue;
                    }
                    if let Some(entry) = self.cache.iter_mut().find(|c| c.path == path) {
                        if let Some(ref mut m) = entry.analysis {
                            m.af_ln_r = af_ln_r;
                            m.af_clipped_warn = af_clipped_warn;
                            m.low_snr = low_snr;
                            m.cells = cells;
                            m.focus_computed = true;
                            m.focus_attempted = true;
                        }
                        entry.analysis_error = None;
                    }
                }
                WorkerEvent::FocusHeatmapError {
                    job_id,
                    path,
                    message,
                } => {
                    if self
                        .heatmap_in_flight
                        .as_ref()
                        .is_some_and(|(jid, p, _)| *jid == job_id && p == &path)
                    {
                        self.heatmap_in_flight = None;
                    }
                    if job_id == self.active_job_id {
                        if let Some(entry) = self.cache.iter_mut().find(|c| c.path == path) {
                            if let Some(ref mut m) = entry.analysis {
                                m.focus_attempted = true;
                            }
                            entry.analysis_error = Some(message);
                        }
                    }
                }
                WorkerEvent::PreviewError {
                    job_id,
                    path,
                    message,
                } => {
                    let is_current = self
                        .selected_idx
                        .and_then(|i| self.files.get(i))
                        .is_some_and(|p| p == &path);
                    if job_id == self.active_job_id {
                        self.loading_preview = false;
                        self.loading_analysis = false;
                        self.in_flight_path = None;
                        self.heatmap_in_flight = None;
                        if is_current {
                            self.status_error = Some(message);
                        }
                    }
                }
                WorkerEvent::AnalysisError {
                    job_id,
                    path,
                    message,
                } => {
                    if job_id == self.active_job_id {
                        if let Some(entry) = self.cache.iter_mut().find(|c| c.path == path) {
                            entry.analysis_error = Some(message.clone());
                        }
                        self.loading_analysis = false;
                        self.in_flight_path = None;
                        self.heatmap_in_flight = None;
                    }
                }
                WorkerEvent::PrefetchReady(payload) => {
                    if payload.job_id == self.prefetch_job_id {
                        self.prefetch_in_flight = None;
                    }
                    if payload.job_id != self.prefetch_job_id
                        || payload.black_level_fix_enabled != self.black_level_fix_enabled
                        || !self.files.iter().any(|p| p == &payload.path)
                    {
                        continue;
                    }
                    let is_current_photo = self
                        .selected_idx
                        .and_then(|i| self.files.get(i))
                        .is_some_and(|p| p == &payload.path);
                    self.insert_raw_direct_payload(ctx, *payload, "photo_raw_prefetch", false);
                    self.evict_non_current_oversized();
                    if is_current_photo {
                        self.level_req_key = None;
                    }
                }
                WorkerEvent::PrefetchAborted { job_id, path: _ } => {
                    if job_id == self.prefetch_job_id {
                        self.prefetch_in_flight = None;
                    }
                }
                WorkerEvent::PrefetchFailed { job_id, path } => {
                    if job_id == self.prefetch_job_id {
                        self.prefetch_in_flight = None;
                        self.prefetch_failed.insert(path);
                    }
                }
            }
        }
    }

    fn insert_raw_direct_payload(
        &mut self,
        ctx: &egui::Context,
        payload: RawDirectPayload,
        prefix: &str,
        push_front: bool,
    ) {
        let is_manual = payload.exif.focus_mode == FocusMode::Manual;
        let prev_bl = self
            .analyzed_badges
            .get(&payload.path)
            .is_some_and(|b| b.bl_fix_applied);
        let new_badge = badge_from_metrics(&payload.analysis, is_manual);
        if prev_bl != new_badge.bl_fix_applied {
            self.grid_cache_dirty = true;
        }
        self.analyzed_badges.insert(payload.path.clone(), new_badge);
        if let Some(idx) = self.files.iter().position(|p| p == &payload.path) {
            if idx < self.header_tags.len() && self.header_tags[idx].is_none() {
                self.header_tags[idx] = Some(header_tags_from_exif(&payload.exif));
            }
            if self.record_exif_caps(idx, &payload.exif)
                && self.sort_mode == SortMode::CaptureTime
            {
                self.grid_cache_dirty = true;
            }
        }

        let seq = self.color_tex_seq;
        self.color_tex_seq = self.color_tex_seq.saturating_add(1);
        let reduced_resolution = payload.pyramid.reduced_resolution;
        let name_prefix = format!("{prefix}_{}_{seq}", payload.job_id);
        let pyramid = PyramidTextures::from_bundle(
            ctx,
            &name_prefix,
            payload.pyramid,
            payload.color_space,
            payload.color_space,
        );
        let raw_preview = RawPreview {
            pyramid,
            develop_ms: payload.develop_ms,
            exposure_ev: payload.exposure_ev,
            tone: payload.tone,
            wb_temp_kelvin: payload.wb_temp_kelvin,
            color_space: payload.color_space,
            show_clip: payload.show_clip,
            requested_color_mode: payload.requested_color_mode,
            active_color_mode: payload.active_color_mode,
            dcp_override: payload.dcp_override,
            black_level_fix_enabled: payload.black_level_fix_enabled,
            reduced_resolution,
        };

        let existing_jpeg = self
            .cache
            .iter()
            .position(|c| c.path == payload.path)
            .and_then(|pos| self.cache.remove(pos))
            .and_then(|c| c.jpeg_preview);

        self.evict_farthest_if_full();

        let item = CachedPhoto {
            path: payload.path,
            exif: payload.exif,
            jpeg_preview: existing_jpeg,
            raw_preview: Some(raw_preview),
            cube_lut_name: payload.cube_lut_name,
            dcp_profile_name: payload.dcp_profile_name,
            dcp_error: payload.dcp_error,
            orig_w: payload.orig_w,
            orig_h: payload.orig_h,
            oriented_w: payload.oriented_w,
            oriented_h: payload.oriented_h,
            as_shot_kelvin: payload.analysis.as_shot_kelvin,
            analysis: Some(payload.analysis),
            analysis_error: None,
        };
        if push_front {
            self.cache.push_front(item);
        } else {
            self.cache.push_back(item);
        }
    }

    fn maybe_dispatch_prefetch(&mut self, ctx: &egui::Context) {
        if self.view_mode != ViewMode::Single
            || self.loading_preview
            || self.loading_analysis
            || self.prefetch_in_flight.is_some()
        {
            return;
        }
        let Some(sel) = self.selected_idx else {
            return;
        };
        if sel >= self.files.len() {
            return;
        }
        let visible = self.visible_indices();
        let Some(pos) = visible.iter().position(|&i| i == sel) else {
            return;
        };
        let settle_delay = Duration::from_millis(250);
        let elapsed = self.last_nav_at.elapsed();
        if elapsed < settle_delay {
            ctx.request_repaint_after(
                Duration::from_millis(260)
                    .saturating_sub(elapsed)
                    .max(Duration::from_millis(10)),
            );
            return;
        }

        let mut candidates = Vec::with_capacity(3);
        if pos + 1 < visible.len() {
            candidates.push(visible[pos + 1]);
        }
        if pos + 2 < visible.len() {
            candidates.push(visible[pos + 2]);
        }
        if pos > 0 {
            candidates.push(visible[pos - 1]);
        }

        let Some(target_path) = candidates
            .into_iter()
            .filter_map(|idx| self.files.get(idx))
            .find(|path| {
                !self.cache.iter().any(|c| &c.path == *path)
                    && !self.prefetch_failed.contains(*path)
            })
            .cloned()
        else {
            return;
        };

        self.prefetch_job_id = self.prefetch_job_id.saturating_add(1);
        let job_id = self.prefetch_job_id;

        let wb_temp_kelvin = self.wb_temp_kelvin_for_path(&target_path);
        self.prefetch_in_flight = Some(target_path.clone());
        if self
            .req_tx
            .send(WorkerCmd::PrefetchRaw {
                job_id,
                path: target_path.clone(),
                exposure_ev: self.raw_exposure_ev,
                tone: self.raw_tone,
                wb_temp_kelvin,
                dst_color_space: self.display_color_space,
                show_clip: self.raw_show_clip,
                color_mode: self.effective_color_mode(),
                dcp_choices: self.dcp_choice_by_model.clone(),
                black_level_fix_enabled: self.black_level_fix_enabled,
            })
            .is_err()
        {
            self.prefetch_in_flight = None;
            self.prefetch_failed.insert(target_path);
        }
    }

    fn toggle_fit_or_100_af(&mut self) {
        if self.viewport.fit_mode {
            let target_norm = self
                .current_photo()
                .and_then(af_box_center_norm)
                .unwrap_or(egui::pos2(0.5, 0.5));
            self.viewport.fit_mode = false;
            self.viewport.zoom_phys = 1.0;
            self.viewport.pan_center_norm = target_norm;
        } else {
            self.viewport = ViewportState::default();
        }
    }

    fn effective_zoom_phys(&self) -> f32 {
        if self.viewport.fit_mode {
            self.last_fit_zoom_phys.unwrap_or(1.0)
        } else {
            self.viewport.zoom_phys
        }
    }

    fn step_zoom_preset(&mut self, dir: i32) {
        let cur = self.effective_zoom_phys();
        let next = viewer::zoom::next_preset(cur, dir);
        if self.viewport.fit_mode {
            self.viewport.pan_center_norm = egui::pos2(0.5, 0.5);
        }
        self.viewport.fit_mode = false;
        self.viewport.zoom_phys = next;
    }

    fn handle_keyboard(&mut self, ctx: &egui::Context) {
        // Single-key shortcuts must not fire while typing or while the Google Drive window is open.
        if self.gdrive.open || ctx.wants_keyboard_input() {
            return;
        }

        let (
            toggle_grid,
            enter,
            arrow_left,
            arrow_right,
            arrow_up,
            arrow_down,
            a_key,
            d_key,
            pick_key,
            reject_key,
            clear_key,
            toggle_zoom,
            reset_fit,
            toggle_heatmap,
            toggle_af,
            toggle_raw,
            toggle_clip,
        ) = ctx.input(|i| {
            let no_mod = !i.modifiers.ctrl && !i.modifiers.command && !i.modifiers.alt;
            (
                no_mod && i.key_pressed(egui::Key::G),
                no_mod && i.key_pressed(egui::Key::Enter),
                no_mod && i.key_pressed(egui::Key::ArrowLeft),
                no_mod && i.key_pressed(egui::Key::ArrowRight),
                no_mod && i.key_pressed(egui::Key::ArrowUp),
                no_mod && i.key_pressed(egui::Key::ArrowDown),
                no_mod && i.key_pressed(egui::Key::A),
                no_mod && i.key_pressed(egui::Key::D),
                no_mod && (i.key_pressed(egui::Key::P) || i.key_pressed(egui::Key::S)),
                no_mod && i.key_pressed(egui::Key::X),
                no_mod && i.key_pressed(egui::Key::U),
                no_mod && (i.key_pressed(egui::Key::Space) || i.key_pressed(egui::Key::Z)),
                no_mod && i.key_pressed(egui::Key::Num0),
                no_mod && i.key_pressed(egui::Key::H),
                no_mod && i.key_pressed(egui::Key::F),
                no_mod && i.key_pressed(egui::Key::R),
                no_mod && i.key_pressed(egui::Key::C),
            )
        });

        if toggle_grid {
            self.toggle_view_mode();
            return;
        }

        if pick_key {
            self.toggle_pick_selected();
            return;
        }
        if reject_key {
            self.toggle_reject_selected();
            return;
        }
        if clear_key {
            self.clear_mark_selected();
            return;
        }

        match self.view_mode {
            ViewMode::Grid => {
                if enter {
                    self.open_selected_in_single_view();
                    return;
                }
                let cols = self.grid_cols.max(1) as isize;
                if arrow_left {
                    self.move_grid_selection(-1);
                }
                if arrow_right {
                    self.move_grid_selection(1);
                }
                if arrow_up {
                    self.move_grid_selection(-cols);
                }
                if arrow_down {
                    self.move_grid_selection(cols);
                }
            }
            ViewMode::Single => {
                let (zoom_in, zoom_out) = ctx.input_mut(|i| {
                    let zi = i.consume_shortcut(&egui::KeyboardShortcut::new(
                        egui::Modifiers::COMMAND,
                        egui::Key::Plus,
                    )) || i.consume_shortcut(&egui::KeyboardShortcut::new(
                        egui::Modifiers::COMMAND,
                        egui::Key::Equals,
                    )) || i.consume_shortcut(&egui::KeyboardShortcut::new(
                        egui::Modifiers::CTRL,
                        egui::Key::Plus,
                    )) || i.consume_shortcut(&egui::KeyboardShortcut::new(
                        egui::Modifiers::CTRL,
                        egui::Key::Equals,
                    ));
                    let zo = i.consume_shortcut(&egui::KeyboardShortcut::new(
                        egui::Modifiers::COMMAND,
                        egui::Key::Minus,
                    )) || i.consume_shortcut(&egui::KeyboardShortcut::new(
                        egui::Modifiers::CTRL,
                        egui::Key::Minus,
                    ));
                    (zi, zo)
                });
                if zoom_in {
                    self.step_zoom_preset(1);
                }
                if zoom_out {
                    self.step_zoom_preset(-1);
                }
                if arrow_left || a_key {
                    self.step_selection(-1);
                }
                if arrow_right || d_key {
                    self.step_selection(1);
                }
                if toggle_zoom {
                    self.toggle_fit_or_100_af();
                }
                if reset_fit {
                    self.viewport = ViewportState::default();
                }
                if toggle_heatmap {
                    self.toggle_heatmap();
                }
                if toggle_af {
                    self.show_af_box = !self.show_af_box;
                }
                if toggle_raw {
                    self.toggle_display_source();
                }
                if toggle_clip {
                    self.raw_show_clip = !self.raw_show_clip;
                    if self.display_source == DisplaySource::GpuRaw {
                        self.request_redevelop_raw();
                    }
                }
            }
        }
    }

    fn open_folder_dialog(&mut self) {
        if let Some(sel) = ui::file_dialog::pick_raw_folder_or_file(self.folder.as_deref()) {
            self.load_folder(sel.folder, sel.selected_file.as_deref());
        }
    }

    fn drain_export_events(&mut self) {
        while let Ok(evt) = self.export_evt_rx.try_recv() {
            match evt {
                ExportEvent::Finished(res) => {
                    self.export_in_progress = false;
                    match res {
                        Ok(report) => {
                            let name = report
                                .out_path
                                .file_name()
                                .and_then(|s| s.to_str())
                                .unwrap_or("output.NEF");
                            self.export_status = Some(ExportStatus::Success(format!(
                                "Exported {name} (fixed {} px, verified)",
                                report.fix_result.pixels_fixed
                            )));
                        }
                        Err(err) => {
                            self.export_status = Some(ExportStatus::Error(err));
                        }
                    }
                }
            }
        }
    }

    fn start_export_dialog(&mut self, ctx: &egui::Context, src_path: &Path, black_level: u16) {
        if self.export_in_progress {
            return;
        }
        let stem = src_path
            .file_stem()
            .and_then(|s| s.to_str())
            .filter(|s| !s.is_empty())
            .unwrap_or("photo");
        let mut dialog = rfd::FileDialog::new()
            .set_file_name(format!("{stem}_fixed.NEF"))
            .add_filter("Nikon NEF", &["NEF", "nef"]);
        if let Some(parent) = src_path.parent().filter(|p| !p.as_os_str().is_empty()) {
            dialog = dialog.set_directory(parent);
        }
        let Some(dst_path) = dialog.save_file() else {
            return;
        };

        self.export_in_progress = true;
        self.export_status = Some(ExportStatus::Running);

        let src = src_path.to_path_buf();
        let tx = self.export_evt_tx.clone();
        let ctx_clone = ctx.clone();
        thread::spawn(move || {
            let res = nef_writer::export_fixed_nef_file(&src, &dst_path, black_level, true);
            let _ = tx.send(ExportEvent::Finished(res));
            ctx_clone.request_repaint();
        });
    }
}

enum BatchBlExportEvent {
    Progress { done: usize, total: usize, current: String },
    FileExported { basename: String },
    Finished { exported: usize, errors: Vec<String> },
}

struct BatchBlExportDialogState {
    open: bool,
    output_dir: String,
    verify_checksum: bool,
    running: bool,
    progress_label: Option<String>,
    success_message: Option<String>,
    error_message: Option<String>,
    rx: Option<mpsc::Receiver<BatchBlExportEvent>>,
}

impl Default for BatchBlExportDialogState {
    fn default() -> Self {
        Self {
            open: false,
            output_dir: String::new(),
            verify_checksum: true,
            running: false,
            progress_label: None,
            success_message: None,
            error_message: None,
            rx: None,
        }
    }
}

#[derive(Clone, Copy, PartialEq, Eq, Default)]
enum ExportJpgScope {
    #[default]
    Picked,
    Selected,
    All,
}

enum ExportJpgEvent {
    Progress { done: usize, total: usize, current: String },
    Finished { exported: usize, errors: Vec<String> },
}

struct ExportJpgDialogState {
    open: bool,
    scope: ExportJpgScope,
    output_dir: String,
    options: ExportJpgOptions,
    running: bool,
    progress_label: Option<String>,
    success_message: Option<String>,
    error_message: Option<String>,
    rx: Option<mpsc::Receiver<ExportJpgEvent>>,
}

impl Default for ExportJpgDialogState {
    fn default() -> Self {
        Self {
            open: false,
            scope: ExportJpgScope::Picked,
            output_dir: String::new(),
            options: ExportJpgOptions::default(),
            running: false,
            progress_label: None,
            success_message: None,
            error_message: None,
            rx: None,
        }
    }
}

impl RawPickerApp {
    fn open_batch_bl_export_dialog(&mut self) {
        self.bl_export_dialog.open = true;
        self.bl_export_dialog.success_message = None;
        self.bl_export_dialog.error_message = None;
        if self.bl_export_dialog.output_dir.trim().is_empty() {
            if let Some(ref folder) = self.folder {
                self.bl_export_dialog.output_dir =
                    folder.join("NEF_Fixed").to_string_lossy().into_owned();
            }
        }
    }

    fn drain_batch_bl_export_events(&mut self) {
        let mut finished = false;
        let mut newly_fixed: Vec<String> = Vec::new();
        if let Some(ref rx) = self.bl_export_dialog.rx {
            while let Ok(evt) = rx.try_recv() {
                match evt {
                    BatchBlExportEvent::Progress {
                        done,
                        total,
                        current,
                    } => {
                        self.bl_export_dialog.progress_label =
                            Some(format!("Exporting {done}/{total}: {current}"));
                    }
                    BatchBlExportEvent::FileExported { basename } => {
                        newly_fixed.push(basename);
                    }
                    BatchBlExportEvent::Finished { exported, errors } => {
                        self.bl_export_dialog.running = false;
                        self.bl_export_dialog.progress_label = None;
                        if errors.is_empty() {
                            self.bl_export_dialog.success_message = Some(format!(
                                "Exported {exported} BL-fixed NEF{}",
                                if exported == 1 { "" } else { "s" }
                            ));
                            self.bl_export_dialog.error_message = None;
                        } else {
                            self.bl_export_dialog.success_message = if exported > 0 {
                                Some(format!("Exported {exported} NEF(s) with errors"))
                            } else {
                                None
                            };
                            self.bl_export_dialog.error_message = Some(errors.join("\n"));
                        }
                        finished = true;
                    }
                }
            }
        }
        if !newly_fixed.is_empty() {
            for name in newly_fixed {
                self.triage_state.bl_fixed_files.insert(name);
            }
            self.save_current_triage();
            self.grid_cache_dirty = true;
        }
        if finished {
            self.bl_export_dialog.rx = None;
        }
    }

    fn start_batch_bl_export(&mut self, ctx: &egui::Context) {
        if self.bl_export_dialog.running {
            return;
        }
        let out_dir_str = self.bl_export_dialog.output_dir.trim().to_string();
        if out_dir_str.is_empty() {
            self.bl_export_dialog.error_message =
                Some("Please choose an output destination folder.".to_string());
            return;
        }
        let out_dir = PathBuf::from(&out_dir_str);
        let targets: Vec<PathBuf> = self
            .files
            .iter()
            .filter(|p| self.has_bl_issue_path(p))
            .cloned()
            .collect();
        if targets.is_empty() {
            self.bl_export_dialog.error_message =
                Some("No unfixed BL-issue NEF files to export.".to_string());
            return;
        }

        let verify_checksum = self.bl_export_dialog.verify_checksum;
        let (tx, rx) = mpsc::channel::<BatchBlExportEvent>();
        self.bl_export_dialog.rx = Some(rx);
        self.bl_export_dialog.running = true;
        self.bl_export_dialog.success_message = None;
        self.bl_export_dialog.error_message = None;
        self.bl_export_dialog.progress_label =
            Some(format!("Preparing {} NEF(s)...", targets.len()));

        let ctx_clone = ctx.clone();
        thread::spawn(move || {
            if let Err(e) = std::fs::create_dir_all(&out_dir) {
                let _ = tx.send(BatchBlExportEvent::Finished {
                    exported: 0,
                    errors: vec![format!("Failed to create output folder: {e}")],
                }); // ignore if UI closed
                ctx_clone.request_repaint();
                return;
            }
            let total = targets.len();
            let mut exported = 0usize;
            let mut errors = Vec::new();
            for (idx, src) in targets.into_iter().enumerate() {
                let basename = file_basename(&src).unwrap_or_else(|| "photo.NEF".to_string());
                let _ = tx.send(BatchBlExportEvent::Progress {
                    done: idx + 1,
                    total,
                    current: basename.clone(),
                }); // ignore if UI closed
                ctx_clone.request_repaint();

                let stem = src
                    .file_stem()
                    .and_then(|s| s.to_str())
                    .filter(|s| !s.is_empty())
                    .unwrap_or("photo");
                let out_path = out_dir.join(format!("{stem}_BLFixed.NEF"));
                match nef_writer::export_fixed_nef_file_verified(
                    &src,
                    &out_path,
                    black_level_fix::BLACK_LEVEL_DEFAULT,
                    false,
                    verify_checksum,
                ) {
                    Ok((report, _digest)) => {
                        if report.written {
                            exported += 1;
                            let _ = tx.send(BatchBlExportEvent::FileExported {
                                basename,
                            }); // ignore if UI closed
                            ctx_clone.request_repaint();
                        }
                    }
                    Err(err) => {
                        errors.push(format!("{basename}: {err}"));
                    }
                }
            }
            let _ = tx.send(BatchBlExportEvent::Finished { exported, errors }); // ignore if UI closed
            ctx_clone.request_repaint();
        });
    }

    fn render_batch_bl_export_window(&mut self, ctx: &egui::Context) {
        if !self.bl_export_dialog.open {
            return;
        }
        let count = self.bl_issue_count;
        let running = self.bl_export_dialog.running;
        let folder_name = self
            .folder
            .as_ref()
            .and_then(|f| f.file_name())
            .and_then(|s| s.to_str())
            .unwrap_or("Folder");
        let subtitle = format!(
            "{count} Z8/Z9 BL-Issue NEF{} \u{B7} {folder_name}",
            if count == 1 { "" } else { "s" }
        );
        let mut trigger_export = false;
        let mut close_clicked = false;

        let scrim_close = ui::widgets::show_studio_modal(
            ctx,
            "export_fixed_nef_modal",
            480.0,
            "Export Fixed NEF",
            &subtitle,
            |ui| {
                ui.label(
                    egui::RichText::new("Output Destination")
                        .font(ui::theme::font_inter_medium(11.5))
                        .color(ui::theme::ON_SURFACE_VARIANT),
                );
                ui.horizontal(|ui| {
                    ui.add_enabled(
                        !running,
                        egui::TextEdit::singleline(&mut self.bl_export_dialog.output_dir)
                            .desired_width(340.0),
                    );
                    if ui.add_enabled(!running, egui::Button::new("Browse...")).clicked() {
                        if let Some(dir) = rfd::FileDialog::new()
                            .set_title("Choose output folder for BL-fixed NEFs")
                            .pick_folder()
                        {
                            self.bl_export_dialog.output_dir =
                                dir.to_string_lossy().into_owned();
                        }
                    }
                });
                ui.small(
                    egui::RichText::new("Appends _BLFixed.NEF suffix · original files untouched")
                        .color(egui::Color32::from_gray(135)),
                );

                ui.add_space(8.0);
                ui.horizontal(|ui| {
                    ui.label("Black-Level Fix:");
                    draw_pill(
                        ui,
                        "-1 LSB Applied",
                        egui::Color32::from_rgb(12, 54, 40),
                        egui::Color32::from_rgb(16, 185, 129),
                    );
                });
                ui.small(
                    egui::RichText::new("Preserves original EXIF, MakerNote & GPS metadata")
                        .color(egui::Color32::from_gray(155)),
                );
                ui.add_space(4.0);
                ui.add_enabled(
                    !running,
                    egui::Checkbox::new(
                        &mut self.bl_export_dialog.verify_checksum,
                        "Verify SHA-256 checksum after write",
                    ),
                );

                if let Some(ref progress) = self.bl_export_dialog.progress_label {
                    ui.add_space(6.0);
                    ui.horizontal(|ui| {
                        ui.spinner();
                        ui.label(progress);
                    });
                }
                if let Some(ref ok) = self.bl_export_dialog.success_message {
                    ui.add_space(6.0);
                    ui.colored_label(egui::Color32::from_rgb(16, 185, 129), ok);
                }
                if let Some(ref err) = self.bl_export_dialog.error_message {
                    ui.add_space(6.0);
                    ui.colored_label(egui::Color32::from_rgb(239, 68, 68), err);
                }

            },
            |ui| {
                ui.horizontal(|ui| {
                    ui.label(
                        egui::RichText::new(format!("{count} files"))
                            .font(ui::theme::font_mono(11.5))
                            .color(ui::theme::ON_SURFACE_VARIANT),
                    );
                    ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                        let export_btn = egui::Button::new(
                            egui::RichText::new(format!("Export {count} NEFs"))
                                .font(ui::theme::font_inter_semibold(12.0))
                                .color(ui::theme::AMBER_DARK_BG),
                        )
                        .fill(ui::theme::AMBER)
                        .stroke(egui::Stroke::new(1.0, ui::theme::AMBER))
                        .corner_radius(egui::CornerRadius::same(6));
                        if ui
                            .add_enabled(!running && count > 0, export_btn)
                            .clicked()
                        {
                            trigger_export = true;
                        }
                        if ui.add_enabled(!running, egui::Button::new("Cancel")).clicked() {
                            close_clicked = true;
                        }
                    });
                });
            },
        );

        if trigger_export {
            self.start_batch_bl_export(ctx);
        }
        if (scrim_close && !running) || close_clicked {
            self.bl_export_dialog.open = false;
        }
    }

    fn open_export_jpg_dialog(&mut self) {
        self.jpg_export_dialog.open = true;
        self.jpg_export_dialog.success_message = None;
        self.jpg_export_dialog.error_message = None;
        self.jpg_export_dialog.options.color_space = self.display_color_space;
        let (_, picked, _, _) = self.triage_counts();
        if picked == 0 && self.selected_idx.is_some() {
            self.jpg_export_dialog.scope = ExportJpgScope::Selected;
        }
        if self.jpg_export_dialog.output_dir.trim().is_empty() {
            if let Some(ref folder) = self.folder {
                self.jpg_export_dialog.output_dir =
                    folder.join("JPG_Exports").to_string_lossy().into_owned();
            }
        }
    }

    fn drain_jpg_export_events(&mut self) {
        let mut finished = false;
        if let Some(ref rx) = self.jpg_export_dialog.rx {
            while let Ok(evt) = rx.try_recv() {
                match evt {
                    ExportJpgEvent::Progress {
                        done,
                        total,
                        current,
                    } => {
                        self.jpg_export_dialog.progress_label =
                            Some(format!("Exporting {done}/{total}: {current}"));
                    }
                    ExportJpgEvent::Finished { exported, errors } => {
                        self.jpg_export_dialog.running = false;
                        self.jpg_export_dialog.progress_label = None;
                        if errors.is_empty() {
                            self.jpg_export_dialog.success_message = Some(format!(
                                "Exported {exported} JPG{}",
                                if exported == 1 { "" } else { "s" }
                            ));
                            self.jpg_export_dialog.error_message = None;
                        } else {
                            self.jpg_export_dialog.success_message = if exported > 0 {
                                Some(format!("Exported {exported} JPG(s) with errors"))
                            } else {
                                None
                            };
                            self.jpg_export_dialog.error_message = Some(errors.join("\n"));
                        }
                        finished = true;
                    }
                }
            }
        }
        if finished {
            self.jpg_export_dialog.rx = None;
        }
    }

    fn export_jpg_target_paths(&self, scope: ExportJpgScope) -> Vec<PathBuf> {
        match scope {
            ExportJpgScope::Picked => self
                .files
                .iter()
                .enumerate()
                .filter(|(i, _)| self.mark_for_idx(*i) == TriageMark::Picked)
                .map(|(_, p)| p.clone())
                .collect(),
            ExportJpgScope::Selected => self
                .selected_idx
                .and_then(|i| self.files.get(i))
                .cloned()
                .into_iter()
                .collect(),
            ExportJpgScope::All => self.files.clone(),
        }
    }

    fn start_export_jpg(&mut self, ctx: &egui::Context) {
        if self.jpg_export_dialog.running {
            return;
        }
        let out_dir_str = self.jpg_export_dialog.output_dir.trim().to_string();
        if out_dir_str.is_empty() {
            self.jpg_export_dialog.error_message =
                Some("Please choose an output destination folder.".to_string());
            return;
        }
        let targets = self.export_jpg_target_paths(self.jpg_export_dialog.scope);
        if targets.is_empty() {
            self.jpg_export_dialog.error_message =
                Some("No files match the selected export scope.".to_string());
            return;
        }

        let out_dir = PathBuf::from(&out_dir_str);
        let options = self.jpg_export_dialog.options.clone();
        let exposure_ev = if options.apply_tone { self.raw_exposure_ev } else { 0.0 };
        let tone = if options.apply_tone {
            self.raw_tone
        } else {
            ToneAdjustments::default()
        };
        let wb_temp_by_path = self.raw_wb_temp_by_path.clone();
        let color_mode = self.effective_color_mode();
        let bl_fix_enabled = self.black_level_fix_enabled;

        let (tx, rx) = mpsc::channel::<ExportJpgEvent>();
        self.jpg_export_dialog.rx = Some(rx);
        self.jpg_export_dialog.running = true;
        self.jpg_export_dialog.success_message = None;
        self.jpg_export_dialog.error_message = None;
        self.jpg_export_dialog.progress_label =
            Some(format!("Initializing GPU for {} JPG(s)...", targets.len()));

        let ctx_clone = ctx.clone();
        thread::spawn(move || {
            if let Err(e) = std::fs::create_dir_all(&out_dir) {
                let _ = tx.send(ExportJpgEvent::Finished {
                    exported: 0,
                    errors: vec![format!("Failed to create output folder: {e}")],
                }); // ignore if UI closed
                ctx_clone.request_repaint();
                return;
            }
            let mut gpu = match FocusGpuEngine::new() {
                Ok(e) => e,
                Err(err) => {
                    let _ = tx.send(ExportJpgEvent::Finished {
                        exported: 0,
                        errors: vec![format!("GPU init failed: {err}")],
                    }); // ignore if UI closed
                    ctx_clone.request_repaint();
                    return;
                }
            };
            let total = targets.len();
            let mut exported = 0usize;
            let mut errors = Vec::new();
            for (idx, src) in targets.into_iter().enumerate() {
                let basename = file_basename(&src).unwrap_or_else(|| "photo".to_string());
                let _ = tx.send(ExportJpgEvent::Progress {
                    done: idx + 1,
                    total,
                    current: basename.clone(),
                }); // ignore if UI closed
                ctx_clone.request_repaint();

                let rawfile = match open_raw_source(&src) {
                    Ok(r) => r,
                    Err(e) => {
                        errors.push(format!("{basename}: read failed: {e}"));
                        continue;
                    }
                };
                let exif_app1 = if options.include_exif {
                    meta::extract_largest_jpeg(rawfile.buf())
                        .and_then(|j| export_jpg::extract_exif_app1_from_jpeg(&j))
                } else {
                    None
                };
                let decoded = match decode_raw_from_source(&rawfile, bl_fix_enabled) {
                    Ok(d) => d,
                    Err(e) => {
                        errors.push(format!("{basename}: decode failed: {e}"));
                        continue;
                    }
                };
                if let Err(e) = gpu.upload_raw_for_develop(
                    &decoded.data,
                    decoded.width,
                    decoded.height,
                    decoded.dev_params,
                ) {
                    errors.push(format!("{basename}: GPU upload failed: {e}"));
                    continue;
                }
                let wb_temp_kelvin = if options.apply_tone {
                    wb_temp_by_path.get(&src).copied()
                } else {
                    None
                };
                let dev_out = match gpu.develop_resident_raw_with_tone(
                    exposure_ev,
                    tone,
                    wb_temp_kelvin,
                    options.color_space,
                    false,
                    color_mode,
                ) {
                    Ok(o) => o,
                    Err(e) => {
                        errors.push(format!("{basename}: GPU develop failed: {e}"));
                        continue;
                    }
                };
                let jpg_bytes = match export_jpg::encode_rgba_to_jpeg(
                    &dev_out.rgba,
                    dev_out.width,
                    dev_out.height,
                    &options,
                    exif_app1.as_deref(),
                ) {
                    Ok(b) => b,
                    Err(e) => {
                        errors.push(format!("{basename}: JPEG encode failed: {e}"));
                        continue;
                    }
                };
                let stem = src
                    .file_stem()
                    .and_then(|s| s.to_str())
                    .filter(|s| !s.is_empty())
                    .unwrap_or("photo");
                let out_path = out_dir.join(format!("{stem}.jpg"));
                match export_jpg::write_exported_jpeg(&out_path, &jpg_bytes) {
                    Ok(()) => exported += 1,
                    Err(e) => errors.push(format!("{basename}: write failed: {e}")),
                }
            }
            let _ = tx.send(ExportJpgEvent::Finished { exported, errors }); // ignore if UI closed
            ctx_clone.request_repaint();
        });
    }

    fn render_export_jpg_window(&mut self, ctx: &egui::Context) {
        if !self.jpg_export_dialog.open {
            return;
        }
        let (all_count, picked_count, _, _) = self.triage_counts();
        let sel_count = usize::from(self.selected_idx.is_some());
        let target_count = match self.jpg_export_dialog.scope {
            ExportJpgScope::Picked => picked_count,
            ExportJpgScope::Selected => sel_count,
            ExportJpgScope::All => all_count,
        };
        let running = self.jpg_export_dialog.running;
        let folder_name = self
            .folder
            .as_ref()
            .and_then(|f| f.file_name())
            .and_then(|s| s.to_str())
            .unwrap_or("Folder");
        let subtitle = format!(
            "{target_count} RAW{} \u{B7} {folder_name}",
            if target_count == 1 { "" } else { "s" }
        );
        let mut trigger_export = false;
        let mut close_clicked = false;

        let scrim_close = ui::widgets::show_studio_modal(
            ctx,
            "export_jpg_modal",
            480.0,
            "Export JPG",
            &subtitle,
            |ui| {
                ui.label(
                    egui::RichText::new("Export Scope")
                        .font(ui::theme::font_inter_medium(11.5))
                        .color(ui::theme::ON_SURFACE_VARIANT),
                );
                ui.horizontal(|ui| {
                    ui.add_enabled_ui(!running, |ui| {
                        ui.selectable_value(
                            &mut self.jpg_export_dialog.scope,
                            ExportJpgScope::Picked,
                            format!("Picked ({picked_count})"),
                        );
                        ui.selectable_value(
                            &mut self.jpg_export_dialog.scope,
                            ExportJpgScope::Selected,
                            format!("Selected ({sel_count})"),
                        );
                        ui.selectable_value(
                            &mut self.jpg_export_dialog.scope,
                            ExportJpgScope::All,
                            format!("All ({all_count})"),
                        );
                    });
                });

                ui.add_space(8.0);
                ui.label("Output Destination");
                ui.horizontal(|ui| {
                    ui.add_enabled(
                        !running,
                        egui::TextEdit::singleline(&mut self.jpg_export_dialog.output_dir)
                            .desired_width(330.0),
                    );
                    if ui.add_enabled(!running, egui::Button::new("Browse...")).clicked() {
                        if let Some(dir) = rfd::FileDialog::new()
                            .set_title("Choose output folder for exported JPGs")
                            .pick_folder()
                        {
                            self.jpg_export_dialog.output_dir =
                                dir.to_string_lossy().into_owned();
                        }
                    }
                });

                ui.add_space(8.0);
                ui.label("Color Space");
                ui.horizontal(|ui| {
                    ui.add_enabled_ui(!running, |ui| {
                        ui.selectable_value(
                            &mut self.jpg_export_dialog.options.color_space,
                            ColorSpace::Srgb,
                            "sRGB",
                        );
                        ui.selectable_value(
                            &mut self.jpg_export_dialog.options.color_space,
                            ColorSpace::AdobeRgb,
                            "Adobe RGB",
                        );
                        ui.selectable_value(
                            &mut self.jpg_export_dialog.options.color_space,
                            ColorSpace::DisplayP3,
                            "Display P3",
                        );
                    });
                });

                ui.add_space(8.0);
                ui.horizontal(|ui| {
                    ui.label("JPEG Quality");
                    ui.add_enabled(
                        !running,
                        egui::Slider::new(&mut self.jpg_export_dialog.options.quality, 1..=100)
                            .suffix("%"),
                    );
                });

                ui.add_space(6.0);
                ui.horizontal(|ui| {
                    ui.label("Resize / Long Edge");
                    ui.add_enabled_ui(!running, |ui| {
                        egui::ComboBox::from_id_salt("export_jpg_resize_combo")
                            .selected_text(self.jpg_export_dialog.options.long_edge.label())
                            .show_ui(ui, |ui| {
                                for opt in [
                                    ResizeLongEdge::Original,
                                    ResizeLongEdge::Px3840,
                                    ResizeLongEdge::Px2560,
                                    ResizeLongEdge::Px2048,
                                    ResizeLongEdge::Px1920,
                                ] {
                                    ui.selectable_value(
                                        &mut self.jpg_export_dialog.options.long_edge,
                                        opt,
                                        opt.label(),
                                    );
                                }
                            });
                    });
                });

                ui.add_space(8.0);
                ui.add_enabled_ui(!running, |ui| {
                    ui.checkbox(
                        &mut self.jpg_export_dialog.options.include_exif,
                        "Include EXIF & GPS metadata",
                    );
                    ui.checkbox(
                        &mut self.jpg_export_dialog.options.apply_tone,
                        "Apply Tone adjustments",
                    );
                    ui.checkbox(
                        &mut self.jpg_export_dialog.options.sharpen_for_screen,
                        "Sharpen for Screen",
                    );
                });

                if let Some(ref progress) = self.jpg_export_dialog.progress_label {
                    ui.add_space(6.0);
                    ui.horizontal(|ui| {
                        ui.spinner();
                        ui.label(progress);
                    });
                }
                if let Some(ref ok) = self.jpg_export_dialog.success_message {
                    ui.add_space(6.0);
                    ui.colored_label(ui::theme::PRIMARY, ok);
                }
                if let Some(ref err) = self.jpg_export_dialog.error_message {
                    ui.add_space(6.0);
                    ui.colored_label(ui::theme::REJECT, err);
                }
            },
            |ui| {
                ui.horizontal(|ui| {
                    ui.label(
                        egui::RichText::new(format!("{target_count} files"))
                            .font(ui::theme::font_mono(11.5))
                            .color(ui::theme::ON_SURFACE_VARIANT),
                    );
                    ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                        if ui::widgets::studio_cta_button(
                            ui,
                            &format!("Export {target_count} JPGs"),
                            Some(ui::icons::Icon::Download),
                            !running && target_count > 0,
                            false,
                        )
                        .clicked()
                        {
                            trigger_export = true;
                        }
                        if ui.add_enabled(!running, egui::Button::new("Cancel")).clicked() {
                            close_clicked = true;
                        }
                    });
                });
            },
        );

        if trigger_export {
            self.start_export_jpg(ctx);
        }
        if (scrim_close && !running) || close_clicked {
            self.jpg_export_dialog.open = false;
        }
    }
}

impl RawPickerApp {
    fn gdrive_busy(&self) -> bool {
        self.gdrive.busy_label.is_some() || self.gdrive.account_loading
    }

    /// Returns the account id only when the saved sign-in is usable for Drive uploads.
    fn gdrive_account_sub(&self) -> Option<String> {
        self.gdrive
            .account_status
            .as_ref()
            .filter(|s| s.signed_in && !s.needs_reauth)
            .and_then(|s| s.account_sub.clone())
    }

    fn open_gdrive_dialog(&mut self, ctx: &egui::Context) {
        self.gdrive.open = true;
        self.gdrive.error_message = None;
        if self.gdrive.root_name.trim().is_empty() {
            self.gdrive.root_name = GDRIVE_DEFAULT_ROOT_NAME.to_string();
        }
        self.start_gdrive_account_refresh(ctx);
    }

    fn drain_gdrive_events(&mut self) {
        let mut events = Vec::new();
        let mut disconnected = false;
        if let Some(rx) = self.gdrive.rx.as_ref() {
            loop {
                match rx.try_recv() {
                    Ok(evt) => events.push(evt),
                    Err(mpsc::TryRecvError::Empty) => break,
                    Err(mpsc::TryRecvError::Disconnected) => {
                        disconnected = true;
                        break;
                    }
                }
            }
        }

        for evt in events {
            match evt {
                GDriveWorkerEvent::AccountUpdated(res) => {
                    self.gdrive.account_loading = false;
                    self.gdrive.busy_label = None;
                    self.gdrive.progress = None;
                    match res {
                        Ok(status) => {
                            let old_sub = self
                                .gdrive
                                .account_status
                                .as_ref()
                                .and_then(|s| s.account_sub.as_ref());
                            if old_sub != status.account_sub.as_ref() {
                                self.gdrive.plan = None;
                            }
                            self.gdrive.client_secret_present = status.has_client_config;
                            self.gdrive.account_status = Some(status);
                        }
                        Err(err) => self.gdrive.error_message = Some(err),
                    }
                }
                GDriveWorkerEvent::PreflightProgress { hashed, total } => {
                    self.gdrive.busy_label = Some("Hashing files (SHA-256)...".to_string());
                    self.gdrive.progress = Some((hashed, total, String::new()));
                }
                GDriveWorkerEvent::PreflightFinished(res) => {
                    self.gdrive.busy_label = None;
                    self.gdrive.progress = None;
                    match res {
                        Ok(plan) => self.gdrive.plan = Some(plan),
                        Err(err) => self.gdrive.error_message = Some(err),
                    }
                }
                GDriveWorkerEvent::UploadProgress {
                    completed,
                    total,
                    current_file,
                    phase,
                } => {
                    self.gdrive.busy_label = Some(phase);
                    self.gdrive.progress = Some((completed, total, current_file));
                }
                GDriveWorkerEvent::UploadFinished(res) => {
                    self.gdrive.busy_label = None;
                    self.gdrive.progress = None;
                    match res {
                        Ok(summary) => {
                            // Drive contents changed, so any earlier plan is stale.
                            self.gdrive.plan = None;
                            self.gdrive.last_summary = Some(summary);
                        }
                        Err(err) => self.gdrive.error_message = Some(err),
                    }
                }
            }
        }

        if disconnected {
            self.gdrive.rx = None;
            if self.gdrive_busy() {
                self.gdrive.account_loading = false;
                self.gdrive.busy_label = None;
                self.gdrive.progress = None;
                self.gdrive.error_message =
                    Some("Google Drive background task ended unexpectedly.".to_string());
            }
        }
    }

    fn begin_gdrive_task(&mut self) -> mpsc::Sender<GDriveWorkerEvent> {
        let (tx, rx) = mpsc::channel::<GDriveWorkerEvent>();
        self.gdrive.rx = Some(rx);
        self.gdrive.error_message = None;
        self.gdrive.info_message = None;
        self.gdrive.cancel_flag.store(false, Ordering::Relaxed);
        tx
    }

    fn start_gdrive_account_refresh(&mut self, ctx: &egui::Context) {
        if self.gdrive_busy() {
            return;
        }
        let tx = self.begin_gdrive_task();
        self.gdrive.account_loading = true;
        let ctx = ctx.clone();
        thread::spawn(move || {
            let res = load_saved_account_status();
            send_gdrive_event(&tx, &ctx, GDriveWorkerEvent::AccountUpdated(res));
        });
    }

    fn start_gdrive_import_client_json(&mut self, ctx: &egui::Context) {
        if self.gdrive_busy() {
            return;
        }
        let Some(src) = rfd::FileDialog::new()
            .add_filter("OAuth client JSON", &["json"])
            .pick_file()
        else {
            return;
        };
        let tx = self.begin_gdrive_task();
        self.gdrive.account_loading = true;
        let ctx = ctx.clone();
        thread::spawn(move || {
            let res = import_client_secret_file(&src).and_then(|_| load_saved_account_status());
            send_gdrive_event(&tx, &ctx, GDriveWorkerEvent::AccountUpdated(res));
        });
    }

    fn start_gdrive_sign_in(&mut self, ctx: &egui::Context) {
        if self.gdrive_busy() {
            return;
        }
        let tx = self.begin_gdrive_task();
        self.gdrive.busy_label = Some("Waiting for Google sign-in in your browser...".to_string());
        let cancel = Arc::clone(&self.gdrive.cancel_flag);
        let ctx = ctx.clone();
        thread::spawn(move || {
            let res = gdrive_sign_in_blocking(&cancel);
            send_gdrive_event(&tx, &ctx, GDriveWorkerEvent::AccountUpdated(res));
        });
    }

    fn start_gdrive_preflight(&mut self, ctx: &egui::Context) {
        if self.gdrive_busy() {
            return;
        }
        let Some(account_sub) = self.gdrive_account_sub() else {
            return;
        };
        let root_name = self.gdrive.root_name.trim().to_string();
        if root_name.is_empty() || self.files.is_empty() {
            return;
        }
        let input = GDrivePreflightInput {
            account_sub,
            root_name,
            files: self.files.clone(),
            triage: self.triage_state.clone(),
            scope: self.gdrive.scope,
        };
        let tx = self.begin_gdrive_task();
        self.gdrive.plan = None;
        self.gdrive.last_summary = None;
        self.gdrive.busy_label = Some("Hashing files (SHA-256)...".to_string());
        self.gdrive.progress = Some((0, 0, String::new()));
        let cancel = Arc::clone(&self.gdrive.cancel_flag);
        let ctx = ctx.clone();
        thread::spawn(move || {
            let res = gdrive_preflight_blocking(&input, &cancel, &tx, &ctx);
            send_gdrive_event(&tx, &ctx, GDriveWorkerEvent::PreflightFinished(res));
        });
    }

    fn start_gdrive_backup(&mut self, ctx: &egui::Context) {
        if self.gdrive_busy() {
            return;
        }
        let Some(account_sub) = self.gdrive_account_sub() else {
            return;
        };
        let Some(plan) = self.gdrive.plan.clone() else {
            return;
        };
        let tx = self.begin_gdrive_task();
        self.gdrive.last_summary = None;
        self.gdrive.busy_label = Some("Starting upload...".to_string());
        self.gdrive.progress = Some((0, plan.to_upload, String::new()));
        let cancel = Arc::clone(&self.gdrive.cancel_flag);
        let ctx = ctx.clone();
        thread::spawn(move || {
            let res = execute_backup_plan(
                &plan,
                &account_sub,
                &cancel,
                |completed, total, file, phase| {
                    send_gdrive_event(
                        &tx,
                        &ctx,
                        GDriveWorkerEvent::UploadProgress {
                            completed,
                            total,
                            current_file: file,
                            phase,
                        },
                    );
                },
            );
            send_gdrive_event(&tx, &ctx, GDriveWorkerEvent::UploadFinished(res));
        });
    }

    fn render_gdrive_window(&mut self, ctx: &egui::Context) {
        if !self.gdrive.open {
            return;
        }
        let busy = self.gdrive_busy();
        let mut close_clicked = false;
        let scrim_close = ui::widgets::show_studio_modal(
            ctx,
            "gdrive_backup_modal",
            560.0,
            "Backup to Google Drive",
            "Pre-flight SHA-256 deduplicated RAW backup",
            |ui| {
                egui::ScrollArea::vertical()
                    .max_height(460.0)
                    .show(ui, |ui| {
                        self.render_gdrive_contents(ui, ctx);
                    });
            },
            |ui| {
                ui.horizontal(|ui| {
                    ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                        if ui.add_enabled(!busy, egui::Button::new("Close")).clicked() {
                            close_clicked = true;
                        }
                    });
                });
            },
        );
        if (scrim_close && !busy) || close_clicked {
            self.gdrive.open = false;
        }
    }

    fn render_gdrive_contents(&mut self, ui: &mut egui::Ui, ctx: &egui::Context) {
        let amber = egui::Color32::from_rgb(245, 175, 45);
        let red = egui::Color32::from_rgb(255, 110, 90);
        let green = egui::Color32::from_rgb(0, 230, 140);

        let busy = self.gdrive.busy_label.is_some();
        let idle = !self.gdrive_busy();
        let signed_in = self
            .gdrive
            .account_status
            .as_ref()
            .is_some_and(|s| s.signed_in);
        let needs_reauth = self
            .gdrive
            .account_status
            .as_ref()
            .is_some_and(|s| s.needs_reauth);
        // Pre-flight and upload need a signed-in account whose token grants `drive.file`.
        let can_use_drive = signed_in && !needs_reauth;

        let mut import_clicked = false;
        let mut sign_in_clicked = false;
        let mut scan_clicked = false;
        let mut start_clicked = false;
        let mut cancel_clicked = false;
        let mut selection_changed = false;

        // Account section
        ui.strong("Account");
        match self.gdrive.account_status.as_ref() {
            Some(status) if status.signed_in => {
                let who = status
                    .account_email
                    .as_deref()
                    .unwrap_or("Google account (email unavailable)");
                ui.label(format!("Signed in as {who}"));
            }
            Some(_) => {
                ui.colored_label(amber, "Not signed in.");
            }
            None => {
                ui.weak("Loading account status...");
            }
        }
        if needs_reauth {
            ui.colored_label(
                amber,
                "Re-authentication required: the saved sign-in does not grant Google Drive access.",
            );
        }
        if self.gdrive.account_status.is_some() && !self.gdrive.client_secret_present {
            ui.colored_label(
                amber,
                "OAuth client JSON not imported. Import the Desktop client JSON from Google Cloud.",
            );
        }
        ui.horizontal_wrapped(|ui| {
            if ui
                .add_enabled(idle, egui::Button::new("Import Client JSON..."))
                .clicked()
            {
                import_clicked = true;
            }
            let sign_in_label = if signed_in || needs_reauth {
                "Re-authenticate"
            } else {
                "Sign in with Google"
            };
            if ui
                .add_enabled(
                    idle && self.gdrive.client_secret_present,
                    egui::Button::new(sign_in_label),
                )
                .clicked()
            {
                sign_in_clicked = true;
            }
        });

        ui.separator();

        // Target folder section
        ui.strong("Target folder");
        ui.add_enabled_ui(!busy, |ui| {
            ui.horizontal(|ui| {
                ui.label("Backup folder name:");
                let resp = ui.add(
                    egui::TextEdit::singleline(&mut self.gdrive.root_name).desired_width(280.0),
                );
                if resp.changed() {
                    selection_changed = true;
                }
            });
            let hint_name = match self.gdrive.root_name.trim() {
                "" => "<name>",
                name => name,
            };
            ui.weak(format!("Files go to {hint_name}/2026/2026-07-31/"));
            ui.horizontal_wrapped(|ui| {
                ui.label("Scope:");
                let scopes = [
                    (BackupScope::AllInFolder, "All in folder"),
                    (BackupScope::PickedOnly, "Picked only"),
                    (BackupScope::ExcludeRejected, "Exclude Rejected"),
                ];
                for (scope, label) in scopes {
                    if ui
                        .radio_value(&mut self.gdrive.scope, scope, label)
                        .changed()
                    {
                        selection_changed = true;
                    }
                }
            });
        });
        if selection_changed {
            self.gdrive.plan = None;
        }

        ui.separator();

        // Pre-flight section
        ui.strong("Pre-flight");
        let can_scan = idle
            && can_use_drive
            && !self.files.is_empty()
            && !self.gdrive.root_name.trim().is_empty();
        let mut scan_btn = ui.add_enabled(can_scan, egui::Button::new("Scan & Check SHA-256"));
        if !can_use_drive {
            scan_btn = scan_btn.on_disabled_hover_text("Sign in with Google first.");
        }
        if scan_btn.clicked() {
            scan_clicked = true;
        }

        if let Some(plan) = self.gdrive.plan.as_ref() {
            egui::Grid::new("gdrive_plan_grid")
                .num_columns(2)
                .spacing([16.0, 4.0])
                .show(ui, |ui| {
                    ui.label("Total selected:");
                    ui.label(plan.total_selected.to_string());
                    ui.end_row();
                    ui.label("Already on Drive (SHA-256 matched, skipped):");
                    ui.label(plan.already_backed_up.to_string());
                    ui.end_row();
                    ui.label("New to upload:");
                    ui.label(plan.to_upload.to_string());
                    ui.end_row();
                    ui.label("Upload size:");
                    ui.label(format_gdrive_size(plan.total_upload_bytes));
                    ui.end_row();
                    ui.label("Date folders:");
                    ui.label(plan.date_folder_count.to_string());
                    ui.end_row();
                    ui.label("Files using fallback date:");
                    if plan.fallback_date_count > 0 {
                        ui.colored_label(amber, plan.fallback_date_count.to_string());
                    } else {
                        ui.label("0");
                    }
                    ui.end_row();
                    ui.label("Drive free space:");
                    let free_text = plan
                        .storage_free_bytes
                        .map_or_else(|| "Unlimited or unknown".to_string(), format_gdrive_size);
                    if plan.storage_warning {
                        ui.colored_label(amber, free_text);
                    } else {
                        ui.label(free_text);
                    }
                    ui.end_row();
                });
            if plan.fallback_date_count > 0 {
                ui.colored_label(
                    amber,
                    "Some files have no EXIF date. They use the file modified date (UTC) or unknown-date.",
                );
            }
            if plan.storage_warning {
                ui.colored_label(
                    amber,
                    "Warning: the upload size exceeds the free Google Drive space.",
                );
            }
        }

        ui.separator();

        // Action section
        let pending_total = self.gdrive.plan.as_ref().map_or(0, |p| p.to_upload);
        ui.horizontal_wrapped(|ui| {
            if ui
                .add_enabled(
                    can_use_drive && idle && pending_total > 0,
                    egui::Button::new(format!("Start Backup ({pending_total})")),
                )
                .clicked()
            {
                start_clicked = true;
            }
            if busy && ui.button("Cancel").clicked() {
                cancel_clicked = true;
            }
        });

        if let Some(label) = self.gdrive.busy_label.as_ref() {
            ui.horizontal(|ui| {
                ui.spinner();
                ui.label(label);
            });
            if let Some((done, total, file)) = self.gdrive.progress.as_ref() {
                if *total > 0 {
                    let frac = (*done as f32 / *total as f32).clamp(0.0, 1.0);
                    ui.add(egui::ProgressBar::new(frac).text(format!("{done} / {total}")));
                }
                if !file.is_empty() {
                    ui.small(file);
                }
            }
        } else if self.gdrive.account_loading {
            ui.horizontal(|ui| {
                ui.spinner();
                ui.label("Updating account...");
            });
        }

        if let Some(err) = self.gdrive.error_message.as_ref() {
            ui.colored_label(red, err);
        }
        if let Some(info) = self.gdrive.info_message.as_ref() {
            ui.colored_label(green, info);
        }
        if let Some(summary) = self.gdrive.last_summary.as_ref() {
            let color = if summary.failed > 0 || summary.cancelled {
                amber
            } else {
                green
            };
            let state = if summary.cancelled {
                "cancelled"
            } else {
                "finished"
            };
            ui.colored_label(
                color,
                format!(
                    "Backup {state}: {} uploaded ({} verified, {} unverified), {} failed, {} skipped (folder \"{}\").",
                    summary.uploaded,
                    summary.verified,
                    summary.unverified,
                    summary.failed,
                    summary.skipped_already_backed_up,
                    summary.root_name
                ),
            );
            if let Some(url) = summary.root_folder_url.as_ref() {
                ui.hyperlink_to("Open folder in Google Drive", url);
            }
            if !summary.errors.is_empty() {
                ui.label(format!("{} error(s):", summary.errors.len()));
                egui::ScrollArea::vertical()
                    .id_salt("gdrive_summary_errors")
                    .max_height(140.0)
                    .show(ui, |ui| {
                        for line in summary.errors.iter().take(10) {
                            ui.small(line);
                        }
                        if summary.errors.len() > 10 {
                            ui.small(format!("... and {} more", summary.errors.len() - 10));
                        }
                    });
            }
        }

        if import_clicked {
            self.start_gdrive_import_client_json(ctx);
        }
        if sign_in_clicked {
            self.start_gdrive_sign_in(ctx);
        }
        if scan_clicked {
            self.start_gdrive_preflight(ctx);
        }
        if start_clicked {
            self.start_gdrive_backup(ctx);
        }
        if cancel_clicked {
            self.gdrive.cancel_flag.store(true, Ordering::Relaxed);
        }
    }
}

impl eframe::App for RawPickerApp {
    fn on_exit(&mut self) {
        self.save_current_triage();
    }

    #[cfg(feature = "mcp")]
    fn raw_input_hook(&mut self, ctx: &egui::Context, raw_input: &mut egui::RawInput) {
        if let Some(mcp) = self.mcp.as_mut() {
            mcp.raw_input_hook(ctx, raw_input);
        }
    }

    fn update(&mut self, ctx: &egui::Context, _frame: &mut eframe::Frame) {
        self.drain_thumb_events(ctx);
        self.drain_worker_events(ctx);
        self.drain_export_events();
        self.drain_batch_bl_export_events();
        self.drain_jpg_export_events();
        self.drain_gdrive_events();
        self.handle_dropped_files(ctx);
        self.refresh_grid_cache();
        self.handle_keyboard(ctx);
        self.maybe_dispatch_prefetch(ctx);

        // TopNavBar (44px, #1e2023, 1px #3c4a42 bottom hairline — DESIGN.md §4.1)
        self.render_top_nav_bar(ctx);

        // Bottom Status Bar (36px, #111317, 1px #262930 top hairline — DESIGN.md §4.2)
        self.render_status_bar(ctx);

        if self.files.is_empty() {
            // Empty & Welcome State (DESIGN.md §5.8): hide Inspector & Filmstrip
            egui::CentralPanel::default()
                .frame(egui::Frame::new().fill(ui::theme::SURFACE_LOWEST))
                .show(ctx, |ui| {
                    self.render_welcome_state(ui);
                });
        } else {
            match self.view_mode {
                ViewMode::Single => {
                    // Right inspector panel (360px, #1e2023, 1px #3c4a42 left hairline)
                    egui::SidePanel::right("inspector")
                        .exact_width(SIDE_PANEL_WIDTH)
                        .resizable(false)
                        .frame(
                            egui::Frame::new()
                                .fill(ui::theme::SURFACE_CONTAINER)
                                .inner_margin(egui::Margin::symmetric(14, 10)),
                        )
                        .show(ctx, |ui| {
                            // 1px left hairline
                            let r = ui.max_rect().expand2(egui::vec2(14.0, 10.0));
                            ui.painter().line_segment(
                                [r.left_top(), r.left_bottom()],
                                egui::Stroke::new(1.0, ui::theme::OUTLINE_VARIANT),
                            );
                            egui::ScrollArea::vertical()
                                .scroll_bar_visibility(
                                    egui::scroll_area::ScrollBarVisibility::AlwaysVisible,
                                )
                                .auto_shrink([false, false])
                                .show(ui, |ui| {
                                    self.render_side_panel(ui);
                                });
                        });

                    // Bottom thumbnail filmstrip (96px, #1a1c1f, 1px #3c4a42 top hairline)
                    egui::TopBottomPanel::bottom("filmstrip")
                        .exact_height(BOTTOM_PANEL_HEIGHT)
                        .frame(
                            egui::Frame::new()
                                .fill(ui::theme::SURFACE_LOW)
                                .inner_margin(egui::Margin::symmetric(12, 8)),
                        )
                        .show(ctx, |ui| {
                            let r = ui.max_rect().expand2(egui::vec2(12.0, 8.0));
                            ui.painter().line_segment(
                                [r.left_top(), r.right_top()],
                                egui::Stroke::new(1.0, ui::theme::OUTLINE_VARIANT),
                            );
                            self.render_filmstrip(ui);
                        });

                    // Central image viewport (#0c0e11)
                    egui::CentralPanel::default()
                        .frame(egui::Frame::new().fill(ui::theme::SURFACE_LOWEST))
                        .show(ctx, |ui| {
                            self.render_viewport(ui);
                        });
                }
                ViewMode::Grid => {
                    egui::CentralPanel::default()
                        .frame(egui::Frame::new().fill(ui::theme::SURFACE_LOWEST))
                        .show(ctx, |ui| {
                            self.render_grid_view(ui);
                        });
                }
            }
        }

        if self.overflow_popover_open {
            self.render_overflow_popover(ctx);
        }

        if self.is_folder_drop_enabled() {
            self.render_folder_drop_overlay(ctx);
        }

        self.render_gdrive_window(ctx);
        self.render_batch_bl_export_window(ctx);
        self.render_export_jpg_window(ctx);

        #[cfg(feature = "mcp")]
        if let Some(mcp) = self.mcp.as_mut() {
            mcp.post_update(ctx);
        }
    }
}

impl RawPickerApp {
    fn render_top_nav_bar(&mut self, ctx: &egui::Context) {
        let has_files = !self.files.is_empty();
        let in_single = has_files && self.view_mode == ViewMode::Single;
        let has_photo = in_single && self.current_photo().is_some();

        egui::TopBottomPanel::top("top_bar")
            .exact_height(ui::theme::TOP_BAR_HEIGHT)
            .frame(
                egui::Frame::new()
                    .fill(ui::theme::SURFACE_CONTAINER)
                    .inner_margin(egui::Margin::symmetric(16, 6)),
            )
            .show(ctx, |ui| {
                // Bottom 1px hairline (#3c4a42)
                let bar_rect = ui.max_rect();
                let panel_rect = bar_rect.expand2(egui::vec2(16.0, 6.0));
                ui.painter().line_segment(
                    [panel_rect.left_bottom(), panel_rect.right_bottom()],
                    egui::Stroke::new(1.0, ui::theme::OUTLINE_VARIANT),
                );

                // Unify TopNavBar control height (ComboBoxes + custom pills/buttons) to 28px.
                ui.spacing_mut().interact_size.y = 28.0;
                ui.spacing_mut().item_spacing = egui::vec2(8.0, 0.0);

                // ── Left Zone: Brand + Open + Folder + RAW count ──────────────────
                let left_zone = ui.scope_builder(
                    egui::UiBuilder::new()
                        .max_rect(bar_rect)
                        .layout(egui::Layout::left_to_right(egui::Align::Center)),
                    |ui| {
                        let (logo_rect, _) =
                            ui.allocate_exact_size(egui::vec2(18.0, 18.0), egui::Sense::hover());
                        ui::icons::paint_icon(
                            ui.painter(),
                            logo_rect,
                            ui::icons::Icon::BrandAperture,
                            ui::theme::PRIMARY,
                        );
                        ui.label(
                            egui::RichText::new("rawpicker")
                                .font(ui::theme::font_inter_semibold(15.5))
                                .color(ui::theme::ON_SURFACE),
                        );

                        // Vertical hairline divider
                        let (div_rect, _) =
                            ui.allocate_exact_size(egui::vec2(1.0, 18.0), egui::Sense::hover());
                        ui.painter().rect_filled(
                            div_rect,
                            egui::CornerRadius::ZERO,
                            ui::theme::OUTLINE_VARIANT,
                        );

                        let open_clicked = if self.folder.is_some() {
                            ui::widgets::studio_toggle_pill(
                                ui,
                                "Open",
                                Some(ui::icons::Icon::Folder),
                                false,
                                true,
                            )
                            .on_hover_text("Open a RAW folder or file")
                            .clicked()
                        } else {
                            ui::widgets::studio_cta_button(
                                ui,
                                "Open",
                                Some(ui::icons::Icon::Folder),
                                true,
                                false,
                            )
                            .on_hover_text("Open a RAW folder or file")
                            .clicked()
                        };

                        if let Some(ref folder) = self.folder {
                            let folder_name = folder
                                .file_name()
                                .and_then(|s| s.to_str())
                                .unwrap_or("Folder")
                                .to_owned();
                            ui.label(
                                egui::RichText::new(truncate_label(&folder_name, 22))
                                    .font(ui::theme::font_mono_medium(12.0))
                                    .color(ui::theme::ON_SURFACE),
                            )
                            .on_hover_text(folder.display().to_string());

                            // Subtle N RAWs readout
                            ui.label(
                                egui::RichText::new(format!("{} RAWs", self.files.len()))
                                    .font(ui::theme::font_mono(11.0))
                                    .color(ui::theme::OUTLINE),
                            );

                            if self.thumbs_done < self.files.len() {
                                ui.spinner();
                                ui.label(
                                    egui::RichText::new(format!(
                                        "Thumbs: {}/{}",
                                        self.thumbs_done,
                                        self.files.len()
                                    ))
                                    .font(ui::theme::font_mono(11.0))
                                    .color(ui::theme::ON_SURFACE_VARIANT),
                                );
                            }
                        } else {
                            ui.label(
                                egui::RichText::new("No folder loaded")
                                    .font(ui::theme::font_inter_medium(12.0))
                                    .color(ui::theme::OUTLINE),
                            );
                        }

                        if open_clicked {
                            self.open_folder_dialog();
                        }

                        ui.min_rect().right()
                    },
                );
                let left_end_x = left_zone.inner;

                // ── Right Zone: Color, Profile, Heatmap, AF Box, Zoom, Export, Overflow ──
                let right_zone = ui.scope_builder(
                    egui::UiBuilder::new()
                        .max_rect(bar_rect)
                        .layout(egui::Layout::right_to_left(egui::Align::Center)),
                    |ui| {
                        ui.spacing_mut().item_spacing.x = 6.0;

                        // Overflow button (···)
                        if ui::widgets::studio_icon_button(
                            ui,
                            ui::icons::Icon::MoreHoriz,
                            self.overflow_popover_open,
                            "RAW Pipeline, Inspection & Cloud Backup",
                        )
                        .clicked()
                        {
                            self.overflow_popover_open = !self.overflow_popover_open;
                        }

                        // Export JPG primary CTA
                        if ui::widgets::studio_cta_button(
                            ui,
                            "Export JPG",
                            Some(ui::icons::Icon::Download),
                            has_files,
                            false,
                        )
                        .on_hover_text("Export GPU-developed JPEG images")
                        .clicked()
                        {
                            self.open_export_jpg_dialog();
                        }

                        // Zoom combo
                        let eff_zoom_phys = self.effective_zoom_phys();
                        let zoom_selected = if !has_photo || self.viewport.fit_mode {
                            if has_photo {
                                viewer::zoom::fit_label(eff_zoom_phys)
                            } else {
                                "Fit".to_owned()
                            }
                        } else {
                            viewer::zoom::label(self.viewport.zoom_phys)
                        };
                        ui.add_enabled_ui(has_photo, |ui| {
                            egui::ComboBox::from_id_salt("zoom_preset_combo")
                                .width(68.0)
                                .selected_text(zoom_selected)
                                .show_ui(ui, |ui| {
                                    if ui
                                        .selectable_label(self.viewport.fit_mode, "Fit")
                                        .clicked()
                                    {
                                        self.viewport = ViewportState::default();
                                    }
                                    for &preset in &viewer::zoom::PRESETS {
                                        let selected = !self.viewport.fit_mode
                                            && (self.viewport.zoom_phys - preset).abs() < 1e-4;
                                        if ui
                                            .selectable_label(selected, viewer::zoom::label(preset))
                                            .clicked()
                                        {
                                            if self.viewport.fit_mode {
                                                self.viewport.pan_center_norm =
                                                    egui::pos2(0.5, 0.5);
                                            }
                                            self.viewport.fit_mode = false;
                                            self.viewport.zoom_phys = preset;
                                        }
                                    }
                                });
                        });

                        // AF Box toggle
                        if ui::widgets::studio_toggle_pill(
                            ui,
                            "AF Box",
                            Some(ui::icons::Icon::Focus),
                            self.show_af_box,
                            has_files,
                        )
                        .on_hover_text("Toggle AF Box overlay [F]")
                        .clicked()
                        {
                            self.show_af_box = !self.show_af_box;
                        }

                        // Heatmap toggle
                        if ui::widgets::studio_toggle_pill(
                            ui,
                            "Heatmap",
                            Some(ui::icons::Icon::Heatmap),
                            self.show_heatmap,
                            in_single,
                        )
                        .on_hover_text("Toggle Focus Sharpness Heatmap [H]")
                        .clicked()
                        {
                            self.toggle_heatmap();
                        }

                        // Profile combo (Auto / DCP list)
                        let current_cam = self.current_photo().and_then(|p| {
                            let model = p.exif.camera_model.as_deref()?.trim();
                            if model.is_empty() {
                                return None;
                            }
                            let make = p
                                .exif
                                .camera_make
                                .as_deref()
                                .unwrap_or("")
                                .trim()
                                .to_string();
                            Some((make, model.to_string()))
                        });
                        let available_dcps: Vec<PathBuf> = if self.dcp_library_available {
                            if let Some((ref make, ref model)) = current_cam {
                                self.dcp_list_cache
                                    .entry((make.clone(), model.clone()))
                                    .or_insert_with(|| dcp::list_camera_dcps(make, model))
                                    .clone()
                            } else {
                                Vec::new()
                            }
                        } else {
                            Vec::new()
                        };
                        let model_key = current_cam.as_ref().map(|(_, m)| m.clone());
                        let prev_choice = model_key
                            .as_ref()
                            .and_then(|m| self.dcp_choice_by_model.get(m).cloned().flatten());
                        let mut next_choice = prev_choice.clone();
                        let profile_label = prev_choice
                            .as_ref()
                            .and_then(|p| p.file_stem().and_then(|s| s.to_str()))
                            .map(|s| format!("Profile: {}", truncate_label(s, 14)))
                            .unwrap_or_else(|| "Profile: Auto".to_owned());
                        ui.add_enabled_ui(
                            has_files && self.dcp_library_available && model_key.is_some(),
                            |ui| {
                                egui::ComboBox::from_id_salt("dcp_profile_combo")
                                    .width(108.0)
                                    .selected_text(profile_label)
                                    .show_ui(ui, |ui| {
                                        ui.selectable_value(&mut next_choice, None, "Auto");
                                        for dcp_path in &available_dcps {
                                            let label = dcp_path
                                                .file_stem()
                                                .and_then(|s| s.to_str())
                                                .unwrap_or("Unknown");
                                            ui.selectable_value(
                                                &mut next_choice,
                                                Some(dcp_path.clone()),
                                                label,
                                            );
                                        }
                                    });
                            },
                        );
                        if let Some(ref model) = model_key {
                            if next_choice != prev_choice {
                                self.dcp_choice_by_model.insert(model.clone(), next_choice);
                                if self.raw_use_dcp {
                                    self.request_redevelop_raw();
                                }
                            }
                        }

                        // Color Space combo
                        let prev_cs = self.display_color_space;
                        ui.add_enabled_ui(has_files, |ui| {
                            egui::ComboBox::from_id_salt("display_color_space")
                                .width(102.0)
                                .selected_text(format!(
                                    "Color: {}",
                                    self.display_color_space.label()
                                ))
                                .show_ui(ui, |ui| {
                                    for cs in [
                                        ColorSpace::Srgb,
                                        ColorSpace::DisplayP3,
                                        ColorSpace::AdobeRgb,
                                    ] {
                                        ui.selectable_value(
                                            &mut self.display_color_space,
                                            cs,
                                            cs.label(),
                                        );
                                    }
                                });
                        });
                        if self.display_color_space != prev_cs {
                            self.on_display_color_space_changed(ctx);
                        }

                        ui.min_rect().left()
                    },
                );
                let right_start_x = right_zone.inner;

                // ── Center Zone: Segmented Pill (Grid | Detail) ──────────────────
                let seg_items = [
                    (ViewMode::Grid, Some(ui::icons::Icon::Grid), "Grid"),
                    (ViewMode::Single, Some(ui::icons::Icon::Single), "Detail"),
                ];
                let seg_w = ui::widgets::studio_segmented_control_width(ui, &seg_items);
                let min_left = left_end_x + 12.0;
                let max_left = (right_start_x - 12.0 - seg_w).max(min_left);
                let center_left = (bar_rect.center().x - seg_w * 0.5).clamp(min_left, max_left);
                let center_rect = egui::Rect::from_min_size(
                    egui::pos2(center_left, bar_rect.center().y - 14.0),
                    egui::vec2(seg_w, 28.0),
                );
                ui.scope_builder(
                    egui::UiBuilder::new()
                        .max_rect(center_rect)
                        .layout(egui::Layout::left_to_right(egui::Align::Center)),
                    |ui| {
                        let mut next_view = self.view_mode;
                        if ui::widgets::studio_segmented_control(
                            ui,
                            &mut next_view,
                            &seg_items,
                            has_files,
                        ) {
                            if next_view != self.view_mode {
                                self.toggle_view_mode();
                            }
                        }
                    },
                );
            });
    }

    fn render_overflow_popover(&mut self, ctx: &egui::Context) {
        if ctx.input(|i| i.key_pressed(egui::Key::Escape)) {
            self.overflow_popover_open = false;
            return;
        }
        let screen = ctx.content_rect();
        let popover_w = 280.0;
        let anchor_pos = egui::pos2(
            (screen.right() - popover_w - 16.0).max(8.0),
            ui::theme::TOP_BAR_HEIGHT + 6.0,
        );

        let mut redevelop = false;
        let mut bl_toggled = false;
        let mut open_gdrive = false;

        let resp = egui::Area::new(egui::Id::new("topnav_overflow_popover"))
            .order(egui::Order::Foreground)
            .fixed_pos(anchor_pos)
            .show(ctx, |ui| {
                egui::Frame::new()
                    .fill(ui::theme::SURFACE_CONTAINER)
                    .stroke(egui::Stroke::new(1.0, ui::theme::OUTLINE_VARIANT))
                    .corner_radius(egui::CornerRadius::same(10))
                    .shadow(ui::theme::popup_shadow())
                    .inner_margin(egui::Margin::same(14))
                    .show(ui, |ui| {
                        ui.set_width(popover_w - 28.0);
                        ui.spacing_mut().item_spacing.y = 10.0;

                        // Section 1: RAW PIPELINE
                        ui.label(
                            egui::RichText::new("RAW PIPELINE")
                                .font(ui::theme::font_inter_semibold(10.0))
                                .color(ui::theme::OUTLINE),
                        );

                        // Camera Matching DCP
                        ui.horizontal(|ui| {
                            ui.vertical(|ui| {
                                ui.spacing_mut().item_spacing.y = 2.0;
                                ui.label(
                                    egui::RichText::new("Camera Matching DCP")
                                        .font(ui::theme::font_inter_medium(12.5))
                                        .color(ui::theme::ON_SURFACE),
                                );
                                let active_profile = self
                                    .current_photo()
                                    .and_then(|p| p.raw_preview.as_ref())
                                    .and_then(|r| r.dcp_override.as_deref())
                                    .and_then(|p| p.file_stem())
                                    .and_then(|s| s.to_str())
                                    .unwrap_or("Auto");
                                ui.label(
                                    egui::RichText::new(format!("Active: {active_profile}"))
                                        .font(ui::theme::font_mono(10.5))
                                        .color(ui::theme::OUTLINE),
                                );
                            });
                            ui.with_layout(
                                egui::Layout::right_to_left(egui::Align::Center),
                                |ui| {
                                    if ui::widgets::studio_switch(
                                        ui,
                                        &mut self.raw_use_dcp,
                                        ui::theme::PRIMARY_CONTAINER,
                                        "Camera Matching DCP",
                                    )
                                    .changed()
                                    {
                                        redevelop = true;
                                    }
                                },
                            );
                        });

                        // Picture Control LUT
                        ui.horizontal(|ui| {
                            ui.label(
                                egui::RichText::new("Picture Control LUT")
                                    .font(ui::theme::font_inter_medium(12.5))
                                    .color(ui::theme::ON_SURFACE),
                            );
                            ui.with_layout(
                                egui::Layout::right_to_left(egui::Align::Center),
                                |ui| {
                                    let mut lut = self.raw_use_cube_lut;
                                    if ui::widgets::studio_segmented_control(
                                        ui,
                                        &mut lut,
                                        &[(true, None, "Auto (NX)"), (false, None, "Off")],
                                        true,
                                    ) {
                                        self.raw_use_cube_lut = lut;
                                        redevelop = true;
                                    }
                                },
                            );
                        });

                        // Black Level Fix (-1 LSB)
                        ui.horizontal(|ui| {
                            ui.label(
                                egui::RichText::new("Black Level Fix (-1 LSB)")
                                    .font(ui::theme::font_inter_medium(12.5))
                                    .color(ui::theme::ON_SURFACE),
                            );
                            ui.with_layout(
                                egui::Layout::right_to_left(egui::Align::Center),
                                |ui| {
                                    if ui::widgets::studio_switch(
                                        ui,
                                        &mut self.black_level_fix_enabled,
                                        ui::theme::AMBER,
                                        "Black Level Fix",
                                    )
                                    .changed()
                                    {
                                        bl_toggled = true;
                                    }
                                },
                            );
                        });

                        // Divider
                        let (d1, _) = ui.allocate_exact_size(
                            egui::vec2(ui.available_width(), 1.0),
                            egui::Sense::hover(),
                        );
                        ui.painter().rect_filled(
                            d1,
                            egui::CornerRadius::ZERO,
                            ui::theme::OUTLINE_VARIANT,
                        );

                        // Section 2: INSPECTION
                        ui.label(
                            egui::RichText::new("INSPECTION")
                                .font(ui::theme::font_inter_semibold(10.0))
                                .color(ui::theme::OUTLINE),
                        );

                        ui.horizontal(|ui| {
                            ui.label(
                                egui::RichText::new("RAW Clipping Warning")
                                    .font(ui::theme::font_inter_medium(12.5))
                                    .color(ui::theme::ON_SURFACE),
                            );
                            let (dots_r, _) = ui.allocate_exact_size(
                                egui::vec2(16.0, 12.0),
                                egui::Sense::hover(),
                            );
                            ui.painter().circle_filled(
                                egui::pos2(dots_r.left() + 4.0, dots_r.center().y),
                                3.0,
                                ui::theme::DANGER_RED,
                            );
                            ui.painter().circle_filled(
                                egui::pos2(dots_r.left() + 12.0, dots_r.center().y),
                                3.0,
                                ui::theme::CANON_BLUE,
                            );
                            ui.label(
                                egui::RichText::new("[C]")
                                    .font(ui::theme::font_mono(10.5))
                                    .color(ui::theme::OUTLINE),
                            );
                            ui.with_layout(
                                egui::Layout::right_to_left(egui::Align::Center),
                                |ui| {
                                    if ui::widgets::studio_switch(
                                        ui,
                                        &mut self.raw_show_clip,
                                        ui::theme::PRIMARY_CONTAINER,
                                        "RAW Clipping Warning",
                                    )
                                    .changed()
                                    {
                                        redevelop = true;
                                    }
                                },
                            );
                        });

                        // Divider
                        let (d2, _) = ui.allocate_exact_size(
                            egui::vec2(ui.available_width(), 1.0),
                            egui::Sense::hover(),
                        );
                        ui.painter().rect_filled(
                            d2,
                            egui::CornerRadius::ZERO,
                            ui::theme::OUTLINE_VARIANT,
                        );

                        // Section 3: CLOUD & TOOLS
                        ui.label(
                            egui::RichText::new("CLOUD & TOOLS")
                                .font(ui::theme::font_inter_semibold(10.0))
                                .color(ui::theme::OUTLINE),
                        );

                        let (row_r, row_resp) = ui.allocate_exact_size(
                            egui::vec2(ui.available_width(), 28.0),
                            egui::Sense::click(),
                        );
                        row_resp.widget_info(|| {
                            egui::WidgetInfo::labeled(
                                egui::WidgetType::Button,
                                true,
                                "Backup to Google Drive...",
                            )
                        });
                        if row_resp.hovered() {
                            ui.painter().rect_filled(
                                row_r,
                                egui::CornerRadius::same(6),
                                ui::theme::SURFACE_HIGH,
                            );
                        }
                        let ic_r = egui::Rect::from_center_size(
                            egui::pos2(row_r.left() + 10.0, row_r.center().y),
                            egui::vec2(14.0, 14.0),
                        );
                        ui::icons::paint_icon(
                            ui.painter(),
                            ic_r,
                            ui::icons::Icon::Cloud,
                            ui::theme::ON_SURFACE_VARIANT,
                        );
                        ui.painter().text(
                            egui::pos2(row_r.left() + 24.0, row_r.center().y),
                            egui::Align2::LEFT_CENTER,
                            "Backup to Google Drive...",
                            ui::theme::font_inter_medium(12.5),
                            ui::theme::ON_SURFACE,
                        );
                        ui.painter().text(
                            egui::pos2(row_r.right() - 6.0, row_r.center().y),
                            egui::Align2::RIGHT_CENTER,
                            "\u{203A}",
                            ui::theme::font_inter_medium(14.0),
                            ui::theme::OUTLINE,
                        );
                        if row_resp.clicked() {
                            open_gdrive = true;
                        }
                    });
            });

        if bl_toggled {
            self.on_black_level_fix_toggled();
        }
        if redevelop {
            self.request_redevelop_raw();
        }
        if open_gdrive {
            self.overflow_popover_open = false;
            self.open_gdrive_dialog(ctx);
        } else if ctx.input(|i| i.pointer.any_pressed()) {
            if let Some(pos) = ctx.input(|i| i.pointer.interact_pos()) {
                let top_right_zone = egui::Rect::from_min_max(
                    egui::pos2(screen.right() - 60.0, 0.0),
                    egui::pos2(screen.right(), ui::theme::TOP_BAR_HEIGHT),
                );
                if !resp.response.rect.contains(pos) && !top_right_zone.contains(pos) {
                    self.overflow_popover_open = false;
                }
            }
        }
    }

    fn render_welcome_state(&mut self, ui: &mut egui::Ui) {
        let avail = ui.available_rect_before_wrap();
        let card_w = 460.0_f32.min(avail.width() - 32.0);

        ui.vertical_centered(|ui| {
            let top_pad = ((avail.height() - 310.0) * 0.45).max(32.0);
            ui.add_space(top_pad);

            egui::Frame::new()
                .fill(ui::theme::SURFACE_LOW)
                .stroke(egui::Stroke::new(1.0, ui::theme::OUTLINE_VARIANT))
                .corner_radius(egui::CornerRadius::same(12))
                .inner_margin(egui::Margin::symmetric(32, 32))
                .show(ui, |ui| {
                    ui.set_width(card_w - 64.0);
                    ui.vertical_centered(|ui| {
                        // Emblem box
                        let (emblem_r, _) =
                            ui.allocate_exact_size(egui::vec2(48.0, 48.0), egui::Sense::hover());
                        ui.painter().rect(
                            emblem_r,
                            egui::CornerRadius::same(10),
                            ui::theme::SURFACE_LOWEST,
                            egui::Stroke::new(1.0, ui::theme::OUTLINE_VARIANT),
                            egui::StrokeKind::Inside,
                        );
                        ui::icons::paint_icon(
                            ui.painter(),
                            emblem_r.shrink(11.0),
                            ui::icons::Icon::BrandAperture,
                            ui::theme::PRIMARY,
                        );

                        ui.add_space(16.0);
                        ui.label(
                            egui::RichText::new("rawpicker")
                                .font(ui::theme::font_inter_semibold(20.0))
                                .color(ui::theme::ON_SURFACE),
                        );
                        ui.add_space(4.0);
                        ui.label(
                            egui::RichText::new("14-bit RAW Focus Culling & Optical Inspection")
                                .font(egui::FontId::proportional(13.0))
                                .color(ui::theme::ON_SURFACE_VARIANT),
                        );

                        ui.add_space(16.0);
                        // Format pills (.NEF .ARW .CR2 .CR3 .ORF)
                        ui.horizontal(|ui| {
                            let pill_row_w = 5.0 * 52.0 + 4.0 * 8.0;
                            let pad = ((ui.available_width() - pill_row_w) * 0.5).max(0.0);
                            ui.add_space(pad);
                            ui.spacing_mut().item_spacing.x = 8.0;
                            for ext in [".NEF", ".ARW", ".CR2", ".CR3", ".ORF"] {
                                let (r, _) = ui.allocate_exact_size(
                                    egui::vec2(52.0, 24.0),
                                    egui::Sense::hover(),
                                );
                                ui.painter().rect(
                                    r,
                                    egui::CornerRadius::same(4),
                                    ui::theme::SURFACE_LOWEST,
                                    egui::Stroke::new(1.0, ui::theme::OUTLINE_VARIANT),
                                    egui::StrokeKind::Inside,
                                );
                                ui.painter().text(
                                    r.center(),
                                    egui::Align2::CENTER_CENTER,
                                    ext,
                                    ui::theme::font_mono(11.0),
                                    ui::theme::ON_SURFACE_VARIANT,
                                );
                            }
                        });

                        ui.add_space(20.0);
                        if ui::widgets::studio_cta_button(
                            ui,
                            "Open RAW Folder...",
                            Some(ui::icons::Icon::Folder),
                            true,
                            true,
                        )
                        .clicked()
                        {
                            self.open_folder_dialog();
                        }

                        ui.add_space(14.0);
                        ui.label(
                            egui::RichText::new(
                                "Drop a folder here, or run: rawpicker /path/to/raws",
                            )
                            .font(ui::theme::font_mono(11.0))
                            .color(ui::theme::OUTLINE),
                        );

                        if let Some(ref err) = self.status_error {
                            ui.add_space(10.0);
                            ui.label(
                                egui::RichText::new(err)
                                    .font(egui::FontId::proportional(12.0))
                                    .color(ui::theme::REJECT),
                            );
                        }
                    });
                });
        });
    }

    fn has_modal_dialog_open(&self) -> bool {
        self.gdrive.open || self.bl_export_dialog.open || self.jpg_export_dialog.open
    }

    fn is_folder_drop_enabled(&self) -> bool {
        can_accept_folder_drop(
            self.files.is_empty(),
            self.view_mode,
            self.has_modal_dialog_open(),
        )
    }

    fn handle_dropped_files(&mut self, ctx: &egui::Context) {
        if !self.is_folder_drop_enabled() {
            return;
        }
        let dropped_paths: Vec<PathBuf> = ctx.input(|i| {
            i.raw
                .dropped_files
                .iter()
                .filter_map(|f| f.path.clone())
                .collect()
        });
        if dropped_paths.is_empty() {
            return;
        }
        self.overflow_popover_open = false;
        match resolve_dropped_paths(&dropped_paths) {
            DroppedPathsResolution::Open(sel) => {
                self.load_folder(sel.folder, sel.selected_file.as_deref());
            }
            DroppedPathsResolution::Unsupported => {
                self.status_error = Some(
                    "Drop a folder or supported RAW file (.NEF / .ARW / .CR2 / .CR3 / .ORF)."
                        .to_string(),
                );
            }
            DroppedPathsResolution::Empty => {}
        }
    }

    fn render_folder_drop_overlay(&self, ctx: &egui::Context) {
        if !self.is_folder_drop_enabled() {
            return;
        }
        let (is_hovering, hovered_label) = ctx.input(|i| {
            if i.raw.hovered_files.is_empty() {
                return (false, None);
            }
            let label = i
                .raw
                .hovered_files
                .iter()
                .filter_map(|f| f.path.as_deref())
                .find(|p| p.is_dir())
                .or_else(|| {
                    i.raw
                        .hovered_files
                        .iter()
                        .filter_map(|f| f.path.as_deref())
                        .next()
                })
                .and_then(|p| p.file_name())
                .and_then(|n| n.to_str())
                .filter(|s| !s.is_empty())
                .map(str::to_string);
            (true, label)
        });
        if !is_hovering {
            return;
        }

        let screen = ctx.content_rect();
        egui::Area::new(egui::Id::new("folder_drop_overlay"))
            .order(egui::Order::Foreground)
            .interactable(false)
            .fixed_pos(screen.min)
            .show(ctx, |ui| {
                let (rect, _) = ui.allocate_exact_size(screen.size(), egui::Sense::hover());
                ui.painter().rect_filled(
                    rect,
                    egui::CornerRadius::ZERO,
                    egui::Color32::from_rgba_unmultiplied(0, 0, 0, 168),
                );
            });

        egui::Area::new(egui::Id::new("folder_drop_overlay_card"))
            .order(egui::Order::Foreground)
            .interactable(false)
            .anchor(egui::Align2::CENTER_CENTER, egui::Vec2::ZERO)
            .show(ctx, |ui| {
                let card_w = 340.0_f32.min((screen.width() - 48.0).max(200.0));
                egui::Frame::new()
                    .fill(ui::theme::SURFACE_LOW)
                    .stroke(egui::Stroke::new(2.0, ui::theme::PRIMARY))
                    .corner_radius(egui::CornerRadius::same(12))
                    .shadow(ui::theme::popup_shadow())
                    .inner_margin(egui::Margin::symmetric(28, 24))
                    .show(ui, |ui| {
                        ui.set_width((card_w - 56.0).max(140.0));
                        ui.vertical_centered(|ui| {
                            let (icon_r, _) =
                                ui.allocate_exact_size(egui::vec2(36.0, 36.0), egui::Sense::hover());
                            ui::icons::paint_icon(
                                ui.painter(),
                                icon_r,
                                ui::icons::Icon::Folder,
                                ui::theme::PRIMARY,
                            );
                            ui.add_space(10.0);
                            ui.label(
                                egui::RichText::new("Drop folder to open")
                                    .font(ui::theme::font_inter_semibold(16.0))
                                    .color(ui::theme::ON_SURFACE),
                            );
                            ui.add_space(4.0);
                            let subtitle = hovered_label
                                .as_deref()
                                .unwrap_or("Loads RAW photos into Grid view");
                            ui.label(
                                egui::RichText::new(subtitle)
                                    .font(ui::theme::font_mono(11.5))
                                    .color(ui::theme::ON_SURFACE_VARIANT),
                            );
                        });
                    });
            });
    }

    fn render_status_bar(&self, ctx: &egui::Context) {
        let (total, picked, rejected, unmarked) = self.grid_counts;
        let bl_issue = self.bl_issue_count;
        let bl_fixed = self.bl_fixed_count;

        egui::TopBottomPanel::bottom("status_bar")
            .exact_height(ui::theme::STATUS_BAR_HEIGHT)
            .frame(
                egui::Frame::new()
                    .fill(ui::theme::SURFACE)
                    .inner_margin(egui::Margin::symmetric(16, 4)),
            )
            .show(ctx, |ui| {
                // Top 1px hairline (#262930)
                let panel_rect = ui.max_rect().expand2(egui::vec2(16.0, 4.0));
                ui.painter().line_segment(
                    [panel_rect.left_top(), panel_rect.right_top()],
                    egui::Stroke::new(1.0, ui::theme::STATUS_BORDER),
                );

                ui.horizontal_centered(|ui| {
                    ui.spacing_mut().item_spacing.x = 6.0;
                    if total == 0 {
                        ui.label(
                            egui::RichText::new("0 RAW files loaded")
                                .font(ui::theme::font_mono(11.0))
                                .color(ui::theme::OUTLINE),
                        );
                    } else {
                        let loaded_text = if self.folder_total_bytes > 0 {
                            format!(
                                "{total} RAW files loaded ({})",
                                format_byte_size(self.folder_total_bytes)
                            )
                        } else {
                            format!("{total} RAW files loaded")
                        };
                        ui.label(
                            egui::RichText::new(loaded_text)
                                .font(ui::theme::font_mono(11.0))
                                .color(ui::theme::ON_SURFACE_VARIANT),
                        );
                        ui.label(
                            egui::RichText::new("\u{B7}")
                                .font(ui::theme::font_mono(11.5))
                                .color(ui::theme::OUTLINE),
                        );
                        ui.label(
                            egui::RichText::new(format!("{picked} Picked"))
                                .font(ui::theme::font_mono(11.5))
                                .color(ui::theme::PRIMARY),
                        );
                        ui.label(
                            egui::RichText::new("\u{B7}")
                                .font(ui::theme::font_mono(11.5))
                                .color(ui::theme::OUTLINE),
                        );
                        ui.label(
                            egui::RichText::new(format!("{rejected} Rejected"))
                                .font(ui::theme::font_mono(11.5))
                                .color(ui::theme::REJECT),
                        );
                        ui.label(
                            egui::RichText::new("\u{B7}")
                                .font(ui::theme::font_mono(11.5))
                                .color(ui::theme::OUTLINE),
                        );
                        ui.label(
                            egui::RichText::new(format!("{unmarked} Unmarked"))
                                .font(ui::theme::font_mono(11.5))
                                .color(ui::theme::ON_SURFACE_VARIANT),
                        );
                        if bl_issue > 0 {
                            ui.label(
                                egui::RichText::new("\u{B7}")
                                    .font(ui::theme::font_mono(11.5))
                                    .color(ui::theme::OUTLINE),
                            );
                            ui.label(
                                egui::RichText::new(format!("{bl_issue} BL Issue"))
                                    .font(ui::theme::font_mono(11.5))
                                    .color(ui::theme::AMBER),
                            );
                        }
                        if bl_fixed > 0 {
                            ui.label(
                                egui::RichText::new("\u{B7}")
                                    .font(ui::theme::font_mono(11.5))
                                    .color(ui::theme::OUTLINE),
                            );
                            ui.label(
                                egui::RichText::new(format!("{bl_fixed} Z8 BL Fixed"))
                                    .font(ui::theme::font_mono(11.5))
                                    .color(ui::theme::AMBER),
                            );
                        }
                    }

                    if let Some(ref err) = self.status_error {
                        ui.add_space(12.0);
                        ui.label(
                            egui::RichText::new(err)
                                .font(egui::FontId::proportional(11.5))
                                .color(ui::theme::REJECT),
                        );
                    }

                    ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                        let mut job = egui::text::LayoutJob::default();
                        let hints: &[(&str, &str)] = match self.view_mode {
                            ViewMode::Grid => &[
                                ("P", "Pick"),
                                ("X", "Reject"),
                                ("U", "Clear"),
                                ("Enter", "Detail View"),
                            ],
                            ViewMode::Single => &[
                                ("P", "Pick"),
                                ("X", "Reject"),
                                ("U", "Clear"),
                                ("G", "Grid View"),
                            ],
                        };
                        for (i, (k, act)) in hints.iter().enumerate() {
                            if i > 0 {
                                job.append(
                                    "   ",
                                    0.0,
                                    egui::TextFormat::simple(
                                        ui::theme::font_mono(11.0),
                                        ui::theme::OUTLINE,
                                    ),
                                );
                            }
                            job.append(
                                &format!("[{k}]"),
                                0.0,
                                egui::TextFormat::simple(
                                    ui::theme::font_mono(11.0),
                                    ui::theme::ON_SURFACE_VARIANT,
                                ),
                            );
                            job.append(
                                &format!(" {act}"),
                                0.0,
                                egui::TextFormat::simple(
                                    ui::theme::font_mono(11.0),
                                    ui::theme::OUTLINE,
                                ),
                            );
                        }
                        ui.label(job);
                    });
                });
            });
    }

    fn render_filmstrip(&mut self, ui: &mut egui::Ui) {
        if self.files.is_empty() {
            ui.centered_and_justified(|ui| {
                ui.weak("No RAW files loaded");
            });
            return;
        }

        if self.grid_visible_indices.is_empty() {
            ui.centered_and_justified(|ui| {
                ui.weak("No photos match the active triage filter");
            });
            return;
        }

        const CARD_W: f32 = 112.0;
        const CARD_H: f32 = 80.0;
        const SPACING_X: f32 = 8.0;
        const STEP_X: f32 = CARD_W + SPACING_X;
        const OVERSCAN: usize = 4;

        let mut next_select: Option<usize> = None;
        let selected_idx = self.selected_idx;
        let scroll_to_sel = self.scroll_filmstrip_to_selected;
        self.scroll_filmstrip_to_selected = false;

        let total_items = self.grid_visible_indices.len();
        let total_w = (STEP_X * total_items as f32 - SPACING_X).max(0.0);

        egui::ScrollArea::horizontal()
            .id_salt("filmstrip_scroll")
            .auto_shrink([false, false])
            .show_viewport(ui, |ui, viewport| {
                ui.set_width(total_w);
                ui.set_min_height(CARD_H);

                let content_left = ui.max_rect().left();
                let content_top = ui.max_rect().top();

                if scroll_to_sel {
                    if let Some(vis_pos) = selected_idx
                        .and_then(|sel| self.grid_visible_indices.iter().position(|&i| i == sel))
                    {
                        let target_x = content_left + vis_pos as f32 * STEP_X;
                        let target_rect = egui::Rect::from_min_size(
                            egui::pos2(target_x, content_top),
                            egui::vec2(CARD_W, CARD_H),
                        );
                        ui.scroll_to_rect(target_rect, Some(egui::Align::Center));
                    }
                }

                let range = filmstrip_visible_range(
                    viewport.min.x,
                    viewport.max.x,
                    STEP_X,
                    total_items,
                    OVERSCAN,
                );
                let x_min = content_left + range.start as f32 * STEP_X;
                let x_max = content_left + range.end as f32 * STEP_X;
                let slice_rect =
                    egui::Rect::from_x_y_ranges(x_min..=x_max.max(x_min), ui.max_rect().y_range());

                ui.scope_builder(egui::UiBuilder::new().max_rect(slice_rect), |viewport_ui| {
                    viewport_ui.horizontal(|ui| {
                        ui.spacing_mut().item_spacing.x = SPACING_X;
                        ui.skip_ahead_auto_ids(range.start);
                        for &idx in &self.grid_visible_indices[range] {
                            let path = &self.files[idx];
                            let is_sel = selected_idx == Some(idx);
                            let thumb = self.thumbs.get(idx).and_then(|t| t.as_ref());
                            let mark = self.mark_for_path(path);
                            let resp = draw_filmstrip_card(ui, idx, path, thumb, mark, is_sel);
                            if resp.clicked() {
                                next_select = Some(idx);
                            }
                        }
                    });
                });
            });

        if let Some(idx) = next_select {
            self.select_index(idx);
        }
    }

    fn render_filter_buttons(&mut self, ui: &mut egui::Ui) {
        let (all, picked, rejected, unmarked) = self.triage_counts();
        let filters: [(TriageFilter, egui::Color32, String, bool); 4] = [
            (
                TriageFilter::All,
                ui::theme::ON_SURFACE_VARIANT,
                format!("All ({all})"),
                false,
            ),
            (
                TriageFilter::Picked,
                ui::theme::PRIMARY,
                format!("Picked ({picked})"),
                true,
            ),
            (
                TriageFilter::Rejected,
                ui::theme::REJECT,
                format!("Rejected ({rejected})"),
                true,
            ),
            (
                TriageFilter::Unmarked,
                ui::theme::OUTLINE,
                format!("Unmarked ({unmarked})"),
                false,
            ),
        ];

        ui.spacing_mut().item_spacing.x = 6.0;
        for (f, dot_color, label, semantic_tint) in filters {
            let active = self.triage_filter == f;
            let fg = if semantic_tint {
                dot_color
            } else if active {
                ui::theme::ON_SURFACE
            } else {
                ui::theme::ON_SURFACE_VARIANT
            };
            let galley = ui.painter().layout_no_wrap(
                label.clone(),
                if active {
                    ui::theme::font_inter_semibold(11.5)
                } else {
                    ui::theme::font_inter_medium(11.5)
                },
                fg,
            );
            let w = 10.0 + 12.0 + galley.size().x + 10.0;
            let h = 26.0;
            let (rect, resp) = ui.allocate_exact_size(egui::vec2(w, h), egui::Sense::click());
            resp.widget_info(|| {
                egui::WidgetInfo::selected(egui::WidgetType::Button, true, active, &label)
            });

            let (bg, border) = match f {
                TriageFilter::Picked => (
                    ui::theme::PRIMARY_TINT_BG,
                    if active {
                        ui::theme::PRIMARY
                    } else {
                        ui::theme::PRIMARY_TINT_BORDER
                    },
                ),
                TriageFilter::Rejected => (
                    ui::theme::REJECT_TINT_BG,
                    if active {
                        ui::theme::REJECT
                    } else {
                        ui::theme::REJECT_TINT_BORDER
                    },
                ),
                _ => {
                    if active {
                        (ui::theme::SURFACE_HIGH, ui::theme::OUTLINE)
                    } else if resp.hovered() {
                        (ui::theme::SURFACE_CONTAINER, ui::theme::OUTLINE_VARIANT)
                    } else {
                        (ui::theme::SURFACE_LOWEST, ui::theme::OUTLINE_VARIANT)
                    }
                }
            };
            ui.painter().rect(
                rect,
                egui::CornerRadius::same(6),
                bg,
                egui::Stroke::new(1.0, border),
                egui::StrokeKind::Inside,
            );

            ui.painter()
                .circle_filled(egui::pos2(rect.left() + 13.0, rect.center().y), 3.0, dot_color);
            ui.painter().galley(
                egui::pos2(rect.left() + 22.0, rect.center().y - galley.size().y * 0.5),
                galley,
                fg,
            );

            if resp.clicked() {
                self.set_triage_filter(f);
            }
        }

        if self.bl_issue_count > 0 {
            let active = self.triage_filter == TriageFilter::BlIssue;
            let label = format!("BL Issue ({})", self.bl_issue_count);
            let galley = ui.painter().layout_no_wrap(
                label.clone(),
                ui::theme::font_inter_medium(12.0),
                ui::theme::AMBER,
            );
            let w = 10.0 + 12.0 + galley.size().x + 10.0;
            let (rect, resp) = ui.allocate_exact_size(egui::vec2(w, 26.0), egui::Sense::click());
            resp.widget_info(|| {
                egui::WidgetInfo::selected(egui::WidgetType::Button, true, active, &label)
            });
            ui.painter().rect(
                rect,
                egui::CornerRadius::same(6),
                if active {
                    ui::theme::AMBER_DARK_BG
                } else {
                    ui::theme::AMBER_CARD_BG
                },
                egui::Stroke::new(1.0, ui::theme::AMBER_BORDER),
                egui::StrokeKind::Inside,
            );
            ui.painter().circle_filled(
                egui::pos2(rect.left() + 13.0, rect.center().y),
                3.2,
                ui::theme::AMBER,
            );
            ui.painter().galley(
                egui::pos2(rect.left() + 22.0, rect.center().y - galley.size().y * 0.5),
                galley,
                ui::theme::AMBER,
            );
            if resp
                .on_hover_text("Z8/Z9 black-level notch detected and not yet exported as fixed")
                .clicked()
            {
                self.set_triage_filter(TriageFilter::BlIssue);
            }
        }
    }

    fn render_grid_view(&mut self, ui: &mut egui::Ui) {
        if self.files.is_empty() {
            self.render_welcome_state(ui);
            return;
        }

        // Grid sub-toolbar (#1a1c1f, border-b 1px #3c4a42, px: 16, py: 6, h-10 = 40px)
        egui::Frame::new()
            .fill(ui::theme::SURFACE_LOW)
            .inner_margin(egui::Margin::symmetric(16, 6))
            .show(ui, |ui| {
                ui.set_min_width(ui.available_width());
                ui.spacing_mut().item_spacing = egui::vec2(8.0, 0.0);
                ui.allocate_ui_with_layout(
                    egui::vec2(ui.available_width(), 28.0),
                    egui::Layout::left_to_right(egui::Align::Center),
                    |ui| {
                        self.render_filter_buttons(ui);

                        ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                            ui.spacing_mut().item_spacing.x = 8.0;

                            // Sort dropdown
                            let prev_sort = self.sort_mode;
                            egui::ComboBox::from_id_salt("grid_sort_combo")
                                .width(136.0)
                                .selected_text(format!("Sort: {}", self.sort_mode.label()))
                                .show_ui(ui, |ui| {
                                    for mode in [SortMode::CaptureTime, SortMode::Filename] {
                                        ui.selectable_value(&mut self.sort_mode, mode, mode.label());
                                    }
                                });
                            if self.sort_mode != prev_sort {
                                self.grid_cache_dirty = true;
                                self.scroll_grid_to_selected = true;
                            }

                            if self.bl_issue_count > 0 {
                                let bl_btn = egui::Button::new(
                                    egui::RichText::new(format!(
                                        "Export Fixed NEF ({})",
                                        self.bl_issue_count
                                    ))
                                    .font(ui::theme::font_inter_semibold(12.0))
                                    .color(ui::theme::AMBER_DARK_BG),
                                )
                                .fill(ui::theme::AMBER)
                                .stroke(egui::Stroke::new(1.0, ui::theme::AMBER))
                                .corner_radius(egui::CornerRadius::same(6));
                                if ui
                                    .add(bl_btn)
                                    .on_hover_text(
                                        "Batch export -1 LSB black-level fixed NEFs for affected Z8/Z9 files",
                                    )
                                    .clicked()
                                {
                                    self.open_batch_bl_export_dialog();
                                }
                            }
                        });
                    },
                );
                let bar_rect = ui.min_rect().expand2(egui::vec2(16.0, 6.0));
                ui.painter().line_segment(
                    [bar_rect.left_bottom(), bar_rect.right_bottom()],
                    egui::Stroke::new(1.0, ui::theme::OUTLINE_VARIANT),
                );
            });

        self.refresh_grid_cache();
        let visible = self.visible_indices();
        if visible.is_empty() {
            ui.centered_and_justified(|ui| {
                ui.vertical_centered(|ui| {
                    ui.add_space(60.0);
                    ui.label(
                        egui::RichText::new("No photos match the current triage filter.")
                            .color(ui::theme::ON_SURFACE_VARIANT),
                    );
                    ui.add_space(10.0);
                    if ui::widgets::studio_toggle_pill(ui, "Reset Filters", None, true, true)
                        .clicked()
                    {
                        self.set_triage_filter(TriageFilter::All);
                    }
                });
            });
            return;
        }

        let avail_w = ui.available_width().max(1.0);
        let pad_x = 12.0;
        let gap = 12.0;
        let cols = (((avail_w - pad_x * 2.0) / 310.0).floor() as usize).clamp(2, 6);
        let card_w = ((avail_w - pad_x * 2.0 - gap * (cols.saturating_sub(1)) as f32)
            / cols as f32)
            .max(180.0);
        let img_h = (card_w * 10.0 / 16.0).round();
        let footer_h = 50.0;
        let card_h = img_h + footer_h;

        self.grid_cols = cols;
        let num_rows = (visible.len() + cols - 1) / cols;

        let scroll_to_sel = self.scroll_grid_to_selected;
        self.scroll_grid_to_selected = false;
        let selected_idx = self.selected_idx;

        let mut click_select: Option<usize> = None;
        let mut open_single: Option<usize> = None;
        let mut quick_triage: Option<(usize, TriageMark)> = None;

        let row_height = card_h;
        egui::Frame::new()
            .fill(ui::theme::SURFACE_LOWEST)
            .show(ui, |ui| {
                ui.add_space(pad_x);
                egui::ScrollArea::vertical()
                    .id_salt("grid_scroll")
                    .auto_shrink([false, false])
                    .show_rows(ui, row_height, num_rows, |ui, row_range| {
                        ui.spacing_mut().item_spacing.y = gap;
                        let row_step = row_height + gap;
                        if scroll_to_sel {
                            if let Some(vis_pos) =
                                selected_idx.and_then(|sel| visible.iter().position(|&i| i == sel))
                            {
                                let target_row = vis_pos / cols;
                                let content_top =
                                    ui.cursor().top() - (row_range.start as f32 * row_step);
                                let target_y = content_top + target_row as f32 * row_step;
                                let target_rect = egui::Rect::from_min_size(
                                    egui::pos2(ui.cursor().left(), target_y),
                                    egui::vec2(100.0, row_height),
                                );
                                ui.scroll_to_rect(target_rect, Some(egui::Align::Center));
                            }
                        }

                        for row in row_range {
                            ui.horizontal(|ui| {
                                ui.add_space(pad_x);
                                ui.spacing_mut().item_spacing.x = gap;
                                for col in 0..cols {
                                    let vis_idx = row * cols + col;
                                    if vis_idx >= visible.len() {
                                        break;
                                    }
                                    let idx = visible[vis_idx];
                                    let path = &self.files[idx];
                                    let is_sel = selected_idx == Some(idx);
                                    let thumb = self.thumbs.get(idx).and_then(|t| t.as_ref());
                                    let header =
                                        self.header_tags.get(idx).and_then(|h| h.as_ref());
                                    let badge = self.analyzed_badges.get(path);
                                    let mark = self.mark_for_path(path);
                                    let has_bl_issue = self.has_bl_issue_path(path);
                                    let is_bl_fixed = self.is_bl_fixed_path(path);

                                    let (resp, triage_click) = draw_grid_card(
                                        ui,
                                        idx,
                                        path,
                                        thumb,
                                        header,
                                        badge,
                                        mark,
                                        is_sel,
                                        has_bl_issue,
                                        is_bl_fixed,
                                        card_w,
                                        img_h,
                                        footer_h,
                                    );
                                    if let Some(next_mark) = triage_click {
                                        quick_triage = Some((idx, next_mark));
                                    } else if resp.double_clicked() {
                                        open_single = Some(idx);
                                    } else if resp.clicked() {
                                        click_select = Some(idx);
                                    }
                                }
                            });
                        }
                    });
            });

        if let Some((idx, next_mark)) = quick_triage {
            self.selected_idx = Some(idx);
            self.set_mark_for_selected(next_mark, false);
        } else if let Some(idx) = open_single {
            if self.selected_idx != Some(idx) {
                self.last_nav_at = Instant::now();
            }
            self.selected_idx = Some(idx);
            self.triage_state.last_selected_file =
                self.files.get(idx).and_then(|p| file_basename(p));
            self.open_selected_in_single_view();
        } else if let Some(idx) = click_select {
            if self.selected_idx != Some(idx) {
                self.last_nav_at = Instant::now();
            }
            self.selected_idx = Some(idx);
            self.triage_state.last_selected_file =
                self.files.get(idx).and_then(|p| file_basename(p));
        }
    }

    fn render_side_panel(&mut self, ui: &mut egui::Ui) {
        let Some(photo) = self.current_photo() else {
            ui.add_space(16.0);
            ui.heading("Inspector");
            ui.separator();
            if self.loading_preview {
                ui.horizontal(|ui| {
                    ui.spinner();
                    ui.label("Loading RAW preview...");
                });
            } else {
                ui.weak("Open a folder or pass a RAW path on the command line.");
            }
            return;
        };

        let photo_caps = caps_for_vendor_model(
            photo.exif.vendor,
            photo.exif.camera_model.as_deref().unwrap_or(""),
        );
        let sensor_image_w = photo
            .analysis
            .as_ref()
            .map(|a| a.crop_rect.2)
            .or_else(|| photo.exif.image_dims_exif.map(|(w, _)| w as usize))
            .unwrap_or(photo.orig_w);
        let mut wet_lens_edit = self.wet_lens;
        let optics_report = optics::analyze_optics_from_exif_with_wet_lens(
            &photo.exif,
            sensor_image_w,
            OpticsMedium::Underwater,
            self.wet_lens,
        );

        let filename = photo
            .path
            .file_name()
            .and_then(|s| s.to_str())
            .unwrap_or("Unknown");

        let color_line = if photo.exif.color_space == self.display_color_space {
            format!("Color: {} (pass-through)", photo.exif.color_space.label())
        } else {
            format!(
                "Color: {} -> {}",
                photo.exif.color_space.label(),
                self.display_color_space.label()
            )
        };

        let view_line = match self.display_source {
            DisplaySource::EmbeddedJpeg => match photo_caps.vendor {
                Vendor::Nikon => "View: Embedded JPEG (Picture Control)".to_string(),
                Vendor::Sony => "View: Embedded JPEG (Creative Style)".to_string(),
                Vendor::Canon => "View: Embedded JPEG (Picture Style)".to_string(),
                Vendor::Olympus => "View: Embedded JPEG (Picture Mode)".to_string(),
                Vendor::Other => "View: Embedded JPEG".to_string(),
            },
            DisplaySource::GpuRaw => match photo.raw_preview {
                Some(ref rp) => {
                    let mode_tag = match rp.active_color_mode {
                        DevelopColorMode::CubeLut => "NX LUT",
                        DevelopColorMode::Dcp => "DCP",
                        DevelopColorMode::Linear | DevelopColorMode::Auto => "Linear",
                    };
                    format!(
                        "View: GPU 14-bit RAW ({}, EV {:+.1}, ~{:.1} ms){}",
                        mode_tag,
                        rp.exposure_ev,
                        rp.develop_ms,
                        if rp.show_clip { " [Clip]" } else { "" }
                    )
                }
                None => {
                    if photo
                        .analysis_error
                        .as_deref()
                        .is_some_and(|e| e.contains("showing embedded JPEG"))
                    {
                        "View: Embedded JPEG (RAW fallback)".to_string()
                    } else if photo.analysis_error.is_some() {
                        "View: GPU 14-bit RAW (unavailable)".to_string()
                    } else {
                        "View: GPU 14-bit RAW (developing...)".to_string()
                    }
                }
            },
        };

        let mut active_dcp_error: Option<&str> = None;
        let profile_line = if self.display_source == DisplaySource::GpuRaw {
            let requested_mode = self.effective_color_mode();
            let active_mode = photo
                .raw_preview
                .as_ref()
                .map(|rp| rp.active_color_mode)
                .unwrap_or_else(|| match requested_mode {
                    DevelopColorMode::Auto => {
                        if photo.cube_lut_name.is_some() {
                            DevelopColorMode::CubeLut
                        } else if photo.dcp_profile_name.is_some() {
                            DevelopColorMode::Dcp
                        } else {
                            DevelopColorMode::Linear
                        }
                    }
                    DevelopColorMode::CubeLut => {
                        if photo.cube_lut_name.is_some() {
                            DevelopColorMode::CubeLut
                        } else {
                            DevelopColorMode::Linear
                        }
                    }
                    DevelopColorMode::Dcp => {
                        if photo.dcp_profile_name.is_some() {
                            DevelopColorMode::Dcp
                        } else {
                            DevelopColorMode::Linear
                        }
                    }
                    DevelopColorMode::Linear => DevelopColorMode::Linear,
                });
            let active_dcp = active_mode == DevelopColorMode::Dcp;
            if (active_dcp || self.raw_use_dcp) && active_mode != DevelopColorMode::CubeLut {
                active_dcp_error = photo.dcp_error.as_deref();
            }
            Some(match active_mode {
                DevelopColorMode::CubeLut => {
                    let name = photo.cube_lut_name.as_deref().unwrap_or("NX Studio");
                    format!("Profile: {name} (NX Studio 3D LUT)")
                }
                DevelopColorMode::Dcp => {
                    if let Some(ref err) = photo.dcp_error {
                        if let Some(ref dcp_name) = photo.dcp_profile_name {
                            format!("Profile: {dcp_name} (DCP, fallback: {err})")
                        } else {
                            format!("Profile: Linear Matrix ({err})")
                        }
                    } else if let Some(ref dcp_name) = photo.dcp_profile_name {
                        let look_tag = match photo_caps.vendor {
                            Vendor::Sony => photo.exif.creative_style.as_deref(),
                            Vendor::Canon => photo.exif.picture_style.as_deref(),
                            Vendor::Olympus => photo.exif.picture_mode.as_deref(),
                            _ => photo.exif.picture_control_name.as_deref(),
                        };
                        match look_tag.map(str::trim).filter(|s| !s.is_empty()) {
                            Some(look) if !look.eq_ignore_ascii_case(dcp_name) => {
                                format!("Profile: {dcp_name} (DCP · {look})")
                            }
                            _ => format!("Profile: {dcp_name} (DCP)"),
                        }
                    } else {
                        "Profile: Linear Matrix".to_string()
                    }
                }
                DevelopColorMode::Linear | DevelopColorMode::Auto => {
                    if self.raw_use_dcp {
                        if let Some(ref err) = photo.dcp_error {
                            format!("Profile: Linear Matrix ({err})")
                        } else {
                            "Profile: Linear Matrix".to_string()
                        }
                    } else {
                        "Profile: Linear Matrix".to_string()
                    }
                }
            })
        } else {
            None
        };

        let mut tip_lines = Vec::new();
        tip_lines.push(format!(
            "{} x {} px (orient {})",
            photo.oriented_w, photo.oriented_h, photo.exif.orientation
        ));
        let lens_str = photo.exif.lens_model.as_deref().unwrap_or("Unknown");
        if let Some(fl) = photo.exif.focal_length_mm {
            tip_lines.push(format!("Lens: {lens_str} ({fl:.0}mm)"));
        } else {
            tip_lines.push(format!("Lens: {lens_str}"));
        }
        tip_lines.push(color_line);
        tip_lines.push(view_line);
        if let Some(prof) = profile_line {
            tip_lines.push(prof);
        }
        if photo_caps.vendor == Vendor::Nikon {
            let pc = photo
                .exif
                .picture_control_name
                .as_deref()
                .map(str::trim)
                .filter(|s| !s.is_empty())
                .or_else(|| {
                    photo
                        .exif
                        .picture_control_base
                        .as_deref()
                        .map(str::trim)
                        .filter(|s| !s.is_empty())
                });
            if let Some(pc_name) = pc {
                tip_lines.push(format!("Picture Control: {pc_name}"));
            }
        } else if photo_caps.vendor == Vendor::Sony {
            if let Some(cs) = photo
                .exif
                .creative_style
                .as_deref()
                .map(str::trim)
                .filter(|s| !s.is_empty())
            {
                tip_lines.push(format!("Creative Style: {cs}"));
            }
        } else if photo_caps.vendor == Vendor::Canon {
            if let Some(ps) = photo
                .exif
                .picture_style
                .as_deref()
                .map(str::trim)
                .filter(|s| !s.is_empty())
            {
                tip_lines.push(format!("Picture Style: {ps}"));
            }
        } else if photo_caps.vendor == Vendor::Olympus {
            if let Some(pm) = photo
                .exif
                .picture_mode
                .as_deref()
                .map(str::trim)
                .filter(|s| !s.is_empty())
            {
                tip_lines.push(format!("Picture Mode: {pm}"));
            }
        }

        // ── 1. Identity Header (no card): 18px Inter semibold filename + right-aligned AF pill + info icon ──
        let info_tip = tip_lines.join("\n");
        let af_pill_label = if photo.exif.focus_mode == FocusMode::Manual {
            "MF · Manual".to_owned()
        } else {
            let mode_str = format_focus_mode(&photo.exif);
            if mode_str.is_empty() {
                "AF".to_owned()
            } else {
                mode_str
            }
        };
        let (af_pill_bg, af_pill_fg, af_pill_border) = if photo.exif.focus_mode == FocusMode::Manual
        {
            (ui::theme::AMBER_DARK_BG, ui::theme::AMBER, ui::theme::AMBER_BORDER)
        } else {
            match photo_caps.vendor {
                Vendor::Canon => (
                    egui::Color32::from_rgba_premultiplied(15, 32, 60, 48),
                    ui::theme::CANON_BLUE,
                    egui::Color32::from_rgba_premultiplied(59, 130, 246, 115),
                ),
                Vendor::Olympus => (
                    egui::Color32::from_rgba_premultiplied(4, 44, 52, 48),
                    ui::theme::OLYMPUS_CYAN,
                    egui::Color32::from_rgba_premultiplied(6, 182, 212, 115),
                ),
                _ => (
                    ui::theme::SURFACE_HIGH,
                    ui::theme::ON_SURFACE_VARIANT,
                    ui::theme::OUTLINE_VARIANT,
                ),
            }
        };

        let pill_galley = ui.painter().layout_no_wrap(
            truncate_label(&af_pill_label, 22),
            ui::theme::font_inter_medium(11.0),
            af_pill_fg,
        );
        let pw = 10.0 + pill_galley.size().x + 18.0 + 6.0;
        let ph = 22.0;

        ui.scope(|ui| {
            ui.spacing_mut().item_spacing.y = 4.0;

            ui.horizontal(|ui| {
                let max_name_w = (ui.available_width() - pw - 8.0).max(60.0);
                ui.allocate_ui_with_layout(
                    egui::vec2(max_name_w, ph),
                    egui::Layout::left_to_right(egui::Align::Center),
                    |ui| {
                        ui.add(
                            egui::Label::new(
                                egui::RichText::new(filename)
                                    .font(ui::theme::font_inter_semibold(18.0))
                                    .color(ui::theme::ON_SURFACE),
                            )
                            .truncate(),
                        )
                        .on_hover_text(&info_tip);
                    },
                );

                ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                    let (pr, presp) =
                        ui.allocate_exact_size(egui::vec2(pw, ph), egui::Sense::hover());
                    ui.painter().rect(
                        pr,
                        egui::CornerRadius::same(11),
                        af_pill_bg,
                        egui::Stroke::new(1.0, af_pill_border),
                        egui::StrokeKind::Inside,
                    );
                    ui.painter().galley(
                        egui::pos2(pr.left() + 10.0, pr.center().y - pill_galley.size().y * 0.5),
                        pill_galley,
                        af_pill_fg,
                    );
                    let info_r = egui::Rect::from_center_size(
                        egui::pos2(pr.right() - 12.0, pr.center().y),
                        egui::vec2(12.0, 12.0),
                    );
                    ui::icons::paint_icon(
                        ui.painter(),
                        info_r,
                        ui::icons::Icon::Info,
                        ui::theme::OUTLINE,
                    );
                    presp.on_hover_text(&info_tip);
                });
            });

            // ── 2. EXIF Readout Lines (no card): two-line 11px mono EXIF + subtle divider ──
            let cam_opt = photo
                .exif
                .camera_model
                .as_deref()
                .map(str::trim)
                .filter(|s| !s.is_empty());
            let lens_opt = photo
                .exif
                .lens_model
                .as_deref()
                .map(str::trim)
                .filter(|s| !s.is_empty());
            let fl_opt = photo
                .exif
                .focal_length_mm
                .filter(|v| v.is_finite() && *v > 0.0);
            let format_fl = |fl: f64| -> String {
                if (fl - fl.round()).abs() < 0.05 {
                    format!("{:.0}mm", fl.round())
                } else {
                    format!("{fl:.1}mm")
                }
            };

            let mut line1_parts: Vec<String> = Vec::with_capacity(2);
            if let Some(cam) = cam_opt {
                line1_parts.push(cam.to_owned());
            }
            if let Some(lens) = lens_opt {
                line1_parts.push(lens.to_owned());
            } else if let Some(fl) = fl_opt {
                line1_parts.push(format_fl(fl));
            }
            let line1_text = if line1_parts.is_empty() {
                "\u{2014}".to_owned()
            } else {
                line1_parts.join(" \u{B7} ")
            };

            let mut line1_tip_parts: Vec<String> = Vec::with_capacity(3);
            if let Some(cam) = cam_opt {
                line1_tip_parts.push(cam.to_owned());
            }
            if let Some(lens) = lens_opt {
                line1_tip_parts.push(lens.to_owned());
            }
            if let Some(fl) = fl_opt {
                line1_tip_parts.push(format_fl(fl));
            }
            let line1_resp = ui.add(
                egui::Label::new(
                    egui::RichText::new(line1_text)
                        .font(ui::theme::font_mono(11.0))
                        .color(ui::theme::ON_SURFACE_VARIANT),
                )
                .truncate(),
            );
            if !line1_tip_parts.is_empty() {
                line1_resp.on_hover_text(line1_tip_parts.join(" \u{B7} "));
            }

            let mut exif_parts: Vec<String> = Vec::new();
            if let Some(pitch) = optics_report.as_ref().and_then(|o| o.pixel_pitch_um) {
                exif_parts.push(format!("{pitch:.2} \u{00B5}m"));
            }
            let compact_exif = format_compact_exif_line(&photo.exif);
            if !compact_exif.is_empty() {
                exif_parts.push(compact_exif);
            }
            ui.add(
                egui::Label::new(
                    egui::RichText::new(exif_parts.join(" \u{B7} "))
                        .font(ui::theme::font_mono(11.0))
                        .color(ui::theme::ON_SURFACE_VARIANT),
                )
                .truncate(),
            );
        });

        let raw_state_badge = if self.display_source == DisplaySource::GpuRaw && photo.raw_preview.is_none() {
            if photo
                .analysis_error
                .as_deref()
                .is_some_and(|e| e.contains("showing embedded JPEG"))
            {
                Some((
                    "RAW fallback",
                    ui::theme::AMBER_DARK_BG,
                    ui::theme::AMBER,
                    photo.analysis_error.as_deref(),
                ))
            } else if photo.analysis_error.is_some() {
                Some((
                    "RAW unavailable",
                    egui::Color32::from_rgb(55, 22, 16),
                    ui::theme::REJECT,
                    photo.analysis_error.as_deref(),
                ))
            } else {
                Some((
                    "developing...",
                    ui::theme::AMBER_DARK_BG,
                    ui::theme::AMBER,
                    None,
                ))
            }
        } else {
            None
        };

        if raw_state_badge.is_some() || active_dcp_error.is_some() {
            ui.add_space(4.0);
            ui.horizontal_wrapped(|ui| {
                if let Some((label, bg, fg, tip)) = raw_state_badge {
                    draw_pill_tooltip(ui, label, bg, fg, tip);
                }
                if let Some(err) = active_dcp_error {
                    let short = format!("DCP: {}", truncate_label(err, 26));
                    draw_pill_tooltip(
                        ui,
                        &short,
                        ui::theme::AMBER_DARK_BG,
                        ui::theme::AMBER,
                        Some(err),
                    );
                }
            });
        }

        ui.add_space(10.0);
        let (hdr_div, _) =
            ui.allocate_exact_size(egui::vec2(ui.available_width(), 1.0), egui::Sense::hover());
        ui.painter().rect_filled(
            hdr_div,
            egui::CornerRadius::ZERO,
            ui::theme::OUTLINE_VARIANT_SUBTLE,
        );

        // ── 3. Card 1 — Optics Performance ──
        if let Some(ref opt) = optics_report {
            ui.add_space(12.0);
            ui::widgets::studio_card_frame().show(ui, |ui| {
                ui.set_min_width(ui.available_width());

                // Row 1: Card Header ("Optics Performance" + Wet selector)
                ui.horizontal(|ui| {
                    ui.label(
                        egui::RichText::new("Optics Performance")
                            .font(ui::theme::font_inter_semibold(14.0))
                            .color(ui::theme::ON_SURFACE),
                    );
                    ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                        egui::ComboBox::from_id_salt("optics_wet_lens")
                            .width(62.0)
                            .selected_text(wet_lens_edit.label())
                            .show_ui(ui, |ui| {
                                for opt_wl in optics::WetLensDiopter::ALL {
                                    ui.selectable_value(
                                        &mut wet_lens_edit,
                                        opt_wl,
                                        opt_wl.label(),
                                    );
                                }
                            });
                        ui.label(
                            egui::RichText::new("Wet")
                                .font(egui::FontId::proportional(10.5))
                                .color(ui::theme::ON_SURFACE_VARIANT),
                        );
                    });
                });
                ui.add_space(6.0);

                let source_tag = match opt.effective_source {
                    optics::EffectiveApertureSource::EstimatedFromMagnification
                    | optics::EffectiveApertureSource::EstimatedFromBellowsRatio => " (est)",
                    optics::EffectiveApertureSource::NominalOnly => " (nom)",
                    optics::EffectiveApertureSource::NikonExif
                    | optics::EffectiveApertureSource::SonyFNumber2 => "",
                };
                let aperture_color = if let Some(th) = opt.body_thresholds {
                    if opt.effective_f_number <= th.onset_n_eff {
                        ui::theme::PRIMARY
                    } else if opt.effective_f_number <= th.soft_n_eff {
                        ui::theme::AMBER
                    } else {
                        ui::theme::REJECT
                    }
                } else {
                    ui::theme::ON_SURFACE
                };

                let aperture_tooltip = format_optics_aperture_tooltip(&opt);

                // Row 2: Fixed Aperture Readout Row
                let readout_row = ui.horizontal(|ui| {
                    ui.label(
                        egui::RichText::new(
                            if opt.effective_source
                                == optics::EffectiveApertureSource::NominalOnly
                            {
                                "Nominal Aperture"
                            } else {
                                "Effective Aperture"
                            },
                        )
                        .font(egui::FontId::proportional(11.5))
                        .color(ui::theme::ON_SURFACE_VARIANT),
                    );
                    ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                        if !source_tag.is_empty() {
                            ui.label(
                                egui::RichText::new(source_tag.trim_start())
                                    .font(ui::theme::font_mono(11.0))
                                    .color(ui::theme::ON_SURFACE_VARIANT),
                            );
                        }
                        ui.label(
                            egui::RichText::new(format!("f/{:.1}", opt.effective_f_number))
                                .font(ui::theme::font_mono_medium(12.5))
                                .color(aperture_color),
                        );
                    });
                });
                ui.interact(
                    readout_row.response.rect,
                    ui.make_persistent_id("optics_aperture_readout"),
                    egui::Sense::hover(),
                )
                .on_hover_text(&aperture_tooltip);

                // Rows 3 & 4: Open-Ended 3-Zone Log Gauge + Tick Row (only when body_thresholds is Some)
                if let Some(th) = opt.body_thresholds {
                    ui.add_space(4.0);
                    let bar_w = ui.available_width().max(120.0);
                    let (gauge_rect, gauge_resp) =
                        ui.allocate_exact_size(egui::vec2(bar_w, 18.0), egui::Sense::hover());
                    let painter = ui.painter();
                    let track_y = gauge_rect.center().y;
                    let track_rect = egui::Rect::from_min_max(
                        egui::pos2(gauge_rect.left(), track_y - 3.5),
                        egui::pos2(gauge_rect.right(), track_y + 3.5),
                    );
                    painter.rect_filled(
                        track_rect,
                        egui::CornerRadius::same(4),
                        ui::theme::SURFACE_HIGHEST,
                    );

                    let map_f = |f: f64| -> f32 {
                        gauge_rect.left()
                            + aperture_gauge_t(f, th.onset_n_eff) * gauge_rect.width()
                    };
                    let x_onset = map_f(th.onset_n_eff);
                    let x_soft = map_f(th.soft_n_eff);
                    let z_green = egui::Color32::from_rgba_unmultiplied(78, 222, 163, 140);
                    let z_amber = egui::Color32::from_rgba_unmultiplied(245, 158, 11, 140);
                    let z_red = egui::Color32::from_rgba_unmultiplied(239, 68, 68, 140);

                    painter.rect_filled(
                        egui::Rect::from_min_max(
                            egui::pos2(gauge_rect.left(), track_y - 3.5),
                            egui::pos2(x_onset, track_y + 3.5),
                        ),
                        egui::CornerRadius {
                            nw: 3,
                            sw: 3,
                            ne: 0,
                            se: 0,
                        },
                        z_green,
                    );
                    painter.rect_filled(
                        egui::Rect::from_min_max(
                            egui::pos2(x_onset, track_y - 3.5),
                            egui::pos2(x_soft, track_y + 3.5),
                        ),
                        egui::CornerRadius::ZERO,
                        z_amber,
                    );
                    painter.rect_filled(
                        egui::Rect::from_min_max(
                            egui::pos2(x_soft, track_y - 3.5),
                            egui::pos2(gauge_rect.right(), track_y + 3.5),
                        ),
                        egui::CornerRadius {
                            nw: 0,
                            sw: 0,
                            ne: 3,
                            se: 3,
                        },
                        z_red,
                    );

                    painter.line_segment(
                        [
                            egui::pos2(x_onset, track_y + 3.5),
                            egui::pos2(x_onset, track_y + 6.5),
                        ],
                        egui::Stroke::new(1.0, ui::theme::PRIMARY),
                    );
                    painter.line_segment(
                        [
                            egui::pos2(x_soft, track_y + 3.5),
                            egui::pos2(x_soft, track_y + 6.5),
                        ],
                        egui::Stroke::new(1.0, ui::theme::AMBER),
                    );

                    let dot_x = map_f(opt.effective_f_number)
                        .clamp(track_rect.left() + 7.0, track_rect.right() - 7.0);
                    painter.circle(
                        egui::pos2(dot_x, track_y),
                        6.0,
                        aperture_color,
                        egui::Stroke::new(2.0, ui::theme::SURFACE_LOWEST),
                    );
                    gauge_resp.on_hover_text(&aperture_tooltip);

                    let (ticks_r, ticks_resp) =
                        ui.allocate_exact_size(egui::vec2(bar_w, 15.0), egui::Sense::hover());
                    ui.painter().text(
                        egui::pos2(ticks_r.left(), ticks_r.center().y),
                        egui::Align2::LEFT_CENTER,
                        "Clear",
                        ui::theme::font_mono(10.0),
                        ui::theme::OUTLINE,
                    );
                    ui.painter().text(
                        egui::pos2(x_onset, ticks_r.center().y),
                        egui::Align2::CENTER_CENTER,
                        format!("f/{:.1}", th.onset_n_eff),
                        ui::theme::font_mono(10.0),
                        ui::theme::PRIMARY,
                    );
                    ui.painter().text(
                        egui::pos2(x_soft, ticks_r.center().y),
                        egui::Align2::CENTER_CENTER,
                        format!("f/{:.1}", th.soft_n_eff),
                        ui::theme::font_mono(10.0),
                        ui::theme::AMBER,
                    );
                    ui.painter().text(
                        egui::pos2(ticks_r.right(), ticks_r.center().y),
                        egui::Align2::RIGHT_CENTER,
                        "Soft",
                        ui::theme::font_mono(10.0),
                        ui::theme::OUTLINE,
                    );
                    ticks_resp.on_hover_text(&aperture_tooltip);
                }

                ui.add_space(8.0);

                // 3-column metric sub-tiles (#0c0e11, 1px #3c4a42/60, rounded 8px)
                let is_est_mag = opt.magnification_source
                    == Some(optics::MagnificationSource::EstimatedFromFocusDistance);
                let wet_active = self.wet_lens != optics::WetLensDiopter::None;
                let approx_prefix = if wet_active || is_est_mag { "~" } else { "" };
                let dist_col = if opt.focus_distance_m.is_some() {
                    ui::theme::ON_SURFACE
                } else {
                    ui::theme::ON_SURFACE_VARIANT
                };
                let dist_str = opt
                    .focus_distance_m
                    .map(|d| {
                        if wet_active {
                            format!("~{d:.2} m")
                        } else {
                            format!("{d:.2} m")
                        }
                    })
                    .unwrap_or_else(|| "\u{2014}".to_owned());
                let mag_opt = opt.effective_magnification.filter(|&m| m > 1e-4);
                let mag_col = if mag_opt.is_some() {
                    if is_est_mag {
                        ui::theme::AMBER
                    } else {
                        ui::theme::ON_SURFACE
                    }
                } else {
                    ui::theme::ON_SURFACE_VARIANT
                };
                let mag_str = mag_opt
                    .map(|m| {
                        if m >= 1.0 {
                            format!("{approx_prefix}{m:.1}:1")
                        } else {
                            format!("{approx_prefix}1:{:.1}", 1.0 / m)
                        }
                    })
                    .unwrap_or_else(|| "\u{2014}".to_owned());
                let (dof_str, dof_col) = if let Some(d) = opt.shot_balanced_dof_mm {
                    (format!("{approx_prefix}{d:.2} mm"), ui::theme::ON_SURFACE)
                } else if let Some(std_dof) = opt.standard_dof {
                    let s = match std_dof {
                        optics::StandardDofResult::FiniteMm(mm) => {
                            if mm >= 1000.0 {
                                format!("~{:.2} m", mm / 1000.0)
                            } else {
                                format!("~{mm:.1} mm")
                            }
                        }
                        optics::StandardDofResult::HyperfocalInfinity => "\u{221E}".to_owned(),
                    };
                    (s, ui::theme::ON_SURFACE)
                } else {
                    ("\u{2014}".to_owned(), ui::theme::ON_SURFACE_VARIANT)
                };
                let dof_tip = format_optics_dof_tooltip(&opt, is_est_mag && mag_opt.is_some());
                let mag_tip = if wet_active {
                    Some("Effective magnification combines native magnification with (focal_length / 1000) \u{00D7} diopter")
                } else if is_est_mag && mag_opt.is_some() {
                    Some("Estimated from FocusDistance using lens MOD/max-mag focus-breathing model (\u{00B1}10\u{2013}15% uncertainty)")
                } else {
                    None
                };
                let tiles: [(&str, String, egui::Color32, Option<&str>); 3] = [
                    ("Focus Dist.", dist_str, dist_col, None),
                    ("Magnification", mag_str, mag_col, mag_tip),
                    ("Depth of Field", dof_str, dof_col, dof_tip.as_deref()),
                ];

                ui.columns(3, |cols| {
                    for (col, (lbl, val, val_col, tip)) in
                        cols.iter_mut().zip(tiles.iter())
                    {
                        let frame_resp = egui::Frame::new()
                            .fill(ui::theme::SURFACE_LOWEST)
                            .stroke(egui::Stroke::new(1.0, ui::theme::OUTLINE_VARIANT_SUBTLE))
                            .corner_radius(egui::CornerRadius::same(8))
                            .inner_margin(egui::Margin::symmetric(6, 6))
                            .show(col, |ui| {
                                ui.set_min_width(ui.available_width());
                                ui.with_layout(egui::Layout::top_down(egui::Align::LEFT), |ui| {
                                    ui.add(
                                        egui::Label::new(
                                            egui::RichText::new(*lbl)
                                                .font(egui::FontId::proportional(9.5))
                                                .color(ui::theme::ON_SURFACE_VARIANT),
                                        )
                                        .wrap_mode(egui::TextWrapMode::Extend),
                                    );
                                    ui.add_space(2.0);
                                    ui.label(
                                        egui::RichText::new(val)
                                            .font(ui::theme::font_mono_medium(13.0))
                                            .color(*val_col),
                                    );
                                });
                            });
                        if let Some(t) = tip {
                            frame_resp.response.on_hover_text(*t);
                        }
                    }
                });
            });
        }

        // ── 4. Conditional Card — Black Level Fix (-1 LSB) (Nikon Z8/Z9, only when triggered) ──
        let mut export_clicked = false;
        let export_src_path = photo.path.clone();
        let export_black_level = photo
            .analysis
            .as_ref()
            .map(|a| a.black_level)
            .unwrap_or(black_level_fix::BLACK_LEVEL_DEFAULT);
        let show_bl_fix_card = should_show_bl_fix_card(
            photo_caps.lossless_nef_writer,
            self.black_level_fix_enabled,
            photo
                .analysis
                .as_ref()
                .and_then(|a| a.black_level_fix.as_ref()),
        );

        if show_bl_fix_card {
            ui.add_space(12.0);
            ui::widgets::studio_amber_card_frame().show(ui, |ui| {
                ui.set_min_width(ui.available_width());
                ui.horizontal(|ui| {
                    ui.label(
                        egui::RichText::new("Black Level Fix (-1 LSB)")
                            .font(ui::theme::font_inter_semibold(13.5))
                            .color(ui::theme::AMBER),
                    );
                    ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                        draw_pill(
                            ui,
                            "BL Fixed",
                            ui::theme::AMBER_DARK_BG,
                            ui::theme::AMBER,
                        );
                    });
                });
                ui.add_space(6.0);

                if let Some(ref metrics) = photo.analysis {
                    render_black_level_fix_status(ui, metrics);
                }

                ui.add_space(8.0);
                export_clicked =
                    render_export_fixed_nef_button(ui, !self.export_in_progress).clicked();

                if let Some(ref status) = self.export_status {
                    ui.add_space(4.0);
                    match status {
                        ExportStatus::Running => {
                            ui.horizontal(|ui| {
                                ui.spinner();
                                ui.label("Exporting fixed NEF...");
                            });
                        }
                        ExportStatus::Success(msg) => {
                            ui.colored_label(ui::theme::PRIMARY, msg);
                        }
                        ExportStatus::Error(err) => {
                            ui.colored_label(ui::theme::REJECT, err);
                        }
                    }
                }
            });
        }

        // ── 5. Card 2 — Tone (7 rows: Temp + 6 studio sliders with inline numeric inputs) ──
        ui.add_space(8.0);
        let mut tone_changed = false;
        let mut reset_all_tone = false;
        let mut ev_edit = self.raw_exposure_ev;
        let mut tone_edit = self.raw_tone;
        let raw_active = self.display_source == DisplaySource::GpuRaw;
        let current_path = self.selected_idx.and_then(|i| self.files.get(i)).cloned();
        let as_shot_kelvin = self.current_photo().and_then(|p| p.as_shot_kelvin);
        let current_wb_override = current_path
            .as_ref()
            .and_then(|p| self.raw_wb_temp_by_path.get(p).copied());
        let mut next_wb_override = current_wb_override;
        if !raw_active {
            self.tone_input_edit = None;
        }
        let prev_edit = self.tone_input_edit.clone();
        let mut next_edit = self.tone_input_edit.clone();
        let mut commit_input: Option<(ToneInputField, String, String)> = None;
        let mut slider_changed_field: Option<ToneInputField> = None;

        ui::widgets::studio_card_frame().show(ui, |ui| {
            ui.set_min_width(ui.available_width());
            ui.horizontal(|ui| {
                ui.label(
                    egui::RichText::new("Tone")
                        .font(ui::theme::font_inter_semibold(14.0))
                        .color(ui::theme::ON_SURFACE),
                );
                ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                    let is_default = ev_edit.abs() <= 1e-4
                        && tone_edit.is_identity()
                        && current_wb_override.is_none();
                    let reset_resp = ui.add_enabled(
                        !is_default,
                        egui::Button::new(
                            egui::RichText::new("Reset")
                                .font(ui::theme::font_inter_medium(11.5))
                                .color(if is_default {
                                    ui::theme::OUTLINE
                                } else {
                                    ui::theme::ON_SURFACE_VARIANT
                                }),
                        )
                        .frame(false),
                    );
                    if reset_resp.clicked() {
                        reset_all_tone = true;
                    }
                });
            });
            ui.add_space(10.0);

            // Row 0: Temp (Kelvin white balance, log-mapped 2000K..=50000K)
            {
                let temp_enabled = raw_active && as_shot_kelvin.is_some();
                let as_shot_k = as_shot_kelvin.unwrap_or(5500.0);
                let mut temp_val = next_wb_override.unwrap_or(as_shot_k);
                ui.horizontal(|ui| {
                    ui.spacing_mut().item_spacing.x = 8.0;
                    let lbl_resp = ui.add_sized(
                        egui::vec2(64.0, 20.0),
                        egui::Label::new(
                            egui::RichText::new("Temp")
                                .font(egui::FontId::proportional(12.0))
                                .color(if temp_enabled {
                                    ui::theme::ON_SURFACE_VARIANT
                                } else {
                                    ui::theme::OUTLINE
                                }),
                        ),
                    );
                    if let Some(k) = as_shot_kelvin {
                        lbl_resp.on_hover_text(format!(
                            "White Balance Temperature (As Shot: {}K \u{00B7} Double-click slider to reset)",
                            k.round() as i32
                        ));
                    }
                    let slider_w = (ui.available_width() - 58.0 - 8.0).max(60.0);
                    ui.allocate_ui(egui::vec2(slider_w, 20.0), |ui| {
                        let sresp = ui::widgets::studio_kelvin_slider(
                            ui,
                            &mut temp_val,
                            as_shot_k,
                            temp_enabled,
                            "Temp",
                        );
                        if temp_enabled {
                            if sresp.double_clicked() {
                                if next_wb_override.is_some() {
                                    next_wb_override = None;
                                    tone_changed = true;
                                }
                                slider_changed_field = Some(ToneInputField::Temp);
                                next_edit = None;
                            } else if sresp.changed() {
                                next_wb_override = Some(temp_val);
                                tone_changed = true;
                                slider_changed_field = Some(ToneInputField::Temp);
                                next_edit = None;
                            }
                        }
                    });
                    let formatted = if as_shot_kelvin.is_some() {
                        format!("{}K", temp_val.round() as i32)
                    } else {
                        "\u{2014}".to_string()
                    };
                    draw_tone_numeric_box(
                        ui,
                        ToneInputField::Temp,
                        formatted,
                        temp_enabled,
                        &prev_edit,
                        &mut next_edit,
                        &mut commit_input,
                    );
                });
                ui.add_space(6.0);
            }

            let mut draw_tone_row =
                |ui: &mut egui::Ui,
                 field: ToneInputField,
                 label: &str,
                 val: &mut f32,
                 range: std::ops::RangeInclusive<f32>,
                 step: f32,
                 is_ev: bool| {
                    ui.horizontal(|ui| {
                        ui.spacing_mut().item_spacing.x = 8.0;
                        ui.add_sized(
                            egui::vec2(64.0, 20.0),
                            egui::Label::new(
                                egui::RichText::new(label)
                                    .font(egui::FontId::proportional(12.0))
                                    .color(if raw_active {
                                        ui::theme::ON_SURFACE_VARIANT
                                    } else {
                                        ui::theme::OUTLINE
                                    }),
                            ),
                        );
                        let slider_w = (ui.available_width() - 58.0 - 8.0).max(60.0);
                        ui.allocate_ui(egui::vec2(slider_w, 20.0), |ui| {
                            if ui::widgets::studio_slider(
                                ui,
                                val,
                                range,
                                0.0,
                                step,
                                raw_active,
                                label,
                            )
                            .changed()
                            {
                                tone_changed = true;
                                slider_changed_field = Some(field);
                                next_edit = None;
                            }
                        });
                        let val_str = if is_ev {
                            let v = if val.abs() < 1e-4 { 0.0 } else { *val };
                            format!("{v:+.2}")
                        } else {
                            let v = if val.abs() < 0.5 { 0.0 } else { *val };
                            format!("{v:.0}")
                        };
                        draw_tone_numeric_box(
                            ui,
                            field,
                            val_str,
                            raw_active,
                            &prev_edit,
                            &mut next_edit,
                            &mut commit_input,
                        );
                    });
                    ui.add_space(6.0);
                };

            draw_tone_row(
                ui,
                ToneInputField::Exposure,
                "Exposure",
                &mut ev_edit,
                -5.0..=5.0,
                0.05,
                true,
            );
            draw_tone_row(
                ui,
                ToneInputField::Contrast,
                "Contrast",
                &mut tone_edit.contrast,
                -100.0..=100.0,
                1.0,
                false,
            );
            draw_tone_row(
                ui,
                ToneInputField::Highlights,
                "Highlights",
                &mut tone_edit.highlights,
                -100.0..=100.0,
                1.0,
                false,
            );
            draw_tone_row(
                ui,
                ToneInputField::Shadows,
                "Shadows",
                &mut tone_edit.shadows,
                -100.0..=100.0,
                1.0,
                false,
            );
            draw_tone_row(
                ui,
                ToneInputField::Whites,
                "Whites",
                &mut tone_edit.whites,
                -100.0..=100.0,
                1.0,
                false,
            );
            draw_tone_row(
                ui,
                ToneInputField::Blacks,
                "Blacks",
                &mut tone_edit.blacks,
                -100.0..=100.0,
                1.0,
                false,
            );

            if !raw_active {
                ui.add_space(2.0);
                ui.label(
                    egui::RichText::new("Switch to RAW [R] for live Tone adjustments")
                        .font(egui::FontId::proportional(11.0))
                        .color(ui::theme::OUTLINE),
                );
            }
        });

        self.tone_input_edit = next_edit;

        if reset_all_tone {
            self.tone_input_edit = None;
            ev_edit = 0.0;
            tone_edit = ToneAdjustments::default();
            next_wb_override = None;
            tone_changed = true;
        } else if let Some((field, buf, initial)) = commit_input {
            if slider_changed_field != Some(field) && buf.trim() != initial.trim() {
                if let Some(parsed) = parse_tone_input(field, &buf) {
                    match field {
                        ToneInputField::Temp => {
                            if let Some(as_shot) = as_shot_kelvin {
                                if (parsed - as_shot.round()).abs() <= 0.5 {
                                    if next_wb_override.is_some() {
                                        next_wb_override = None;
                                        tone_changed = true;
                                    }
                                } else if next_wb_override
                                    .is_none_or(|cur| (cur - parsed).abs() > 0.5)
                                {
                                    next_wb_override = Some(parsed);
                                    tone_changed = true;
                                }
                            }
                        }
                        ToneInputField::Exposure => {
                            if (ev_edit - parsed).abs() > 1e-4 {
                                ev_edit = parsed;
                                tone_changed = true;
                            }
                        }
                        ToneInputField::Contrast => {
                            if (tone_edit.contrast - parsed).abs() > 1e-4 {
                                tone_edit.contrast = parsed;
                                tone_changed = true;
                            }
                        }
                        ToneInputField::Highlights => {
                            if (tone_edit.highlights - parsed).abs() > 1e-4 {
                                tone_edit.highlights = parsed;
                                tone_changed = true;
                            }
                        }
                        ToneInputField::Shadows => {
                            if (tone_edit.shadows - parsed).abs() > 1e-4 {
                                tone_edit.shadows = parsed;
                                tone_changed = true;
                            }
                        }
                        ToneInputField::Whites => {
                            if (tone_edit.whites - parsed).abs() > 1e-4 {
                                tone_edit.whites = parsed;
                                tone_changed = true;
                            }
                        }
                        ToneInputField::Blacks => {
                            if (tone_edit.blacks - parsed).abs() > 1e-4 {
                                tone_edit.blacks = parsed;
                                tone_changed = true;
                            }
                        }
                    }
                }
            }
        }

        if wet_lens_edit != self.wet_lens {
            self.wet_lens = wet_lens_edit;
        }

        if tone_changed && (raw_active || reset_all_tone) {
            self.raw_exposure_ev = ev_edit;
            self.raw_tone = tone_edit;
            if let Some(ref p) = current_path {
                match next_wb_override {
                    Some(k) => {
                        self.raw_wb_temp_by_path.insert(p.clone(), k);
                    }
                    None => {
                        self.raw_wb_temp_by_path.remove(p);
                    }
                }
            }
            if raw_active {
                self.request_redevelop_raw();
            }
        }

        if export_clicked {
            self.start_export_dialog(ui.ctx(), &export_src_path, export_black_level);
        }
    }

    fn render_viewport(&mut self, ui: &mut egui::Ui) {
        let viewport_rect = ui.available_rect_before_wrap();

        if self.files.is_empty() {
            ui.centered_and_justified(|ui| {
                ui.vertical_centered(|ui| {
                    ui.add_space((viewport_rect.height() * 0.35).max(20.0));
                    ui.heading("rawpicker - RAW Focus Culling");
                    ui.add_space(8.0);
                    ui.weak("Open any RAW (.NEF / .ARW / .CR2 / .CR3 / .ORF) file to load its folder, or pass a path as CLI argument 1.");
                    ui.add_space(12.0);
                    if ui.button("Open RAW File...").clicked() {
                        self.open_folder_dialog();
                    }
                });
            });
            return;
        }

        let response = ui.allocate_rect(viewport_rect, egui::Sense::click_and_drag());

        let Some(photo) = self.current_photo() else {
            let painter = ui.painter_at(viewport_rect);
            let thumb_tex = self
                .selected_idx
                .and_then(|idx| self.thumbs.get(idx))
                .and_then(|t| t.as_ref());
            if let Some(err) = self.status_error.as_ref().filter(|_| !self.loading_preview) {
                painter.text(
                    viewport_rect.center(),
                    egui::Align2::CENTER_CENTER,
                    err,
                    egui::FontId::proportional(15.0),
                    egui::Color32::from_rgb(255, 110, 90),
                );
            } else if let Some(thumb) = thumb_tex {
                let [tw, th] = thumb.size();
                let tw = tw.max(1) as f32;
                let th = th.max(1) as f32;
                let scale = (viewport_rect.width() / tw).min(viewport_rect.height() / th);
                let draw_size = egui::vec2(tw * scale, th * scale);
                let thumb_rect = egui::Rect::from_center_size(viewport_rect.center(), draw_size);
                painter.image(
                    thumb.id(),
                    thumb_rect,
                    egui::Rect::from_min_max(egui::pos2(0.0, 0.0), egui::pos2(1.0, 1.0)),
                    egui::Color32::WHITE,
                );
                if self.loading_preview {
                    let msg = if self.display_source == DisplaySource::GpuRaw {
                        "Developing 14-bit RAW on GPU..."
                    } else {
                        "Decoding embedded JPEG preview..."
                    };
                    draw_text_pill(
                        &painter,
                        egui::pos2(viewport_rect.left() + 14.0, viewport_rect.bottom() - 10.0),
                        egui::Align2::LEFT_BOTTOM,
                        msg,
                        egui::Color32::from_rgba_unmultiplied(15, 15, 18, 190),
                        egui::Color32::from_gray(200),
                        egui::Stroke::NONE,
                    );
                }
            } else if self.loading_preview {
                let msg = if self.display_source == DisplaySource::GpuRaw {
                    "Decoding & developing 14-bit RAW on GPU..."
                } else {
                    "Decoding embedded JPEG preview..."
                };
                painter.text(
                    viewport_rect.center(),
                    egui::Align2::CENTER_CENTER,
                    msg,
                    egui::FontId::proportional(16.0),
                    egui::Color32::from_gray(200),
                );
            }
            return;
        };

        let ppp = ui.ctx().pixels_per_point();
        let ow = photo.oriented_w.max(1) as f32;
        let oh = photo.oriented_h.max(1) as f32;
        let fit_zoom_phys = ((viewport_rect.width() * ppp) / ow)
            .min((viewport_rect.height() * ppp) / oh)
            .max(0.0001);
        self.last_fit_zoom_phys = Some(fit_zoom_phys);

        // Handle double-click toggle Fit <-> 100% AF
        if response.double_clicked() {
            self.toggle_fit_or_100_af();
        }

        // Handle continuous wheel and pinch zoom around cursor
        if response.hovered() {
            let (raw_scroll_y, zoom_delta) =
                ui.input(|i| (i.raw_scroll_delta.y, i.zoom_delta()));
            let zoom_input = if (zoom_delta - 1.0).abs() > 1e-4 {
                Some((0.0_f32, zoom_delta))
            } else if raw_scroll_y.abs() > 0.001 {
                Some((raw_scroll_y, 1.0_f32))
            } else {
                None
            };
            if let Some((scroll_y, pinch)) = zoom_input {
                let prev_zoom_phys = if self.viewport.fit_mode {
                    fit_zoom_phys
                } else {
                    self.viewport.zoom_phys
                };
                let new_zoom_phys =
                    viewer::zoom::apply_continuous_zoom(prev_zoom_phys, scroll_y, pinch);
                let zooming_in = pinch > 1.0 + 1e-4 || (pinch == 1.0 && scroll_y > 0.0);
                let zooming_out = pinch < 1.0 - 1e-4 || (pinch == 1.0 && scroll_y < 0.0);
                let valid_change = (zooming_in && new_zoom_phys > prev_zoom_phys + 1e-5)
                    || (zooming_out && new_zoom_phys < prev_zoom_phys - 1e-5);
                if valid_change {
                    if let Some(hover_pos) = ui.input(|i| i.pointer.hover_pos()) {
                        let prev_zoom_points = viewer::zoom::phys_to_points(prev_zoom_phys, ppp);
                        let prev_center = if self.viewport.fit_mode {
                            egui::pos2(0.5, 0.5)
                        } else {
                            self.viewport.pan_center_norm
                        };
                        let prev_rect = compute_image_screen_rect(
                            viewport_rect,
                            ow,
                            oh,
                            prev_zoom_points,
                            prev_center,
                            ppp,
                        );
                        let u = (hover_pos.x - prev_rect.left()) / prev_rect.width().max(1.0);
                        let v = (hover_pos.y - prev_rect.top()) / prev_rect.height().max(1.0);

                        let new_zoom_points = viewer::zoom::phys_to_points(new_zoom_phys, ppp);
                        let new_w = ow * new_zoom_points;
                        let new_h = oh * new_zoom_points;
                        let new_tl_x = hover_pos.x - u * new_w;
                        let new_tl_y = hover_pos.y - v * new_h;
                        let new_cx =
                            ((viewport_rect.center().x - new_tl_x) / new_w).clamp(-0.1, 1.1);
                        let new_cy =
                            ((viewport_rect.center().y - new_tl_y) / new_h).clamp(-0.1, 1.1);

                        self.viewport.fit_mode = false;
                        self.viewport.zoom_phys = new_zoom_phys;
                        self.viewport.pan_center_norm = egui::pos2(new_cx, new_cy);
                    } else {
                        if self.viewport.fit_mode {
                            self.viewport.pan_center_norm = egui::pos2(0.5, 0.5);
                        }
                        self.viewport.fit_mode = false;
                        self.viewport.zoom_phys = new_zoom_phys;
                    }
                }
            }
        }

        // Handle left-click drag pan
        if response.dragged_by(egui::PointerButton::Primary) {
            if self.viewport.fit_mode {
                self.viewport.fit_mode = false;
                self.viewport.zoom_phys = fit_zoom_phys;
                self.viewport.pan_center_norm = egui::pos2(0.5, 0.5);
            }
            let delta = response.drag_delta();
            let zoom_points = viewer::zoom::phys_to_points(self.viewport.zoom_phys, ppp);
            let cur_w = (ow * zoom_points).max(1.0);
            let cur_h = (oh * zoom_points).max(1.0);
            self.viewport.pan_center_norm.x =
                (self.viewport.pan_center_norm.x - delta.x / cur_w).clamp(-0.1, 1.1);
            self.viewport.pan_center_norm.y =
                (self.viewport.pan_center_norm.y - delta.y / cur_h).clamp(-0.1, 1.1);
        }

        // Re-borrow current photo for painting
        let Some(photo) = self.current_photo() else {
            return;
        };

        let eff_zoom_phys = if self.viewport.fit_mode {
            fit_zoom_phys
        } else {
            self.viewport.zoom_phys
        };
        let eff_zoom_points = viewer::zoom::phys_to_points(eff_zoom_phys, ppp);
        let eff_center = if self.viewport.fit_mode {
            egui::pos2(0.5, 0.5)
        } else {
            self.viewport.pan_center_norm
        };
        let img_rect =
            compute_image_screen_rect(viewport_rect, ow, oh, eff_zoom_points, eff_center, ppp);

        let desired_level =
            viewer::pyramid::choose_level(eff_zoom_phys, viewer::pyramid::MAX_PYRAMID_LEVEL);
        let photo_path = photo.path.clone();
        let photo_ow = photo.oriented_w.max(1);
        let photo_oh = photo.oriented_h.max(1);
        let desired_dcp_override =
            self.current_dcp_override_for_model(photo.exif.camera_model.as_deref());
        let desired_color_mode = self.effective_color_mode();

        let (
            display_tex_id,
            active_reduced_res,
            active_preview_matches_source,
            missing_level_to_request,
        ) = match self.display_source {
            DisplaySource::EmbeddedJpeg => {
                if let Some(ref jp) = photo.jpeg_preview {
                    let missing = if jp.color_space == self.display_color_space
                        && desired_level >= jp.pyramid.min_gpu_level
                        && jp.pyramid.levels[desired_level].is_none()
                    {
                        Some((DisplaySource::EmbeddedJpeg, desired_level))
                    } else {
                        None
                    };
                    (
                        jp.pyramid.best_texture_for_level(desired_level),
                        jp.reduced_resolution,
                        jp.color_space == self.display_color_space,
                        missing,
                    )
                } else if let Some(ref rp) = photo.raw_preview {
                    (
                        rp.pyramid.best_texture_for_level(desired_level),
                        rp.reduced_resolution,
                        false,
                        None,
                    )
                } else {
                    (None, false, false, None)
                }
            }
            DisplaySource::GpuRaw => {
                if let Some(ref rp) = photo.raw_preview {
                    let desired_wb_temp = self.wb_temp_kelvin_for_path(&photo_path);
                    let rp_matches = (rp.exposure_ev - self.raw_exposure_ev).abs() <= 1e-4
                        && tone_bits(rp.tone) == tone_bits(self.raw_tone)
                        && opt_f32_bits(rp.wb_temp_kelvin) == opt_f32_bits(desired_wb_temp)
                        && rp.color_space == self.display_color_space
                        && rp.show_clip == self.raw_show_clip
                        && rp.requested_color_mode == desired_color_mode
                        && rp.dcp_override == desired_dcp_override
                        && rp.black_level_fix_enabled == self.black_level_fix_enabled;
                    let missing = if rp_matches
                        && desired_level >= rp.pyramid.min_gpu_level
                        && rp.pyramid.levels[desired_level].is_none()
                    {
                        Some((DisplaySource::GpuRaw, desired_level))
                    } else {
                        None
                    };
                    (
                        rp.pyramid.best_texture_for_level(desired_level),
                        rp.reduced_resolution,
                        rp_matches,
                        missing,
                    )
                } else if let Some(ref jp) = photo.jpeg_preview {
                    (
                        jp.pyramid.best_texture_for_level(desired_level),
                        jp.reduced_resolution,
                        false,
                        None,
                    )
                } else {
                    (None, false, false, None)
                }
            }
        };

        let desired_wb_temp = self.wb_temp_kelvin_for_path(&photo_path);

        if let Some((src, req_min_level)) = missing_level_to_request {
            let req_key = (self.active_job_id, photo_path.clone(), src, req_min_level);
            if self.level_req_key.as_ref() != Some(&req_key) {
                self.level_req_key = Some(req_key);
                let _ = self.req_tx.send(WorkerCmd::RequestPyramidLevels {
                    job_id: self.active_job_id,
                    path: photo_path.clone(),
                    display_source: src,
                    min_level: req_min_level,
                    exposure_ev: self.raw_exposure_ev,
                    tone: self.raw_tone,
                    wb_temp_kelvin: desired_wb_temp,
                    dst_color_space: self.display_color_space,
                    show_clip: self.raw_show_clip,
                    color_mode: desired_color_mode,
                    dcp_choices: self.dcp_choice_by_model.clone(),
                    black_level_fix_enabled: self.black_level_fix_enabled,
                });
            }
        }

        let mut draw_tex_and_rect: Option<(egui::TextureId, egui::Rect)> =
            display_tex_id.map(|id| (id, img_rect));

        if active_preview_matches_source && viewer::pyramid::needs_exact_scale(eff_zoom_phys) {
            let (target_w, target_h) =
                viewer::pyramid::exact_target_dims(photo_ow, photo_oh, eff_zoom_phys);
            if target_w <= self.max_texture_side && target_h <= self.max_texture_side {
                let exact_key = match self.display_source {
                    DisplaySource::EmbeddedJpeg => ExactScaleKey {
                        path: photo_path,
                        display_source: DisplaySource::EmbeddedJpeg,
                        target_w,
                        target_h,
                        color_space: self.display_color_space,
                        exposure_ev_bits: 0,
                        tone_bits: tone_bits(ToneAdjustments::default()),
                        wb_temp_kelvin_bits: None,
                        show_clip: false,
                        color_mode: DevelopColorMode::Linear,
                        dcp_override: None,
                        black_level_fix_enabled: false,
                    },
                    DisplaySource::GpuRaw => ExactScaleKey {
                        path: photo_path,
                        display_source: DisplaySource::GpuRaw,
                        target_w,
                        target_h,
                        color_space: self.display_color_space,
                        exposure_ev_bits: self.raw_exposure_ev.to_bits(),
                        tone_bits: tone_bits(self.raw_tone),
                        wb_temp_kelvin_bits: opt_f32_bits(desired_wb_temp),
                        show_clip: self.raw_show_clip,
                        color_mode: desired_color_mode,
                        dcp_override: desired_dcp_override,
                        black_level_fix_enabled: self.black_level_fix_enabled,
                    },
                };

                if self.exact_state.active_key.as_ref() != Some(&exact_key) {
                    self.exact_state.active_key = Some(exact_key.clone());
                    self.exact_state.requested_key = None;
                    self.exact_state.last_changed_at = Instant::now();
                    self.exact_state.cached = None;
                }

                if let Some(ref cached) = self.exact_state.cached {
                    if cached.key == exact_key {
                        let exact_rect = egui::Rect::from_min_size(
                            img_rect.min,
                            egui::vec2(
                                cached.size[0] as f32 / ppp,
                                cached.size[1] as f32 / ppp,
                            ),
                        );
                        draw_tex_and_rect = Some((cached.tex.id(), exact_rect));
                    }
                } else {
                    let delay = Duration::from_millis(150);
                    let elapsed = self.exact_state.last_changed_at.elapsed();
                    if elapsed >= delay {
                        if self.exact_state.requested_key.as_ref() != Some(&exact_key) {
                            self.exact_state.requested_key = Some(exact_key.clone());
                            let _ = self.req_tx.send(WorkerCmd::BuildExactScale {
                                job_id: self.active_job_id,
                                key: exact_key,
                                source_level: desired_level,
                                dcp_choices: self.dcp_choice_by_model.clone(),
                            });
                        }
                    } else {
                        ui.ctx().request_repaint_after(delay.saturating_sub(elapsed));
                    }
                }
            } else {
                self.exact_state.active_key = None;
                self.exact_state.requested_key = None;
                self.exact_state.cached = None;
            }
        } else {
            self.exact_state.active_key = None;
            self.exact_state.requested_key = None;
            self.exact_state.cached = None;
        }

        let Some(photo) = self.current_photo() else {
            return;
        };

        let painter = ui.painter_at(viewport_rect);
        if let Some((tex_id, draw_rect)) = draw_tex_and_rect {
            painter.image(
                tex_id,
                draw_rect,
                egui::Rect::from_min_max(egui::pos2(0.0, 0.0), egui::pos2(1.0, 1.0)),
                egui::Color32::WHITE,
            );
        }

        // Focus heatmap overlay
        if self.show_heatmap {
            if let Some(ref metrics) = photo.analysis {
                draw_heatmap_overlay(&painter, photo, metrics, img_rect, self.heatmap_opacity);
            }
        }

        // AF box overlay (or MF badge)
        if photo.exif.focus_mode == FocusMode::Manual {
            draw_mf_badge(&painter, viewport_rect);
        } else if self.show_af_box && !photo.exif.af_regions.is_empty() {
            draw_af_overlays(&painter, viewport_rect, img_rect, photo);
        }

        // Mutually exclusive top-left viewport HUD pill (DESIGN.md §5.6 & §5.7)
        let mut clear_raw_clip = false;
        if self.display_source == DisplaySource::GpuRaw && self.raw_show_clip {
            let pill_pos = egui::pos2(viewport_rect.left() + 14.0, viewport_rect.top() + 14.0);
            let pill_rect = egui::Rect::from_min_size(pill_pos, egui::vec2(174.0, 28.0));
            painter.rect(
                pill_rect,
                egui::CornerRadius::same(6),
                ui::theme::BADGE_SCRIM,
                egui::Stroke::new(1.0, ui::theme::OUTLINE_VARIANT),
                egui::StrokeKind::Inside,
            );
            painter.circle_filled(
                egui::pos2(pill_rect.left() + 12.0, pill_rect.center().y),
                3.0,
                ui::theme::DANGER_RED,
            );
            painter.circle_filled(
                egui::pos2(pill_rect.left() + 20.0, pill_rect.center().y),
                3.0,
                ui::theme::CANON_BLUE,
            );
            painter.text(
                egui::pos2(pill_rect.left() + 30.0, pill_rect.center().y),
                egui::Align2::LEFT_CENTER,
                "RAW Clip ON  [C]",
                ui::theme::font_mono(11.0),
                ui::theme::ON_SURFACE,
            );
            let close_r = egui::Rect::from_center_size(
                egui::pos2(pill_rect.right() - 14.0, pill_rect.center().y),
                egui::vec2(16.0, 16.0),
            );
            let close_resp = ui.interact(
                close_r,
                ui.id().with("raw_clip_hud_close"),
                egui::Sense::click(),
            );
            ui::icons::paint_icon(
                &painter,
                close_r.shrink(2.0),
                ui::icons::Icon::Close,
                if close_resp.hovered() {
                    ui::theme::ON_SURFACE
                } else {
                    ui::theme::OUTLINE
                },
            );
            if close_resp.clicked() {
                clear_raw_clip = true;
            }
        } else if !self.viewport.fit_mode {
            let pct = (self.viewport.zoom_phys * 100.0).round() as u32;
            let hud_text = if pct >= 195 {
                format!("{pct}% \u{B7} Pan Active \u{B7} Double-click to Fit")
            } else {
                format!("{pct}% \u{B7} 1:1 Pixel Peep \u{B7} Double-click to Fit")
            };
            draw_text_pill(
                &painter,
                egui::pos2(viewport_rect.left() + 14.0, viewport_rect.top() + 14.0),
                egui::Align2::LEFT_TOP,
                &hud_text,
                ui::theme::BADGE_SCRIM,
                ui::theme::ON_SURFACE,
                egui::Stroke::new(1.0, ui::theme::OUTLINE_VARIANT),
            );
        }

        // Bottom-center Heatmap Opacity + Low->Peak 6-stop legend HUD pill (Section C)
        let mut heatmap_opacity_edit = self.heatmap_opacity;
        if self.show_heatmap {
            let hud_w = 406.0_f32.min(viewport_rect.width() - 24.0);
            let hud_h = 34.0;
            let hud_rect = egui::Rect::from_center_size(
                egui::pos2(viewport_rect.center().x, viewport_rect.bottom() - 26.0),
                egui::vec2(hud_w, hud_h),
            );
            painter.rect(
                hud_rect,
                egui::CornerRadius::same(8),
                ui::theme::BADGE_SCRIM,
                egui::Stroke::new(1.0, ui::theme::OUTLINE_VARIANT),
                egui::StrokeKind::Inside,
            );
            ui.allocate_new_ui(
                egui::UiBuilder::new().max_rect(hud_rect.shrink2(egui::vec2(12.0, 4.0))),
                |ui| {
                    ui.horizontal_centered(|ui| {
                        ui.spacing_mut().item_spacing.x = 6.0;
                        ui.label(
                            egui::RichText::new("Heatmap Opacity")
                                .font(ui::theme::font_inter_medium(11.0))
                                .color(ui::theme::ON_SURFACE_VARIANT),
                        );
                        ui.allocate_ui(egui::vec2(86.0, 20.0), |ui| {
                            ui::widgets::studio_slider(
                                ui,
                                &mut heatmap_opacity_edit,
                                0.05..=1.0,
                                DEFAULT_HEATMAP_OPACITY,
                                0.05,
                                true,
                                "Heatmap Opacity",
                            );
                        });
                        ui.label(
                            egui::RichText::new(format!("{heatmap_opacity_edit:.2}"))
                                .font(ui::theme::font_mono(11.0))
                                .color(ui::theme::PRIMARY),
                        );
                        let (div_r, _) =
                            ui.allocate_exact_size(egui::vec2(1.0, 14.0), egui::Sense::hover());
                        ui.painter().rect_filled(
                            div_r,
                            egui::CornerRadius::ZERO,
                            ui::theme::OUTLINE_VARIANT,
                        );
                        ui.label(
                            egui::RichText::new("Low")
                                .font(ui::theme::font_mono(10.0))
                                .color(ui::theme::OUTLINE),
                        );
                        let (strip_r, _) =
                            ui.allocate_exact_size(egui::vec2(72.0, 8.0), egui::Sense::hover());
                        let tiers = [
                            ui::theme::SHARP_OOF,
                            ui::theme::SHARP_DIFF_SOFT,
                            ui::theme::SHARP_SOFT,
                            ui::theme::SHARP_ACCEPTABLE,
                            ui::theme::SHARP_OPTIMAL,
                            ui::theme::SHARP_PEAK,
                        ];
                        let seg_w = strip_r.width() / tiers.len() as f32;
                        for (idx, col) in tiers.iter().enumerate() {
                            let sr = egui::Rect::from_min_size(
                                egui::pos2(strip_r.left() + idx as f32 * seg_w, strip_r.top()),
                                egui::vec2(seg_w, strip_r.height()),
                            );
                            let cr = if idx == 0 {
                                egui::CornerRadius { nw: 2, sw: 2, ne: 0, se: 0 }
                            } else if idx + 1 == tiers.len() {
                                egui::CornerRadius { nw: 0, sw: 0, ne: 2, se: 2 }
                            } else {
                                egui::CornerRadius::ZERO
                            };
                            ui.painter().rect_filled(sr, cr, *col);
                        }
                        ui.label(
                            egui::RichText::new("Peak")
                                .font(ui::theme::font_mono(10.0))
                                .color(ui::theme::OUTLINE),
                        );
                    });
                },
            );
        }

        // Developing status indicator while Stage 2 GPU RAW preview is pending
        if self.display_source == DisplaySource::GpuRaw
            && photo.raw_preview.is_none()
            && photo.analysis_error.is_none()
            && !photo.analysis.as_ref().is_some_and(|a| !a.used_gpu)
        {
            draw_text_pill(
                &painter,
                egui::pos2(viewport_rect.left() + 14.0, viewport_rect.bottom() - 10.0),
                egui::Align2::LEFT_BOTTOM,
                "Developing 14-bit RAW on GPU...",
                ui::theme::BADGE_SCRIM,
                ui::theme::ON_SURFACE_VARIANT,
                egui::Stroke::new(1.0, ui::theme::OUTLINE_VARIANT),
            );
        }

        let mark = self.mark_for_path(&photo.path);
        match mark {
            TriageMark::Picked => {
                draw_text_pill(
                    &painter,
                    egui::pos2(viewport_rect.right() - 12.0, viewport_rect.top() + 12.0),
                    egui::Align2::RIGHT_TOP,
                    "PICKED",
                    PICK_BG,
                    PICK_FG,
                    egui::Stroke::new(1.5, PICK_FG),
                );
            }
            TriageMark::Rejected => {
                draw_text_pill(
                    &painter,
                    egui::pos2(viewport_rect.right() - 12.0, viewport_rect.top() + 12.0),
                    egui::Align2::RIGHT_TOP,
                    "REJECTED",
                    REJECT_BG,
                    REJECT_FG,
                    egui::Stroke::new(1.5, REJECT_FG),
                );
            }
            TriageMark::Unmarked => {}
        }

        if active_reduced_res {
            let y_off = if mark != TriageMark::Unmarked { 38.0 } else { 10.0 };
            draw_text_pill(
                &painter,
                egui::pos2(viewport_rect.right() - 10.0, viewport_rect.top() + y_off),
                egui::Align2::RIGHT_TOP,
                "reduced resolution",
                egui::Color32::from_rgba_unmultiplied(45, 32, 10, 200),
                egui::Color32::from_rgb(245, 185, 70),
                egui::Stroke::new(1.0_f32, egui::Color32::from_rgb(245, 185, 70)),
            );
        }

        // Zoom percentage badge in bottom-right of viewport
        let zoom_text = if self.viewport.fit_mode {
            viewer::zoom::fit_label(eff_zoom_phys)
        } else {
            viewer::zoom::label(eff_zoom_phys)
        };
        draw_text_pill(
            &painter,
            egui::pos2(viewport_rect.right() - 10.0, viewport_rect.bottom() - 10.0),
            egui::Align2::RIGHT_BOTTOM,
            &zoom_text,
            ui::theme::BADGE_SCRIM,
            ui::theme::ON_SURFACE_VARIANT,
            egui::Stroke::new(1.0, ui::theme::OUTLINE_VARIANT),
        );

        self.heatmap_opacity = heatmap_opacity_edit;
        if clear_raw_clip {
            self.raw_show_clip = false;
            self.request_redevelop_raw();
        }
    }
}

const EXPORT_FIXED_NEF_BUTTON_LABEL: &str = "\u{2193} Export Fixed NEF";

fn should_show_bl_fix_card(
    lossless_nef_writer: bool,
    black_level_fix_enabled: bool,
    black_level_fix: Option<&BlackLevelFixResult>,
) -> bool {
    lossless_nef_writer
        && black_level_fix_enabled
        && black_level_fix.is_some_and(|bl| bl.applied)
}

fn render_export_fixed_nef_button(ui: &mut egui::Ui, enabled: bool) -> egui::Response {
    let btn_width = ui.available_width();
    ui.with_layout(
        egui::Layout::top_down_justified(egui::Align::Center),
        |ui| {
            let btn = egui::Button::new(
                egui::RichText::new(EXPORT_FIXED_NEF_BUTTON_LABEL)
                    .font(ui::theme::font_inter_semibold(12.0))
                    .color(ui::theme::AMBER_DARK_BG),
            )
            .fill(ui::theme::AMBER)
            .stroke(egui::Stroke::new(1.0_f32, ui::theme::AMBER))
            .corner_radius(egui::CornerRadius::same(6))
            .min_size(egui::vec2(btn_width, 30.0));
            ui.add_enabled(enabled, btn)
        },
    )
    .inner
}

fn render_black_level_fix_status(ui: &mut egui::Ui, m: &AnalysisMetrics) {
    if !m.black_level_fix_enabled {
        ui.colored_label(egui::Color32::from_gray(145), "Black level fix: off");
    } else if let Some(ref bl) = m.black_level_fix {
        if bl.applied {
            let text = format!(
                "Black level fix: applied ({} px, thresholds {:?})",
                bl.pixels_fixed, bl.thresholds
            );
            let resp = ui.colored_label(egui::Color32::from_rgb(245, 175, 45), text);
            if let Some(ms) = m.black_level_fix_ms {
                resp.on_hover_text(format!("Elapsed: {ms:.2} ms"));
            }
        } else {
            let resp = ui.colored_label(
                egui::Color32::from_gray(145),
                "Black level fix: not needed",
            );
            if let Some(ms) = m.black_level_fix_ms {
                resp.on_hover_text(format!("Checked in {ms:.2} ms"));
            }
        }
    } else {
        ui.colored_label(
            egui::Color32::from_gray(145),
            "Black level fix: not needed",
        );
    }
}

fn draw_pill(ui: &mut egui::Ui, text: &str, bg: egui::Color32, fg: egui::Color32) {
    draw_pill_tooltip(ui, text, bg, fg, None);
}

fn draw_pill_tooltip(
    ui: &mut egui::Ui,
    text: &str,
    bg: egui::Color32,
    fg: egui::Color32,
    tooltip: Option<&str>,
) {
    let resp = egui::Frame::new()
        .fill(bg)
        .stroke(egui::Stroke::new(1.0, fg.gamma_multiply(0.6)))
        .corner_radius(egui::CornerRadius::same(4))
        .inner_margin(egui::Margin::symmetric(6, 2))
        .show(ui, |ui| {
            ui.colored_label(fg, text);
        })
        .response;
    if let Some(tip) = tooltip {
        resp.on_hover_text(tip);
    }
}

fn draw_text_pill(
    painter: &egui::Painter,
    pos: egui::Pos2,
    anchor: egui::Align2,
    text: &str,
    bg: egui::Color32,
    fg: egui::Color32,
    border: egui::Stroke,
) {
    let font = egui::FontId::proportional(12.5);
    let galley = painter.layout_no_wrap(text.to_string(), font, fg);
    let text_rect = anchor.anchor_size(pos, galley.size());
    let pill_rect = text_rect.expand2(egui::vec2(7.0, 3.0));
    painter.rect_filled(pill_rect, egui::CornerRadius::same(4), bg);
    if border.width > 0.0 {
        painter.rect_stroke(
            pill_rect,
            egui::CornerRadius::same(4),
            border,
            egui::StrokeKind::Inside,
        );
    }
    painter.galley(text_rect.min, galley, fg);
}

fn draw_mf_badge(painter: &egui::Painter, viewport_rect: egui::Rect) {
    let amber = egui::Color32::from_rgb(250, 180, 45);
    let bg = egui::Color32::from_rgba_unmultiplied(40, 26, 6, 225);
    draw_text_pill(
        painter,
        viewport_rect.min + egui::vec2(14.0, 14.0),
        egui::Align2::LEFT_TOP,
        "MF - MANUAL FOCUS (No AF Box)",
        bg,
        amber,
        egui::Stroke::new(1.5, amber),
    );
}

fn focus_result_color(result: FocusResult) -> egui::Color32 {
    match result {
        FocusResult::Focus => egui::Color32::from_rgb(0, 230, 140),
        FocusResult::OutOfFocus => egui::Color32::from_rgb(255, 95, 60),
        FocusResult::NotRecorded | FocusResult::Unknown(_) => egui::Color32::from_rgb(255, 220, 60),
    }
}

fn draw_corner_brackets(
    painter: &egui::Painter,
    rect: egui::Rect,
    color: egui::Color32,
    width: f32,
    arm_frac: f32,
) {
    let arm_x = (rect.width() * arm_frac).clamp(4.0, 22.0);
    let arm_y = (rect.height() * arm_frac).clamp(4.0, 22.0);
    let stroke = egui::Stroke::new(width, color);

    let tl = rect.left_top();
    let tr = rect.right_top();
    let bl = rect.left_bottom();
    let br = rect.right_bottom();

    painter.line_segment([tl, tl + egui::vec2(arm_x, 0.0)], stroke);
    painter.line_segment([tl, tl + egui::vec2(0.0, arm_y)], stroke);

    painter.line_segment([tr, tr + egui::vec2(-arm_x, 0.0)], stroke);
    painter.line_segment([tr, tr + egui::vec2(0.0, arm_y)], stroke);

    painter.line_segment([bl, bl + egui::vec2(arm_x, 0.0)], stroke);
    painter.line_segment([bl, bl + egui::vec2(0.0, -arm_y)], stroke);

    painter.line_segment([br, br + egui::vec2(-arm_x, 0.0)], stroke);
    painter.line_segment([br, br + egui::vec2(0.0, -arm_y)], stroke);
}

fn draw_dashed_rect(
    painter: &egui::Painter,
    rect: egui::Rect,
    color: egui::Color32,
    width: f32,
) {
    let stroke = egui::Stroke::new(width, color);
    let dash = 7.0_f32;
    let gap = 5.0_f32;
    let edges = [
        (rect.left_top(), rect.right_top()),
        (rect.right_top(), rect.right_bottom()),
        (rect.right_bottom(), rect.left_bottom()),
        (rect.left_bottom(), rect.left_top()),
    ];

    for (a, b) in edges {
        let diff = b - a;
        let len = diff.length();
        if len < 1.0 {
            continue;
        }
        let dir = diff / len;
        let mut t = 0.0;
        while t < len {
            let t_end = (t + dash).min(len);
            painter.line_segment([a + dir * t, a + dir * t_end], stroke);
            t += dash + gap;
        }
    }
}

fn draw_rounded_corner_brackets(
    painter: &egui::Painter,
    rect: egui::Rect,
    color: egui::Color32,
    width: f32,
    arm_frac: f32,
    radius: f32,
) {
    let min_dim = rect.width().min(rect.height());
    let r = radius.min(min_dim * 0.25).max(1.0);
    let arm_x = (rect.width() * arm_frac).clamp(r + 2.0, 22.0).min(rect.width() * 0.45);
    let arm_y = (rect.height() * arm_frac).clamp(r + 2.0, 22.0).min(rect.height() * 0.45);
    let stroke = egui::Stroke::new(width, color);

    let corners = [
        // (arc_center, start_angle, end_angle, horizontal_end, vertical_end)
        (
            rect.left_top() + egui::vec2(r, r),
            std::f32::consts::PI,
            1.5 * std::f32::consts::PI,
            rect.left_top() + egui::vec2(0.0, arm_y),
            rect.left_top() + egui::vec2(arm_x, 0.0),
        ),
        (
            rect.right_top() + egui::vec2(-r, r),
            1.5 * std::f32::consts::PI,
            2.0 * std::f32::consts::PI,
            rect.right_top() + egui::vec2(-arm_x, 0.0),
            rect.right_top() + egui::vec2(0.0, arm_y),
        ),
        (
            rect.right_bottom() + egui::vec2(-r, -r),
            0.0,
            0.5 * std::f32::consts::PI,
            rect.right_bottom() + egui::vec2(0.0, -arm_y),
            rect.right_bottom() + egui::vec2(-arm_x, 0.0),
        ),
        (
            rect.left_bottom() + egui::vec2(r, -r),
            0.5 * std::f32::consts::PI,
            std::f32::consts::PI,
            rect.left_bottom() + egui::vec2(arm_x, 0.0),
            rect.left_bottom() + egui::vec2(0.0, -arm_y),
        ),
    ];

    for (c, a0, a1, p_start, p_end) in corners {
        let mut pts = Vec::with_capacity(8);
        pts.push(p_start);
        for step in 0..=4 {
            let a = a0 + (a1 - a0) * (step as f32 / 4.0);
            pts.push(c + egui::vec2(a.cos() * r, a.sin() * r));
        }
        pts.push(p_end);
        painter.add(egui::Shape::line(pts, stroke));
    }
}

fn draw_crosshair(painter: &egui::Painter, center: egui::Pos2, half: f32, stroke: egui::Stroke) {
    painter.line_segment(
        [center - egui::vec2(half, 0.0), center + egui::vec2(half, 0.0)],
        stroke,
    );
    painter.line_segment(
        [center - egui::vec2(0.0, half), center + egui::vec2(0.0, half)],
        stroke,
    );
}

fn draw_inward_edge_ticks(
    painter: &egui::Painter,
    rect: egui::Rect,
    tick: f32,
    stroke: egui::Stroke,
) {
    let cx = rect.center().x;
    let cy = rect.center().y;
    painter.line_segment(
        [egui::pos2(cx, rect.top()), egui::pos2(cx, rect.top() + tick)],
        stroke,
    );
    painter.line_segment(
        [egui::pos2(cx, rect.bottom()), egui::pos2(cx, rect.bottom() - tick)],
        stroke,
    );
    painter.line_segment(
        [egui::pos2(rect.left(), cy), egui::pos2(rect.left() + tick, cy)],
        stroke,
    );
    painter.line_segment(
        [egui::pos2(rect.right(), cy), egui::pos2(rect.right() - tick, cy)],
        stroke,
    );
}

fn vendor_af_primary_color(exif: &NikonExifSummary) -> egui::Color32 {
    let emerald = egui::Color32::from_rgb(16, 185, 129);
    let nikon_red = egui::Color32::from_rgb(239, 68, 68);
    let canon_blue = ui::theme::CANON_BLUE;
    let olympus_cyan = ui::theme::OLYMPUS_CYAN;
    match exif.vendor {
        Vendor::Sony => emerald,
        Vendor::Nikon => match (&exif.focus_mode, exif.af_area_mode) {
            (
                _,
                Some(
                    AfAreaMode::Tracking3D
                    | AfAreaMode::DynamicPoints3D(_)
                    | AfAreaMode::Dynamic3D
                    | AfAreaMode::DynamicWide3D,
                ),
            ) => {
                if exif.focus_result == FocusResult::Focus {
                    emerald
                } else {
                    nikon_red
                }
            }
            (FocusMode::AfC, _) => nikon_red,
            (FocusMode::AfS, _) => emerald,
            _ => focus_result_color(exif.focus_result),
        },
        Vendor::Canon => match exif.focus_mode {
            FocusMode::AfC => canon_blue,
            FocusMode::AfS => emerald,
            _ => canon_blue,
        },
        Vendor::Olympus => match exif.focus_mode {
            FocusMode::AfC => olympus_cyan,
            FocusMode::AfS => emerald,
            _ => olympus_cyan,
        },
        Vendor::Other => focus_result_color(exif.focus_result),
    }
}

fn draw_vendor_af_box(
    painter: &egui::Painter,
    rect: egui::Rect,
    exif: &NikonExifSummary,
    is_multi_point: bool,
    allow_synthetic_dynamic_assist: bool,
) {
    let min_dim = rect.width().min(rect.height());
    let color = vendor_af_primary_color(exif);

    match exif.vendor {
        Vendor::Sony => {
            let is_tracking = exif.af_tracking.is_some()
                || matches!(exif.af_area_mode, Some(AfAreaMode::Sony(s)) if s.starts_with("Tracking"));
            if is_tracking {
                draw_corner_brackets(painter, rect, color, 2.0, 0.25);
                let inset = (min_dim * 0.14).clamp(3.0, 6.0);
                let inner = rect.shrink(inset);
                if inner.width() > 6.0 && inner.height() > 6.0 {
                    draw_dashed_rect(painter, inner, color, 1.5);
                }
            } else if matches!(exif.af_area_mode, Some(AfAreaMode::Sony("Wide" | "Zone"))) {
                draw_dashed_rect(painter, rect, color.gamma_multiply(0.45), 1.2);
                draw_corner_brackets(painter, rect, color, 2.2, 0.26);
                if exif.focus_mode == FocusMode::AfC {
                    let half = (min_dim * 0.12).clamp(3.0, 7.0);
                    draw_crosshair(painter, rect.center(), half, egui::Stroke::new(1.6, color));
                }
            } else if matches!(
                exif.af_area_mode,
                Some(AfAreaMode::Sony("Expanded Flexible Spot"))
            ) {
                painter.rect_stroke(
                    rect,
                    egui::CornerRadius::ZERO,
                    egui::Stroke::new(2.0, color),
                    egui::StrokeKind::Middle,
                );
                let tick = (min_dim * 0.22).clamp(3.0, 8.0);
                let tick_stroke = egui::Stroke::new(1.5, color);
                let cx = rect.center().x;
                let cy = rect.center().y;
                painter.line_segment([egui::pos2(cx, rect.top()), egui::pos2(cx, rect.top() - tick)], tick_stroke);
                painter.line_segment([egui::pos2(cx, rect.bottom()), egui::pos2(cx, rect.bottom() + tick)], tick_stroke);
                painter.line_segment([egui::pos2(rect.left(), cy), egui::pos2(rect.left() - tick, cy)], tick_stroke);
                painter.line_segment([egui::pos2(rect.right(), cy), egui::pos2(rect.right() + tick, cy)], tick_stroke);
            } else if exif.focus_mode == FocusMode::AfC {
                draw_corner_brackets(painter, rect, color, 2.2, 0.26);
                let half = (min_dim * 0.14).clamp(3.0, 8.0);
                draw_crosshair(painter, rect.center(), half, egui::Stroke::new(1.6, color));
            } else {
                painter.rect_stroke(
                    rect,
                    egui::CornerRadius::ZERO,
                    egui::Stroke::new(2.0, color),
                    egui::StrokeKind::Middle,
                );
            }
        }
        Vendor::Canon => {
            let is_tracking = exif.af_tracking.is_some()
                || matches!(
                    exif.af_area_mode,
                    Some(AfAreaMode::Canon("Face+Tracking"))
                );
            if is_tracking {
                let outer_r = (min_dim * 0.14).clamp(2.0, 5.0);
                draw_rounded_corner_brackets(painter, rect, color, 2.0, 0.26, outer_r);
                let inset = (min_dim * 0.16).clamp(3.0, 7.0);
                let inner = rect.shrink(inset);
                if inner.width() > 6.0 && inner.height() > 6.0 {
                    let inner_r = (inner.width().min(inner.height()) * 0.12).clamp(1.0, 3.0).round() as u8;
                    painter.rect_stroke(
                        inner,
                        egui::CornerRadius::same(inner_r),
                        egui::Stroke::new(1.6, color),
                        egui::StrokeKind::Middle,
                    );
                }
            } else if matches!(exif.af_area_mode, Some(AfAreaMode::Canon("Spot AF"))) {
                painter.rect_stroke(
                    rect,
                    egui::CornerRadius::same(2),
                    egui::Stroke::new(2.0, color),
                    egui::StrokeKind::Middle,
                );
                let dot_r = (min_dim * 0.12).clamp(1.5, 2.5);
                painter.circle_filled(rect.center(), dot_r, color);
            } else if exif.focus_mode == FocusMode::AfC {
                let corner_r = (min_dim * 0.18).clamp(2.0, 6.0).round() as u8;
                painter.rect_stroke(
                    rect,
                    egui::CornerRadius::same(corner_r),
                    egui::Stroke::new(2.0, color),
                    egui::StrokeKind::Middle,
                );
                let tick = (min_dim * 0.16).clamp(2.0, 8.0);
                draw_inward_edge_ticks(painter, rect, tick, egui::Stroke::new(1.8, color));
            } else {
                painter.rect_stroke(
                    rect,
                    egui::CornerRadius::same(2),
                    egui::Stroke::new(2.0, color),
                    egui::StrokeKind::Middle,
                );
            }
        }
        Vendor::Olympus => {
            if exif.af_tracking.is_some() {
                draw_corner_brackets(painter, rect, color, 2.0, 0.26);
                let inset = (min_dim * 0.14).clamp(3.0, 6.0);
                let inner = rect.shrink(inset);
                if inner.width() > 6.0 && inner.height() > 6.0 {
                    painter.rect_stroke(
                        inner,
                        egui::CornerRadius::ZERO,
                        egui::Stroke::new(1.6, color),
                        egui::StrokeKind::Middle,
                    );
                }
            } else if exif.focus_mode == FocusMode::AfC {
                draw_corner_brackets(painter, rect, color, 2.0, 0.26);
                let tick = (min_dim * 0.16).clamp(3.0, 8.0);
                draw_inward_edge_ticks(painter, rect, tick, egui::Stroke::new(1.6, color));
            } else {
                painter.rect_stroke(
                    rect,
                    egui::CornerRadius::ZERO,
                    egui::Stroke::new(2.0, color),
                    egui::StrokeKind::Middle,
                );
            }
        }
        Vendor::Nikon | Vendor::Other => match exif.af_area_mode {
            Some(AfAreaMode::Pinpoint) => {
                painter.rect_stroke(
                    rect,
                    egui::CornerRadius::ZERO,
                    egui::Stroke::new(1.75, color),
                    egui::StrokeKind::Middle,
                );
                let half = (min_dim * 0.24).clamp(4.0, 10.0);
                draw_crosshair(painter, rect.center(), half, egui::Stroke::new(1.5, color));
            }
            Some(
                AfAreaMode::Tracking3D
                | AfAreaMode::DynamicPoints3D(_)
                | AfAreaMode::Dynamic3D
                | AfAreaMode::DynamicWide3D,
            ) => {
                painter.rect_stroke(
                    rect,
                    egui::CornerRadius::ZERO,
                    egui::Stroke::new(2.0, color),
                    egui::StrokeKind::Middle,
                );
                let tick = (min_dim * 0.18).clamp(3.0, 9.0);
                draw_inward_edge_ticks(painter, rect, tick, egui::Stroke::new(1.8, color));
            }
            Some(
                mode @ (AfAreaMode::DynamicS
                | AfAreaMode::DynamicM
                | AfAreaMode::DynamicL
                | AfAreaMode::Dynamic
                | AfAreaMode::DynamicClosestSubject
                | AfAreaMode::GroupDynamic
                | AfAreaMode::DynamicPoints(_)
                | AfAreaMode::DynamicWide
                | AfAreaMode::GroupArea
                | AfAreaMode::GroupAreaHL
                | AfAreaMode::GroupAreaVL),
            ) => {
                painter.rect_stroke(
                    rect,
                    egui::CornerRadius::ZERO,
                    egui::Stroke::new(2.0, color),
                    egui::StrokeKind::Middle,
                );
                if allow_synthetic_dynamic_assist {
                    let sq_sz = (min_dim * 0.22).clamp(4.0, 14.0);
                    let offset_mult = match mode {
                        AfAreaMode::DynamicL => 0.85,
                        _ => 0.72,
                    };
                    let ox = rect.width() * offset_mult;
                    let oy = rect.height() * offset_mult;
                    let center = rect.center();
                    let assist_stroke = egui::Stroke::new(1.25, color.gamma_multiply(0.9));

                    let cardinal = [
                        egui::vec2(0.0, -oy),
                        egui::vec2(ox, 0.0),
                        egui::vec2(0.0, oy),
                        egui::vec2(-ox, 0.0),
                    ];
                    for d in cardinal {
                        let r = egui::Rect::from_center_size(center + d, egui::vec2(sq_sz, sq_sz));
                        painter.rect_stroke(
                            r,
                            egui::CornerRadius::ZERO,
                            assist_stroke,
                            egui::StrokeKind::Middle,
                        );
                    }
                    if matches!(mode, AfAreaMode::DynamicM | AfAreaMode::DynamicL) {
                        let diag = [
                            egui::vec2(-ox * 0.75, -oy * 0.75),
                            egui::vec2(ox * 0.75, -oy * 0.75),
                            egui::vec2(ox * 0.75, oy * 0.75),
                            egui::vec2(-ox * 0.75, oy * 0.75),
                        ];
                        for d in diag {
                            let r = egui::Rect::from_center_size(center + d, egui::vec2(sq_sz, sq_sz));
                            painter.rect_stroke(
                                r,
                                egui::CornerRadius::ZERO,
                                assist_stroke,
                                egui::StrokeKind::Middle,
                            );
                        }
                    }
                }
            }
            Some(
                AfAreaMode::WideS
                | AfAreaMode::WideL
                | AfAreaMode::WideCustom
                | AfAreaMode::WideArea
                | AfAreaMode::ContrastDetectWide,
            ) => {
                draw_corner_brackets(painter, rect, color, 2.2, 0.26);
            }
            Some(
                AfAreaMode::AutoArea
                | AfAreaMode::AutoPoints(_)
                | AfAreaMode::AutoPeople
                | AfAreaMode::AutoAnimal
                | AfAreaMode::Unknown(_),
            )
            | None => {
                draw_dashed_rect(painter, rect, color, 1.5);
                draw_corner_brackets(painter, rect, color, 2.2, 0.22);
            }
            _ => {
                if exif.vendor == Vendor::Nikon && exif.focus_mode == FocusMode::AfC && !is_multi_point {
                    draw_corner_brackets(painter, rect, color, 2.2, 0.26);
                } else {
                    painter.rect_stroke(
                        rect,
                        egui::CornerRadius::ZERO,
                        egui::Stroke::new(2.0, color),
                        egui::StrokeKind::Middle,
                    );
                    if exif.vendor == Vendor::Nikon
                        && (exif.focus_mode == FocusMode::AfS || is_multi_point)
                    {
                        painter.circle_filled(rect.center(), 2.5, color);
                    } else {
                        let inset = (min_dim * 0.08).clamp(2.0, 5.0);
                        let inner = rect.shrink(inset);
                        if inner.width() > 6.0 && inner.height() > 6.0 {
                            draw_corner_brackets(painter, inner, color, 1.75, 0.2);
                        }
                    }
                }
            }
        },
    }
}

fn draw_af_overlays(
    painter: &egui::Painter,
    viewport_rect: egui::Rect,
    img_rect: egui::Rect,
    photo: &CachedPhoto,
) {
    let exif = &photo.exif;
    let caps = caps_for_vendor_model(
        exif.vendor,
        exif.camera_model.as_deref().unwrap_or(""),
    );
    let plan = meta::resolve_af_overlay_plan(exif, &caps);
    if plan.primary.is_empty()
        && plan.selected.is_empty()
        && plan.inactive.is_empty()
        && plan.faces.is_empty()
    {
        return;
    }

    let orig_w = photo.orig_w.max(1) as f32;
    let orig_h = photo.orig_h.max(1) as f32;
    let ow = photo.oriented_w.max(1) as f32;
    let oh = photo.oriented_h.max(1) as f32;

    let to_screen = |region: &AfRegion| -> egui::Rect {
        let norm_rect =
            norm_rect_to_oriented_norm(&region.rect, exif.orientation, orig_w, orig_h, ow, oh);
        norm_rect_to_screen(norm_rect, img_rect)
    };

    let color = vendor_af_primary_color(exif);
    let Some(region) = plan.primary.first() else {
        return;
    };
    let anchor_rect = to_screen(region);
    draw_vendor_af_box(
        painter,
        anchor_rect,
        exif,
        plan.is_multi_point,
        plan.allow_synthetic_dynamic_assist,
    );

    // Single mode label pill anchored above primary AF box
        let mode_text = format_focus_mode(exif);
        let mut label = if caps.has_camera_focus_result {
            let res_text = match exif.focus_result {
                FocusResult::Focus => "Focus",
                FocusResult::OutOfFocus => "OOF",
                FocusResult::NotRecorded => "n/a",
                FocusResult::Unknown(_) => "?",
            };
            if mode_text.is_empty() {
                res_text.to_string()
            } else {
                format!("{mode_text} | {res_text}")
            }
        } else {
            mode_text
        };
        if region.precision == AfPrecision::GridApprox {
            if let Some(pt_label) = region.label.as_deref() {
                if label.is_empty() {
                    label = format!("{pt_label} (\u{2248} approx)");
                } else {
                    label = format!("{label} | {pt_label} (\u{2248} approx)");
                }
            } else if label.is_empty() {
                label = "AF (\u{2248} approx)".to_string();
            } else {
                label = format!("{label} (\u{2248} approx)");
            }
        }

        if !label.is_empty() {
            let place_below = anchor_rect.top() - viewport_rect.top() < 30.0;
            let x = anchor_rect.left().max(viewport_rect.left() + 8.0);
            let (pos, anchor) = if place_below {
                (egui::pos2(x, anchor_rect.bottom() + 8.0), egui::Align2::LEFT_TOP)
            } else {
                (egui::pos2(x, anchor_rect.top() - 8.0), egui::Align2::LEFT_BOTTOM)
            };
            draw_text_pill(
                painter,
                pos,
                anchor,
                &label,
                egui::Color32::from_rgba_unmultiplied(12, 14, 18, 205),
                color,
                egui::Stroke::new(1.0, color.gamma_multiply(0.55)),
            );
        }
}

fn draw_heatmap_overlay(
    painter: &egui::Painter,
    photo: &CachedPhoto,
    metrics: &AnalysisMetrics,
    img_rect: egui::Rect,
    opacity: f32,
) {
    let alpha = (opacity.clamp(0.0, 1.0) * 255.0).round() as u8;
    if alpha == 0 {
        return;
    }

    let (crop_x, crop_y, crop_w, crop_h) = metrics.crop_rect;
    let orig_w = photo.orig_w.max(1) as f32;
    let orig_h = photo.orig_h.max(1) as f32;
    let oriented_w = photo.oriented_w.max(1) as f32;
    let oriented_h = photo.oriented_h.max(1) as f32;
    let sx = orig_w / crop_w.max(1) as f32;
    let sy = orig_h / crop_h.max(1) as f32;

    for cell in &metrics.cells {
        if cell.se_cov > HEATMAP_SE_GATED {
            continue;
        }
        let pct = focus::sharpness_percent_from_ln_r(cell.ln_r as f32);
        let base = ui::theme::sharpness_tier_color(pct);
        let color = egui::Color32::from_rgba_unmultiplied(base.r(), base.g(), base.b(), alpha);

        let rx0 = ((cell.x0 as f32 - crop_x as f32) * sx).clamp(0.0, orig_w);
        let ry0 = ((cell.y0 as f32 - crop_y as f32) * sy).clamp(0.0, orig_h);
        let rx1 = (((cell.x0 + cell.w_px) as f32 - crop_x as f32) * sx).clamp(0.0, orig_w);
        let ry1 = (((cell.y0 + cell.h_px) as f32 - crop_y as f32) * sy).clamp(0.0, orig_h);
        if rx1 <= rx0 || ry1 <= ry0 {
            continue;
        }

        let orig_cell = egui::Rect::from_min_max(egui::pos2(rx0, ry0), egui::pos2(rx1, ry1));
        let oriented_cell = orient_rect(photo.exif.orientation, orig_w, orig_h, orig_cell);
        let norm_rect = egui::Rect::from_min_max(
            egui::pos2(oriented_cell.min.x / oriented_w, oriented_cell.min.y / oriented_h),
            egui::pos2(oriented_cell.max.x / oriented_w, oriented_cell.max.y / oriented_h),
        );
        let screen_rect = norm_rect_to_screen(norm_rect, img_rect);
        painter.rect_filled(screen_rect, egui::CornerRadius::ZERO, color);
        if cell.in_focus {
            painter.rect_stroke(
                screen_rect,
                egui::CornerRadius::ZERO,
                egui::Stroke::new(1.0, ui::theme::PRIMARY),
                egui::StrokeKind::Inside,
            );
        }
    }
}

fn compute_image_screen_rect(
    viewport_rect: egui::Rect,
    oriented_w: f32,
    oriented_h: f32,
    zoom_points: f32,
    center_norm: egui::Pos2,
    ppp: f32,
) -> egui::Rect {
    let size = egui::vec2(oriented_w * zoom_points, oriented_h * zoom_points);
    let raw_min =
        viewport_rect.center() - egui::vec2(center_norm.x * size.x, center_norm.y * size.y);
    let snapped_min = egui::pos2(
        viewer::zoom::snap_rect_min(raw_min.x, ppp),
        viewer::zoom::snap_rect_min(raw_min.y, ppp),
    );
    egui::Rect::from_min_size(snapped_min, size)
}

fn norm_rect_to_screen(norm_rect: egui::Rect, target_rect: egui::Rect) -> egui::Rect {
    let min = egui::pos2(
        target_rect.left() + norm_rect.min.x * target_rect.width(),
        target_rect.top() + norm_rect.min.y * target_rect.height(),
    );
    let max = egui::pos2(
        target_rect.left() + norm_rect.max.x * target_rect.width(),
        target_rect.top() + norm_rect.max.y * target_rect.height(),
    );
    egui::Rect::from_min_max(min, max)
}

fn norm_rect_to_oriented_norm(
    rect: &NormRect,
    orientation: u16,
    orig_w: f32,
    orig_h: f32,
    oriented_w: f32,
    oriented_h: f32,
) -> egui::Rect {
    let (x0, y0, x1, y1) = meta_frame::norm_to_pixels(rect, orig_w, orig_h);
    let cx = (x0 + x1) * 0.5;
    let cy = (y0 + y1) * 0.5;
    let w = (x1 - x0).max(4.0);
    let h = (y1 - y0).max(4.0);
    let orig_rect = egui::Rect::from_center_size(egui::pos2(cx, cy), egui::vec2(w, h));
    let oriented = orient_rect(orientation, orig_w, orig_h, orig_rect);
    egui::Rect::from_min_max(
        egui::pos2(oriented.min.x / oriented_w, oriented.min.y / oriented_h),
        egui::pos2(oriented.max.x / oriented_w, oriented.max.y / oriented_h),
    )
}

fn af_box_rect_norm(photo: &CachedPhoto) -> Option<egui::Rect> {
    if photo.exif.focus_mode == FocusMode::Manual {
        return None;
    }
    let caps = caps_for_vendor_model(
        photo.exif.vendor,
        photo.exif.camera_model.as_deref().unwrap_or(""),
    );
    let anchor = meta::resolve_af_overlay_plan(&photo.exif, &caps).zoom_anchor?;
    let orig_w = photo.orig_w.max(1) as f32;
    let orig_h = photo.orig_h.max(1) as f32;
    let ow = photo.oriented_w.max(1) as f32;
    let oh = photo.oriented_h.max(1) as f32;
    Some(norm_rect_to_oriented_norm(
        &anchor,
        photo.exif.orientation,
        orig_w,
        orig_h,
        ow,
        oh,
    ))
}

fn af_box_center_norm(photo: &CachedPhoto) -> Option<egui::Pos2> {
    af_box_rect_norm(photo).map(|r| r.center())
}

fn format_focus_mode(exif: &NikonExifSummary) -> String {
    let base = match &exif.focus_mode {
        FocusMode::AfS => Some("AF-S"),
        FocusMode::AfC => Some("AF-C"),
        FocusMode::Manual => Some("MF"),
        FocusMode::Unknown(s) if s.trim().is_empty() => None,
        FocusMode::Unknown(s) => Some(s.trim()),
    };
    let area = exif.af_area_mode.map(|a| a.short_label());
    let mut out = match (base, area) {
        (Some(b), Some(a)) => format!("{b} | {a}"),
        (Some(b), None) => b.to_string(),
        (None, Some(a)) => a,
        (None, None) => String::new(),
    };
    if let Some(trk) = exif.af_tracking {
        if out.is_empty() {
            out = trk.to_string();
        } else {
            out.push_str(" \u{00b7} ");
            out.push_str(trk);
        }
    }
    out
}

fn format_exif_line(exif: &NikonExifSummary) -> String {
    let mut parts = Vec::with_capacity(3);
    if let Some(f) = exif.f_number {
        parts.push(format!("f/{f:.1}"));
    }
    if let Some((num, den)) = exif.exposure_time {
        if den > 0 {
            if num == 1 && den > 1 {
                parts.push(format!("1/{den}s"));
            } else if num < den && num > 0 {
                let recip = (den as f64 / num as f64).round() as u32;
                parts.push(format!("1/{recip}s"));
            } else {
                let secs = num as f64 / den as f64;
                parts.push(format!("{secs:.1}s"));
            }
        }
    }
    if let Some(iso) = exif.iso {
        parts.push(format!("ISO {iso}"));
    }
    if parts.is_empty() {
        "EXIF unavailable".to_string()
    } else {
        parts.join(" \u{00b7} ")
    }
}

fn fit_rect_in_box(img_size: egui::Vec2, box_rect: egui::Rect) -> egui::Rect {
    let iw = img_size.x.max(1.0);
    let ih = img_size.y.max(1.0);
    let scale = (box_rect.width() / iw).min(box_rect.height() / ih);
    let size = egui::vec2(iw * scale, ih * scale);
    egui::Rect::from_center_size(box_rect.center(), size)
}

fn truncate_label(s: &str, max_chars: usize) -> String {
    let count = s.chars().count();
    if count <= max_chars || max_chars <= 3 {
        return s.to_string();
    }
    let mut out: String = s.chars().take(max_chars - 3).collect();
    out.push_str("...");
    out
}

fn file_basename(path: &Path) -> Option<String> {
    path.file_name()
        .and_then(|s| s.to_str())
        .map(ToString::to_string)
}

fn af_area_mode_pill(mode: AfAreaMode) -> Option<&'static str> {
    match mode {
        AfAreaMode::Tracking3D
        | AfAreaMode::Dynamic3D
        | AfAreaMode::DynamicWide3D
        | AfAreaMode::DynamicPoints3D(_) => Some("3D"),
        AfAreaMode::Single | AfAreaMode::ContrastDetectNormal | AfAreaMode::NormalArea => Some("S"),
        AfAreaMode::Pinpoint => Some("Pin"),
        AfAreaMode::Dynamic
        | AfAreaMode::DynamicS
        | AfAreaMode::DynamicM
        | AfAreaMode::DynamicL
        | AfAreaMode::DynamicClosestSubject
        | AfAreaMode::GroupDynamic
        | AfAreaMode::DynamicPoints(_)
        | AfAreaMode::DynamicWide => Some("Dyn"),
        AfAreaMode::WideS
        | AfAreaMode::WideL
        | AfAreaMode::WideCustom
        | AfAreaMode::WideArea
        | AfAreaMode::SingleWide
        | AfAreaMode::ContrastDetectWide
        | AfAreaMode::GroupArea
        | AfAreaMode::GroupAreaHL
        | AfAreaMode::GroupAreaVL => Some("W"),
        AfAreaMode::AutoArea
        | AfAreaMode::AutoPoints(_)
        | AfAreaMode::AutoPeople
        | AfAreaMode::AutoAnimal
        | AfAreaMode::SubjectTracking
        | AfAreaMode::FacePriority
        | AfAreaMode::SubjectTrackingPoints(_)
        | AfAreaMode::FacePriorityPoints(_)
        | AfAreaMode::ContrastDetectFacePriority
        | AfAreaMode::ContrastDetectSubjectTracking => Some("Auto"),
        AfAreaMode::ContrastDetect => Some("CD"),
        AfAreaMode::Sony(s) => {
            if s.starts_with("Tracking") {
                Some("Trk")
            } else if s.contains("Spot") {
                Some("Spot")
            } else if s.contains("Zone") {
                Some("Zone")
            } else if s.contains("Wide") {
                Some("W")
            } else if s.contains("Center") {
                Some("C")
            } else {
                Some("AF")
            }
        }
        AfAreaMode::Canon(s) => {
            if s.contains("Tracking") {
                Some("Trk")
            } else if s.contains("Face") {
                Some("Face")
            } else if s.contains("Spot") {
                Some("Spot")
            } else if s.contains("Zone") {
                Some("Zone")
            } else if s.contains("Flexizone") {
                if s.contains("Single") {
                    Some("S")
                } else {
                    Some("Flex")
                }
            } else if s.contains("Expand") {
                Some("Exp")
            } else if s.contains("Auto") || s.contains("Whole") {
                Some("Auto")
            } else {
                Some("S")
            }
        }
        AfAreaMode::Unknown(_) => None,
    }
}

fn format_compact_exif_line(exif: &NikonExifSummary) -> String {
    let mut parts = Vec::with_capacity(3);
    if let Some(f) = exif.f_number {
        parts.push(format!("f/{f:.1}"));
    }
    if let Some((num, den)) = exif.exposure_time {
        if den > 0 {
            if num == 1 && den > 1 {
                parts.push(format!("1/{den}s"));
            } else if num < den && num > 0 {
                let recip = (den as f64 / num as f64).round() as u32;
                parts.push(format!("1/{recip}s"));
            } else {
                let secs = num as f64 / den as f64;
                parts.push(format!("{secs:.1}s"));
            }
        }
    }
    if let Some(iso) = exif.iso {
        parts.push(format!("ISO {iso}"));
    }
    if parts.is_empty() {
        "EXIF --".to_string()
    } else {
        parts.join(" · ")
    }
}

fn header_tags_from_exif(exif: &NikonExifSummary) -> HeaderRawTags {
    let is_manual = exif.focus_mode == FocusMode::Manual;
    let is_oof = !is_manual && exif.focus_result == FocusResult::OutOfFocus;
    let af_mode_short = if is_manual {
        None
    } else {
        exif.af_area_mode.and_then(af_area_mode_pill)
    };
    HeaderRawTags {
        is_manual,
        is_oof,
        af_mode_short,
        exif_line: format_compact_exif_line(exif),
    }
}

fn draw_tone_numeric_box(
    ui: &mut egui::Ui,
    field: ToneInputField,
    formatted_val: String,
    enabled: bool,
    prev_edit: &Option<(ToneInputField, String, String)>,
    next_edit: &mut Option<(ToneInputField, String, String)>,
    commit_input: &mut Option<(ToneInputField, String, String)>,
) {
    let is_editing = enabled && prev_edit.as_ref().is_some_and(|(f, _, _)| *f == field);
    let mut buf = if is_editing {
        prev_edit
            .as_ref()
            .map(|(_, b, _)| b.clone())
            .unwrap_or_else(|| formatted_val.clone())
    } else {
        formatted_val.clone()
    };

    let resp = ui
        .scope(|ui| {
            let visuals = ui.visuals_mut();
            visuals.widgets.inactive.corner_radius = egui::CornerRadius::same(4);
            visuals.widgets.hovered.corner_radius = egui::CornerRadius::same(4);
            visuals.widgets.active.corner_radius = egui::CornerRadius::same(4);
            visuals.widgets.inactive.bg_stroke =
                egui::Stroke::new(1.0, ui::theme::OUTLINE_VARIANT);
            visuals.widgets.hovered.bg_stroke = egui::Stroke::new(
                1.0,
                if enabled {
                    ui::theme::OUTLINE
                } else {
                    ui::theme::OUTLINE_VARIANT
                },
            );
            visuals.selection.stroke = egui::Stroke::new(1.0, ui::theme::PRIMARY);
            ui.add(
                egui::TextEdit::singleline(&mut buf)
                    .id_salt(("tone_num_input", field))
                    .font(ui::theme::font_mono(11.5))
                    .horizontal_align(egui::Align::Max)
                    .vertical_align(egui::Align::Center)
                    .desired_width(48.0)
                    .min_size(egui::vec2(58.0, 20.0))
                    .margin(egui::Margin::symmetric(5, 2))
                    .background_color(ui::theme::SURFACE_LOWEST)
                    .text_color(if enabled {
                        ui::theme::ON_SURFACE
                    } else {
                        ui::theme::OUTLINE
                    })
                    .interactive(enabled)
                    .frame(true),
            )
        })
        .inner;

    if enabled {
        let escape_pressed = ui.input(|i| i.key_pressed(egui::Key::Escape));
        let enter_pressed = ui.input(|i| i.key_pressed(egui::Key::Enter));
        let initial = prev_edit
            .as_ref()
            .filter(|(f, _, _)| *f == field)
            .map(|(_, _, init)| init.clone())
            .unwrap_or_else(|| formatted_val.clone());

        if resp.gained_focus() {
            *next_edit = Some((field, buf, formatted_val));
        } else if resp.has_focus() {
            if escape_pressed {
                resp.surrender_focus();
                if next_edit.as_ref().is_some_and(|(f, _, _)| *f == field) {
                    *next_edit = None;
                }
            } else if enter_pressed {
                resp.surrender_focus();
                *commit_input = Some((field, buf, initial));
                if next_edit.as_ref().is_some_and(|(f, _, _)| *f == field) {
                    *next_edit = None;
                }
            } else {
                *next_edit = Some((field, buf, initial));
            }
        } else if resp.lost_focus() {
            if next_edit.as_ref().is_some_and(|(f, _, _)| *f == field) {
                *next_edit = None;
            }
            if !escape_pressed {
                *commit_input = Some((field, buf, initial));
            }
        }
    }
}

fn badge_from_metrics(metrics: &AnalysisMetrics, is_manual: bool) -> PhotoBadge {
    PhotoBadge {
        bl_fix_applied: metrics.black_level_fix.as_ref().is_some_and(|b| b.applied),
        is_manual,
    }
}

fn measure_pill_width(painter: &egui::Painter, text: &str, font_size: f32, pad_x: f32) -> f32 {
    let font = egui::FontId::proportional(font_size);
    let galley = painter.layout_no_wrap(text.to_string(), font, egui::Color32::WHITE);
    galley.size().x + pad_x * 2.0
}

fn draw_card_pill(
    painter: &egui::Painter,
    pos: egui::Pos2,
    anchor: egui::Align2,
    text: &str,
    font_size: f32,
    pad_x: f32,
    pad_y: f32,
    bg: egui::Color32,
    fg: egui::Color32,
    border_width: f32,
) -> egui::Rect {
    let font = egui::FontId::proportional(font_size);
    let galley = painter.layout_no_wrap(text.to_string(), font, fg);
    let size = egui::vec2(galley.size().x + pad_x * 2.0, galley.size().y + pad_y * 2.0);
    let pill_rect = anchor.anchor_size(pos, size);
    painter.rect_filled(pill_rect, egui::CornerRadius::same(3), bg);
    if border_width > 0.0 {
        painter.rect_stroke(
            pill_rect,
            egui::CornerRadius::same(3),
            egui::Stroke::new(border_width, fg.gamma_multiply(0.65)),
            egui::StrokeKind::Inside,
        );
    }
    painter.galley(pill_rect.min + egui::vec2(pad_x, pad_y), galley, fg);
    pill_rect
}

fn draw_filmstrip_card(
    ui: &mut egui::Ui,
    idx: usize,
    path: &Path,
    thumb: Option<&egui::TextureHandle>,
    mark: TriageMark,
    is_sel: bool,
) -> egui::Response {
    let (rect, resp) =
        ui.allocate_exact_size(egui::vec2(112.0, 80.0), egui::Sense::click());
    if !ui.is_rect_visible(rect) {
        return resp;
    }

    let painter = ui.painter_at(rect);
    let cr = egui::CornerRadius::same(5);
    painter.rect_filled(rect, cr, ui::theme::SURFACE_LOWEST);

    let img_box = rect.shrink(1.0);
    if let Some(tex) = thumb {
        let fitted = fit_rect_in_box(tex.size_vec2(), img_box);
        painter.image(
            tex.id(),
            fitted,
            egui::Rect::from_min_max(egui::pos2(0.0, 0.0), egui::pos2(1.0, 1.0)),
            egui::Color32::WHITE,
        );
    } else {
        painter.text(
            img_box.center(),
            egui::Align2::CENTER_CENTER,
            format!("#{}", idx + 1),
            ui::theme::font_mono(11.0),
            ui::theme::OUTLINE,
        );
    }

    // Bottom 2-stop gradient scrim (DESIGN.md §7.2)
    ui::widgets::paint_bottom_gradient(&painter, img_box, 26.0);

    // Top-left triage dot if Picked / Rejected
    match mark {
        TriageMark::Picked => {
            painter.circle_filled(
                img_box.left_top() + egui::vec2(7.0, 7.0),
                3.5,
                ui::theme::PRIMARY_CONTAINER,
            );
        }
        TriageMark::Rejected => {
            painter.circle_filled(
                img_box.left_top() + egui::vec2(7.0, 7.0),
                3.5,
                ui::theme::REJECT,
            );
        }
        TriageMark::Unmarked => {}
    }

    // Bottom overlay: 10px mono filename across full card width
    let filename = path.file_name().and_then(|s| s.to_str()).unwrap_or("RAW");
    let short = truncate_label(filename, 14);
    let text_y = rect.bottom() - 8.5;
    painter.text(
        egui::pos2(rect.left() + 6.0, text_y),
        egui::Align2::LEFT_CENTER,
        short,
        ui::theme::font_mono(9.5),
        if is_sel {
            ui::theme::PRIMARY
        } else {
            ui::theme::ON_SURFACE
        },
    );

    let border = if is_sel {
        egui::Stroke::new(2.0, ui::theme::PRIMARY)
    } else if resp.hovered() {
        egui::Stroke::new(1.0, ui::theme::OUTLINE)
    } else {
        egui::Stroke::new(1.0, ui::theme::OUTLINE_VARIANT)
    };
    painter.rect_stroke(rect, cr, border, egui::StrokeKind::Inside);

    resp
}

fn format_byte_size(bytes: u64) -> String {
    const KB: f64 = 1024.0;
    const MB: f64 = 1024.0 * 1024.0;
    const GB: f64 = 1024.0 * 1024.0 * 1024.0;
    let b = bytes as f64;
    if b >= GB {
        format!("{:.2} GB", b / GB)
    } else if b >= MB {
        format!("{:.1} MB", b / MB)
    } else {
        format!("{:.0} KB", (b / KB).max(1.0))
    }
}

#[allow(clippy::too_many_arguments)]
fn draw_grid_card(
    ui: &mut egui::Ui,
    idx: usize,
    path: &Path,
    thumb: Option<&egui::TextureHandle>,
    header: Option<&HeaderRawTags>,
    badge: Option<&PhotoBadge>,
    mark: TriageMark,
    is_sel: bool,
    has_bl_issue: bool,
    is_bl_fixed: bool,
    card_w: f32,
    img_h: f32,
    footer_h: f32,
) -> (egui::Response, Option<TriageMark>) {
    let card_h = img_h + footer_h;
    let (rect, resp) =
        ui.allocate_exact_size(egui::vec2(card_w, card_h), egui::Sense::click());
    if !ui.is_rect_visible(rect) {
        return (resp, None);
    }

    let pointer_in_card = ui.rect_contains_pointer(rect);
    let painter = ui.painter_at(rect);
    let cr = egui::CornerRadius::same(8);

    // Card background (#1a1c1f)
    painter.rect_filled(rect, cr, ui::theme::SURFACE_LOW);

    // Edge-to-edge 3:2 thumbnail area (#0c0e11)
    let img_box = egui::Rect::from_min_size(rect.min, egui::vec2(card_w, img_h));
    painter.rect_filled(
        img_box,
        egui::CornerRadius {
            nw: 8,
            ne: 8,
            sw: 0,
            se: 0,
        },
        ui::theme::SURFACE_LOWEST,
    );

    if let Some(tex) = thumb {
        let fitted = fit_rect_in_box(tex.size_vec2(), img_box.shrink(1.0));
        painter.image(
            tex.id(),
            fitted,
            egui::Rect::from_min_max(egui::pos2(0.0, 0.0), egui::pos2(1.0, 1.0)),
            egui::Color32::WHITE,
        );
    } else {
        painter.text(
            img_box.center(),
            egui::Align2::CENTER_CENTER,
            format!("#{}", idx + 1),
            ui::theme::font_mono(13.0),
            ui::theme::OUTLINE,
        );
    }

    if mark == TriageMark::Rejected {
        painter.rect_filled(
            img_box,
            egui::CornerRadius {
                nw: 8,
                ne: 8,
                sw: 0,
                se: 0,
            },
            egui::Color32::from_rgba_unmultiplied(12, 14, 17, 45),
        );
    }

    // 1px hairline between thumbnail and footer
    painter.line_segment(
        [img_box.left_bottom(), img_box.right_bottom()],
        egui::Stroke::new(1.0, ui::theme::OUTLINE_VARIANT_SUBTLE),
    );

    // Top-left pills: Triage badge + BL status + MF
    let mut px = img_box.left() + 8.0;
    let py = img_box.top() + 8.0;
    match mark {
        TriageMark::Picked => {
            let (bg, fg, border_w, border_col) = if is_sel {
                (
                    ui::theme::PRIMARY_CONTAINER,
                    ui::theme::ON_PRIMARY_CONTAINER,
                    0.0,
                    egui::Color32::TRANSPARENT,
                )
            } else {
                (
                    egui::Color32::from_rgba_premultiplied(8, 36, 26, 175),
                    ui::theme::PRIMARY,
                    1.0,
                    ui::theme::PRIMARY.linear_multiply(0.55),
                )
            };
            let r = draw_card_pill(
                &painter,
                egui::pos2(px, py),
                egui::Align2::LEFT_TOP,
                "\u{2713} Picked",
                10.0,
                6.0,
                2.5,
                bg,
                fg,
                border_w,
            );
            if border_w > 0.0 {
                painter.rect_stroke(
                    r,
                    egui::CornerRadius::same(4),
                    egui::Stroke::new(border_w, border_col),
                    egui::StrokeKind::Inside,
                );
            }
            px = r.right() + 5.0;
        }
        TriageMark::Rejected => {
            let r = draw_card_pill(
                &painter,
                egui::pos2(px, py),
                egui::Align2::LEFT_TOP,
                "\u{2715} Rejected",
                10.0,
                6.0,
                2.5,
                egui::Color32::from_rgba_premultiplied(46, 18, 17, 175),
                ui::theme::REJECT,
                1.0,
            );
            painter.rect_stroke(
                r,
                egui::CornerRadius::same(4),
                egui::Stroke::new(1.0, ui::theme::REJECT.linear_multiply(0.55)),
                egui::StrokeKind::Inside,
            );
            px = r.right() + 5.0;
        }
        TriageMark::Unmarked => {}
    }
    if has_bl_issue {
        let r = draw_card_pill(
            &painter,
            egui::pos2(px, py),
            egui::Align2::LEFT_TOP,
            "BL Issue",
            10.0,
            6.0,
            2.5,
            egui::Color32::from_rgba_premultiplied(42, 22, 4, 185),
            ui::theme::AMBER,
            1.0,
        );
        painter.rect_stroke(
            r,
            egui::CornerRadius::same(4),
            egui::Stroke::new(1.0, ui::theme::AMBER.linear_multiply(0.55)),
            egui::StrokeKind::Inside,
        );
        px = r.right() + 5.0;
    } else if is_bl_fixed {
        let r = draw_card_pill(
            &painter,
            egui::pos2(px, py),
            egui::Align2::LEFT_TOP,
            "BL Fixed",
            10.0,
            6.0,
            2.5,
            egui::Color32::from_rgba_premultiplied(42, 22, 4, 185),
            ui::theme::AMBER,
            1.0,
        );
        painter.rect_stroke(
            r,
            egui::CornerRadius::same(4),
            egui::Stroke::new(1.0, ui::theme::AMBER.linear_multiply(0.55)),
            egui::StrokeKind::Inside,
        );
        px = r.right() + 5.0;
    }

    let is_manual = header
        .map(|h| h.is_manual)
        .or_else(|| badge.map(|b| b.is_manual))
        .unwrap_or(false);
    if is_manual {
        let _ = draw_card_pill(
            &painter,
            egui::pos2(px, py),
            egui::Align2::LEFT_TOP,
            "MF",
            10.0,
            5.0,
            2.0,
            ui::theme::AMBER_DARK_BG,
            ui::theme::AMBER,
            1.0,
        );
    }

    // Bottom-right quick-triage buttons overlaid inside img_box (hover or selected)
    let mut quick_triage: Option<TriageMark> = None;
    let show_quick_actions = pointer_in_card || is_sel;
    if show_quick_actions {
        let btn_sz = 24.0;
        let rej_rect = egui::Rect::from_min_size(
            egui::pos2(img_box.right() - 8.0 - btn_sz, img_box.bottom() - 8.0 - btn_sz),
            egui::vec2(btn_sz, btn_sz),
        );
        let pick_rect = egui::Rect::from_min_size(
            egui::pos2(rej_rect.left() - 4.0 - btn_sz, rej_rect.top()),
            egui::vec2(btn_sz, btn_sz),
        );

        let pick_resp = ui.interact(
            pick_rect,
            ui.id().with(("grid_pick", idx)),
            egui::Sense::click(),
        );
        let pick_active = mark == TriageMark::Picked;
        painter.rect(
            pick_rect,
            egui::CornerRadius::same(4),
            if pick_active {
                ui::theme::PRIMARY_CONTAINER
            } else {
                ui::theme::BADGE_SCRIM
            },
            egui::Stroke::new(
                1.0,
                if pick_active {
                    ui::theme::PRIMARY_CONTAINER
                } else {
                    ui::theme::OUTLINE_VARIANT
                },
            ),
            egui::StrokeKind::Inside,
        );
        ui::icons::paint_icon(
            &painter,
            pick_rect.shrink(5.0),
            ui::icons::Icon::Check,
            if pick_active {
                ui::theme::ON_PRIMARY_CONTAINER
            } else if pick_resp.hovered() {
                ui::theme::PRIMARY
            } else {
                ui::theme::ON_SURFACE_VARIANT
            },
        );
        if pick_resp.clicked() {
            quick_triage = Some(if pick_active {
                TriageMark::Unmarked
            } else {
                TriageMark::Picked
            });
        }

        let rej_resp = ui.interact(
            rej_rect,
            ui.id().with(("grid_rej", idx)),
            egui::Sense::click(),
        );
        let rej_active = mark == TriageMark::Rejected;
        painter.rect(
            rej_rect,
            egui::CornerRadius::same(4),
            if rej_active {
                ui::theme::REJECT
            } else {
                ui::theme::BADGE_SCRIM
            },
            egui::Stroke::new(
                1.0,
                if rej_active {
                    ui::theme::REJECT
                } else {
                    ui::theme::OUTLINE_VARIANT
                },
            ),
            egui::StrokeKind::Inside,
        );
        ui::icons::paint_icon(
            &painter,
            rej_rect.shrink(5.0),
            ui::icons::Icon::Close,
            if rej_active {
                egui::Color32::from_rgb(101, 9, 17)
            } else if rej_resp.hovered() {
                ui::theme::REJECT
            } else {
                ui::theme::ON_SURFACE_VARIANT
            },
        );
        if rej_resp.clicked() {
            quick_triage = Some(if rej_active {
                TriageMark::Unmarked
            } else {
                TriageMark::Rejected
            });
        }
    }

    // Footer: Row 1 mono filename + right status label; Row 2 compact EXIF line
    let footer_top = img_box.bottom();
    let filename = path.file_name().and_then(|s| s.to_str()).unwrap_or("RAW");
    painter.text(
        egui::pos2(rect.left() + 10.0, footer_top + 16.0),
        egui::Align2::LEFT_CENTER,
        truncate_label(filename, 24),
        ui::theme::font_mono_medium(12.0),
        ui::theme::ON_SURFACE,
    );

    let (status_lbl, status_col) = if is_sel {
        ("Selected", ui::theme::PRIMARY)
    } else if has_bl_issue || is_bl_fixed {
        ("Z8 BL", ui::theme::AMBER)
    } else if mark == TriageMark::Rejected {
        ("Rejected", ui::theme::REJECT)
    } else if mark == TriageMark::Picked {
        ("Picked", ui::theme::PRIMARY)
    } else {
        ("Unmarked", ui::theme::ON_SURFACE_VARIANT)
    };
    painter.text(
        egui::pos2(rect.right() - 10.0, footer_top + 16.0),
        egui::Align2::RIGHT_CENTER,
        status_lbl,
        ui::theme::font_inter_semibold(10.0),
        status_col,
    );

    let exif_str = header
        .map(|h| truncate_label(&h.exif_line, 34))
        .unwrap_or_else(|| "--".to_owned());
    painter.text(
        egui::pos2(rect.left() + 10.0, footer_top + 34.0),
        egui::Align2::LEFT_CENTER,
        exif_str,
        ui::theme::font_mono(11.0),
        ui::theme::ON_SURFACE_VARIANT,
    );

    if is_sel {
        painter.rect_stroke(
            rect.expand(1.0),
            cr,
            egui::Stroke::new(
                1.0,
                egui::Color32::from_rgba_unmultiplied(78, 222, 163, 76),
            ),
            egui::StrokeKind::Outside,
        );
    }
    let border = if is_sel {
        egui::Stroke::new(2.0, ui::theme::PRIMARY)
    } else if has_bl_issue {
        egui::Stroke::new(1.5, ui::theme::AMBER)
    } else if pointer_in_card {
        egui::Stroke::new(1.0, ui::theme::OUTLINE)
    } else {
        egui::Stroke::new(1.0, ui::theme::OUTLINE_VARIANT)
    };
    painter.rect_stroke(rect, cr, border, egui::StrokeKind::Inside);

    (resp, quick_triage)
}

fn filmstrip_visible_range(
    viewport_min_x: f32,
    viewport_max_x: f32,
    step_x: f32,
    total_items: usize,
    overscan: usize,
) -> std::ops::Range<usize> {
    if total_items == 0 || !step_x.is_finite() || step_x <= 0.0 {
        return 0..0;
    }
    let min_x = if viewport_min_x.is_finite() {
        viewport_min_x.max(0.0)
    } else {
        0.0
    };
    let max_x = if viewport_max_x.is_finite() {
        viewport_max_x.max(min_x)
    } else {
        min_x
    };
    let raw_first = (min_x / step_x).floor() as usize;
    let raw_last = ((max_x / step_x).ceil() as usize).saturating_add(1);
    let first = raw_first.saturating_sub(overscan).min(total_items);
    let last = raw_last.saturating_add(overscan).min(total_items);
    first..last.max(first)
}

fn thumb_worker_loop(
    req_rx: mpsc::Receiver<ThumbBatchRequest>,
    evt_tx: mpsc::Sender<ThumbEvent>,
    thumb_gen: Arc<AtomicU64>,
    egui_ctx: egui::Context,
) {
    const THUMB_REPAINT_BATCH: usize = 12;
    const THUMB_REPAINT_INTERVAL: Duration = Duration::from_millis(33);

    let thumb_threads = thread::available_parallelism()
        .map(|n| (n.get() / 4).clamp(2, 3))
        .unwrap_or(2);
    let thumb_pool = rayon::ThreadPoolBuilder::new()
        .num_threads(thumb_threads)
        .thread_name(|i| format!("rawpicker-thumb-{i}"))
        .build()
        .ok();

    while let Ok(mut req) = req_rx.recv() {
        while let Ok(newer) = req_rx.try_recv() {
            req = newer;
        }
        let batch_gen = req.batch_gen;
        if thumb_gen.load(Ordering::Relaxed) != batch_gen {
            continue;
        }

        // Compute total folder byte size off the UI thread.
        let mut total_bytes = 0u64;
        for path in &req.paths {
            if thumb_gen.load(Ordering::Relaxed) != batch_gen {
                break;
            }
            total_bytes = total_bytes
                .saturating_add(fs::metadata(path).map(|m| m.len()).unwrap_or(0));
        }
        if thumb_gen.load(Ordering::Relaxed) != batch_gen {
            continue;
        }
        let _ = evt_tx.send(ThumbEvent::FolderSize {
            batch_gen,
            total_bytes,
        });
        egui_ctx.request_repaint();

        let repaint_state = Mutex::new((0usize, Instant::now()));
        let process_item = |(index, path): (usize, &PathBuf)| {
            if thumb_gen.load(Ordering::Relaxed) != batch_gen {
                return;
            }
            let (source, exif) = build_thumbnail_source(path);
            if thumb_gen.load(Ordering::Relaxed) != batch_gen {
                return;
            }
            let _ = evt_tx.send(ThumbEvent::Ready {
                batch_gen,
                index,
                source,
                exif,
            });
            let should_repaint = if let Ok(mut st) = repaint_state.lock() {
                st.0 += 1;
                if st.0 >= THUMB_REPAINT_BATCH || st.1.elapsed() >= THUMB_REPAINT_INTERVAL {
                    st.0 = 0;
                    st.1 = Instant::now();
                    true
                } else {
                    false
                }
            } else {
                true
            };
            if should_repaint {
                egui_ctx.request_repaint();
            }
        };

        if let Some(ref pool) = thumb_pool {
            pool.install(|| {
                req.paths.par_iter().enumerate().for_each(process_item);
            });
        } else {
            req.paths.iter().enumerate().for_each(process_item);
        }

        if thumb_gen.load(Ordering::Relaxed) == batch_gen {
            egui_ctx.request_repaint();
        }
    }
}

fn build_thumbnail_source(path: &Path) -> (Option<ThumbSource>, Option<NikonExifSummary>) {
    let Some(twm) = meta::extract_thumbnail_and_metadata_from_file(path) else {
        return (None, None);
    };
    let exif = twm.exif;
    let Ok((mut w, mut h, mut rgb)) = decode_jpeg_to_rgb(&twm.jpeg_bytes) else {
        return (None, exif);
    };
    if w == 0 || h == 0 {
        return (None, exif);
    }
    while w > 960 || h > 960 {
        let (nw, nh, nrgb) = downsample_2x_rgb(&rgb, w, h);
        w = nw;
        h = nh;
        rgb = nrgb;
    }
    let (ow, oh, oriented) = orient_rgb_buffer(rgb, w, h, twm.orientation);
    let (tw, th, thumb_rgb) = fit_downsample_rgb(&oriented, ow, oh, THUMB_MAX_W, THUMB_MAX_H);
    let source = Some(ThumbSource {
        size: [tw, th],
        rgba: rgb_to_rgba(&thumb_rgb),
        color_space: twm.color_space,
    });
    (source, exif)
}

struct ResolvedDcp {
    profile: Option<Arc<DcpProfile>>,
    file_stem: Option<String>,
    dcp_override: Option<PathBuf>,
    error: Option<String>,
}

fn path_file_stem(path: &Path) -> Option<String> {
    path.file_stem()
        .and_then(|s| s.to_str())
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(ToString::to_string)
}

fn selected_dcp_for_exif(
    exif: &NikonExifSummary,
    dcp_choices: &HashMap<String, Option<PathBuf>>,
) -> Option<PathBuf> {
    exif.camera_model
        .as_deref()
        .map(str::trim)
        .filter(|m| !m.is_empty())
        .and_then(|m| dcp_choices.get(m).cloned().flatten())
}

#[derive(Debug, Clone, PartialEq, Eq, Hash)]
struct AutoDcpKey {
    make: String,
    model: String,
    pc_name: Option<String>,
    pc_base: Option<String>,
}

struct DcpResolveCache {
    library_available: bool,
    by_path: HashMap<PathBuf, Result<Arc<DcpProfile>, String>>,
    auto_cache: HashMap<AutoDcpKey, (Option<Arc<DcpProfile>>, Option<String>, Option<String>)>,
}

impl DcpResolveCache {
    fn new() -> Self {
        Self {
            library_available: dcp::library_available(&dcp::dcp_library_root()),
            by_path: HashMap::new(),
            auto_cache: HashMap::new(),
        }
    }

    fn library_available(&self) -> bool {
        self.library_available
    }

    fn load_path(&mut self, path: &Path) -> Result<Arc<DcpProfile>, String> {
        if let Some(cached) = self.by_path.get(path) {
            return cached.clone();
        }
        let res = dcp::load_dcp_file(path).map(Arc::new);
        self.by_path.insert(path.to_path_buf(), res.clone());
        res
    }

    fn resolve_auto(
        &mut self,
        exif: &NikonExifSummary,
    ) -> (Option<Arc<DcpProfile>>, Option<String>, Option<String>) {
        let Some(model) = exif
            .camera_model
            .as_deref()
            .map(str::trim)
            .filter(|m| !m.is_empty())
        else {
            return (None, None, None);
        };
        let make = exif.camera_make.as_deref().unwrap_or("");
        let (pc_name, pc_base) = if vendor_from_make(make) == Vendor::Sony {
            (None, exif.creative_style.as_deref())
        } else {
            (
                exif.picture_control_name.as_deref(),
                exif.picture_control_base.as_deref(),
            )
        };
        let key = AutoDcpKey {
            make: make.to_string(),
            model: model.to_string(),
            pc_name: pc_name.map(ToString::to_string),
            pc_base: pc_base.map(ToString::to_string),
        };
        if let Some(cached) = self.auto_cache.get(&key) {
            return cached.clone();
        }
        let resolved = match dcp::find_camera_dcp(make, model, pc_name, pc_base) {
            Some(dcp_path) => match self.load_path(&dcp_path) {
                Ok(loaded) => {
                    let stem = path_file_stem(&dcp_path)
                        .or_else(|| dcp_display_name(Some(loaded.as_ref())));
                    (Some(loaded), stem, None)
                }
                Err(err) => (None, None, Some(err)),
            },
            None => (None, None, None),
        };
        self.auto_cache.insert(key, resolved.clone());
        resolved
    }

    fn resolve_for_exif(
        &mut self,
        exif: &NikonExifSummary,
        manual_path: Option<&Path>,
    ) -> ResolvedDcp {
        if !self.library_available {
            return ResolvedDcp {
                profile: None,
                file_stem: None,
                dcp_override: None,
                error: None,
            };
        }
        if let Some(path) = manual_path {
            match self.load_path(path) {
                Ok(loaded) => {
                    let stem =
                        path_file_stem(path).or_else(|| dcp_display_name(Some(loaded.as_ref())));
                    return ResolvedDcp {
                        profile: Some(loaded),
                        file_stem: stem,
                        dcp_override: Some(path.to_path_buf()),
                        error: None,
                    };
                }
                Err(err) => {
                    let name = path
                        .file_stem()
                        .and_then(|s| s.to_str())
                        .unwrap_or("profile");
                    let (auto_prof, auto_stem, _) = self.resolve_auto(exif);
                    return ResolvedDcp {
                        profile: auto_prof,
                        file_stem: auto_stem,
                        dcp_override: Some(path.to_path_buf()),
                        error: Some(format!("Failed to load {name}: {err}")),
                    };
                }
            }
        }

        let (auto_prof, auto_stem, auto_err) = self.resolve_auto(exif);
        ResolvedDcp {
            profile: auto_prof,
            file_stem: auto_stem,
            dcp_override: None,
            error: auto_err,
        }
    }
}

fn dcp_display_name(dcp: Option<&DcpProfile>) -> Option<String> {
    dcp.map(|p| {
        let trimmed = p.profile_name.trim();
        if !trimmed.is_empty() {
            trimmed.to_string()
        } else {
            "Camera Profile".to_string()
        }
    })
}

struct ResidentPyramid {
    path: PathBuf,
    display_source: DisplaySource,
    exif: NikonExifSummary,
    color_space: ColorSpace,
    exposure_ev: f32,
    tone: ToneAdjustments,
    wb_temp_kelvin: Option<f32>,
    show_clip: bool,
    requested_color_mode: DevelopColorMode,
    dcp_override: Option<PathBuf>,
    black_level_fix_enabled: bool,
    levels: Vec<viewer::pyramid::PyramidLevel>,
}

#[derive(Debug, Clone, PartialEq, Eq, Hash)]
struct CubeResolveKey {
    vendor: Vendor,
    model: String,
    pc_name: Option<String>,
    pc_base: Option<String>,
}

struct CubeResolveCache {
    by_path: HashMap<PathBuf, Option<Arc<CubeLut>>>,
    by_key: HashMap<CubeResolveKey, Option<Arc<CubeLut>>>,
}

impl CubeResolveCache {
    fn new() -> Self {
        Self {
            by_path: HashMap::new(),
            by_key: HashMap::new(),
        }
    }

    fn resolve_for_exif(&mut self, exif: &NikonExifSummary) -> Option<Arc<CubeLut>> {
        let model = exif.camera_model.as_deref().unwrap_or("");
        let caps = caps_for_vendor_model(exif.vendor, model);
        if !caps.picture_control_lut {
            return None;
        }
        let key = CubeResolveKey {
            vendor: exif.vendor,
            model: model.to_string(),
            pc_name: exif.picture_control_name.clone(),
            pc_base: exif.picture_control_base.clone(),
        };
        if let Some(cached) = self.by_key.get(&key) {
            return cached.clone();
        }
        let resolved = match cube_lut::find_picture_control_cube(
            exif.picture_control_name.as_deref(),
            exif.picture_control_base.as_deref(),
        ) {
            Some(cube_path) => {
                if let Some(cached) = self.by_path.get(&cube_path) {
                    cached.clone()
                } else {
                    let loaded = cube_lut::load_cube_file(&cube_path).ok().map(Arc::new);
                    self.by_path.insert(cube_path, loaded.clone());
                    loaded
                }
            }
            None => None,
        };
        self.by_key.insert(key, resolved.clone());
        resolved
    }
}

fn cube_display_name(cube: Option<&CubeLut>) -> Option<String> {
    cube.map(|c| {
        let trimmed = c.title.trim();
        if !trimmed.is_empty() {
            trimmed.to_string()
        } else {
            "NX Studio".to_string()
        }
    })
}

fn min_gpu_level_for(levels: &[viewer::pyramid::PyramidLevel], max_texture_side: usize) -> usize {
    let limit = max_texture_side.max(1);
    levels
        .iter()
        .position(|l| l.width <= limit && l.height <= limit)
        .unwrap_or(levels.len())
}

fn build_pyramid_bundle_from_levels(
    levels: &[viewer::pyramid::PyramidLevel],
    max_texture_side: usize,
    min_send_level: usize,
) -> PyramidBundle {
    let mut all_sizes = [[1usize, 1usize]; viewer::pyramid::PYRAMID_LEVELS];
    for (i, lvl) in levels
        .iter()
        .enumerate()
        .take(viewer::pyramid::PYRAMID_LEVELS)
    {
        all_sizes[i] = [lvl.width, lvl.height];
    }
    let min_gpu_level = min_gpu_level_for(levels, max_texture_side);
    let reduced_resolution = min_gpu_level > 0;
    let mut out_levels = Vec::new();
    let mut fallback = None;

    if min_gpu_level < levels.len() {
        let start = min_send_level.max(min_gpu_level);
        for (i, l) in levels.iter().enumerate().skip(start) {
            out_levels.push(PyramidLevelData {
                level: i,
                size: [l.width, l.height],
                rgba: l.rgba.clone(),
            });
        }
    } else if let Some(last) = levels.last() {
        let limit = max_texture_side.max(1);
        let mut cw = last.width;
        let mut ch = last.height;
        let mut cur = last.rgba.clone();
        while cw > limit || ch > limit {
            let (nw, nh, ds) = viewer::pyramid::downsample_2x_rgba(&cur, cw, ch);
            cw = nw;
            ch = nh;
            cur = ds;
            if cw <= 1 && ch <= 1 {
                break;
            }
        }
        fallback = Some(([cw, ch], cur));
    }

    PyramidBundle {
        levels: out_levels,
        all_sizes,
        min_gpu_level,
        reduced_resolution,
        fallback,
    }
}

fn build_jpeg_pyramid_levels(
    rgb_full: Vec<u8>,
    w: usize,
    h: usize,
    orientation: u16,
) -> (usize, usize, Vec<viewer::pyramid::PyramidLevel>) {
    let (ow, oh, oriented_rgb) = orient_rgb_buffer(rgb_full, w, h, orientation);
    let level0 = rgb_to_rgba(&oriented_rgb);
    let levels = viewer::pyramid::build_pyramid(level0, ow, oh);
    (ow, oh, levels)
}

fn build_raw_pyramid_levels(
    rgba: Vec<u8>,
    width: usize,
    height: usize,
    orientation: u16,
) -> Vec<viewer::pyramid::PyramidLevel> {
    let (ow, oh, oriented_rgba) = orient_rgba_buffer(rgba, width, height, orientation);
    viewer::pyramid::build_pyramid(oriented_rgba, ow, oh)
}

fn decode_jpeg_pyramid_for_path(
    path: &Path,
) -> Result<(NikonExifSummary, usize, usize, usize, usize, Vec<viewer::pyramid::PyramidLevel>), String>
{
    let rawfile = open_raw_source(path)?;
    let bytes = rawfile.buf();
    let exif = meta::parse_nikon_metadata(bytes)?;
    let jpg_bytes = meta::extract_largest_jpeg(bytes)
        .ok_or_else(|| "No embedded JPEG preview found in RAW.".to_string())?;
    let (orig_w, orig_h, rgb_full) = decode_jpeg_to_rgb(jpg_bytes)?;
    let (oriented_w, oriented_h, levels) =
        build_jpeg_pyramid_levels(rgb_full, orig_w, orig_h, exif.orientation);
    Ok((exif, orig_w, orig_h, oriented_w, oriented_h, levels))
}

fn decode_and_send_embedded_jpeg(
    job_id: u64,
    path: &Path,
    bytes: &[u8],
    exif: &NikonExifSummary,
    max_texture_side: usize,
    eager_full_res: bool,
    resident_pyramid: &mut Option<ResidentPyramid>,
    evt_tx: &mpsc::Sender<WorkerEvent>,
    egui_ctx: &egui::Context,
) -> bool {
    let Some(jpg_bytes) = meta::extract_largest_jpeg(bytes) else {
        let _ = evt_tx.send(WorkerEvent::PreviewError {
            job_id,
            path: path.to_path_buf(),
            message: "No embedded JPEG preview found in RAW.".to_string(),
        });
        egui_ctx.request_repaint();
        return false;
    };

    let (orig_w, orig_h, rgb_full) = match decode_jpeg_to_rgb(jpg_bytes) {
        Ok(v) => v,
        Err(e) => {
            let _ = evt_tx.send(WorkerEvent::PreviewError {
                job_id,
                path: path.to_path_buf(),
                message: e,
            });
            egui_ctx.request_repaint();
            return false;
        }
    };

    let (oriented_w, oriented_h, levels) =
        build_jpeg_pyramid_levels(rgb_full, orig_w, orig_h, exif.orientation);
    let min_send_level = if eager_full_res { 0 } else { 1 };
    let pyramid_bundle = build_pyramid_bundle_from_levels(&levels, max_texture_side, min_send_level);

    *resident_pyramid = Some(ResidentPyramid {
        path: path.to_path_buf(),
        display_source: DisplaySource::EmbeddedJpeg,
        exif: exif.clone(),
        color_space: exif.color_space,
        exposure_ev: 0.0,
        tone: ToneAdjustments::default(),
        wb_temp_kelvin: None,
        show_clip: false,
        requested_color_mode: DevelopColorMode::Linear,
        dcp_override: None,
        black_level_fix_enabled: false,
        levels,
    });

    let _ = evt_tx.send(WorkerEvent::PreviewReady(Box::new(PreviewPayload {
        job_id,
        path: path.to_path_buf(),
        exif: exif.clone(),
        pyramid: pyramid_bundle,
        orig_w,
        orig_h,
        oriented_w,
        oriented_h,
    })));
    egui_ctx.request_repaint();
    true
}

fn cmd_job_id(cmd: &WorkerCmd) -> u64 {
    match cmd {
        WorkerCmd::LoadPhoto { job_id, .. }
        | WorkerCmd::ComputeFocusHeatmap { job_id, .. }
        | WorkerCmd::ReDevelopRaw { job_id, .. }
        | WorkerCmd::LoadEmbeddedJpeg { job_id, .. }
        | WorkerCmd::RequestPyramidLevels { job_id, .. }
        | WorkerCmd::BuildExactScale { job_id, .. }
        | WorkerCmd::PrefetchRaw { job_id, .. } => *job_id,
    }
}

fn abort_pending_prefetches(
    pending: &mut VecDeque<WorkerCmd>,
    evt_tx: &mpsc::Sender<WorkerEvent>,
    egui_ctx: &egui::Context,
) {
    let mut i = 0;
    while i < pending.len() {
        if matches!(pending[i], WorkerCmd::PrefetchRaw { .. }) {
            if let Some(WorkerCmd::PrefetchRaw { job_id, path, .. }) = pending.remove(i) {
                let _ = evt_tx.send(WorkerEvent::PrefetchAborted { job_id, path });
                egui_ctx.request_repaint();
            }
        } else {
            i += 1;
        }
    }
}

fn enqueue_worker_cmd(
    pending: &mut VecDeque<WorkerCmd>,
    newer: WorkerCmd,
    evt_tx: &mpsc::Sender<WorkerEvent>,
    egui_ctx: &egui::Context,
) {
    match newer {
        WorkerCmd::LoadPhoto { .. } => {
            abort_pending_prefetches(pending, evt_tx, egui_ctx);
            pending.clear();
            pending.push_back(newer);
        }
        WorkerCmd::ComputeFocusHeatmap {
            job_id: new_id,
            ref path,
            black_level_fix_enabled: new_bl_fix,
        } => {
            abort_pending_prefetches(pending, evt_tx, egui_ctx);
            for c in pending.iter_mut() {
                if let WorkerCmd::LoadPhoto {
                    job_id,
                    path: p,
                    black_level_fix_enabled,
                    need_focus,
                    ..
                } = c
                {
                    if *job_id == new_id && p == path && *black_level_fix_enabled == new_bl_fix {
                        *need_focus = true;
                        return;
                    }
                }
            }
            pending.retain(|c| !matches!(c, WorkerCmd::ComputeFocusHeatmap { .. }));
            pending.push_back(newer);
        }
        WorkerCmd::ReDevelopRaw {
            job_id: new_id,
            ref path,
            exposure_ev: new_ev,
            tone: new_tone,
            wb_temp_kelvin: new_wb_temp,
            dst_color_space: new_cs,
            show_clip: new_clip,
            color_mode: new_mode,
            ref dcp_choices,
            black_level_fix_enabled: new_bl_fix,
            eager_full_res: new_eager,
        } => {
            abort_pending_prefetches(pending, evt_tx, egui_ctx);
            pending.retain(|c| {
                matches!(
                    c,
                    WorkerCmd::LoadPhoto { job_id, path: p, .. }
                        | WorkerCmd::ComputeFocusHeatmap { job_id, path: p, .. }
                        if *job_id == new_id && p == path
                )
            });
            for c in pending.iter_mut() {
                if let WorkerCmd::LoadPhoto {
                    display_source: cur_src,
                    exposure_ev: cur_ev,
                    tone: cur_tone,
                    wb_temp_kelvin: cur_wb_temp,
                    dst_color_space: cur_cs,
                    show_clip: cur_clip,
                    color_mode: cur_mode,
                    dcp_choices: cur_choices,
                    black_level_fix_enabled: cur_bl_fix,
                    eager_full_res: cur_eager,
                    ..
                } = c
                {
                    *cur_src = DisplaySource::GpuRaw;
                    *cur_ev = new_ev;
                    *cur_tone = new_tone;
                    *cur_wb_temp = new_wb_temp;
                    *cur_cs = new_cs;
                    *cur_clip = new_clip;
                    *cur_mode = new_mode;
                    *cur_choices = dcp_choices.clone();
                    *cur_bl_fix = new_bl_fix;
                    *cur_eager = new_eager;
                    return;
                }
            }
            pending.push_back(newer);
        }
        WorkerCmd::LoadEmbeddedJpeg {
            job_id: new_id,
            ref path,
            eager_full_res: new_eager,
        } => {
            abort_pending_prefetches(pending, evt_tx, egui_ctx);
            pending.retain(|c| {
                matches!(
                    c,
                    WorkerCmd::LoadPhoto { job_id, path: p, .. }
                        | WorkerCmd::ComputeFocusHeatmap { job_id, path: p, .. }
                        if *job_id == new_id && p == path
                )
            });
            for c in pending.iter_mut() {
                if let WorkerCmd::LoadPhoto {
                    display_source: cur_src,
                    eager_full_res: cur_eager,
                    ..
                } = c
                {
                    *cur_src = DisplaySource::EmbeddedJpeg;
                    *cur_eager = new_eager;
                    return;
                }
            }
            pending.push_back(newer);
        }
        WorkerCmd::BuildExactScale { job_id: new_id, .. } => {
            abort_pending_prefetches(pending, evt_tx, egui_ctx);
            pending.retain(|c| {
                cmd_job_id(c) == new_id && !matches!(c, WorkerCmd::BuildExactScale { .. })
            });
            pending.push_back(newer);
        }
        WorkerCmd::RequestPyramidLevels {
            job_id: new_id,
            ref path,
            display_source: new_src,
            min_level: new_min,
            exposure_ev: new_ev,
            tone: new_tone,
            wb_temp_kelvin: new_wb_temp,
            dst_color_space: new_cs,
            show_clip: new_clip,
            color_mode: new_mode,
            ref dcp_choices,
            black_level_fix_enabled: new_bl_fix,
        } => {
            abort_pending_prefetches(pending, evt_tx, egui_ctx);
            pending.retain(|c| cmd_job_id(c) == new_id);
            let mut merged = false;
            for c in pending.iter_mut() {
                if let WorkerCmd::RequestPyramidLevels {
                    job_id,
                    path: p,
                    display_source,
                    min_level,
                    exposure_ev,
                    tone,
                    wb_temp_kelvin,
                    dst_color_space,
                    show_clip,
                    color_mode,
                    dcp_choices: cur_choices,
                    black_level_fix_enabled,
                } = c
                {
                    if *job_id == new_id && p == path && *display_source == new_src {
                        *min_level = (*min_level).min(new_min);
                        *exposure_ev = new_ev;
                        *tone = new_tone;
                        *wb_temp_kelvin = new_wb_temp;
                        *dst_color_space = new_cs;
                        *show_clip = new_clip;
                        *color_mode = new_mode;
                        *cur_choices = dcp_choices.clone();
                        *black_level_fix_enabled = new_bl_fix;
                        merged = true;
                        break;
                    }
                }
            }
            if !merged {
                pending.push_back(newer);
            }
        }
        WorkerCmd::PrefetchRaw {
            job_id,
            path,
            exposure_ev,
            tone,
            wb_temp_kelvin,
            dst_color_space,
            show_clip,
            color_mode,
            dcp_choices,
            black_level_fix_enabled,
        } => {
            if pending
                .iter()
                .any(|c| !matches!(c, WorkerCmd::PrefetchRaw { .. }))
            {
                let _ = evt_tx.send(WorkerEvent::PrefetchAborted { job_id, path });
                egui_ctx.request_repaint();
            } else {
                abort_pending_prefetches(pending, evt_tx, egui_ctx);
                pending.push_back(WorkerCmd::PrefetchRaw {
                    job_id,
                    path,
                    exposure_ev,
                    tone,
                    wb_temp_kelvin,
                    dst_color_space,
                    show_clip,
                    color_mode,
                    dcp_choices,
                    black_level_fix_enabled,
                });
            }
        }
    }
}

fn should_abort_prefetch(
    req_rx: &mpsc::Receiver<WorkerCmd>,
    pending: &mut VecDeque<WorkerCmd>,
    latest_job_id: &Arc<AtomicU64>,
    baseline_job_id: u64,
    evt_tx: &mpsc::Sender<WorkerEvent>,
    egui_ctx: &egui::Context,
) -> bool {
    while let Ok(newer) = req_rx.try_recv() {
        enqueue_worker_cmd(pending, newer, evt_tx, egui_ctx);
    }
    latest_job_id.load(Ordering::Relaxed) != baseline_job_id
        || pending
            .iter()
            .any(|c| !matches!(c, WorkerCmd::PrefetchRaw { .. }))
}

#[allow(clippy::too_many_arguments)]
fn resident_pyramid_matches_request(
    rp: &ResidentPyramid,
    path: &Path,
    display_source: DisplaySource,
    exposure_ev_bits: u32,
    tone: ToneAdjustments,
    wb_temp_kelvin_bits: Option<u32>,
    color_space: ColorSpace,
    show_clip: bool,
    color_mode: DevelopColorMode,
    dcp_override: &Option<PathBuf>,
    black_level_fix_enabled: bool,
) -> bool {
    if rp.path != path || rp.display_source != display_source || rp.levels.is_empty() {
        return false;
    }
    match display_source {
        DisplaySource::EmbeddedJpeg => true,
        DisplaySource::GpuRaw => {
            rp.exposure_ev.to_bits() == exposure_ev_bits
                && tone_bits(rp.tone) == tone_bits(tone)
                && opt_f32_bits(rp.wb_temp_kelvin) == wb_temp_kelvin_bits
                && rp.color_space == color_space
                && rp.show_clip == show_clip
                && rp.requested_color_mode == color_mode
                && &rp.dcp_override == dcp_override
                && rp.black_level_fix_enabled == black_level_fix_enabled
        }
    }
}

#[derive(Clone)]
struct ResidentPhotoMeta {
    exif: NikonExifSummary,
    black_level: u16,
    black_level_fix: Option<BlackLevelFixResult>,
    black_level_fix_ms: Option<f64>,
    as_shot_kelvin: Option<f32>,
    crop_rect: (usize, usize, usize, usize),
}

fn metrics_from_meta(
    meta: &ResidentPhotoMeta,
    used_gpu: bool,
    black_level_fix_enabled: bool,
) -> AnalysisMetrics {
    AnalysisMetrics {
        af_ln_r: None,
        af_clipped_warn: false,
        low_snr: false,
        used_gpu,
        black_level: meta.black_level,
        black_level_fix_enabled,
        black_level_fix: meta.black_level_fix.clone(),
        black_level_fix_ms: meta.black_level_fix_ms,
        as_shot_kelvin: meta.as_shot_kelvin,
        crop_rect: meta.crop_rect,
        focus_computed: false,
        focus_attempted: false,
        cells: Vec::new(),
    }
}

fn ensure_ref_stats<'a>(
    cache: &'a mut Option<Result<ReferenceStats, String>>,
    params: &FocusParams,
) -> Result<&'a ReferenceStats, String> {
    let res = cache.get_or_insert_with(|| focus::compute_reference_stats(params));
    match res {
        Ok(ref rs) => Ok(rs),
        Err(ref e) => Err(e.clone()),
    }
}

fn focus_results_from_analysis(
    an: &focus::FocusAnalysis,
) -> (Option<f64>, bool, bool, Vec<HeatmapCell>) {
    let oi = Order::G.idx();
    let af = &an.af[oi];
    let fr = &an.frame[oi];

    let mut cells = Vec::new();
    for (idx, c) in an.cells.iter().enumerate() {
        if let (Some(ln_r), Some(se_cov)) = (fr.cell_frame_ln_r[idx], fr.cell_frame_se[idx]) {
            if ln_r.is_finite() && se_cov.is_finite() && se_cov <= HEATMAP_SE_KEEP {
                cells.push(HeatmapCell {
                    x0: c.x0,
                    y0: c.y0,
                    w_px: c.w_hr * 2,
                    h_px: c.h_hr * 2,
                    in_focus: fr.cell_in_focus[idx],
                    ln_r,
                    se_cov,
                });
            }
        }
    }
    (af.aggregate.ln_r, af.af_clipped_warn, af.low_snr, cells)
}

fn worker_loop(
    req_rx: mpsc::Receiver<WorkerCmd>,
    evt_tx: mpsc::Sender<WorkerEvent>,
    latest_job_id: Arc<AtomicU64>,
    egui_ctx: egui::Context,
    max_texture_side: usize,
) {
    let mut focus_params = FocusParams::default();
    focus_params.default_order = Order::G;
    focus_params.gate_k = 7.0;
    focus_params.gate_n_min = 2;
    focus_params.z_low = 505.19;

    // Lazily computed only if/when Focus Heatmap is requested.
    let mut ref_stats_cache: Option<Result<ReferenceStats, String>> = None;
    let mut gpu_engine = FocusGpuEngine::new().ok();
    let mut cube_cache = CubeResolveCache::new();
    let mut dcp_cache = DcpResolveCache::new();
    let mut resident_meta: HashMap<RawSlotKey, ResidentPhotoMeta> = HashMap::new();
    let mut resident_pyramid: Option<ResidentPyramid> = None;

    while let Ok(first_cmd) = req_rx.recv() {
        let mut pending: VecDeque<WorkerCmd> = VecDeque::new();
        pending.push_back(first_cmd);
        while let Ok(newer) = req_rx.try_recv() {
            enqueue_worker_cmd(&mut pending, newer, &evt_tx, &egui_ctx);
        }

        while let Some(cmd) = pending.pop_front() {
            match cmd {
                WorkerCmd::LoadPhoto {
                    job_id,
                    path,
                    display_source,
                    exposure_ev,
                    tone,
                    wb_temp_kelvin,
                    dst_color_space,
                    show_clip,
                    color_mode,
                    dcp_choices,
                    black_level_fix_enabled,
                    eager_full_res,
                    need_focus,
                } => {
                    if latest_job_id.load(Ordering::Relaxed) != job_id {
                        continue;
                    }

                    let slot_key = RawSlotKey {
                        path: path.clone(),
                        black_level_fix: black_level_fix_enabled,
                    };

                    if display_source == DisplaySource::GpuRaw && gpu_engine.is_some() {
                        // Fast path: check if this RAW is already resident in a GPU cache slot.
                        let cached_meta = if let Some(ref mut engine) = gpu_engine {
                            engine.pin_raw_key(Some(slot_key.clone()));
                            if engine.select_cached_raw(&slot_key) {
                                resident_meta.get(&slot_key).cloned()
                            } else {
                                None
                            }
                        } else {
                            None
                        };

                        if let Some(photo_meta) = cached_meta {
                            let mut metrics =
                                metrics_from_meta(&photo_meta, true, black_level_fix_enabled);
                            let mut focus_err: Option<String> = None;
                            if need_focus {
                                metrics.focus_attempted = true;
                                match ensure_ref_stats(&mut ref_stats_cache, &focus_params) {
                                    Ok(ref_stats) => {
                                        let focus_af_box = build_focus_af_box(
                                            &photo_meta.exif,
                                            photo_meta.crop_rect,
                                        );
                                        if let Some(ref mut engine) = gpu_engine {
                                            match engine.analyze_resident_raw(
                                                None,
                                                focus_af_box,
                                                ref_stats,
                                                &focus_params,
                                            ) {
                                                Ok((an, _)) => {
                                                    let (af_ln_r, af_clipped_warn, low_snr, cells) =
                                                        focus_results_from_analysis(&an);
                                                    metrics.af_ln_r = af_ln_r;
                                                    metrics.af_clipped_warn = af_clipped_warn;
                                                    metrics.low_snr = low_snr;
                                                    metrics.cells = cells;
                                                    metrics.focus_computed = true;
                                                }
                                                Err(e) => {
                                                    focus_err = Some(e);
                                                }
                                            }
                                        }
                                    }
                                    Err(e) => {
                                        focus_err =
                                            Some(format!("Reference calibration failed: {e}"));
                                    }
                                }
                            }

                            if latest_job_id.load(Ordering::Relaxed) != job_id {
                                continue;
                            }

                            let active_cube = cube_cache.resolve_for_exif(&photo_meta.exif);
                            let cube_name = cube_display_name(active_cube.as_deref());
                            let manual_dcp = selected_dcp_for_exif(&photo_meta.exif, &dcp_choices);
                            let resolved_dcp =
                                dcp_cache.resolve_for_exif(&photo_meta.exif, manual_dcp.as_deref());
                            if let Some(ref mut engine) = gpu_engine {
                                engine.set_cube_lut_arc(active_cube);
                                engine.set_dcp_profile_arc(resolved_dcp.profile.clone());
                                if let Ok(dev_out) = engine.develop_resident_raw_with_tone(
                                    exposure_ev,
                                    tone,
                                    wb_temp_kelvin,
                                    dst_color_space,
                                    show_clip,
                                    color_mode,
                                ) {
                                    if latest_job_id.load(Ordering::Relaxed) == job_id {
                                        let orig_w = dev_out.width.max(1);
                                        let orig_h = dev_out.height.max(1);
                                        let develop_ms = dev_out.develop_ms;
                                        let active_mode = dev_out.active_mode;
                                        let levels = build_raw_pyramid_levels(
                                            dev_out.rgba,
                                            dev_out.width,
                                            dev_out.height,
                                            photo_meta.exif.orientation,
                                        );
                                        let min_send_level = if eager_full_res { 0 } else { 1 };
                                        let pyramid_bundle = build_pyramid_bundle_from_levels(
                                            &levels,
                                            max_texture_side,
                                            min_send_level,
                                        );
                                        let (oriented_w, oriented_h) = oriented_dims(
                                            photo_meta.exif.orientation,
                                            orig_w,
                                            orig_h,
                                        );
                                        resident_pyramid = Some(ResidentPyramid {
                                            path: path.clone(),
                                            display_source: DisplaySource::GpuRaw,
                                            exif: photo_meta.exif.clone(),
                                            color_space: dst_color_space,
                                            exposure_ev,
                                            tone,
                                            wb_temp_kelvin,
                                            show_clip,
                                            requested_color_mode: color_mode,
                                            dcp_override: resolved_dcp.dcp_override.clone(),
                                            black_level_fix_enabled,
                                            levels,
                                        });
                                        let err_path = focus_err.as_ref().map(|_| path.clone());
                                        let _ = evt_tx.send(WorkerEvent::RawDirectReady(Box::new(
                                            RawDirectPayload {
                                                job_id,
                                                path,
                                                exif: photo_meta.exif,
                                                pyramid: pyramid_bundle,
                                                develop_ms,
                                                exposure_ev,
                                                tone,
                                                wb_temp_kelvin,
                                                color_space: dst_color_space,
                                                show_clip,
                                                requested_color_mode: color_mode,
                                                active_color_mode: active_mode,
                                                dcp_override: resolved_dcp.dcp_override,
                                                black_level_fix_enabled,
                                                cube_lut_name: cube_name,
                                                dcp_profile_name: resolved_dcp.file_stem,
                                                dcp_error: resolved_dcp.error,
                                                orig_w,
                                                orig_h,
                                                oriented_w,
                                                oriented_h,
                                                analysis: metrics,
                                            },
                                        )));
                                        if let (Some(err_path), Some(message)) =
                                            (err_path, focus_err)
                                        {
                                            let _ = evt_tx.send(WorkerEvent::FocusHeatmapError {
                                                job_id,
                                                path: err_path,
                                                message,
                                            });
                                        }
                                        egui_ctx.request_repaint();
                                    }
                                    continue;
                                }
                            }
                        }

                        // Cache miss (or develop retry): open via mmap RawSource once.
                        let rawfile = match open_raw_source(&path) {
                            Ok(r) => r,
                            Err(e) => {
                                let _ = evt_tx.send(WorkerEvent::PreviewError {
                                    job_id,
                                    path,
                                    message: e,
                                });
                                egui_ctx.request_repaint();
                                continue;
                            }
                        };
                        let exif = match meta::parse_nikon_metadata(rawfile.buf()) {
                            Ok(s) => s,
                            Err(e) => {
                                let _ = evt_tx.send(WorkerEvent::PreviewError {
                                    job_id,
                                    path,
                                    message: format!("RAW metadata error: {e}"),
                                });
                                egui_ctx.request_repaint();
                                continue;
                            }
                        };
                        if latest_job_id.load(Ordering::Relaxed) != job_id {
                            continue;
                        }

                        let decoded = match decode_raw_from_source(&rawfile, black_level_fix_enabled) {
                            Ok(d) => d,
                            Err(e) => {
                                if latest_job_id.load(Ordering::Relaxed) != job_id {
                                    continue;
                                }
                                if decode_and_send_embedded_jpeg(
                                    job_id,
                                    &path,
                                    rawfile.buf(),
                                    &exif,
                                    max_texture_side,
                                    eager_full_res,
                                    &mut resident_pyramid,
                                    &evt_tx,
                                    &egui_ctx,
                                ) {
                                    let _ = evt_tx.send(WorkerEvent::AnalysisError {
                                        job_id,
                                        path,
                                        message: e,
                                    });
                                    egui_ctx.request_repaint();
                                }
                                continue;
                            }
                        };

                        if latest_job_id.load(Ordering::Relaxed) != job_id {
                            continue;
                        }

                        let crop_rect = decoded
                            .dev_params
                            .crop_rect
                            .unwrap_or((0, 0, decoded.width, decoded.height));
                        let as_shot_kelvin = wb::as_shot_kelvin(
                            decoded.dev_params.wb_coeffs,
                            decoded.dev_params.xyz_to_cam,
                        );
                        let photo_meta = ResidentPhotoMeta {
                            exif: exif.clone(),
                            black_level: decoded.black_level,
                            black_level_fix: decoded.black_level_fix.clone(),
                            black_level_fix_ms: decoded.black_level_fix_ms,
                            as_shot_kelvin,
                            crop_rect,
                        };

                        let upload_ok = if let Some(ref mut engine) = gpu_engine {
                            match engine.upload_raw_for_develop_cached(
                                slot_key.clone(),
                                &decoded.data,
                                decoded.width,
                                decoded.height,
                                decoded.dev_params,
                                true,
                            ) {
                                Ok(evicted) => {
                                    if let Some(ev_key) = evicted {
                                        resident_meta.remove(&ev_key);
                                    }
                                    resident_meta.insert(slot_key.clone(), photo_meta.clone());
                                    true
                                }
                                Err(_) => false,
                            }
                        } else {
                            false
                        };

                        let mut metrics =
                            metrics_from_meta(&photo_meta, upload_ok, black_level_fix_enabled);
                        let mut focus_err: Option<String> = None;

                        if need_focus {
                            metrics.focus_attempted = true;
                            match ensure_ref_stats(&mut ref_stats_cache, &focus_params) {
                                Ok(ref_stats) => {
                                    let focus_af_box = build_focus_af_box(&exif, crop_rect);
                                    let gpu_focus_res = if upload_ok {
                                        gpu_engine.as_mut().and_then(|engine| {
                                            engine
                                                .analyze_resident_raw(
                                                    Some(&decoded.data),
                                                    focus_af_box,
                                                    ref_stats,
                                                    &focus_params,
                                                )
                                                .ok()
                                                .map(|(an, _)| an)
                                        })
                                    } else {
                                        None
                                    };
                                    let focus_an = match gpu_focus_res {
                                        Some(an) => Ok(an),
                                        None => focus::analyze_image(
                                            &decoded.data,
                                            decoded.width,
                                            decoded.height,
                                            decoded.dev_params.layout,
                                            decoded.dev_params.black_bayer,
                                            decoded.dev_params.white_bayer,
                                            decoded.dev_params.crop_rect,
                                            focus_af_box,
                                            ref_stats,
                                            &focus_params,
                                        ),
                                    };
                                    match focus_an {
                                        Ok(an) => {
                                            let (af_ln_r, af_clipped_warn, low_snr, cells) =
                                                focus_results_from_analysis(&an);
                                            metrics.af_ln_r = af_ln_r;
                                            metrics.af_clipped_warn = af_clipped_warn;
                                            metrics.low_snr = low_snr;
                                            metrics.cells = cells;
                                            metrics.focus_computed = true;
                                        }
                                        Err(e) => {
                                            focus_err = Some(e);
                                        }
                                    }
                                }
                                Err(e) => {
                                    focus_err =
                                        Some(format!("Reference calibration failed: {e}"));
                                }
                            }
                        }

                        if latest_job_id.load(Ordering::Relaxed) != job_id {
                            continue;
                        }

                        if upload_ok {
                            let active_cube = cube_cache.resolve_for_exif(&exif);
                            let cube_name = cube_display_name(active_cube.as_deref());
                            let manual_dcp = selected_dcp_for_exif(&exif, &dcp_choices);
                            let resolved_dcp =
                                dcp_cache.resolve_for_exif(&exif, manual_dcp.as_deref());
                            if let Some(ref mut engine) = gpu_engine {
                                engine.set_cube_lut_arc(active_cube);
                                engine.set_dcp_profile_arc(resolved_dcp.profile.clone());
                                if let Ok(dev_out) = engine.develop_resident_raw_with_tone(
                                    exposure_ev,
                                    tone,
                                    wb_temp_kelvin,
                                    dst_color_space,
                                    show_clip,
                                    color_mode,
                                ) {
                                    if latest_job_id.load(Ordering::Relaxed) == job_id {
                                        let orig_w = dev_out.width.max(1);
                                        let orig_h = dev_out.height.max(1);
                                        let develop_ms = dev_out.develop_ms;
                                        let active_mode = dev_out.active_mode;
                                        let levels = build_raw_pyramid_levels(
                                            dev_out.rgba,
                                            dev_out.width,
                                            dev_out.height,
                                            exif.orientation,
                                        );
                                        let min_send_level = if eager_full_res { 0 } else { 1 };
                                        let pyramid_bundle = build_pyramid_bundle_from_levels(
                                            &levels,
                                            max_texture_side,
                                            min_send_level,
                                        );
                                        let (oriented_w, oriented_h) =
                                            oriented_dims(exif.orientation, orig_w, orig_h);
                                        resident_pyramid = Some(ResidentPyramid {
                                            path: path.clone(),
                                            display_source: DisplaySource::GpuRaw,
                                            exif: exif.clone(),
                                            color_space: dst_color_space,
                                            exposure_ev,
                                            tone,
                                            wb_temp_kelvin,
                                            show_clip,
                                            requested_color_mode: color_mode,
                                            dcp_override: resolved_dcp.dcp_override.clone(),
                                            black_level_fix_enabled,
                                            levels,
                                        });
                                        let err_path = focus_err.as_ref().map(|_| path.clone());
                                        let _ = evt_tx.send(WorkerEvent::RawDirectReady(Box::new(
                                            RawDirectPayload {
                                                job_id,
                                                path,
                                                exif,
                                                pyramid: pyramid_bundle,
                                                develop_ms,
                                                exposure_ev,
                                                tone,
                                                wb_temp_kelvin,
                                                color_space: dst_color_space,
                                                show_clip,
                                                requested_color_mode: color_mode,
                                                active_color_mode: active_mode,
                                                dcp_override: resolved_dcp.dcp_override,
                                                black_level_fix_enabled,
                                                cube_lut_name: cube_name,
                                                dcp_profile_name: resolved_dcp.file_stem,
                                                dcp_error: resolved_dcp.error,
                                                orig_w,
                                                orig_h,
                                                oriented_w,
                                                oriented_h,
                                                analysis: metrics,
                                            },
                                        )));
                                        if let (Some(err_path), Some(message)) =
                                            (err_path, focus_err)
                                        {
                                            let _ = evt_tx.send(WorkerEvent::FocusHeatmapError {
                                                job_id,
                                                path: err_path,
                                                message,
                                            });
                                        }
                                        egui_ctx.request_repaint();
                                    }
                                    continue;
                                }
                            }
                        }

                        // CPU fallback or GPU upload/develop failed: decode embedded JPEG + report analysis.
                        if latest_job_id.load(Ordering::Relaxed) != job_id {
                            continue;
                        }
                        if decode_and_send_embedded_jpeg(
                            job_id,
                            &path,
                            rawfile.buf(),
                            &exif,
                            max_texture_side,
                            eager_full_res,
                            &mut resident_pyramid,
                            &evt_tx,
                            &egui_ctx,
                        ) {
                            if latest_job_id.load(Ordering::Relaxed) == job_id {
                                let err_path = focus_err.as_ref().map(|_| path.clone());
                                let _ = evt_tx.send(WorkerEvent::AnalysisReady(Box::new(
                                    AnalysisPayload {
                                        job_id,
                                        path,
                                        black_level_fix_enabled,
                                        metrics,
                                    },
                                )));
                                if let (Some(err_path), Some(message)) = (err_path, focus_err) {
                                    let _ = evt_tx.send(WorkerEvent::FocusHeatmapError {
                                        job_id,
                                        path: err_path,
                                        message,
                                    });
                                }
                                egui_ctx.request_repaint();
                            }
                        }
                        continue;
                    }

                    // EmbeddedJpeg mode (or GPU unavailable): Stage 1 embedded JPEG + Stage 2 lightweight RAW metadata/upload
                    let rawfile = match open_raw_source(&path) {
                        Ok(r) => r,
                        Err(e) => {
                            let _ = evt_tx.send(WorkerEvent::PreviewError {
                                job_id,
                                path,
                                message: e,
                            });
                            egui_ctx.request_repaint();
                            continue;
                        }
                    };
                    let exif = match meta::parse_nikon_metadata(rawfile.buf()) {
                        Ok(s) => s,
                        Err(e) => {
                            let _ = evt_tx.send(WorkerEvent::PreviewError {
                                job_id,
                                path,
                                message: format!("RAW metadata error: {e}"),
                            });
                            egui_ctx.request_repaint();
                            continue;
                        }
                    };
                    if latest_job_id.load(Ordering::Relaxed) != job_id {
                        continue;
                    }

                    if !decode_and_send_embedded_jpeg(
                        job_id,
                        &path,
                        rawfile.buf(),
                        &exif,
                        max_texture_side,
                        eager_full_res,
                        &mut resident_pyramid,
                        &evt_tx,
                        &egui_ctx,
                    ) {
                        continue;
                    }

                    if latest_job_id.load(Ordering::Relaxed) != job_id {
                        continue;
                    }

                    let decoded = match decode_raw_from_source(&rawfile, black_level_fix_enabled) {
                        Ok(d) => d,
                        Err(e) => {
                            if latest_job_id.load(Ordering::Relaxed) == job_id {
                                let _ = evt_tx.send(WorkerEvent::AnalysisError {
                                    job_id,
                                    path,
                                    message: e,
                                });
                                egui_ctx.request_repaint();
                            }
                            continue;
                        }
                    };

                    if latest_job_id.load(Ordering::Relaxed) != job_id {
                        continue;
                    }

                    let crop_rect = decoded
                        .dev_params
                        .crop_rect
                        .unwrap_or((0, 0, decoded.width, decoded.height));
                    let as_shot_kelvin = wb::as_shot_kelvin(
                        decoded.dev_params.wb_coeffs,
                        decoded.dev_params.xyz_to_cam,
                    );
                    let photo_meta = ResidentPhotoMeta {
                        exif: exif.clone(),
                        black_level: decoded.black_level,
                        black_level_fix: decoded.black_level_fix.clone(),
                        black_level_fix_ms: decoded.black_level_fix_ms,
                        as_shot_kelvin,
                        crop_rect,
                    };

                    let upload_ok = if let Some(ref mut engine) = gpu_engine {
                        match engine.upload_raw_for_develop_cached(
                            slot_key.clone(),
                            &decoded.data,
                            decoded.width,
                            decoded.height,
                            decoded.dev_params,
                            true,
                        ) {
                            Ok(evicted) => {
                                if let Some(ev_key) = evicted {
                                    resident_meta.remove(&ev_key);
                                }
                                resident_meta.insert(slot_key.clone(), photo_meta.clone());
                                true
                            }
                            Err(_) => false,
                        }
                    } else {
                        false
                    };

                    let mut metrics =
                        metrics_from_meta(&photo_meta, upload_ok, black_level_fix_enabled);

                    if need_focus {
                        metrics.focus_attempted = true;
                        match ensure_ref_stats(&mut ref_stats_cache, &focus_params) {
                            Ok(ref_stats) => {
                                let focus_af_box = build_focus_af_box(&exif, crop_rect);
                                let gpu_focus_res = if upload_ok {
                                    gpu_engine.as_mut().and_then(|engine| {
                                        engine
                                            .analyze_resident_raw(
                                                Some(&decoded.data),
                                                focus_af_box,
                                                ref_stats,
                                                &focus_params,
                                            )
                                            .ok()
                                            .map(|(an, _)| an)
                                    })
                                } else {
                                    None
                                };
                                let focus_an = match gpu_focus_res {
                                    Some(an) => Ok(an),
                                    None => focus::analyze_image(
                                        &decoded.data,
                                        decoded.width,
                                        decoded.height,
                                        decoded.dev_params.layout,
                                        decoded.dev_params.black_bayer,
                                        decoded.dev_params.white_bayer,
                                        decoded.dev_params.crop_rect,
                                        focus_af_box,
                                        ref_stats,
                                        &focus_params,
                                    ),
                                };
                                match focus_an {
                                    Ok(an) => {
                                        let (af_ln_r, af_clipped_warn, low_snr, cells) =
                                            focus_results_from_analysis(&an);
                                        metrics.af_ln_r = af_ln_r;
                                        metrics.af_clipped_warn = af_clipped_warn;
                                        metrics.low_snr = low_snr;
                                        metrics.cells = cells;
                                        metrics.focus_computed = true;
                                    }
                                    Err(e) => {
                                        if latest_job_id.load(Ordering::Relaxed) == job_id {
                                            let _ = evt_tx.send(WorkerEvent::AnalysisError {
                                                job_id,
                                                path,
                                                message: e,
                                            });
                                            egui_ctx.request_repaint();
                                        }
                                        continue;
                                    }
                                }
                            }
                            Err(e) => {
                                if latest_job_id.load(Ordering::Relaxed) == job_id {
                                    let _ = evt_tx.send(WorkerEvent::AnalysisError {
                                        job_id,
                                        path,
                                        message: format!("Reference calibration failed: {e}"),
                                    });
                                    egui_ctx.request_repaint();
                                }
                                continue;
                            }
                        }
                    }

                    if latest_job_id.load(Ordering::Relaxed) == job_id {
                        let _ = evt_tx.send(WorkerEvent::AnalysisReady(Box::new(
                            AnalysisPayload {
                                job_id,
                                path,
                                black_level_fix_enabled,
                                metrics,
                            },
                        )));
                        egui_ctx.request_repaint();
                    }
                }
                WorkerCmd::ComputeFocusHeatmap {
                    job_id,
                    path,
                    black_level_fix_enabled,
                } => {
                    if latest_job_id.load(Ordering::Relaxed) != job_id {
                        continue;
                    }
                    let ref_stats = match ensure_ref_stats(&mut ref_stats_cache, &focus_params) {
                        Ok(rs) => rs,
                        Err(e) => {
                            let _ = evt_tx.send(WorkerEvent::FocusHeatmapError {
                                job_id,
                                path,
                                message: format!("Reference calibration failed: {e}"),
                            });
                            egui_ctx.request_repaint();
                            continue;
                        }
                    };
                    if latest_job_id.load(Ordering::Relaxed) != job_id {
                        continue;
                    }

                    let slot_key = RawSlotKey {
                        path: path.clone(),
                        black_level_fix: black_level_fix_enabled,
                    };

                    // First try reusing the GPU-resident RAW slot without reading disk or decoding.
                    let resident_gpu_an = if let Some(ref mut engine) = gpu_engine {
                        engine.pin_raw_key(Some(slot_key.clone()));
                        if engine.select_cached_raw(&slot_key) {
                            if let Some(photo_meta) = resident_meta.get(&slot_key).cloned() {
                                let focus_af_box =
                                    build_focus_af_box(&photo_meta.exif, photo_meta.crop_rect);
                                engine
                                    .analyze_resident_raw(
                                        None,
                                        focus_af_box,
                                        ref_stats,
                                        &focus_params,
                                    )
                                    .ok()
                                    .map(|(an, _)| an)
                            } else {
                                None
                            }
                        } else {
                            None
                        }
                    } else {
                        None
                    };

                    let focus_res = if let Some(an) = resident_gpu_an {
                        Ok(an)
                    } else {
                        // Cache miss or GPU fallback: open via mmap RawSource and decode once.
                        let decode_res = open_raw_source(&path).and_then(|rawfile| {
                            let exif = meta::parse_nikon_metadata(rawfile.buf())?;
                            let decoded =
                                decode_raw_from_source(&rawfile, black_level_fix_enabled)?;
                            Ok((exif, decoded))
                        });
                        match decode_res {
                            Ok((exif, decoded)) => {
                                let crop_rect = decoded
                                    .dev_params
                                    .crop_rect
                                    .unwrap_or((0, 0, decoded.width, decoded.height));
                                let as_shot_kelvin = wb::as_shot_kelvin(
                                    decoded.dev_params.wb_coeffs,
                                    decoded.dev_params.xyz_to_cam,
                                );
                                let focus_af_box = build_focus_af_box(&exif, crop_rect);
                                let gpu_an = if let Some(ref mut engine) = gpu_engine {
                                    match engine.upload_raw_for_develop_cached(
                                        slot_key.clone(),
                                        &decoded.data,
                                        decoded.width,
                                        decoded.height,
                                        decoded.dev_params,
                                        true,
                                    ) {
                                        Ok(evicted) => {
                                            if let Some(ev_key) = evicted {
                                                resident_meta.remove(&ev_key);
                                            }
                                            resident_meta.insert(
                                                slot_key.clone(),
                                                ResidentPhotoMeta {
                                                    exif: exif.clone(),
                                                    black_level: decoded.black_level,
                                                    black_level_fix: decoded.black_level_fix.clone(),
                                                    black_level_fix_ms: decoded.black_level_fix_ms,
                                                    as_shot_kelvin,
                                                    crop_rect,
                                                },
                                            );
                                            engine
                                                .analyze_resident_raw(
                                                    Some(&decoded.data),
                                                    focus_af_box,
                                                    ref_stats,
                                                    &focus_params,
                                                )
                                                .ok()
                                                .map(|(an, _)| an)
                                        }
                                        Err(_) => None,
                                    }
                                } else {
                                    None
                                };
                                match gpu_an {
                                    Some(an) => Ok(an),
                                    None => focus::analyze_image(
                                        &decoded.data,
                                        decoded.width,
                                        decoded.height,
                                        decoded.dev_params.layout,
                                        decoded.dev_params.black_bayer,
                                        decoded.dev_params.white_bayer,
                                        decoded.dev_params.crop_rect,
                                        focus_af_box,
                                        ref_stats,
                                        &focus_params,
                                    ),
                                }
                            }
                            Err(e) => Err(e),
                        }
                    };

                    if latest_job_id.load(Ordering::Relaxed) != job_id {
                        continue;
                    }
                    match focus_res {
                        Ok(an) => {
                            let (af_ln_r, af_clipped_warn, low_snr, cells) =
                                focus_results_from_analysis(&an);
                            let _ = evt_tx.send(WorkerEvent::FocusHeatmapReady {
                                job_id,
                                path,
                                black_level_fix_enabled,
                                af_ln_r,
                                af_clipped_warn,
                                low_snr,
                                cells,
                            });
                            egui_ctx.request_repaint();
                        }
                        Err(message) => {
                            let _ = evt_tx.send(WorkerEvent::FocusHeatmapError {
                                job_id,
                                path,
                                message,
                            });
                            egui_ctx.request_repaint();
                        }
                    }
                }
                WorkerCmd::LoadEmbeddedJpeg {
                    job_id,
                    path,
                    eager_full_res,
                } => {
                    if latest_job_id.load(Ordering::Relaxed) != job_id {
                        continue;
                    }
                    let rawfile = match open_raw_source(&path) {
                        Ok(r) => r,
                        Err(e) => {
                            let _ = evt_tx.send(WorkerEvent::PreviewError {
                                job_id,
                                path,
                                message: e,
                            });
                            egui_ctx.request_repaint();
                            continue;
                        }
                    };
                    let exif = match meta::parse_nikon_metadata(rawfile.buf()) {
                        Ok(s) => s,
                        Err(e) => {
                            let _ = evt_tx.send(WorkerEvent::PreviewError {
                                job_id,
                                path,
                                message: format!("RAW metadata error: {e}"),
                            });
                            egui_ctx.request_repaint();
                            continue;
                        }
                    };
                    if latest_job_id.load(Ordering::Relaxed) != job_id {
                        continue;
                    }
                    let _ = decode_and_send_embedded_jpeg(
                        job_id,
                        &path,
                        rawfile.buf(),
                        &exif,
                        max_texture_side,
                        eager_full_res,
                        &mut resident_pyramid,
                        &evt_tx,
                        &egui_ctx,
                    );
                }
                WorkerCmd::ReDevelopRaw {
                    job_id,
                    path,
                    exposure_ev,
                    tone,
                    wb_temp_kelvin,
                    dst_color_space,
                    show_clip,
                    color_mode,
                    dcp_choices,
                    black_level_fix_enabled,
                    eager_full_res,
                } => {
                    if latest_job_id.load(Ordering::Relaxed) != job_id {
                        continue;
                    }
                    let Some(ref mut engine) = gpu_engine else {
                        continue;
                    };

                    let slot_key = RawSlotKey {
                        path: path.clone(),
                        black_level_fix: black_level_fix_enabled,
                    };
                    engine.pin_raw_key(Some(slot_key.clone()));
                    let photo_meta = if engine.select_cached_raw(&slot_key) {
                        resident_meta.get(&slot_key).cloned()
                    } else {
                        None
                    };
                    let photo_meta = match photo_meta {
                        Some(m) => m,
                        None => match upload_path_to_gpu_cached(
                            &path,
                            black_level_fix_enabled,
                            true,
                            engine,
                            &mut resident_meta,
                        ) {
                            Ok(m) => m,
                            Err(_) => continue,
                        },
                    };

                    if latest_job_id.load(Ordering::Relaxed) != job_id {
                        continue;
                    }

                    let exif = photo_meta.exif;
                    let as_shot_kelvin = photo_meta.as_shot_kelvin;
                    let active_cube = cube_cache.resolve_for_exif(&exif);
                    let cube_name = cube_display_name(active_cube.as_deref());
                    let manual_dcp = selected_dcp_for_exif(&exif, &dcp_choices);
                    let resolved_dcp = dcp_cache.resolve_for_exif(&exif, manual_dcp.as_deref());
                    engine.set_cube_lut_arc(active_cube);
                    engine.set_dcp_profile_arc(resolved_dcp.profile);

                    if let Ok(dev_out) = engine.develop_resident_raw_with_tone(
                        exposure_ev,
                        tone,
                        wb_temp_kelvin,
                        dst_color_space,
                        show_clip,
                        color_mode,
                    ) {
                        if latest_job_id.load(Ordering::Relaxed) == job_id {
                            let develop_ms = dev_out.develop_ms;
                            let active_mode = dev_out.active_mode;
                            let levels = build_raw_pyramid_levels(
                                dev_out.rgba,
                                dev_out.width,
                                dev_out.height,
                                exif.orientation,
                            );
                            let min_send_level = if eager_full_res { 0 } else { 1 };
                            let pyramid_bundle = build_pyramid_bundle_from_levels(
                                &levels,
                                max_texture_side,
                                min_send_level,
                            );
                            resident_pyramid = Some(ResidentPyramid {
                                path: path.clone(),
                                display_source: DisplaySource::GpuRaw,
                                exif: exif.clone(),
                                color_space: dst_color_space,
                                exposure_ev,
                                tone,
                                wb_temp_kelvin,
                                show_clip,
                                requested_color_mode: color_mode,
                                dcp_override: resolved_dcp.dcp_override.clone(),
                                black_level_fix_enabled,
                                levels,
                            });
                            let _ = evt_tx.send(WorkerEvent::RawPreviewReady {
                                job_id,
                                path,
                                pyramid: pyramid_bundle,
                                develop_ms,
                                exposure_ev,
                                tone,
                                wb_temp_kelvin,
                                as_shot_kelvin,
                                color_space: dst_color_space,
                                show_clip,
                                requested_color_mode: color_mode,
                                active_color_mode: active_mode,
                                dcp_override: resolved_dcp.dcp_override,
                                black_level_fix_enabled,
                                cube_lut_name: cube_name,
                                dcp_profile_name: resolved_dcp.file_stem,
                                dcp_error: resolved_dcp.error,
                            });
                            egui_ctx.request_repaint();
                        }
                    }
                }
                WorkerCmd::RequestPyramidLevels {
                    job_id,
                    path,
                    display_source,
                    min_level,
                    exposure_ev,
                    tone,
                    wb_temp_kelvin,
                    dst_color_space,
                    show_clip,
                    color_mode,
                    dcp_choices,
                    black_level_fix_enabled,
                } => {
                    if latest_job_id.load(Ordering::Relaxed) != job_id {
                        continue;
                    }
                    let dcp_lib_avail = dcp_cache.library_available();
                    let has_matching = resident_pyramid.as_ref().is_some_and(|rp| {
                        let dcp_ov = if dcp_lib_avail {
                            selected_dcp_for_exif(&rp.exif, &dcp_choices)
                        } else {
                            None
                        };
                        resident_pyramid_matches_request(
                            rp,
                            &path,
                            display_source,
                            exposure_ev.to_bits(),
                            tone,
                            opt_f32_bits(wb_temp_kelvin),
                            dst_color_space,
                            show_clip,
                            color_mode,
                            &dcp_ov,
                            black_level_fix_enabled,
                        )
                    });

                    if !has_matching {
                        match display_source {
                            DisplaySource::EmbeddedJpeg => {
                                if let Ok((exif, _, _, _, _, levels)) =
                                    decode_jpeg_pyramid_for_path(&path)
                                {
                                    resident_pyramid = Some(ResidentPyramid {
                                        path: path.clone(),
                                        display_source: DisplaySource::EmbeddedJpeg,
                                        color_space: exif.color_space,
                                        exif,
                                        exposure_ev: 0.0,
                                        tone: ToneAdjustments::default(),
                                        wb_temp_kelvin: None,
                                        show_clip: false,
                                        requested_color_mode: DevelopColorMode::Linear,
                                        dcp_override: None,
                                        black_level_fix_enabled: false,
                                        levels,
                                    });
                                }
                            }
                            DisplaySource::GpuRaw => {
                                if let Some(ref mut engine) = gpu_engine {
                                    let slot_key = RawSlotKey {
                                        path: path.clone(),
                                        black_level_fix: black_level_fix_enabled,
                                    };
                                    engine.pin_raw_key(Some(slot_key.clone()));
                                    let resident_exif = if engine.select_cached_raw(&slot_key) {
                                        resident_meta.get(&slot_key).map(|m| m.exif.clone())
                                    } else {
                                        None
                                    }
                                    .or_else(|| {
                                        upload_path_to_gpu_cached(
                                            &path,
                                            black_level_fix_enabled,
                                            true,
                                            engine,
                                            &mut resident_meta,
                                        )
                                        .ok()
                                        .map(|m| m.exif)
                                    });

                                    if let Some(exif) = resident_exif {
                                        let active_cube = cube_cache.resolve_for_exif(&exif);
                                        let manual_dcp = selected_dcp_for_exif(&exif, &dcp_choices);
                                        let resolved_dcp = dcp_cache
                                            .resolve_for_exif(&exif, manual_dcp.as_deref());
                                        engine.set_cube_lut_arc(active_cube);
                                        engine.set_dcp_profile_arc(resolved_dcp.profile);
                                        if let Ok(dev_out) = engine.develop_resident_raw_with_tone(
                                            exposure_ev,
                                            tone,
                                            wb_temp_kelvin,
                                            dst_color_space,
                                            show_clip,
                                            color_mode,
                                        ) {
                                            let levels = build_raw_pyramid_levels(
                                                dev_out.rgba,
                                                dev_out.width,
                                                dev_out.height,
                                                exif.orientation,
                                            );
                                            resident_pyramid = Some(ResidentPyramid {
                                                path: path.clone(),
                                                display_source: DisplaySource::GpuRaw,
                                                exif,
                                                color_space: dst_color_space,
                                                exposure_ev,
                                                tone,
                                                wb_temp_kelvin,
                                                show_clip,
                                                requested_color_mode: color_mode,
                                                dcp_override: resolved_dcp.dcp_override,
                                                black_level_fix_enabled,
                                                levels,
                                            });
                                        }
                                    }
                                }
                            }
                        }
                    }

                    if latest_job_id.load(Ordering::Relaxed) != job_id {
                        continue;
                    }
                    if let Some(ref rp) = resident_pyramid {
                        let dcp_ov = if dcp_lib_avail {
                            selected_dcp_for_exif(&rp.exif, &dcp_choices)
                        } else {
                            None
                        };
                        if resident_pyramid_matches_request(
                            rp,
                            &path,
                            display_source,
                            exposure_ev.to_bits(),
                            tone,
                            opt_f32_bits(wb_temp_kelvin),
                            dst_color_space,
                            show_clip,
                            color_mode,
                            &dcp_ov,
                            black_level_fix_enabled,
                        ) {
                            let min_gpu = min_gpu_level_for(&rp.levels, max_texture_side);
                            if min_gpu < rp.levels.len() {
                                let start = min_level.max(min_gpu);
                                let mut out = Vec::new();
                                for i in start..rp.levels.len() {
                                    let l = &rp.levels[i];
                                    out.push(PyramidLevelData {
                                        level: i,
                                        size: [l.width, l.height],
                                        rgba: l.rgba.clone(),
                                    });
                                }
                                if !out.is_empty() {
                                    let _ = evt_tx.send(WorkerEvent::PyramidLevelsReady {
                                        job_id,
                                        path,
                                        display_source,
                                        color_space: rp.color_space,
                                        exposure_ev: rp.exposure_ev,
                                        tone: rp.tone,
                                        wb_temp_kelvin: rp.wb_temp_kelvin,
                                        show_clip: rp.show_clip,
                                        requested_color_mode: rp.requested_color_mode,
                                        dcp_override: rp.dcp_override.clone(),
                                        black_level_fix_enabled: rp.black_level_fix_enabled,
                                        levels: out,
                                    });
                                    egui_ctx.request_repaint();
                                }
                            }
                        }
                    }
                }
                WorkerCmd::BuildExactScale {
                    job_id,
                    key,
                    source_level,
                    dcp_choices,
                } => {
                    if latest_job_id.load(Ordering::Relaxed) != job_id {
                        continue;
                    }
                    let has_matching = resident_pyramid.as_ref().is_some_and(|rp| {
                        resident_pyramid_matches_request(
                            rp,
                            &key.path,
                            key.display_source,
                            key.exposure_ev_bits,
                            tone_from_bits(key.tone_bits),
                            key.wb_temp_kelvin_bits,
                            key.color_space,
                            key.show_clip,
                            key.color_mode,
                            &key.dcp_override,
                            key.black_level_fix_enabled,
                        )
                    });

                    if !has_matching {
                        match key.display_source {
                            DisplaySource::EmbeddedJpeg => {
                                if let Ok((exif, _, _, _, _, levels)) =
                                    decode_jpeg_pyramid_for_path(&key.path)
                                {
                                    resident_pyramid = Some(ResidentPyramid {
                                        path: key.path.clone(),
                                        display_source: DisplaySource::EmbeddedJpeg,
                                        color_space: exif.color_space,
                                        exif,
                                        exposure_ev: 0.0,
                                        tone: ToneAdjustments::default(),
                                        wb_temp_kelvin: None,
                                        show_clip: false,
                                        requested_color_mode: DevelopColorMode::Linear,
                                        dcp_override: None,
                                        black_level_fix_enabled: false,
                                        levels,
                                    });
                                }
                            }
                            DisplaySource::GpuRaw => {
                                if let Some(ref mut engine) = gpu_engine {
                                    let bl_fix = key.black_level_fix_enabled;
                                    let slot_key = RawSlotKey {
                                        path: key.path.clone(),
                                        black_level_fix: bl_fix,
                                    };
                                    engine.pin_raw_key(Some(slot_key.clone()));
                                    let resident_exif = if engine.select_cached_raw(&slot_key) {
                                        resident_meta.get(&slot_key).map(|m| m.exif.clone())
                                    } else {
                                        None
                                    }
                                    .or_else(|| {
                                        upload_path_to_gpu_cached(
                                            &key.path,
                                            bl_fix,
                                            true,
                                            engine,
                                            &mut resident_meta,
                                        )
                                        .ok()
                                        .map(|m| m.exif)
                                    });
                                    if let Some(exif) = resident_exif {
                                        let active_cube = cube_cache.resolve_for_exif(&exif);
                                        let manual_dcp = selected_dcp_for_exif(&exif, &dcp_choices);
                                        let resolved_dcp = dcp_cache
                                            .resolve_for_exif(&exif, manual_dcp.as_deref());
                                        engine.set_cube_lut_arc(active_cube);
                                        engine.set_dcp_profile_arc(resolved_dcp.profile);
                                        let ev = f32::from_bits(key.exposure_ev_bits);
                                        let wb_temp_kelvin =
                                            key.wb_temp_kelvin_bits.map(f32::from_bits);
                                        if let Ok(dev_out) = engine.develop_resident_raw_with_tone(
                                            ev,
                                            tone_from_bits(key.tone_bits),
                                            wb_temp_kelvin,
                                            key.color_space,
                                            key.show_clip,
                                            key.color_mode,
                                        ) {
                                            let levels = build_raw_pyramid_levels(
                                                dev_out.rgba,
                                                dev_out.width,
                                                dev_out.height,
                                                exif.orientation,
                                            );
                                            resident_pyramid = Some(ResidentPyramid {
                                                path: key.path.clone(),
                                                display_source: DisplaySource::GpuRaw,
                                                exif,
                                                color_space: key.color_space,
                                                exposure_ev: ev,
                                                tone: tone_from_bits(key.tone_bits),
                                                wb_temp_kelvin,
                                                show_clip: key.show_clip,
                                                requested_color_mode: key.color_mode,
                                                dcp_override: resolved_dcp.dcp_override,
                                                black_level_fix_enabled: bl_fix,
                                                levels,
                                            });
                                        }
                                    }
                                }
                            }
                        }
                    }

                    if latest_job_id.load(Ordering::Relaxed) != job_id {
                        continue;
                    }
                    if let Some(ref rp) = resident_pyramid {
                        if resident_pyramid_matches_request(
                            rp,
                            &key.path,
                            key.display_source,
                            key.exposure_ev_bits,
                            tone_from_bits(key.tone_bits),
                            key.wb_temp_kelvin_bits,
                            key.color_space,
                            key.show_clip,
                            key.color_mode,
                            &key.dcp_override,
                            key.black_level_fix_enabled,
                        ) {
                            let lvl_idx = source_level.min(rp.levels.len() - 1);
                            let src_lvl = &rp.levels[lvl_idx];
                            let mut exact_rgba = viewer::pyramid::downsample_box_exact_rgba(
                                &src_lvl.rgba,
                                src_lvl.width,
                                src_lvl.height,
                                key.target_w,
                                key.target_h,
                            );
                            if key.display_source == DisplaySource::EmbeddedJpeg
                                && rp.color_space != key.color_space
                            {
                                exact_rgba = color::convert_rgba(
                                    &exact_rgba,
                                    rp.color_space,
                                    key.color_space,
                                );
                            }
                            if latest_job_id.load(Ordering::Relaxed) == job_id {
                                let size = [key.target_w, key.target_h];
                                let _ = evt_tx.send(WorkerEvent::ExactScaleReady {
                                    job_id,
                                    key,
                                    size,
                                    rgba: exact_rgba,
                                });
                                egui_ctx.request_repaint();
                            }
                        }
                    }
                }
                WorkerCmd::PrefetchRaw {
                    job_id,
                    path,
                    exposure_ev,
                    tone,
                    wb_temp_kelvin,
                    dst_color_space,
                    show_clip,
                    color_mode,
                    dcp_choices,
                    black_level_fix_enabled,
                } => {
                    let baseline_job_id = latest_job_id.load(Ordering::Relaxed);
                    if should_abort_prefetch(
                        &req_rx,
                        &mut pending,
                        &latest_job_id,
                        baseline_job_id,
                        &evt_tx,
                        &egui_ctx,
                    ) {
                        let _ = evt_tx.send(WorkerEvent::PrefetchAborted { job_id, path });
                        egui_ctx.request_repaint();
                        continue;
                    }
                    let Some(ref mut engine) = gpu_engine else {
                        let _ = evt_tx.send(WorkerEvent::PrefetchFailed { job_id, path });
                        egui_ctx.request_repaint();
                        continue;
                    };

                    let slot_key = RawSlotKey {
                        path: path.clone(),
                        black_level_fix: black_level_fix_enabled,
                    };

                    // Prefetch NEVER pins and NEVER evicts the pinned active photo,
                    // NEVER computes Focus Analysis, and NEVER overwrites `resident_pyramid`.
                    let cached_meta = if engine.select_cached_raw(&slot_key) {
                        resident_meta.get(&slot_key).cloned()
                    } else {
                        None
                    };

                    let photo_meta = if let Some(m) = cached_meta {
                        m
                    } else {
                        let Ok(rawfile) = open_raw_source(&path) else {
                            let _ = evt_tx.send(WorkerEvent::PrefetchFailed { job_id, path });
                            egui_ctx.request_repaint();
                            continue;
                        };
                        if should_abort_prefetch(
                            &req_rx,
                            &mut pending,
                            &latest_job_id,
                            baseline_job_id,
                            &evt_tx,
                            &egui_ctx,
                        ) {
                            let _ = evt_tx.send(WorkerEvent::PrefetchAborted { job_id, path });
                            egui_ctx.request_repaint();
                            continue;
                        }

                        let Ok(exif) = meta::parse_nikon_metadata(rawfile.buf()) else {
                            let _ = evt_tx.send(WorkerEvent::PrefetchFailed { job_id, path });
                            egui_ctx.request_repaint();
                            continue;
                        };
                        let Ok(decoded) =
                            decode_raw_from_source(&rawfile, black_level_fix_enabled)
                        else {
                            let _ = evt_tx.send(WorkerEvent::PrefetchFailed { job_id, path });
                            egui_ctx.request_repaint();
                            continue;
                        };
                        if should_abort_prefetch(
                            &req_rx,
                            &mut pending,
                            &latest_job_id,
                            baseline_job_id,
                            &evt_tx,
                            &egui_ctx,
                        ) {
                            let _ = evt_tx.send(WorkerEvent::PrefetchAborted { job_id, path });
                            egui_ctx.request_repaint();
                            continue;
                        }

                        let crop_rect = decoded
                            .dev_params
                            .crop_rect
                            .unwrap_or((0, 0, decoded.width, decoded.height));
                        let as_shot_kelvin = wb::as_shot_kelvin(
                            decoded.dev_params.wb_coeffs,
                            decoded.dev_params.xyz_to_cam,
                        );
                        let Ok(evicted) = engine.upload_raw_for_develop_cached(
                            slot_key.clone(),
                            &decoded.data,
                            decoded.width,
                            decoded.height,
                            decoded.dev_params,
                            false,
                        ) else {
                            let _ = evt_tx.send(WorkerEvent::PrefetchFailed { job_id, path });
                            egui_ctx.request_repaint();
                            continue;
                        };
                        if let Some(ev_key) = evicted {
                            resident_meta.remove(&ev_key);
                        }
                        let meta_entry = ResidentPhotoMeta {
                            exif,
                            black_level: decoded.black_level,
                            black_level_fix: decoded.black_level_fix,
                            black_level_fix_ms: decoded.black_level_fix_ms,
                            as_shot_kelvin,
                            crop_rect,
                        };
                        resident_meta.insert(slot_key.clone(), meta_entry.clone());
                        meta_entry
                    };

                    if should_abort_prefetch(
                        &req_rx,
                        &mut pending,
                        &latest_job_id,
                        baseline_job_id,
                        &evt_tx,
                        &egui_ctx,
                    ) {
                        let _ = evt_tx.send(WorkerEvent::PrefetchAborted { job_id, path });
                        egui_ctx.request_repaint();
                        continue;
                    }

                    let exif = photo_meta.exif.clone();
                    let metrics = metrics_from_meta(&photo_meta, true, black_level_fix_enabled);
                    let active_cube = cube_cache.resolve_for_exif(&exif);
                    let cube_name = cube_display_name(active_cube.as_deref());
                    let manual_dcp = selected_dcp_for_exif(&exif, &dcp_choices);
                    let resolved_dcp = dcp_cache.resolve_for_exif(&exif, manual_dcp.as_deref());
                    engine.set_cube_lut_arc(active_cube);
                    engine.set_dcp_profile_arc(resolved_dcp.profile);

                    let Ok(dev_out) = engine.develop_resident_raw_with_tone(
                        exposure_ev,
                        tone,
                        wb_temp_kelvin,
                        dst_color_space,
                        show_clip,
                        color_mode,
                    ) else {
                        let _ = evt_tx.send(WorkerEvent::PrefetchFailed { job_id, path });
                        egui_ctx.request_repaint();
                        continue;
                    };

                    if should_abort_prefetch(
                        &req_rx,
                        &mut pending,
                        &latest_job_id,
                        baseline_job_id,
                        &evt_tx,
                        &egui_ctx,
                    ) {
                        let _ = evt_tx.send(WorkerEvent::PrefetchAborted { job_id, path });
                        egui_ctx.request_repaint();
                        continue;
                    }

                    let orig_w = dev_out.width.max(1);
                    let orig_h = dev_out.height.max(1);
                    let develop_ms = dev_out.develop_ms;
                    let active_mode = dev_out.active_mode;
                    let levels = build_raw_pyramid_levels(
                        dev_out.rgba,
                        dev_out.width,
                        dev_out.height,
                        exif.orientation,
                    );
                    let pyramid_bundle =
                        build_pyramid_bundle_from_levels(&levels, max_texture_side, 1);
                    let (oriented_w, oriented_h) =
                        oriented_dims(exif.orientation, orig_w, orig_h);
                    let _ = evt_tx.send(WorkerEvent::PrefetchReady(Box::new(RawDirectPayload {
                        job_id,
                        path,
                        exif,
                        pyramid: pyramid_bundle,
                        develop_ms,
                        exposure_ev,
                        tone,
                        wb_temp_kelvin,
                        color_space: dst_color_space,
                        show_clip,
                        requested_color_mode: color_mode,
                        active_color_mode: active_mode,
                        dcp_override: resolved_dcp.dcp_override,
                        black_level_fix_enabled,
                        cube_lut_name: cube_name,
                        dcp_profile_name: resolved_dcp.file_stem,
                        dcp_error: resolved_dcp.error,
                        orig_w,
                        orig_h,
                        oriented_w,
                        oriented_h,
                        analysis: metrics,
                    })));
                    egui_ctx.request_repaint();
                }
            }
        }
    }
}

fn decode_jpeg_to_rgb(jpg_bytes: &[u8]) -> Result<(usize, usize, Vec<u8>), String> {
    let mut decoder = JpegDecoder::new(ZCursor::new(jpg_bytes));
    let pixels = decoder
        .decode()
        .map_err(|e| format!("JPEG decode error: {e:?}"))?;
    let (w, h) = decoder
        .dimensions()
        .ok_or_else(|| "JPEG decoder did not report dimensions".to_string())?;
    let cs = decoder.output_colorspace().unwrap_or(JpegColorSpace::RGB);
    let px_count = w
        .checked_mul(h)
        .ok_or_else(|| "JPEG dimensions overflow".to_string())?;

    let rgb = match cs {
        JpegColorSpace::RGB => {
            if pixels.len() < px_count * 3 {
                return Err("JPEG RGB buffer shorter than expected".to_string());
            }
            pixels
        }
        JpegColorSpace::RGBA => {
            if pixels.len() < px_count * 4 {
                return Err("JPEG RGBA buffer shorter than expected".to_string());
            }
            let mut out = Vec::with_capacity(px_count * 3);
            for chunk in pixels[..px_count * 4].chunks_exact(4) {
                out.push(chunk[0]);
                out.push(chunk[1]);
                out.push(chunk[2]);
            }
            out
        }
        JpegColorSpace::Luma => {
            if pixels.len() < px_count {
                return Err("JPEG Luma buffer shorter than expected".to_string());
            }
            let mut out = Vec::with_capacity(px_count * 3);
            for &y in &pixels[..px_count] {
                out.push(y);
                out.push(y);
                out.push(y);
            }
            out
        }
        JpegColorSpace::LumaA => {
            if pixels.len() < px_count * 2 {
                return Err("JPEG LumaA buffer shorter than expected".to_string());
            }
            let mut out = Vec::with_capacity(px_count * 3);
            for chunk in pixels[..px_count * 2].chunks_exact(2) {
                out.push(chunk[0]);
                out.push(chunk[0]);
                out.push(chunk[0]);
            }
            out
        }
        other => {
            return Err(format!("Unsupported JPEG output colorspace: {other:?}"));
        }
    };

    Ok((w, h, rgb))
}

fn oriented_dims(orientation: u16, w: usize, h: usize) -> (usize, usize) {
    match orientation {
        5 | 6 | 7 | 8 => (h, w),
        _ => (w, h),
    }
}

fn orient_point(orientation: u16, w: f32, h: f32, x: f32, y: f32) -> egui::Pos2 {
    match orientation {
        2 => egui::pos2(w - x, y),
        3 => egui::pos2(w - x, h - y),
        4 => egui::pos2(x, h - y),
        5 => egui::pos2(y, x),
        6 => egui::pos2(h - y, x),
        7 => egui::pos2(h - y, w - x),
        8 => egui::pos2(y, w - x),
        _ => egui::pos2(x, y),
    }
}

fn orient_rect(orientation: u16, w: f32, h: f32, rect: egui::Rect) -> egui::Rect {
    let p1 = orient_point(orientation, w, h, rect.min.x, rect.min.y);
    let p2 = orient_point(orientation, w, h, rect.max.x, rect.max.y);
    egui::Rect::from_two_pos(p1, p2)
}

fn orient_rgb_buffer(rgb: Vec<u8>, w: usize, h: usize, orientation: u16) -> (usize, usize, Vec<u8>) {
    if !matches!(orientation, 2..=8) {
        return (w, h, rgb);
    }
    let (ow, oh) = oriented_dims(orientation, w, h);
    if ow == 0 || oh == 0 {
        return (ow, oh, Vec::new());
    }
    let mut out = vec![0u8; ow * oh * 3];
    let row_bytes = ow * 3;

    out.par_chunks_mut(row_bytes)
        .enumerate()
        .for_each(|(dy, dst_row)| {
            for dx in 0..ow {
                let (sx, sy) = match orientation {
                    2 => (w - 1 - dx, dy),
                    3 => (w - 1 - dx, h - 1 - dy),
                    4 => (dx, h - 1 - dy),
                    5 => (dy, dx),
                    6 => (dy, h - 1 - dx),
                    7 => (w - 1 - dy, h - 1 - dx),
                    8 => (w - 1 - dy, dx),
                    _ => (dx, dy),
                };
                let src_i = (sy * w + sx) * 3;
                let dst_i = dx * 3;
                dst_row[dst_i..dst_i + 3].copy_from_slice(&rgb[src_i..src_i + 3]);
            }
        });

    (ow, oh, out)
}

fn orient_rgba_buffer(
    rgba: Vec<u8>,
    w: usize,
    h: usize,
    orientation: u16,
) -> (usize, usize, Vec<u8>) {
    if !matches!(orientation, 2..=8) {
        return (w, h, rgba);
    }
    let (ow, oh) = oriented_dims(orientation, w, h);
    if ow == 0 || oh == 0 {
        return (ow, oh, Vec::new());
    }
    let mut out = vec![0u8; ow * oh * 4];
    let row_bytes = ow * 4;

    out.par_chunks_mut(row_bytes)
        .enumerate()
        .for_each(|(dy, dst_row)| {
            for dx in 0..ow {
                let (sx, sy) = match orientation {
                    2 => (w - 1 - dx, dy),
                    3 => (w - 1 - dx, h - 1 - dy),
                    4 => (dx, h - 1 - dy),
                    5 => (dy, dx),
                    6 => (dy, h - 1 - dx),
                    7 => (w - 1 - dy, h - 1 - dx),
                    8 => (w - 1 - dy, dx),
                    _ => (dx, dy),
                };
                let src_i = (sy * w + sx) * 4;
                let dst_i = dx * 4;
                dst_row[dst_i..dst_i + 4].copy_from_slice(&rgba[src_i..src_i + 4]);
            }
        });

    (ow, oh, out)
}

fn downsample_2x_rgb(rgb: &[u8], w: usize, h: usize) -> (usize, usize, Vec<u8>) {
    let ds_w = (w / 2).max(1);
    let ds_h = (h / 2).max(1);
    let mut ds = vec![0u8; ds_w * ds_h * 3];
    for y in 0..ds_h {
        let y0 = y * 2;
        let y1 = (y0 + 1).min(h - 1);
        for x in 0..ds_w {
            let x0 = x * 2;
            let x1 = (x0 + 1).min(w - 1);
            let i00 = (y0 * w + x0) * 3;
            let i01 = (y0 * w + x1) * 3;
            let i10 = (y1 * w + x0) * 3;
            let i11 = (y1 * w + x1) * 3;
            let dst = (y * ds_w + x) * 3;
            for c in 0..3 {
                let sum = u16::from(rgb[i00 + c])
                    + u16::from(rgb[i01 + c])
                    + u16::from(rgb[i10 + c])
                    + u16::from(rgb[i11 + c])
                    + 2;
                ds[dst + c] = (sum >> 2) as u8;
            }
        }
    }
    (ds_w, ds_h, ds)
}

fn fit_downsample_rgb(
    rgb: &[u8],
    w: usize,
    h: usize,
    max_w: usize,
    max_h: usize,
) -> (usize, usize, Vec<u8>) {
    if w <= max_w && h <= max_h {
        return (w, h, rgb.to_vec());
    }
    let scale = (max_w as f32 / w as f32).min(max_h as f32 / h as f32);
    let tw = ((w as f32 * scale).round() as usize).clamp(1, max_w);
    let th = ((h as f32 * scale).round() as usize).clamp(1, max_h);
    let mut out = vec![0u8; tw * th * 3];

    for dy in 0..th {
        let sy0 = (dy * h) / th;
        let sy1 = (((dy + 1) * h + th - 1) / th).max(sy0 + 1).min(h);
        for dx in 0..tw {
            let sx0 = (dx * w) / tw;
            let sx1 = (((dx + 1) * w + tw - 1) / tw).max(sx0 + 1).min(w);
            let mut r_sum = 0u32;
            let mut g_sum = 0u32;
            let mut b_sum = 0u32;
            let mut count = 0u32;
            for sy in sy0..sy1 {
                let row_off = sy * w;
                for sx in sx0..sx1 {
                    let idx = (row_off + sx) * 3;
                    r_sum += u32::from(rgb[idx]);
                    g_sum += u32::from(rgb[idx + 1]);
                    b_sum += u32::from(rgb[idx + 2]);
                    count += 1;
                }
            }
            let dst = (dy * tw + dx) * 3;
            let half = count / 2;
            out[dst] = ((r_sum + half) / count) as u8;
            out[dst + 1] = ((g_sum + half) / count) as u8;
            out[dst + 2] = ((b_sum + half) / count) as u8;
        }
    }

    (tw, th, out)
}

fn rgb_to_rgba(rgb: &[u8]) -> Vec<u8> {
    let mut rgba = Vec::with_capacity((rgb.len() / 3) * 4);
    for px in rgb.chunks_exact(3) {
        rgba.push(px[0]);
        rgba.push(px[1]);
        rgba.push(px[2]);
        rgba.push(255);
    }
    rgba
}

fn build_color_image_from_rgba(
    size: [usize; 2],
    src_rgba: &[u8],
    src_cs: ColorSpace,
    dst_cs: ColorSpace,
) -> egui::ColorImage {
    if src_cs == dst_cs {
        egui::ColorImage::from_rgba_unmultiplied(size, src_rgba)
    } else {
        let converted = color::convert_rgba(src_rgba, src_cs, dst_cs);
        egui::ColorImage::from_rgba_unmultiplied(size, &converted)
    }
}

fn flat_matrix_to_3x3(flat: &[f32]) -> Option<[[f32; 3]; 3]> {
    if flat.len() < 9 || !flat[..9].iter().all(|v| v.is_finite()) {
        return None;
    }
    Some([
        [flat[0], flat[1], flat[2]],
        [flat[3], flat[4], flat[5]],
        [flat[6], flat[7], flat[8]],
    ])
}

fn extract_xyz_to_cam(raw: &rawler::RawImage) -> [[f32; 3]; 3] {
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

fn open_raw_source(path: &Path) -> Result<RawSource, String> {
    match RawSource::new(path) {
        Ok(src) => Ok(src),
        Err(_) => {
            let bytes = fs::read(path).map_err(|e| format!("Read error: {e}"))?;
            Ok(RawSource::new_from_shared_vec(Arc::new(bytes)).with_path(path))
        }
    }
}

fn upload_path_to_gpu_cached(
    path: &Path,
    black_level_fix_enabled: bool,
    pin: bool,
    engine: &mut FocusGpuEngine,
    resident_meta: &mut HashMap<RawSlotKey, ResidentPhotoMeta>,
) -> Result<ResidentPhotoMeta, String> {
    let rawfile = open_raw_source(path)?;
    let exif = meta::parse_nikon_metadata(rawfile.buf())?;
    let decoded = decode_raw_from_source(&rawfile, black_level_fix_enabled)?;
    let crop_rect = decoded
        .dev_params
        .crop_rect
        .unwrap_or((0, 0, decoded.width, decoded.height));
    let as_shot_kelvin =
        wb::as_shot_kelvin(decoded.dev_params.wb_coeffs, decoded.dev_params.xyz_to_cam);
    let key = RawSlotKey {
        path: path.to_path_buf(),
        black_level_fix: black_level_fix_enabled,
    };
    let evicted = engine.upload_raw_for_develop_cached(
        key.clone(),
        &decoded.data,
        decoded.width,
        decoded.height,
        decoded.dev_params,
        pin,
    )?;
    if let Some(ev_key) = evicted {
        resident_meta.remove(&ev_key);
    }
    let meta_entry = ResidentPhotoMeta {
        exif,
        black_level: decoded.black_level,
        black_level_fix: decoded.black_level_fix,
        black_level_fix_ms: decoded.black_level_fix_ms,
        as_shot_kelvin,
        crop_rect,
    };
    resident_meta.insert(key, meta_entry.clone());
    Ok(meta_entry)
}

fn detect_bayer_layout(cfa: &rawler::cfa::CFA) -> Result<BayerLayout, String> {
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
        return Err(format!("CFA '{cfa}' expected 2 Green pixels, found {}", g.len()));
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

struct DecodedRawForAnalysis {
    data: Vec<u16>,
    width: usize,
    height: usize,
    dev_params: RawDevelopParams,
    black_level: u16,
    black_level_fix: Option<BlackLevelFixResult>,
    black_level_fix_ms: Option<f64>,
}

fn decode_raw_from_source(
    rawfile: &RawSource,
    black_level_fix_enabled: bool,
) -> Result<DecodedRawForAnalysis, String> {
    let decoder =
        rawler::get_decoder(rawfile).map_err(|e| format!("RAW decoder init failed: {e}"))?;
    let raw = decoder
        .raw_image(rawfile, &RawDecodeParams::default(), false)
        .map_err(|e| format!("RAW decode failed: {e}"))?;

    let cam_to_xyz_norm = raw.cam_to_xyz_normalized();
    let xyz_to_cam = extract_xyz_to_cam(&raw);
    let wb_coeffs = raw.wb_coeffs;
    let width = raw.width;
    let height = raw.height;
    let cpp = raw.cpp;
    if cpp != 1 {
        return Err(format!(
            "Unsupported RAW channel layout (cpp={cpp}); showing embedded JPEG"
        ));
    }
    let clean_make = raw.camera.clean_make.clone();
    let clean_model = raw.camera.clean_model.clone();
    let layout = detect_bayer_layout(&raw.camera.cfa)?;
    let black_opt = (!raw.blacklevel.levels.is_empty()).then(|| raw.blacklevel.as_bayer_array());
    let black_f32 = black_opt.unwrap_or([0.0; 4]);
    if raw.whitelevel.0.is_empty() {
        return Err("RAW metadata missing whitelevel".to_string());
    }
    let white_f32 = raw.whitelevel.as_bayer_array();
    let crop_area = raw.crop_area.map(|r| (r.p.x, r.p.y, r.d.w, r.d.h));

    let mut data = match raw.data {
        RawImageData::Integer(buf) => buf,
        RawImageData::Float(_) => {
            return Err("Expected RawImageData::Integer(u16), got Float".to_string());
        }
    };

    let black_level =
        black_level_fix::green_black_level_or_default(black_opt, layout.g1, layout.g2);
    let (black_level_fix, black_level_fix_ms) = if black_level_fix_enabled
        && rawpicker::meta::quirks::quirks_for(&clean_make, &clean_model).black_level_notch_fix
    {
        let t_bl = Instant::now();
        let res = black_level_fix::fix_black_level_in_place(&mut data, width, height, black_level);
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
    Ok(DecodedRawForAnalysis {
        data,
        width,
        height,
        dev_params,
        black_level,
        black_level_fix,
        black_level_fix_ms,
    })
}

fn build_focus_af_box(
    exif: &NikonExifSummary,
    crop_rect: (usize, usize, usize, usize),
) -> Option<focus::AfBox> {
    // Never pass an AF box when FocusMode::Manual
    if exif.focus_mode == FocusMode::Manual {
        None
    } else if exif.vendor == Vendor::Sony {
        let dims_ok = exif
            .focus_frame_dims
            .is_none_or(|(fw, fh)| (fw as usize, fh as usize) == (crop_rect.2, crop_rect.3));
        if !dims_ok {
            None
        } else {
            exif.af_box.map(|ab| {
                let sx = if ab.af_image_w > 0 {
                    crop_rect.2 as f64 / ab.af_image_w as f64
                } else {
                    1.0
                };
                let sy = if ab.af_image_h > 0 {
                    crop_rect.3 as f64 / ab.af_image_h as f64
                } else {
                    1.0
                };
                let cx = ab.x as f64 * sx;
                let cy = ab.y as f64 * sy;
                let w = ab.w as f64 * sx;
                let h = ab.h as f64 * sy;
                if w < 192.0 || h < 192.0 {
                    let crop_w = crop_rect.2 as f64;
                    let crop_h = crop_rect.3 as f64;
                    let ew = w.max(192.0).min(crop_w);
                    let eh = h.max(192.0).min(crop_h);
                    let x0 = (cx - ew * 0.5).clamp(0.0, (crop_w - ew).max(0.0));
                    let y0 = (cy - eh * 0.5).clamp(0.0, (crop_h - eh).max(0.0));
                    focus::AfBox {
                        cx: x0 + ew * 0.5,
                        cy: y0 + eh * 0.5,
                        w: ew,
                        h: eh,
                    }
                } else {
                    focus::AfBox { cx, cy, w, h }
                }
            })
        }
    } else {
        exif.af_box.map(|ab| {
            let sx = if ab.af_image_w > 0 {
                crop_rect.2 as f64 / ab.af_image_w as f64
            } else {
                1.0
            };
            let sy = if ab.af_image_h > 0 {
                crop_rect.3 as f64 / ab.af_image_h as f64
            } else {
                1.0
            };
            focus::AfBox {
                cx: ab.x as f64 * sx,
                cy: ab.y as f64 * sy,
                w: ab.w as f64 * sx,
                h: ab.h as f64 * sy,
            }
        })
    }
}

fn has_supported_raw_ext(path: &Path) -> bool {
    path.extension()
        .and_then(|e| e.to_str())
        .is_some_and(|ext| {
            ext.eq_ignore_ascii_case("nef")
                || ext.eq_ignore_ascii_case("arw")
                || ext.eq_ignore_ascii_case("cr2")
                || ext.eq_ignore_ascii_case("cr3")
                || ext.eq_ignore_ascii_case("orf")
        })
}

fn is_supported_raw_file(path: &Path) -> bool {
    has_supported_raw_ext(path) && path.is_file()
}

fn scan_raw_files(folder: &Path) -> Result<Vec<PathBuf>, String> {
    let entries = fs::read_dir(folder)
        .map_err(|e| format!("Failed to read folder '{}': {e}", folder.display()))?;
    let mut files = Vec::new();
    for entry_res in entries {
        if let Ok(entry) = entry_res {
            let path = entry.path();
            if !has_supported_raw_ext(&path) {
                continue;
            }
            let is_file = match entry.file_type() {
                Ok(ft) if ft.is_file() => true,
                Ok(ft) if ft.is_dir() => false,
                _ => path.is_file(),
            };
            if is_file {
                files.push(path);
            }
        }
    }
    files.sort_by(|a, b| {
        let an = a.file_name().and_then(|s| s.to_str()).unwrap_or("");
        let bn = b.file_name().and_then(|s| s.to_str()).unwrap_or("");
        match an.to_ascii_lowercase().cmp(&bn.to_ascii_lowercase()) {
            CmpOrdering::Equal => an.cmp(bn),
            ord => ord,
        }
    });
    Ok(files)
}

fn find_matching_file(files: &[PathBuf], target: &Path) -> Option<usize> {
    let canon_target = fs::canonicalize(target).ok();
    files.iter().position(|p| {
        if p == target {
            return true;
        }
        if let Some(ref ct) = canon_target {
            if let Ok(cp) = fs::canonicalize(p) {
                if &cp == ct {
                    return true;
                }
            }
        }
        p.file_name().is_some() && p.file_name() == target.file_name()
    })
}

fn resolve_cli_arg(arg: Option<PathBuf>) -> (Option<PathBuf>, Option<PathBuf>) {
    let Some(path) = arg else {
        return (None, None);
    };
    if path.is_dir() {
        return (Some(path), None);
    }
    if path.is_file() {
        let parent = path
            .parent()
            .filter(|p| !p.as_os_str().is_empty())
            .map(Path::to_path_buf)
            .unwrap_or_else(|| PathBuf::from("."));
        return (Some(parent), Some(path));
    }
    (None, Some(path))
}

fn aperture_gauge_t(f_number: f64, onset_n_eff: f64) -> f32 {
    let f_min = 0.25 * onset_n_eff;
    let f_max = 4.00 * onset_n_eff;
    if !f_number.is_finite() || !onset_n_eff.is_finite() || onset_n_eff <= 0.0 {
        return 0.0;
    }
    ((f_number.clamp(f_min, f_max).ln() - f_min.ln()) / (f_max.ln() - f_min.ln())) as f32
}

fn format_optics_aperture_tooltip(opt: &optics::OpticsReport) -> String {
    let mut tip_lines = Vec::new();
    if opt.effective_source == optics::EffectiveApertureSource::NominalOnly {
        tip_lines.push(format!("Nominal: f/{:.1} (nom)", opt.effective_f_number));
    } else if let Some(nom) = opt
        .nominal_f_number
        .filter(|n| (n - opt.effective_f_number).abs() > 0.05)
    {
        tip_lines.push(format!(
            "Nominal: f/{nom:.1} \u{00B7} Effective: f/{:.1} ({})",
            opt.effective_f_number,
            opt.effective_source.short_tag()
        ));
    } else {
        tip_lines.push(format!(
            "Effective: f/{:.1} ({})",
            opt.effective_f_number,
            opt.effective_source.short_tag()
        ));
    }
    if let Some(airy_px) = opt.airy_disk_px {
        tip_lines.push(format!(
            "Airy disk: {:.1} \u{00B5}m ({airy_px:.1} px)",
            opt.airy_disk_um
        ));
    } else {
        tip_lines.push(format!("Airy disk: {:.1} \u{00B5}m", opt.airy_disk_um));
    }
    let (limit_4k, limit_web) = optics::output_diffraction_limits(opt.sensor_width_mm);
    if let Some(th) = opt.body_thresholds {
        tip_lines.push(format!(
            "100% zones: Clear \u{2264} f/{:.1} \u{00B7} Softening f/{:.1}\u{2013}f/{:.1} \u{00B7} Soft > f/{:.1}",
            th.onset_n_eff, th.onset_n_eff, th.soft_n_eff, th.soft_n_eff
        ));
        tip_lines.push(format!(
            "Diffraction limits: 100% \u{2264} f/{:.1} \u{00B7} 4K \u{2264} f/{limit_4k:.1} \u{00B7} Web \u{2264} f/{limit_web:.1}",
            th.onset_n_eff
        ));
        let f_min = 0.25 * th.onset_n_eff;
        let f_max = 4.00 * th.onset_n_eff;
        if opt.effective_f_number < f_min {
            tip_lines.push(format!(
                "Note: wider than gauge scale (< f/{f_min:.1})"
            ));
        } else if opt.effective_f_number > f_max {
            tip_lines.push(format!(
                "Note: beyond gauge scale (> f/{f_max:.1})"
            ));
        }
    } else {
        tip_lines.push(format!(
            "Diffraction limits: 4K \u{2264} f/{limit_4k:.1} \u{00B7} Web \u{2264} f/{limit_web:.1}"
        ));
    }
    tip_lines.push(format!(
        "4K output: {} \u{00B7} Phone/Web: {}",
        opt.sharpness_4k.label(),
        opt.sharpness_phone.label()
    ));
    tip_lines.join("\n")
}

fn format_optics_dof_tooltip(opt: &optics::OpticsReport, is_est_mag: bool) -> Option<String> {
    if opt.shot_balanced_dof_mm.is_some() {
        let mut lines = vec![format!(
            "Diffraction-balanced macro DoF \u{00B7} Flat-port UW (n={:.3})",
            optics::WATER_REFRACTIVE_INDEX
        )];
        if is_est_mag {
            lines.push(
                "Estimated from FocusDistance using lens MOD/max-mag focus-breathing model (\u{00B1}10\u{2013}15% uncertainty)"
                    .to_owned(),
            );
        }
        Some(lines.join("\n"))
    } else if opt.standard_dof.is_some() {
        Some(format!(
            "Standard Circle-of-Confusion DoF (CoC = 0.03 mm \u{00D7} sensor_width / 36 mm)\nAssumes flat-port UW (n={:.3}); dome-port or air shots differ",
            optics::WATER_REFRACTIVE_INDEX
        ))
    } else {
        None
    }
}

fn can_accept_folder_drop(
    files_empty: bool,
    view_mode: ViewMode,
    has_modal_open: bool,
) -> bool {
    !has_modal_open && (files_empty || view_mode == ViewMode::Grid)
}

#[derive(Debug, Clone, PartialEq, Eq)]
enum DroppedPathsResolution {
    Open(ui::file_dialog::OpenRawSelection),
    Unsupported,
    Empty,
}

fn resolve_dropped_paths(paths: &[PathBuf]) -> DroppedPathsResolution {
    if paths.is_empty() {
        return DroppedPathsResolution::Empty;
    }
    if let Some(dir) = paths.iter().find(|p| p.is_dir()) {
        return DroppedPathsResolution::Open(ui::file_dialog::OpenRawSelection {
            folder: dir.clone(),
            selected_file: None,
        });
    }
    if let Some((folder, file)) = paths.iter().find_map(|p| {
        if p.is_file() && is_supported_raw_file(p) {
            ui::file_dialog::folder_from_picked_file(p).map(|folder| (folder, p.clone()))
        } else {
            None
        }
    }) {
        return DroppedPathsResolution::Open(ui::file_dialog::OpenRawSelection {
            folder,
            selected_file: Some(file),
        });
    }
    DroppedPathsResolution::Unsupported
}

fn main() {
    let arg1 = env::args_os().nth(1).map(PathBuf::from);
    let (initial_folder, initial_file) = resolve_cli_arg(arg1);

    let native_options = eframe::NativeOptions {
        renderer: eframe::Renderer::Wgpu,
        viewport: egui::ViewportBuilder::default()
            .with_inner_size([1440.0, 900.0])
            .with_title("rawpicker — RAW Focus Culling")
            .with_drag_and_drop(true),
        wgpu_options: eframe::egui_wgpu::WgpuConfiguration {
            wgpu_setup: eframe::egui_wgpu::WgpuSetup::CreateNew(
                eframe::egui_wgpu::WgpuSetupCreateNew {
                    device_descriptor: Arc::new(|adapter| {
                        let base_limits =
                            if adapter.get_info().backend == eframe::wgpu::Backend::Gl {
                                eframe::wgpu::Limits::downlevel_webgl2_defaults()
                            } else {
                                eframe::wgpu::Limits::default()
                            };
                        eframe::wgpu::DeviceDescriptor {
                            label: Some("egui wgpu device"),
                            required_features: eframe::wgpu::Features::default(),
                            required_limits: eframe::wgpu::Limits {
                                max_texture_dimension_2d: adapter
                                    .limits()
                                    .max_texture_dimension_2d,
                                ..base_limits
                            },
                            experimental_features:
                                eframe::wgpu::ExperimentalFeatures::disabled(),
                            memory_hints: eframe::wgpu::MemoryHints::default(),
                            trace: eframe::wgpu::Trace::Off,
                        }
                    }),
                    ..Default::default()
                },
            ),
            ..Default::default()
        },
        ..Default::default()
    };

    if let Err(err) = eframe::run_native(
        "rawpicker",
        native_options,
        Box::new(move |cc| Ok(Box::new(RawPickerApp::new(cc, initial_folder, initial_file)))),
    ) {
        eprintln!("Failed to launch rawpicker_gui: {err}");
        std::process::exit(1);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn bl_fix_card_shows_only_when_bl_fix_triggered() {
        let applied = BlackLevelFixResult {
            applied: true,
            pixels_fixed: 42,
            ..Default::default()
        };
        let not_needed = BlackLevelFixResult {
            applied: false,
            pixels_fixed: 0,
            ..Default::default()
        };

        assert!(should_show_bl_fix_card(true, true, Some(&applied)));
        assert!(!should_show_bl_fix_card(true, true, Some(&not_needed)));
        assert!(!should_show_bl_fix_card(true, true, None));
        assert!(!should_show_bl_fix_card(true, false, Some(&applied)));
        assert!(!should_show_bl_fix_card(false, true, Some(&applied)));
    }

    #[test]
    fn export_fixed_nef_button_is_centered_and_has_no_ellipsis() {
        assert_eq!(EXPORT_FIXED_NEF_BUTTON_LABEL, "\u{2193} Export Fixed NEF");
        assert!(!EXPORT_FIXED_NEF_BUTTON_LABEL.contains("..."));
        assert!(!EXPORT_FIXED_NEF_BUTTON_LABEL.contains('\u{2026}'));

        let ctx = egui::Context::default();
        ui::theme::apply_obsidian_theme(&ctx);
        let mut btn_rect = egui::Rect::NOTHING;
        let output = ctx.run(egui::RawInput::default(), |ctx| {
            egui::CentralPanel::default().show(ctx, |ui| {
                ui.set_max_width(300.0);
                ui::widgets::studio_amber_card_frame().show(ui, |ui| {
                    ui.set_min_width(ui.available_width());
                    btn_rect = render_export_fixed_nef_button(ui, true).rect;
                });
            });
        });

        let mut text_rect = None;
        for clipped in &output.shapes {
            if let egui::Shape::Text(text_shape) = &clipped.shape {
                if text_shape.galley.text() == EXPORT_FIXED_NEF_BUTTON_LABEL {
                    text_rect = Some(egui::Rect::from_min_size(
                        text_shape.pos,
                        text_shape.galley.size(),
                    ));
                }
            }
        }

        let text_rect = text_rect.expect("Export Fixed NEF text shape should be painted");
        let dx = (text_rect.center().x - btn_rect.center().x).abs();
        let dy = (text_rect.center().y - btn_rect.center().y).abs();
        assert!(
            dx <= 1.5,
            "expected button label to be horizontally centered (dx={dx:.2}, text={text_rect:?}, btn={btn_rect:?})"
        );
        assert!(
            dy <= 1.5,
            "expected button label to be vertically centered (dy={dy:.2}, text={text_rect:?}, btn={btn_rect:?})"
        );
    }

    #[test]
    fn nikon_3d_tracking_color_reflects_focus_result_and_afc_remains_red() {
        let emerald = egui::Color32::from_rgb(16, 185, 129);
        let nikon_red = egui::Color32::from_rgb(239, 68, 68);

        let base_3d = NikonExifSummary {
            vendor: Vendor::Nikon,
            focus_mode: FocusMode::AfC,
            af_area_mode: Some(AfAreaMode::Tracking3D),
            ..Default::default()
        };

        let focused = NikonExifSummary {
            focus_result: FocusResult::Focus,
            ..base_3d.clone()
        };
        assert_eq!(vendor_af_primary_color(&focused), emerald);

        let oof = NikonExifSummary {
            focus_result: FocusResult::OutOfFocus,
            ..base_3d.clone()
        };
        assert_eq!(vendor_af_primary_color(&oof), nikon_red);

        let not_recorded = NikonExifSummary {
            focus_result: FocusResult::NotRecorded,
            ..base_3d
        };
        assert_eq!(vendor_af_primary_color(&not_recorded), nikon_red);

        let afc_non_3d = NikonExifSummary {
            vendor: Vendor::Nikon,
            focus_mode: FocusMode::AfC,
            af_area_mode: Some(AfAreaMode::Single),
            focus_result: FocusResult::Focus,
            ..Default::default()
        };
        assert_eq!(vendor_af_primary_color(&afc_non_3d), nikon_red);
    }

    #[test]
    fn aperture_gauge_t_maps_symmetric_body_window() {
        for pitch_um in [3.31_f64, 4.35, 8.49] {
            let th = optics::body_thresholds_100pct(pitch_um);
            let t_min = aperture_gauge_t(0.25 * th.onset_n_eff, th.onset_n_eff);
            let t_onset = aperture_gauge_t(th.onset_n_eff, th.onset_n_eff);
            let t_soft = aperture_gauge_t(th.soft_n_eff, th.onset_n_eff);
            let t_max = aperture_gauge_t(4.00 * th.onset_n_eff, th.onset_n_eff);

            assert!((t_min - 0.0).abs() < 1e-6, "pitch={pitch_um}: t_min={t_min}");
            assert!((t_onset - 0.5).abs() < 1e-6, "pitch={pitch_um}: t_onset={t_onset}");
            assert!((t_soft - 0.75).abs() < 1e-6, "pitch={pitch_um}: t_soft={t_soft}");
            assert!((t_max - 1.0).abs() < 1e-6, "pitch={pitch_um}: t_max={t_max}");

            assert_eq!(aperture_gauge_t(0.10 * th.onset_n_eff, th.onset_n_eff), 0.0);
            assert_eq!(aperture_gauge_t(8.00 * th.onset_n_eff, th.onset_n_eff), 1.0);
        }

        assert_eq!(aperture_gauge_t(f64::NAN, 8.0), 0.0);
        assert_eq!(aperture_gauge_t(8.0, 0.0), 0.0);
        assert_eq!(aperture_gauge_t(8.0, f64::INFINITY), 0.0);
    }

    #[test]
    fn can_accept_folder_drop_only_on_welcome_and_grid_without_modals() {
        // Welcome page (files_empty = true) accepts drops regardless of ViewMode when no modal is open.
        assert!(can_accept_folder_drop(true, ViewMode::Single, false));
        assert!(can_accept_folder_drop(true, ViewMode::Grid, false));
        // Grid page accepts drops when no modal is open.
        assert!(can_accept_folder_drop(false, ViewMode::Grid, false));
        // Detail/Single page rejects drops when photos are loaded.
        assert!(!can_accept_folder_drop(false, ViewMode::Single, false));
        // Any open modal disables drops everywhere.
        assert!(!can_accept_folder_drop(true, ViewMode::Single, true));
        assert!(!can_accept_folder_drop(true, ViewMode::Grid, true));
        assert!(!can_accept_folder_drop(false, ViewMode::Grid, true));
        assert!(!can_accept_folder_drop(false, ViewMode::Single, true));
    }

    #[test]
    fn resolve_dropped_paths_handles_dirs_raw_files_unsupported_and_empty() {
        use std::time::{SystemTime, UNIX_EPOCH};

        let nanos = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .unwrap()
            .as_nanos();
        let root = std::env::temp_dir().join(format!(
            "rawpicker_dnd_test_{}_{nanos}",
            std::process::id()
        ));
        let sub_dir = root.join("shoot_01");
        fs::create_dir_all(&sub_dir).unwrap();

        let nef_file = root.join("DSC_0001.NEF");
        let txt_file = root.join("notes.txt");
        let missing = root.join("missing_folder");
        fs::write(&nef_file, b"stub").unwrap();
        fs::write(&txt_file, b"hello").unwrap();

        assert_eq!(resolve_dropped_paths(&[]), DroppedPathsResolution::Empty);

        // Single directory opens directly in Grid mode (selected_file: None).
        assert_eq!(
            resolve_dropped_paths(&[sub_dir.clone()]),
            DroppedPathsResolution::Open(ui::file_dialog::OpenRawSelection {
                folder: sub_dir.clone(),
                selected_file: None,
            })
        );

        // Directory is preferred even if a supported RAW file appears earlier in the drop list.
        assert_eq!(
            resolve_dropped_paths(&[nef_file.clone(), sub_dir.clone()]),
            DroppedPathsResolution::Open(ui::file_dialog::OpenRawSelection {
                folder: sub_dir.clone(),
                selected_file: None,
            })
        );

        // Supported RAW file falls back to opening its parent folder and selecting that file.
        assert_eq!(
            resolve_dropped_paths(&[txt_file.clone(), nef_file.clone()]),
            DroppedPathsResolution::Open(ui::file_dialog::OpenRawSelection {
                folder: root.clone(),
                selected_file: Some(nef_file.clone()),
            })
        );

        // Unsupported file or non-existent path resolves to Unsupported.
        assert_eq!(
            resolve_dropped_paths(&[txt_file.clone()]),
            DroppedPathsResolution::Unsupported
        );
        assert_eq!(
            resolve_dropped_paths(&[missing]),
            DroppedPathsResolution::Unsupported
        );

        let _ = fs::remove_dir_all(&root);
    }

    #[test]
    fn optics_tooltips_include_numeric_diffraction_limits_and_flat_port_uw_disclosure() {
        let non_macro_input = optics::OpticsInput {
            vendor: rawpicker::meta::quirks::Vendor::Nikon,
            model: Some("NIKON Z 8"),
            lens_model: Some("NIKKOR Z 24-50mm f/4-6.3"),
            f_number: Some(6.3),
            sony_f_number_2: None,
            focal_length_mm: Some(50.0),
            focal_length_35mm: Some(50.0),
            sony_focus_position2: None,
            focus_distance_m: Some(7.37),
            is_infinity: false,
            image_width_px: 8256,
            image_height_px: Some(5504),
            focal_plane_diagonal_mm: None,
            focal_plane_x_res_ppmm: None,
            sensor_pixel_pitch_um: None,
            olympus_effective_aperture_ratio: None,
            medium: optics::Medium::Underwater,
            wet_lens: optics::WetLensDiopter::None,
        };
        let non_macro = optics::analyze_optics(&non_macro_input).expect("non-macro optics");
        let ap_tip = format_optics_aperture_tooltip(&non_macro);
        assert!(
            ap_tip.contains("Diffraction limits: 100% \u{2264} f/7.9 \u{00B7} 4K \u{2264} f/14.0 \u{00B7} Web \u{2264} f/22.0"),
            "unexpected aperture tooltip: {ap_tip}"
        );
        let dof_tip = format_optics_dof_tooltip(&non_macro, true).expect("std dof tooltip");
        assert!(dof_tip.contains("flat-port UW (n=1.333)"), "dof_tip={dof_tip}");
        assert!(dof_tip.contains("dome-port or air shots differ"), "dof_tip={dof_tip}");

        let macro_input = optics::OpticsInput {
            lens_model: Some("NIKKOR Z MC 105mm f/2.8 VR S"),
            f_number: Some(16.0),
            focal_length_mm: Some(105.0),
            focal_length_35mm: Some(105.0),
            focus_distance_m: Some(0.29),
            ..non_macro_input
        };
        let macro_opt = optics::analyze_optics(&macro_input).expect("macro optics");
        let macro_dof_tip =
            format_optics_dof_tooltip(&macro_opt, false).expect("macro dof tooltip");
        assert!(
            macro_dof_tip.contains("Flat-port UW (n=1.333)"),
            "macro_dof_tip={macro_dof_tip}"
        );
        assert!(!macro_dof_tip.contains("uncertainty"));

        let macro_dof_est_tip =
            format_optics_dof_tooltip(&macro_opt, true).expect("macro est dof tooltip");
        assert!(macro_dof_est_tip.contains("Flat-port UW (n=1.333)"));
        assert!(macro_dof_est_tip.contains("uncertainty"));
    }

    #[test]
    fn parse_tone_input_handles_units_clamping_and_invalid_strings() {
        // Temp (Kelvin)
        assert_eq!(parse_tone_input(ToneInputField::Temp, "5600"), Some(5600.0));
        assert_eq!(parse_tone_input(ToneInputField::Temp, "5600K"), Some(5600.0));
        assert_eq!(parse_tone_input(ToneInputField::Temp, " 5600 k "), Some(5600.0));
        assert_eq!(parse_tone_input(ToneInputField::Temp, "5500.6"), Some(5501.0));
        assert_eq!(parse_tone_input(ToneInputField::Temp, "500"), Some(wb::WB_TEMP_MIN_K));
        assert_eq!(parse_tone_input(ToneInputField::Temp, "99999K"), Some(wb::WB_TEMP_MAX_K));

        // Exposure (EV)
        assert_eq!(parse_tone_input(ToneInputField::Exposure, "+0.35"), Some(0.35));
        assert_eq!(parse_tone_input(ToneInputField::Exposure, "-1.25 EV"), Some(-1.25));
        assert_eq!(parse_tone_input(ToneInputField::Exposure, "0.333ev"), Some(0.33));
        assert_eq!(parse_tone_input(ToneInputField::Exposure, "-0.00"), Some(0.0));
        assert_eq!(parse_tone_input(ToneInputField::Exposure, "9.0"), Some(5.0));
        assert_eq!(parse_tone_input(ToneInputField::Exposure, "-9.0"), Some(-5.0));

        // Tone -100..=100 sliders
        for field in [
            ToneInputField::Contrast,
            ToneInputField::Highlights,
            ToneInputField::Shadows,
            ToneInputField::Whites,
            ToneInputField::Blacks,
        ] {
            assert_eq!(parse_tone_input(field, "-42"), Some(-42.0));
            assert_eq!(parse_tone_input(field, "150"), Some(100.0));
            assert_eq!(parse_tone_input(field, "-150"), Some(-100.0));
            assert_eq!(parse_tone_input(field, "-0"), Some(0.0));
        }

        // Invalid strings (including multi-byte UTF-8)
        for bad in ["", "   ", "K", "EV", "abc", "NaN", "inf", "-inf", "5000\u{2103}"] {
            assert_eq!(parse_tone_input(ToneInputField::Temp, bad), None, "bad={bad}");
            assert_eq!(parse_tone_input(ToneInputField::Exposure, bad), None, "bad={bad}");
            assert_eq!(parse_tone_input(ToneInputField::Contrast, bad), None, "bad={bad}");
        }
    }

    #[test]
    fn exact_scale_key_distinguishes_wb_temp_kelvin() {
        let base = ExactScaleKey {
            path: PathBuf::from("DSC_0001.NEF"),
            display_source: DisplaySource::GpuRaw,
            target_w: 1920,
            target_h: 1280,
            color_space: ColorSpace::Srgb,
            exposure_ev_bits: 0.0f32.to_bits(),
            tone_bits: tone_bits(ToneAdjustments::default()),
            wb_temp_kelvin_bits: None,
            show_clip: false,
            color_mode: DevelopColorMode::Auto,
            dcp_override: None,
            black_level_fix_enabled: true,
        };
        let k5500 = ExactScaleKey {
            wb_temp_kelvin_bits: opt_f32_bits(Some(5500.0)),
            ..base.clone()
        };
        let k6500 = ExactScaleKey {
            wb_temp_kelvin_bits: opt_f32_bits(Some(6500.0)),
            ..base.clone()
        };
        assert_ne!(base, k5500);
        assert_ne!(k5500, k6500);
    }

    #[test]
    fn flat_matrix_to_3x3_reshapes_and_rejects_invalid() {
        let flat = [
            0.8691f32, -0.2738, -0.0725, -0.4535, 1.2421, 0.2367, -0.0882, 0.1725, 0.6540,
        ];
        assert_eq!(
            flat_matrix_to_3x3(&flat),
            Some([
                [0.8691, -0.2738, -0.0725],
                [-0.4535, 1.2421, 0.2367],
                [-0.0882, 0.1725, 0.6540],
            ])
        );

        // 4-channel (12-element) matrix takes first 9 row-major entries cleanly
        let flat12 = [
            1.0f32, 2.0, 3.0, 4.0, 5.0, 6.0, 7.0, 8.0, 9.0, 10.0, 11.0, 12.0,
        ];
        assert_eq!(
            flat_matrix_to_3x3(&flat12),
            Some([[1.0, 2.0, 3.0], [4.0, 5.0, 6.0], [7.0, 8.0, 9.0]])
        );

        // Reject short slices and non-finite entries
        assert_eq!(flat_matrix_to_3x3(&flat[..8]), None);
        assert_eq!(flat_matrix_to_3x3(&[]), None);
        let mut with_nan = flat;
        with_nan[4] = f32::NAN;
        assert_eq!(flat_matrix_to_3x3(&with_nan), None);
        let mut with_inf = flat;
        with_inf[8] = f32::INFINITY;
        assert_eq!(flat_matrix_to_3x3(&with_inf), None);
    }

    #[test]
    fn orient_rgba_buffer_zero_copy_identity_and_rotations() {
        // 2x3 image: pixels labeled by (x, y) = [x, y, 0, 255]
        let src: Vec<u8> = vec![
            0, 0, 0, 255, 1, 0, 0, 255, // row 0
            0, 1, 0, 255, 1, 1, 0, 255, // row 1
            0, 2, 0, 255, 1, 2, 0, 255, // row 2
        ];
        let src_ptr = src.as_ptr();
        let (ow, oh, out1) = orient_rgba_buffer(src.clone(), 2, 3, 1);
        assert_eq!((ow, oh), (2, 3));
        assert_eq!(out1, src);

        // Passing owned Vec directly with orientation 1 moves without reallocating.
        let (_, _, moved) = orient_rgba_buffer(src, 2, 3, 1);
        assert_eq!(moved.as_ptr(), src_ptr);

        // Orientation 6 (90 deg CW): dims 2x3 -> 3x2, (dx, dy) reads (sx=dy, sy=h-1-dx).
        let (ow6, oh6, out6) = orient_rgba_buffer(moved.clone(), 2, 3, 6);
        assert_eq!((ow6, oh6), (3, 2));
        assert_eq!(
            out6,
            vec![
                0, 2, 0, 255, 0, 1, 0, 255, 0, 0, 0, 255, // dy=0 -> sx=0, sy=2,1,0
                1, 2, 0, 255, 1, 1, 0, 255, 1, 0, 0, 255, // dy=1 -> sx=1, sy=2,1,0
            ]
        );

        // Orientation 3 (180 deg): dims 2x3 -> 2x3.
        let (ow3, oh3, out3) = orient_rgba_buffer(moved, 2, 3, 3);
        assert_eq!((ow3, oh3), (2, 3));
        assert_eq!(
            out3,
            vec![
                1, 2, 0, 255, 0, 2, 0, 255,
                1, 1, 0, 255, 0, 1, 0, 255,
                1, 0, 0, 255, 0, 0, 0, 255,
            ]
        );
    }

    #[test]
    fn filmstrip_visible_range_virtualizes_with_overscan_and_bounds() {
        // Empty and invalid step
        assert_eq!(filmstrip_visible_range(0.0, 500.0, 120.0, 0, 4), 0..0);
        assert_eq!(filmstrip_visible_range(0.0, 500.0, 0.0, 100, 4), 0..0);

        // Viewport showing ~4 cards at the start of a 2000-photo folder
        let r0 = filmstrip_visible_range(0.0, 480.0, 120.0, 2000, 4);
        assert_eq!(r0, 0..9);

        // Viewport scrolled to middle (x = 12000..12600 -> cards 100..105)
        let r_mid = filmstrip_visible_range(12000.0, 12600.0, 120.0, 2000, 4);
        assert_eq!(r_mid, 96..110);

        // Clamped at the end of list
        let r_end = filmstrip_visible_range(239_400.0, 240_500.0, 120.0, 2000, 4);
        assert_eq!(r_end, 1991..2000);
    }
}
