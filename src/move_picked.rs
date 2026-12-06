//! Batch organizer for moving/copying Picked RAW files (and companions) into
//! `_Picked_RAWs/` with automatic Nikon Z8/Z9 `-1` LSB black-level fix export.

use std::collections::{HashMap, HashSet};
use std::fs::{self, File, OpenOptions};
use std::io::{self, ErrorKind, Read, Write};
use std::path::{Path, PathBuf};
use std::process::Command;
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::thread;
use std::time::Duration;

use sha2::{Digest, Sha256};

use crate::black_level_fix::{self, BLACK_LEVEL_DEFAULT};
use crate::meta;
use crate::nef_writer;
use crate::prefs::{CollisionPolicy, MoveMode};
use crate::triage::{load_folder_triage, save_folder_triage, TriageMark};

/// Subfolder inside the opened directory receiving organized Picked RAWs.
pub const PICKED_SUBFOLDER_NAME: &str = "_Picked_RAWs";

const RETRY_DELAYS_MS: [u64; 5] = [50, 100, 200, 400, 800];
const COPY_BUF_SIZE: usize = 1024 * 1024;
static TEMP_FILE_SEQ: AtomicU64 = AtomicU64::new(1);

/// Returns `true` if `folder`'s final component matches [`PICKED_SUBFOLDER_NAME`] (case-insensitive).
pub fn is_already_picked_subfolder(folder: &Path) -> bool {
    folder
        .file_name()
        .and_then(|s| s.to_str())
        .is_some_and(|name| name.eq_ignore_ascii_case(PICKED_SUBFOLDER_NAME))
}

fn is_raw_or_dng_ext(ext: &str) -> bool {
    ext.eq_ignore_ascii_case("nef")
        || ext.eq_ignore_ascii_case("arw")
        || ext.eq_ignore_ascii_case("cr2")
        || ext.eq_ignore_ascii_case("cr3")
        || ext.eq_ignore_ascii_case("orf")
        || ext.eq_ignore_ascii_case("dng")
}

fn is_raw_or_dng_path(path: &Path) -> bool {
    path.extension()
        .and_then(|e| e.to_str())
        .is_some_and(is_raw_or_dng_ext)
}

fn has_ext_ascii_case(path: &Path, target_ext: &str) -> bool {
    path.extension()
        .and_then(|e| e.to_str())
        .is_some_and(|ext| ext.eq_ignore_ascii_case(target_ext))
}

fn file_name_string(path: &Path) -> String {
    path.file_name()
        .and_then(|s| s.to_str())
        .unwrap_or("unknown")
        .to_string()
}

/// Result of a single-pass scan of `source_folder` for sidecars and paired JPEGs.
#[derive(Debug, Clone, Default)]
pub struct CompanionScan {
    pub sidecars_by_raw: HashMap<PathBuf, Vec<PathBuf>>,
    pub paired_jpgs_by_raw: HashMap<PathBuf, Vec<PathBuf>>,
    pub sidecar_count: usize,
    pub paired_jpg_count: usize,
    pub shared_stem_skipped_count: usize,
}

/// Scans `source_folder` once to associate sidecars (`.xmp`, `.dop`) and paired JPEGs
/// (`.jpg`, `.jpeg`) with `picked_raws`.
///
/// Exact-filename matches (`{filename}.xmp`, `{filename}.dop`) are never blocked by
/// shared stems. Stem matches (`{stem}.*`) are skipped in [`MoveMode::Move`] when any
/// non-picked RAW/DNG file on disk shares the same stem.
pub fn scan_companions(
    source_folder: &Path,
    picked_raws: &[PathBuf],
    mode: MoveMode,
) -> Result<CompanionScan, String> {
    let mut picked_names_lower: HashSet<String> = HashSet::with_capacity(picked_raws.len());
    let mut exact_sidecar_targets: HashMap<String, PathBuf> =
        HashMap::with_capacity(picked_raws.len() * 2);
    let mut stem_targets: HashMap<String, Vec<PathBuf>> = HashMap::with_capacity(picked_raws.len());

    for raw in picked_raws {
        let Some(name_str) = raw.file_name().and_then(|s| s.to_str()) else {
            continue;
        };
        let name_lower = name_str.to_ascii_lowercase();
        picked_names_lower.insert(name_lower.clone());
        exact_sidecar_targets.insert(format!("{name_lower}.xmp"), raw.clone());
        exact_sidecar_targets.insert(format!("{name_lower}.dop"), raw.clone());
        if let Some(stem_lower) = raw
            .file_stem()
            .and_then(|s| s.to_str())
            .filter(|s| !s.is_empty())
            .map(|s| s.to_ascii_lowercase())
        {
            stem_targets
                .entry(stem_lower)
                .or_default()
                .push(raw.clone());
        }
    }

    let entries = fs::read_dir(source_folder)
        .map_err(|e| format!("Failed to scan folder '{}': {e}", source_folder.display()))?;

    let mut dir_files: Vec<(String, PathBuf)> = Vec::new();
    for entry_res in entries {
        let Ok(entry) = entry_res else {
            continue;
        };
        let path = entry.path();
        let is_file = match entry.file_type() {
            Ok(ft) if ft.is_file() => true,
            Ok(ft) if ft.is_dir() => false,
            _ => path.is_file(),
        };
        if !is_file {
            continue;
        }
        if let Some(name) = path.file_name().and_then(|s| s.to_str()) {
            dir_files.push((name.to_ascii_lowercase(), path));
        }
    }

    let mut non_picked_raw_stems: HashSet<String> = HashSet::new();
    for (name_lower, path) in &dir_files {
        if is_raw_or_dng_path(path) && !picked_names_lower.contains(name_lower) {
            if let Some(stem_lower) = path
                .file_stem()
                .and_then(|s| s.to_str())
                .filter(|s| !s.is_empty())
                .map(|s| s.to_ascii_lowercase())
            {
                non_picked_raw_stems.insert(stem_lower);
            }
        }
    }

    let mut scan = CompanionScan::default();
    let mut counted_sidecars: HashSet<String> = HashSet::new();
    let mut counted_jpgs: HashSet<String> = HashSet::new();

    for (name_lower, path) in dir_files {
        if picked_names_lower.contains(&name_lower) {
            continue;
        }

        // Exact-filename sidecars ({filename}.xmp, {filename}.dop) are never blocked by shared stems.
        if let Some(raw_path) = exact_sidecar_targets.get(&name_lower) {
            scan.sidecars_by_raw
                .entry(raw_path.clone())
                .or_default()
                .push(path);
            if counted_sidecars.insert(name_lower) {
                scan.sidecar_count += 1;
            }
            continue;
        }

        let Some(ext) = path.extension().and_then(|s| s.to_str()) else {
            continue;
        };
        let is_sidecar = ext.eq_ignore_ascii_case("xmp") || ext.eq_ignore_ascii_case("dop");
        let is_jpg = ext.eq_ignore_ascii_case("jpg") || ext.eq_ignore_ascii_case("jpeg");
        if !is_sidecar && !is_jpg {
            continue;
        }

        let Some(stem_lower) = path
            .file_stem()
            .and_then(|s| s.to_str())
            .filter(|s| !s.is_empty())
            .map(|s| s.to_ascii_lowercase())
        else {
            continue;
        };

        let Some(matching_raws) = stem_targets.get(&stem_lower) else {
            continue;
        };

        if mode == MoveMode::Move && non_picked_raw_stems.contains(&stem_lower) {
            scan.shared_stem_skipped_count += 1;
            continue;
        }

        let targets: &[PathBuf] = match mode {
            // In Move mode, assign a stem-matched companion to one picked RAW so it is never moved twice.
            MoveMode::Move => &matching_raws[..1],
            MoveMode::Copy => matching_raws.as_slice(),
        };

        if is_sidecar {
            for raw_path in targets {
                scan.sidecars_by_raw
                    .entry(raw_path.clone())
                    .or_default()
                    .push(path.clone());
            }
            if counted_sidecars.insert(name_lower) {
                scan.sidecar_count += 1;
            }
        } else {
            for raw_path in targets {
                scan.paired_jpgs_by_raw
                    .entry(raw_path.clone())
                    .or_default()
                    .push(path.clone());
            }
            if counted_jpgs.insert(name_lower) {
                scan.paired_jpg_count += 1;
            }
        }
    }

    Ok(scan)
}

