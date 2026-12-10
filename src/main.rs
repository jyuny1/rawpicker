#![cfg_attr(not(debug_assertions), windows_subsystem = "windows")]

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
use rawler::rawsource::RawSource;
use rayon::prelude::*;
use zune_jpeg::zune_core::bytestream::ZCursor;
use zune_jpeg::zune_core::colorspace::ColorSpace as JpegColorSpace;
use zune_jpeg::JpegDecoder;

use rawpicker::black_level_fix::{self, BlackLevelFixResult};
use rawpicker::cache_policy::{
    self, CacheBudgetPolicy, PrefetchTarget, DEFAULT_TYPICAL_GPU_SLOT_BYTES,
};
use rawpicker::color::{self, ColorSpace};
use rawpicker::cube_lut::{self, CubeInputSpace, CubeLut, CubeLutEntry};
use rawpicker::dcp::{self, DcpProfile};
use rawpicker::dcp_library::{
    self, DetectedAdobeSource, ImportOptions, ImportProgress, ImportSource, ImportSummary,
};
use rawpicker::decode::{self, DecodeOutcome, DecodePool, DecodePriority};
use rawpicker::export_jpg::{self, ExportJpgOptions, ResizeLongEdge};
use rawpicker::focus::{self, FocusParams, Order, ReferenceStats};
use rawpicker::focus_gpu::{DevelopColorMode, FocusGpuEngine, ToneAdjustments};
use rawpicker::focus_overlay;
use rawpicker::gdrive::{
    execute_backup_plan, import_client_secret_file, load_client_config, load_saved_account_status,
    open_browser, run_installed_app_oauth, run_preflight, AccountStatus, BackupPlan,
    BackupPlanRequest, BackupRunSummary, BackupScope, GDriveClient, GDriveWorkerEvent,
};
use rawpicker::gpu_raw::export::{GpuExportEngine, GpuExportRequest};
use rawpicker::gpu_raw::{GpuRawPaintCallback, GpuRawShared};
use rawpicker::meta::{
    self, caps_for_vendor_model, frame as meta_frame, vendor_from_make, AfAreaMode,
    AfRegion, CameraCaps, FocusMode, FocusResult, NikonExifSummary, NormRect, Vendor,
};
use rawpicker::move_picked::{
    execute_move_picked, execute_undo_batch, is_already_picked_subfolder,
    open_folder_in_file_manager, scan_companions, BatchMoveManifest, CompanionScan,
    MoveBatchSummary, MoveConfig, MoveProgress, PickedCandidate, UndoResult, PICKED_SUBFOLDER_NAME,
};
use rawpicker::nef_writer::{self, NefExportReport};
use rawpicker::optics;
use rawpicker::prefs::{
    load_prefs, save_prefs, CollisionPolicy, MoveMode, PersistedLutSelection, UserPrefs,
};
use rawpicker::triage::{
    load_folder_triage, save_folder_triage, FolderTriageState, PhotoSettings, TriageMark,
};
use rawpicker::viewer;
use rawpicker::wb;

const SIDE_PANEL_WIDTH: f32 = ui::theme::INSPECTOR_WIDTH;
const BOTTOM_PANEL_HEIGHT: f32 = ui::theme::FILMSTRIP_HEIGHT;
const DEFAULT_HEATMAP_OPACITY: f32 = 0.45;
const HEATMAP_SE_GATED: f64 = 0.08;
const HEATMAP_SE_KEEP: f64 = 0.15;
/// Long edge (px) of the 3B-A focus overlay texture.
const FOCUS_OVERLAY_LONG_EDGE: usize = 1600;

const THUMB_MAX_W: usize = 240;
const THUMB_MAX_H: usize = 180;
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
    exif_line: String,
}

#[derive(Clone, Copy, Debug, Default)]
struct PhotoBadge {
    bl_fix_applied: bool,
    is_manual: bool,
}

struct ThumbBatchRequest {
    batch_gen: u64,
    items: Vec<(usize, PathBuf)>,
    compute_folder_size: bool,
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
    ComputeFocusHeatmap {
        job_id: u64,
        path: PathBuf,
        black_level_fix_enabled: bool,
        exif: Option<NikonExifSummary>,
    },
    ReleaseFocusScratch,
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
    },
    BuildExactScale {
        job_id: u64,
        key: ExactScaleKey,
        source_level: usize,
    },
}

#[derive(Debug, Clone, PartialEq, Eq, Hash)]
enum LutSelection {
    GlobalSrgb(PathBuf),
    CameraRaw { model_key: String, path: PathBuf },
}

impl LutSelection {
    fn path(&self) -> &Path {
        match self {
            Self::GlobalSrgb(p) | Self::CameraRaw { path: p, .. } => p.as_path(),
        }
    }

    fn from_persisted(p: PersistedLutSelection) -> Self {
        match p {
            PersistedLutSelection::GlobalSrgb { path } => Self::GlobalSrgb(path),
            PersistedLutSelection::CameraRaw { model_key, path } => {
                Self::CameraRaw { model_key, path }
            }
        }
    }

    fn to_persisted(&self) -> PersistedLutSelection {
        match self {
            Self::GlobalSrgb(path) => PersistedLutSelection::GlobalSrgb { path: path.clone() },
            Self::CameraRaw { model_key, path } => PersistedLutSelection::CameraRaw {
                model_key: model_key.clone(),
                path: path.clone(),
            },
        }
    }
}

fn reconcile_lut_selection(
    raw_use_cube_lut: bool,
    persisted: Option<PersistedLutSelection>,
) -> (bool, Option<LutSelection>) {
    match persisted.map(LutSelection::from_persisted) {
        Some(sel) if sel.path().is_file() => (raw_use_cube_lut, Some(sel)),
        _ => (false, None),
    }
}

#[derive(Default)]
struct LutListCache {
    seen_gen: u64,
    global_srgb: Option<Vec<CubeLutEntry>>,
    by_camera: HashMap<(String, String), Vec<CubeLutEntry>>,
}

impl LutListCache {
    fn sync_generation(&mut self) {
        let current = cube_lut::library_generation();
        if self.seen_gen != current {
            self.global_srgb = None;
            self.by_camera.clear();
            self.seen_gen = current;
        }
    }

    fn clear(&mut self) {
        self.global_srgb = None;
        self.by_camera.clear();
        self.seen_gen = 0;
    }

    fn global_srgb(&mut self) -> &[CubeLutEntry] {
        self.sync_generation();
        self.global_srgb
            .get_or_insert_with(cube_lut::list_global_srgb_luts)
    }

    fn camera_raw(&mut self, make: &str, model: &str) -> &[CubeLutEntry] {
        self.sync_generation();
        self.by_camera
            .entry((make.to_string(), model.to_string()))
            .or_insert_with(|| cube_lut::list_camera_raw_luts(make, model))
    }
}

#[derive(Clone)]
struct DecodeJobMeta {
    job_id: u64,
    upload_to_gpu: bool,
    pin: bool,
    black_level_fix_enabled: bool,
    dcp_choices: HashMap<String, Option<PathBuf>>,
    raw_use_cube_lut: bool,
    lut_selection: Option<LutSelection>,
    eager_full_res: bool,
}