fn split_stem_and_ext(file_name: &str) -> (&str, &str) {
    let Some(dot2) = file_name.rfind('.') else {
        return (file_name, "");
    };
    if dot2 == 0 {
        return (file_name, "");
    }
    let outer_ext = &file_name[dot2 + 1..];
    if outer_ext.eq_ignore_ascii_case("dop") || outer_ext.eq_ignore_ascii_case("xmp") {
        let before_outer = &file_name[..dot2];
        if let Some(dot1) = before_outer.rfind('.') {
            if dot1 > 0 {
                let inner_ext = &before_outer[dot1 + 1..];
                if is_raw_or_dng_ext(inner_ext) {
                    return (&file_name[..dot1], &file_name[dot1..]);
                }
            }
        }
    }
    (&file_name[..dot2], &file_name[dot2..])
}

/// Resolves the destination path inside `dest_dir` without ever overwriting an existing file.
pub fn resolve_dest_path(
    dest_dir: &Path,
    file_name: &str,
    collision: CollisionPolicy,
) -> Result<Option<PathBuf>, String> {
    let candidate = dest_dir.join(file_name);
    match candidate.try_exists() {
        Ok(false) => return Ok(Some(candidate)),
        Ok(true) => {}
        Err(e) => {
            return Err(format!(
                "Failed to inspect destination '{}': {e}",
                candidate.display()
            ));
        }
    }

    match collision {
        CollisionPolicy::Skip => Ok(None),
        CollisionPolicy::AutoRename => {
            let (stem, suffix) = split_stem_and_ext(file_name);
            for n in 1u32..=100_000 {
                let renamed = format!("{stem}_{n}{suffix}");
                let next_path = dest_dir.join(renamed);
                match next_path.try_exists() {
                    Ok(false) => return Ok(Some(next_path)),
                    Ok(true) => continue,
                    Err(e) => {
                        return Err(format!(
                            "Failed to inspect destination '{}': {e}",
                            next_path.display()
                        ));
                    }
                }
            }
            Err(format!("Too many filename collisions for '{file_name}'"))
        }
    }
}

/// Computes the aligned companion filename for a BL-fixed exported NEF.
///
/// Examples for `orig_raw_src = DSC_0001.NEF` and `exported_raw_filename = DSC_0001_BLFixed.NEF`:
/// - `DSC_0001.NEF.dop` -> `DSC_0001_BLFixed.NEF.dop`
/// - `DSC_0001.NEF.xmp` -> `DSC_0001_BLFixed.NEF.xmp`
/// - `DSC_0001.xmp` -> `DSC_0001_BLFixed.xmp`
/// - `DSC_0001.JPG` -> `DSC_0001_BLFixed.JPG`
pub fn aligned_companion_filename(
    companion_src: &Path,
    orig_raw_src: &Path,
    exported_raw_filename: &str,
) -> String {
    let comp_name = companion_src
        .file_name()
        .and_then(|s| s.to_str())
        .unwrap_or("");
    let orig_raw_name = orig_raw_src
        .file_name()
        .and_then(|s| s.to_str())
        .unwrap_or("");

    if !orig_raw_name.is_empty() && comp_name.len() > orig_raw_name.len() + 1 {
        if let Some(prefix) = comp_name.get(..orig_raw_name.len()) {
            if prefix.eq_ignore_ascii_case(orig_raw_name)
                && comp_name.as_bytes().get(orig_raw_name.len()) == Some(&b'.')
            {
                if let Some(ext) = comp_name.get(orig_raw_name.len() + 1..) {
                    return format!("{exported_raw_filename}.{ext}");
                }
            }
        }
    }

    let exported_stem = Path::new(exported_raw_filename)
        .file_stem()
        .and_then(|s| s.to_str())
        .filter(|s| !s.is_empty())
        .unwrap_or(exported_raw_filename);

    if let Some(comp_ext) = companion_src.extension().and_then(|s| s.to_str()) {
        format!("{exported_stem}.{comp_ext}")
    } else {
        comp_name.to_string()
    }
}

fn is_transient_lock_error(err: &io::Error) -> bool {
    #[cfg(windows)]
    let win_lock = matches!(err.raw_os_error(), Some(5 | 32 | 33));
    #[cfg(not(windows))]
    let win_lock = false;
    err.kind() == ErrorKind::PermissionDenied || win_lock
}

fn is_cross_device_error(err: &io::Error) -> bool {
    #[cfg(unix)]
    if err.raw_os_error() == Some(18) {
        return true;
    }
    #[cfg(windows)]
    if err.raw_os_error() == Some(17) {
        return true;
    }
    let msg = err.to_string().to_ascii_lowercase();
    msg.contains("cross-device") || msg.contains("different file system")
}

fn make_unique_temp_path(target: &Path) -> PathBuf {
    let base = target
        .file_name()
        .and_then(|s| s.to_str())
        .unwrap_or("file");
    let pid = std::process::id();
    let seq = TEMP_FILE_SEQ.fetch_add(1, Ordering::Relaxed);
    target.with_file_name(format!(".{base}.{pid}.{seq}.rawpicker.tmp"))
}

fn rename_with_retry(src: &Path, dst: &Path) -> io::Result<()> {
    for &delay_ms in &RETRY_DELAYS_MS {
        match fs::rename(src, dst) {
            Ok(()) => return Ok(()),
            Err(e) if is_transient_lock_error(&e) => {
                thread::sleep(Duration::from_millis(delay_ms));
            }
            Err(e) => return Err(e),
        }
    }
    fs::rename(src, dst)
}

fn remove_file_with_retry(path: &Path) -> Result<(), String> {
    for &delay_ms in &RETRY_DELAYS_MS {
        match fs::remove_file(path) {
            Ok(()) => return Ok(()),
            Err(e) if e.kind() == ErrorKind::NotFound => return Ok(()),
            Err(e) if is_transient_lock_error(&e) => {
                thread::sleep(Duration::from_millis(delay_ms));
            }
            Err(e) => {
                return Err(format!("Failed to remove '{}': {e}", path.display()));
            }
        }
    }
    match fs::remove_file(path) {
        Ok(()) => Ok(()),
        Err(e) if e.kind() == ErrorKind::NotFound => Ok(()),
        Err(e) => Err(format!("Failed to remove '{}': {e}", path.display())),
    }
}

/// Copies `src` to `dst` via a unique sibling `.rawpicker.tmp` file, checking byte count and
/// calling `sync_all()` before atomic rename. Cleans up the temp file on any error.
pub fn copy_file_atomic(src: &Path, dst: &Path) -> Result<(), String> {
    let expected_len = fs::metadata(src)
        .map_err(|e| format!("Failed to stat '{}': {e}", src.display()))?
        .len();

    let tmp_path = make_unique_temp_path(dst);

    let copy_res = (|| -> Result<(), String> {
        let mut reader =
            File::open(src).map_err(|e| format!("Failed to open '{}': {e}", src.display()))?;
        let mut writer = OpenOptions::new()
            .write(true)
            .create_new(true)
            .open(&tmp_path)
            .map_err(|e| format!("Failed to create temp '{}': {e}", tmp_path.display()))?;

        let mut buf = vec![0u8; COPY_BUF_SIZE];
        let mut total_copied = 0u64;
        loop {
            match reader.read(&mut buf) {
                Ok(0) => break,
                Ok(n) => {
                    writer
                        .write_all(&buf[..n])
                        .map_err(|e| format!("Failed to write '{}': {e}", tmp_path.display()))?;
                    total_copied = total_copied.saturating_add(n as u64);
                }
                Err(e) if e.kind() == ErrorKind::Interrupted => continue,
                Err(e) => {
                    return Err(format!("Failed to read '{}': {e}", src.display()));
                }
            }
        }

        if total_copied != expected_len {
            return Err(format!(
                "Short copy for '{}': expected {expected_len} bytes, copied {total_copied}",
                src.display()
            ));
        }

        writer
            .sync_all()
            .map_err(|e| format!("Failed to sync '{}': {e}", tmp_path.display()))?;
        drop(writer);

        rename_with_retry(&tmp_path, dst).map_err(|e| {
            format!(
                "Failed to finalize '{}' -> '{}': {e}",
                tmp_path.display(),
                dst.display()
            )
        })
    })();

    if copy_res.is_err() {
        let _ = fs::remove_file(&tmp_path); // Clean up partial temp file after failed atomic copy.
    }
    copy_res
}

/// Moves `src` to `dst` using `fs::rename` with Windows sharing-violation backoff retries,
/// falling back to [`copy_file_atomic`] + source removal on cross-device errors.
pub fn move_file_with_retry(src: &Path, dst: &Path) -> Result<(), String> {
    match rename_with_retry(src, dst) {
        Ok(()) => Ok(()),
        Err(e) if is_cross_device_error(&e) => {
            copy_file_atomic(src, dst)?;
            remove_file_with_retry(src)
        }
        Err(e) => Err(format!(
            "Failed to move '{}' -> '{}': {e}",
            src.display(),
            dst.display()
        )),
    }
}

/// Candidate picked RAW passed into [`execute_move_picked`].
#[derive(Debug, Clone)]
pub struct PickedCandidate {
    pub path: PathBuf,
    pub file_bytes: u64,
    pub already_bl_fixed: bool,
    /// `Some(true)` if known Z8/Z9 (`black_level_notch_fix == true`),
    /// `Some(false)` if known non-Z8/Z9, `None` if EXIF was not cached yet.
    pub known_z8_z9: Option<bool>,
}

/// Configuration for [`execute_move_picked`].
#[derive(Debug, Clone)]
pub struct MoveConfig {
    pub source_folder: PathBuf,
    pub candidates: Vec<PickedCandidate>,
    pub companions: CompanionScan,
    pub mode: MoveMode,
    pub collision: CollisionPolicy,
    pub include_sidecars: bool,
    pub include_paired_jpg: bool,
}

/// Progress update emitted before each candidate RAW is processed.
#[derive(Debug, Clone)]
pub struct MoveProgress {
    pub done: usize,
    pub total: usize,
    pub current_file: String,
}

/// Recorded operation used by [`execute_undo_batch`] to safely reverse a batch.
#[derive(Debug, Clone)]
pub enum UndoEntry {
    MovedFile {
        src: PathBuf,
        dst: PathBuf,
        is_raw: bool,
        was_bl_fixed: bool,
    },
    BlFixedExport {
        exported_dst: PathBuf,
        copied_companions: Vec<PathBuf>,
        orig_basename: String,
        dest_exported_basename: String,
        prev_mark: TriageMark,
        prev_was_bl_fixed: bool,
    },
}

/// Manifest allowing safe Undo of the most recent batch move / BL export.
#[derive(Debug, Clone)]
pub struct BatchMoveManifest {
    pub source_folder: PathBuf,
    pub dest_folder: PathBuf,
    pub entries: Vec<UndoEntry>,
}