#[derive(Clone)]
struct HeatmapCell {
    x0: usize,
    y0: usize,
    w_px: usize,
    h_px: usize,
    in_focus: bool,
    pct: u8,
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
    /// 3B-A focus overlay texture (unoriented sensor crop orientation, premultiplied RGBA).
    focus_overlay_tex: Option<egui::TextureHandle>,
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

#[cfg(test)]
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
            if r.abs() < 1e-6 {
                0.0
            } else {
                r
            }
        }
        ToneInputField::Contrast
        | ToneInputField::Highlights
        | ToneInputField::Shadows
        | ToneInputField::Whites
        | ToneInputField::Blacks => {
            let r = val.clamp(-100.0, 100.0).round();
            if r.abs() < 1e-6 {
                0.0
            } else {
                r
            }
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

struct GpuRawReadyPayload {
    job_id: u64,
    path: PathBuf,
    exif: NikonExifSummary,
    upload_ms: f64,
    cube_lut: Option<Arc<CubeLut>>,
    cube_lut_name: Option<String>,
    cube_error: Option<String>,
    cube_enabled: bool,
    cube_selection: Option<LutSelection>,
    cube_gen: u64,
    dcp_profile: Option<Arc<DcpProfile>>,
    dcp_profile_name: Option<String>,
    dcp_override: Option<PathBuf>,
    dcp_error: Option<String>,
    orig_w: usize,
    orig_h: usize,
    oriented_w: usize,
    oriented_h: usize,
    analysis: AnalysisMetrics,
}

enum WorkerEvent {
    PreviewReady(Box<PreviewPayload>),
    GpuRawReady(Box<GpuRawReadyPayload>),
    GpuRawPrefetchReady(Box<GpuRawReadyPayload>),
    PyramidLevelsReady {
        job_id: u64,
        path: PathBuf,
        display_source: DisplaySource,
        levels: Vec<PyramidLevelData>,
    },
    ExactScaleReady {
        job_id: u64,
        key: ExactScaleKey,
        size: [usize; 2],
        rgba: Vec<u8>,
    },
    FocusHeatmapReady {
        job_id: u64,
        path: PathBuf,
        black_level_fix_enabled: bool,
        af_ln_r: Option<f64>,
        af_clipped_warn: bool,
        low_snr: bool,
        cells: Vec<HeatmapCell>,
        overlay: Option<focus_overlay::FocusOverlayImage>,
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
    PrefetchCpuWarmed {
        path: PathBuf,
    },
    PrefetchAborted {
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

enum MovePickedScanEvent {
    Finished {
        gen_id: u64,
        mode: MoveMode,
        scan: Result<CompanionScan, String>,
        gdrive_secret_present: bool,
    },
}

enum MovePickedWorkerEvent {
    Progress(MoveProgress),
    Finished(MoveBatchSummary),
}

enum UndoMoveEvent {
    Finished(UndoResult),
}

struct MovePickedDialogState {
    open: bool,
    prescan_gen: u64,
    prescan_in_flight: bool,
    prescan_rx: Option<mpsc::Receiver<MovePickedScanEvent>>,
    companions: CompanionScan,
    prescan_error: Option<String>,
    gdrive_secret_present: bool,
    running: bool,
    cancel_flag: Arc<AtomicBool>,
    progress: Option<MoveProgress>,
    errors: Vec<String>,
    rx: Option<mpsc::Receiver<MovePickedWorkerEvent>>,
}

impl Default for MovePickedDialogState {
    fn default() -> Self {
        Self {
            open: false,
            prescan_gen: 0,
            prescan_in_flight: false,
            prescan_rx: None,
            companions: CompanionScan::default(),
            prescan_error: None,
            gdrive_secret_present: false,
            running: false,
            cancel_flag: Arc::new(AtomicBool::new(false)),
            progress: None,
            errors: Vec::new(),
            rx: None,
        }
    }
}

#[derive(Clone)]
struct MoveResultBanner {
    folder: PathBuf,
    dest_folder: PathBuf,
    moved_raw_count: usize,
    bl_fixed_exported_count: usize,
    summary_line: String,
    warnings: Vec<String>,
    errors: Vec<String>,
    completion_card_eligible: bool,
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

const ADOBE_DNG_CONVERTER_URL: &str =
    "https://helpx.adobe.com/camera-raw/using/adobe-dng-converter.html";

enum DcpWorkerEvent {
    ScanFinished {
        root: PathBuf,
        stats: Option<(usize, usize)>,
        adobe_sources: Vec<DetectedAdobeSource>,
    },
    ImportProgress(ImportProgress),
    ImportFinished {
        root: PathBuf,
        result: Result<ImportSummary, String>,
        stats: Option<(usize, usize)>,
    },
    RebuildFinished {
        root: PathBuf,
        result: Result<(usize, usize), String>,
    },
    OpenFolderFailed(String),
}

struct DcpModalState {
    open: bool,
    scanning: bool,
    library_root: Option<PathBuf>,
    library_stats: Option<(usize, usize)>,
    adobe_sources: Vec<DetectedAdobeSource>,
    supported_vendors_only: bool,
    importing: bool,
    rebuilding: bool,
    progress: Option<ImportProgress>,
    cancel_flag: Arc<AtomicBool>,
    summary: Option<ImportSummary>,
    info_message: Option<String>,
    error_message: Option<String>,
    rx: Option<mpsc::Receiver<DcpWorkerEvent>>,
}

impl Default for DcpModalState {
    fn default() -> Self {
        Self {
            open: false,
            scanning: false,
            library_root: None,
            library_stats: None,
            adobe_sources: Vec::new(),
            supported_vendors_only: true,
            importing: false,
            rebuilding: false,
            progress: None,
            cancel_flag: Arc::new(AtomicBool::new(false)),
            summary: None,
            info_message: None,
            error_message: None,
            rx: None,
        }
    }
}

struct DcpLibraryUpdate {
    stats: Option<(usize, usize)>,
    suggest_auto_enable: bool,
    only_if_stats_changed: bool,
}

impl DcpModalState {
    fn is_busy(&self) -> bool {
        self.scanning || self.importing || self.rebuilding
    }

    fn drain_worker_events(&mut self) -> Vec<DcpLibraryUpdate> {
        let mut events = Vec::new();
        let mut disconnected = false;
        if let Some(rx) = self.rx.as_ref() {
            loop {
                match rx.try_recv() {
                    Ok(ev) => events.push(ev),
                    Err(mpsc::TryRecvError::Empty) => break,
                    Err(mpsc::TryRecvError::Disconnected) => {
                        disconnected = true;
                        break;
                    }
                }
            }
        }

        let mut library_updates = Vec::new();
        for ev in events {
            match ev {
                DcpWorkerEvent::ScanFinished {
                    root,
                    stats,
                    adobe_sources,
                } => {
                    self.scanning = false;
                    self.error_message = None;
                    self.library_root = Some(root);
                    self.library_stats = stats;
                    self.adobe_sources = adobe_sources;
                    library_updates.push(DcpLibraryUpdate {
                        stats,
                        suggest_auto_enable: false,
                        only_if_stats_changed: true,
                    });
                }
                DcpWorkerEvent::ImportProgress(p) => {
                    self.progress = Some(p);
                }
                DcpWorkerEvent::ImportFinished {
                    root,
                    result,
                    stats,
                } => {
                    self.importing = false;
                    self.progress = None;
                    self.library_root = Some(root.clone());
                    match result {
                        Ok(summary) => {
                            self.error_message = None;
                            let effective_stats = stats.or(if summary.models > 0 {
                                Some((summary.vendors, summary.models))
                            } else {
                                self.library_stats
                            });
                            self.library_stats = effective_stats;
                            let suggest_auto_enable = summary.copied > 0 || summary.unchanged > 0;
                            let state = if summary.cancelled {
                                "Import cancelled"
                            } else {
                                "Import complete"
                            };
                            self.info_message = Some(format!(
                                "{state}: {} copied, {} unchanged, {} skipped, {} conflicts.",
                                summary.copied,
                                summary.unchanged,
                                summary.skipped,
                                summary.conflicts
                            ));
                            self.summary = Some(summary);
                            library_updates.push(DcpLibraryUpdate {
                                stats: effective_stats,
                                suggest_auto_enable,
                                only_if_stats_changed: false,
                            });
                        }
                        Err(err) => {
                            self.error_message = Some(format_dcp_library_error(&err, &root));
                        }
                    }
                }
                DcpWorkerEvent::RebuildFinished { root, result } => {
                    self.rebuilding = false;
                    self.library_root = Some(root.clone());
                    match result {
                        Ok((vendors, models)) => {
                            self.error_message = None;
                            let stats = if models > 0 {
                                Some((vendors, models))
                            } else {
                                None
                            };
                            self.library_stats = stats;
                            self.info_message = Some(format!(
                                "Index rebuilt: {vendors} vendors · {models} models."
                            ));
                            library_updates.push(DcpLibraryUpdate {
                                stats,
                                suggest_auto_enable: false,
                                only_if_stats_changed: false,
                            });
                        }
                        Err(err) => {
                            self.error_message = Some(format_dcp_library_error(&err, &root));
                        }
                    }
                }
                DcpWorkerEvent::OpenFolderFailed(err) => {
                    self.error_message = Some(err);
                }
            }
        }

        if disconnected {
            self.rx = None;
            if self.is_busy() {
                self.scanning = false;
                self.importing = false;
                self.rebuilding = false;
                self.progress = None;
                self.error_message = Some("DCP worker stopped unexpectedly.".to_string());
            }
        }

        library_updates
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum ActivePipelineKind {
    Linear,
    Dcp,
    LinearPlusSrgbLut,
    DcpPlusSrgbLut,
    CameraRawLut,
}

fn resolve_active_pipeline(
    raw_use_dcp: bool,
    has_dcp: bool,
    raw_use_cube_lut: bool,
    cube_space: Option<CubeInputSpace>,
) -> ActivePipelineKind {
    let dcp_on = raw_use_dcp && has_dcp;
    if raw_use_cube_lut {
        match cube_space {
            Some(CubeInputSpace::CameraRaw) => ActivePipelineKind::CameraRawLut,
            Some(CubeInputSpace::Srgb) => {
                if dcp_on {
                    ActivePipelineKind::DcpPlusSrgbLut
                } else {
                    ActivePipelineKind::LinearPlusSrgbLut
                }
            }
            None => {
                if dcp_on {
                    ActivePipelineKind::Dcp
                } else {
                    ActivePipelineKind::Linear
                }
            }
        }
    } else if dcp_on {
        ActivePipelineKind::Dcp
    } else {
        ActivePipelineKind::Linear
    }
}

fn effective_color_mode(raw_use_cube_lut: bool, raw_use_dcp: bool) -> DevelopColorMode {
    match (raw_use_cube_lut, raw_use_dcp) {
        (true, true) => DevelopColorMode::Auto,
        (true, false) => DevelopColorMode::CubeLut,
        (false, true) => DevelopColorMode::Dcp,
        (false, false) => DevelopColorMode::Linear,
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum DcpDropdownAction {
    Off,
    SelectAuto,
    SelectManual,
}

/// Anti-dead-click transition when the user selects an item in the TopNavBar `DCP:` dropdown.
///
/// - `Off`: disables `raw_use_dcp` while preserving `raw_use_cube_lut`.
/// - `SelectAuto` / `SelectManual`: always enables `raw_use_dcp` (fixing dead clicks when
///   `raw_use_dcp` was `false`); disables `raw_use_cube_lut` ONLY if a Camera-RAW LUT is active
///   (so standard sRGB LUTs keep stacking cleanly as `DCP + LUT`).
///
/// Returns `true` if either `raw_use_dcp` or `raw_use_cube_lut` changed.
fn apply_dcp_selection_transition(
    raw_use_dcp: &mut bool,
    raw_use_cube_lut: &mut bool,
    action: DcpDropdownAction,
    camera_raw_lut_active: bool,
) -> bool {
    let prev = (*raw_use_dcp, *raw_use_cube_lut);
    match action {
        DcpDropdownAction::Off => {
            *raw_use_dcp = false;
        }
        DcpDropdownAction::SelectAuto | DcpDropdownAction::SelectManual => {
            *raw_use_dcp = true;
            if camera_raw_lut_active {
                *raw_use_cube_lut = false;
            }
        }
    }
    prev != (*raw_use_dcp, *raw_use_cube_lut)
}

fn strip_camera_prefix_from_dcp_stem<'a>(
    stem: &'a str,
    make: Option<&str>,
    model: Option<&str>,
) -> &'a str {
    let trimmed = stem.trim();
    if trimmed.is_empty() {
        return trimmed;
    }
    let make_t = make.map(str::trim).unwrap_or("");
    let model_t = model.map(str::trim).unwrap_or("");

    let mut candidates: Vec<String> = Vec::with_capacity(8);
    let mut push_cand = |s: String| {
        let s = s.trim();
        if !s.is_empty() && !candidates.iter().any(|c| c.eq_ignore_ascii_case(s)) {
            candidates.push(s.to_string());
        }
    };

    if let Some((vendor, model_clean)) = cube_lut::resolve_vendor_model(make_t, model_t) {
        if !vendor.is_empty() && !model_clean.is_empty() {
            push_cand(format!("{vendor} {model_clean}"));
            if vendor_from_make(make_t) == Vendor::Olympus
                || vendor.eq_ignore_ascii_case("OM Digital Solutions")
                || vendor.eq_ignore_ascii_case("OM System")
                || vendor.eq_ignore_ascii_case("Olympus")
            {
                push_cand(format!("OM Digital Solutions {model_clean}"));
                push_cand(format!("OM System {model_clean}"));
                push_cand(format!("Olympus {model_clean}"));
            }
        }
    }

    if !make_t.is_empty() && !model_t.is_empty() {
        push_cand(format!("{make_t} {model_t}"));
        if let Some(first_word) = make_t.split_whitespace().next() {
            if !first_word.eq_ignore_ascii_case(make_t) {
                push_cand(format!("{first_word} {model_t}"));
            }
        }
    }

    if !model_t.is_empty() {
        push_cand(model_t.to_string());
    }

    candidates.sort_by(|a, b| b.len().cmp(&a.len()));

    for prefix in &candidates {
        if trimmed.len() > prefix.len()
            && trimmed
                .get(..prefix.len())
                .is_some_and(|p| p.eq_ignore_ascii_case(prefix))
            && trimmed
                .as_bytes()
                .get(prefix.len())
                .is_some_and(u8::is_ascii_whitespace)
        {
            let rest = trimmed[prefix.len()..].trim_start();
            if !rest.is_empty() {
                return rest;
            }
        }
    }

    trimmed
}

fn compact_dcp_pill_name(stem: &str, make: Option<&str>, model: Option<&str>) -> String {
    let mut s = strip_camera_prefix_from_dcp_stem(stem, make, model).trim();
    if s.len() > 7
        && s.get(..7)
            .is_some_and(|p| p.eq_ignore_ascii_case("camera "))
    {
        let rest = s[7..].trim_start();
        if !rest.is_empty() {
            s = rest;
        }
    }
    if s.len() > 3
        && s.get(s.len() - 3..)
            .is_some_and(|suf| suf.eq_ignore_ascii_case(" v4"))
    {
        let rest = s[..s.len() - 3].trim_end();
        if !rest.is_empty() {
            s = rest;
        }
    }
    s.to_string()
}

fn exif_look_display_name(exif: &NikonExifSummary) -> Option<&str> {
    let make = exif.camera_make.as_deref().unwrap_or("");
    let vendor = if exif.vendor != Vendor::Other {
        exif.vendor
    } else {
        vendor_from_make(make)
    };
    let raw = match vendor {
        Vendor::Nikon => exif
            .picture_control_name
            .as_deref()
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .or_else(|| {
                exif.picture_control_base
                    .as_deref()
                    .map(str::trim)
                    .filter(|s| !s.is_empty())
            }),
        Vendor::Sony => exif.creative_style.as_deref(),
        Vendor::Canon => exif.picture_style.as_deref(),
        Vendor::Olympus => exif.picture_mode.as_deref(),
        Vendor::Other => exif
            .picture_control_name
            .as_deref()
            .or(exif.picture_control_base.as_deref()),
    };
    raw.map(str::trim).filter(|s| !s.is_empty())
}

fn format_dcp_library_error(err: &str, root: &Path) -> String {
    let lower = err.to_ascii_lowercase();
    if lower.contains("permission denied")
        || lower.contains("access is denied")
        || lower.contains("read-only")
    {
        format!(
            "{err}\nHint: '{}' may be a read-only folder (portable mode). Remove '{}' or set RAWPICKER_PROFILES to a writable directory.",
            root.display(),
            root.join("index.tsv").display()
        )
    } else {
        err.to_string()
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

struct GpuRawInfo {
    upload_ms: f64,
    cube_lut: Option<Arc<CubeLut>>,
    cube_enabled: bool,
    cube_selection: Option<LutSelection>,
    cube_gen: u64,
    dcp_profile: Option<Arc<DcpProfile>>,
    dcp_override: Option<PathBuf>,
}

struct CachedPhoto {
    path: PathBuf,
    exif: NikonExifSummary,
    jpeg_preview: Option<JpegPreview>,
    gpu_raw_info: Option<GpuRawInfo>,
    cube_lut_name: Option<String>,
    cube_error: Option<String>,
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
    last_active_ready_at: Instant,
    last_grading_at: Instant,
    last_nav_dir: i8,
    prefetch_in_flight: HashSet<PathBuf>,
    prefetch_job_id: u64,
    prefetch_failed: HashSet<PathBuf>,
    gpu_raw: Option<Arc<GpuRawShared>>,
    cache_policy: CacheBudgetPolicy,
    decode_pool: Arc<DecodePool>,
    decode_meta: Arc<Mutex<HashMap<u64, DecodeJobMeta>>>,
    next_decode_tag: u64,
    ui_dcp_cache: DcpResolveCache,
    ui_cube_cache: CubeResolveCache,
    req_tx: mpsc::Sender<WorkerCmd>,
    evt_rx: mpsc::Receiver<WorkerEvent>,

    thumbs: Vec<Option<egui::TextureHandle>>,
    thumb_sources: Vec<Option<ThumbSource>>,
    thumb_dirty: Vec<bool>,
    thumb_attempted: Vec<bool>,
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
    triage_dirty_since: Option<Instant>,
    tone_input_edit: Option<(ToneInputField, String, String)>,
    raw_show_clip: bool,
    raw_use_dcp: bool,
    raw_use_cube_lut: bool,
    lut_selection: Option<LutSelection>,
    lut_list_cache: LutListCache,
    dcp_library_available: bool,
    dcp_library_stats_cached: Option<(usize, usize)>,
    dcp_choice_by_model: HashMap<String, Option<PathBuf>>,
    dcp_list_cache: HashMap<(String, String), Vec<PathBuf>>,
    black_level_fix_enabled: bool,
    display_color_space: ColorSpace,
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

    prefs: UserPrefs,
    bl_export_dialog: BatchBlExportDialogState,
    jpg_export_dialog: ExportJpgDialogState,
    move_picked_dialog: MovePickedDialogState,
    last_move_manifest: Option<BatchMoveManifest>,
    move_result_banner: Option<MoveResultBanner>,
    undo_in_progress: bool,
    undo_rx: Option<mpsc::Receiver<UndoMoveEvent>>,
    gdrive: GDriveDialogState,
    dcp_modal: DcpModalState,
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

        let system_ram_bytes = cache_policy::detect_total_system_ram_bytes();
        let adapter_device_type = cc
            .wgpu_render_state
            .as_ref()
            .map(|rs| rs.adapter.get_info().device_type)
            .unwrap_or(eframe::wgpu::DeviceType::Other);
        let cache_policy = CacheBudgetPolicy::for_adapter(adapter_device_type, system_ram_bytes);

        let (gpu_raw, shared_adapter) = if let Some(rs) = cc.wgpu_render_state.as_ref() {
            match GpuRawShared::new_with_policy(
                rs.device.clone(),
                rs.queue.clone(),
                &rs.adapter,
                rs.target_format,
                cache_policy,
            ) {
                Ok(shared) => {
                    rs.renderer
                        .write()
                        .callback_resources
                        .insert(Arc::clone(&shared));
                    (Some(shared), Some(rs.adapter.clone()))
                }
                Err(err) => {
                    eprintln!(
                        "GPU RAW pipeline unavailable on this adapter ({err}); falling back to Embedded JPEG."
                    );
                    (None, None)
                }
            }
        } else {
            (None, None)
        };
        let initial_display_source = if gpu_raw.is_some() {
            DisplaySource::GpuRaw
        } else {
            DisplaySource::EmbeddedJpeg
        };

        let latest_job_id = Arc::new(AtomicU64::new(0));
        let (req_tx, req_rx) = mpsc::channel::<WorkerCmd>();
        let (evt_tx, evt_rx) = mpsc::channel::<WorkerEvent>();

        let (decode_out_tx, decode_out_rx) = mpsc::channel::<DecodeOutcome>();
        let decode_pool = Arc::new(DecodePool::new_with_budget(
            cache_policy.cpu_max_entries,
            cache_policy.cpu_max_bytes,
            decode_out_tx,
            Arc::new(|| {}),
        ));
        let decode_meta: Arc<Mutex<HashMap<u64, DecodeJobMeta>>> =
            Arc::new(Mutex::new(HashMap::new()));

        // Dedicated GPU upload thread consuming DecodePool outcomes without blocking decode or UI.
        {
            let up_gpu_raw = gpu_raw.clone();
            let up_pool = Arc::clone(&decode_pool);
            let up_meta = Arc::clone(&decode_meta);
            let up_evt_tx = evt_tx.clone();
            let up_latest_job = Arc::clone(&latest_job_id);
            let up_ctx = cc.egui_ctx.clone();
            let dedup_cpu_on_gpu_upload = cache_policy.dedup_cpu_on_gpu_upload;
            thread::Builder::new()
                .name("rawpicker-gpu-upload".to_string())
                .spawn(move || {
                    gpu_upload_loop(
                        decode_out_rx,
                        up_gpu_raw,
                        up_pool,
                        up_meta,
                        up_evt_tx,
                        up_latest_job,
                        up_ctx,
                        max_texture_side,
                        dedup_cpu_on_gpu_upload,
                    );
                })
                .expect("failed to spawn gpu upload thread");
        }

        let worker_ctx = cc.egui_ctx.clone();
        let worker_job_id = Arc::clone(&latest_job_id);
        let worker_gpu_raw = gpu_raw.clone();
        let worker_decode_pool = Arc::clone(&decode_pool);
        thread::spawn(move || {
            worker_loop(
                req_rx,
                evt_tx,
                worker_job_id,
                worker_ctx,
                max_texture_side,
                worker_gpu_raw,
                shared_adapter,
                worker_decode_pool,
            )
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
        let now = Instant::now();
        let mut prefs = load_prefs();
        let raw_use_dcp = prefs.raw_use_dcp;
        let (raw_use_cube_lut, lut_selection) =
            reconcile_lut_selection(prefs.raw_use_cube_lut, prefs.lut_selection.clone());
        prefs.raw_use_cube_lut = raw_use_cube_lut;
        prefs.lut_selection = lut_selection.as_ref().map(LutSelection::to_persisted);
        let dcp_root = dcp::dcp_library_root();
        let dcp_library_stats_cached = dcp::library_stats(&dcp_root);
        let dcp_library_available = dcp_library_stats_cached.is_some_and(|(_, models)| models > 0);

        let mut app = Self {
            folder: None,
            files: Vec::new(),
            selected_idx: None,
            view_mode: ViewMode::Single,
            scroll_filmstrip_to_selected: false,
            scroll_grid_to_selected: false,
            grid_cols: 1,
            cache: VecDeque::with_capacity(cache_policy.ui_cache_capacity()),
            active_job_id: 0,
            latest_job_id,
            in_flight_path: None,
            last_nav_at: now,
            last_active_ready_at: now,
            last_grading_at: now - Duration::from_secs(1),
            last_nav_dir: 1,
            prefetch_in_flight: HashSet::new(),
            prefetch_job_id: 0,
            prefetch_failed: HashSet::new(),
            gpu_raw,
            cache_policy,
            decode_pool,
            decode_meta,
            next_decode_tag: 1,
            ui_dcp_cache: DcpResolveCache::new(),
            ui_cube_cache: CubeResolveCache::new(),
            req_tx,
            evt_rx,
            thumbs: Vec::new(),
            thumb_sources: Vec::new(),
            thumb_dirty: Vec::new(),
            thumb_attempted: Vec::new(),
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
            display_source: initial_display_source,
            triage_dirty_since: None,
            tone_input_edit: None,
            raw_show_clip: false,
            raw_use_dcp,
            raw_use_cube_lut,
            lut_selection,
            lut_list_cache: LutListCache::default(),
            dcp_library_available,
            dcp_library_stats_cached,
            dcp_choice_by_model: HashMap::new(),
            dcp_list_cache: HashMap::new(),
            black_level_fix_enabled: true,
            display_color_space: ColorSpace::Srgb,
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
            prefs,
            bl_export_dialog: BatchBlExportDialogState::default(),
            jpg_export_dialog: ExportJpgDialogState::default(),
            move_picked_dialog: MovePickedDialogState::default(),
            last_move_manifest: None,
            move_result_banner: None,
            undo_in_progress: false,
            undo_rx: None,
            gdrive: GDriveDialogState::default(),
            dcp_modal: DcpModalState::default(),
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
        self.load_folder_inner(folder, select_file, false);
    }

    fn load_folder_inner(
        &mut self,
        folder: PathBuf,
        select_file: Option<&Path>,
        preserve_move_feedback: bool,
    ) {
        self.status_error = None;
        let skip_save_prev_triage = preserve_move_feedback && self.folder.as_ref() == Some(&folder);
        if self.folder.is_some() && !skip_save_prev_triage {
            self.save_current_triage();
        }
        if !preserve_move_feedback {
            self.last_move_manifest = None;
            self.move_result_banner = None;
        }
        if self.triage_dirty_since.is_some() {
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
                self.decode_pool.bump_active_gen();
                self.decode_pool.bump_prefetch_gen();
                self.decode_pool.clear_cpu_lru();
                if let Some(ref gpu_raw) = self.gpu_raw {
                    gpu_raw.clear_slots();
                }
                let _ = self.req_tx.send(WorkerCmd::ReleaseFocusScratch);
                if let Ok(mut dm) = self.decode_meta.lock() {
                    dm.clear();
                }
                self.analyzed_badges.clear();
                self.triage_dirty_since = None;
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
                self.prefetch_in_flight.clear();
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
                self.thumb_attempted = vec![false; self.files.len()];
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
                    // Ignore if thumbnail worker disconnected on shutdown.
                    batch_gen: self.active_thumb_gen,
                    items: self.files.iter().cloned().enumerate().collect(),
                    compute_folder_size: true,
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
        self.triage_dirty_since = None;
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

    fn flush_dirty_triage_if_due(&mut self) {
        if let Some(since) = self.triage_dirty_since {
            if since.elapsed() >= Duration::from_millis(350) {
                self.save_current_triage();
            }
        }
    }

    fn photo_settings_for_path(&self, path: &Path) -> Option<&PhotoSettings> {
        let name = file_basename(path)?;
        self.triage_state.photo_settings.get(&name)
    }

    fn effective_exposure_ev_for_path(&self, path: &Path) -> f32 {
        self.photo_settings_for_path(path)
            .and_then(|s| s.exposure_ev)
            .unwrap_or(0.0)
    }

    fn effective_tone_for_path(&self, path: &Path) -> ToneAdjustments {
        self.photo_settings_for_path(path)
            .and_then(|s| s.tone)
            .unwrap_or_default()
    }

    fn effective_wet_lens_for_path(&self, path: &Path) -> optics::WetLensDiopter {
        self.photo_settings_for_path(path)
            .and_then(|s| s.wet_lens)
            .unwrap_or(optics::WetLensDiopter::None)
    }

    fn effective_optics_port_for_path(&self, path: &Path) -> optics::OpticalPort {
        self.photo_settings_for_path(path)
            .and_then(|s| s.optics_port)
            .unwrap_or(self.prefs.optics_port)
    }

    fn update_photo_settings_for_path(&mut self, path: &Path, f: impl FnOnce(&mut PhotoSettings)) {
        let Some(name) = file_basename(path) else {
            return;
        };
        let mut entry = self
            .triage_state
            .photo_settings
            .remove(&name)
            .unwrap_or_default();
        f(&mut entry);
        entry.sanitize();
        if !entry.is_empty() {
            self.triage_state.photo_settings.insert(name, entry);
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
        self.photo_settings_for_path(path).and_then(|s| s.wb_temp_k)
    }

    fn evict_farthest_if_full(&mut self) {
        let ui_cap = self.cache_policy.ui_cache_capacity();
        while self.cache.len() >= ui_cap {
            let cached_paths: Vec<&Path> = self.cache.iter().map(|e| e.path.as_path()).collect();
            let gpu_raw = self.gpu_raw.as_ref();
            let victim_pos =
                pick_ui_cache_victim(&cached_paths, &self.files, self.selected_idx, |p| {
                    gpu_raw.is_some_and(|g| g.has_slot(p))
                });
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
        let active_gen = self.decode_pool.bump_active_gen();
        self.decode_pool.bump_prefetch_gen();
        self.prefetch_in_flight.clear();
        self.prefetch_job_id = self.prefetch_job_id.saturating_add(1);
        self.decode_pool.pin_cpu_lru(Some(path.clone()));
        if let Some(ref gpu_raw) = self.gpu_raw {
            gpu_raw.pin_active(Some(&path));
        }

        let in_gpu_slot = self.gpu_raw.as_ref().is_some_and(|g| g.has_slot(&path));

        if let Some(pos) = self.cache.iter().position(|c| c.path == path) {
            if let Some(mut item) = self.cache.remove(pos) {
                // If BL-Fix setting changed while this photo was cached/prefetched, update
                // GPU mips in-place (zero disk I/O, zero CPU decode!) and invalidate focus.
                let mut bl_changed = false;
                if let Some(ref mut a) = item.analysis {
                    if a.black_level_fix_enabled != self.black_level_fix_enabled {
                        a.black_level_fix_enabled = self.black_level_fix_enabled;
                        a.focus_computed = false;
                        a.focus_attempted = false;
                        a.cells.clear();
                        a.focus_overlay_tex = None;
                        bl_changed = true;
                        let new_thresh = effective_bl_thresholds_from_opt(
                            a.black_level_fix.as_ref(),
                            self.black_level_fix_enabled,
                        );
                        if in_gpu_slot {
                            if let Some(ref gpu_raw) = self.gpu_raw {
                                let _ = gpu_raw.recompute_slot_mips_for_bl_fix(&path, new_thresh);
                            }
                        }
                        let is_manual = item.exif.focus_mode == FocusMode::Manual;
                        self.analyzed_badges
                            .insert(path.clone(), badge_from_metrics(a, is_manual));
                    }
                }
                if bl_changed {
                    self.grid_cache_dirty = true;
                }

                let has_usable_gpu_raw = in_gpu_slot && item.gpu_raw_info.is_some();
                let has_fallback_error = item.analysis_error.is_some();
                let needs_gpu_load = self.display_source == DisplaySource::GpuRaw
                    && self.gpu_raw.is_some()
                    && !has_usable_gpu_raw
                    && !has_fallback_error;
                let needs_jpeg = self.display_source == DisplaySource::EmbeddedJpeg
                    && !item
                        .jpeg_preview
                        .as_ref()
                        .is_some_and(|jp| jp.color_space == self.display_color_space);
                let needs_focus_heatmap =
                    self.show_heatmap && item.analysis.as_ref().is_some_and(|a| !a.focus_computed);

                self.cache.push_front(item);
                self.evict_non_current_oversized();

                if !needs_gpu_load {
                    self.sync_active_photo_dcp();
                    self.sync_active_photo_cube_lut();
                    self.loading_preview = false;
                    self.loading_analysis = false;
                    self.in_flight_path = None;
                    self.last_active_ready_at = Instant::now();
                    if needs_jpeg {
                        self.request_load_embedded_jpeg();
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

        if self.display_source == DisplaySource::EmbeddedJpeg || self.gpu_raw.is_none() {
            if self
                .req_tx
                .send(WorkerCmd::LoadEmbeddedJpeg {
                    job_id,
                    path: path.clone(),
                    eager_full_res,
                })
                .is_err()
            {
                self.in_flight_path = None;
                self.loading_preview = false;
                self.loading_analysis = false;
                self.status_error = Some("Background worker channel disconnected.".to_string());
                return;
            }
            // Still warm the GPU slot in background if available so switching to [R] RAW is instant.
            if self.gpu_raw.is_some() {
                self.submit_decode_job(
                    path,
                    DecodePriority::High,
                    active_gen,
                    job_id,
                    true,
                    true,
                    eager_full_res,
                );
            }
        } else {
            self.submit_decode_job(
                path,
                DecodePriority::High,
                active_gen,
                job_id,
                true,
                true,
                eager_full_res,
            );
        }
    }

    #[allow(clippy::too_many_arguments)]
    fn submit_decode_job(
        &mut self,
        path: PathBuf,
        priority: DecodePriority,
        generation: u64,
        job_id: u64,
        upload_to_gpu: bool,
        pin: bool,
        eager_full_res: bool,
    ) -> bool {
        let tag = self.next_decode_tag;
        self.next_decode_tag = self.next_decode_tag.wrapping_add(1).max(1);
        let meta = DecodeJobMeta {
            job_id,
            upload_to_gpu,
            pin,
            black_level_fix_enabled: self.black_level_fix_enabled,
            dcp_choices: self.dcp_choice_by_model.clone(),
            raw_use_cube_lut: self.raw_use_cube_lut,
            lut_selection: self.lut_selection.clone(),
            eager_full_res,
        };
        if let Ok(mut map) = self.decode_meta.lock() {
            if map.len() > 64 {
                let min_keep = tag.saturating_sub(32);
                map.retain(|&k, _| k >= min_keep);
            }
            map.insert(tag, meta);
        }
        match priority {
            DecodePriority::High => {
                self.decode_pool.submit_high(path, generation, tag);
                true
            }
            DecodePriority::Low => {
                let accepted = self.decode_pool.submit_low(path, generation, tag);
                if !accepted {
                    if let Ok(mut map) = self.decode_meta.lock() {
                        map.remove(&tag);
                    }
                }
                accepted
            }
        }
    }

    fn effective_color_mode_for_photo(&self) -> DevelopColorMode {
        effective_color_mode(self.raw_use_cube_lut, self.raw_use_dcp)
    }

    fn active_camera_make_model(&self) -> Option<(String, String)> {
        self.current_photo().and_then(|p| {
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
        })
    }

    fn is_camera_raw_lut_active_on_current_photo(&self) -> bool {
        self.raw_use_cube_lut
            && self
                .current_photo()
                .and_then(|p| p.gpu_raw_info.as_ref())
                .and_then(|info| info.cube_lut.as_deref())
                .is_some_and(|c| c.input_space == CubeInputSpace::CameraRaw)
    }

    fn sync_active_photo_dcp(&mut self) {
        let Some(idx) = self.selected_idx else {
            return;
        };
        let Some(path) = self.files.get(idx).cloned() else {
            return;
        };
        let dcp_choices = self.dcp_choice_by_model.clone();
        let current_gen = dcp::library_index_generation();
        let gen_stale = self.ui_dcp_cache.seen_gen != current_gen;
        if let Some(entry) = self.cache.iter_mut().find(|c| c.path == path) {
            let manual_dcp = selected_dcp_for_exif(&entry.exif, &dcp_choices);
            let needs_resolve = gen_stale
                || entry
                    .gpu_raw_info
                    .as_ref()
                    .is_some_and(|info| info.dcp_override != manual_dcp);
            if needs_resolve {
                let resolved = self
                    .ui_dcp_cache
                    .resolve_for_exif(&entry.exif, manual_dcp.as_deref());
                entry.dcp_profile_name = resolved.file_stem;
                entry.dcp_error = resolved.error;
                if let Some(ref mut info) = entry.gpu_raw_info {
                    info.dcp_profile = resolved.profile;
                    info.dcp_override = resolved.dcp_override;
                }
            }
        }
    }

    fn sync_color_prefs_and_persist(&mut self) {
        self.prefs.raw_use_dcp = self.raw_use_dcp;
        self.prefs.raw_use_cube_lut = self.raw_use_cube_lut;
        self.prefs.lut_selection = self.lut_selection.as_ref().map(LutSelection::to_persisted);
        self.persist_prefs_async();
    }

    fn sync_active_photo_cube_lut(&mut self) {
        let Some(idx) = self.selected_idx else {
            return;
        };
        let Some(path) = self.files.get(idx).cloned() else {
            return;
        };
        let current_gen = cube_lut::library_generation();
        let enabled = self.raw_use_cube_lut;
        let selection = self.lut_selection.clone();
        if let Some(entry) = self.cache.iter_mut().find(|c| c.path == path) {
            let needs_resolve = entry.gpu_raw_info.as_ref().is_some_and(|info| {
                info.cube_enabled != enabled
                    || info.cube_selection != selection
                    || info.cube_gen != current_gen
            });
            if needs_resolve {
                let resolved = self.ui_cube_cache.resolve_for_exif_if_enabled(
                    &entry.exif,
                    enabled,
                    selection.as_ref(),
                );
                entry.cube_lut_name = resolved.display_name;
                entry.cube_error = resolved.error;
                if let Some(ref mut info) = entry.gpu_raw_info {
                    info.cube_lut = resolved.lut;
                    info.cube_enabled = enabled;
                    info.cube_selection = selection;
                    info.cube_gen = resolved.seen_gen;
                }
            }
        }
    }

    fn refresh_all_cached_dcps(&mut self) {
        let dcp_choices = self.dcp_choice_by_model.clone();
        for entry in &mut self.cache {
            let manual_dcp = selected_dcp_for_exif(&entry.exif, &dcp_choices);
            let resolved = self
                .ui_dcp_cache
                .resolve_for_exif(&entry.exif, manual_dcp.as_deref());
            entry.dcp_profile_name = resolved.file_stem;
            entry.dcp_error = resolved.error;
            if let Some(ref mut info) = entry.gpu_raw_info {
                info.dcp_profile = resolved.profile;
                info.dcp_override = resolved.dcp_override;
            }
        }
    }

    fn refresh_all_cached_cube_luts(&mut self) {
        let enabled = self.raw_use_cube_lut;
        let selection = self.lut_selection.clone();
        for entry in &mut self.cache {
            let resolved = self.ui_cube_cache.resolve_for_exif_if_enabled(
                &entry.exif,
                enabled,
                selection.as_ref(),
            );
            entry.cube_lut_name = resolved.display_name;
            entry.cube_error = resolved.error;
            if let Some(ref mut info) = entry.gpu_raw_info {
                info.cube_lut = resolved.lut;
                info.cube_enabled = enabled;
                info.cube_selection = selection.clone();
                info.cube_gen = resolved.seen_gen;
            }
        }
    }

    fn on_cube_library_updated(&mut self, ctx: &egui::Context) {
        cube_lut::invalidate_library_cache();
        self.lut_list_cache.clear();
        if self
            .lut_selection
            .as_ref()
            .is_some_and(|sel| !sel.path().is_file())
        {
            self.lut_selection = None;
            self.raw_use_cube_lut = false;
            self.sync_color_prefs_and_persist();
        }
        self.refresh_all_cached_cube_luts();
        self.on_raw_grading_changed();
        ctx.request_repaint();
    }

    fn import_cube_lut_dialog(&mut self, ctx: &egui::Context) {
        let Some(picked) = rfd::FileDialog::new()
            .set_title("Import .cube 3D LUT")
            .add_filter("3D LUT (.cube)", &["cube", "CUBE"])
            .pick_file()
        else {
            return;
        };

        let active_cam = self.active_camera_make_model();
        let cam_ref = active_cam
            .as_ref()
            .map(|(make, model)| (make.as_str(), model.as_str()));

        match cube_lut::import_cube_lut(&picked, cam_ref) {
            Ok(imported) => {
                self.status_error = None;
                match imported.lut.input_space {
                    CubeInputSpace::Srgb => {
                        self.lut_selection = Some(LutSelection::GlobalSrgb(imported.path));
                        self.raw_use_cube_lut = true;
                    }
                    CubeInputSpace::CameraRaw => {
                        if let Some(model_key) = imported.model_key {
                            self.lut_selection = Some(LutSelection::CameraRaw {
                                model_key,
                                path: imported.path,
                            });
                            self.raw_use_cube_lut = true;
                        } else {
                            self.status_error = Some(
                                "Imported Camera-RAW LUT has no recognizable camera model."
                                    .to_string(),
                            );
                        }
                    }
                }
                self.sync_color_prefs_and_persist();
                self.lut_list_cache.clear();
                self.refresh_all_cached_cube_luts();
                self.on_raw_grading_changed();
                ctx.request_repaint();
            }
            Err(err) => {
                let root = dcp::dcp_library_root();
                self.status_error = Some(format!(
                    "LUT import failed: {}",
                    format_dcp_library_error(&err, &root)
                ));
            }
        }
    }

    fn open_lut_folder(&mut self) {
        let root = dcp::dcp_library_root();
        let luts_dir = root.join("luts");
        if let Err(err) = std::fs::create_dir_all(&luts_dir) {
            self.status_error = Some(format!(
                "Failed to prepare LUT folder: {}",
                format_dcp_library_error(&err.to_string(), &root)
            ));
            return;
        }
        if let Err(err) = open_folder_in_file_manager(&luts_dir) {
            self.status_error = Some(format!("Failed to open LUT folder: {err}"));
        }
    }

    fn export_color_pipeline_summary(&self) -> String {
        if let Some(photo) = self.current_photo().filter(|p| p.gpu_raw_info.is_some()) {
            let cube = photo
                .gpu_raw_info
                .as_ref()
                .and_then(|info| info.cube_lut.as_deref());
            let has_dcp = photo
                .gpu_raw_info
                .as_ref()
                .is_some_and(|info| info.dcp_profile.is_some())
                || photo.dcp_profile_name.is_some();
            let kind = resolve_active_pipeline(
                self.raw_use_dcp,
                has_dcp,
                self.raw_use_cube_lut,
                cube.map(|c| c.input_space),
            );
            let lut_name = photo
                .cube_lut_name
                .as_deref()
                .or_else(|| {
                    self.lut_selection
                        .as_ref()
                        .and_then(|s| s.path().file_stem().and_then(|st| st.to_str()))
                })
                .unwrap_or("3D LUT");
            let dcp_name = photo.dcp_profile_name.as_deref().unwrap_or("DCP");
            return match kind {
                ActivePipelineKind::CameraRawLut => format!("{lut_name} (Camera RAW LUT)"),
                ActivePipelineKind::DcpPlusSrgbLut => {
                    format!("{dcp_name} (DCP) + {lut_name} (3D LUT)")
                }
                ActivePipelineKind::LinearPlusSrgbLut => {
                    format!("Linear Matrix + {lut_name} (3D LUT)")
                }
                ActivePipelineKind::Dcp => format!("{dcp_name} (DCP)"),
                ActivePipelineKind::Linear => "Linear Matrix".to_string(),
            };
        }

        let dcp_str = if self.raw_use_dcp {
            "Camera Matching DCP"
        } else {
            "Linear Matrix"
        };
        if !self.raw_use_cube_lut {
            return dcp_str.to_string();
        }
        match &self.lut_selection {
            None => dcp_str.to_string(),
            Some(LutSelection::GlobalSrgb(p)) => {
                let stem = p.file_stem().and_then(|s| s.to_str()).unwrap_or("3D LUT");
                format!("{dcp_str} + {stem} (3D LUT)")
            }
            Some(LutSelection::CameraRaw { path, .. }) => {
                let stem = path.file_stem().and_then(|s| s.to_str()).unwrap_or("RAW LUT");
                format!("{stem} (Camera RAW LUT)")
            }
        }
    }

    fn on_dcp_library_updated(
        &mut self,
        ctx: &egui::Context,
        stats: Option<(usize, usize)>,
        auto_enable_dcp: bool,
    ) {
        // Layer (a): invalidate global library index cache and bump generation counter
        dcp::invalidate_library_index_cache();
        // Layer (b): update UI library status from worker-computed stats (no UI thread disk I/O)
        self.dcp_library_stats_cached = stats;
        self.dcp_library_available = stats.is_some_and(|(_, models)| models > 0);
        // Layer (c): clear TopNavBar per-model DCP list cache
        self.dcp_list_cache.clear();
        // Layer (d): force-refresh DCP resolution for all cached photos
        self.refresh_all_cached_dcps();
        if auto_enable_dcp && !self.raw_use_dcp {
            self.raw_use_dcp = true;
            self.sync_color_prefs_and_persist();
        }
        self.on_raw_grading_changed();
        ctx.request_repaint();
    }

    fn on_raw_grading_changed(&mut self) {
        self.last_grading_at = Instant::now();
        self.sync_active_photo_dcp();
        self.sync_active_photo_cube_lut();
    }

    fn on_black_level_fix_toggled(&mut self) {
        self.grid_cache_dirty = true;
        self.last_grading_at = Instant::now();
        self.heatmap_in_flight = None;

        // Update cached metadata & GPU mips in-place (ZERO disk I/O, ZERO CPU decode!)
        for entry in &mut self.cache {
            if let Some(ref mut a) = entry.analysis {
                a.black_level_fix_enabled = self.black_level_fix_enabled;
                a.focus_computed = false;
                a.focus_attempted = false;
                a.cells.clear();
                a.focus_overlay_tex = None;
                let new_thresh = effective_bl_thresholds_from_opt(
                    a.black_level_fix.as_ref(),
                    self.black_level_fix_enabled,
                );
                if let Some(ref gpu_raw) = self.gpu_raw {
                    let _ = gpu_raw.recompute_slot_mips_for_bl_fix(&entry.path, new_thresh);
                }
                let is_manual = entry.exif.focus_mode == FocusMode::Manual;
                self.analyzed_badges
                    .insert(entry.path.clone(), badge_from_metrics(a, is_manual));
            }
        }
        for (p, badge) in &mut self.analyzed_badges {
            if !self.cache.iter().any(|c| &c.path == p) {
                badge.bl_fix_applied = false;
            }
        }

        if self.view_mode != ViewMode::Single {
            return;
        }
        let Some(idx) = self.selected_idx else {
            return;
        };
        let Some(path) = self.files.get(idx).cloned() else {
            return;
        };

        let resident = self.gpu_raw.as_ref().is_some_and(|g| g.has_slot(&path));
        if resident {
            if self.show_heatmap {
                self.request_compute_focus_heatmap();
            }
            return;
        }

        // Not resident in GPU yet — re-submit active decode with the new BL-Fix setting.
        self.active_job_id = self.active_job_id.saturating_add(1);
        let job_id = self.active_job_id;
        self.latest_job_id.store(job_id, Ordering::Relaxed);
        let active_gen = self.decode_pool.bump_active_gen();
        self.in_flight_path = Some(path.clone());
        self.loading_preview = !self.has_cached_preview(&path);
        self.loading_analysis = true;
        let eager = self.eager_full_res();
        self.submit_decode_job(
            path,
            DecodePriority::High,
            active_gen,
            job_id,
            true,
            true,
            eager,
        );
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
        let cached_photo = self.cache.iter().find(|c| c.path == path);
        if let Some(photo) = cached_photo {
            if photo.analysis.as_ref().is_some_and(|a| {
                a.focus_computed && a.black_level_fix_enabled == self.black_level_fix_enabled
            }) {
                return;
            }
        }
        let exif = cached_photo.map(|p| p.exif.clone());
        let req_key = (
            self.active_job_id,
            path.clone(),
            self.black_level_fix_enabled,
        );
        if self.heatmap_in_flight.as_ref() == Some(&req_key) {
            return;
        }
        self.heatmap_in_flight = Some(req_key);
        let _ = self.req_tx.send(WorkerCmd::ComputeFocusHeatmap {
            job_id: self.active_job_id,
            path,
            black_level_fix_enabled: self.black_level_fix_enabled,
            exif,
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
                if let Some(idx) = self.selected_idx {
                    if let Some(path) = self.files.get(idx).cloned() {
                        let resident = self.gpu_raw.as_ref().is_some_and(|g| g.has_slot(&path));
                        let has_err = self
                            .current_photo()
                            .is_some_and(|p| p.analysis_error.is_some());
                        if !resident && !has_err && self.gpu_raw.is_some() {
                            let active_gen = self.decode_pool.bump_active_gen();
                            let job_id = self.active_job_id;
                            let eager = self.eager_full_res();
                            self.in_flight_path = Some(path.clone());
                            self.loading_analysis = true;
                            self.submit_decode_job(
                                path,
                                DecodePriority::High,
                                active_gen,
                                job_id,
                                true,
                                true,
                                eager,
                            );
                        } else {
                            self.sync_active_photo_dcp();
                            self.sync_active_photo_cube_lut();
                        }
                    }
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
        if delta < 0 {
            self.last_nav_dir = -1;
        } else if delta > 0 {
            self.last_nav_dir = 1;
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
            let caps =
                caps_for_vendor_model(exif.vendor, exif.camera_model.as_deref().unwrap_or(""));
            self.file_caps[idx] = Some(caps);
        }
        capture_changed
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
                    if index < self.thumb_attempted.len() {
                        self.thumb_attempted[index] = true;
                    }
                    self.thumbs_done = self.thumb_attempted.iter().filter(|&&done| done).count();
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
                self.on_raw_grading_changed();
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
                        if entry.gpu_raw_info.is_none() {
                            entry.orig_w = payload.orig_w;
                            entry.orig_h = payload.orig_h;
                            entry.oriented_w = payload.oriented_w;
                            entry.oriented_h = payload.oriented_h;
                        }
                    } else {
                        self.evict_farthest_if_full();
                        self.cache.push_front(CachedPhoto {
                            path: payload.path,
                            exif: payload.exif,
                            jpeg_preview: Some(jpeg_preview),
                            gpu_raw_info: None,
                            cube_lut_name: None,
                            cube_error: None,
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
                            self.last_active_ready_at = Instant::now();
                            ctx.request_repaint_after(Duration::from_millis(90));
                        }
                    }
                }
                WorkerEvent::GpuRawReady(payload) => {
                    let is_current_photo = self
                        .selected_idx
                        .and_then(|i| self.files.get(i))
                        .is_some_and(|p| p == &payload.path);
                    let job_id = payload.job_id;
                    let mut payload = *payload;
                    if payload.analysis.black_level_fix_enabled != self.black_level_fix_enabled {
                        payload.analysis.black_level_fix_enabled = self.black_level_fix_enabled;
                        let new_thresh = effective_bl_thresholds_from_opt(
                            payload.analysis.black_level_fix.as_ref(),
                            self.black_level_fix_enabled,
                        );
                        if let Some(ref gpu_raw) = self.gpu_raw {
                            let _ =
                                gpu_raw.recompute_slot_mips_for_bl_fix(&payload.path, new_thresh);
                        }
                    }
                    let focus_computed = payload.analysis.focus_computed;
                    let focus_attempted = payload.analysis.focus_attempted;
                    self.insert_gpu_raw_payload(payload, true);
                    self.evict_non_current_oversized();
                    if is_current_photo {
                        self.level_req_key = None;
                        self.sync_active_photo_dcp();
                        self.sync_active_photo_cube_lut();
                    }
                    if job_id == self.active_job_id {
                        self.loading_preview = false;
                        self.loading_analysis = false;
                        self.in_flight_path = None;
                        self.last_active_ready_at = Instant::now();
                        if is_current_photo
                            && self.show_heatmap
                            && !focus_computed
                            && !focus_attempted
                        {
                            self.request_compute_focus_heatmap();
                        }
                        ctx.request_repaint_after(Duration::from_millis(90));
                    }
                }
                WorkerEvent::GpuRawPrefetchReady(payload) => {
                    self.prefetch_in_flight.remove(&payload.path);
                    if !self.files.iter().any(|p| p == &payload.path) {
                        continue;
                    }
                    let is_current_photo = self
                        .selected_idx
                        .and_then(|i| self.files.get(i))
                        .is_some_and(|p| p == &payload.path);
                    let mut payload = *payload;
                    if payload.analysis.black_level_fix_enabled != self.black_level_fix_enabled {
                        payload.analysis.black_level_fix_enabled = self.black_level_fix_enabled;
                        let new_thresh = effective_bl_thresholds_from_opt(
                            payload.analysis.black_level_fix.as_ref(),
                            self.black_level_fix_enabled,
                        );
                        if let Some(ref gpu_raw) = self.gpu_raw {
                            let _ =
                                gpu_raw.recompute_slot_mips_for_bl_fix(&payload.path, new_thresh);
                        }
                    }
                    self.insert_gpu_raw_payload(payload, false);
                    self.evict_non_current_oversized();
                    if is_current_photo {
                        self.sync_active_photo_dcp();
                        self.sync_active_photo_cube_lut();
                    }
                }
                WorkerEvent::PyramidLevelsReady {
                    job_id,
                    path,
                    display_source,
                    levels,
                } => {
                    let is_current_photo = self
                        .selected_idx
                        .and_then(|i| self.files.get(i))
                        .is_some_and(|p| p == &path);
                    if self.view_mode != ViewMode::Single
                        || job_id != self.active_job_id
                        || !is_current_photo
                        || display_source != DisplaySource::EmbeddedJpeg
                    {
                        continue;
                    }
                    let dst_cs = self.display_color_space;
                    let seq = self.color_tex_seq;
                    self.color_tex_seq = self.color_tex_seq.saturating_add(1);
                    let mut inserted = false;
                    if let Some(entry) = self.cache.iter_mut().find(|c| c.path == path) {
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
                        || key.display_source != DisplaySource::EmbeddedJpeg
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
                WorkerEvent::FocusHeatmapReady {
                    job_id,
                    path,
                    black_level_fix_enabled,
                    af_ln_r,
                    af_clipped_warn,
                    low_snr,
                    cells,
                    overlay,
                } => {
                    if self.heatmap_in_flight.as_ref().is_some_and(|(jid, p, bl)| {
                        *jid == job_id && p == &path && *bl == black_level_fix_enabled
                    }) {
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
                            m.focus_overlay_tex = overlay.map(|ov| {
                                let img = egui::ColorImage::from_rgba_premultiplied(
                                    [ov.width, ov.height],
                                    &ov.rgba,
                                );
                                ctx.load_texture(
                                    format!("focus_overlay_{job_id}"),
                                    img,
                                    egui::TextureOptions::LINEAR,
                                )
                            });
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
                WorkerEvent::PrefetchCpuWarmed { path } => {
                    self.prefetch_in_flight.remove(&path);
                }
                WorkerEvent::PrefetchAborted { path } => {
                    self.prefetch_in_flight.remove(&path);
                }
                WorkerEvent::PrefetchFailed { job_id, path } => {
                    self.prefetch_in_flight.remove(&path);
                    if job_id == self.prefetch_job_id {
                        self.prefetch_failed.insert(path);
                    }
                }
            }
        }
    }

    fn insert_gpu_raw_payload(&mut self, payload: GpuRawReadyPayload, push_front: bool) {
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
            if self.record_exif_caps(idx, &payload.exif) && self.sort_mode == SortMode::CaptureTime
            {
                self.grid_cache_dirty = true;
            }
        }

        let gpu_raw_info = GpuRawInfo {
            upload_ms: payload.upload_ms,
            cube_lut: payload.cube_lut,
            cube_enabled: payload.cube_enabled,
            cube_selection: payload.cube_selection,
            cube_gen: payload.cube_gen,
            dcp_profile: payload.dcp_profile,
            dcp_override: payload.dcp_override,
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
            gpu_raw_info: Some(gpu_raw_info),
            cube_lut_name: payload.cube_lut_name,
            cube_error: payload.cube_error,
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
            || self.display_source != DisplaySource::GpuRaw
        {
            return;
        }
        let Some(sel) = self.selected_idx else {
            return;
        };
        if sel >= self.files.len() {
            return;
        }
        let effective_gpu_slots = {
            let Some(ref gpu_raw) = self.gpu_raw else {
                return;
            };
            let current_path = &self.files[sel];
            let estimated_slot_bytes = gpu_raw
                .slot_bytes_for_path(current_path)
                .unwrap_or(DEFAULT_TYPICAL_GPU_SLOT_BYTES);
            gpu_raw.effective_slot_capacity(estimated_slot_bytes)
        };
        let visible = self.visible_indices();
        let Some(pos) = visible.iter().position(|&i| i == sel) else {
            return;
        };

        let post_load_delay = Duration::from_millis(80);
        let ready_elapsed = self
            .last_nav_at
            .elapsed()
            .min(self.last_active_ready_at.elapsed());
        if ready_elapsed < post_load_delay {
            ctx.request_repaint_after(
                post_load_delay
                    .saturating_sub(ready_elapsed)
                    .max(Duration::from_millis(10)),
            );
            return;
        }
        let grading_pause = Duration::from_millis(150);
        let grade_elapsed = self.last_grading_at.elapsed();
        if grade_elapsed < grading_pause {
            ctx.request_repaint_after(
                grading_pause
                    .saturating_sub(grade_elapsed)
                    .max(Duration::from_millis(15)),
            );
            return;
        }

        let max_in_flight = self.decode_pool.max_low_concurrency();
        if self.prefetch_in_flight.len() >= max_in_flight {
            return;
        }

        let plan = cache_policy::prefetch_plan(
            pos,
            visible.len(),
            self.last_nav_dir,
            effective_gpu_slots,
        );
        let prefetch_gen = self.decode_pool.prefetch_gen();
        let job_id = self.prefetch_job_id;

        for PrefetchTarget {
            index: vis_pos,
            want_gpu,
        } in plan
        {
            if self.prefetch_in_flight.len() >= max_in_flight {
                break;
            }
            let Some(&file_idx) = visible.get(vis_pos) else {
                continue;
            };
            let Some(target_path) = self.files.get(file_idx).cloned() else {
                continue;
            };
            if self.prefetch_failed.contains(&target_path)
                || self.prefetch_in_flight.contains(&target_path)
            {
                continue;
            }

            let already_gpu = self
                .gpu_raw
                .as_ref()
                .is_some_and(|g| g.has_slot(&target_path))
                && self
                    .cache
                    .iter()
                    .any(|c| c.path == target_path && c.gpu_raw_info.is_some());
            if already_gpu {
                continue;
            }
            if !want_gpu && self.decode_pool.has_cached_cpu(&target_path) {
                continue;
            }

            if self.submit_decode_job(
                target_path.clone(),
                DecodePriority::Low,
                prefetch_gen,
                job_id,
                want_gpu,
                false,
                false,
            ) {
                self.prefetch_in_flight.insert(target_path);
            }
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
        // Single-key shortcuts must not fire while typing or while a modal dialog is open.
        if self.has_modal_dialog_open() || ctx.wants_keyboard_input() {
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
                        self.on_raw_grading_changed();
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
    Progress {
        done: usize,
        total: usize,
        current: String,
    },
    FileExported {
        basename: String,
    },
    Finished {
        exported: usize,
        errors: Vec<String>,
    },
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
    Progress {
        done: usize,
        total: usize,
        current: String,
    },
    Finished {
        exported: usize,
        errors: Vec<String>,
    },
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
                            let _ = tx.send(BatchBlExportEvent::FileExported { basename }); // ignore if UI closed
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
                    if ui
                        .add_enabled(!running, egui::Button::new("Browse..."))
                        .clicked()
                    {
                        if let Some(dir) = rfd::FileDialog::new()
                            .set_title("Choose output folder for BL-fixed NEFs")
                            .pick_folder()
                        {
                            self.bl_export_dialog.output_dir = dir.to_string_lossy().into_owned();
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
                        .stroke(egui::Stroke::new(1.0_f32, ui::theme::AMBER))
                        .corner_radius(egui::CornerRadius::same(6));
                        if ui.add_enabled(!running && count > 0, export_btn).clicked() {
                            trigger_export = true;
                        }
                        if ui
                            .add_enabled(!running, egui::Button::new("Cancel"))
                            .clicked()
                        {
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
        let photo_settings_by_name = self.triage_state.photo_settings.clone();
        let raw_use_cube_lut = self.raw_use_cube_lut;
        let lut_selection = self.lut_selection.clone();
        let raw_use_dcp = self.raw_use_dcp;
        let bl_fix_enabled = self.black_level_fix_enabled;
        let dcp_choices = self.dcp_choice_by_model.clone();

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
            let mut gpu = match GpuExportEngine::new() {
                Ok(e) => e,
                Err(err) => {
                    let _ = tx.send(ExportJpgEvent::Finished {
                        exported: 0,
                        errors: vec![format!("GPU export init failed: {err}")],
                    }); // ignore if UI closed
                    ctx_clone.request_repaint();
                    return;
                }
            };

            struct ExportDecodedPayload {
                decoded: decode::DecodedRawPixels,
                exif: NikonExifSummary,
                exif_app1: Option<Vec<u8>>,
            }
            struct ExportDecodedItem {
                idx: usize,
                src: PathBuf,
                basename: String,
                result: Result<ExportDecodedPayload, String>,
            }

            let total = targets.len();
            let include_exif = options.include_exif;
            let export_color_space = options.color_space;
            let export_long_edge = options.long_edge;
            let (dec_tx, dec_rx) = mpsc::sync_channel::<ExportDecodedItem>(2);
            let decode_handle = thread::spawn(move || {
                for (idx, src) in targets.into_iter().enumerate() {
                    let basename = file_basename(&src).unwrap_or_else(|| "photo".to_string());
                    let result = (|| -> Result<ExportDecodedPayload, String> {
                        let rawfile =
                            open_raw_source(&src).map_err(|e| format!("read failed: {e}"))?;
                        let exif = meta::parse_nikon_metadata(rawfile.buf()).unwrap_or_default();
                        let decoded =
                            decode::decode_raw_pixels_from_source(&rawfile, bl_fix_enabled, None)
                                .map_err(|e| format!("decode failed: {}", e.into_message()))?;
                        let (crop_x, crop_y, crop_w, crop_h) = decoded
                            .dev_params
                            .crop_rect
                            .unwrap_or((0, 0, decoded.width, decoded.height));
                        let eff_w = crop_w.min(decoded.width.saturating_sub(crop_x));
                        let eff_h = crop_h.min(decoded.height.saturating_sub(crop_y));
                        let (rot_w, rot_h) = if matches!(exif.orientation, 5 | 6 | 7 | 8) {
                            (eff_h, eff_w)
                        } else {
                            (eff_w, eff_h)
                        };
                        let (out_w, out_h) =
                            export_jpg::compute_export_dimensions(rot_w, rot_h, export_long_edge);
                        let exif_app1 = if include_exif {
                            export_jpg::build_exif_app1_from_raw(
                                rawfile.buf(),
                                out_w as u32,
                                out_h as u32,
                                export_color_space,
                            )
                            .or_else(|| {
                                let mut app1 = meta::extract_largest_jpeg(rawfile.buf())
                                    .and_then(|j| export_jpg::extract_exif_app1_from_jpeg(&j))?;
                                if exif.orientation != 1 {
                                    export_jpg::normalize_exif_app1_orientation(&mut app1);
                                }
                                Some(app1)
                            })
                        } else {
                            None
                        };
                        Ok(ExportDecodedPayload {
                            decoded,
                            exif,
                            exif_app1,
                        })
                    })();
                    if dec_tx
                        .send(ExportDecodedItem {
                            idx,
                            src,
                            basename,
                            result,
                        })
                        .is_err()
                    {
                        break;
                    }
                }
            });

            let mut cube_cache = CubeResolveCache::new();
            let mut dcp_cache = DcpResolveCache::new();
            let mut exported = 0usize;
            let mut errors = Vec::new();

            for item in dec_rx {
                let _ = tx.send(ExportJpgEvent::Progress {
                    done: item.idx + 1,
                    total,
                    current: item.basename.clone(),
                }); // ignore if UI closed
                ctx_clone.request_repaint();

                let payload = match item.result {
                    Ok(p) => p,
                    Err(err_msg) => {
                        errors.push(format!("{}: {err_msg}", item.basename));
                        continue;
                    }
                };

                let resolved_cube = cube_cache.resolve_for_exif_if_enabled(
                    &payload.exif,
                    raw_use_cube_lut,
                    lut_selection.as_ref(),
                );
                let manual_dcp = selected_dcp_for_exif(&payload.exif, &dcp_choices);
                let color_mode = effective_color_mode(raw_use_cube_lut, raw_use_dcp);
                let resolved_dcp = dcp_cache.resolve_for_exif(&payload.exif, manual_dcp.as_deref());
                let bl_thresholds = effective_bl_thresholds_from_opt(
                    payload.decoded.bl_fix.as_ref(),
                    bl_fix_enabled,
                );
                let per_photo = photo_settings_by_name.get(&item.basename);
                let exposure_ev = if options.apply_tone {
                    per_photo.and_then(|s| s.exposure_ev).unwrap_or(0.0)
                } else {
                    0.0
                };
                let tone = if options.apply_tone {
                    per_photo.and_then(|s| s.tone).unwrap_or_default()
                } else {
                    ToneAdjustments::default()
                };
                let wb_temp_kelvin = if options.apply_tone {
                    per_photo.and_then(|s| s.wb_temp_k)
                } else {
                    None
                };

                let gpu_out = match gpu.export_photo(&GpuExportRequest {
                    raw_pixels: &payload.decoded.pixels,
                    width: payload.decoded.width,
                    height: payload.decoded.height,
                    orientation: payload.exif.orientation,
                    dev_params: payload.decoded.dev_params,
                    bl_thresholds,
                    exposure_ev,
                    tone,
                    wb_temp_kelvin,
                    dst_color_space: options.color_space,
                    color_mode,
                    cube_lut: resolved_cube.lut,
                    dcp_profile: resolved_dcp.profile,
                    long_edge: options.long_edge,
                    sharpen_for_screen: options.sharpen_for_screen,
                }) {
                    Ok(o) => o,
                    Err(e) => {
                        errors.push(format!("{}: GPU export failed: {e}", item.basename));
                        continue;
                    }
                };

                let jpg_bytes = match export_jpg::encode_pregraded_rgba_to_jpeg(
                    &gpu_out.rgba,
                    gpu_out.width,
                    gpu_out.height,
                    options.quality,
                    options.color_space,
                    options.include_exif,
                    payload.exif_app1.as_deref(),
                ) {
                    Ok(b) => b,
                    Err(e) => {
                        errors.push(format!("{}: JPEG encode failed: {e}", item.basename));
                        continue;
                    }
                };

                let stem = item
                    .src
                    .file_stem()
                    .and_then(|s| s.to_str())
                    .filter(|s| !s.is_empty())
                    .unwrap_or("photo");
                let out_path = out_dir.join(format!("{stem}.jpg"));
                match export_jpg::write_exported_jpeg(&out_path, &jpg_bytes) {
                    Ok(()) => exported += 1,
                    Err(e) => errors.push(format!("{}: write failed: {e}", item.basename)),
                }
            }

            let _ = decode_handle.join();
            drop(gpu);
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
                    if ui
                        .add_enabled(!running, egui::Button::new("Browse..."))
                        .clicked()
                    {
                        if let Some(dir) = rfd::FileDialog::new()
                            .set_title("Choose output folder for exported JPGs")
                            .pick_folder()
                        {
                            self.jpg_export_dialog.output_dir = dir.to_string_lossy().into_owned();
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

                ui.add_space(6.0);
                let pipeline_summary = self.export_color_pipeline_summary();
                ui.horizontal(|ui| {
                    ui.label(
                        egui::RichText::new("Color Pipeline:")
                            .font(ui::theme::font_inter_medium(11.5))
                            .color(ui::theme::ON_SURFACE_VARIANT),
                    );
                    ui.label(
                        egui::RichText::new(pipeline_summary)
                            .font(ui::theme::font_mono(11.5))
                            .color(ui::theme::ON_SURFACE),
                    );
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
                        if ui
                            .add_enabled(!running, egui::Button::new("Cancel"))
                            .clicked()
                        {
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
    fn any_batch_op_running(&self) -> bool {
        self.bl_export_dialog.running
            || self.jpg_export_dialog.running
            || self.gdrive_busy()
            || self.move_picked_dialog.running
            || self.undo_in_progress
    }

    fn has_active_move_banner_for_folder(&self) -> bool {
        self.move_result_banner
            .as_ref()
            .is_some_and(|b| self.folder.as_ref() == Some(&b.folder))
    }

    fn persist_prefs_async(&self) {
        static SAVE_SEQ: AtomicU64 = AtomicU64::new(0);
        static SAVE_LOCK: Mutex<()> = Mutex::new(());

        let seq = SAVE_SEQ.fetch_add(1, Ordering::SeqCst).saturating_add(1);
        let prefs = self.prefs.clone();
        thread::spawn(move || {
            let _guard = match SAVE_LOCK.lock() {
                Ok(guard) => guard,
                Err(poisoned) => poisoned.into_inner(),
            };
            if SAVE_SEQ.load(Ordering::SeqCst) != seq {
                return;
            }
            if let Err(err) = save_prefs(&prefs) {
                eprintln!("Failed to save user preferences: {err}");
            }
        });
    }

    fn picked_items_and_bl_stats(&self) -> (Vec<PickedCandidate>, usize, usize) {
        let mut candidates = Vec::new();
        let mut confirmed_bl = 0usize;
        let mut unchecked_z8_z9 = 0usize;

        for (i, path) in self.files.iter().enumerate() {
            if self.mark_for_idx(i) != TriageMark::Picked {
                continue;
            }
            let already_bl_fixed = self.is_bl_fixed_path(path);
            let known_z8_z9 = self
                .file_caps
                .get(i)
                .and_then(|c| c.as_ref())
                .map(|c| c.black_level_notch_fix);

            let is_nef = path
                .extension()
                .and_then(|e| e.to_str())
                .is_some_and(|ext| ext.eq_ignore_ascii_case("nef"));
            if is_nef && !already_bl_fixed {
                if self.has_bl_issue_path(path) {
                    confirmed_bl += 1;
                } else if !self.analyzed_badges.contains_key(path) && known_z8_z9 != Some(false) {
                    unchecked_z8_z9 += 1;
                }
            }

            candidates.push(PickedCandidate {
                path: path.clone(),
                file_bytes: 0,
                already_bl_fixed,
                known_z8_z9,
            });
        }

        (candidates, confirmed_bl, unchecked_z8_z9)
    }

    fn open_move_picked_dialog(&mut self, ctx: &egui::Context) {
        self.move_picked_dialog.open = true;
        self.move_picked_dialog.errors.clear();
        self.move_picked_dialog.progress = None;
        self.move_picked_dialog.prescan_error = None;
        self.start_move_picked_prescan(ctx);
    }

    fn start_move_picked_prescan(&mut self, ctx: &egui::Context) {
        let Some(source_folder) = self.folder.clone() else {
            return;
        };
        let picked_raws: Vec<PathBuf> = self
            .files
            .iter()
            .enumerate()
            .filter(|(i, _)| self.mark_for_idx(*i) == TriageMark::Picked)
            .map(|(_, p)| p.clone())
            .collect();
        let mode = self.prefs.move_mode;
        self.move_picked_dialog.prescan_gen = self.move_picked_dialog.prescan_gen.saturating_add(1);
        let gen_id = self.move_picked_dialog.prescan_gen;
        self.move_picked_dialog.prescan_in_flight = true;
        self.move_picked_dialog.prescan_error = None;

        let (tx, rx) = mpsc::channel();
        self.move_picked_dialog.prescan_rx = Some(rx);
        let ctx_clone = ctx.clone();

        thread::spawn(move || {
            let scan = scan_companions(&source_folder, &picked_raws, mode);
            let gdrive_secret_present =
                rawpicker::gdrive::client_secret_path().is_ok_and(|p| p.exists());
            let _ = tx.send(MovePickedScanEvent::Finished {
                // Ignore if UI closed before pre-scan completed.
                gen_id,
                mode,
                scan,
                gdrive_secret_present,
            });
            ctx_clone.request_repaint();
        });
    }

    fn drain_move_picked_events(&mut self, ctx: &egui::Context) {
        let mut prescan_disconnected = false;
        if let Some(ref rx) = self.move_picked_dialog.prescan_rx {
            let mut finished = false;
            loop {
                match rx.try_recv() {
                    Ok(evt) => match evt {
                        MovePickedScanEvent::Finished {
                            gen_id,
                            mode,
                            scan,
                            gdrive_secret_present,
                        } => {
                            if gen_id == self.move_picked_dialog.prescan_gen
                                && mode == self.prefs.move_mode
                            {
                                self.move_picked_dialog.prescan_in_flight = false;
                                self.move_picked_dialog.gdrive_secret_present =
                                    gdrive_secret_present;
                                match scan {
                                    Ok(s) => {
                                        self.move_picked_dialog.companions = s;
                                        self.move_picked_dialog.prescan_error = None;
                                    }
                                    Err(err) => {
                                        self.move_picked_dialog.companions =
                                            CompanionScan::default();
                                        self.move_picked_dialog.prescan_error = Some(err);
                                    }
                                }
                                finished = true;
                            }
                        }
                    },
                    Err(mpsc::TryRecvError::Empty) => break,
                    Err(mpsc::TryRecvError::Disconnected) => {
                        prescan_disconnected = true;
                        break;
                    }
                }
            }
            if finished || prescan_disconnected {
                self.move_picked_dialog.prescan_rx = None;
            }
        }
        if prescan_disconnected && self.move_picked_dialog.prescan_in_flight {
            self.move_picked_dialog.prescan_in_flight = false;
            self.move_picked_dialog.prescan_error =
                Some("Companion pre-scan worker disconnected unexpectedly.".to_string());
        }

        let mut finished_summary: Option<MoveBatchSummary> = None;
        let mut worker_disconnected = false;
        if let Some(ref rx) = self.move_picked_dialog.rx {
            loop {
                match rx.try_recv() {
                    Ok(evt) => match evt {
                        MovePickedWorkerEvent::Progress(p) => {
                            self.move_picked_dialog.progress = Some(p);
                        }
                        MovePickedWorkerEvent::Finished(summary) => {
                            self.move_picked_dialog.running = false;
                            self.move_picked_dialog.progress = None;
                            finished_summary = Some(summary);
                        }
                    },
                    Err(mpsc::TryRecvError::Empty) => break,
                    Err(mpsc::TryRecvError::Disconnected) => {
                        worker_disconnected = true;
                        break;
                    }
                }
            }
        }

        if let Some(summary) = finished_summary {
            self.move_picked_dialog.rx = None;
            self.apply_move_picked_summary(summary, ctx);
        } else if worker_disconnected {
            self.move_picked_dialog.rx = None;
            if self.move_picked_dialog.running {
                self.move_picked_dialog.running = false;
                self.move_picked_dialog.progress = None;
                let msg = "Move Picked background worker terminated unexpectedly.".to_string();
                self.move_picked_dialog.errors.push(msg.clone());
                self.status_error = Some(msg);
                ctx.request_repaint();
            }
        }
    }

    fn apply_move_picked_summary(&mut self, summary: MoveBatchSummary, ctx: &egui::Context) {
        if self.folder.as_ref() == Some(&summary.source_folder) {
            self.reconcile_after_move_picked(&summary);
        }

        self.last_move_manifest = summary.manifest.clone();

        let summary_line = build_move_summary_line(&summary);
        let completion_card_eligible = summary.mode == MoveMode::Move
            && !summary.cancelled
            && summary.errors.is_empty()
            && summary.warnings.is_empty()
            && (summary.moved_raw_count > 0 || summary.bl_fixed_exported_count > 0);

        self.move_result_banner = Some(MoveResultBanner {
            folder: summary.source_folder.clone(),
            dest_folder: summary.dest_folder.clone(),
            moved_raw_count: summary.moved_raw_count,
            bl_fixed_exported_count: summary.bl_fixed_exported_count,
            summary_line,
            warnings: summary.warnings.clone(),
            errors: summary.errors.clone(),
            completion_card_eligible,
        });

        let any_done =
            summary.moved_raw_count + summary.copied_raw_count + summary.bl_fixed_exported_count
                > 0;
        if summary.errors.is_empty() || any_done || summary.cancelled {
            self.move_picked_dialog.open = false;
            self.move_picked_dialog.errors.clear();
        } else {
            self.move_picked_dialog.errors = summary.errors;
        }
        ctx.request_repaint();
    }

    fn reconcile_after_move_picked(&mut self, summary: &MoveBatchSummary) {
        let moved_set: HashSet<PathBuf> = summary.moved_src_paths.iter().cloned().collect();

        if !moved_set.is_empty() {
            let prev_selected_idx = self.selected_idx;
            let prev_selected_path = prev_selected_idx.and_then(|i| self.files.get(i)).cloned();
            let old_len = self.files.len();
            let new_cap = old_len.saturating_sub(moved_set.len());

            let old_files = std::mem::take(&mut self.files);
            let old_thumbs = std::mem::take(&mut self.thumbs);
            let old_thumb_sources = std::mem::take(&mut self.thumb_sources);
            let old_thumb_dirty = std::mem::take(&mut self.thumb_dirty);
            let old_thumb_attempted = std::mem::take(&mut self.thumb_attempted);
            let old_header_tags = std::mem::take(&mut self.header_tags);
            let old_file_caps = std::mem::take(&mut self.file_caps);
            let old_file_capture_raw = std::mem::take(&mut self.file_capture_raw);

            self.files = Vec::with_capacity(new_cap);
            self.thumbs = Vec::with_capacity(new_cap);
            self.thumb_sources = Vec::with_capacity(new_cap);
            self.thumb_dirty = Vec::with_capacity(new_cap);
            self.thumb_attempted = Vec::with_capacity(new_cap);
            self.header_tags = Vec::with_capacity(new_cap);
            self.file_caps = Vec::with_capacity(new_cap);
            self.file_capture_raw = Vec::with_capacity(new_cap);

            let mut thumbs_it = old_thumbs.into_iter();
            let mut sources_it = old_thumb_sources.into_iter();
            let mut dirty_it = old_thumb_dirty.into_iter();
            let mut attempted_it = old_thumb_attempted.into_iter();
            let mut headers_it = old_header_tags.into_iter();
            let mut caps_it = old_file_caps.into_iter();
            let mut capture_it = old_file_capture_raw.into_iter();

            for path in old_files {
                let thumb = thumbs_it.next().unwrap_or(None);
                let src = sources_it.next().unwrap_or(None);
                let dirty = dirty_it.next().unwrap_or(false);
                let attempted = attempted_it.next().unwrap_or(false);
                let header = headers_it.next().unwrap_or(None);
                let caps = caps_it.next().unwrap_or(None);
                let capture_raw = capture_it.next().unwrap_or(None);
                if moved_set.contains(&path) {
                    continue;
                }
                self.files.push(path);
                self.thumbs.push(thumb);
                self.thumb_sources.push(src);
                self.thumb_dirty.push(dirty);
                self.thumb_attempted.push(attempted);
                self.header_tags.push(header);
                self.file_caps.push(caps);
                self.file_capture_raw.push(capture_raw);
            }

            self.folder_total_bytes = self
                .folder_total_bytes
                .saturating_sub(summary.moved_raw_bytes);

            self.cache.retain(|c| !moved_set.contains(&c.path));
            for p in &moved_set {
                self.analyzed_badges.remove(p);
                self.prefetch_in_flight.remove(p);
                self.prefetch_failed.remove(p);
                if let Some(name) = file_basename(p) {
                    self.triage_state.marks.remove(&name);
                    self.triage_state.bl_fixed_files.remove(&name);
                    self.triage_state.photo_settings.remove(&name);
                }
            }
            self.gdrive.plan = None;

            if self
                .in_flight_path
                .as_ref()
                .is_some_and(|p| moved_set.contains(p))
            {
                self.in_flight_path = None;
                self.loading_preview = false;
                self.loading_analysis = false;
            }
            if self
                .heatmap_in_flight
                .as_ref()
                .is_some_and(|(_, p, _)| moved_set.contains(p))
            {
                self.heatmap_in_flight = None;
            }

            self.selected_idx = if self.files.is_empty() {
                None
            } else if let Some(pos) = prev_selected_path
                .as_ref()
                .and_then(|p| self.files.iter().position(|f| f == p))
            {
                Some(pos)
            } else {
                prev_selected_idx.map(|i| i.min(self.files.len() - 1))
            };
            self.triage_state.last_selected_file = self
                .selected_idx
                .and_then(|i| self.files.get(i))
                .and_then(|p| file_basename(p));
        }

        for name in &summary.bl_fixed_orig_basenames {
            if summary.mode == MoveMode::Move {
                self.triage_state.marks.remove(name);
            }
            self.triage_state.bl_fixed_files.insert(name.clone());
        }

        if !moved_set.is_empty() || !summary.bl_fixed_orig_basenames.is_empty() {
            self.save_current_triage();
        }

        self.grid_cache_dirty = true;
        self.refresh_grid_cache();
        self.thumbs_done = self.thumb_attempted.iter().filter(|&&d| d).count();

        let pending_thumbs: Vec<(usize, PathBuf)> = self
            .files
            .iter()
            .enumerate()
            .filter(|(i, _)| !self.thumb_attempted[*i])
            .map(|(i, p)| (i, p.clone()))
            .collect();
        if !pending_thumbs.is_empty() {
            self.active_thumb_gen = self
                .thumb_gen
                .fetch_add(1, Ordering::Relaxed)
                .saturating_add(1);
            let _ = self.thumb_req_tx.send(ThumbBatchRequest {
                // Ignore if thumbnail worker disconnected on shutdown.
                batch_gen: self.active_thumb_gen,
                items: pending_thumbs,
                compute_folder_size: false,
            });
        }
    }

    fn start_move_picked(&mut self, ctx: &egui::Context) {
        if self.any_batch_op_running() {
            self.move_picked_dialog.errors =
                vec!["Wait for the active background operation to finish first.".to_string()];
            return;
        }
        let Some(source_folder) = self.folder.clone() else {
            return;
        };
        let (candidates, _, _) = self.picked_items_and_bl_stats();
        if candidates.is_empty() {
            self.move_picked_dialog.errors =
                vec!["No Picked RAW files found to process.".to_string()];
            return;
        }

        let target_set: HashSet<PathBuf> = candidates.iter().map(|c| c.path.clone()).collect();
        self.decode_pool.bump_active_gen();
        self.decode_pool.bump_prefetch_gen();
        self.active_job_id = self.active_job_id.saturating_add(1);
        self.latest_job_id
            .store(self.active_job_id, Ordering::Relaxed);
        self.prefetch_job_id = self.prefetch_job_id.saturating_add(1);
        self.active_thumb_gen = self
            .thumb_gen
            .fetch_add(1, Ordering::Relaxed)
            .saturating_add(1);
        self.decode_pool.cancel_and_remove_paths(&target_set);
        if let Some(ref gpu_raw) = self.gpu_raw {
            if target_set.iter().any(|p| gpu_raw.has_slot(p)) {
                gpu_raw.clear_slots();
            }
        }

        let cancel_flag = Arc::new(AtomicBool::new(false));
        let (tx, rx) = mpsc::channel();
        self.move_picked_dialog.cancel_flag = Arc::clone(&cancel_flag);
        self.move_picked_dialog.rx = Some(rx);
        self.move_picked_dialog.running = true;
        self.move_picked_dialog.errors.clear();
        self.move_picked_dialog.progress = Some(MoveProgress {
            done: 0,
            total: candidates.len(),
            current_file: "Waiting for background decoders...".to_string(),
        });

        let prefs = self.prefs.clone();
        let decode_pool = Arc::clone(&self.decode_pool);
        let ctx_clone = ctx.clone();

        thread::spawn(move || {
            let _idle = decode_pool.wait_until_paths_idle(&target_set, Duration::from_secs(2)); // Best-effort wait so Windows file locks release before moving.

            let mut candidates = candidates;
            for c in &mut candidates {
                c.file_bytes = fs::metadata(&c.path).map(|m| m.len()).unwrap_or(0);
            }
            let picked_paths: Vec<PathBuf> = candidates.iter().map(|c| c.path.clone()).collect();
            let companions = match scan_companions(&source_folder, &picked_paths, prefs.move_mode) {
                Ok(c) => c,
                Err(err) => {
                    let summary = MoveBatchSummary {
                        source_folder: source_folder.clone(),
                        dest_folder: source_folder.join(PICKED_SUBFOLDER_NAME),
                        mode: prefs.move_mode,
                        errors: vec![err],
                        ..MoveBatchSummary::default()
                    };
                    let _ = tx.send(MovePickedWorkerEvent::Finished(summary)); // Ignore if UI closed.
                    ctx_clone.request_repaint();
                    return;
                }
            };

            let config = MoveConfig {
                source_folder,
                candidates,
                companions,
                mode: prefs.move_mode,
                collision: prefs.collision_policy,
                include_sidecars: prefs.include_sidecars,
                include_paired_jpg: prefs.include_paired_jpg,
            };

            let summary = execute_move_picked(&config, &cancel_flag, |progress| {
                let _ = tx.send(MovePickedWorkerEvent::Progress(progress)); // Ignore if UI closed.
                ctx_clone.request_repaint();
            });
            let _ = tx.send(MovePickedWorkerEvent::Finished(summary)); // Ignore if UI closed.
            ctx_clone.request_repaint();
        });
    }

    fn start_undo_move(&mut self, ctx: &egui::Context) {
        if self.any_batch_op_running() {
            return;
        }
        let Some(manifest) = self.last_move_manifest.clone() else {
            return;
        };

        let (tx, rx) = mpsc::channel();
        self.undo_in_progress = true;
        self.undo_rx = Some(rx);
        let ctx_clone = ctx.clone();

        thread::spawn(move || {
            let result = execute_undo_batch(&manifest);
            let _ = tx.send(UndoMoveEvent::Finished(result)); // Ignore if UI closed.
            ctx_clone.request_repaint();
        });
    }

    fn drain_undo_move_events(&mut self) {
        let mut finished: Option<UndoResult> = None;
        let mut disconnected = false;
        if let Some(ref rx) = self.undo_rx {
            loop {
                match rx.try_recv() {
                    Ok(evt) => match evt {
                        UndoMoveEvent::Finished(result) => {
                            finished = Some(result);
                        }
                    },
                    Err(mpsc::TryRecvError::Empty) => break,
                    Err(mpsc::TryRecvError::Disconnected) => {
                        disconnected = true;
                        break;
                    }
                }
            }
        }
        if let Some(result) = finished {
            self.undo_in_progress = false;
            self.undo_rx = None;
            if result.errors.is_empty() {
                self.last_move_manifest = None;
            }
            let summary_line = build_undo_summary_line(&result);
            self.move_result_banner = Some(MoveResultBanner {
                folder: result.source_folder.clone(),
                dest_folder: result.dest_folder,
                moved_raw_count: 0,
                bl_fixed_exported_count: 0,
                summary_line,
                warnings: result.warnings,
                errors: result.errors,
                completion_card_eligible: false,
            });
            self.load_folder_inner(result.source_folder, None, true);
        } else if disconnected {
            self.undo_rx = None;
            if self.undo_in_progress {
                self.undo_in_progress = false;
                let msg = "Undo Move background worker terminated unexpectedly.".to_string();
                if let Some(ref mut banner) = self.move_result_banner {
                    banner.errors.push(msg.clone());
                }
                self.status_error = Some(msg);
            }
        }
    }

    fn open_picked_subfolder_in_os(&mut self, dest: &Path) {
        if let Err(err) = open_folder_in_file_manager(dest) {
            if let Some(ref mut banner) = self.move_result_banner {
                banner.errors.push(err.clone());
            }
            self.status_error = Some(err);
        }
    }

    fn render_move_picked_window(&mut self, ctx: &egui::Context) {
        if !self.move_picked_dialog.open {
            return;
        }
        let Some(source_folder) = self.folder.clone() else {
            self.move_picked_dialog.open = false;
            return;
        };

        let (candidates, confirmed_bl, unchecked_z8_z9) = self.picked_items_and_bl_stats();
        let picked_count = candidates.len();
        let running = self.move_picked_dialog.running;
        let already_in_picked = is_already_picked_subfolder(&source_folder);
        let dest_preview = source_folder.join(PICKED_SUBFOLDER_NAME);

        let current_mode = self.prefs.move_mode;
        let can_start = !running && picked_count > 0 && !self.any_batch_op_running();
        let title = match current_mode {
            MoveMode::Move => "Move Picked RAWs",
            MoveMode::Copy => "Copy Picked RAWs",
        };
        let subtitle = format!("{picked_count} Picked RAW(s) -> {PICKED_SUBFOLDER_NAME}/");

        let mut trigger_run = false;
        let mut close_clicked = false;
        let mut cancel_running = false;
        let mut mode_changed = false;
        let mut prefs_changed = false;

        let scrim_close = ui::widgets::show_studio_modal(
            ctx,
            "move_picked_modal",
            480.0,
            title,
            &subtitle,
            |ui| {
                // Destination preview
                ui.label(
                    egui::RichText::new("Destination")
                        .font(ui::theme::font_inter_medium(11.5))
                        .color(ui::theme::ON_SURFACE_VARIANT),
                );
                egui::Frame::new()
                    .fill(ui::theme::SURFACE_LOWEST)
                    .stroke(egui::Stroke::new(1.0_f32, ui::theme::OUTLINE_VARIANT))
                    .corner_radius(egui::CornerRadius::same(6))
                    .inner_margin(egui::Margin::symmetric(10, 7))
                    .show(ui, |ui| {
                        ui.set_min_width(ui.available_width());
                        ui.label(
                            egui::RichText::new(format!("{}/", dest_preview.display()))
                                .font(ui::theme::font_mono(11.5))
                                .color(ui::theme::ON_SURFACE),
                        );
                    });

                if already_in_picked {
                    egui::Frame::new()
                        .fill(ui::theme::AMBER_CARD_BG)
                        .stroke(egui::Stroke::new(1.0_f32, ui::theme::AMBER_BORDER))
                        .corner_radius(egui::CornerRadius::same(6))
                        .inner_margin(egui::Margin::symmetric(10, 7))
                        .show(ui, |ui| {
                            ui.set_min_width(ui.available_width());
                            ui.label(
                                egui::RichText::new(format!(
                                    "You are already inside {PICKED_SUBFOLDER_NAME}. Proceeding will create a nested {PICKED_SUBFOLDER_NAME}/ subfolder."
                                ))
                                .font(ui::theme::font_inter_medium(11.5))
                                .color(ui::theme::AMBER),
                            );
                        });
                }

                // Mode selector
                ui.horizontal(|ui| {
                    ui.label(
                        egui::RichText::new("Mode")
                            .font(ui::theme::font_inter_medium(12.0))
                            .color(ui::theme::ON_SURFACE_VARIANT),
                    );
                    ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                        ui.push_id("move_mode_seg", |ui| {
                            if ui::widgets::studio_segmented_control(
                                ui,
                                &mut self.prefs.move_mode,
                                &[
                                    (MoveMode::Move, None, "Move"),
                                    (MoveMode::Copy, None, "Copy"),
                                ],
                                !running,
                            ) {
                                mode_changed = true;
                                prefs_changed = true;
                            }
                        });
                    });
                });
                let mode_desc = match self.prefs.move_mode {
                    MoveMode::Move => "Moves Picked RAWs into _Picked_RAWs/ (supports Undo).",
                    MoveMode::Copy => {
                        "Copies Picked RAWs into _Picked_RAWs/, leaving originals untouched."
                    }
                };
                ui.label(
                    egui::RichText::new(mode_desc)
                        .font(ui::theme::font_inter_medium(11.0))
                        .color(ui::theme::OUTLINE),
                );

                // Collision selector
                ui.horizontal(|ui| {
                    ui.label(
                        egui::RichText::new("If file exists")
                            .font(ui::theme::font_inter_medium(12.0))
                            .color(ui::theme::ON_SURFACE_VARIANT),
                    );
                    ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                        ui.push_id("move_collision_seg", |ui| {
                            if ui::widgets::studio_segmented_control(
                                ui,
                                &mut self.prefs.collision_policy,
                                &[
                                    (CollisionPolicy::Skip, None, "Skip existing"),
                                    (CollisionPolicy::AutoRename, None, "Auto-rename (_1)"),
                                ],
                                !running,
                            ) {
                                prefs_changed = true;
                            }
                        });
                    });
                });

                // Conditional companions section
                if self.move_picked_dialog.prescan_in_flight {
                    ui.horizontal(|ui| {
                        ui.spinner();
                        ui.label(
                            egui::RichText::new("Scanning sidecars and paired JPEGs...")
                                .font(ui::theme::font_inter_medium(11.5))
                                .color(ui::theme::ON_SURFACE_VARIANT),
                        );
                    });
                } else {
                    let scan = &self.move_picked_dialog.companions;
                    if scan.sidecar_count > 0
                        && ui
                            .add_enabled(
                                !running,
                                egui::Checkbox::new(
                                    &mut self.prefs.include_sidecars,
                                    format!(
                                        "Include sidecars (.xmp / .dop) ({})",
                                        scan.sidecar_count
                                    ),
                                ),
                            )
                            .changed()
                    {
                        prefs_changed = true;
                    }
                    if scan.shared_stem_skipped_count > 0 {
                        ui.label(
                            egui::RichText::new(format!(
                                "{} stem-matched companion(s) skipped in Move mode to protect unpicked RAW/DNG sharing the same stem.",
                                scan.shared_stem_skipped_count
                            ))
                            .font(ui::theme::font_inter_medium(11.0))
                            .color(ui::theme::AMBER),
                        );
                    }
                    if scan.paired_jpg_count > 0
                        && ui
                            .add_enabled(
                                !running,
                                egui::Checkbox::new(
                                    &mut self.prefs.include_paired_jpg,
                                    format!(
                                        "Include paired JPEGs (.jpg / .jpeg) ({})",
                                        scan.paired_jpg_count
                                    ),
                                ),
                            )
                            .changed()
                    {
                        prefs_changed = true;
                    }
                }

                if let Some(ref err) = self.move_picked_dialog.prescan_error {
                    ui.label(
                        egui::RichText::new(err)
                            .font(ui::theme::font_inter_medium(11.5))
                            .color(ui::theme::REJECT),
                    );
                }

                // Auto BL-Fix info section
                if confirmed_bl > 0 || unchecked_z8_z9 > 0 {
                    let orig_marking_note = if self.prefs.move_mode == MoveMode::Move {
                        "marking originals BL Fixed + Unmarked"
                    } else {
                        "marking originals BL Fixed"
                    };
                    egui::Frame::new()
                        .fill(ui::theme::AMBER_CARD_BG)
                        .stroke(egui::Stroke::new(1.0_f32, ui::theme::AMBER_BORDER))
                        .corner_radius(egui::CornerRadius::same(6))
                        .inner_margin(egui::Margin::symmetric(10, 8))
                        .show(ui, |ui| {
                            ui.set_min_width(ui.available_width());
                            ui.spacing_mut().item_spacing.y = 4.0;
                            ui.label(
                                egui::RichText::new(format!(
                                    "Auto BL-Fix: Nikon Z8/Z9 Lossless NEFs triggering the -1 LSB black-level notch export as {{stem}}_BLFixed.NEF while keeping originals intact in the parent folder ({orig_marking_note})."
                                ))
                                .font(ui::theme::font_inter_medium(11.5))
                                .color(ui::theme::ON_SURFACE),
                            );
                            ui.label(
                                egui::RichText::new(format!(
                                    "Confirmed BL-Issue: {confirmed_bl} · Unchecked Z8/Z9: {unchecked_z8_z9}"
                                ))
                                .font(ui::theme::font_mono(11.0))
                                .color(ui::theme::AMBER),
                            );
                        });
                }

                if self.move_picked_dialog.gdrive_secret_present
                    && self.prefs.move_mode == MoveMode::Move
                {
                    ui.label(
                        egui::RichText::new(
                            "Note: Google Drive backup only scans the current folder (subfolders excluded).",
                        )
                        .font(ui::theme::font_inter_medium(11.0))
                        .color(ui::theme::OUTLINE),
                    );
                }

                if running {
                    if let Some(ref prog) = self.move_picked_dialog.progress {
                        let frac = if prog.total > 0 {
                            (prog.done as f32 / prog.total as f32).clamp(0.0, 1.0)
                        } else {
                            0.0
                        };
                        ui.add(
                            egui::ProgressBar::new(frac)
                                .text(format!("{}/{}", prog.done, prog.total)),
                        );
                        if !prog.current_file.is_empty() {
                            ui.label(
                                egui::RichText::new(&prog.current_file)
                                    .font(ui::theme::font_mono(11.0))
                                    .color(ui::theme::ON_SURFACE_VARIANT),
                            );
                        }
                    }
                }

                if !self.move_picked_dialog.errors.is_empty() {
                    egui::ScrollArea::vertical()
                        .id_salt("move_picked_errors_scroll")
                        .max_height(96.0)
                        .show(ui, |ui| {
                            for err in &self.move_picked_dialog.errors {
                                ui.label(
                                    egui::RichText::new(err)
                                        .font(ui::theme::font_inter_medium(11.5))
                                        .color(ui::theme::REJECT),
                                );
                            }
                        });
                }
            },
            |ui| {
                ui.horizontal(|ui| {
                    ui.label(
                        egui::RichText::new(format!("{picked_count} Picked"))
                            .font(ui::theme::font_mono(11.5))
                            .color(ui::theme::ON_SURFACE_VARIANT),
                    );
                    ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                        let verb = match current_mode {
                            MoveMode::Move => "Move",
                            MoveMode::Copy => "Copy",
                        };
                        let action_label = if running {
                            match current_mode {
                                MoveMode::Move => "Moving...".to_string(),
                                MoveMode::Copy => "Copying...".to_string(),
                            }
                        } else {
                            format!(
                                "{verb} {picked_count} RAW{}",
                                if picked_count == 1 { "" } else { "s" }
                            )
                        };

                        if ui::widgets::studio_cta_button(
                            ui,
                            &action_label,
                            Some(ui::icons::Icon::Folder),
                            can_start,
                            false,
                        )
                        .clicked()
                        {
                            trigger_run = true;
                        }

                        if running {
                            if ui.button("Cancel").clicked() {
                                cancel_running = true;
                            }
                        } else if ui.button("Cancel").clicked() {
                            close_clicked = true;
                        }
                    });
                });
            },
        );

        if cancel_running {
            self.move_picked_dialog
                .cancel_flag
                .store(true, Ordering::Relaxed);
        }
        if prefs_changed {
            self.persist_prefs_async();
        }
        if mode_changed {
            self.start_move_picked_prescan(ctx);
        }
        if trigger_run {
            self.start_move_picked(ctx);
        }
        if (scrim_close && !running) || close_clicked {
            self.move_picked_dialog.open = false;
        }
    }

    fn render_move_result_banner(&mut self, ui: &mut egui::Ui) {
        let Some(banner) = self.move_result_banner.clone() else {
            return;
        };
        if self.folder.as_ref() != Some(&banner.folder) {
            return;
        }

        let (bg, border) = if !banner.errors.is_empty() {
            (ui::theme::REJECT_TINT_BG, ui::theme::REJECT_TINT_BORDER)
        } else if !banner.warnings.is_empty() {
            (ui::theme::AMBER_CARD_BG, ui::theme::AMBER_BORDER)
        } else {
            (ui::theme::PRIMARY_TINT_BG, ui::theme::PRIMARY_TINT_BORDER)
        };

        let can_undo = self
            .last_move_manifest
            .as_ref()
            .is_some_and(|m| m.source_folder == banner.folder)
            && !self.any_batch_op_running();

        egui::Frame::new()
            .fill(bg)
            .stroke(egui::Stroke::new(1.0_f32, border))
            .inner_margin(egui::Margin::symmetric(16, 8))
            .show(ui, |ui| {
                ui.set_min_width(ui.available_width());
                ui.horizontal(|ui| {
                    ui.label(
                        egui::RichText::new(&banner.summary_line)
                            .font(ui::theme::font_inter_semibold(12.0))
                            .color(ui::theme::ON_SURFACE),
                    );
                    ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                        ui.spacing_mut().item_spacing.x = 8.0;
                        if ui::widgets::studio_icon_button(
                            ui,
                            ui::icons::Icon::Close,
                            false,
                            "Dismiss",
                        )
                        .clicked()
                        {
                            self.move_result_banner = None;
                        }
                        if self
                            .last_move_manifest
                            .as_ref()
                            .is_some_and(|m| m.source_folder == banner.folder)
                        {
                            let undo_label = if self.undo_in_progress {
                                "Undoing..."
                            } else {
                                "Undo Move"
                            };
                            if ui
                                .add_enabled(can_undo, egui::Button::new(undo_label))
                                .clicked()
                            {
                                let ctx = ui.ctx().clone();
                                self.start_undo_move(&ctx);
                            }
                        }
                        if ui.button(format!("Open {PICKED_SUBFOLDER_NAME}")).clicked() {
                            self.open_picked_subfolder_in_os(&banner.dest_folder);
                        }
                    });
                });

                if !banner.warnings.is_empty() || !banner.errors.is_empty() {
                    ui.add_space(4.0);
                    egui::ScrollArea::vertical()
                        .id_salt("move_banner_details_scroll")
                        .max_height(72.0)
                        .show(ui, |ui| {
                            for warn in &banner.warnings {
                                ui.label(
                                    egui::RichText::new(warn)
                                        .font(ui::theme::font_inter_medium(11.0))
                                        .color(ui::theme::AMBER),
                                );
                            }
                            for err in &banner.errors {
                                ui.label(
                                    egui::RichText::new(err)
                                        .font(ui::theme::font_inter_medium(11.0))
                                        .color(ui::theme::REJECT),
                                );
                            }
                        });
                }
            });
    }
}

fn build_move_summary_line(summary: &MoveBatchSummary) -> String {
    let mut parts = Vec::new();
    if summary.mode == MoveMode::Move {
        parts.push(format!("Moved {}", summary.moved_raw_count));
    } else {
        parts.push(format!("Copied {}", summary.copied_raw_count));
    }
    if summary.bl_fixed_exported_count > 0 {
        parts.push(format!("BL-Fixed {}", summary.bl_fixed_exported_count));
    }
    if summary.sidecars_processed > 0 {
        parts.push(format!("Sidecars {}", summary.sidecars_processed));
    }
    if summary.jpgs_processed > 0 {
        parts.push(format!("JPGs {}", summary.jpgs_processed));
    }
    if summary.skipped_count > 0 {
        parts.push(format!("Skipped {}", summary.skipped_count));
    }
    let prefix = if summary.cancelled {
        "Cancelled · "
    } else {
        ""
    };
    format!("{prefix}{} -> {PICKED_SUBFOLDER_NAME}/", parts.join(" · "))
}

fn build_undo_summary_line(result: &UndoResult) -> String {
    let mut parts = vec![format!("Restored {} RAW(s)", result.restored_raw_count)];
    if result.restored_companion_count > 0 {
        parts.push(format!("{} companion(s)", result.restored_companion_count));
    }
    if result.removed_bl_exports > 0 {
        parts.push(format!(
            "removed {} BL-Fixed export(s)",
            result.removed_bl_exports
        ));
    }
    if result.skipped_count > 0 {
        parts.push(format!("{} skipped", result.skipped_count));
    }
    format!("Undo complete: {}", parts.join(" · "))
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
                ui.weak("Current folder only (subfolders excluded)");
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

fn send_dcp_event(tx: &mpsc::Sender<DcpWorkerEvent>, ctx: &egui::Context, evt: DcpWorkerEvent) {
    let _ = tx.send(evt); // Receiver dropped: window closed or superseded by a newer task.
    ctx.request_repaint();
}

impl RawPickerApp {
    fn open_dcp_modal(&mut self, ctx: &egui::Context) {
        self.dcp_modal.open = true;
        if !self.dcp_modal.is_busy() {
            self.dcp_modal.error_message = None;
            self.start_dcp_scan(ctx);
        }
    }

    fn begin_dcp_task(&mut self) -> mpsc::Sender<DcpWorkerEvent> {
        let (tx, rx) = mpsc::channel();
        self.dcp_modal.rx = Some(rx);
        tx
    }

    fn start_dcp_scan(&mut self, ctx: &egui::Context) {
        if self.dcp_modal.importing || self.dcp_modal.rebuilding {
            return;
        }
        let tx = self.begin_dcp_task();
        self.dcp_modal.scanning = true;
        self.dcp_modal.error_message = None;
        let ctx_clone = ctx.clone();
        thread::spawn(move || {
            let root = dcp::dcp_library_root();
            let stats = dcp_library::DcpLibraryIndex::load_from_root(&root).map(|idx| idx.stats());
            let adobe_sources = dcp_library::detect_adobe_profile_sources();
            send_dcp_event(
                &tx,
                &ctx_clone,
                DcpWorkerEvent::ScanFinished {
                    root,
                    stats,
                    adobe_sources,
                },
            );
        });
    }

    fn start_dcp_open_folder(&mut self, ctx: &egui::Context) {
        let root = self
            .dcp_modal
            .library_root
            .clone()
            .unwrap_or_else(dcp::dcp_library_root);
        let tx = self.begin_dcp_task();
        let ctx_clone = ctx.clone();
        thread::spawn(move || {
            if let Err(err) = fs::create_dir_all(&root) {
                let msg = format_dcp_library_error(
                    &format!("Failed to create '{}': {err}", root.display()),
                    &root,
                );
                send_dcp_event(&tx, &ctx_clone, DcpWorkerEvent::OpenFolderFailed(msg));
                return;
            }
            if let Err(err) = open_folder_in_file_manager(&root) {
                send_dcp_event(&tx, &ctx_clone, DcpWorkerEvent::OpenFolderFailed(err));
            }
        });
    }

    fn start_dcp_rebuild(&mut self, ctx: &egui::Context) {
        if self.dcp_modal.is_busy() {
            return;
        }
        let root = self
            .dcp_modal
            .library_root
            .clone()
            .unwrap_or_else(dcp::dcp_library_root);
        let tx = self.begin_dcp_task();
        self.dcp_modal.rebuilding = true;
        self.dcp_modal.error_message = None;
        self.dcp_modal.info_message = None;
        let ctx_clone = ctx.clone();
        thread::spawn(move || {
            let result = dcp_library::rebuild_library_index(&root);
            send_dcp_event(
                &tx,
                &ctx_clone,
                DcpWorkerEvent::RebuildFinished { root, result },
            );
        });
    }

    fn start_dcp_import(
        &mut self,
        ctx: &egui::Context,
        source: ImportSource,
        supported_vendors_only: bool,
    ) {
        if self.dcp_modal.is_busy() {
            return;
        }
        let root = self
            .dcp_modal
            .library_root
            .clone()
            .unwrap_or_else(dcp::dcp_library_root);
        let tx = self.begin_dcp_task();
        self.dcp_modal.importing = true;
        self.dcp_modal.summary = None;
        self.dcp_modal.info_message = None;
        self.dcp_modal.error_message = None;
        self.dcp_modal.progress = Some(ImportProgress::default());
        let cancel = Arc::new(AtomicBool::new(false));
        self.dcp_modal.cancel_flag = Arc::clone(&cancel);
        let ctx_clone = ctx.clone();
        thread::spawn(move || {
            let options = ImportOptions {
                dry_run: false,
                supported_vendors_only,
            };
            let tx_prog = tx.clone();
            let ctx_prog = ctx_clone.clone();
            let result = dcp_library::import_dcp_sources(&source, &root, options, &cancel, |p| {
                send_dcp_event(
                    &tx_prog,
                    &ctx_prog,
                    DcpWorkerEvent::ImportProgress(p.clone()),
                );
            });
            let stats = dcp_library::DcpLibraryIndex::load_from_root(&root).map(|idx| idx.stats());
            send_dcp_event(
                &tx,
                &ctx_clone,
                DcpWorkerEvent::ImportFinished {
                    root,
                    result,
                    stats,
                },
            );
        });
    }

    fn drain_dcp_events(&mut self, ctx: &egui::Context) {
        for upd in self.dcp_modal.drain_worker_events() {
            if upd.only_if_stats_changed && upd.stats == self.dcp_library_stats_cached {
                self.dcp_library_available = upd.stats.is_some_and(|(_, models)| models > 0);
                continue;
            }
            let auto_enable = upd.suggest_auto_enable && !self.raw_use_dcp;
            self.on_dcp_library_updated(ctx, upd.stats, auto_enable);
        }
    }

    fn render_dcp_modal_window(&mut self, ctx: &egui::Context) {
        if !self.dcp_modal.open {
            return;
        }
        let busy = self.dcp_modal.importing || self.dcp_modal.rebuilding;
        let mut close_clicked = false;
        let scrim_close = ui::widgets::show_studio_modal(
            ctx,
            "dcp_profiles_modal",
            480.0,
            "Color Profiles (DCP)",
            "Camera-matching .dcp library & Adobe CameraRaw import",
            |ui| {
                let max_body_h = (ctx.content_rect().height() - 180.0).clamp(320.0, 620.0);
                egui::ScrollArea::vertical()
                    .max_height(max_body_h)
                    .auto_shrink([false, true])
                    .show(ui, |ui| {
                        ui.set_width(ui.available_width());
                        self.render_dcp_modal_contents(ui, ctx);
                    });
            },
            |ui| {
                ui.horizontal(|ui| {
                    ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                        if ui
                            .add_enabled(
                                !busy,
                                egui::Button::new("Close").min_size(egui::vec2(0.0, 28.0)),
                            )
                            .clicked()
                        {
                            close_clicked = true;
                        }
                    });
                });
            },
        );
        if (scrim_close && !busy) || close_clicked {
            self.dcp_modal.open = false;
        }
    }

    fn render_dcp_modal_contents(&mut self, ui: &mut egui::Ui, ctx: &egui::Context) {
        let busy = self.dcp_modal.is_busy();
        let mut open_folder_clicked = false;
        let mut rebuild_clicked = false;
        let mut rescan_clicked = false;
        let mut import_adobe_clicked = false;
        let mut cancel_clicked = false;
        let mut download_dng_clicked = false;
        let mut import_folder_clicked = false;
        let mut import_files_clicked = false;

        // ── Section 1: Current Library ─────────────────────────────────────────
        ui::widgets::studio_card_frame().show(ui, |ui| {
            ui.set_min_width(ui.available_width());
            ui.spacing_mut().item_spacing = egui::vec2(8.0, 8.0);
            ui.label(
                egui::RichText::new("CURRENT LIBRARY")
                    .font(ui::theme::font_inter_semibold(10.5))
                    .color(ui::theme::OUTLINE),
            );
            let root_text = self
                .dcp_modal
                .library_root
                .as_ref()
                .map(|p| p.display().to_string())
                .unwrap_or_else(|| "Resolving library path...".to_string());
            ui.label(
                egui::RichText::new(root_text)
                    .font(ui::theme::font_mono(11.0))
                    .color(ui::theme::ON_SURFACE_VARIANT),
            );

            let (status_text, status_color) = match self.dcp_modal.library_stats {
                Some((vendors, models)) if models > 0 => (
                    format!("{vendors} vendors · {models} models"),
                    ui::theme::PRIMARY,
                ),
                _ if self.dcp_modal.scanning => (
                    "Scanning library...".to_string(),
                    ui::theme::ON_SURFACE_VARIANT,
                ),
                _ => ("Not set up".to_string(), ui::theme::AMBER),
            };
            ui.label(
                egui::RichText::new(status_text)
                    .font(ui::theme::font_inter_medium(12.5))
                    .color(status_color),
            );

            ui.horizontal_wrapped(|ui| {
                if ui
                    .add_enabled(
                        !busy,
                        egui::Button::new("Open Folder").min_size(egui::vec2(0.0, 28.0)),
                    )
                    .clicked()
                {
                    open_folder_clicked = true;
                }
                if ui
                    .add_enabled(
                        !busy,
                        egui::Button::new("Rebuild Index").min_size(egui::vec2(0.0, 28.0)),
                    )
                    .clicked()
                {
                    rebuild_clicked = true;
                }
            });
        });

        // ── Section 2: Adobe CameraRaw ─────────────────────────────────────────
        ui::widgets::studio_card_frame().show(ui, |ui| {
            ui.set_min_width(ui.available_width());
            ui.spacing_mut().item_spacing = egui::vec2(8.0, 8.0);
            ui.label(
                egui::RichText::new("ADOBE CAMERARAW")
                    .font(ui::theme::font_inter_semibold(10.5))
                    .color(ui::theme::OUTLINE),
            );

            if self.dcp_modal.scanning && self.dcp_modal.adobe_sources.is_empty() {
                ui.label(
                    egui::RichText::new("Scanning standard Adobe CameraProfiles locations...")
                        .font(egui::FontId::proportional(12.0))
                        .color(ui::theme::ON_SURFACE_VARIANT),
                );
            } else if !self.dcp_modal.adobe_sources.is_empty() {
                for src in &self.dcp_modal.adobe_sources {
                    ui.label(
                        egui::RichText::new(&src.label)
                            .font(ui::theme::font_inter_medium(12.0))
                            .color(ui::theme::ON_SURFACE),
                    );
                    ui.label(
                        egui::RichText::new(src.path.display().to_string())
                            .font(ui::theme::font_mono(10.5))
                            .color(ui::theme::OUTLINE),
                    );
                }

                ui.add_enabled(
                    !busy,
                    egui::Checkbox::new(
                        &mut self.dcp_modal.supported_vendors_only,
                        "Supported brands only (Nikon, Sony, Canon, OM System)",
                    ),
                );

                ui.horizontal_wrapped(|ui| {
                    if ui::widgets::studio_cta_button(
                        ui,
                        "Import from Adobe",
                        None,
                        !busy,
                        false,
                    )
                    .clicked()
                    {
                        import_adobe_clicked = true;
                    }
                    if ui
                        .add_enabled(
                            !busy,
                            egui::Button::new("Re-scan").min_size(egui::vec2(0.0, 28.0)),
                        )
                        .clicked()
                    {
                        rescan_clicked = true;
                    }
                });
            } else {
                ui.label(
                    egui::RichText::new(
                        "No Adobe CameraRaw profile folder detected. rawpicker does not bundle third-party .dcp profiles.",
                    )
                    .font(egui::FontId::proportional(12.0))
                    .color(ui::theme::ON_SURFACE_VARIANT),
                );
                ui.label(
                    egui::RichText::new(
                        "1. Download & install the free Adobe DNG Converter (no Creative Cloud subscription required).\n\
                         2. Click Re-scan below, then click Import from Adobe.\n\
                         3. Optional: you can uninstall Adobe DNG Converter afterward.",
                    )
                    .font(egui::FontId::proportional(11.5))
                    .color(ui::theme::OUTLINE),
                );
                ui.horizontal_wrapped(|ui| {
                    if ui::widgets::studio_cta_button(
                        ui,
                        "Download Adobe DNG Converter",
                        None,
                        !busy,
                        false,
                    )
                    .clicked()
                    {
                        download_dng_clicked = true;
                    }
                    if ui
                        .add_enabled(
                            !busy,
                            egui::Button::new("Re-scan").min_size(egui::vec2(0.0, 28.0)),
                        )
                        .clicked()
                    {
                        rescan_clicked = true;
                    }
                });
            }

            if self.dcp_modal.importing {
                ui.add_space(2.0);
                if let Some(ref prog) = self.dcp_modal.progress {
                    let frac = if prog.total > 0 {
                        (prog.processed as f32 / prog.total as f32).clamp(0.0, 1.0)
                    } else {
                        0.0
                    };
                    let text = if prog.total > 0 {
                        format!(
                            "Importing ({}/{}) · copied {}, unchanged {}, skipped {}",
                            prog.processed, prog.total, prog.copied, prog.unchanged, prog.skipped
                        )
                    } else if prog.scanned > 0 {
                        format!("Scanning profiles... ({} found)", prog.scanned)
                    } else {
                        "Scanning profiles...".to_string()
                    };
                    ui.add(
                        egui::ProgressBar::new(frac)
                            .text(text)
                            .desired_height(20.0)
                            .fill(ui::theme::PRIMARY_CONTAINER),
                    );
                    ui.horizontal(|ui| {
                        if !prog.current_file.is_empty() {
                            ui.label(
                                egui::RichText::new(&prog.current_file)
                                    .font(ui::theme::font_mono(10.5))
                                    .color(ui::theme::OUTLINE),
                            );
                        }
                        ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                            if ui
                                .add(egui::Button::new("Cancel").min_size(egui::vec2(0.0, 24.0)))
                                .clicked()
                            {
                                cancel_clicked = true;
                            }
                        });
                    });
                } else if ui
                    .add(egui::Button::new("Cancel").min_size(egui::vec2(0.0, 24.0)))
                    .clicked()
                {
                    cancel_clicked = true;
                }
            }
        });

        // ── Section 3: Custom Import ───────────────────────────────────────────
        ui::widgets::studio_card_frame().show(ui, |ui| {
            ui.set_min_width(ui.available_width());
            ui.spacing_mut().item_spacing = egui::vec2(8.0, 8.0);
            ui.label(
                egui::RichText::new("CUSTOM IMPORT")
                    .font(ui::theme::font_inter_semibold(10.5))
                    .color(ui::theme::OUTLINE),
            );
            ui.label(
                egui::RichText::new("Import custom or third-party .dcp profiles (all brands).")
                    .font(egui::FontId::proportional(11.5))
                    .color(ui::theme::ON_SURFACE_VARIANT),
            );
            ui.horizontal_wrapped(|ui| {
                if ui
                    .add_enabled(
                        !busy,
                        egui::Button::new("Import from Folder...").min_size(egui::vec2(0.0, 28.0)),
                    )
                    .clicked()
                {
                    import_folder_clicked = true;
                }
                if ui
                    .add_enabled(
                        !busy,
                        egui::Button::new("Import .dcp Files...").min_size(egui::vec2(0.0, 28.0)),
                    )
                    .clicked()
                {
                    import_files_clicked = true;
                }
            });
        });

        if let Some(ref info) = self.dcp_modal.info_message {
            ui.add_space(4.0);
            ui.label(
                egui::RichText::new(info)
                    .font(egui::FontId::proportional(12.0))
                    .color(ui::theme::PRIMARY),
            );
        }

        if let Some(ref summary) = self.dcp_modal.summary {
            if !summary.error_messages.is_empty() || !summary.conflict_messages.is_empty() {
                ui.add_space(2.0);
                for msg in summary.error_messages.iter().take(5) {
                    ui.label(
                        egui::RichText::new(msg)
                            .font(ui::theme::font_mono(10.5))
                            .color(ui::theme::AMBER),
                    );
                }
                for msg in summary.conflict_messages.iter().take(3) {
                    ui.label(
                        egui::RichText::new(msg)
                            .font(ui::theme::font_mono(10.5))
                            .color(ui::theme::OUTLINE),
                    );
                }
            }
        }

        if let Some(ref err) = self.dcp_modal.error_message {
            ui.add_space(4.0);
            ui.label(
                egui::RichText::new(err)
                    .font(egui::FontId::proportional(12.0))
                    .color(ui::theme::REJECT),
            );
        }

        if open_folder_clicked {
            self.start_dcp_open_folder(ctx);
        } else if rebuild_clicked {
            self.start_dcp_rebuild(ctx);
        } else if rescan_clicked {
            self.start_dcp_scan(ctx);
        } else if import_adobe_clicked {
            let paths: Vec<PathBuf> = self
                .dcp_modal
                .adobe_sources
                .iter()
                .map(|s| s.path.clone())
                .collect();
            let supported_only = self.dcp_modal.supported_vendors_only;
            self.start_dcp_import(ctx, ImportSource::AdobeDirs(paths), supported_only);
        } else if cancel_clicked {
            self.dcp_modal.cancel_flag.store(true, Ordering::Relaxed);
        } else if download_dng_clicked {
            if let Err(err) = open_browser(ADOBE_DNG_CONVERTER_URL) {
                self.dcp_modal.error_message = Some(err);
            }
        } else if import_folder_clicked {
            if let Some(dir) = rfd::FileDialog::new()
                .set_title("Select folder containing .dcp profiles")
                .pick_folder()
            {
                self.start_dcp_import(ctx, ImportSource::Folder(dir), false);
            }
        } else if import_files_clicked {
            if let Some(files) = rfd::FileDialog::new()
                .set_title("Select .dcp profile files")
                .add_filter("DCP Camera Profile", &["dcp", "DCP"])
                .pick_files()
            {
                if !files.is_empty() {
                    self.start_dcp_import(ctx, ImportSource::Files(files), false);
                }
            }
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
        self.drain_move_picked_events(ctx);
        self.drain_undo_move_events();
        self.drain_gdrive_events();
        self.drain_dcp_events(ctx);
        self.handle_dropped_files(ctx);
        self.flush_dirty_triage_if_due();
        self.refresh_grid_cache();
        self.handle_keyboard(ctx);
        self.maybe_dispatch_prefetch(ctx);

        // TopNavBar (44px, #1e2023, 1px #3c4a42 bottom hairline — DESIGN.md §4.1)
        self.render_top_nav_bar(ctx);

        // Bottom Status Bar (36px, #111317, 1px #262930 top hairline — DESIGN.md §4.2)
        self.render_status_bar(ctx);

        let show_empty_grid_after_move = self.files.is_empty()
            && self.view_mode == ViewMode::Grid
            && self.has_active_move_banner_for_folder();

        if self.files.is_empty() && !show_empty_grid_after_move {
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
                                egui::Stroke::new(1.0_f32, ui::theme::OUTLINE_VARIANT),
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
                                egui::Stroke::new(1.0_f32, ui::theme::OUTLINE_VARIANT),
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
        self.render_dcp_modal_window(ctx);
        self.render_batch_bl_export_window(ctx);
        self.render_export_jpg_window(ctx);
        self.render_move_picked_window(ctx);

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
                    egui::Stroke::new(1.0_f32, ui::theme::OUTLINE_VARIANT),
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
                                    if ui.selectable_label(self.viewport.fit_mode, "Fit").clicked()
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

                        let compact_pills = bar_rect.width() < 1300.0;
                        let combo_w = if compact_pills { 102.0 } else { 114.0 };
                        let current_cam = self.active_camera_make_model();
                        let camera_raw_lut_active = self.is_camera_raw_lut_active_on_current_photo();

                        // AF Box toggle
                        if ui::widgets::studio_toggle_pill(
                            ui,
                            if compact_pills { "" } else { "AF Box" },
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
                            if compact_pills { "" } else { "Heatmap" },
                            Some(ui::icons::Icon::Heatmap),
                            self.show_heatmap,
                            in_single,
                        )
                        .on_hover_text("Toggle Focus Sharpness Heatmap [H]")
                        .clicked()
                        {
                            self.toggle_heatmap();
                        }

                        // 3D LUT selector (always visible)
                        let active_cam_model_key = current_cam
                            .as_ref()
                            .and_then(|(make, model)| {
                                cube_lut::normalized_camera_model_key(make, model)
                            });
                        let (lut_label, lut_dimmed, lut_hover_tip) =
                            match (self.raw_use_cube_lut, &self.lut_selection) {
                                (true, Some(LutSelection::GlobalSrgb(p))) => {
                                    let stem = p
                                        .file_stem()
                                        .and_then(|s| s.to_str())
                                        .unwrap_or("LUT");
                                    (
                                        format!("LUT: {}", truncate_label(stem, 12)),
                                        false,
                                        format!("{stem} · sRGB 3D LUT"),
                                    )
                                }
                                (true, Some(LutSelection::CameraRaw { model_key, path })) => {
                                    let stem = path
                                        .file_stem()
                                        .and_then(|s| s.to_str())
                                        .unwrap_or("LUT");
                                    let is_mismatch = current_cam.is_some()
                                        && active_cam_model_key.as_deref()
                                            != Some(model_key.as_str());
                                    let tip = if is_mismatch {
                                        let cur_model = current_cam
                                            .as_ref()
                                            .map(|(_, m)| m.as_str())
                                            .unwrap_or("this camera");
                                        format!(
                                            "{stem} [RAW] is calibrated for another camera — bypassed on {cur_model}"
                                        )
                                    } else {
                                        format!(
                                            "{stem} [RAW] · camera-calibrated RAW LUT (bypasses DCP)"
                                        )
                                    };
                                    (
                                        format!("LUT: {}", truncate_label(stem, 12)),
                                        is_mismatch,
                                        tip,
                                    )
                                }
                                _ => (
                                    "LUT: Off".to_owned(),
                                    true,
                                    "Custom .cube 3D LUT (Off)".to_owned(),
                                ),
                            };
                        let mut lut_next_enabled = self.raw_use_cube_lut;
                        let mut lut_next_selection = self.lut_selection.clone();
                        let mut import_lut_clicked = false;
                        let mut open_lut_folder_clicked = false;
                        let mut rescan_luts_clicked = false;

                        let lut_selected_rt = if lut_dimmed {
                            egui::RichText::new(lut_label).color(ui::theme::OUTLINE)
                        } else {
                            egui::RichText::new(lut_label)
                        };
                        let lut_combo_resp = egui::ComboBox::from_id_salt("cube_lut_combo")
                            .width(combo_w)
                            .selected_text(lut_selected_rt)
                            .show_ui(ui, |ui| {
                                if ui
                                    .selectable_label(
                                        !lut_next_enabled || lut_next_selection.is_none(),
                                        "Off",
                                    )
                                    .clicked()
                                {
                                    lut_next_enabled = false;
                                }

                                let global_luts: Vec<CubeLutEntry> =
                                    self.lut_list_cache.global_srgb().to_vec();
                                let camera_luts: Vec<CubeLutEntry> =
                                    if let Some((ref make, ref model)) = current_cam {
                                        self.lut_list_cache.camera_raw(make, model).to_vec()
                                    } else {
                                        Vec::new()
                                    };

                                if !global_luts.is_empty() {
                                    ui.separator();
                                    ui.weak("Creative LUTs (sRGB)");
                                    for entry in &global_luts {
                                        let sel = lut_next_enabled
                                            && matches!(
                                                &lut_next_selection,
                                                Some(LutSelection::GlobalSrgb(p))
                                                    if p == &entry.path
                                            );
                                        let resp = ui.selectable_label(sel, &entry.stem);
                                        let resp = resp.on_hover_text(format!(
                                            "{} ({}³ sRGB LUT)",
                                            entry.title, entry.size
                                        ));
                                        if resp.clicked() {
                                            lut_next_enabled = true;
                                            lut_next_selection = Some(LutSelection::GlobalSrgb(
                                                entry.path.clone(),
                                            ));
                                        }
                                    }
                                }

                                if !camera_luts.is_empty() {
                                    if let Some(ref model_key) = active_cam_model_key {
                                        ui.separator();
                                        let cam_hdr = current_cam
                                            .as_ref()
                                            .map(|(_, m)| format!("Camera RAW LUTs ({m})"))
                                            .unwrap_or_else(|| "Camera RAW LUTs".to_string());
                                        ui.weak(cam_hdr);
                                        for entry in &camera_luts {
                                            let sel = lut_next_enabled
                                                && matches!(
                                                    &lut_next_selection,
                                                    Some(LutSelection::CameraRaw { path, .. })
                                                        if path == &entry.path
                                                );
                                            let item_label = format!("{} [RAW]", entry.stem);
                                            let resp = ui
                                                .selectable_label(sel, item_label)
                                                .on_hover_text(format!(
                                                    "{} ({}³ camera-calibrated RAW LUT — bypasses DCP)",
                                                    entry.title, entry.size
                                                ));
                                            if resp.clicked() {
                                                lut_next_enabled = true;
                                                lut_next_selection =
                                                    Some(LutSelection::CameraRaw {
                                                        model_key: model_key.clone(),
                                                        path: entry.path.clone(),
                                                    });
                                            }
                                        }
                                    }
                                }

                                if global_luts.is_empty() && camera_luts.is_empty() {
                                    ui.separator();
                                    ui.weak("No .cube LUTs installed");
                                }

                                ui.separator();
                                if ui
                                    .selectable_label(false, "Import .cube LUT...")
                                    .clicked()
                                {
                                    import_lut_clicked = true;
                                    ui.close();
                                }
                                if ui
                                    .selectable_label(false, "Open LUT Folder...")
                                    .clicked()
                                {
                                    open_lut_folder_clicked = true;
                                    ui.close();
                                }
                                if ui.selectable_label(false, "Rescan LUTs").clicked() {
                                    rescan_luts_clicked = true;
                                    ui.close();
                                }
                            });
                        let lut_tip = self
                            .current_photo()
                            .filter(|_| self.raw_use_cube_lut)
                            .and_then(|p| p.cube_error.as_deref())
                            .map(|err| format!("LUT error: {err}"))
                            .unwrap_or(lut_hover_tip);
                        lut_combo_resp.response.on_hover_text(lut_tip);

                        if lut_next_enabled != self.raw_use_cube_lut
                            || lut_next_selection != self.lut_selection
                        {
                            self.raw_use_cube_lut = lut_next_enabled;
                            self.lut_selection = lut_next_selection;
                            self.sync_color_prefs_and_persist();
                            self.on_raw_grading_changed();
                        }
                        if import_lut_clicked {
                            self.import_cube_lut_dialog(ctx);
                        } else if open_lut_folder_clicked {
                            self.open_lut_folder();
                        } else if rescan_luts_clicked {
                            self.on_cube_library_updated(ctx);
                        }

                        // DCP combo / Import CTA (always visible in Welcome, Grid, and Detail views)
                        let mut open_dcp_modal_from_topbar = false;
                        if !self.dcp_library_available {
                            if ui::widgets::studio_toggle_pill(
                                ui,
                                "DCP: Import...",
                                None,
                                false,
                                true,
                            )
                            .on_hover_text("Import Camera Matching DCP Profiles")
                            .clicked()
                            {
                                open_dcp_modal_from_topbar = true;
                            }
                        } else {
                            let available_dcps: Vec<PathBuf> =
                                if let Some((ref make, ref model)) = current_cam {
                                    self.dcp_list_cache
                                        .entry((make.clone(), model.clone()))
                                        .or_insert_with(|| dcp::list_camera_dcps(make, model))
                                        .clone()
                                } else {
                                    Vec::new()
                                };
                            let cam_make = current_cam.as_ref().map(|(mk, _)| mk.as_str());
                            let cam_model = current_cam.as_ref().map(|(_, md)| md.as_str());
                            let model_key = current_cam.as_ref().map(|(_, m)| m.clone());
                            let prev_choice = model_key
                                .as_ref()
                                .and_then(|m| self.dcp_choice_by_model.get(m).cloned().flatten());
                            let photo_dcp_ctx = self.current_photo().map(|p| {
                                (
                                    p.dcp_profile_name.clone(),
                                    p.gpu_raw_info.is_some(),
                                    exif_look_display_name(&p.exif).map(ToString::to_string),
                                    if prev_choice.is_some() {
                                        Some(p.exif.clone())
                                    } else {
                                        None
                                    },
                                )
                            });
                            let (photo_dcp_stem, photo_has_gpu_raw, exif_look, exif_auto_stem) =
                                match photo_dcp_ctx {
                                    Some((dcp_name, has_gpu, look, None)) => {
                                        (dcp_name.clone(), has_gpu, look, dcp_name)
                                    }
                                    Some((dcp_name, has_gpu, look, Some(exif))) => {
                                        let auto_stem = self.ui_dcp_cache.resolve_auto(&exif).1;
                                        (dcp_name, has_gpu, look, auto_stem)
                                    }
                                    None => (None, false, None, None),
                                };

                            let mut dcp_action: Option<(DcpDropdownAction, Option<PathBuf>)> = None;
                            let (dcp_label, dcp_none_state) = if !self.raw_use_dcp {
                                ("DCP: Off".to_owned(), false)
                            } else if let Some(ref path) = prev_choice {
                                let stem = path
                                    .file_stem()
                                    .and_then(|s| s.to_str())
                                    .unwrap_or("DCP");
                                let compact = compact_dcp_pill_name(stem, cam_make, cam_model);
                                (format!("DCP: {}", truncate_label(&compact, 12)), false)
                            } else if let Some(ref stem) = photo_dcp_stem {
                                let compact = compact_dcp_pill_name(stem, cam_make, cam_model);
                                (format!("DCP: {}", truncate_label(&compact, 12)), false)
                            } else if photo_has_gpu_raw {
                                ("DCP: None".to_owned(), true)
                            } else {
                                ("DCP: EXIF".to_owned(), false)
                            };
                            let selected_rt =
                                if !self.raw_use_dcp || camera_raw_lut_active || dcp_none_state {
                                    egui::RichText::new(dcp_label).color(ui::theme::OUTLINE)
                                } else {
                                    egui::RichText::new(dcp_label)
                                };
                            let exif_match_row_label = match &exif_auto_stem {
                                Some(stem) => {
                                    let short = compact_dcp_pill_name(stem, cam_make, cam_model);
                                    format!("Match Camera EXIF ({short})")
                                }
                                None => "Match Camera EXIF".to_owned(),
                            };
                            let dcp_combo_resp =
                                egui::ComboBox::from_id_salt("dcp_profile_combo")
                                    .width(combo_w)
                                    .selected_text(selected_rt)
                                    .show_ui(ui, |ui| {
                                        if ui
                                            .selectable_label(!self.raw_use_dcp, "Off")
                                            .clicked()
                                        {
                                            dcp_action = Some((DcpDropdownAction::Off, None));
                                        }
                                        if ui
                                            .selectable_label(
                                                self.raw_use_dcp && prev_choice.is_none(),
                                                &exif_match_row_label,
                                            )
                                            .clicked()
                                        {
                                            dcp_action =
                                                Some((DcpDropdownAction::SelectAuto, None));
                                        }
                                        if let Some(ref model) = model_key {
                                            ui.separator();
                                            ui.weak(format!("Manual Override ({model})"));
                                            if available_dcps.is_empty() {
                                                ui.weak("No DCP profiles for this camera");
                                            } else {
                                                for dcp_path in &available_dcps {
                                                    let full_stem = dcp_path
                                                        .file_stem()
                                                        .and_then(|s| s.to_str())
                                                        .unwrap_or("Unknown");
                                                    let short_label =
                                                        strip_camera_prefix_from_dcp_stem(
                                                            full_stem, cam_make, cam_model,
                                                        );
                                                    let sel = self.raw_use_dcp
                                                        && prev_choice.as_ref() == Some(dcp_path);
                                                    if ui
                                                        .selectable_label(sel, short_label)
                                                        .on_hover_text(full_stem)
                                                        .clicked()
                                                    {
                                                        dcp_action = Some((
                                                            DcpDropdownAction::SelectManual,
                                                            Some(dcp_path.clone()),
                                                        ));
                                                    }
                                                }
                                            }
                                        } else {
                                            ui.separator();
                                            ui.weak("Open a photo to override profile");
                                        }
                                        ui.separator();
                                        if ui
                                            .selectable_label(
                                                false,
                                                "Manage / Import DCP Profiles...",
                                            )
                                            .clicked()
                                        {
                                            open_dcp_modal_from_topbar = true;
                                            ui.close();
                                        }
                                    });
                            let dcp_hover_tip = if camera_raw_lut_active {
                                "Bypassed while Camera-RAW LUT is active (select a DCP to switch)"
                                    .to_owned()
                            } else if !self.raw_use_dcp {
                                "Camera Matching DCP is Off — using Linear Matrix".to_owned()
                            } else if let Some(ref path) = prev_choice {
                                let full_stem = path
                                    .file_stem()
                                    .and_then(|s| s.to_str())
                                    .unwrap_or("DCP");
                                format!("{full_stem} · manual override")
                            } else if let Some(ref full_stem) = photo_dcp_stem {
                                match exif_look.as_deref() {
                                    Some(look) => {
                                        format!("{full_stem} · matched from RAW EXIF ({look})")
                                    }
                                    None => format!("{full_stem} · matched from RAW EXIF"),
                                }
                            } else if photo_has_gpu_raw {
                                let model_disp = cam_model.unwrap_or("this camera");
                                format!(
                                    "No DCP profile found for {model_disp} — using Linear Matrix"
                                )
                            } else {
                                "Match Camera EXIF DCP profile automatically".to_owned()
                            };
                            dcp_combo_resp.response.on_hover_text(dcp_hover_tip);
                            if let Some((action, manual_path)) = dcp_action {
                                let choice_changed = match (&model_key, action) {
                                    (Some(model), DcpDropdownAction::SelectAuto) => {
                                        let changed = prev_choice.is_some();
                                        self.dcp_choice_by_model.insert(model.clone(), None);
                                        changed
                                    }
                                    (Some(model), DcpDropdownAction::SelectManual) => {
                                        let changed = prev_choice != manual_path;
                                        self.dcp_choice_by_model.insert(model.clone(), manual_path);
                                        changed
                                    }
                                    _ => false,
                                };
                                let flags_changed = apply_dcp_selection_transition(
                                    &mut self.raw_use_dcp,
                                    &mut self.raw_use_cube_lut,
                                    action,
                                    camera_raw_lut_active,
                                );
                                if flags_changed {
                                    self.sync_color_prefs_and_persist();
                                }
                                if choice_changed || flags_changed {
                                    self.on_raw_grading_changed();
                                }
                            }
                        }
                        if open_dcp_modal_from_topbar {
                            self.open_dcp_modal(ctx);
                        }

                        // Color Space combo (compact, no "Color: " prefix)
                        let prev_cs = self.display_color_space;
                        ui.add_enabled_ui(has_files, |ui| {
                            egui::ComboBox::from_id_salt("display_color_space")
                                .width(78.0)
                                .selected_text(self.display_color_space.label())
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
                                })
                                .response
                                .on_hover_text("Display Color Space");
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
        let mut dcp_toggled = false;
        let mut lut_toggled = false;
        let mut bl_toggled = false;
        let mut open_dcp_modal = false;
        let mut open_gdrive = false;
        let camera_raw_lut_active = self.is_camera_raw_lut_active_on_current_photo();

        let resp = egui::Area::new(egui::Id::new("topnav_overflow_popover"))
            .order(egui::Order::Foreground)
            .fixed_pos(anchor_pos)
            .show(ctx, |ui| {
                egui::Frame::new()
                    .fill(ui::theme::SURFACE_CONTAINER)
                    .stroke(egui::Stroke::new(1.0_f32, ui::theme::OUTLINE_VARIANT))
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
                                let active_profile_sub = if camera_raw_lut_active {
                                    "Bypassed by Camera RAW LUT".to_string()
                                } else if !self.raw_use_dcp {
                                    "Active: Off".to_string()
                                } else if let Some(photo) = self.current_photo() {
                                    let mk = photo.exif.camera_make.as_deref();
                                    let md = photo.exif.camera_model.as_deref();
                                    let manual_override = photo
                                        .gpu_raw_info
                                        .as_ref()
                                        .and_then(|r| r.dcp_override.as_deref())
                                        .or_else(|| {
                                            md.map(str::trim).filter(|m| !m.is_empty()).and_then(
                                                |m| {
                                                    self.dcp_choice_by_model
                                                        .get(m)
                                                        .and_then(|o| o.as_deref())
                                                },
                                            )
                                        });
                                    if let Some(ov_path) = manual_override {
                                        let stem = ov_path
                                            .file_stem()
                                            .and_then(|s| s.to_str())
                                            .unwrap_or("DCP");
                                        let short = compact_dcp_pill_name(stem, mk, md);
                                        format!("Active: {} (Manual)", truncate_label(&short, 16))
                                    } else if let Some(ref stem) = photo.dcp_profile_name {
                                        let short = compact_dcp_pill_name(stem, mk, md);
                                        format!("Active: {} (EXIF)", truncate_label(&short, 16))
                                    } else if photo.gpu_raw_info.is_some() {
                                        "Active: None (Linear)".to_string()
                                    } else {
                                        "Active: Match Camera EXIF".to_string()
                                    }
                                } else {
                                    "Active: Match Camera EXIF".to_string()
                                };
                                ui.label(
                                    egui::RichText::new(active_profile_sub)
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
                                        dcp_toggled = true;
                                        redevelop = true;
                                    }
                                },
                            );
                        });

                        // Manage DCP Profiles... row
                        let (dcp_row_r, dcp_row_resp) = ui.allocate_exact_size(
                            egui::vec2(ui.available_width(), 26.0),
                            egui::Sense::click(),
                        );
                        dcp_row_resp.widget_info(|| {
                            egui::WidgetInfo::labeled(
                                egui::WidgetType::Button,
                                true,
                                "Manage DCP Profiles...",
                            )
                        });
                        if dcp_row_resp.hovered() {
                            ui.painter().rect_filled(
                                dcp_row_r,
                                egui::CornerRadius::same(6),
                                ui::theme::SURFACE_HIGH,
                            );
                        }
                        ui.painter().text(
                            egui::pos2(dcp_row_r.left() + 8.0, dcp_row_r.center().y),
                            egui::Align2::LEFT_CENTER,
                            "Manage DCP Profiles...",
                            ui::theme::font_inter_medium(12.0),
                            ui::theme::ON_SURFACE,
                        );
                        let status_badge = match self.dcp_library_stats_cached {
                            Some((_, models)) if models > 0 => format!("{models} models"),
                            _ => "Not imported".to_string(),
                        };
                        let badge_color = if self.dcp_library_available {
                            ui::theme::ON_SURFACE_VARIANT
                        } else {
                            ui::theme::AMBER
                        };
                        ui.painter().text(
                            egui::pos2(dcp_row_r.right() - 16.0, dcp_row_r.center().y),
                            egui::Align2::RIGHT_CENTER,
                            status_badge,
                            ui::theme::font_mono(10.5),
                            badge_color,
                        );
                        ui.painter().text(
                            egui::pos2(dcp_row_r.right() - 6.0, dcp_row_r.center().y),
                            egui::Align2::RIGHT_CENTER,
                            "\u{203A}",
                            ui::theme::font_inter_medium(14.0),
                            ui::theme::OUTLINE,
                        );
                        if dcp_row_resp.clicked() {
                            open_dcp_modal = true;
                        }

                        // LUT
                        let has_lut_selected = self.lut_selection.is_some();
                        let active_cam_key = self.active_camera_make_model().and_then(
                            |(mk, md)| cube_lut::normalized_camera_model_key(&mk, &md),
                        );
                        ui.horizontal(|ui| {
                            ui.vertical(|ui| {
                                ui.spacing_mut().item_spacing.y = 2.0;
                                ui.label(
                                    egui::RichText::new("LUT")
                                        .font(ui::theme::font_inter_medium(12.5))
                                        .color(ui::theme::ON_SURFACE),
                                );
                                let lut_sub = match &self.lut_selection {
                                    None => "Select a .cube LUT in top bar".to_string(),
                                    Some(_) if !self.raw_use_cube_lut => "Active: Off".to_string(),
                                    Some(LutSelection::GlobalSrgb(p)) => {
                                        let stem = p
                                            .file_stem()
                                            .and_then(|s| s.to_str())
                                            .unwrap_or("LUT");
                                        format!("Active: {} (sRGB)", truncate_label(stem, 16))
                                    }
                                    Some(LutSelection::CameraRaw { model_key, path }) => {
                                        let stem = path
                                            .file_stem()
                                            .and_then(|s| s.to_str())
                                            .unwrap_or("LUT");
                                        if active_cam_key.is_some()
                                            && active_cam_key.as_deref() != Some(model_key.as_str())
                                        {
                                            format!(
                                                "Bypassed: {} (other cam)",
                                                truncate_label(stem, 12)
                                            )
                                        } else {
                                            format!("Active: {} (RAW)", truncate_label(stem, 16))
                                        }
                                    }
                                };
                                ui.label(
                                    egui::RichText::new(lut_sub)
                                        .font(ui::theme::font_mono(10.5))
                                        .color(ui::theme::OUTLINE),
                                );
                            });
                            ui.with_layout(
                                egui::Layout::right_to_left(egui::Align::Center),
                                |ui| {
                                    ui.add_enabled_ui(has_lut_selected, |ui| {
                                        if ui::widgets::studio_switch(
                                            ui,
                                            &mut self.raw_use_cube_lut,
                                            ui::theme::PRIMARY_CONTAINER,
                                            "LUT",
                                        )
                                        .changed()
                                        {
                                            lut_toggled = true;
                                            redevelop = true;
                                        }
                                    });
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
                            let (dots_r, _) = ui
                                .allocate_exact_size(egui::vec2(16.0, 12.0), egui::Sense::hover());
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

        if dcp_toggled || lut_toggled {
            if dcp_toggled && self.raw_use_dcp && camera_raw_lut_active {
                self.raw_use_cube_lut = false;
            }
            if self.lut_selection.is_none() {
                self.raw_use_cube_lut = false;
            }
            self.sync_color_prefs_and_persist();
            if dcp_toggled && self.raw_use_dcp && !self.dcp_library_available {
                open_dcp_modal = true;
            }
        }
        if bl_toggled {
            self.on_black_level_fix_toggled();
        }
        if redevelop {
            self.on_raw_grading_changed();
        }
        if open_dcp_modal {
            self.overflow_popover_open = false;
            self.open_dcp_modal(ctx);
        } else if open_gdrive {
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
                .stroke(egui::Stroke::new(1.0_f32, ui::theme::OUTLINE_VARIANT))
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
                            egui::Stroke::new(1.0_f32, ui::theme::OUTLINE_VARIANT),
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
                                    egui::Stroke::new(1.0_f32, ui::theme::OUTLINE_VARIANT),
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
        self.gdrive.open
            || self.dcp_modal.open
            || self.bl_export_dialog.open
            || self.jpg_export_dialog.open
            || self.move_picked_dialog.open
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
                    .stroke(egui::Stroke::new(2.0_f32, ui::theme::PRIMARY))
                    .corner_radius(egui::CornerRadius::same(12))
                    .shadow(ui::theme::popup_shadow())
                    .inner_margin(egui::Margin::symmetric(28, 24))
                    .show(ui, |ui| {
                        ui.set_width((card_w - 56.0).max(140.0));
                        ui.vertical_centered(|ui| {
                            let (icon_r, _) = ui
                                .allocate_exact_size(egui::vec2(36.0, 36.0), egui::Sense::hover());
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
                    egui::Stroke::new(1.0_f32, ui::theme::STATUS_BORDER),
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
                egui::Stroke::new(1.0_f32, border),
                egui::StrokeKind::Inside,
            );

            ui.painter().circle_filled(
                egui::pos2(rect.left() + 13.0, rect.center().y),
                3.0,
                dot_color,
            );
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
                egui::Stroke::new(1.0_f32, ui::theme::AMBER_BORDER),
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
        if self.files.is_empty() && !self.has_active_move_banner_for_folder() {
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

                            // Sort dropdown (rightmost)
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

                            // Move / Copy Picked CTA (adjacent to Sort dropdown)
                            let (_, picked_count, _, _) = self.triage_counts();
                            let move_btn_label = match self.prefs.move_mode {
                                MoveMode::Move => format!("Move Picked ({picked_count})..."),
                                MoveMode::Copy => format!("Copy Picked ({picked_count})..."),
                            };
                            let batch_busy = self.any_batch_op_running();
                            let move_btn_enabled = picked_count > 0 && !batch_busy;
                            let move_btn_resp = ui::widgets::studio_cta_button(
                                ui,
                                &move_btn_label,
                                Some(ui::icons::Icon::Folder),
                                move_btn_enabled,
                                false,
                            );
                            let move_btn_resp = if picked_count == 0 {
                                move_btn_resp
                                    .on_disabled_hover_text("Mark photos as Picked [P] first")
                            } else if batch_busy {
                                move_btn_resp.on_disabled_hover_text(
                                    "Wait for the active background operation to finish",
                                )
                            } else {
                                move_btn_resp.on_hover_text(
                                    "Organize Picked RAWs into _Picked_RAWs/ with auto Z8/Z9 BL fix",
                                )
                            };
                            if move_btn_resp.clicked() {
                                self.open_move_picked_dialog(ui.ctx());
                            }

                            if self.bl_issue_count > 0 {
                                let (div_rect, _) = ui.allocate_exact_size(
                                    egui::vec2(1.0, 18.0),
                                    egui::Sense::hover(),
                                );
                                ui.painter().rect_filled(
                                    div_rect,
                                    egui::CornerRadius::ZERO,
                                    ui::theme::OUTLINE_VARIANT,
                                );

                                let bl_btn = egui::Button::new(
                                    egui::RichText::new(format!(
                                        "Export Fixed NEF ({})",
                                        self.bl_issue_count
                                    ))
                                    .font(ui::theme::font_inter_semibold(12.0))
                                    .color(ui::theme::AMBER_DARK_BG),
                                )
                                .fill(ui::theme::AMBER)
                                .stroke(egui::Stroke::new(1.0_f32, ui::theme::AMBER))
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
                    egui::Stroke::new(1.0_f32, ui::theme::OUTLINE_VARIANT),
                );
            });

        self.refresh_grid_cache();
        let visible = self.visible_indices();
        let completion_card_info = self
            .move_result_banner
            .as_ref()
            .filter(|b| {
                self.triage_filter == TriageFilter::Picked
                    && visible.is_empty()
                    && b.completion_card_eligible
                    && self.folder.as_ref() == Some(&b.folder)
            })
            .cloned();

        if completion_card_info.is_none() {
            self.render_move_result_banner(ui);
        }

        if visible.is_empty() {
            if let Some(info) = completion_card_info {
                let has_undo_manifest = self
                    .last_move_manifest
                    .as_ref()
                    .is_some_and(|m| m.source_folder == info.folder);
                let can_undo = has_undo_manifest && !self.any_batch_op_running();
                let card_w = 460.0_f32.min((ui.available_width() - 32.0).max(260.0));
                ui.vertical_centered(|ui| {
                    ui.add_space(56.0);
                    egui::Frame::new()
                        .fill(ui::theme::SURFACE_LOW)
                        .stroke(egui::Stroke::new(1.0_f32, ui::theme::PRIMARY_TINT_BORDER))
                        .corner_radius(egui::CornerRadius::same(12))
                        .inner_margin(egui::Margin::symmetric(28, 24))
                        .show(ui, |ui| {
                            ui.set_width(card_w - 56.0);
                            ui.vertical_centered(|ui| {
                                ui.label(
                                    egui::RichText::new(format!(
                                        "Moved {} · BL-Fixed {} to {PICKED_SUBFOLDER_NAME}/",
                                        info.moved_raw_count, info.bl_fixed_exported_count
                                    ))
                                    .font(ui::theme::font_inter_semibold(15.0))
                                    .color(ui::theme::PRIMARY),
                                );
                                ui.add_space(6.0);
                                ui.label(
                                    egui::RichText::new(
                                        "All Picked RAW photos have been organized into the subfolder.",
                                    )
                                    .font(ui::theme::font_inter_medium(12.0))
                                    .color(ui::theme::ON_SURFACE_VARIANT),
                                );
                                ui.add_space(16.0);
                                ui.horizontal_wrapped(|ui| {
                                    ui.spacing_mut().item_spacing = egui::vec2(8.0, 8.0);
                                    if ui::widgets::studio_cta_button(
                                        ui,
                                        &format!("Open {PICKED_SUBFOLDER_NAME}"),
                                        Some(ui::icons::Icon::Folder),
                                        true,
                                        false,
                                    )
                                    .clicked()
                                    {
                                        self.open_picked_subfolder_in_os(&info.dest_folder);
                                    }
                                    if ui::widgets::studio_toggle_pill(
                                        ui,
                                        "Show All",
                                        None,
                                        false,
                                        true,
                                    )
                                    .clicked()
                                    {
                                        self.set_triage_filter(TriageFilter::All);
                                    }
                                    if has_undo_manifest {
                                        let undo_label = if self.undo_in_progress {
                                            "Undoing..."
                                        } else {
                                            "Undo Move"
                                        };
                                        if ui
                                            .add_enabled(can_undo, egui::Button::new(undo_label))
                                            .clicked()
                                        {
                                            self.start_undo_move(ui.ctx());
                                        }
                                    }
                                });
                            });
                        });
                });
            } else {
                ui.centered_and_justified(|ui| {
                    ui.vertical_centered(|ui| {
                        ui.add_space(60.0);
                        if self.files.is_empty() {
                            ui.label(
                                egui::RichText::new(
                                    "All RAW photos have been moved out of this folder.",
                                )
                                .color(ui::theme::ON_SURFACE_VARIANT),
                            );
                        } else {
                            ui.label(
                                egui::RichText::new("No photos match the current triage filter.")
                                    .color(ui::theme::ON_SURFACE_VARIANT),
                            );
                            ui.add_space(10.0);
                            if ui::widgets::studio_toggle_pill(
                                ui,
                                "Reset Filters",
                                None,
                                true,
                                true,
                            )
                            .clicked()
                            {
                                self.set_triage_filter(TriageFilter::All);
                            }
                        }
                    });
                });
            }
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
                                    let header = self.header_tags.get(idx).and_then(|h| h.as_ref());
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

    fn optics_report_for_photo(&self, photo: &CachedPhoto) -> Option<optics::OpticsReport> {
        let sensor_image_w = photo
            .analysis
            .as_ref()
            .map(|a| a.crop_rect.2)
            .or_else(|| photo.exif.image_dims_exif.map(|(w, _)| w as usize))
            .unwrap_or(photo.orig_w);
        optics::analyze_optics_from_exif_with_port(
            &photo.exif,
            sensor_image_w,
            self.effective_wet_lens_for_path(&photo.path),
            self.effective_optics_port_for_path(&photo.path),
        )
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
        let current_wet_lens = self.effective_wet_lens_for_path(&photo.path);
        let current_optics_port = self.effective_optics_port_for_path(&photo.path);
        let current_exposure_ev = self.effective_exposure_ev_for_path(&photo.path);
        let current_tone = self.effective_tone_for_path(&photo.path);
        let mut wet_lens_edit = current_wet_lens;
        let mut optics_port_edit = current_optics_port;
        let optics_report = self.optics_report_for_photo(photo);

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

        let cube_space = photo
            .gpu_raw_info
            .as_ref()
            .and_then(|info| info.cube_lut.as_deref())
            .map(|c| c.input_space);
        let has_dcp = photo
            .gpu_raw_info
            .as_ref()
            .is_some_and(|info| info.dcp_profile.is_some())
            || photo.dcp_profile_name.is_some();
        let active_pipeline = resolve_active_pipeline(
            self.raw_use_dcp,
            has_dcp,
            self.raw_use_cube_lut,
            cube_space,
        );

        let view_line = match self.display_source {
            DisplaySource::EmbeddedJpeg => match photo_caps.vendor {
                Vendor::Nikon => "View: Embedded JPEG (Picture Control)".to_string(),
                Vendor::Sony => "View: Embedded JPEG (Creative Style)".to_string(),
                Vendor::Canon => "View: Embedded JPEG (Picture Style)".to_string(),
                Vendor::Olympus => "View: Embedded JPEG (Picture Mode)".to_string(),
                Vendor::Other => "View: Embedded JPEG".to_string(),
            },
            DisplaySource::GpuRaw => match photo.gpu_raw_info {
                Some(ref info) => {
                    let mode_tag = match active_pipeline {
                        ActivePipelineKind::CameraRawLut => "RAW LUT",
                        ActivePipelineKind::DcpPlusSrgbLut => "DCP + LUT",
                        ActivePipelineKind::LinearPlusSrgbLut => "LUT",
                        ActivePipelineKind::Dcp => "DCP",
                        ActivePipelineKind::Linear => "Linear",
                    };
                    format!(
                        "View: GPU 14-bit RAW ({}, EV {:+.1}, ~{:.1} ms){}",
                        mode_tag,
                        current_exposure_ev,
                        info.upload_ms,
                        if self.raw_show_clip { " [Clip]" } else { "" }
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
        let mut active_cube_error: Option<&str> = None;
        let profile_line = if self.display_source == DisplaySource::GpuRaw {
            if self.raw_use_dcp && active_pipeline != ActivePipelineKind::CameraRawLut {
                active_dcp_error = photo.dcp_error.as_deref();
            }
            if self.raw_use_cube_lut {
                active_cube_error = photo.cube_error.as_deref();
            }
            let lut_name = photo.cube_lut_name.as_deref().unwrap_or("3D LUT");
            let dcp_name = photo.dcp_profile_name.as_deref().unwrap_or("DCP");
            Some(match active_pipeline {
                ActivePipelineKind::CameraRawLut => {
                    format!("Profile: {lut_name} (Camera RAW LUT)")
                }
                ActivePipelineKind::DcpPlusSrgbLut => {
                    if let Some(ref err) = photo.dcp_error {
                        format!("Profile: {dcp_name} (DCP, fallback: {err}) + {lut_name} (3D LUT)")
                    } else {
                        format!("Profile: {dcp_name} (DCP) + {lut_name} (3D LUT)")
                    }
                }
                ActivePipelineKind::LinearPlusSrgbLut => {
                    if self.raw_use_dcp {
                        if let Some(ref err) = photo.dcp_error {
                            format!("Profile: Linear Matrix ({err}) + {lut_name} (3D LUT)")
                        } else {
                            format!("Profile: Linear Matrix + {lut_name} (3D LUT)")
                        }
                    } else {
                        format!("Profile: Linear Matrix + {lut_name} (3D LUT)")
                    }
                }
                ActivePipelineKind::Dcp => {
                    if let Some(ref err) = photo.dcp_error {
                        if let Some(ref name) = photo.dcp_profile_name {
                            format!("Profile: {name} (DCP, fallback: {err})")
                        } else {
                            format!("Profile: Linear Matrix ({err})")
                        }
                    } else if let Some(ref name) = photo.dcp_profile_name {
                        let look_tag = match photo_caps.vendor {
                            Vendor::Sony => photo.exif.creative_style.as_deref(),
                            Vendor::Canon => photo.exif.picture_style.as_deref(),
                            Vendor::Olympus => photo.exif.picture_mode.as_deref(),
                            _ => photo.exif.picture_control_name.as_deref(),
                        };
                        match look_tag.map(str::trim).filter(|s| !s.is_empty()) {
                            Some(look) if !look.eq_ignore_ascii_case(name) => {
                                format!("Profile: {name} (DCP · {look})")
                            }
                            _ => format!("Profile: {name} (DCP)"),
                        }
                    } else {
                        "Profile: Linear Matrix".to_string()
                    }
                }
                ActivePipelineKind::Linear => {
                    if let Some(err) = active_cube_error {
                        format!("Profile: Linear Matrix (LUT: {err})")
                    } else if self.raw_use_dcp {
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
            (
                ui::theme::AMBER_DARK_BG,
                ui::theme::AMBER,
                ui::theme::AMBER_BORDER,
            )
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
                        egui::Stroke::new(1.0_f32, af_pill_border),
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

        let raw_state_badge =
            if self.display_source == DisplaySource::GpuRaw && photo.gpu_raw_info.is_none() {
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

        if raw_state_badge.is_some() || active_dcp_error.is_some() || active_cube_error.is_some() {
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
                if let Some(err) = active_cube_error {
                    let short = format!("LUT: {}", truncate_label(err, 26));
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

                // Row 1: Card Header ("Optics Performance" + Diopter/Port selector)
                ui.horizontal(|ui| {
                    ui.label(
                        egui::RichText::new("Optics Performance")
                            .font(ui::theme::font_inter_semibold(14.0))
                            .color(ui::theme::ON_SURFACE),
                    );
                    ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                        if opt.lens_category.is_macro() {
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
                                egui::RichText::new("Diopter")
                                    .font(egui::FontId::proportional(10.5))
                                    .color(ui::theme::ON_SURFACE_VARIANT),
                            );
                        } else {
                            let port_text =
                                port_combo_selected_text(optics_port_edit, opt.lens_category);
                            egui::ComboBox::from_id_salt("optics_port")
                                .width(96.0)
                                .selected_text(port_text)
                                .show_ui(ui, |ui| {
                                    for opt_port in optics::OpticalPort::ALL {
                                        ui.selectable_value(
                                            &mut optics_port_edit,
                                            opt_port,
                                            opt_port.label(),
                                        );
                                    }
                                });
                            ui.label(
                                egui::RichText::new("Port")
                                    .font(egui::FontId::proportional(10.5))
                                    .color(ui::theme::ON_SURFACE_VARIANT),
                            );
                        }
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
                        egui::Stroke::new(1.0_f32, ui::theme::PRIMARY),
                    );
                    painter.line_segment(
                        [
                            egui::pos2(x_soft, track_y + 3.5),
                            egui::pos2(x_soft, track_y + 6.5),
                        ],
                        egui::Stroke::new(1.0_f32, ui::theme::AMBER),
                    );

                    let dot_x = map_f(opt.effective_f_number)
                        .clamp(track_rect.left() + 7.0, track_rect.right() - 7.0);
                    painter.circle(
                        egui::pos2(dot_x, track_y),
                        6.0,
                        aperture_color,
                        egui::Stroke::new(2.0_f32, ui::theme::SURFACE_LOWEST),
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
                let tiles = build_optics_metric_tiles(opt, current_wet_lens);

                ui.columns(3, |cols| {
                    for (col, tile) in cols.iter_mut().zip(tiles.iter()) {
                        let val_size = if tile.value.chars().count() > 9 {
                            11.5
                        } else {
                            13.0
                        };
                        let frame_resp = egui::Frame::new()
                            .fill(ui::theme::SURFACE_LOWEST)
                            .stroke(egui::Stroke::new(1.0_f32, ui::theme::OUTLINE_VARIANT_SUBTLE))
                            .corner_radius(egui::CornerRadius::same(8))
                            .inner_margin(egui::Margin::symmetric(6, 6))
                            .show(col, |ui| {
                                ui.set_min_width(ui.available_width());
                                ui.with_layout(egui::Layout::top_down(egui::Align::LEFT), |ui| {
                                    ui.add(
                                        egui::Label::new(
                                            egui::RichText::new(tile.label)
                                                .font(egui::FontId::proportional(9.5))
                                                .color(ui::theme::ON_SURFACE_VARIANT),
                                        )
                                        .wrap_mode(egui::TextWrapMode::Extend),
                                    );
                                    ui.add_space(2.0);
                                    ui.add(
                                        egui::Label::new(
                                            egui::RichText::new(&tile.value)
                                                .font(ui::theme::font_mono_medium(val_size))
                                                .color(tile.color),
                                        )
                                        .wrap_mode(egui::TextWrapMode::Extend),
                                    );
                                });
                            });
                        if let Some(ref t) = tile.tooltip {
                            frame_resp.response.on_hover_text(t);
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
                        draw_pill(ui, "BL Fixed", ui::theme::AMBER_DARK_BG, ui::theme::AMBER);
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
        let mut ev_edit = current_exposure_ev;
        let mut tone_edit = current_tone;
        let raw_active = self.display_source == DisplaySource::GpuRaw;
        let current_path = self.selected_idx.and_then(|i| self.files.get(i)).cloned();
        let as_shot_kelvin = self.current_photo().and_then(|p| p.as_shot_kelvin);
        let current_wb_override = current_path
            .as_ref()
            .and_then(|p| self.wb_temp_kelvin_for_path(p));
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

        // ── 6. Triage Action Row — Pick & Reject buttons below Tone card ──
        let has_selection = self.selected_idx.is_some();
        let current_mark = self
            .selected_idx
            .map(|i| self.mark_for_idx(i))
            .unwrap_or(TriageMark::Unmarked);
        let mut pick_clicked = false;
        let mut reject_clicked = false;

        ui.add_space(8.0);
        ui.horizontal(|ui| {
            let gap = 8.0_f32;
            ui.spacing_mut().item_spacing.x = gap;
            let btn_w = ((ui.available_width() - gap) * 0.5).max(80.0);
            let btn_h = 32.0_f32;
            let sense = if has_selection {
                egui::Sense::click()
            } else {
                egui::Sense::hover()
            };

            let paint_triage_btn = |ui: &mut egui::Ui,
                                    label: &str,
                                    icon: ui::icons::Icon,
                                    active: bool,
                                    tooltip: &str,
                                    is_pick: bool|
             -> bool {
                let (rect, resp) = ui.allocate_exact_size(egui::vec2(btn_w, btn_h), sense);
                resp.widget_info(|| {
                    egui::WidgetInfo::selected(
                        egui::WidgetType::Button,
                        has_selection,
                        active,
                        label,
                    )
                });
                let hovered = has_selection && resp.hovered();
                if hovered {
                    ui.ctx().set_cursor_icon(egui::CursorIcon::PointingHand);
                }

                // Stitch Section E tokens:
                // - Pick:   bg-primary/15, border-primary/40, text-primary (hover: bg-primary/25)
                // - Reject: bg-surface-container-high, border-outline-variant, text-on-surface-variant
                //           (hover: text-error, border-error/40)
                let primary_bg_15 = egui::Color32::from_rgba_unmultiplied(78, 222, 163, 38);
                let primary_bg_25 = egui::Color32::from_rgba_unmultiplied(78, 222, 163, 64);
                let primary_bg_32 = egui::Color32::from_rgba_unmultiplied(78, 222, 163, 82);
                let primary_border_40 = egui::Color32::from_rgba_unmultiplied(78, 222, 163, 102);
                let primary_border_60 = egui::Color32::from_rgba_unmultiplied(78, 222, 163, 153);

                let error_bg_15 = egui::Color32::from_rgba_unmultiplied(255, 180, 171, 38);
                let error_bg_25 = egui::Color32::from_rgba_unmultiplied(255, 180, 171, 64);
                let error_border_40 = egui::Color32::from_rgba_unmultiplied(255, 180, 171, 102);
                let error_border_70 = egui::Color32::from_rgba_unmultiplied(255, 180, 171, 178);

                let (bg, border, fg) = if !has_selection {
                    (
                        ui::theme::SURFACE_LOW,
                        egui::Stroke::new(1.0_f32, ui::theme::OUTLINE_VARIANT),
                        ui::theme::OUTLINE,
                    )
                } else if is_pick {
                    if active {
                        (
                            if hovered {
                                primary_bg_32
                            } else {
                                primary_bg_25
                            },
                            egui::Stroke::new(1.5_f32, ui::theme::PRIMARY),
                            ui::theme::PRIMARY,
                        )
                    } else if current_mark == TriageMark::Rejected {
                        (
                            if hovered {
                                primary_bg_15
                            } else {
                                ui::theme::SURFACE_HIGH
                            },
                            egui::Stroke::new(
                                1.0_f32,
                                if hovered {
                                    primary_border_40
                                } else {
                                    ui::theme::OUTLINE_VARIANT
                                },
                            ),
                            if hovered {
                                ui::theme::PRIMARY
                            } else {
                                ui::theme::ON_SURFACE_VARIANT
                            },
                        )
                    } else {
                        (
                            if hovered {
                                primary_bg_25
                            } else {
                                primary_bg_15
                            },
                            egui::Stroke::new(
                                1.0_f32,
                                if hovered {
                                    primary_border_60
                                } else {
                                    primary_border_40
                                },
                            ),
                            ui::theme::PRIMARY,
                        )
                    }
                } else if active {
                    (
                        if hovered { error_bg_25 } else { error_bg_15 },
                        egui::Stroke::new(
                            1.5_f32,
                            if hovered {
                                ui::theme::ERROR
                            } else {
                                error_border_70
                            },
                        ),
                        ui::theme::ERROR,
                    )
                } else {
                    (
                        ui::theme::SURFACE_HIGH,
                        egui::Stroke::new(
                            1.0_f32,
                            if hovered {
                                error_border_40
                            } else {
                                ui::theme::OUTLINE_VARIANT
                            },
                        ),
                        if hovered {
                            ui::theme::ERROR
                        } else {
                            ui::theme::ON_SURFACE_VARIANT
                        },
                    )
                };

                ui.painter().rect(
                    rect,
                    egui::CornerRadius::same(8),
                    bg,
                    border,
                    egui::StrokeKind::Inside,
                );

                let icon_size = 15.0_f32;
                let icon_gap = 6.0_f32;
                let galley = ui.painter().layout_no_wrap(
                    label.to_owned(),
                    ui::theme::font_inter_medium(12.0),
                    fg,
                );
                let content_w = icon_size + icon_gap + galley.size().x;
                let start_x = rect.center().x - content_w * 0.5;
                let icon_rect = egui::Rect::from_center_size(
                    egui::pos2(start_x + icon_size * 0.5, rect.center().y),
                    egui::vec2(icon_size, icon_size),
                );
                ui::icons::paint_icon(ui.painter(), icon_rect, icon, fg);
                ui.painter().galley(
                    egui::pos2(
                        start_x + icon_size + icon_gap,
                        rect.center().y - galley.size().y * 0.5,
                    ),
                    galley,
                    fg,
                );

                let resp = resp.on_hover_text(tooltip);
                has_selection && resp.clicked()
            };

            if paint_triage_btn(
                ui,
                "Pick",
                ui::icons::Icon::Check,
                current_mark == TriageMark::Picked,
                "Pick photo [P]",
                true,
            ) {
                pick_clicked = true;
            }
            if paint_triage_btn(
                ui,
                "Reject",
                ui::icons::Icon::Close,
                current_mark == TriageMark::Rejected,
                "Reject photo [X]",
                false,
            ) {
                reject_clicked = true;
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

        if wet_lens_edit != current_wet_lens {
            if let Some(ref p) = current_path {
                self.update_photo_settings_for_path(p, |s| {
                    s.wet_lens = (wet_lens_edit != optics::WetLensDiopter::None)
                        .then_some(wet_lens_edit);
                });
                self.save_current_triage();
            }
        }
        if optics_port_edit != current_optics_port {
            if let Some(ref p) = current_path {
                let default_port = self.prefs.optics_port;
                self.update_photo_settings_for_path(p, |s| {
                    s.optics_port = (optics_port_edit != default_port).then_some(optics_port_edit);
                });
                self.save_current_triage();
            }
        }

        if tone_changed && (raw_active || reset_all_tone) {
            if let Some(ref p) = current_path {
                self.update_photo_settings_for_path(p, |s| {
                    s.exposure_ev = (ev_edit.abs() > 1e-4).then_some(ev_edit);
                    s.tone = (!tone_edit.is_default()).then_some(tone_edit);
                    s.wb_temp_k = next_wb_override;
                });
                self.triage_dirty_since = Some(Instant::now());
            }
            if raw_active {
                self.on_raw_grading_changed();
            }
        }

        if export_clicked {
            self.start_export_dialog(ui.ctx(), &export_src_path, export_black_level);
        }

        if pick_clicked {
            self.toggle_pick_selected();
        } else if reject_clicked {
            self.toggle_reject_selected();
        }
    }

    fn render_viewport(&mut self, ui: &mut egui::Ui) {
        let viewport_rect = ui.available_rect_before_wrap();

        if self.files.is_empty() {
            ui.centered_and_justified(|ui| {
                ui.vertical_centered(|ui| {
                    ui.add_space((viewport_rect.height() * 0.35).max(20.0));
                    ui.heading(APP_TITLE);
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
            let (raw_scroll_y, zoom_delta) = ui.input(|i| (i.raw_scroll_delta.y, i.zoom_delta()));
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

        let photo_path = photo.path.clone();
        let photo_ow = photo.oriented_w.max(1);
        let photo_oh = photo.oriented_h.max(1);
        let jpeg_dims = photo
            .jpeg_preview
            .as_ref()
            .and_then(|jp| jp.pyramid.sizes.first().copied())
            .map(|sz| [sz[0].max(1), sz[1].max(1)])
            .unwrap_or([photo_ow, photo_oh]);
        let jpeg_zoom_phys = eff_zoom_phys * (photo_ow as f32 / jpeg_dims[0] as f32);
        let desired_level =
            viewer::pyramid::choose_level(jpeg_zoom_phys, viewer::pyramid::MAX_PYRAMID_LEVEL);
        let desired_color_mode = self.effective_color_mode_for_photo();
        let desired_wb_temp = self.wb_temp_kelvin_for_path(&photo_path);

        let gpu_slot_resident = photo.gpu_raw_info.is_some()
            && self
                .gpu_raw
                .as_ref()
                .is_some_and(|g| g.has_slot(&photo_path));
        let gpu_raw_cb: Option<GpuRawPaintCallback> =
            if (self.display_source == DisplaySource::GpuRaw || photo.jpeg_preview.is_none())
                && gpu_slot_resident
            {
                photo.gpu_raw_info.as_ref().map(|info| GpuRawPaintCallback {
                    path: photo_path.clone(),
                    uv_origin: [
                        (viewport_rect.left() - img_rect.left()) / img_rect.width().max(1.0),
                        (viewport_rect.top() - img_rect.top()) / img_rect.height().max(1.0),
                    ],
                    uv_scale: [
                        viewport_rect.width() / img_rect.width().max(1.0),
                        viewport_rect.height() / img_rect.height().max(1.0),
                    ],
                    zoom_phys: eff_zoom_phys,
                    viewport_phys_w: viewport_rect.width() * ppp,
                    viewport_phys_h: viewport_rect.height() * ppp,
                    exposure_ev: self.effective_exposure_ev_for_path(&photo_path),
                    tone: self.effective_tone_for_path(&photo_path),
                    wb_temp_kelvin: desired_wb_temp,
                    dst_color_space: self.display_color_space,
                    show_clip: self.raw_show_clip,
                    color_mode: desired_color_mode,
                    cube_lut: info.cube_lut.clone(),
                    dcp_profile: info.dcp_profile.clone(),
                })
            } else {
                None
            };

        let (
            display_tex_id,
            active_reduced_res,
            active_preview_matches_source,
            missing_level_to_request,
        ) = if gpu_raw_cb.is_some() {
            (None, false, false, None)
        } else if let Some(ref jp) = photo.jpeg_preview {
            let matches_jpeg = self.display_source == DisplaySource::EmbeddedJpeg
                && jp.color_space == self.display_color_space;
            let missing = if matches_jpeg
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
                matches_jpeg,
                missing,
            )
        } else {
            (None, false, false, None)
        };

        if let Some((src, req_min_level)) = missing_level_to_request {
            let req_key = (self.active_job_id, photo_path.clone(), src, req_min_level);
            if self.level_req_key.as_ref() != Some(&req_key) {
                self.level_req_key = Some(req_key);
                let _ = self.req_tx.send(WorkerCmd::RequestPyramidLevels {
                    job_id: self.active_job_id,
                    path: photo_path.clone(),
                    display_source: src,
                    min_level: req_min_level,
                });
            }
        }

        let mut draw_tex_and_rect: Option<(egui::TextureId, egui::Rect)> =
            display_tex_id.map(|id| (id, img_rect));

        if self.display_source == DisplaySource::EmbeddedJpeg
            && active_preview_matches_source
            && viewer::pyramid::needs_exact_scale(jpeg_zoom_phys)
        {
            let (target_w, target_h) =
                viewer::pyramid::exact_target_dims(photo_ow, photo_oh, eff_zoom_phys);
            if target_w <= self.max_texture_side
                && target_h <= self.max_texture_side
                && target_w <= jpeg_dims[0]
                && target_h <= jpeg_dims[1]
            {
                let exact_key = ExactScaleKey {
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
                            egui::vec2(cached.size[0] as f32 / ppp, cached.size[1] as f32 / ppp),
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
                            });
                        }
                    } else {
                        ui.ctx()
                            .request_repaint_after(delay.saturating_sub(elapsed));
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
        if let Some(cb) = gpu_raw_cb {
            painter.add(eframe::egui_wgpu::Callback::new_paint_callback(
                viewport_rect,
                cb,
            ));
        } else if let Some((tex_id, draw_rect)) = draw_tex_and_rect {
            painter.image(
                tex_id,
                draw_rect,
                egui::Rect::from_min_max(egui::pos2(0.0, 0.0), egui::pos2(1.0, 1.0)),
                egui::Color32::WHITE,
            );
        } else if let Some(thumb) = self
            .selected_idx
            .and_then(|idx| self.thumbs.get(idx))
            .and_then(|t| t.as_ref())
        {
            painter.image(
                thumb.id(),
                img_rect,
                egui::Rect::from_min_max(egui::pos2(0.0, 0.0), egui::pos2(1.0, 1.0)),
                egui::Color32::WHITE,
            );
        }

        // Focus heatmap overlay (3B-A: peaking + OOF dim + focal-plane contour)
        if self.show_heatmap {
            if let Some(ref metrics) = photo.analysis {
                if let Some(ref tex) = metrics.focus_overlay_tex {
                    draw_focus_overlay_texture(
                        &painter,
                        photo,
                        metrics,
                        tex,
                        img_rect,
                        self.heatmap_opacity,
                    );
                } else {
                    draw_heatmap_overlay(&painter, photo, metrics, img_rect, self.heatmap_opacity);
                }
            }
        }

        // Top-left viewport badge stack (Lens category -> MF -> transient RAW Clip / Zoom HUD)
        const TOP_LEFT_PILL_GAP: f32 = 6.0;
        let top_left_x = viewport_rect.left() + 14.0;
        let mut top_left_y = viewport_rect.top() + 12.0;

        if let Some(opt) = self.optics_report_for_photo(photo) {
            let badge_rect = draw_lens_category_badge(
                &painter,
                egui::pos2(top_left_x, top_left_y),
                opt.lens_category,
            );
            top_left_y = badge_rect.bottom() + TOP_LEFT_PILL_GAP;
        }

        // AF box overlay (or MF badge)
        if photo.exif.focus_mode == FocusMode::Manual {
            let mf_rect = draw_mf_badge(&painter, egui::pos2(top_left_x, top_left_y));
            top_left_y = mf_rect.bottom() + TOP_LEFT_PILL_GAP;
        } else if self.show_af_box && !photo.exif.af_regions.is_empty() {
            draw_af_overlays(&painter, viewport_rect, img_rect, photo);
        }

        // Mutually exclusive top-left viewport HUD pill (DESIGN.md §5.6 & §5.7)
        let mut clear_raw_clip = false;
        if self.display_source == DisplaySource::GpuRaw && self.raw_show_clip {
            let pill_pos = egui::pos2(top_left_x, top_left_y);
            let pill_rect = egui::Rect::from_min_size(pill_pos, egui::vec2(174.0, 28.0));
            painter.rect(
                pill_rect,
                egui::CornerRadius::same(6),
                ui::theme::BADGE_SCRIM,
                egui::Stroke::new(1.0_f32, ui::theme::OUTLINE_VARIANT),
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
                egui::pos2(top_left_x + TEXT_PILL_PAD_X, top_left_y + TEXT_PILL_PAD_Y),
                egui::Align2::LEFT_TOP,
                &hud_text,
                ui::theme::BADGE_SCRIM,
                ui::theme::ON_SURFACE,
                egui::Stroke::new(1.0_f32, ui::theme::OUTLINE_VARIANT),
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
                egui::Stroke::new(1.0_f32, ui::theme::OUTLINE_VARIANT),
                egui::StrokeKind::Inside,
            );
            ui.scope_builder(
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
                                egui::CornerRadius {
                                    nw: 2,
                                    sw: 2,
                                    ne: 0,
                                    se: 0,
                                }
                            } else if idx + 1 == tiers.len() {
                                egui::CornerRadius {
                                    nw: 0,
                                    sw: 0,
                                    ne: 2,
                                    se: 2,
                                }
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

        // Developing status indicator while GPU RAW slot upload is pending
        if self.display_source == DisplaySource::GpuRaw
            && !gpu_slot_resident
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
                egui::Stroke::new(1.0_f32, ui::theme::OUTLINE_VARIANT),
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
                    egui::Stroke::new(1.5_f32, PICK_FG),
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
                    egui::Stroke::new(1.5_f32, REJECT_FG),
                );
            }
            TriageMark::Unmarked => {}
        }

        if active_reduced_res {
            let y_off = if mark != TriageMark::Unmarked {
                38.0
            } else {
                10.0
            };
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
            egui::Stroke::new(1.0_f32, ui::theme::OUTLINE_VARIANT),
        );

        self.heatmap_opacity = heatmap_opacity_edit;
        if clear_raw_clip {
            self.raw_show_clip = false;
            self.on_raw_grading_changed();
        }
    }
}

const EXPORT_FIXED_NEF_BUTTON_LABEL: &str = "\u{2193} Export Fixed NEF";

fn should_show_bl_fix_card(
    lossless_nef_writer: bool,
    black_level_fix_enabled: bool,
    black_level_fix: Option<&BlackLevelFixResult>,
) -> bool {
    lossless_nef_writer && black_level_fix_enabled && black_level_fix.is_some_and(|bl| bl.applied)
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
            let resp =
                ui.colored_label(egui::Color32::from_gray(145), "Black level fix: not needed");
            if let Some(ms) = m.black_level_fix_ms {
                resp.on_hover_text(format!("Checked in {ms:.2} ms"));
            }
        }
    } else {
        ui.colored_label(egui::Color32::from_gray(145), "Black level fix: not needed");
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
        .stroke(egui::Stroke::new(1.0_f32, fg.gamma_multiply(0.6)))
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

const TEXT_PILL_PAD_X: f32 = 7.0;
const TEXT_PILL_PAD_Y: f32 = 3.0;

fn draw_text_pill(
    painter: &egui::Painter,
    pos: egui::Pos2,
    anchor: egui::Align2,
    text: &str,
    bg: egui::Color32,
    fg: egui::Color32,
    border: egui::Stroke,
) -> egui::Rect {
    let font = egui::FontId::proportional(12.5);
    let galley = painter.layout_no_wrap(text.to_string(), font, fg);
    let text_rect = anchor.anchor_size(pos, galley.size());
    let pill_rect = text_rect.expand2(egui::vec2(TEXT_PILL_PAD_X, TEXT_PILL_PAD_Y));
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
    pill_rect
}

fn draw_lens_category_badge(
    painter: &egui::Painter,
    outer_top_left: egui::Pos2,
    category: optics::LensCategory,
) -> egui::Rect {
    let (bg, fg, border) = optics_category_badge_style(category);
    draw_text_pill(
        painter,
        outer_top_left + egui::vec2(TEXT_PILL_PAD_X, TEXT_PILL_PAD_Y),
        egui::Align2::LEFT_TOP,
        category.label(),
        bg,
        fg,
        border,
    )
}

fn draw_mf_badge(painter: &egui::Painter, outer_top_left: egui::Pos2) -> egui::Rect {
    let amber = egui::Color32::from_rgb(250, 180, 45);
    let bg = egui::Color32::from_rgba_unmultiplied(40, 26, 6, 225);
    draw_text_pill(
        painter,
        outer_top_left + egui::vec2(TEXT_PILL_PAD_X, TEXT_PILL_PAD_Y),
        egui::Align2::LEFT_TOP,
        "MF - MANUAL FOCUS (No AF Box)",
        bg,
        amber,
        egui::Stroke::new(1.5_f32, amber),
    )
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

fn draw_dashed_rect(painter: &egui::Painter, rect: egui::Rect, color: egui::Color32, width: f32) {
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
    let arm_x = (rect.width() * arm_frac)
        .clamp(r + 2.0, 22.0)
        .min(rect.width() * 0.45);
    let arm_y = (rect.height() * arm_frac)
        .clamp(r + 2.0, 22.0)
        .min(rect.height() * 0.45);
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
        [
            center - egui::vec2(half, 0.0),
            center + egui::vec2(half, 0.0),
        ],
        stroke,
    );
    painter.line_segment(
        [
            center - egui::vec2(0.0, half),
            center + egui::vec2(0.0, half),
        ],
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
        [
            egui::pos2(cx, rect.top()),
            egui::pos2(cx, rect.top() + tick),
        ],
        stroke,
    );
    painter.line_segment(
        [
            egui::pos2(cx, rect.bottom()),
            egui::pos2(cx, rect.bottom() - tick),
        ],
        stroke,
    );
    painter.line_segment(
        [
            egui::pos2(rect.left(), cy),
            egui::pos2(rect.left() + tick, cy),
        ],
        stroke,
    );
    painter.line_segment(
        [
            egui::pos2(rect.right(), cy),
            egui::pos2(rect.right() - tick, cy),
        ],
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
                    draw_crosshair(
                        painter,
                        rect.center(),
                        half,
                        egui::Stroke::new(1.6_f32, color),
                    );
                }
            } else if matches!(
                exif.af_area_mode,
                Some(AfAreaMode::Sony("Expanded Flexible Spot"))
            ) {
                painter.rect_stroke(
                    rect,
                    egui::CornerRadius::ZERO,
                    egui::Stroke::new(2.0_f32, color),
                    egui::StrokeKind::Middle,
                );
                let tick = (min_dim * 0.22).clamp(3.0, 8.0);
                let tick_stroke = egui::Stroke::new(1.5_f32, color);
                let cx = rect.center().x;
                let cy = rect.center().y;
                painter.line_segment(
                    [
                        egui::pos2(cx, rect.top()),
                        egui::pos2(cx, rect.top() - tick),
                    ],
                    tick_stroke,
                );
                painter.line_segment(
                    [
                        egui::pos2(cx, rect.bottom()),
                        egui::pos2(cx, rect.bottom() + tick),
                    ],
                    tick_stroke,
                );
                painter.line_segment(
                    [
                        egui::pos2(rect.left(), cy),
                        egui::pos2(rect.left() - tick, cy),
                    ],
                    tick_stroke,
                );
                painter.line_segment(
                    [
                        egui::pos2(rect.right(), cy),
                        egui::pos2(rect.right() + tick, cy),
                    ],
                    tick_stroke,
                );
            } else if exif.focus_mode == FocusMode::AfC {
                draw_corner_brackets(painter, rect, color, 2.2, 0.26);
                let half = (min_dim * 0.14).clamp(3.0, 8.0);
                draw_crosshair(
                    painter,
                    rect.center(),
                    half,
                    egui::Stroke::new(1.6_f32, color),
                );
            } else {
                painter.rect_stroke(
                    rect,
                    egui::CornerRadius::ZERO,
                    egui::Stroke::new(2.0_f32, color),
                    egui::StrokeKind::Middle,
                );
            }
        }
        Vendor::Canon => {
            let is_tracking = exif.af_tracking.is_some()
                || matches!(exif.af_area_mode, Some(AfAreaMode::Canon("Face+Tracking")));
            if is_tracking {
                let outer_r = (min_dim * 0.14).clamp(2.0, 5.0);
                draw_rounded_corner_brackets(painter, rect, color, 2.0, 0.26, outer_r);
                let inset = (min_dim * 0.16).clamp(3.0, 7.0);
                let inner = rect.shrink(inset);
                if inner.width() > 6.0 && inner.height() > 6.0 {
                    let inner_r = (inner.width().min(inner.height()) * 0.12)
                        .clamp(1.0, 3.0)
                        .round() as u8;
                    painter.rect_stroke(
                        inner,
                        egui::CornerRadius::same(inner_r),
                        egui::Stroke::new(1.6_f32, color),
                        egui::StrokeKind::Middle,
                    );
                }
            } else if matches!(exif.af_area_mode, Some(AfAreaMode::Canon("Spot AF"))) {
                painter.rect_stroke(
                    rect,
                    egui::CornerRadius::same(2),
                    egui::Stroke::new(2.0_f32, color),
                    egui::StrokeKind::Middle,
                );
                let dot_r = (min_dim * 0.12).clamp(1.5, 2.5);
                painter.circle_filled(rect.center(), dot_r, color);
            } else if exif.focus_mode == FocusMode::AfC {
                let corner_r = (min_dim * 0.18).clamp(2.0, 6.0).round() as u8;
                painter.rect_stroke(
                    rect,
                    egui::CornerRadius::same(corner_r),
                    egui::Stroke::new(2.0_f32, color),
                    egui::StrokeKind::Middle,
                );
                let tick = (min_dim * 0.16).clamp(2.0, 8.0);
                draw_inward_edge_ticks(painter, rect, tick, egui::Stroke::new(1.8_f32, color));
            } else {
                painter.rect_stroke(
                    rect,
                    egui::CornerRadius::same(2),
                    egui::Stroke::new(2.0_f32, color),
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
                        egui::Stroke::new(1.6_f32, color),
                        egui::StrokeKind::Middle,
                    );
                }
            } else if exif.focus_mode == FocusMode::AfC {
                draw_corner_brackets(painter, rect, color, 2.0, 0.26);
                let tick = (min_dim * 0.16).clamp(3.0, 8.0);
                draw_inward_edge_ticks(painter, rect, tick, egui::Stroke::new(1.6_f32, color));
            } else {
                painter.rect_stroke(
                    rect,
                    egui::CornerRadius::ZERO,
                    egui::Stroke::new(2.0_f32, color),
                    egui::StrokeKind::Middle,
                );
            }
        }
        Vendor::Nikon | Vendor::Other => match exif.af_area_mode {
            Some(AfAreaMode::Pinpoint) => {
                painter.rect_stroke(
                    rect,
                    egui::CornerRadius::ZERO,
                    egui::Stroke::new(1.75_f32, color),
                    egui::StrokeKind::Middle,
                );
                let half = (min_dim * 0.24).clamp(4.0, 10.0);
                draw_crosshair(
                    painter,
                    rect.center(),
                    half,
                    egui::Stroke::new(1.5_f32, color),
                );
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
                    egui::Stroke::new(2.0_f32, color),
                    egui::StrokeKind::Middle,
                );
                let tick = (min_dim * 0.18).clamp(3.0, 9.0);
                draw_inward_edge_ticks(painter, rect, tick, egui::Stroke::new(1.8_f32, color));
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
                    egui::Stroke::new(2.0_f32, color),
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
                    let assist_stroke = egui::Stroke::new(1.25_f32, color.gamma_multiply(0.9));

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
                            let r =
                                egui::Rect::from_center_size(center + d, egui::vec2(sq_sz, sq_sz));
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
                if exif.vendor == Vendor::Nikon
                    && exif.focus_mode == FocusMode::AfC
                    && !is_multi_point
                {
                    draw_corner_brackets(painter, rect, color, 2.2, 0.26);
                } else {
                    painter.rect_stroke(
                        rect,
                        egui::CornerRadius::ZERO,
                        egui::Stroke::new(2.0_f32, color),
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
    let caps = caps_for_vendor_model(exif.vendor, exif.camera_model.as_deref().unwrap_or(""));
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
    let res_text = if caps.has_camera_focus_result {
        match exif.focus_result {
            FocusResult::Focus => Some("Focus"),
            FocusResult::OutOfFocus => Some("OOF"),
            FocusResult::NotRecorded | FocusResult::Unknown(_) => None,
        }
    } else {
        None
    };
    let label = match (mode_text.is_empty(), res_text) {
        (true, Some(r)) => r.to_string(),
        (false, Some(r)) => format!("{mode_text} | {r}"),
        (_, None) => mode_text,
    };

    if !label.is_empty() {
        let place_below = anchor_rect.top() - viewport_rect.top() < 30.0;
        let x = anchor_rect.left().max(viewport_rect.left() + 8.0);
        let (pos, anchor) = if place_below {
            (
                egui::pos2(x, anchor_rect.bottom() + 8.0),
                egui::Align2::LEFT_TOP,
            )
        } else {
            (
                egui::pos2(x, anchor_rect.top() - 8.0),
                egui::Align2::LEFT_BOTTOM,
            )
        };
        draw_text_pill(
            painter,
            pos,
            anchor,
            &label,
            egui::Color32::from_rgba_unmultiplied(12, 14, 18, 205),
            color,
            egui::Stroke::new(1.0_f32, color.gamma_multiply(0.55)),
        );
    }
}

/// Draws the 3B-A overlay texture (sensor crop orientation) over the oriented photo rect.
fn draw_focus_overlay_texture(
    painter: &egui::Painter,
    photo: &CachedPhoto,
    metrics: &AnalysisMetrics,
    tex: &egui::TextureHandle,
    img_rect: egui::Rect,
    opacity: f32,
) {
    let a = (opacity.clamp(0.0, 1.0) / DEFAULT_HEATMAP_OPACITY).clamp(0.0, 1.0);
    if a <= 0.0 {
        return;
    }
    let _ = metrics;
    // The overlay covers the full crop area, which maps to the full unoriented photo.
    // Map each oriented corner back to unoriented UV to build a rotated textured quad.
    let corners_oriented = [
        img_rect.left_top(),
        img_rect.right_top(),
        img_rect.right_bottom(),
        img_rect.left_bottom(),
    ];
    // Oriented normalized corner positions (0..1) -> unoriented UV.
    let oriented_uv = [(0.0, 0.0), (1.0, 0.0), (1.0, 1.0), (0.0, 1.0)];
    let tint = egui::Color32::from_white_alpha((a * 255.0).round() as u8);
    let mut mesh = egui::Mesh::with_texture(tex.id());
    for (pos, (u, v)) in corners_oriented.iter().zip(oriented_uv) {
        let (su, sv) = oriented_norm_to_unoriented(photo.exif.orientation, u, v);
        mesh.vertices.push(egui::epaint::Vertex {
            pos: *pos,
            uv: egui::pos2(su, sv),
            color: tint,
        });
    }
    mesh.indices.extend_from_slice(&[0, 1, 2, 0, 2, 3]);
    painter.add(egui::Shape::mesh(mesh));
}

/// Maps a normalized oriented display position to the normalized unoriented (sensor) UV.
fn oriented_norm_to_unoriented(orientation: u16, u: f32, v: f32) -> (f32, f32) {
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
        let base = ui::theme::sharpness_tier_color(cell.pct);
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
            egui::pos2(
                oriented_cell.min.x / oriented_w,
                oriented_cell.min.y / oriented_h,
            ),
            egui::pos2(
                oriented_cell.max.x / oriented_w,
                oriented_cell.max.y / oriented_h,
            ),
        );
        let screen_rect = norm_rect_to_screen(norm_rect, img_rect);
        painter.rect_filled(screen_rect, egui::CornerRadius::ZERO, color);
        if cell.in_focus {
            painter.rect_stroke(
                screen_rect,
                egui::CornerRadius::ZERO,
                egui::Stroke::new(1.0_f32, ui::theme::PRIMARY),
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
    HeaderRawTags {
        is_manual: exif.focus_mode == FocusMode::Manual,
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
                egui::Stroke::new(1.0_f32, ui::theme::OUTLINE_VARIANT);
            visuals.widgets.hovered.bg_stroke = egui::Stroke::new(
                1.0_f32,
                if enabled {
                    ui::theme::OUTLINE
                } else {
                    ui::theme::OUTLINE_VARIANT
                },
            );
            visuals.selection.stroke = egui::Stroke::new(1.0_f32, ui::theme::PRIMARY);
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
    let (rect, resp) = ui.allocate_exact_size(egui::vec2(112.0, 80.0), egui::Sense::click());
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
        egui::Stroke::new(2.0_f32, ui::theme::PRIMARY)
    } else if resp.hovered() {
        egui::Stroke::new(1.0_f32, ui::theme::OUTLINE)
    } else {
        egui::Stroke::new(1.0_f32, ui::theme::OUTLINE_VARIANT)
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
    let (rect, resp) = ui.allocate_exact_size(egui::vec2(card_w, card_h), egui::Sense::click());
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
        egui::Stroke::new(1.0_f32, ui::theme::OUTLINE_VARIANT_SUBTLE),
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
                egui::Stroke::new(1.0_f32, ui::theme::REJECT.linear_multiply(0.55)),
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
            egui::Stroke::new(1.0_f32, ui::theme::AMBER.linear_multiply(0.55)),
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
            egui::Stroke::new(1.0_f32, ui::theme::AMBER.linear_multiply(0.55)),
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
            egui::pos2(
                img_box.right() - 8.0 - btn_sz,
                img_box.bottom() - 8.0 - btn_sz,
            ),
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
                1.0_f32,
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
                1.0_f32,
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
                1.0_f32,
                egui::Color32::from_rgba_unmultiplied(78, 222, 163, 76),
            ),
            egui::StrokeKind::Outside,
        );
    }
    let border = if is_sel {
        egui::Stroke::new(2.0_f32, ui::theme::PRIMARY)
    } else if has_bl_issue {
        egui::Stroke::new(1.5_f32, ui::theme::AMBER)
    } else if pointer_in_card {
        egui::Stroke::new(1.0_f32, ui::theme::OUTLINE)
    } else {
        egui::Stroke::new(1.0_f32, ui::theme::OUTLINE_VARIANT)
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

        // Compute total folder byte size off the UI thread when requested.
        if req.compute_folder_size {
            let mut total_bytes = 0u64;
            for (_, path) in &req.items {
                if thumb_gen.load(Ordering::Relaxed) != batch_gen {
                    break;
                }
                total_bytes =
                    total_bytes.saturating_add(fs::metadata(path).map(|m| m.len()).unwrap_or(0));
            }
            if thumb_gen.load(Ordering::Relaxed) != batch_gen {
                continue;
            }
            let _ = evt_tx.send(ThumbEvent::FolderSize {
                // Ignore if UI thread exited.
                batch_gen,
                total_bytes,
            });
            egui_ctx.request_repaint();
        }

        let repaint_state = Mutex::new((0usize, Instant::now()));
        let process_item = |(index, path): &(usize, PathBuf)| {
            if thumb_gen.load(Ordering::Relaxed) != batch_gen {
                return;
            }
            let (source, exif) = build_thumbnail_source(path);
            if thumb_gen.load(Ordering::Relaxed) != batch_gen {
                return;
            }
            let _ = evt_tx.send(ThumbEvent::Ready {
                // Ignore if UI thread exited.
                batch_gen,
                index: *index,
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
                req.items.par_iter().for_each(process_item);
            });
        } else {
            req.items.iter().for_each(process_item);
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
    seen_gen: u64,
    library_available: bool,
    by_path: HashMap<PathBuf, Result<Arc<DcpProfile>, String>>,
    auto_cache: HashMap<AutoDcpKey, (Option<Arc<DcpProfile>>, Option<String>, Option<String>)>,
}

impl DcpResolveCache {
    fn new() -> Self {
        Self {
            seen_gen: dcp::library_index_generation(),
            library_available: dcp::library_available(&dcp::dcp_library_root()),
            by_path: HashMap::new(),
            auto_cache: HashMap::new(),
        }
    }

    fn sync_generation(&mut self) {
        let current = dcp::library_index_generation();
        if self.seen_gen != current {
            self.library_available = dcp::library_available(&dcp::dcp_library_root());
            self.by_path.clear();
            self.auto_cache.clear();
            self.seen_gen = current;
        }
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
        self.sync_generation();
        let Some(model) = exif
            .camera_model
            .as_deref()
            .map(str::trim)
            .filter(|m| !m.is_empty())
        else {
            return (None, None, None);
        };
        let make = exif.camera_make.as_deref().unwrap_or("");
        let vendor = if exif.vendor != Vendor::Other {
            exif.vendor
        } else {
            vendor_from_make(make)
        };
        let (pc_name, pc_base) = match vendor {
            Vendor::Nikon => (
                exif.picture_control_name.as_deref(),
                exif.picture_control_base.as_deref(),
            ),
            Vendor::Sony => (None, exif.creative_style.as_deref()),
            Vendor::Canon => (None, exif.picture_style.as_deref()),
            Vendor::Olympus => (None, exif.picture_mode.as_deref()),
            Vendor::Other => (
                exif.picture_control_name.as_deref(),
                exif.picture_control_base.as_deref(),
            ),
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
        self.sync_generation();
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
    color_space: ColorSpace,
    levels: Vec<viewer::pyramid::PyramidLevel>,
}

fn effective_bl_thresholds_from_opt(bl: Option<&BlackLevelFixResult>, enabled: bool) -> [u32; 4] {
    if !enabled {
        return [0; 4];
    }
    match bl {
        Some(r) if r.applied => r.thresholds.map(|t| t as u32),
        _ => [0; 4],
    }
}

struct ResolvedCube {
    lut: Option<Arc<CubeLut>>,
    display_name: Option<String>,
    error: Option<String>,
    seen_gen: u64,
}

struct CubeResolveCache {
    seen_gen: u64,
    by_path: HashMap<PathBuf, Result<Arc<CubeLut>, String>>,
}

impl CubeResolveCache {
    fn new() -> Self {
        Self {
            seen_gen: cube_lut::library_generation(),
            by_path: HashMap::new(),
        }
    }

    fn sync_generation(&mut self) {
        let current = cube_lut::library_generation();
        if self.seen_gen != current {
            self.by_path.clear();
            self.seen_gen = current;
        }
    }

    fn load_path(&mut self, path: &Path) -> Result<Arc<CubeLut>, String> {
        if let Some(cached) = self.by_path.get(path) {
            return cached.clone();
        }
        let res = cube_lut::load_cube_file(path).map(Arc::new);
        self.by_path.insert(path.to_path_buf(), res.clone());
        res
    }

    fn resolve_path(&mut self, path: &Path) -> ResolvedCube {
        match self.load_path(path) {
            Ok(loaded) => {
                let name = path_file_stem(path)
                    .or_else(|| cube_display_name(Some(loaded.as_ref())));
                ResolvedCube {
                    lut: Some(loaded),
                    display_name: name,
                    error: None,
                    seen_gen: self.seen_gen,
                }
            }
            Err(err) => {
                let stem = path_file_stem(path).unwrap_or_else(|| "LUT".to_string());
                ResolvedCube {
                    lut: None,
                    display_name: None,
                    error: Some(format!("Failed to load {stem}: {err}")),
                    seen_gen: self.seen_gen,
                }
            }
        }
    }

    fn resolve_for_exif_if_enabled(
        &mut self,
        exif: &NikonExifSummary,
        enabled: bool,
        selection: Option<&LutSelection>,
    ) -> ResolvedCube {
        self.sync_generation();
        let Some(selection) = selection.filter(|_| enabled) else {
            return ResolvedCube {
                lut: None,
                display_name: None,
                error: None,
                seen_gen: self.seen_gen,
            };
        };

        let make = exif.camera_make.as_deref().unwrap_or("");
        let model = exif.camera_model.as_deref().unwrap_or("");

        match selection {
            LutSelection::GlobalSrgb(path) => self.resolve_path(path),
            LutSelection::CameraRaw { model_key, path } => {
                let photo_key = cube_lut::normalized_camera_model_key(make, model);
                if photo_key.as_deref() == Some(model_key.as_str()) {
                    self.resolve_path(path)
                } else {
                    ResolvedCube {
                        lut: None,
                        display_name: None,
                        error: None,
                        seen_gen: self.seen_gen,
                    }
                }
            }
        }
    }
}

fn cube_display_name(cube: Option<&CubeLut>) -> Option<String> {
    cube.map(|c| {
        let trimmed = c.title.trim();
        if !trimmed.is_empty() {
            trimmed.to_string()
        } else {
            "3D LUT".to_string()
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

fn decode_jpeg_pyramid_for_path(
    path: &Path,
) -> Result<
    (
        NikonExifSummary,
        usize,
        usize,
        usize,
        usize,
        Vec<viewer::pyramid::PyramidLevel>,
    ),
    String,
> {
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
    let pyramid_bundle =
        build_pyramid_bundle_from_levels(&levels, max_texture_side, min_send_level);

    *resident_pyramid = Some(ResidentPyramid {
        path: path.to_path_buf(),
        display_source: DisplaySource::EmbeddedJpeg,
        color_space: exif.color_space,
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

fn send_embedded_jpeg_fallback(
    job_id: u64,
    path: &Path,
    max_texture_side: usize,
    eager_full_res: bool,
    evt_tx: &mpsc::Sender<WorkerEvent>,
    egui_ctx: &egui::Context,
) -> bool {
    let Ok((exif, orig_w, orig_h, oriented_w, oriented_h, levels)) =
        decode_jpeg_pyramid_for_path(path)
    else {
        return false;
    };
    let min_send_level = if eager_full_res { 0 } else { 1 };
    let pyramid_bundle =
        build_pyramid_bundle_from_levels(&levels, max_texture_side, min_send_level);
    let _ = evt_tx.send(WorkerEvent::PreviewReady(Box::new(PreviewPayload {
        job_id,
        path: path.to_path_buf(),
        exif,
        pyramid: pyramid_bundle,
        orig_w,
        orig_h,
        oriented_w,
        oriented_h,
    })));
    egui_ctx.request_repaint();
    true
}

fn pick_ui_cache_victim<F>(
    cached_paths: &[&Path],
    files: &[PathBuf],
    selected_idx: Option<usize>,
    is_in_gpu: F,
) -> Option<usize>
where
    F: Fn(&Path) -> bool,
{
    cached_paths
        .iter()
        .enumerate()
        .max_by_key(|(cache_pos, entry_path)| {
            let in_gpu = is_in_gpu(entry_path);
            let file_idx = files.iter().position(|p| p.as_path() == **entry_path);
            match (file_idx, selected_idx) {
                (None, _) => (!in_gpu, true, usize::MAX, *cache_pos),
                (Some(e_idx), Some(s_idx)) => {
                    let diff = e_idx as isize - s_idx as isize;
                    let is_protected = (-1..=2).contains(&diff);
                    (!in_gpu, !is_protected, diff.unsigned_abs(), *cache_pos)
                }
                (Some(_), None) => (!in_gpu, true, 0, *cache_pos),
            }
        })
        .map(|(pos, _)| pos)
}

fn cmd_job_id(cmd: &WorkerCmd) -> Option<u64> {
    match cmd {
        WorkerCmd::ComputeFocusHeatmap { job_id, .. }
        | WorkerCmd::LoadEmbeddedJpeg { job_id, .. }
        | WorkerCmd::RequestPyramidLevels { job_id, .. }
        | WorkerCmd::BuildExactScale { job_id, .. } => Some(*job_id),
        WorkerCmd::ReleaseFocusScratch => None,
    }
}

fn enqueue_worker_cmd(pending: &mut VecDeque<WorkerCmd>, newer: WorkerCmd) {
    match newer {
        WorkerCmd::ReleaseFocusScratch => {
            pending.clear();
            pending.push_back(newer);
        }
        WorkerCmd::ComputeFocusHeatmap { .. } => {
            pending.retain(|c| !matches!(c, WorkerCmd::ComputeFocusHeatmap { .. }));
            pending.push_back(newer);
        }
        WorkerCmd::LoadEmbeddedJpeg { job_id: new_id, .. } => {
            pending.retain(|c| {
                matches!(c, WorkerCmd::ReleaseFocusScratch)
                    || matches!(c, WorkerCmd::ComputeFocusHeatmap { job_id, .. } if *job_id == new_id)
            });
            pending.push_back(newer);
        }
        WorkerCmd::BuildExactScale { job_id: new_id, .. } => {
            pending.retain(|c| {
                (matches!(c, WorkerCmd::ReleaseFocusScratch) || cmd_job_id(c) == Some(new_id))
                    && !matches!(c, WorkerCmd::BuildExactScale { .. })
            });
            pending.push_back(newer);
        }
        WorkerCmd::RequestPyramidLevels {
            job_id: new_id,
            ref path,
            display_source: new_src,
            min_level: new_min,
        } => {
            pending.retain(|c| {
                matches!(c, WorkerCmd::ReleaseFocusScratch) || cmd_job_id(c) == Some(new_id)
            });
            let mut merged = false;
            for c in pending.iter_mut() {
                if let WorkerCmd::RequestPyramidLevels {
                    job_id,
                    path: p,
                    display_source,
                    min_level,
                } = c
                {
                    if *job_id == new_id && p == path && *display_source == new_src {
                        *min_level = (*min_level).min(new_min);
                        merged = true;
                        break;
                    }
                }
            }
            if !merged {
                pending.push_back(newer);
            }
        }
    }
}

fn resident_pyramid_matches_jpeg(
    rp: &ResidentPyramid,
    path: &Path,
    display_source: DisplaySource,
) -> bool {
    rp.path == path
        && rp.display_source == display_source
        && display_source == DisplaySource::EmbeddedJpeg
        && !rp.levels.is_empty()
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
                    pct: focus::sharpness_percent_for_pair(ln_r as f32, fr.frame_pair),
                    se_cov,
                });
            }
        }
    }
    (af.aggregate.ln_r, af.af_clipped_warn, af.low_snr, cells)
}

fn pop_next_decode_outcome(pending: &mut VecDeque<DecodeOutcome>) -> Option<DecodeOutcome> {
    if let Some(high_idx) = pending
        .iter()
        .position(|o| o.priority == DecodePriority::High)
    {
        pending.remove(high_idx)
    } else {
        pending.pop_front()
    }
}

#[allow(clippy::too_many_arguments)]
fn gpu_upload_loop(
    decode_out_rx: mpsc::Receiver<DecodeOutcome>,
    gpu_raw: Option<Arc<GpuRawShared>>,
    decode_pool: Arc<DecodePool>,
    decode_meta: Arc<Mutex<HashMap<u64, DecodeJobMeta>>>,
    evt_tx: mpsc::Sender<WorkerEvent>,
    latest_job_id: Arc<AtomicU64>,
    egui_ctx: egui::Context,
    max_texture_side: usize,
    dedup_cpu_on_gpu_upload: bool,
) {
    let mut cube_cache = CubeResolveCache::new();
    let mut dcp_cache = DcpResolveCache::new();
    let mut pending: VecDeque<DecodeOutcome> = VecDeque::new();

    loop {
        if pending.is_empty() {
            match decode_out_rx.recv() {
                Ok(first) => pending.push_back(first),
                Err(_) => break,
            }
        }
        while let Ok(more) = decode_out_rx.try_recv() {
            pending.push_back(more);
        }
        let Some(outcome) = pop_next_decode_outcome(&mut pending) else {
            continue;
        };

        let meta = decode_meta
            .lock()
            .ok()
            .and_then(|mut map| map.remove(&outcome.tag));
        let Some(meta) = meta else {
            continue;
        };

        match outcome.priority {
            DecodePriority::High => {
                if latest_job_id.load(Ordering::Relaxed) != meta.job_id {
                    continue;
                }
                match outcome.result {
                    Ok(decoded) => {
                        let Some(ref gpu_raw) = gpu_raw else {
                            let _ = send_embedded_jpeg_fallback(
                                meta.job_id,
                                &outcome.path,
                                max_texture_side,
                                meta.eager_full_res,
                                &evt_tx,
                                &egui_ctx,
                            );
                            let _ = evt_tx.send(WorkerEvent::AnalysisError {
                                job_id: meta.job_id,
                                path: outcome.path,
                                message: "GPU RAW pipeline unavailable — showing embedded JPEG."
                                    .to_string(),
                            });
                            egui_ctx.request_repaint();
                            continue;
                        };
                        let bl_thresholds =
                            decoded.effective_bl_thresholds(meta.black_level_fix_enabled);
                        match gpu_raw.upload_slot(
                            outcome.path.clone(),
                            &decoded.pixels,
                            decoded.width,
                            decoded.height,
                            decoded.exif.orientation,
                            decoded.dev_params,
                            decoded.bl_fix.clone(),
                            bl_thresholds,
                            meta.pin,
                        ) {
                            Ok(up) => {
                                if dedup_cpu_on_gpu_upload && !up.skipped_pinned {
                                    decode_pool.remove_cached_cpu(&outcome.path);
                                }
                                if latest_job_id.load(Ordering::Relaxed) != meta.job_id {
                                    continue;
                                }
                                let resolved_cube = cube_cache.resolve_for_exif_if_enabled(
                                    &decoded.exif,
                                    meta.raw_use_cube_lut,
                                    meta.lut_selection.as_ref(),
                                );
                                let manual_dcp =
                                    selected_dcp_for_exif(&decoded.exif, &meta.dcp_choices);
                                let resolved_dcp = dcp_cache
                                    .resolve_for_exif(&decoded.exif, manual_dcp.as_deref());
                                let orig_w = (up.out_w as usize).max(1);
                                let orig_h = (up.out_h as usize).max(1);
                                let (oriented_w, oriented_h) =
                                    oriented_dims(decoded.exif.orientation, orig_w, orig_h);
                                let metrics = AnalysisMetrics {
                                    af_ln_r: None,
                                    af_clipped_warn: false,
                                    low_snr: false,
                                    used_gpu: true,
                                    black_level: decoded.black_level,
                                    black_level_fix_enabled: meta.black_level_fix_enabled,
                                    black_level_fix: decoded.bl_fix.clone(),
                                    black_level_fix_ms: decoded.bl_fix_ms,
                                    as_shot_kelvin: decoded.as_shot_kelvin,
                                    crop_rect: decoded.crop_rect,
                                    focus_computed: false,
                                    focus_attempted: false,
                                    cells: Vec::new(),
                                    focus_overlay_tex: None,
                                };
                                let _ = evt_tx.send(WorkerEvent::GpuRawReady(Box::new(
                                    GpuRawReadyPayload {
                                        job_id: meta.job_id,
                                        path: outcome.path,
                                        exif: decoded.exif.clone(),
                                        upload_ms: up.upload_ms,
                                        cube_lut: resolved_cube.lut,
                                        cube_lut_name: resolved_cube.display_name,
                                        cube_error: resolved_cube.error,
                                        cube_enabled: meta.raw_use_cube_lut,
                                        cube_selection: meta.lut_selection,
                                        cube_gen: resolved_cube.seen_gen,
                                        dcp_profile: resolved_dcp.profile,
                                        dcp_profile_name: resolved_dcp.file_stem,
                                        dcp_override: resolved_dcp.dcp_override,
                                        dcp_error: resolved_dcp.error,
                                        orig_w,
                                        orig_h,
                                        oriented_w,
                                        oriented_h,
                                        analysis: metrics,
                                    },
                                )));
                                egui_ctx.request_repaint();
                            }
                            Err(gpu_err) => {
                                let _ = send_embedded_jpeg_fallback(
                                    meta.job_id,
                                    &outcome.path,
                                    max_texture_side,
                                    meta.eager_full_res,
                                    &evt_tx,
                                    &egui_ctx,
                                );
                                let _ = evt_tx.send(WorkerEvent::AnalysisError {
                                    job_id: meta.job_id,
                                    path: outcome.path,
                                    message: format!(
                                        "GPU RAW upload failed ({gpu_err}) — showing embedded JPEG."
                                    ),
                                });
                                egui_ctx.request_repaint();
                            }
                        }
                    }
                    Err(dec_err) => {
                        let sent_jpeg = send_embedded_jpeg_fallback(
                            meta.job_id,
                            &outcome.path,
                            max_texture_side,
                            meta.eager_full_res,
                            &evt_tx,
                            &egui_ctx,
                        );
                        let msg = if sent_jpeg {
                            format!("RAW decode unavailable ({dec_err}) — showing embedded JPEG.")
                        } else {
                            format!("RAW decode failed: {dec_err}")
                        };
                        if sent_jpeg {
                            let _ = evt_tx.send(WorkerEvent::AnalysisError {
                                job_id: meta.job_id,
                                path: outcome.path,
                                message: msg,
                            });
                        } else {
                            let _ = evt_tx.send(WorkerEvent::PreviewError {
                                job_id: meta.job_id,
                                path: outcome.path,
                                message: msg,
                            });
                        }
                        egui_ctx.request_repaint();
                    }
                }
            }
            DecodePriority::Low => {
                if decode_pool.prefetch_gen() != outcome.generation {
                    let _ = evt_tx.send(WorkerEvent::PrefetchAborted { path: outcome.path });
                    egui_ctx.request_repaint();
                    continue;
                }
                if !meta.upload_to_gpu {
                    match outcome.result {
                        Ok(_) => {
                            let _ =
                                evt_tx.send(WorkerEvent::PrefetchCpuWarmed { path: outcome.path });
                        }
                        Err(_) => {
                            let _ = evt_tx.send(WorkerEvent::PrefetchFailed {
                                job_id: meta.job_id,
                                path: outcome.path,
                            });
                        }
                    }
                    egui_ctx.request_repaint();
                    continue;
                }
                match outcome.result {
                    Ok(decoded) => {
                        let Some(ref gpu_raw) = gpu_raw else {
                            let _ = evt_tx.send(WorkerEvent::PrefetchFailed {
                                job_id: meta.job_id,
                                path: outcome.path,
                            });
                            egui_ctx.request_repaint();
                            continue;
                        };
                        let bl_thresholds =
                            decoded.effective_bl_thresholds(meta.black_level_fix_enabled);
                        match gpu_raw.upload_slot(
                            outcome.path.clone(),
                            &decoded.pixels,
                            decoded.width,
                            decoded.height,
                            decoded.exif.orientation,
                            decoded.dev_params,
                            decoded.bl_fix.clone(),
                            bl_thresholds,
                            false,
                        ) {
                            Ok(up) if !up.skipped_pinned => {
                                if dedup_cpu_on_gpu_upload {
                                    decode_pool.remove_cached_cpu(&outcome.path);
                                }
                                let resolved_cube = cube_cache.resolve_for_exif_if_enabled(
                                    &decoded.exif,
                                    meta.raw_use_cube_lut,
                                    meta.lut_selection.as_ref(),
                                );
                                let manual_dcp =
                                    selected_dcp_for_exif(&decoded.exif, &meta.dcp_choices);
                                let resolved_dcp = dcp_cache
                                    .resolve_for_exif(&decoded.exif, manual_dcp.as_deref());
                                let orig_w = (up.out_w as usize).max(1);
                                let orig_h = (up.out_h as usize).max(1);
                                let (oriented_w, oriented_h) =
                                    oriented_dims(decoded.exif.orientation, orig_w, orig_h);
                                let metrics = AnalysisMetrics {
                                    af_ln_r: None,
                                    af_clipped_warn: false,
                                    low_snr: false,
                                    used_gpu: true,
                                    black_level: decoded.black_level,
                                    black_level_fix_enabled: meta.black_level_fix_enabled,
                                    black_level_fix: decoded.bl_fix.clone(),
                                    black_level_fix_ms: decoded.bl_fix_ms,
                                    as_shot_kelvin: decoded.as_shot_kelvin,
                                    crop_rect: decoded.crop_rect,
                                    focus_computed: false,
                                    focus_attempted: false,
                                    cells: Vec::new(),
                                    focus_overlay_tex: None,
                                };
                                let _ = evt_tx.send(WorkerEvent::GpuRawPrefetchReady(Box::new(
                                    GpuRawReadyPayload {
                                        job_id: meta.job_id,
                                        path: outcome.path,
                                        exif: decoded.exif.clone(),
                                        upload_ms: up.upload_ms,
                                        cube_lut: resolved_cube.lut,
                                        cube_lut_name: resolved_cube.display_name,
                                        cube_error: resolved_cube.error,
                                        cube_enabled: meta.raw_use_cube_lut,
                                        cube_selection: meta.lut_selection,
                                        cube_gen: resolved_cube.seen_gen,
                                        dcp_profile: resolved_dcp.profile,
                                        dcp_profile_name: resolved_dcp.file_stem,
                                        dcp_override: resolved_dcp.dcp_override,
                                        dcp_error: resolved_dcp.error,
                                        orig_w,
                                        orig_h,
                                        oriented_w,
                                        oriented_h,
                                        analysis: metrics,
                                    },
                                )));
                                egui_ctx.request_repaint();
                            }
                            Ok(_) => {
                                let _ = evt_tx
                                    .send(WorkerEvent::PrefetchAborted { path: outcome.path });
                                egui_ctx.request_repaint();
                            }
                            Err(_) => {
                                let _ = evt_tx.send(WorkerEvent::PrefetchFailed {
                                    job_id: meta.job_id,
                                    path: outcome.path,
                                });
                                egui_ctx.request_repaint();
                            }
                        }
                    }
                    Err(_) => {
                        let _ = evt_tx.send(WorkerEvent::PrefetchFailed {
                            job_id: meta.job_id,
                            path: outcome.path,
                        });
                        egui_ctx.request_repaint();
                    }
                }
            }
        }
    }
}

#[allow(clippy::too_many_arguments)]
fn worker_loop(
    req_rx: mpsc::Receiver<WorkerCmd>,
    evt_tx: mpsc::Sender<WorkerEvent>,
    latest_job_id: Arc<AtomicU64>,
    egui_ctx: egui::Context,
    max_texture_side: usize,
    gpu_raw: Option<Arc<GpuRawShared>>,
    shared_adapter: Option<eframe::wgpu::Adapter>,
    decode_pool: Arc<DecodePool>,
) {
    let mut focus_params = FocusParams::default();
    focus_params.default_order = Order::G;
    focus_params.gate_k = 7.0;
    focus_params.gate_n_min = 2;
    focus_params.z_low = 505.19;

    // Both Focus reference stats and shared FocusGpuEngine are initialized lazily on first [H].
    let mut ref_stats_cache: Option<Result<ReferenceStats, String>> = None;
    let mut focus_engine_init_attempted = false;
    let mut focus_engine: Option<FocusGpuEngine> = None;
    let mut resident_pyramid: Option<ResidentPyramid> = None;

    while let Ok(first_cmd) = req_rx.recv() {
        let mut pending: VecDeque<WorkerCmd> = VecDeque::new();
        pending.push_back(first_cmd);
        while let Ok(newer) = req_rx.try_recv() {
            enqueue_worker_cmd(&mut pending, newer);
        }

        while let Some(cmd) = pending.pop_front() {
            match cmd {
                WorkerCmd::ComputeFocusHeatmap {
                    job_id,
                    path,
                    black_level_fix_enabled,
                    exif: passed_exif,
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

                    // Lazy-initialize FocusGpuEngine sharing eframe's wgpu::Device (strictly PollType::Poll).
                    if !focus_engine_init_attempted {
                        focus_engine_init_attempted = true;
                        if let (Some(ref gr), Some(ref adapter)) = (&gpu_raw, &shared_adapter) {
                            focus_engine = FocusGpuEngine::from_shared(
                                gr.pipelines.device.clone(),
                                gr.pipelines.queue.clone(),
                                adapter,
                            )
                            .ok();
                        }
                    }

                    let cached_cpu = decode_pool.get_cached_cpu(&path);
                    let slot_handle = gpu_raw
                        .as_ref()
                        .and_then(|gr| gr.get_slot_raw_buffer(&path));

                    let focus_res = if let (Some(slot), Some(ref mut engine)) =
                        (slot_handle, &mut focus_engine)
                    {
                        let exif_res = if let Some(ref dec) = cached_cpu {
                            Ok(dec.exif.clone())
                        } else if let Some(exif) = passed_exif {
                            Ok(exif)
                        } else {
                            open_raw_source(&path)
                                .and_then(|rf| meta::parse_nikon_metadata(rf.buf()))
                        };
                        match exif_res {
                            Ok(exif) => {
                                let crop_rect = slot.dev_params.crop_rect.unwrap_or((
                                    0,
                                    0,
                                    slot.width as usize,
                                    slot.height as usize,
                                ));
                                let focus_af_box = build_focus_af_box(&exif, crop_rect);
                                let bl_thresholds = if black_level_fix_enabled {
                                    if let Some(ref bl) = slot.bl_fix_result {
                                        effective_bl_thresholds_from_opt(Some(bl), true)
                                    } else if let Some(ref dec) = cached_cpu {
                                        dec.effective_bl_thresholds(true)
                                    } else {
                                        slot.bl_thresholds_applied
                                    }
                                } else {
                                    [0; 4]
                                };
                                let cpu_pixels_for_noise: Option<Vec<u16>> =
                                    if let Some(ref dec) = cached_cpu {
                                        if bl_thresholds.iter().any(|&t| t > 0) {
                                            let mut tmp = (*dec.pixels).clone();
                                            apply_bl_thresholds_in_place(
                                                &mut tmp,
                                                dec.width,
                                                dec.height,
                                                bl_thresholds,
                                            );
                                            Some(tmp)
                                        } else {
                                            None
                                        }
                                    } else {
                                        None
                                    };
                                let cpu_slice_opt: Option<&[u16]> =
                                    match (&cpu_pixels_for_noise, &cached_cpu) {
                                        (Some(v), _) => Some(v.as_slice()),
                                        (None, Some(dec)) => Some(dec.pixels.as_slice()),
                                        (None, None) => None,
                                    };
                                engine
                                    .analyze_external_raw_buf(
                                        &slot.raw_buf,
                                        slot.width,
                                        slot.height,
                                        &slot.dev_params,
                                        cpu_slice_opt,
                                        bl_thresholds,
                                        focus_af_box,
                                        ref_stats,
                                        &focus_params,
                                    )
                                    .map(|(an, _)| an)
                            }
                            Err(e) => Err(e),
                        }
                    } else {
                        match decode_pool.get_or_decode_sync(&path) {
                            Ok(decoded) => {
                                let focus_af_box =
                                    build_focus_af_box(&decoded.exif, decoded.crop_rect);
                                let bl_thresholds =
                                    decoded.effective_bl_thresholds(black_level_fix_enabled);
                                if bl_thresholds.iter().any(|&t| t > 0) {
                                    let mut tmp = (*decoded.pixels).clone();
                                    apply_bl_thresholds_in_place(
                                        &mut tmp,
                                        decoded.width,
                                        decoded.height,
                                        bl_thresholds,
                                    );
                                    focus::analyze_image(
                                        &tmp,
                                        decoded.width,
                                        decoded.height,
                                        decoded.dev_params.layout,
                                        decoded.dev_params.black_bayer,
                                        decoded.dev_params.white_bayer,
                                        decoded.dev_params.crop_rect,
                                        focus_af_box,
                                        ref_stats,
                                        &focus_params,
                                    )
                                } else {
                                    focus::analyze_image(
                                        &decoded.pixels,
                                        decoded.width,
                                        decoded.height,
                                        decoded.dev_params.layout,
                                        decoded.dev_params.black_bayer,
                                        decoded.dev_params.white_bayer,
                                        decoded.dev_params.crop_rect,
                                        focus_af_box,
                                        ref_stats,
                                        &focus_params,
                                    )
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
                            let overlay = decode_pool.get_or_decode_sync(&path).ok().and_then(
                                |dec| {
                                    let ov_cells: Vec<focus_overlay::OverlayCell> = cells
                                        .iter()
                                        .filter(|c| c.se_cov <= HEATMAP_SE_GATED)
                                        .map(|c| focus_overlay::OverlayCell {
                                            x0: c.x0,
                                            y0: c.y0,
                                            pct: c.pct,
                                            in_focus: c.in_focus,
                                        })
                                        .collect();
                                    let cell_px = cells.first().map(|c| c.w_px).unwrap_or(64);
                                    focus_overlay::build_focus_overlay(
                                        &dec.pixels,
                                        dec.width,
                                        dec.height,
                                        dec.dev_params.layout,
                                        dec.dev_params.black_bayer,
                                        dec.crop_rect,
                                        &ov_cells,
                                        cell_px.max(1),
                                        FOCUS_OVERLAY_LONG_EDGE,
                                        focus_overlay::OOF_DIM_BRIGHTNESS,
                                    )
                                },
                            );
                            if latest_job_id.load(Ordering::Relaxed) != job_id {
                                continue;
                            }
                            let _ = evt_tx.send(WorkerEvent::FocusHeatmapReady {
                                job_id,
                                path,
                                black_level_fix_enabled,
                                af_ln_r,
                                af_clipped_warn,
                                low_snr,
                                cells,
                                overlay,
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
                WorkerCmd::RequestPyramidLevels {
                    job_id,
                    path,
                    display_source,
                    min_level,
                } => {
                    if latest_job_id.load(Ordering::Relaxed) != job_id
                        || display_source != DisplaySource::EmbeddedJpeg
                    {
                        continue;
                    }
                    let has_matching = resident_pyramid
                        .as_ref()
                        .is_some_and(|rp| resident_pyramid_matches_jpeg(rp, &path, display_source));

                    if !has_matching {
                        if let Ok((exif, _, _, _, _, levels)) = decode_jpeg_pyramid_for_path(&path)
                        {
                            resident_pyramid = Some(ResidentPyramid {
                                path: path.clone(),
                                display_source: DisplaySource::EmbeddedJpeg,
                                color_space: exif.color_space,
                                levels,
                            });
                        }
                    }

                    if latest_job_id.load(Ordering::Relaxed) != job_id {
                        continue;
                    }
                    if let Some(ref rp) = resident_pyramid {
                        if resident_pyramid_matches_jpeg(rp, &path, display_source) {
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
                } => {
                    if latest_job_id.load(Ordering::Relaxed) != job_id
                        || key.display_source != DisplaySource::EmbeddedJpeg
                    {
                        continue;
                    }
                    let has_matching = resident_pyramid.as_ref().is_some_and(|rp| {
                        resident_pyramid_matches_jpeg(rp, &key.path, key.display_source)
                    });

                    if !has_matching {
                        if let Ok((exif, _, _, _, _, levels)) =
                            decode_jpeg_pyramid_for_path(&key.path)
                        {
                            resident_pyramid = Some(ResidentPyramid {
                                path: key.path.clone(),
                                display_source: DisplaySource::EmbeddedJpeg,
                                color_space: exif.color_space,
                                levels,
                            });
                        }
                    }

                    if latest_job_id.load(Ordering::Relaxed) != job_id {
                        continue;
                    }
                    if let Some(ref rp) = resident_pyramid {
                        if resident_pyramid_matches_jpeg(rp, &key.path, key.display_source) {
                            let lvl_idx = source_level.min(rp.levels.len() - 1);
                            let src_lvl = &rp.levels[lvl_idx];
                            let mut exact_rgba = viewer::pyramid::downsample_box_exact_rgba(
                                &src_lvl.rgba,
                                src_lvl.width,
                                src_lvl.height,
                                key.target_w,
                                key.target_h,
                            );
                            if rp.color_space != key.color_space {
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
                WorkerCmd::ReleaseFocusScratch => {
                    if let Some(ref mut engine) = focus_engine {
                        engine.release_focus_scratch();
                    }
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

fn orient_rgb_buffer(
    rgb: Vec<u8>,
    w: usize,
    h: usize,
    orientation: u16,
) -> (usize, usize, Vec<u8>) {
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

#[cfg(test)]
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

fn open_raw_source(path: &Path) -> Result<RawSource, String> {
    decode::open_raw_source(path)
}

fn apply_bl_thresholds_in_place(
    pixels: &mut [u16],
    width: usize,
    height: usize,
    thresholds: [u32; 4],
) {
    let Some(total) = width.checked_mul(height) else {
        return;
    };
    if width == 0 || height == 0 || pixels.len() < total || !thresholds.iter().any(|&t| t > 0) {
        return;
    }
    let t_u16 = [
        thresholds[0].min(u16::MAX as u32) as u16,
        thresholds[1].min(u16::MAX as u32) as u16,
        thresholds[2].min(u16::MAX as u32) as u16,
        thresholds[3].min(u16::MAX as u32) as u16,
    ];
    pixels[..total]
        .par_chunks_mut(width)
        .enumerate()
        .for_each(|(row, row_slice)| {
            let row_bit = (row & 1) << 1;
            let t0 = t_u16[row_bit];
            let t1 = t_u16[row_bit | 1];
            if t0 == 0 && t1 == 0 {
                return;
            }
            for (col, v) in row_slice.iter_mut().enumerate() {
                let t = if (col & 1) == 0 { t0 } else { t1 };
                if t > 0 && *v <= t {
                    *v = v.saturating_add(1);
                }
            }
        });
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
            tip_lines.push(format!("Note: wider than gauge scale (< f/{f_min:.1})"));
        } else if opt.effective_f_number > f_max {
            tip_lines.push(format!("Note: beyond gauge scale (> f/{f_max:.1})"));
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

const NIKON_EFFECTIVE_MAX_APERTURE_TIP: &str =
    "Derived from Nikon LensData effective max aperture ratio and lens pupil magnification";

/// Returns an explanatory note for magnification sources that are derived (not estimated).
fn nikon_effective_max_aperture_note(source: optics::MagnificationSource) -> Option<&'static str> {
    match source {
        optics::MagnificationSource::NikonEffectiveMaxAperture => {
            Some(NIKON_EFFECTIVE_MAX_APERTURE_TIP)
        }
        optics::MagnificationSource::SonyFocusPosition2
        | optics::MagnificationSource::EstimatedFromFocusDistance => None,
    }
}

/// Adaptive focus-distance precision (matches ExifTool 13.68 `FocusDistance` printing).
fn format_focus_distance_value(d: f32, wet_active: bool) -> String {
    let prefix = if wet_active { "~" } else { "" };
    if d < 0.35 {
        format!("{prefix}{d:.4} m")
    } else if d < 1.0 {
        format!("{prefix}{d:.3} m")
    } else {
        format!("{prefix}{d:.2} m")
    }
}

fn format_nikon_focus_dist_tooltip(opt: &optics::OpticsReport) -> Option<String> {
    match (opt.lens_position_abs, opt.focus_distance_range_width) {
        (Some(pos), Some(w)) => Some(format!(
            "Nikon Z LensPositionAbsolute: {pos} (range width: {w})"
        )),
        (Some(pos), None) => Some(format!("Nikon Z LensPositionAbsolute: {pos}")),
        (None, Some(w)) => Some(format!("Nikon Z FocusDistanceRangeWidth: {w}")),
        (None, None) => None,
    }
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
        if let Some(note) = opt.magnification_source.and_then(nikon_effective_max_aperture_note) {
            lines.push(note.to_owned());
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

fn optics_category_badge_style(
    category: optics::LensCategory,
) -> (egui::Color32, egui::Color32, egui::Stroke) {
    match category {
        optics::LensCategory::Macro => (
            egui::Color32::from_rgba_unmultiplied(10, 36, 26, 225),
            ui::theme::PRIMARY,
            egui::Stroke::new(1.0_f32, ui::theme::PRIMARY.gamma_multiply(0.7)),
        ),
        optics::LensCategory::Wide { is_fisheye: true } => (
            egui::Color32::from_rgba_unmultiplied(8, 30, 38, 225),
            ui::theme::OLYMPUS_CYAN,
            egui::Stroke::new(1.0_f32, ui::theme::OLYMPUS_CYAN.gamma_multiply(0.7)),
        ),
        optics::LensCategory::Wide { is_fisheye: false } => (
            egui::Color32::from_rgba_unmultiplied(10, 28, 44, 225),
            ui::theme::SHARP_PEAK,
            egui::Stroke::new(1.0_f32, ui::theme::SHARP_PEAK.gamma_multiply(0.7)),
        ),
        optics::LensCategory::Standard => (
            ui::theme::BADGE_SCRIM,
            ui::theme::ON_SURFACE_VARIANT,
            egui::Stroke::new(1.0_f32, ui::theme::OUTLINE_VARIANT),
        ),
    }
}

fn port_combo_selected_text(
    port: optics::OpticalPort,
    category: optics::LensCategory,
) -> String {
    match port {
        optics::OpticalPort::Auto => match port.resolve(category) {
            optics::ResolvedPort::Dome { diameter_mm } => {
                if (diameter_mm - 100.0).abs() < 0.5 {
                    "Auto (4\")".to_owned()
                } else if (diameter_mm - 110.0).abs() < 0.5 {
                    "Auto (4.33\")".to_owned()
                } else if (diameter_mm - 140.0).abs() < 0.5 {
                    "Auto (5.5\")".to_owned()
                } else if (diameter_mm - 170.0).abs() < 0.5 {
                    "Auto (7\")".to_owned()
                } else if (diameter_mm - 200.0).abs() < 0.5 {
                    "Auto (8\")".to_owned()
                } else if (diameter_mm - 230.0).abs() < 0.5 {
                    "Auto (9\")".to_owned()
                } else {
                    format!("Auto ({diameter_mm:.0}mm)")
                }
            }
            optics::ResolvedPort::FlatUnderwater => "Auto (Flat)".to_owned(),
            optics::ResolvedPort::Air => "Auto (Air)".to_owned(),
        },
        other => other.short_label().to_owned(),
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
struct OpticsMetricTile {
    label: &'static str,
    value: String,
    color: egui::Color32,
    tooltip: Option<String>,
}

fn format_metric_m(m: f64) -> String {
    if !m.is_finite() {
        return "\u{2014}".to_owned();
    }
    let m = m.max(0.0);
    if m < 10.0 {
        format!("{m:.2}")
    } else if m < 100.0 {
        format!("{m:.1}")
    } else {
        format!("{m:.0}")
    }
}

fn format_wide_focus_tile(w: &optics::WideDofReport) -> OpticsMetricTile {
    let label = match w.port {
        optics::ResolvedPort::Air => "Focus Dist.",
        optics::ResolvedPort::Dome { .. } | optics::ResolvedPort::FlatUnderwater => "UW Dist.",
    };
    let (value, color) = match w.focus_distance {
        Some(optics::WideFocusDistance::FiniteM(d)) => {
            (format!("~{} m", format_metric_m(d)), ui::theme::ON_SURFACE)
        }
        Some(optics::WideFocusDistance::Infinity) => {
            ("\u{221E}".to_owned(), ui::theme::ON_SURFACE)
        }
        Some(optics::WideFocusDistance::PastDomeInfinity) => {
            ("Past \u{221E}".to_owned(), ui::theme::AMBER)
        }
        Some(optics::WideFocusDistance::InsideDome) => {
            ("< Dome".to_owned(), ui::theme::AMBER)
        }
        None => ("\u{2014}".to_owned(), ui::theme::ON_SURFACE_VARIANT),
    };

    let mut lines = Vec::new();
    match w.port {
        optics::ResolvedPort::Dome { .. } => {
            lines.push(format!(
                "{} virtual-image distance in water (n={:.3})",
                w.port.label(),
                optics::WATER_REFRACTIVE_INDEX
            ));
            if let Some(d_air) = w.virtual_image_sensor_m {
                if let Some(dv) = w.virtual_image_dome_m {
                    lines.push(format!(
                        "Lens air FocusDistance: {d_air:.2} m from sensor ({dv:.2} m from dome)"
                    ));
                } else {
                    lines.push(format!(
                        "Lens air FocusDistance: {d_air:.2} m from sensor"
                    ));
                }
            }
            if let Some(d_inf) = w.dome_infinity_sensor_m {
                lines.push(format!("Dome infinity limit: {d_inf:.2} m from sensor"));
            }
            match w.focus_distance {
                Some(optics::WideFocusDistance::PastDomeInfinity) => {
                    lines.push(
                        "Focused past dome infinity \u{2014} likely shot in Air (switch Port to Air) or focused beyond dome limit"
                            .to_owned(),
                    );
                }
                Some(optics::WideFocusDistance::InsideDome) => {
                    lines.push(
                        "Focus distance is inside the dome radius \u{2014} try a smaller dome port or check lens entrance pupil offset"
                            .to_owned(),
                    );
                }
                None => {
                    lines.push("Focus distance not recorded in EXIF".to_owned());
                }
                _ => {}
            }
        }
        optics::ResolvedPort::FlatUnderwater => {
            lines.push(format!(
                "Apparent underwater distance scaled by n={:.3} across flat port",
                optics::WATER_REFRACTIVE_INDEX
            ));
            if w.focus_distance.is_none() {
                lines.push("Focus distance not recorded in EXIF".to_owned());
            }
        }
        optics::ResolvedPort::Air => {
            lines.push("Subject distance in air from sensor (EXIF FocusDistance)".to_owned());
            if w.focus_distance.is_none() {
                lines.push("Focus distance not recorded in EXIF".to_owned());
            }
        }
    }

    OpticsMetricTile {
        label,
        value,
        color,
        tooltip: Some(lines.join("\n")),
    }
}

fn format_wide_dof_range_tile(
    opt: &optics::OpticsReport,
    w: &optics::WideDofReport,
) -> OpticsMetricTile {
    let (value, color) = match (w.near_m, w.far_m) {
        (Some(near), None) => {
            let s = if near < 0.005 {
                "0m\u{2013}\u{221E}".to_owned()
            } else {
                format!("~{}m\u{2013}\u{221E}", format_metric_m(near))
            };
            (s, ui::theme::ON_SURFACE)
        }
        (Some(near), Some(far)) => (
            format!("~{}\u{2013}{}m", format_metric_m(near), format_metric_m(far)),
            ui::theme::ON_SURFACE,
        ),
        _ => ("\u{2014}".to_owned(), ui::theme::ON_SURFACE_VARIANT),
    };

    let coc_mm = 0.03 * (opt.sensor_width_mm / 36.0);
    let mut lines = Vec::new();
    match (w.near_m, w.far_m) {
        (Some(near), Some(far)) => {
            lines.push(format!(
                "Near: {} m \u{00B7} Far: {} m \u{00B7} Span: {} m",
                format_metric_m(near),
                format_metric_m(far),
                format_metric_m((far - near).max(0.0)),
            ));
        }
        (Some(near), None) => {
            lines.push(format!(
                "Near: {} m \u{00B7} Far: \u{221E} (beyond hyperfocal)",
                format_metric_m(near),
            ));
        }
        _ if w.focus_distance == Some(optics::WideFocusDistance::PastDomeInfinity)
            && w.near_m.is_none() =>
        {
            lines.push(
                "Focus distance lies past dome infinity \u{2014} switch Port to Air or a larger dome"
                    .to_owned(),
            );
        }
        _ => {
            lines.push(
                "DoF range unavailable (missing or inside-dome focus distance)".to_owned(),
            );
        }
    }
    let auto_tag = if w.is_auto_port { " (Auto)" } else { "" };
    lines.push(format!(
        "Port: {}{} \u{00B7} CoC = {coc_mm:.3} mm",
        w.port.label(),
        auto_tag
    ));
    lines.push(if w.used_lens_table {
        "Optics: lens-table pupil & HH' geometry".to_owned()
    } else {
        "Optics: generic pupil & HH' estimate".to_owned()
    });

    OpticsMetricTile {
        label: "DoF Range",
        value,
        color,
        tooltip: Some(lines.join("\n")),
    }
}

fn format_wide_hyperfocal_tile(w: &optics::WideDofReport) -> OpticsMetricTile {
    let value = if w.hyperfocal_m < 0.005 {
        "0 m".to_owned()
    } else {
        format!("~{} m", format_metric_m(w.hyperfocal_m))
    };
    let auto_tag = if w.is_auto_port { " (Auto)" } else { "" };
    let tooltip = Some(format!(
        "Focus at ~{} m \u{2192} sharp ~{} m to \u{221E}\nPort: {}{}",
        format_metric_m(w.hyperfocal_m),
        format_metric_m(w.hyperfocal_near_m),
        w.port.label(),
        auto_tag
    ));
    OpticsMetricTile {
        label: "Hyperfocal",
        value,
        color: ui::theme::ON_SURFACE,
        tooltip,
    }
}

fn build_optics_metric_tiles(
    opt: &optics::OpticsReport,
    wet_lens: optics::WetLensDiopter,
) -> [OpticsMetricTile; 3] {
    if !opt.lens_category.is_macro() {
        if let Some(ref w) = opt.wide_dof {
            return [
                format_wide_focus_tile(w),
                format_wide_dof_range_tile(opt, w),
                format_wide_hyperfocal_tile(w),
            ];
        }
    }

    let is_est_mag = opt.magnification_source
        == Some(optics::MagnificationSource::EstimatedFromFocusDistance);
    let wet_active = wet_lens != optics::WetLensDiopter::None;
    let approx_prefix = if wet_active || is_est_mag { "~" } else { "" };
    let dist_col = if opt.focus_distance_m.is_some() {
        ui::theme::ON_SURFACE
    } else {
        ui::theme::ON_SURFACE_VARIANT
    };
    let dist_str = opt
        .focus_distance_m
        .map(|d| format_focus_distance_value(d, wet_active))
        .unwrap_or_else(|| "\u{2014}".to_owned());
    let dist_tip = format_nikon_focus_dist_tooltip(opt);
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
    let dof_tip = format_optics_dof_tooltip(opt, is_est_mag && mag_opt.is_some());
    let mag_tip = if wet_active {
        Some("Effective magnification combines native magnification with (focal_length / 1000) \u{00D7} diopter".to_owned())
    } else if is_est_mag && mag_opt.is_some() {
        Some("Estimated from FocusDistance using lens MOD/max-mag focus-breathing model (\u{00B1}10\u{2013}15% uncertainty)".to_owned())
    } else if mag_opt.is_some() {
        opt.magnification_source
            .and_then(nikon_effective_max_aperture_note)
            .map(str::to_owned)
    } else {
        None
    };
    [
        OpticsMetricTile {
            label: "Focus Dist.",
            value: dist_str,
            color: dist_col,
            tooltip: dist_tip,
        },
        OpticsMetricTile {
            label: "Magnification",
            value: mag_str,
            color: mag_col,
            tooltip: mag_tip,
        },
        OpticsMetricTile {
            label: "Depth of Field",
            value: dof_str,
            color: dof_col,
            tooltip: dof_tip,
        },
    ]
}

fn can_accept_folder_drop(files_empty: bool, view_mode: ViewMode, has_modal_open: bool) -> bool {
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

const APP_TITLE: &str = concat!("RAWPicker v", env!("RAWPICKER_APP_VERSION"));

fn main() {
    let arg1 = env::args_os().nth(1).map(PathBuf::from);
    let (initial_folder, initial_file) = resolve_cli_arg(arg1);

    let native_options = eframe::NativeOptions {
        renderer: eframe::Renderer::Wgpu,
        viewport: egui::ViewportBuilder::default()
            .with_inner_size([1440.0, 900.0])
            .with_title(APP_TITLE)
            .with_icon(Arc::new(ui::icons::app_window_icon()))
            .with_drag_and_drop(true),
        wgpu_options: eframe::egui_wgpu::WgpuConfiguration {
            wgpu_setup: eframe::egui_wgpu::WgpuSetup::CreateNew(
                eframe::egui_wgpu::WgpuSetupCreateNew {
                    device_descriptor: Arc::new(|adapter| {
                        let is_gl = adapter.get_info().backend == eframe::wgpu::Backend::Gl;
                        let adapter_limits = adapter.limits();
                        let required_limits = if is_gl {
                            let base_limits = eframe::wgpu::Limits::downlevel_webgl2_defaults();
                            eframe::wgpu::Limits {
                                max_texture_dimension_2d: adapter_limits.max_texture_dimension_2d,
                                ..base_limits
                            }
                        } else {
                            let base_limits = eframe::wgpu::Limits::default();
                            eframe::wgpu::Limits {
                                max_texture_dimension_2d: adapter_limits.max_texture_dimension_2d,
                                max_texture_dimension_3d: adapter_limits.max_texture_dimension_3d,
                                max_buffer_size: adapter_limits.max_buffer_size,
                                max_storage_buffer_binding_size: adapter_limits
                                    .max_storage_buffer_binding_size,
                                max_storage_buffers_per_shader_stage: adapter_limits
                                    .max_storage_buffers_per_shader_stage,
                                max_storage_textures_per_shader_stage: adapter_limits
                                    .max_storage_textures_per_shader_stage,
                                max_sampled_textures_per_shader_stage: adapter_limits
                                    .max_sampled_textures_per_shader_stage,
                                max_compute_workgroup_storage_size: adapter_limits
                                    .max_compute_workgroup_storage_size,
                                ..base_limits
                            }
                        };
                        eframe::wgpu::DeviceDescriptor {
                            label: Some("egui wgpu device"),
                            required_features: eframe::wgpu::Features::default(),
                            required_limits,
                            experimental_features: eframe::wgpu::ExperimentalFeatures::disabled(),
                            memory_hints: eframe::wgpu::MemoryHints::Performance,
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
        Box::new(move |cc| {
            Ok(Box::new(RawPickerApp::new(
                cc,
                initial_folder,
                initial_file,
            )))
        }),
    ) {
        eprintln!("Failed to launch rawpicker: {err}");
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

            assert!(
                (t_min - 0.0).abs() < 1e-6,
                "pitch={pitch_um}: t_min={t_min}"
            );
            assert!(
                (t_onset - 0.5).abs() < 1e-6,
                "pitch={pitch_um}: t_onset={t_onset}"
            );
            assert!(
                (t_soft - 0.75).abs() < 1e-6,
                "pitch={pitch_um}: t_soft={t_soft}"
            );
            assert!(
                (t_max - 1.0).abs() < 1e-6,
                "pitch={pitch_um}: t_max={t_max}"
            );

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
        let root =
            std::env::temp_dir().join(format!("rawpicker_dnd_test_{}_{nanos}", std::process::id()));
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
            nikon_effective_max_aperture: None,
            nikon_nominal_max_aperture: None,
            nikon_lens_position_abs: None,
            nikon_focus_distance_range_width: None,
            medium: optics::Medium::Underwater,
            wet_lens: optics::WetLensDiopter::None,
            port: None,
        };
        let non_macro = optics::analyze_optics(&non_macro_input).expect("non-macro optics");
        let ap_tip = format_optics_aperture_tooltip(&non_macro);
        assert!(
            ap_tip.contains("Diffraction limits: 100% \u{2264} f/7.9 \u{00B7} 4K \u{2264} f/14.0 \u{00B7} Web \u{2264} f/22.0"),
            "unexpected aperture tooltip: {ap_tip}"
        );
        let dof_tip = format_optics_dof_tooltip(&non_macro, true).expect("std dof tooltip");
        assert!(
            dof_tip.contains("flat-port UW (n=1.333)"),
            "dof_tip={dof_tip}"
        );
        assert!(
            dof_tip.contains("dome-port or air shots differ"),
            "dof_tip={dof_tip}"
        );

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
    fn focus_distance_value_uses_adaptive_precision() {
        assert_eq!(format_focus_distance_value(0.1944, false), "0.1944 m");
        assert_eq!(format_focus_distance_value(0.1944, true), "~0.1944 m");
        assert_eq!(format_focus_distance_value(0.3499, false), "0.3499 m");
        assert_eq!(format_focus_distance_value(0.35, false), "0.350 m");
        assert_eq!(format_focus_distance_value(0.5, false), "0.500 m");
        assert_eq!(format_focus_distance_value(0.9994, false), "0.999 m");
        assert_eq!(format_focus_distance_value(0.5, true), "~0.500 m");
        assert_eq!(format_focus_distance_value(1.0, false), "1.00 m");
        assert_eq!(format_focus_distance_value(7.37, false), "7.37 m");
        assert_eq!(format_focus_distance_value(7.37, true), "~7.37 m");
    }

    fn z8_mc50_test_input() -> optics::OpticsInput<'static> {
        optics::OpticsInput {
            vendor: rawpicker::meta::quirks::Vendor::Nikon,
            model: Some("NIKON Z 8"),
            lens_model: Some("NIKKOR Z MC 50mm f/2.8"),
            f_number: Some(14.0),
            sony_f_number_2: None,
            focal_length_mm: Some(50.0),
            focal_length_35mm: Some(50.0),
            sony_focus_position2: None,
            focus_distance_m: Some(0.1944),
            is_infinity: false,
            image_width_px: 8256,
            image_height_px: Some(5504),
            focal_plane_diagonal_mm: None,
            focal_plane_x_res_ppmm: None,
            sensor_pixel_pitch_um: None,
            olympus_effective_aperture_ratio: None,
            nikon_effective_max_aperture: None,
            nikon_nominal_max_aperture: None,
            nikon_lens_position_abs: None,
            nikon_focus_distance_range_width: None,
            medium: optics::Medium::Underwater,
            wet_lens: optics::WetLensDiopter::None,
            port: Some(optics::OpticalPort::Auto),
        }
    }

    #[test]
    fn nikon_focus_dist_tooltip_formats_lens_position_and_range_width() {
        let input = z8_mc50_test_input();
        let none_rep = optics::analyze_optics(&input).expect("none");
        assert_eq!(format_nikon_focus_dist_tooltip(&none_rep), None);
        let tiles = build_optics_metric_tiles(&none_rep, optics::WetLensDiopter::None);
        assert_eq!(tiles[0].tooltip, None);

        let both = optics::analyze_optics(&optics::OpticsInput {
            nikon_lens_position_abs: Some(5235),
            nikon_focus_distance_range_width: Some(2),
            ..input
        })
        .expect("both");
        assert_eq!(
            format_nikon_focus_dist_tooltip(&both).as_deref(),
            Some("Nikon Z LensPositionAbsolute: 5235 (range width: 2)")
        );

        let pos_only = optics::analyze_optics(&optics::OpticsInput {
            nikon_lens_position_abs: Some(-12),
            ..input
        })
        .expect("pos only");
        assert_eq!(
            format_nikon_focus_dist_tooltip(&pos_only).as_deref(),
            Some("Nikon Z LensPositionAbsolute: -12")
        );

        let width_only = optics::analyze_optics(&optics::OpticsInput {
            nikon_focus_distance_range_width: Some(3),
            ..input
        })
        .expect("width only");
        assert_eq!(
            format_nikon_focus_dist_tooltip(&width_only).as_deref(),
            Some("Nikon Z FocusDistanceRangeWidth: 3")
        );
    }

    #[test]
    fn z8_mc50_effective_max_aperture_tiles_show_precise_distance_and_derived_magnification() {
        let input = optics::OpticsInput {
            nikon_effective_max_aperture: Some(4.6886),
            nikon_nominal_max_aperture: Some(2.8),
            nikon_lens_position_abs: Some(5235),
            nikon_focus_distance_range_width: Some(2),
            ..z8_mc50_test_input()
        };
        let rep = optics::analyze_optics(&input).expect("z8 mc50");
        assert_eq!(
            rep.magnification_source,
            Some(optics::MagnificationSource::NikonEffectiveMaxAperture)
        );
        let tiles = build_optics_metric_tiles(&rep, optics::WetLensDiopter::None);

        assert_eq!(tiles[0].label, "Focus Dist.");
        assert_eq!(tiles[0].value, "0.1944 m");
        assert_eq!(
            tiles[0].tooltip.as_deref(),
            Some("Nikon Z LensPositionAbsolute: 5235 (range width: 2)")
        );

        // m ~ 0.6745 => 1:1.5 without the amber "~" estimate prefix.
        assert_eq!(tiles[1].label, "Magnification");
        assert_eq!(tiles[1].value, "1:1.5");
        assert_eq!(tiles[1].color, ui::theme::ON_SURFACE);
        assert_eq!(
            tiles[1].tooltip.as_deref(),
            Some("Derived from Nikon LensData effective max aperture ratio and lens pupil magnification")
        );

        assert_eq!(tiles[2].label, "Depth of Field");
        assert!(!tiles[2].value.starts_with('~'), "dof={}", tiles[2].value);
        assert!(tiles[2].value.ends_with(" mm"));
        let dof_tip = tiles[2].tooltip.as_deref().expect("dof tip");
        assert!(dof_tip.contains("Flat-port UW"), "dof_tip={dof_tip}");
        assert!(
            dof_tip.contains("Derived from Nikon LensData effective max aperture ratio"),
            "dof_tip={dof_tip}"
        );
        assert!(!dof_tip.contains("uncertainty"), "dof_tip={dof_tip}");

        // Wet lens keeps its own magnification tooltip and "~" distance prefix.
        let wet_tiles = build_optics_metric_tiles(&rep, optics::WetLensDiopter::Plus10);
        assert!(wet_tiles[0].value.starts_with("~0.1944"));
        assert!(wet_tiles[1]
            .tooltip
            .as_deref()
            .unwrap_or_default()
            .contains("Effective magnification combines"));

        // Without LensData apertures the legacy estimate path stays amber with "~".
        let est = optics::analyze_optics(&optics::OpticsInput {
            nikon_effective_max_aperture: None,
            nikon_nominal_max_aperture: None,
            ..input
        })
        .expect("estimated");
        assert_eq!(
            est.magnification_source,
            Some(optics::MagnificationSource::EstimatedFromFocusDistance)
        );
        let est_tiles = build_optics_metric_tiles(&est, optics::WetLensDiopter::None);
        assert!(est_tiles[1].value.starts_with("~1:"), "{}", est_tiles[1].value);
        assert_eq!(est_tiles[1].color, ui::theme::AMBER);
        assert!(est_tiles[1]
            .tooltip
            .as_deref()
            .unwrap_or_default()
            .contains("uncertainty"));
        assert_eq!(est_tiles[0].value, "0.1944 m");
    }

    #[test]
    fn optics_metric_tiles_cover_macro_fisheye_dome_edges_air_and_standard() {
        // Port combo display helper
        assert_eq!(
            port_combo_selected_text(
                optics::OpticalPort::Auto,
                optics::LensCategory::Wide { is_fisheye: true }
            ),
            "Auto (4.33\")"
        );
        assert_eq!(
            port_combo_selected_text(
                optics::OpticalPort::Auto,
                optics::LensCategory::Wide { is_fisheye: false }
            ),
            "Auto (7\")"
        );
        assert_eq!(
            port_combo_selected_text(
                optics::OpticalPort::Auto,
                optics::LensCategory::Standard
            ),
            "Auto (Flat)"
        );
        assert_eq!(
            port_combo_selected_text(
                optics::OpticalPort::Dome170mm,
                optics::LensCategory::Wide { is_fisheye: false }
            ),
            "7\" Dome"
        );

        let base = optics::OpticsInput {
            vendor: rawpicker::meta::quirks::Vendor::Nikon,
            model: Some("NIKON Z 8"),
            lens_model: Some("NIKKOR Z MC 105mm f/2.8 VR S"),
            f_number: Some(16.0),
            sony_f_number_2: None,
            focal_length_mm: Some(105.0),
            focal_length_35mm: Some(105.0),
            sony_focus_position2: None,
            focus_distance_m: Some(0.29),
            is_infinity: false,
            image_width_px: 8256,
            image_height_px: Some(5504),
            focal_plane_diagonal_mm: None,
            focal_plane_x_res_ppmm: None,
            sensor_pixel_pitch_um: None,
            olympus_effective_aperture_ratio: None,
            nikon_effective_max_aperture: None,
            nikon_nominal_max_aperture: None,
            nikon_lens_position_abs: None,
            nikon_focus_distance_range_width: None,
            medium: optics::Medium::Underwater,
            wet_lens: optics::WetLensDiopter::None,
            port: Some(optics::OpticalPort::Auto),
        };

        // 1. Macro keeps legacy tiles
        let macro_rep = optics::analyze_optics(&base).expect("macro");
        let macro_tiles = build_optics_metric_tiles(&macro_rep, optics::WetLensDiopter::None);
        assert_eq!(macro_tiles[0].label, "Focus Dist.");
        assert_eq!(macro_tiles[1].label, "Magnification");
        assert_eq!(macro_tiles[2].label, "Depth of Field");
        assert!(macro_tiles[2]
            .tooltip
            .as_deref()
            .unwrap()
            .contains("Flat-port UW"));

        // 2. Fisheye (Auto -> 110mm Dome)
        let fish_rep = optics::analyze_optics(&optics::OpticsInput {
            lens_model: Some("AF-S Fisheye NIKKOR 8-15mm f/3.5-4.5E ED"),
            f_number: Some(11.0),
            focal_length_mm: Some(15.0),
            focal_length_35mm: Some(15.0),
            focus_distance_m: Some(0.266),
            ..base
        })
        .expect("fisheye");
        let fish_tiles = build_optics_metric_tiles(&fish_rep, optics::WetLensDiopter::None);
        assert_eq!(fish_tiles[0].label, "UW Dist.");
        assert_eq!(fish_tiles[0].color, ui::theme::ON_SURFACE);
        assert!(fish_tiles[0].value.starts_with("~0."));
        assert!(fish_tiles[0]
            .tooltip
            .as_deref()
            .unwrap()
            .contains("0.27 m from sensor"));
        assert_eq!(fish_tiles[1].label, "DoF Range");
        assert!(fish_tiles[1]
            .tooltip
            .as_deref()
            .unwrap()
            .contains("lens-table pupil"));
        assert_eq!(fish_tiles[2].label, "Hyperfocal");
        assert!(fish_tiles[2]
            .tooltip
            .as_deref()
            .unwrap()
            .contains("Focus at ~"));

        // 3. PastDomeInfinity
        let past_inf_rep = optics::analyze_optics(&optics::OpticsInput {
            lens_model: Some("AF-S Fisheye NIKKOR 8-15mm f/3.5-4.5E ED"),
            f_number: Some(11.0),
            focal_length_mm: Some(15.0),
            focal_length_35mm: Some(15.0),
            focus_distance_m: Some(2.0),
            port: Some(optics::OpticalPort::Dome110mm),
            ..base
        })
        .expect("past inf");
        let past_inf_tiles =
            build_optics_metric_tiles(&past_inf_rep, optics::WetLensDiopter::None);
        assert_eq!(past_inf_tiles[0].label, "UW Dist.");
        assert_eq!(past_inf_tiles[0].value, "Past \u{221E}");
        assert_eq!(past_inf_tiles[0].color, ui::theme::AMBER);
        assert!(past_inf_tiles[0]
            .tooltip
            .as_deref()
            .unwrap()
            .contains("switch Port to Air"));
        assert_eq!(past_inf_tiles[1].value, "\u{2014}");
        assert!(past_inf_tiles[1]
            .tooltip
            .as_deref()
            .unwrap()
            .contains(
                "Focus distance lies past dome infinity \u{2014} switch Port to Air or a larger dome"
            ));

        // 4. InsideDome
        let inside_rep = optics::analyze_optics(&optics::OpticsInput {
            lens_model: Some("AF-S Fisheye NIKKOR 8-15mm f/3.5-4.5E ED"),
            f_number: Some(11.0),
            focal_length_mm: Some(15.0),
            focal_length_35mm: Some(15.0),
            focus_distance_m: Some(0.16),
            port: Some(optics::OpticalPort::Dome230mm),
            ..base
        })
        .expect("inside dome");
        let inside_tiles = build_optics_metric_tiles(&inside_rep, optics::WetLensDiopter::None);
        assert_eq!(inside_tiles[0].label, "UW Dist.");
        assert_eq!(inside_tiles[0].value, "< Dome");
        assert_eq!(inside_tiles[0].color, ui::theme::AMBER);
        assert!(inside_tiles[0]
            .tooltip
            .as_deref()
            .unwrap()
            .contains("inside the dome radius"));
        assert_eq!(inside_tiles[1].value, "\u{2014}");

        // 5. Air
        let air_rep = optics::analyze_optics(&optics::OpticsInput {
            lens_model: Some("AF-S Fisheye NIKKOR 8-15mm f/3.5-4.5E ED"),
            f_number: Some(11.0),
            focal_length_mm: Some(15.0),
            focal_length_35mm: Some(15.0),
            focus_distance_m: Some(0.266),
            port: Some(optics::OpticalPort::Air),
            ..base
        })
        .expect("air");
        let air_tiles = build_optics_metric_tiles(&air_rep, optics::WetLensDiopter::None);
        assert_eq!(air_tiles[0].label, "Focus Dist.");
        assert_eq!(air_tiles[0].value, "~0.27 m");
        assert!(air_tiles[1].tooltip.as_deref().unwrap().contains("Port: Air"));

        // 6. Standard (Auto -> Flat UW)
        let std_rep = optics::analyze_optics(&optics::OpticsInput {
            lens_model: Some("NIKKOR Z 24-50mm f/4-6.3"),
            f_number: Some(6.3),
            focal_length_mm: Some(50.0),
            focal_length_35mm: Some(50.0),
            focus_distance_m: Some(7.37),
            port: Some(optics::OpticalPort::Auto),
            ..base
        })
        .expect("standard");
        let std_tiles = build_optics_metric_tiles(&std_rep, optics::WetLensDiopter::None);
        assert_eq!(std_tiles[0].label, "UW Dist.");
        assert_eq!(std_tiles[1].label, "DoF Range");
        assert_eq!(std_tiles[2].label, "Hyperfocal");
        assert!(std_tiles[1]
            .tooltip
            .as_deref()
            .unwrap()
            .contains("generic pupil"));

        // 7. Adaptive distance formatting near dome asymptote
        assert_eq!(format_metric_m(0.454), "0.45");
        assert_eq!(format_metric_m(9.94), "9.94");
        assert_eq!(format_metric_m(54.45), "54.5");
        assert_eq!(format_metric_m(219.9), "220");

        let large_w = optics::WideDofReport {
            port: optics::ResolvedPort::Dome { diameter_mm: 110.0 },
            is_auto_port: false,
            focus_distance: Some(optics::WideFocusDistance::FiniteM(54.45)),
            virtual_image_sensor_m: Some(0.3245),
            virtual_image_dome_m: Some(0.1645),
            dome_infinity_sensor_m: Some(0.3252),
            near_m: Some(0.45),
            far_m: Some(219.9),
            hyperfocal_m: 123.4,
            hyperfocal_near_m: 12.34,
            used_lens_table: true,
        };
        assert_eq!(format_wide_focus_tile(&large_w).value, "~54.5 m");
        assert_eq!(
            format_wide_dof_range_tile(&fish_rep, &large_w).value,
            "~0.45\u{2013}220m"
        );
        assert_eq!(format_wide_hyperfocal_tile(&large_w).value, "~123 m");

        // 8. Viewport top-left lens-category badge styles
        for (cat, expected_fg) in [
            (optics::LensCategory::Macro, ui::theme::PRIMARY),
            (
                optics::LensCategory::Wide { is_fisheye: true },
                ui::theme::OLYMPUS_CYAN,
            ),
            (
                optics::LensCategory::Wide { is_fisheye: false },
                ui::theme::SHARP_PEAK,
            ),
            (
                optics::LensCategory::Standard,
                ui::theme::ON_SURFACE_VARIANT,
            ),
        ] {
            let (bg, fg, border) = optics_category_badge_style(cat);
            assert_eq!(fg, expected_fg);
            assert!(bg.a() >= 200, "viewport badge bg must stay readable over bright photos");
            assert!(border.width >= 1.0);
        }
    }

    #[test]
    fn parse_tone_input_handles_units_clamping_and_invalid_strings() {
        // Temp (Kelvin)
        assert_eq!(parse_tone_input(ToneInputField::Temp, "5600"), Some(5600.0));
        assert_eq!(
            parse_tone_input(ToneInputField::Temp, "5600K"),
            Some(5600.0)
        );
        assert_eq!(
            parse_tone_input(ToneInputField::Temp, " 5600 k "),
            Some(5600.0)
        );
        assert_eq!(
            parse_tone_input(ToneInputField::Temp, "5500.6"),
            Some(5501.0)
        );
        assert_eq!(
            parse_tone_input(ToneInputField::Temp, "500"),
            Some(wb::WB_TEMP_MIN_K)
        );
        assert_eq!(
            parse_tone_input(ToneInputField::Temp, "99999K"),
            Some(wb::WB_TEMP_MAX_K)
        );

        // Exposure (EV)
        assert_eq!(
            parse_tone_input(ToneInputField::Exposure, "+0.35"),
            Some(0.35)
        );
        assert_eq!(
            parse_tone_input(ToneInputField::Exposure, "-1.25 EV"),
            Some(-1.25)
        );
        assert_eq!(
            parse_tone_input(ToneInputField::Exposure, "0.333ev"),
            Some(0.33)
        );
        assert_eq!(
            parse_tone_input(ToneInputField::Exposure, "-0.00"),
            Some(0.0)
        );
        assert_eq!(parse_tone_input(ToneInputField::Exposure, "9.0"), Some(5.0));
        assert_eq!(
            parse_tone_input(ToneInputField::Exposure, "-9.0"),
            Some(-5.0)
        );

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
        for bad in [
            "",
            "   ",
            "K",
            "EV",
            "abc",
            "NaN",
            "inf",
            "-inf",
            "5000\u{2103}",
        ] {
            assert_eq!(
                parse_tone_input(ToneInputField::Temp, bad),
                None,
                "bad={bad}"
            );
            assert_eq!(
                parse_tone_input(ToneInputField::Exposure, bad),
                None,
                "bad={bad}"
            );
            assert_eq!(
                parse_tone_input(ToneInputField::Contrast, bad),
                None,
                "bad={bad}"
            );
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
            decode::flat_matrix_to_3x3(&flat),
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
            decode::flat_matrix_to_3x3(&flat12),
            Some([[1.0, 2.0, 3.0], [4.0, 5.0, 6.0], [7.0, 8.0, 9.0]])
        );

        // Reject short slices and non-finite entries
        assert_eq!(decode::flat_matrix_to_3x3(&flat[..8]), None);
        assert_eq!(decode::flat_matrix_to_3x3(&[]), None);
        let mut with_nan = flat;
        with_nan[4] = f32::NAN;
        assert_eq!(decode::flat_matrix_to_3x3(&with_nan), None);
        let mut with_inf = flat;
        with_inf[8] = f32::INFINITY;
        assert_eq!(decode::flat_matrix_to_3x3(&with_inf), None);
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
                1, 2, 0, 255, 0, 2, 0, 255, 1, 1, 0, 255, 0, 1, 0, 255, 1, 0, 0, 255, 0, 0, 0, 255,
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

    #[test]
    fn effective_color_mode_covers_all_combinations() {
        assert_eq!(effective_color_mode(false, false), DevelopColorMode::Linear);
        assert_eq!(effective_color_mode(false, true), DevelopColorMode::Dcp);
        assert_eq!(effective_color_mode(true, false), DevelopColorMode::CubeLut);
        assert_eq!(effective_color_mode(true, true), DevelopColorMode::Auto);
    }

    #[test]
    fn resolve_active_pipeline_covers_all_five_modes_and_fallbacks() {
        assert_eq!(
            resolve_active_pipeline(false, false, false, None),
            ActivePipelineKind::Linear
        );
        assert_eq!(
            resolve_active_pipeline(true, false, false, None),
            ActivePipelineKind::Linear
        );
        assert_eq!(
            resolve_active_pipeline(true, true, false, None),
            ActivePipelineKind::Dcp
        );
        assert_eq!(
            resolve_active_pipeline(false, true, true, Some(CubeInputSpace::Srgb)),
            ActivePipelineKind::LinearPlusSrgbLut
        );
        assert_eq!(
            resolve_active_pipeline(true, false, true, Some(CubeInputSpace::Srgb)),
            ActivePipelineKind::LinearPlusSrgbLut
        );
        assert_eq!(
            resolve_active_pipeline(true, true, true, Some(CubeInputSpace::Srgb)),
            ActivePipelineKind::DcpPlusSrgbLut
        );
        assert_eq!(
            resolve_active_pipeline(true, true, true, Some(CubeInputSpace::CameraRaw)),
            ActivePipelineKind::CameraRawLut
        );
        assert_eq!(
            resolve_active_pipeline(true, true, true, None),
            ActivePipelineKind::Dcp
        );
    }

    #[test]
    fn apply_dcp_selection_transition_handles_off_dead_clicks_and_srgb_stacking() {
        // 1. Clicking Off disables DCP while leaving sRGB LUT untouched
        let (mut dcp, mut lut) = (true, true);
        assert!(apply_dcp_selection_transition(
            &mut dcp,
            &mut lut,
            DcpDropdownAction::Off,
            false,
        ));
        assert!(!dcp);
        assert!(lut);

        // 2. Clicking Auto while raw_use_dcp == false re-enables DCP (no dead click!)
        let (mut dcp, mut lut) = (false, false);
        assert!(apply_dcp_selection_transition(
            &mut dcp,
            &mut lut,
            DcpDropdownAction::SelectAuto,
            false,
        ));
        assert!(dcp);
        assert!(!lut);

        // 3. Re-clicking already-selected manual DCP while raw_use_dcp == false re-enables DCP and preserves sRGB LUT
        let (mut dcp, mut lut) = (false, true);
        assert!(apply_dcp_selection_transition(
            &mut dcp,
            &mut lut,
            DcpDropdownAction::SelectManual,
            false,
        ));
        assert!(dcp);
        assert!(lut);

        // 4. Selecting Auto or Manual DCP while Camera-RAW LUT is active disables LUT and enables DCP
        let (mut dcp, mut lut) = (true, true);
        assert!(apply_dcp_selection_transition(
            &mut dcp,
            &mut lut,
            DcpDropdownAction::SelectAuto,
            true,
        ));
        assert!(dcp);
        assert!(!lut);

        // 5. Clicking Auto when DCP is already on and sRGB LUT is active leaves both enabled
        let (mut dcp, mut lut) = (true, true);
        assert!(!apply_dcp_selection_transition(
            &mut dcp,
            &mut lut,
            DcpDropdownAction::SelectAuto,
            false,
        ));
        assert!(dcp);
        assert!(lut);
    }

    #[test]
    fn strip_and_compact_dcp_names_cover_all_vendors_and_edge_cases() {
        assert_eq!(
            strip_camera_prefix_from_dcp_stem(
                "NIKON Z 8 Camera Standard",
                Some("NIKON CORPORATION"),
                Some("NIKON Z 8"),
            ),
            "Camera Standard"
        );
        assert_eq!(
            strip_camera_prefix_from_dcp_stem(
                "Sony ILCE-7RM5 Camera FL v4",
                Some("SONY"),
                Some("ILCE-7RM5"),
            ),
            "Camera FL v4"
        );
        assert_eq!(
            strip_camera_prefix_from_dcp_stem(
                "Canon EOS R5 Camera Faithful",
                Some("Canon"),
                Some("Canon EOS R5"),
            ),
            "Camera Faithful"
        );
        assert_eq!(
            strip_camera_prefix_from_dcp_stem(
                "OM Digital Solutions OM-1 Camera Natural",
                Some("OM System"),
                Some("OM-1"),
            ),
            "Camera Natural"
        );
        assert_eq!(
            strip_camera_prefix_from_dcp_stem(
                "OM System OM-1 Camera Muted",
                Some("OM Digital Solutions"),
                Some("OM-1"),
            ),
            "Camera Muted"
        );
        assert_eq!(
            strip_camera_prefix_from_dcp_stem(
                "NIKON Z 8 Adobe Standard",
                Some("NIKON CORPORATION"),
                Some("NIKON Z 8"),
            ),
            "Adobe Standard"
        );
        // Custom name with no camera prefix stays intact
        assert_eq!(
            strip_camera_prefix_from_dcp_stem(
                "My Custom PC",
                Some("NIKON CORPORATION"),
                Some("NIKON Z 8"),
            ),
            "My Custom PC"
        );
        // Stem equal to prefix with no remainder must not become empty
        assert_eq!(
            strip_camera_prefix_from_dcp_stem(
                "NIKON Z 8",
                Some("NIKON CORPORATION"),
                Some("NIKON Z 8"),
            ),
            "NIKON Z 8"
        );

        assert_eq!(
            compact_dcp_pill_name(
                "NIKON Z 8 Camera Standard",
                Some("NIKON CORPORATION"),
                Some("NIKON Z 8"),
            ),
            "Standard"
        );
        assert_eq!(
            compact_dcp_pill_name(
                "Sony ILCE-7RM5 Camera FL v4",
                Some("SONY"),
                Some("ILCE-7RM5"),
            ),
            "FL"
        );
        assert_eq!(
            compact_dcp_pill_name(
                "Canon EOS R5 Camera Faithful",
                Some("Canon"),
                Some("Canon EOS R5"),
            ),
            "Faithful"
        );
        assert_eq!(
            compact_dcp_pill_name(
                "OM Digital Solutions OM-1 Camera Natural",
                Some("OM System"),
                Some("OM-1"),
            ),
            "Natural"
        );
        // Adobe Standard keeps "Adobe " intact
        assert_eq!(
            compact_dcp_pill_name(
                "NIKON Z 8 Adobe Standard",
                Some("NIKON CORPORATION"),
                Some("NIKON Z 8"),
            ),
            "Adobe Standard"
        );
    }

    #[test]
    fn reconcile_lut_selection_coerces_missing_or_none_to_off() {
        assert_eq!(reconcile_lut_selection(true, None), (false, None));
        assert_eq!(
            reconcile_lut_selection(
                true,
                Some(PersistedLutSelection::GlobalSrgb {
                    path: PathBuf::from("/nonexistent/rawpicker_missing_lut_12345.cube"),
                }),
            ),
            (false, None)
        );

        let tmp = std::env::temp_dir().join(format!(
            "rawpicker_reconcile_lut_{}.cube",
            std::process::id()
        ));
        fs::write(&tmp, "LUT_3D_SIZE 2\n").unwrap();
        let (enabled, sel) = reconcile_lut_selection(
            true,
            Some(PersistedLutSelection::GlobalSrgb { path: tmp.clone() }),
        );
        assert!(enabled);
        assert_eq!(sel, Some(LutSelection::GlobalSrgb(tmp.clone())));

        let (enabled_off, sel_off) = reconcile_lut_selection(
            false,
            Some(PersistedLutSelection::CameraRaw {
                model_key: "nikon:z8".to_string(),
                path: tmp.clone(),
            }),
        );
        assert!(!enabled_off);
        assert_eq!(
            sel_off,
            Some(LutSelection::CameraRaw {
                model_key: "nikon:z8".to_string(),
                path: tmp.clone(),
            })
        );
        let _ = fs::remove_file(&tmp);
    }

    #[test]
    fn format_dcp_library_error_guides_permission_denied() {
        let root = Path::new("/opt/rawpicker/profiles");
        let msg = format_dcp_library_error("Permission denied (os error 13)", root);
        assert!(msg.contains("RAWPICKER_PROFILES"));
        assert!(msg.contains("index.tsv"));

        let other = format_dcp_library_error("Corrupt header", root);
        assert_eq!(other, "Corrupt header");
    }

    #[test]
    fn dcp_modal_drain_normal_completion_and_immediate_drop_clears_busy_and_error() {
        let root = PathBuf::from("/tmp/rawpicker_profiles_test");

        // 1. ScanFinished + immediate sender drop should not trigger crash error and should clear prior error.
        let (tx, rx) = mpsc::channel();
        let mut modal = DcpModalState {
            scanning: true,
            error_message: Some("stale error".to_string()),
            rx: Some(rx),
            ..Default::default()
        };
        tx.send(DcpWorkerEvent::ScanFinished {
            root: root.clone(),
            stats: Some((2, 5)),
            adobe_sources: Vec::new(),
        })
        .unwrap();
        drop(tx);
        let updates = modal.drain_worker_events();
        assert!(!modal.is_busy());
        assert!(modal.rx.is_none());
        assert_eq!(modal.error_message, None);
        assert_eq!(modal.library_stats, Some((2, 5)));
        assert_eq!(updates.len(), 1);
        assert_eq!(updates[0].stats, Some((2, 5)));
        assert!(updates[0].only_if_stats_changed);

        // 2. ImportFinished(Ok) + immediate sender drop should clear importing, progress, and stale error.
        let (tx, rx) = mpsc::channel();
        let mut modal = DcpModalState {
            importing: true,
            progress: Some(ImportProgress::default()),
            error_message: Some("stale error".to_string()),
            rx: Some(rx),
            ..Default::default()
        };
        tx.send(DcpWorkerEvent::ImportFinished {
            root: root.clone(),
            result: Ok(ImportSummary {
                copied: 3,
                vendors: 1,
                models: 2,
                ..Default::default()
            }),
            stats: Some((1, 2)),
        })
        .unwrap();
        drop(tx);
        let updates = modal.drain_worker_events();
        assert!(!modal.is_busy());
        assert!(modal.rx.is_none());
        assert!(modal.progress.is_none());
        assert_eq!(modal.error_message, None);
        assert!(modal.info_message.as_deref().unwrap().contains("3 copied"));
        assert_eq!(updates.len(), 1);
        assert!(updates[0].suggest_auto_enable);
        assert!(!updates[0].only_if_stats_changed);

        // 3. RebuildFinished(Ok) + immediate sender drop should clear rebuilding and stale error.
        let (tx, rx) = mpsc::channel();
        let mut modal = DcpModalState {
            rebuilding: true,
            error_message: Some("stale error".to_string()),
            rx: Some(rx),
            ..Default::default()
        };
        tx.send(DcpWorkerEvent::RebuildFinished {
            root: root.clone(),
            result: Ok((3, 12)),
        })
        .unwrap();
        drop(tx);
        let updates = modal.drain_worker_events();
        assert!(!modal.is_busy());
        assert!(modal.rx.is_none());
        assert_eq!(modal.error_message, None);
        assert_eq!(modal.library_stats, Some((3, 12)));
        assert_eq!(updates.len(), 1);
        assert!(!updates[0].only_if_stats_changed);

        // 4. ImportFinished(Err) + immediate sender drop preserves specific error instead of generic crash message.
        let (tx, rx) = mpsc::channel();
        let mut modal = DcpModalState {
            importing: true,
            rx: Some(rx),
            ..Default::default()
        };
        tx.send(DcpWorkerEvent::ImportFinished {
            root,
            result: Err("Corrupt source".to_string()),
            stats: None,
        })
        .unwrap();
        drop(tx);
        let updates = modal.drain_worker_events();
        assert!(!modal.is_busy());
        assert!(modal.rx.is_none());
        assert_eq!(modal.error_message.as_deref(), Some("Corrupt source"));
        assert!(updates.is_empty());
    }

    #[test]
    fn dcp_modal_drain_abrupt_disconnect_without_terminal_event_reports_crash() {
        let (tx, rx) = mpsc::channel();
        let mut modal = DcpModalState {
            importing: true,
            progress: Some(ImportProgress::default()),
            rx: Some(rx),
            ..Default::default()
        };
        tx.send(DcpWorkerEvent::ImportProgress(ImportProgress {
            scanned: 5,
            total: 5,
            processed: 2,
            copied: 1,
            ..Default::default()
        }))
        .unwrap();
        drop(tx);

        let updates = modal.drain_worker_events();
        assert!(updates.is_empty());
        assert!(!modal.is_busy());
        assert!(modal.rx.is_none());
        assert!(modal.progress.is_none());
        assert_eq!(
            modal.error_message.as_deref(),
            Some("DCP worker stopped unexpectedly.")
        );
    }

    #[test]
    fn pop_next_decode_outcome_preempts_queued_low_items() {
        let make_outcome = |name: &str, priority: DecodePriority, tag: u64| DecodeOutcome {
            path: PathBuf::from(name),
            priority,
            generation: 1,
            tag,
            from_cpu_lru: false,
            result: Err("stub".to_string()),
        };

        let mut pending = VecDeque::new();
        pending.push_back(make_outcome("low1.nef", DecodePriority::Low, 1));
        pending.push_back(make_outcome("low2.nef", DecodePriority::Low, 2));
        pending.push_back(make_outcome("high1.nef", DecodePriority::High, 3));
        pending.push_back(make_outcome("low3.nef", DecodePriority::Low, 4));
        pending.push_back(make_outcome("high2.nef", DecodePriority::High, 5));

        let first = pop_next_decode_outcome(&mut pending).unwrap();
        assert_eq!(first.tag, 3);
        assert_eq!(first.priority, DecodePriority::High);

        let second = pop_next_decode_outcome(&mut pending).unwrap();
        assert_eq!(second.tag, 5);
        assert_eq!(second.priority, DecodePriority::High);

        let third = pop_next_decode_outcome(&mut pending).unwrap();
        assert_eq!(third.tag, 1);
        assert_eq!(third.priority, DecodePriority::Low);

        let fourth = pop_next_decode_outcome(&mut pending).unwrap();
        assert_eq!(fourth.tag, 2);

        let fifth = pop_next_decode_outcome(&mut pending).unwrap();
        assert_eq!(fifth.tag, 4);

        assert!(pop_next_decode_outcome(&mut pending).is_none());
    }

    #[test]
    fn pick_ui_cache_victim_protects_gpu_resident_slots() {
        let files: Vec<PathBuf> = (0..10)
            .map(|i| PathBuf::from(format!("img_{i}.nef")))
            .collect();
        let selected_idx = Some(5);

        // Even though index 0 is much farther from selected (5) than index 4 (which is in [-1..=2]),
        // index 0 is GPU-resident and must be protected ahead of non-GPU index 4.
        let cached = vec![files[0].as_path(), files[4].as_path(), files[9].as_path()];
        let victim = pick_ui_cache_victim(&cached, &files, selected_idx, |p| {
            p == files[0].as_path() || p == files[9].as_path()
        });
        assert_eq!(victim, Some(1));

        // When no GPU-resident distinction separates non-GPU entries, evict the farthest unprotected one.
        let victim_non_gpu = pick_ui_cache_victim(&cached, &files, selected_idx, |p| {
            p == files[0].as_path()
        });
        assert_eq!(victim_non_gpu, Some(2));
    }
}