/// Summary returned by [`execute_move_picked`].
#[derive(Debug, Clone, Default)]
pub struct MoveBatchSummary {
    pub source_folder: PathBuf,
    pub dest_folder: PathBuf,
    pub mode: MoveMode,
    pub cancelled: bool,
    pub moved_raw_count: usize,
    pub copied_raw_count: usize,
    pub bl_fixed_exported_count: usize,
    pub sidecars_processed: usize,
    pub jpgs_processed: usize,
    pub skipped_count: usize,
    pub he_nefs_unfixed: usize,
    pub shared_stem_skipped_count: usize,
    pub moved_src_paths: Vec<PathBuf>,
    pub moved_raw_bytes: u64,
    pub bl_fixed_orig_basenames: Vec<String>,
    pub dest_bl_fixed_basenames: Vec<String>,
    pub warnings: Vec<String>,
    pub errors: Vec<String>,
    pub manifest: Option<BatchMoveManifest>,
}

/// Result returned by [`execute_undo_batch`].
#[derive(Debug, Clone, Default)]
pub struct UndoResult {
    pub source_folder: PathBuf,
    pub dest_folder: PathBuf,
    pub restored_raw_count: usize,
    pub restored_companion_count: usize,
    pub removed_bl_exports: usize,
    pub skipped_count: usize,
    pub warnings: Vec<String>,
    pub errors: Vec<String>,
}

fn exif_confirms_bl_fix(path: &Path) -> bool {
    let Some(twm) = meta::extract_thumbnail_and_metadata_from_file(path) else {
        return false;
    };
    let Some(exif) = twm.exif else {
        return false;
    };
    let make = exif.camera_make.as_deref().unwrap_or("");
    let model = exif.camera_model.as_deref().unwrap_or("");
    meta::caps_for_vendor_model(exif.vendor, model).black_level_notch_fix
        || black_level_fix::is_nikon_z8_or_z9(make, model)
}

fn is_unsupported_nef_format_error(err: &str) -> bool {
    err.starts_with("Unsupported NEF")
        || err.starts_with("unsupported BitsPerSample")
        || err.starts_with("Unsafe NEF layout")
        || err.starts_with("NEF: raw SubIFD must use single-strip")
        || err.starts_with("NEF: no NefMeta")
}

fn write_verified_nef_atomic(dst: &Path, fixed_bytes: &[u8]) -> Result<(), String> {
    let tmp_path = make_unique_temp_path(dst);
    let expected_digest: [u8; 32] = Sha256::digest(fixed_bytes).into();

    let res = (|| -> Result<(), String> {
        let mut file = OpenOptions::new()
            .write(true)
            .create_new(true)
            .open(&tmp_path)
            .map_err(|e| format!("Failed to create temp '{}': {e}", tmp_path.display()))?;
        file.write_all(fixed_bytes)
            .map_err(|e| format!("Failed to write '{}': {e}", tmp_path.display()))?;
        file.sync_all()
            .map_err(|e| format!("Failed to sync '{}': {e}", tmp_path.display()))?;
        drop(file);

        nef_writer::verify_written_nef_sha256(&tmp_path, &expected_digest)?;
        rename_with_retry(&tmp_path, dst).map_err(|e| {
            format!(
                "Failed to finalize '{}' -> '{}': {e}",
                tmp_path.display(),
                dst.display()
            )
        })
    })();

    if res.is_err() {
        let _ = fs::remove_file(&tmp_path); // Clean up partial/unverified BL-fixed temp NEF.
    }
    res
}

fn gather_selected_companions<'a>(
    config: &'a MoveConfig,
    raw_path: &Path,
) -> Vec<(bool, &'a PathBuf)> {
    let mut out = Vec::new();
    if config.include_sidecars {
        if let Some(sidecars) = config.companions.sidecars_by_raw.get(raw_path) {
            for s in sidecars {
                out.push((true, s));
            }
        }
    }
    if config.include_paired_jpg {
        if let Some(jpgs) = config.companions.paired_jpgs_by_raw.get(raw_path) {
            for j in jpgs {
                out.push((false, j));
            }
        }
    }
    out
}

fn transfer_normal_item(
    item: &PickedCandidate,
    orig_basename: &str,
    dest_dir: &Path,
    config: &MoveConfig,
    summary: &mut MoveBatchSummary,
    manifest_entries: &mut Vec<UndoEntry>,
) {
    let dst = match resolve_dest_path(dest_dir, orig_basename, config.collision) {
        Ok(Some(p)) => p,
        Ok(None) => {
            summary.skipped_count += 1;
            return;
        }
        Err(e) => {
            summary.errors.push(e);
            return;
        }
    };

    let raw_op = match config.mode {
        MoveMode::Move => move_file_with_retry(&item.path, &dst),
        MoveMode::Copy => copy_file_atomic(&item.path, &dst),
    };
    if let Err(e) = raw_op {
        summary.errors.push(e);
        return;
    }

    if item.already_bl_fixed {
        summary.dest_bl_fixed_basenames.push(file_name_string(&dst));
    }

    match config.mode {
        MoveMode::Move => {
            summary.moved_raw_count += 1;
            summary.moved_src_paths.push(item.path.clone());
            summary.moved_raw_bytes = summary.moved_raw_bytes.saturating_add(item.file_bytes);
            manifest_entries.push(UndoEntry::MovedFile {
                src: item.path.clone(),
                dst,
                is_raw: true,
                was_bl_fixed: item.already_bl_fixed,
            });
        }
        MoveMode::Copy => {
            summary.copied_raw_count += 1;
        }
    }

    for (is_sidecar, comp_src) in gather_selected_companions(config, &item.path) {
        let comp_name = file_name_string(comp_src);
        let comp_dst = match resolve_dest_path(dest_dir, &comp_name, config.collision) {
            Ok(Some(p)) => p,
            Ok(None) => {
                summary.skipped_count += 1;
                continue;
            }
            Err(e) => {
                summary.errors.push(e);
                continue;
            }
        };

        let comp_op = match config.mode {
            MoveMode::Move => move_file_with_retry(comp_src, &comp_dst),
            MoveMode::Copy => copy_file_atomic(comp_src, &comp_dst),
        };
        match comp_op {
            Ok(()) => {
                if is_sidecar {
                    summary.sidecars_processed += 1;
                } else {
                    summary.jpgs_processed += 1;
                }
                if config.mode == MoveMode::Move {
                    manifest_entries.push(UndoEntry::MovedFile {
                        src: comp_src.clone(),
                        dst: comp_dst,
                        is_raw: false,
                        was_bl_fixed: false,
                    });
                }
            }
            Err(e) => {
                summary.errors.push(e);
            }
        }
    }
}

/// Executes the Grid View Move/Copy Picked batch into `<source_folder>/_Picked_RAWs`,
/// automatically exporting BL-fixed copies for Nikon Z8/Z9 NEFs affected by `-1` LSB notch.
pub fn execute_move_picked(
    config: &MoveConfig,
    cancel: &AtomicBool,
    mut on_progress: impl FnMut(MoveProgress),
) -> MoveBatchSummary {
    let dest_dir = config.source_folder.join(PICKED_SUBFOLDER_NAME);
    let mut summary = MoveBatchSummary {
        source_folder: config.source_folder.clone(),
        dest_folder: dest_dir.clone(),
        mode: config.mode,
        shared_stem_skipped_count: config.companions.shared_stem_skipped_count,
        ..MoveBatchSummary::default()
    };

    if let Err(e) = fs::create_dir_all(&dest_dir) {
        summary.errors.push(format!(
            "Failed to create destination folder '{}': {e}",
            dest_dir.display()
        ));
        return summary;
    }

    let total = config.candidates.len();
    let mut manifest_entries: Vec<UndoEntry> = Vec::new();

    for (idx, item) in config.candidates.iter().enumerate() {
        if cancel.load(Ordering::Relaxed) {
            summary.cancelled = true;
            break;
        }

        let orig_basename = file_name_string(&item.path);
        on_progress(MoveProgress {
            done: idx,
            total,
            current_file: orig_basename.clone(),
        });

        let is_nef = has_ext_ascii_case(&item.path, "nef");
        let should_check_bl = is_nef
            && !item.already_bl_fixed
            && match item.known_z8_z9 {
                Some(v) => v,
                None => exif_confirms_bl_fix(&item.path),
            };

        if !should_check_bl {
            transfer_normal_item(
                item,
                &orig_basename,
                &dest_dir,
                config,
                &mut summary,
                &mut manifest_entries,
            );
            continue;
        }

        let bytes = match fs::read(&item.path) {
            Ok(b) => b,
            Err(e) => {
                summary
                    .errors
                    .push(format!("{orig_basename}: failed to read file: {e}"));
                continue;
            }
        };

        match nef_writer::build_fixed_nef_bytes(&bytes, BLACK_LEVEL_DEFAULT, false) {
            Ok((Some(fixed_bytes), _, _, _)) => {
                let stem = item
                    .path
                    .file_stem()
                    .and_then(|s| s.to_str())
                    .filter(|s| !s.is_empty())
                    .unwrap_or("photo");
                let bl_target_name = format!("{stem}_BLFixed.NEF");
                let final_dst =
                    match resolve_dest_path(&dest_dir, &bl_target_name, config.collision) {
                        Ok(Some(p)) => p,
                        Ok(None) => {
                            summary.skipped_count += 1;
                            continue;
                        }
                        Err(e) => {
                            summary.errors.push(e);
                            continue;
                        }
                    };

                if let Err(e) = write_verified_nef_atomic(&final_dst, &fixed_bytes) {
                    summary.errors.push(format!("{orig_basename}: {e}"));
                    continue;
                }

                let exported_filename = file_name_string(&final_dst);
                summary.bl_fixed_exported_count += 1;
                summary.bl_fixed_orig_basenames.push(orig_basename.clone());
                summary
                    .dest_bl_fixed_basenames
                    .push(exported_filename.clone());

                let mut copied_companions = Vec::new();
                for (is_sidecar, comp_src) in gather_selected_companions(config, &item.path) {
                    let aligned_name =
                        aligned_companion_filename(comp_src, &item.path, &exported_filename);
                    let comp_dst =
                        match resolve_dest_path(&dest_dir, &aligned_name, config.collision) {
                            Ok(Some(p)) => p,
                            Ok(None) => {
                                summary.skipped_count += 1;
                                continue;
                            }
                            Err(e) => {
                                summary.errors.push(e);
                                continue;
                            }
                        };

                    // Always copy companions for BL-fixed exports because the original NEF stays in parent.
                    match copy_file_atomic(comp_src, &comp_dst) {
                        Ok(()) => {
                            if is_sidecar {
                                summary.sidecars_processed += 1;
                            } else {
                                summary.jpgs_processed += 1;
                            }
                            copied_companions.push(comp_dst);
                        }
                        Err(e) => {
                            summary.errors.push(e);
                        }
                    }
                }

                manifest_entries.push(UndoEntry::BlFixedExport {
                    exported_dst: final_dst,
                    copied_companions,
                    orig_basename,
                    dest_exported_basename: exported_filename,
                    prev_mark: TriageMark::Picked,
                    prev_was_bl_fixed: item.already_bl_fixed,
                });
            }
            Ok((None, _, _, _)) => {
                transfer_normal_item(
                    item,
                    &orig_basename,
                    &dest_dir,
                    config,
                    &mut summary,
                    &mut manifest_entries,
                );
            }
            Err(err) if is_unsupported_nef_format_error(&err) => {
                summary.he_nefs_unfixed += 1;
                summary.warnings.push(format!(
                    "{orig_basename}: unsupported NEF compression/layout for BL-Fix ({err}); transferred unfixed"
                ));
                transfer_normal_item(
                    item,
                    &orig_basename,
                    &dest_dir,
                    config,
                    &mut summary,
                    &mut manifest_entries,
                );
            }
            Err(err) => {
                summary
                    .errors
                    .push(format!("{orig_basename}: BL-Fix failed: {err}"));
            }
        }
    }

    on_progress(MoveProgress {
        done: summary.moved_raw_count
            + summary.copied_raw_count
            + summary.bl_fixed_exported_count
            + summary.skipped_count,
        total,
        current_file: String::new(),
    });

    if !summary.dest_bl_fixed_basenames.is_empty() {
        let mut dest_triage = load_folder_triage(&dest_dir);
        for name in &summary.dest_bl_fixed_basenames {
            dest_triage.bl_fixed_files.insert(name.clone());
        }
        if let Err(e) = save_folder_triage(&dest_dir, &dest_triage) {
            summary
                .warnings
                .push(format!("Failed to update destination BL-Fixed badges: {e}"));
        }
    }

    if config.mode == MoveMode::Move && !manifest_entries.is_empty() {
        summary.manifest = Some(BatchMoveManifest {
            source_folder: config.source_folder.clone(),
            dest_folder: dest_dir,
            entries: manifest_entries,
        });
    }

    summary
}

/// Safely reverses a [`BatchMoveManifest`] without ever overwriting existing files.
pub fn execute_undo_batch(manifest: &BatchMoveManifest) -> UndoResult {
    let mut result = UndoResult {
        source_folder: manifest.source_folder.clone(),
        dest_folder: manifest.dest_folder.clone(),
        ..UndoResult::default()
    };

    let mut parent_triage = load_folder_triage(&manifest.source_folder);
    let mut dest_triage = load_folder_triage(&manifest.dest_folder);
    let mut parent_dirty = false;
    let mut dest_dirty = false;

    for entry in &manifest.entries {
        match entry {
            UndoEntry::MovedFile {
                src,
                dst,
                is_raw,
                was_bl_fixed,
            } => {
                let dst_exists = match dst.try_exists() {
                    Ok(v) => v,
                    Err(e) => {
                        result
                            .errors
                            .push(format!("Failed to inspect '{}': {e}", dst.display()));
                        continue;
                    }
                };
                if !dst_exists {
                    result.skipped_count += 1;
                    result
                        .warnings
                        .push(format!("Skipped undo for missing file '{}'", dst.display()));
                    continue;
                }

                let src_exists = match src.try_exists() {
                    Ok(v) => v,
                    Err(e) => {
                        result
                            .errors
                            .push(format!("Failed to inspect '{}': {e}", src.display()));
                        continue;
                    }
                };
                if src_exists {
                    result.skipped_count += 1;
                    result.warnings.push(format!(
                        "Skipped undo to avoid overwriting existing '{}'",
                        src.display()
                    ));
                    continue;
                }

                match move_file_with_retry(dst, src) {
                    Ok(()) => {
                        if *is_raw {
                            result.restored_raw_count += 1;
                            let name = file_name_string(src);
                            parent_triage.marks.insert(name.clone(), TriageMark::Picked);
                            if *was_bl_fixed {
                                parent_triage.bl_fixed_files.insert(name);
                                let dst_name = file_name_string(dst);
                                if dest_triage.bl_fixed_files.remove(&dst_name) {
                                    dest_dirty = true;
                                }
                            }
                            parent_dirty = true;
                        } else {
                            result.restored_companion_count += 1;
                        }
                    }
                    Err(e) => {
                        result.errors.push(e);
                    }
                }
            }
            UndoEntry::BlFixedExport {
                exported_dst,
                copied_companions,
                orig_basename,
                dest_exported_basename,
                prev_mark,
                prev_was_bl_fixed,
            } => {
                let mut export_removed_or_absent = true;
                match exported_dst.try_exists() {
                    Ok(true) => match remove_file_with_retry(exported_dst) {
                        Ok(()) => {
                            result.removed_bl_exports += 1;
                        }
                        Err(e) => {
                            result.errors.push(e);
                            export_removed_or_absent = false;
                        }
                    },
                    Ok(false) => {
                        result.skipped_count += 1;
                    }
                    Err(e) => {
                        result.errors.push(format!(
                            "Failed to inspect '{}': {e}",
                            exported_dst.display()
                        ));
                        export_removed_or_absent = false;
                    }
                }

                for comp_dst in copied_companions {
                    if let Ok(true) = comp_dst.try_exists() {
                        if let Err(e) = remove_file_with_retry(comp_dst) {
                            result.errors.push(e);
                        }
                    }
                }

                if export_removed_or_absent {
                    if dest_triage.bl_fixed_files.remove(dest_exported_basename) {
                        dest_dirty = true;
                    }
                    match *prev_mark {
                        TriageMark::Unmarked => {
                            parent_triage.marks.remove(orig_basename);
                        }
                        mark => {
                            parent_triage.marks.insert(orig_basename.clone(), mark);
                        }
                    }
                    if *prev_was_bl_fixed {
                        parent_triage.bl_fixed_files.insert(orig_basename.clone());
                    } else {
                        parent_triage.bl_fixed_files.remove(orig_basename);
                    }
                    parent_dirty = true;
                }
            }
        }
    }

    if parent_dirty {
        if let Err(e) = save_folder_triage(&manifest.source_folder, &parent_triage) {
            result
                .errors
                .push(format!("Failed to save restored triage state: {e}"));
        }
    }
    if dest_dirty {
        if let Err(e) = save_folder_triage(&manifest.dest_folder, &dest_triage) {
            result
                .warnings
                .push(format!("Failed to update destination triage state: {e}"));
        }
    }

    result
}

/// Opens `folder` in the platform's native file manager without blocking.
pub fn open_folder_in_file_manager(folder: &Path) -> Result<(), String> {
    #[cfg(windows)]
    let mut cmd = {
        let mut c = Command::new("explorer");
        c.arg(folder);
        c
    };
    #[cfg(target_os = "macos")]
    let mut cmd = {
        let mut c = Command::new("open");
        c.arg(folder);
        c
    };
    #[cfg(all(not(windows), not(target_os = "macos")))]
    let mut cmd = {
        let mut c = Command::new("xdg-open");
        c.arg(folder);
        c
    };

    cmd.spawn()
        .map(|_child| ())
        .map_err(|e| format!("Failed to open '{}': {e}", folder.display()))
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::time::{SystemTime, UNIX_EPOCH};

    fn unique_tmp_dir(tag: &str) -> PathBuf {
        let nanos = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .map(|d| d.as_nanos())
            .unwrap_or(0);
        let dir = std::env::temp_dir().join(format!(
            "rawpicker_move_picked_{tag}_{}_{}",
            std::process::id(),
            nanos
        ));
        fs::create_dir_all(&dir).unwrap();
        dir
    }

    #[test]
    fn already_picked_subfolder_is_case_insensitive() {
        assert!(is_already_picked_subfolder(Path::new(
            "/shoot/_Picked_RAWs"
        )));
        assert!(is_already_picked_subfolder(Path::new(
            "/shoot/_picked_raws/"
        )));
        assert!(!is_already_picked_subfolder(Path::new("/shoot/RAWs")));
    }

    #[test]
    fn companion_scanner_matches_case_insensitive_and_protects_shared_stems() {
        let dir = unique_tmp_dir("companions");
        let picked_nef = dir.join("DSC_0001.NEF");
        let picked_cr3 = dir.join("IMG_0002.CR3");
        let unpicked_dng = dir.join("DSC_0001.dng");

        fs::write(&picked_nef, b"nef").unwrap();
        fs::write(&picked_cr3, b"cr3").unwrap();
        fs::write(&unpicked_dng, b"dng").unwrap();

        // Exact sidecar (never blocked by shared stem) + stem sidecar + paired jpg on shared stem
        let exact_dop = dir.join("DSC_0001.NEF.DOP");
        let shared_xmp = dir.join("DSC_0001.XMP");
        let shared_jpg = dir.join("DSC_0001.JPEG");

        // Unshared stem sidecar + paired jpg
        let cr3_xmp = dir.join("IMG_0002.xmp");
        let cr3_jpg = dir.join("IMG_0002.JPG");

        fs::write(&exact_dop, b"dop").unwrap();
        fs::write(&shared_xmp, b"xmp").unwrap();
        fs::write(&shared_jpg, b"jpg").unwrap();
        fs::write(&cr3_xmp, b"cr3xmp").unwrap();
        fs::write(&cr3_jpg, b"cr3jpg").unwrap();

        let picked = vec![picked_nef.clone(), picked_cr3.clone()];

        let move_scan = scan_companions(&dir, &picked, MoveMode::Move).unwrap();
        assert_eq!(move_scan.sidecar_count, 2); // exact_dop + cr3_xmp
        assert_eq!(move_scan.paired_jpg_count, 1); // cr3_jpg
        assert_eq!(move_scan.shared_stem_skipped_count, 2); // shared_xmp + shared_jpg
        assert_eq!(
            move_scan.sidecars_by_raw.get(&picked_nef),
            Some(&vec![exact_dop.clone()])
        );
        assert!(!move_scan.paired_jpgs_by_raw.contains_key(&picked_nef));
        assert_eq!(
            move_scan.sidecars_by_raw.get(&picked_cr3),
            Some(&vec![cr3_xmp.clone()])
        );
        assert_eq!(
            move_scan.paired_jpgs_by_raw.get(&picked_cr3),
            Some(&vec![cr3_jpg.clone()])
        );

        let copy_scan = scan_companions(&dir, &picked, MoveMode::Copy).unwrap();
        assert_eq!(copy_scan.shared_stem_skipped_count, 0);
        assert_eq!(copy_scan.sidecar_count, 3);
        assert_eq!(copy_scan.paired_jpg_count, 2);

        let _ = fs::remove_dir_all(&dir); // Best-effort test dir cleanup.
    }

    #[test]
    fn resolve_dest_path_handles_skip_and_autorename_double_extensions() {
        let dir = unique_tmp_dir("collision");
        fs::write(dir.join("DSC_0001.NEF"), b"1").unwrap();
        fs::write(dir.join("DSC_0001.NEF.dop"), b"1").unwrap();
        fs::write(dir.join("DSC_0001_1.NEF.dop"), b"2").unwrap();
        fs::write(dir.join("DSC_0001.xmp"), b"1").unwrap();

        assert_eq!(
            resolve_dest_path(&dir, "DSC_0001.NEF", CollisionPolicy::Skip).unwrap(),
            None
        );
        assert_eq!(
            resolve_dest_path(&dir, "DSC_0001.NEF", CollisionPolicy::AutoRename).unwrap(),
            Some(dir.join("DSC_0001_1.NEF"))
        );
        assert_eq!(
            resolve_dest_path(&dir, "DSC_0001.NEF.dop", CollisionPolicy::AutoRename).unwrap(),
            Some(dir.join("DSC_0001_2.NEF.dop"))
        );
        assert_eq!(
            resolve_dest_path(&dir, "DSC_0001.xmp", CollisionPolicy::AutoRename).unwrap(),
            Some(dir.join("DSC_0001_1.xmp"))
        );

        let _ = fs::remove_dir_all(&dir); // Best-effort test dir cleanup.
    }

    #[test]
    fn aligned_companion_filename_preserves_double_and_stem_extensions() {
        let raw = Path::new("/shoot/DSC_0001.NEF");
        assert_eq!(
            aligned_companion_filename(
                Path::new("/shoot/DSC_0001.NEF.dop"),
                raw,
                "DSC_0001_BLFixed.NEF"
            ),
            "DSC_0001_BLFixed.NEF.dop"
        );
        assert_eq!(
            aligned_companion_filename(
                Path::new("/shoot/DSC_0001.nef.xmp"),
                raw,
                "DSC_0001_BLFixed_1.NEF"
            ),
            "DSC_0001_BLFixed_1.NEF.xmp"
        );
        assert_eq!(
            aligned_companion_filename(
                Path::new("/shoot/DSC_0001.xmp"),
                raw,
                "DSC_0001_BLFixed.NEF"
            ),
            "DSC_0001_BLFixed.xmp"
        );
        assert_eq!(
            aligned_companion_filename(
                Path::new("/shoot/DSC_0001.JPG"),
                raw,
                "DSC_0001_BLFixed_2.NEF"
            ),
            "DSC_0001_BLFixed_2.JPG"
        );
    }

    #[test]
    fn move_and_undo_roundtrip_with_non_overwrite_safety() {
        let dir = unique_tmp_dir("move_undo");
        let raw = dir.join("IMG_1001.CR3");
        let sidecar = dir.join("IMG_1001.CR3.xmp");
        let jpg = dir.join("IMG_1001.JPG");
        fs::write(&raw, b"cr3-data").unwrap();
        fs::write(&sidecar, b"xmp-data").unwrap();
        fs::write(&jpg, b"jpg-data").unwrap();

        let picked = vec![raw.clone()];
        let companions = scan_companions(&dir, &picked, MoveMode::Move).unwrap();
        let config = MoveConfig {
            source_folder: dir.clone(),
            candidates: vec![PickedCandidate {
                path: raw.clone(),
                file_bytes: 8,
                already_bl_fixed: false,
                known_z8_z9: Some(false),
            }],
            companions,
            mode: MoveMode::Move,
            collision: CollisionPolicy::Skip,
            include_sidecars: true,
            include_paired_jpg: true,
        };

        let cancel = AtomicBool::new(false);
        let summary = execute_move_picked(&config, &cancel, |_| {});
        assert!(summary.errors.is_empty());
        assert_eq!(summary.moved_raw_count, 1);
        assert_eq!(summary.sidecars_processed, 1);
        assert_eq!(summary.jpgs_processed, 1);
        assert!(!raw.exists());
        assert!(!sidecar.exists());
        assert!(!jpg.exists());

        let dest = dir.join(PICKED_SUBFOLDER_NAME);
        assert!(dest.join("IMG_1001.CR3").exists());
        assert!(dest.join("IMG_1001.CR3.xmp").exists());
        assert!(dest.join("IMG_1001.JPG").exists());

        let manifest = summary.manifest.expect("move manifest expected");

        // Place a blocker at `raw` path to verify Undo never overwrites existing files.
        fs::write(&raw, b"newer-file").unwrap();
        let undo_blocked = execute_undo_batch(&manifest);
        assert_eq!(undo_blocked.skipped_count, 1);
        assert_eq!(fs::read(&raw).unwrap(), b"newer-file");
        assert!(dest.join("IMG_1001.CR3").exists());
        assert!(!dest.join("IMG_1001.CR3.xmp").exists());
        assert!(!dest.join("IMG_1001.JPG").exists());
        assert!(sidecar.exists());
        assert!(jpg.exists());

        // Remove blocker and undo again to restore the remaining RAW cleanly.
        fs::remove_file(&raw).unwrap();
        let undo_ok = execute_undo_batch(&manifest);
        assert!(undo_ok.errors.is_empty());
        assert_eq!(undo_ok.restored_raw_count, 1);
        assert_eq!(fs::read(&raw).unwrap(), b"cr3-data");
        assert!(!dest.join("IMG_1001.CR3").exists());

        let _ = fs::remove_dir_all(&dir); // Best-effort test dir cleanup.
    }

    #[test]
    fn copy_mode_keeps_originals_and_has_no_undo_manifest() {
        let dir = unique_tmp_dir("copy_mode");
        let raw = dir.join("A7_0001.ARW");
        let sidecar = dir.join("A7_0001.xmp");
        fs::write(&raw, b"arw-data").unwrap();
        fs::write(&sidecar, b"xmp-data").unwrap();

        let picked = vec![raw.clone()];
        let companions = scan_companions(&dir, &picked, MoveMode::Copy).unwrap();
        let config = MoveConfig {
            source_folder: dir.clone(),
            candidates: vec![PickedCandidate {
                path: raw.clone(),
                file_bytes: 8,
                already_bl_fixed: false,
                known_z8_z9: Some(false),
            }],
            companions,
            mode: MoveMode::Copy,
            collision: CollisionPolicy::Skip,
            include_sidecars: true,
            include_paired_jpg: false,
        };

        let cancel = AtomicBool::new(false);
        let summary = execute_move_picked(&config, &cancel, |_| {});
        assert!(summary.errors.is_empty());
        assert_eq!(summary.copied_raw_count, 1);
        assert_eq!(summary.sidecars_processed, 1);
        assert!(summary.manifest.is_none());
        assert!(raw.exists());
        assert!(sidecar.exists());
        assert!(dir.join(PICKED_SUBFOLDER_NAME).join("A7_0001.ARW").exists());
        assert!(dir.join(PICKED_SUBFOLDER_NAME).join("A7_0001.xmp").exists());

        let _ = fs::remove_dir_all(&dir); // Best-effort test dir cleanup.
    }

    #[test]
    fn undo_bl_fixed_export_removes_export_and_restores_triage_badges() {
        let dir = unique_tmp_dir("undo_bl_fixed");
        let dest = dir.join(PICKED_SUBFOLDER_NAME);
        fs::create_dir_all(&dest).unwrap();

        let orig_1 = dir.join("Z8_0001.NEF");
        let orig_2 = dir.join("Z9_0002.NEF");
        fs::write(&orig_1, b"orig-z8").unwrap();
        fs::write(&orig_2, b"orig-z9").unwrap();

        let exported_1 = dest.join("Z8_0001_BLFixed.NEF");
        let comp_1 = dest.join("Z8_0001_BLFixed.NEF.xmp");
        let exported_2 = dest.join("Z9_0002_BLFixed.NEF");
        fs::write(&exported_1, b"fixed-z8").unwrap();
        fs::write(&comp_1, b"xmp-z8").unwrap();
        fs::write(&exported_2, b"fixed-z9").unwrap();

        // Seed post-Move triage state: originals unmarked + marked BL Fixed in parent;
        // exported files marked BL Fixed in destination alongside an unrelated entry.
        let mut parent_triage = crate::triage::FolderTriageState::default();
        parent_triage
            .bl_fixed_files
            .insert("Z8_0001.NEF".to_string());
        parent_triage
            .bl_fixed_files
            .insert("Z9_0002.NEF".to_string());
        save_folder_triage(&dir, &parent_triage).unwrap();

        let mut dest_triage = crate::triage::FolderTriageState::default();
        dest_triage
            .bl_fixed_files
            .insert("Z8_0001_BLFixed.NEF".to_string());
        dest_triage
            .bl_fixed_files
            .insert("Z9_0002_BLFixed.NEF".to_string());
        dest_triage
            .bl_fixed_files
            .insert("OTHER_BLFixed.NEF".to_string());
        save_folder_triage(&dest, &dest_triage).unwrap();

        let manifest = BatchMoveManifest {
            source_folder: dir.clone(),
            dest_folder: dest.clone(),
            entries: vec![
                UndoEntry::BlFixedExport {
                    exported_dst: exported_1.clone(),
                    copied_companions: vec![comp_1.clone()],
                    orig_basename: "Z8_0001.NEF".to_string(),
                    dest_exported_basename: "Z8_0001_BLFixed.NEF".to_string(),
                    prev_mark: TriageMark::Picked,
                    prev_was_bl_fixed: false,
                },
                UndoEntry::BlFixedExport {
                    exported_dst: exported_2.clone(),
                    copied_companions: Vec::new(),
                    orig_basename: "Z9_0002.NEF".to_string(),
                    dest_exported_basename: "Z9_0002_BLFixed.NEF".to_string(),
                    prev_mark: TriageMark::Picked,
                    prev_was_bl_fixed: true,
                },
            ],
        };

        let undo = execute_undo_batch(&manifest);
        assert!(undo.errors.is_empty());
        assert_eq!(undo.removed_bl_exports, 2);
        assert!(!exported_1.exists());
        assert!(!comp_1.exists());
        assert!(!exported_2.exists());
        assert!(orig_1.exists());
        assert!(orig_2.exists());

        let restored_parent = load_folder_triage(&dir);
        assert_eq!(
            restored_parent.marks.get("Z8_0001.NEF"),
            Some(&TriageMark::Picked)
        );
        assert!(!restored_parent.bl_fixed_files.contains("Z8_0001.NEF"));
        assert_eq!(
            restored_parent.marks.get("Z9_0002.NEF"),
            Some(&TriageMark::Picked)
        );
        assert!(restored_parent.bl_fixed_files.contains("Z9_0002.NEF"));

        let restored_dest = load_folder_triage(&dest);
        assert!(!restored_dest.bl_fixed_files.contains("Z8_0001_BLFixed.NEF"));
        assert!(!restored_dest.bl_fixed_files.contains("Z9_0002_BLFixed.NEF"));
        assert!(restored_dest.bl_fixed_files.contains("OTHER_BLFixed.NEF"));

        if let Some(p) = crate::triage::triage_store_path(&dir) {
            let _ = fs::remove_file(p); // Best-effort triage store cleanup.
        }
        if let Some(p) = crate::triage::triage_store_path(&dest) {
            let _ = fs::remove_file(p); // Best-effort triage store cleanup.
        }
        let _ = fs::remove_dir_all(&dir); // Best-effort test dir cleanup.
    }
}
