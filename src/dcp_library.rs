//! On-disk DCP profile library layout, vendor/model normalization, Adobe CameraRaw
//! profile importer, and `index.tsv` indexing/lookup.

use std::collections::{BTreeMap, BTreeSet, HashMap, HashSet};
use std::fs;
use std::io::ErrorKind;
use std::path::{Component, Path, PathBuf};
use std::sync::atomic::{AtomicBool, Ordering};

use crate::dcp::read_unique_camera_model;

pub const INDEX_FILENAME: &str = "index.tsv";
const MAX_SCAN_DEPTH: usize = 16;
const MAX_ERROR_MESSAGES: usize = 20;

#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct DcpLibraryIndex {
    /// Maps lowercased `UniqueCameraModel` to relative `<Vendor>/<Model>` path.
    by_ucm_lower: HashMap<String, String>,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct DetectedAdobeSource {
    pub path: PathBuf,
    pub label: String,
    pub is_user_dir: bool,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum ImportSource {
    AdobeDirs(Vec<PathBuf>),
    Folder(PathBuf),
    Files(Vec<PathBuf>),
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub struct ImportOptions {
    pub supported_vendors_only: bool,
    pub dry_run: bool,
}

#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct ImportProgress {
    pub scanned: usize,
    pub processed: usize,
    pub total: usize,
    pub copied: usize,
    pub unchanged: usize,
    pub skipped: usize,
    pub conflicts: usize,
    pub current_file: String,
}

#[derive(Debug, Clone, Default)]
pub struct ImportSummary {
    pub vendors: usize,
    pub models: usize,
    pub copied: usize,
    pub unchanged: usize,
    pub conflicts: usize,
    pub skipped: usize,
    pub cancelled: bool,
    pub conflict_messages: Vec<String>,
    pub skipped_messages: Vec<String>,
    pub error_messages: Vec<String>,
}

/// Checks whether a filename has a `.dcp` extension (case-insensitive).
pub fn is_dcp_file_name(name: &str) -> bool {
    Path::new(name)
        .extension()
        .and_then(|ext| ext.to_str())
        .is_some_and(|ext| ext.eq_ignore_ascii_case("dcp"))
}

/// Strips a leading `"Nikon "` prefix (case-insensitive) without panicking on UTF-8.
pub fn strip_nikon_prefix(model: &str) -> &str {
    let trimmed = model.trim();
    if trimmed
        .get(..6)
        .is_some_and(|p| p.eq_ignore_ascii_case("nikon "))
    {
        trimmed[6..].trim_start()
    } else {
        trimmed
    }
}

fn is_windows_reserved_name(name: &str) -> bool {
    let base = name.split('.').next().unwrap_or(name);
    matches!(
        base.to_ascii_uppercase().as_str(),
        "CON"
            | "PRN"
            | "AUX"
            | "NUL"
            | "COM1"
            | "COM2"
            | "COM3"
            | "COM4"
            | "COM5"
            | "COM6"
            | "COM7"
            | "COM8"
            | "COM9"
            | "LPT1"
            | "LPT2"
            | "LPT3"
            | "LPT4"
            | "LPT5"
            | "LPT6"
            | "LPT7"
            | "LPT8"
            | "LPT9"
    )
}

/// Sanitizes a single path component (`Vendor`, `Model`, or filename stem).
///
/// Replaces `/ \ : * ? " < > |` and control chars with `_`, trims leading spaces
/// and trailing dots/spaces, prefixes Windows reserved device names (`CON`, `NUL`,
/// `AUX`, `PRN`, `COM1`–`COM9`, `LPT1`–`LPT9`) with `_`, and falls back to `"_"`
/// if empty or dot-only.
pub fn sanitize_path_component(raw: &str) -> String {
    let mut out = String::with_capacity(raw.len());
    for ch in raw.chars() {
        let bad =
            matches!(ch, '/' | '\\' | ':' | '*' | '?' | '"' | '<' | '>' | '|') || ch.is_control();
        out.push(if bad { '_' } else { ch });
    }
    let trimmed = out.trim_start_matches(' ').trim_end_matches(['.', ' ']);
    if trimmed.is_empty() || trimmed == "." || trimmed == ".." {
        "_".to_string()
    } else if is_windows_reserved_name(trimmed) {
        format!("_{trimmed}")
    } else {
        trimmed.to_string()
    }
}

fn map_vendor_first_word(word: &str) -> Option<&'static str> {
    match word.to_ascii_lowercase().as_str() {
        "apple" => Some("Apple"),
        "canon" => Some("Canon"),
        "casio" => Some("Casio"),
        "contax" => Some("Contax"),
        "dji" => Some("DJI"),
        "dxo" => Some("DxO"),
        "epson" => Some("Epson"),
        "fujifilm" => Some("Fujifilm"),
        "gopro" => Some("GoPro"),
        "google" => Some("Google"),
        "hasselblad" => Some("Hasselblad"),
        "hmd" => Some("HMD"),
        "huawei" => Some("Huawei"),
        "insta360" => Some("Insta360"),
        "kodak" => Some("Kodak"),
        "konica" => Some("Konica Minolta"),
        "leaf" => Some("Leaf"),
        "leica" => Some("Leica"),
        "lg" => Some("LG"),
        "mamiya" => Some("Mamiya"),
        "minolta" => Some("Minolta"),
        "motorola" | "moto" => Some("Motorola"),
        "nikon" => Some("Nikon"),
        "olympus" => Some("Olympus"),
        "oneplus" => Some("OnePlus"),
        "oppo" => Some("OPPO"),
        "panasonic" => Some("Panasonic"),
        "parrot" => Some("Parrot"),
        "pentax" => Some("Pentax"),
        "phase" => Some("Phase One"),
        "pixii" => Some("Pixii"),
        "ricoh" => Some("Ricoh"),
        "samsung" => Some("Samsung"),
        "sigma" => Some("Sigma"),
        "skydio" => Some("Skydio"),
        "sony" => Some("Sony"),
        "xiaomi" => Some("Xiaomi"),
        "yuneec" => Some("Yuneec"),
        "zeiss" => Some("Zeiss"),
        _ => None,
    }
}

fn match_multiword_vendor_prefix<'a>(trimmed: &'a str, prefix: &str) -> Option<&'a str> {
    if !trimmed
        .get(..prefix.len())
        .is_some_and(|p| p.eq_ignore_ascii_case(prefix))
    {
        return None;
    }
    if trimmed.len() == prefix.len()
        || trimmed
            .as_bytes()
            .get(prefix.len())
            .is_some_and(u8::is_ascii_whitespace)
    {
        Some(trimmed[prefix.len()..].trim())
    } else {
        None
    }
}

/// Returns `true` if `text` starts with a recognized camera vendor prefix
/// (multiword such as `OM Digital Solutions` / `Phase One`, or single-word such as `Nikon` / `Sony`).
pub fn starts_with_known_vendor(text: &str) -> bool {
    let trimmed = text.trim();
    if trimmed.is_empty() {
        return false;
    }
    for multi in [
        "OM Digital Solutions",
        "OM System",
        "Konica Minolta",
        "Phase One",
    ] {
        if match_multiword_vendor_prefix(trimmed, multi).is_some() {
            return true;
        }
    }
    trimmed
        .split_whitespace()
        .next()
        .and_then(map_vendor_first_word)
        .is_some()
}

fn starts_with_body_prefix(trimmed: &str, prefix: &str, allow_digit_after: bool) -> bool {
    if !trimmed
        .get(..prefix.len())
        .is_some_and(|p| p.eq_ignore_ascii_case(prefix))
    {
        return false;
    }
    match trimmed.as_bytes().get(prefix.len()) {
        None => true,
        Some(&b) => {
            b.is_ascii_whitespace()
                || b == b'-'
                || b == b'('
                || (allow_digit_after && b.is_ascii_digit())
        }
    }
}

fn is_leica_body_ucm(trimmed: &str) -> bool {
    if starts_with_body_prefix(trimmed, "M Monochrom", false) {
        return true;
    }
    for p in ["M8", "M9", "S2", "D-LUX", "C-LUX", "V-LUX", "X1", "X2"] {
        if starts_with_body_prefix(trimmed, p, true) {
            return true;
        }
    }
    for p in ["Q", "SL", "CL", "TL"] {
        if starts_with_body_prefix(trimmed, p, true) {
            return true;
        }
    }
    false
}

fn normalize_unknown_vendor(word: &str) -> String {
    let has_alpha = word.chars().any(|c| c.is_ascii_alphabetic());
    let all_caps = has_alpha
        && word
            .chars()
            .all(|c| !c.is_ascii_alphabetic() || c.is_ascii_uppercase());
    if all_caps && word.len() > 3 {
        let mut chars = word.chars();
        let Some(first) = chars.next() else {
            return String::new();
        };
        let mut out = String::with_capacity(word.len());
        out.push(first.to_ascii_uppercase());
        for c in chars {
            out.push(c.to_ascii_lowercase());
        }
        out
    } else {
        word.to_string()
    }
}

/// Splits `UniqueCameraModel` into sanitized `(Vendor, Model)` path components.
pub fn vendor_and_model_from_ucm(ucm: &str) -> Option<(String, String)> {
    let trimmed = ucm.trim();
    if trimmed.is_empty() {
        return None;
    }

    let (raw_vendor, raw_model) =
        if let Some(rest) = match_multiword_vendor_prefix(trimmed, "om digital solutions")
            .or_else(|| match_multiword_vendor_prefix(trimmed, "om system"))
        {
            ("OM System".to_string(), rest)
        } else if let Some(rest) = match_multiword_vendor_prefix(trimmed, "konica minolta") {
            ("Konica Minolta".to_string(), rest)
        } else if let Some(rest) = match_multiword_vendor_prefix(trimmed, "phase one") {
            ("Phase One".to_string(), rest)
        } else {
            let (first, rest) = match trimmed.find(char::is_whitespace) {
                Some(idx) => (&trimmed[..idx], trimmed[idx..].trim()),
                None => (trimmed, ""),
            };
            if let Some(canonical) = map_vendor_first_word(first) {
                (canonical.to_string(), rest)
            } else if trimmed
                .get(..6)
                .is_some_and(|p| p.eq_ignore_ascii_case("iphone"))
                || trimmed
                    .get(..4)
                    .is_some_and(|p| p.eq_ignore_ascii_case("ipad"))
            {
                ("Apple".to_string(), trimmed)
            } else if trimmed
                .get(..5)
                .is_some_and(|p| p.eq_ignore_ascii_case("pixel"))
            {
                ("Google".to_string(), trimmed)
            } else if is_leica_body_ucm(trimmed) {
                ("Leica".to_string(), trimmed)
            } else if starts_with_body_prefix(trimmed, "GR", true) {
                ("Ricoh".to_string(), trimmed)
            } else {
                (normalize_unknown_vendor(first), rest)
            }
        };

    let vendor = sanitize_path_component(&raw_vendor);
    let model_src = if raw_model.is_empty() {
        raw_vendor.as_str()
    } else {
        raw_model
    };
    let model = sanitize_path_component(model_src);
    Some((vendor, model))
}

fn is_safe_relative_dir(rel: &str) -> bool {
    if rel.is_empty()
        || rel.contains('\\')
        || rel.contains(':')
        || rel.contains('\0')
        || rel.starts_with('/')
    {
        return false;
    }
    let parts: Vec<&str> = rel.split('/').collect();
    if parts.len() != 2 {
        return false;
    }
    if parts
        .iter()
        .any(|p| p.is_empty() || *p == "." || *p == "..")
    {
        return false;
    }
    let path = Path::new(rel);
    if path.is_absolute() {
        return false;
    }
    let mut normal_count = 0usize;
    for comp in path.components() {
        match comp {
            Component::Normal(_) => normal_count += 1,
            _ => return false,
        }
    }
    normal_count == 2
}

impl DcpLibraryIndex {
    pub fn parse_tsv(text: &str) -> Self {
        let mut by_ucm_lower = HashMap::new();
        for raw_line in text.lines() {
            let line = raw_line.strip_suffix('\r').unwrap_or(raw_line);
            let trimmed = line.trim();
            if trimmed.is_empty() || trimmed.starts_with('#') {
                continue;
            }
            let mut fields = line.split('\t');
            let (Some(ucm_raw), Some(rel_raw), None) =
                (fields.next(), fields.next(), fields.next())
            else {
                continue;
            };
            let ucm = ucm_raw.trim();
            let rel = rel_raw.trim();
            if ucm.is_empty() || !is_safe_relative_dir(rel) {
                continue;
            }
            by_ucm_lower
                .entry(ucm.to_ascii_lowercase())
                .or_insert_with(|| rel.to_string());
        }
        Self { by_ucm_lower }
    }

    pub fn stats(&self) -> (usize, usize) {
        let mut vendors: HashSet<&str> = HashSet::new();
        let mut models: HashSet<&str> = HashSet::new();
        for rel in self.by_ucm_lower.values() {
            models.insert(rel.as_str());
            if let Some((vendor, _)) = rel.split_once('/') {
                vendors.insert(vendor);
            }
        }
        (vendors.len(), models.len())
    }

    pub fn load_from_root(root: &Path) -> Option<Self> {
        let index_path = root.join(INDEX_FILENAME);
        let text = fs::read_to_string(index_path).ok()?;
        Some(Self::parse_tsv(&text))
    }

    pub fn resolve_model_dir(&self, root: &Path, make: &str, model: &str) -> Option<PathBuf> {
        let model_t = model.trim();
        if model_t.is_empty() {
            return None;
        }
        let make_t = make.trim();

        let mut candidates: Vec<String> = Vec::with_capacity(4);
        candidates.push(model_t.to_string());

        if !make_t.is_empty() {
            let first_word = make_t.split_whitespace().next().unwrap_or("");
            if !first_word.is_empty() {
                candidates.push(format!("{first_word} {model_t}"));
                if first_word != make_t {
                    candidates.push(format!("{make_t} {model_t}"));
                }
            }
        }

        if model_t
            .get(..6)
            .is_some_and(|p| p.eq_ignore_ascii_case("nikon "))
            || make_t.to_ascii_lowercase().contains("nikon")
        {
            let stripped = strip_nikon_prefix(model_t);
            if !stripped.is_empty() {
                candidates.push(format!("Nikon {stripped}"));
            }
        }

        let make_lower = make_t.to_ascii_lowercase();
        if make_lower.contains("om digital")
            || make_lower.contains("om system")
            || make_lower.contains("olympus")
        {
            candidates.push(format!("OM System {model_t}"));
            candidates.push(format!("OM Digital Solutions {model_t}"));
            candidates.push(format!("Olympus {model_t}"));
        }

        for cand in candidates {
            if let Some(rel) = self.by_ucm_lower.get(&cand.to_ascii_lowercase()) {
                let mut out = root.to_path_buf();
                for seg in rel.split('/').filter(|s| !s.is_empty()) {
                    out.push(seg);
                }
                return Some(out);
            }
        }
        None
    }
}

fn push_unique_adobe_source(
    out: &mut Vec<DetectedAdobeSource>,
    seen: &mut HashSet<PathBuf>,
    path: PathBuf,
    label: &str,
    is_user_dir: bool,
) {
    if !path.is_dir() {
        return;
    }
    let key = fs::canonicalize(&path).unwrap_or_else(|_| path.clone());
    if seen.insert(key) {
        out.push(DetectedAdobeSource {
            path,
            label: label.to_string(),
            is_user_dir,
        });
    }
}

pub fn detect_windows_adobe_sources(
    program_data: Option<&std::ffi::OsStr>,
    appdata: Option<&std::ffi::OsStr>,
) -> Vec<DetectedAdobeSource> {
    let mut out = Vec::new();
    let mut seen = HashSet::new();

    let prog_base = program_data
        .filter(|v| !v.is_empty())
        .map(PathBuf::from)
        .unwrap_or_else(|| PathBuf::from(r"C:\ProgramData"));
    push_unique_adobe_source(
        &mut out,
        &mut seen,
        prog_base
            .join("Adobe")
            .join("CameraRaw")
            .join("CameraProfiles"),
        "Adobe CameraRaw (System)",
        false,
    );

    if let Some(app_base) = appdata.filter(|v| !v.is_empty()).map(PathBuf::from) {
        push_unique_adobe_source(
            &mut out,
            &mut seen,
            app_base
                .join("Adobe")
                .join("CameraRaw")
                .join("CameraProfiles"),
            "Adobe CameraRaw (User)",
            true,
        );
    }

    out
}

pub fn detect_macos_adobe_sources(
    system_profiles: &Path,
    dng_converter_profiles: &Path,
    home: Option<&std::ffi::OsStr>,
) -> Vec<DetectedAdobeSource> {
    let mut out = Vec::new();
    let mut seen = HashSet::new();

    if system_profiles.is_dir() {
        push_unique_adobe_source(
            &mut out,
            &mut seen,
            system_profiles.to_path_buf(),
            "Adobe CameraRaw (System)",
            false,
        );
    } else if dng_converter_profiles.is_dir() {
        push_unique_adobe_source(
            &mut out,
            &mut seen,
            dng_converter_profiles.to_path_buf(),
            "Adobe DNG Converter.app",
            false,
        );
    }

    if let Some(home_dir) = home.filter(|v| !v.is_empty()).map(PathBuf::from) {
        push_unique_adobe_source(
            &mut out,
            &mut seen,
            home_dir
                .join("Library")
                .join("Application Support")
                .join("Adobe")
                .join("CameraRaw")
                .join("CameraProfiles"),
            "Adobe CameraRaw (User)",
            true,
        );
    }

    out
}

/// Detects standard Adobe CameraRaw / DNG Converter `.dcp` profile directories on the current OS.
pub fn detect_adobe_profile_sources() -> Vec<DetectedAdobeSource> {
    #[cfg(target_os = "windows")]
    {
        detect_windows_adobe_sources(
            std::env::var_os("ProgramData").as_deref(),
            std::env::var_os("APPDATA").as_deref(),
        )
    }
    #[cfg(target_os = "macos")]
    {
        detect_macos_adobe_sources(
            Path::new("/Library/Application Support/Adobe/CameraRaw/CameraProfiles"),
            Path::new("/Applications/Adobe DNG Converter.app/Contents/Resources/CameraProfiles"),
            std::env::var_os("HOME").as_deref(),
        )
    }
    #[cfg(all(not(target_os = "windows"), not(target_os = "macos")))]
    {
        Vec::new()
    }
}

fn collect_dcps_recursive(
    dir: &Path,
    depth: usize,
    out: &mut Vec<PathBuf>,
    cancel: &AtomicBool,
    on_scan: &mut dyn FnMut(usize),
) {
    if depth > MAX_SCAN_DEPTH || cancel.load(Ordering::Relaxed) {
        return;
    }
    let Ok(entries) = fs::read_dir(dir) else {
        return;
    };
    let mut children: Vec<(PathBuf, fs::FileType)> = Vec::new();
    for entry in entries.filter_map(Result::ok) {
        let Ok(ft) = entry.file_type() else {
            continue;
        };
        if ft.is_symlink() {
            continue;
        }
        if ft.is_dir() || ft.is_file() {
            children.push((entry.path(), ft));
        }
    }
    children.sort_by(|a, b| a.0.cmp(&b.0));
    for (path, ft) in children {
        if cancel.load(Ordering::Relaxed) {
            return;
        }
        if ft.is_dir() {
            collect_dcps_recursive(&path, depth + 1, out, cancel, on_scan);
        } else if ft.is_file()
            && path
                .file_name()
                .and_then(|n| n.to_str())
                .is_some_and(is_dcp_file_name)
        {
            out.push(path);
            on_scan(out.len());
        }
    }
}

fn collect_dcps_flat(dir: &Path, out: &mut Vec<PathBuf>) {
    let Ok(entries) = fs::read_dir(dir) else {
        return;
    };
    let mut children: Vec<PathBuf> = Vec::new();
    for entry in entries.filter_map(Result::ok) {
        let Ok(ft) = entry.file_type() else {
            continue;
        };
        if ft.is_symlink() || !ft.is_file() {
            continue;
        }
        children.push(entry.path());
    }
    children.sort();
    for path in children {
        if path
            .file_name()
            .and_then(|n| n.to_str())
            .is_some_and(is_dcp_file_name)
        {
            out.push(path);
        }
    }
}

/// Scans `<library_root>/<Vendor>/<Model>/*.dcp` and builds `index.tsv` text
/// plus `(vendor_count, model_count)`.
pub fn build_index_tsv_from_library(library_root: &Path) -> Result<(String, usize, usize), String> {
    let mut mapping: BTreeMap<String, String> = BTreeMap::new();
    let mut vendors: BTreeSet<String> = BTreeSet::new();
    let mut models: BTreeSet<(String, String)> = BTreeSet::new();

    if library_root.is_dir() {
        let vendor_entries = fs::read_dir(library_root).map_err(|e| {
            format!(
                "Failed to read library root '{}': {e}",
                library_root.display()
            )
        })?;
        let mut vendor_dirs: Vec<PathBuf> = vendor_entries
            .filter_map(Result::ok)
            .filter(|e| {
                e.file_type()
                    .is_ok_and(|ft| !ft.is_symlink() && ft.is_dir())
            })
            .map(|e| e.path())
            .collect();
        vendor_dirs.sort();

        for v_dir in vendor_dirs {
            let Some(v_name) = v_dir.file_name().and_then(|n| n.to_str()) else {
                continue;
            };
            if v_name.eq_ignore_ascii_case("luts") {
                continue;
            }
            let Ok(model_entries) = fs::read_dir(&v_dir) else {
                continue;
            };
            let mut model_dirs: Vec<PathBuf> = model_entries
                .filter_map(Result::ok)
                .filter(|e| {
                    e.file_type()
                        .is_ok_and(|ft| !ft.is_symlink() && ft.is_dir())
                })
                .map(|e| e.path())
                .collect();
            model_dirs.sort();

            for m_dir in model_dirs {
                let Some(m_name) = m_dir.file_name().and_then(|n| n.to_str()) else {
                    continue;
                };
                let mut dcps = Vec::new();
                collect_dcps_flat(&m_dir, &mut dcps);
                if dcps.is_empty() {
                    continue;
                }
                vendors.insert(v_name.to_string());
                models.insert((v_name.to_string(), m_name.to_string()));
                let rel_dir = format!("{v_name}/{m_name}");

                for dcp_path in dcps {
                    let Ok(bytes) = fs::read(&dcp_path) else {
                        continue;
                    };
                    if let Some(ucm) = read_unique_camera_model(&bytes) {
                        mapping.entry(ucm).or_insert_with(|| rel_dir.clone());
                    }
                }
            }
        }
    }

    let mut out = String::from("# UniqueCameraModel\tVendor/Model\n");
    for (ucm, rel_dir) in &mapping {
        out.push_str(ucm);
        out.push('\t');
        out.push_str(rel_dir);
        out.push('\n');
    }
    Ok((out, vendors.len(), models.len()))
}

fn write_index_tsv_atomic(library_root: &Path, tsv: &str) -> Result<(), String> {
    let index_path = library_root.join(INDEX_FILENAME);
    let tmp_path = library_root.join(format!("{INDEX_FILENAME}.tmp"));
    fs::write(&tmp_path, tsv)
        .map_err(|e| format!("Failed to write '{}': {e}", tmp_path.display()))?;
    if fs::rename(&tmp_path, &index_path).is_err() {
        let _ = fs::remove_file(&tmp_path); // Clean up temp file before direct-write fallback.
        fs::write(&index_path, tsv)
            .map_err(|e| format!("Failed to write '{}': {e}", index_path.display()))?;
    }
    Ok(())
}

/// Rebuilds `index.tsv` atomically from `.dcp` files under `library_root` and returns
/// `(vendor_count, model_count)`.
pub fn rebuild_library_index(library_root: &Path) -> Result<(usize, usize), String> {
    fs::create_dir_all(library_root).map_err(|e| {
        format!(
            "Failed to create library root '{}': {e}",
            library_root.display()
        )
    })?;
    let (tsv, vendors, models) = build_index_tsv_from_library(library_root)?;
    write_index_tsv_atomic(library_root, &tsv)?;
    Ok((vendors, models))
}

fn files_have_equal_bytes(existing_path: &Path, src_bytes: &[u8]) -> Result<bool, String> {
    let meta = fs::metadata(existing_path)
        .map_err(|e| format!("Failed to stat '{}': {e}", existing_path.display()))?;
    if meta.len() != src_bytes.len() as u64 {
        return Ok(false);
    }
    let existing_bytes = fs::read(existing_path)
        .map_err(|e| format!("Failed to read '{}': {e}", existing_path.display()))?;
    Ok(existing_bytes == src_bytes)
}

fn is_supported_canonical_vendor(vendor: &str) -> bool {
    matches!(
        vendor.to_ascii_lowercase().as_str(),
        "nikon" | "sony" | "canon" | "olympus" | "om system"
    )
}

fn push_bounded_error(errors: &mut Vec<String>, msg: String) {
    if errors.len() < MAX_ERROR_MESSAGES {
        errors.push(msg);
    }
}

fn collect_existing_library_models(
    library_root: &Path,
    vendors: &mut BTreeSet<String>,
    models: &mut BTreeSet<(String, String)>,
) {
    if !library_root.is_dir() {
        return;
    }
    let Ok(v_entries) = fs::read_dir(library_root) else {
        return;
    };
    for v_entry in v_entries.filter_map(Result::ok) {
        let v_path = v_entry.path();
        if !v_path.is_dir() {
            continue;
        }
        let Some(v_name) = v_path.file_name().and_then(|n| n.to_str()) else {
            continue;
        };
        if v_name.eq_ignore_ascii_case("luts") {
            continue;
        }
        if let Ok(m_entries) = fs::read_dir(&v_path) {
            for m_entry in m_entries.filter_map(Result::ok) {
                let m_path = m_entry.path();
                if !m_path.is_dir() {
                    continue;
                }
                let Some(m_name) = m_path.file_name().and_then(|n| n.to_str()) else {
                    continue;
                };
                let mut existing = Vec::new();
                collect_dcps_flat(&m_path, &mut existing);
                if !existing.is_empty() {
                    vendors.insert(v_name.to_string());
                    models.insert((v_name.to_string(), m_name.to_string()));
                }
            }
        }
    }
}

/// Imports `.dcp` profiles from Adobe CameraRaw folders, a custom folder, or user-picked `.dcp`
/// files into `<library_root>/<Vendor>/<Model>/<file>.dcp` and atomically rebuilds `index.tsv`.
pub fn import_dcp_sources<F>(
    source: &ImportSource,
    library_root: &Path,
    options: ImportOptions,
    cancel: &AtomicBool,
    mut on_progress: F,
) -> Result<ImportSummary, String>
where
    F: FnMut(&ImportProgress),
{
    let mut sources: Vec<PathBuf> = Vec::new();
    let mut progress = ImportProgress::default();

    let mut report_scan = |scanned: usize| {
        if scanned == 1 || scanned.is_multiple_of(32) {
            progress.scanned = scanned;
            on_progress(&progress);
        }
    };

    match source {
        ImportSource::AdobeDirs(dirs) => {
            if dirs.is_empty() || !dirs.iter().any(|d| d.is_dir()) {
                return Err("No existing Adobe CameraProfiles directories found.".to_string());
            }
            for adobe_root in dirs {
                if cancel.load(Ordering::Relaxed) {
                    break;
                }
                if !adobe_root.is_dir() {
                    continue;
                }
                let camera_dir = adobe_root.join("Camera");
                if camera_dir.is_dir() {
                    collect_dcps_recursive(&camera_dir, 0, &mut sources, cancel, &mut report_scan);
                }
                let adobe_std_dir = adobe_root.join("Adobe Standard");
                if adobe_std_dir.is_dir() && !cancel.load(Ordering::Relaxed) {
                    collect_dcps_flat(&adobe_std_dir, &mut sources);
                    report_scan(sources.len());
                }
            }
        }
        ImportSource::Folder(dir) => {
            if !dir.is_dir() {
                return Err(format!("Folder does not exist: '{}'", dir.display()));
            }
            collect_dcps_recursive(dir, 0, &mut sources, cancel, &mut report_scan);
        }
        ImportSource::Files(files) => {
            let mut valid = Vec::new();
            for path in files {
                if cancel.load(Ordering::Relaxed) {
                    break;
                }
                let Ok(meta) = fs::symlink_metadata(path) else {
                    continue;
                };
                if meta.file_type().is_symlink() || !meta.file_type().is_file() {
                    continue;
                }
                if path
                    .file_name()
                    .and_then(|n| n.to_str())
                    .is_some_and(is_dcp_file_name)
                {
                    valid.push(path.clone());
                }
            }
            valid.sort();
            sources = valid;
        }
    }

    progress.scanned = sources.len();
    progress.total = sources.len();
    on_progress(&progress);

    let mut summary = ImportSummary::default();
    if cancel.load(Ordering::Relaxed) {
        summary.cancelled = true;
        return Ok(summary);
    }

    let filter_supported =
        options.supported_vendors_only && matches!(source, ImportSource::AdobeDirs(_));

    let mut planned_sources: HashMap<PathBuf, PathBuf> = HashMap::new();
    let mut seen_vendors: HashMap<String, String> = HashMap::new();
    let mut dry_vendors: BTreeSet<String> = BTreeSet::new();
    let mut dry_models: BTreeSet<(String, String)> = BTreeSet::new();

    if options.dry_run {
        collect_existing_library_models(library_root, &mut dry_vendors, &mut dry_models);
    }

    for (idx, src_path) in sources.into_iter().enumerate() {
        if cancel.load(Ordering::Relaxed) {
            summary.cancelled = true;
            break;
        }

        let current_name = src_path
            .file_name()
            .and_then(|n| n.to_str())
            .unwrap_or("")
            .to_string();
        progress.processed = idx;
        progress.current_file = current_name;
        on_progress(&progress);

        let src_bytes = match fs::read(&src_path) {
            Ok(b) => b,
            Err(e) => {
                summary.skipped += 1;
                let msg = format!("SKIP (read failed): '{}': {e}", src_path.display());
                summary.skipped_messages.push(msg.clone());
                push_bounded_error(&mut summary.error_messages, msg);
                progress.skipped = summary.skipped;
                progress.processed = idx + 1;
                on_progress(&progress);
                continue;
            }
        };

        let Some(ucm) = read_unique_camera_model(&src_bytes) else {
            summary.skipped += 1;
            let msg = format!("SKIP (no UniqueCameraModel 0xC614): {}", src_path.display());
            summary.skipped_messages.push(msg.clone());
            push_bounded_error(&mut summary.error_messages, msg);
            progress.skipped = summary.skipped;
            progress.processed = idx + 1;
            on_progress(&progress);
            continue;
        };

        let Some((parsed_vendor, model)) = vendor_and_model_from_ucm(&ucm) else {
            summary.skipped += 1;
            let msg = format!("SKIP (empty UniqueCameraModel): {}", src_path.display());
            summary.skipped_messages.push(msg.clone());
            push_bounded_error(&mut summary.error_messages, msg);
            progress.skipped = summary.skipped;
            progress.processed = idx + 1;
            on_progress(&progress);
            continue;
        };

        if filter_supported && !is_supported_canonical_vendor(&parsed_vendor) {
            summary.skipped += 1;
            progress.skipped = summary.skipped;
            progress.processed = idx + 1;
            on_progress(&progress);
            continue;
        }

        let vendor = seen_vendors
            .entry(parsed_vendor.to_ascii_lowercase())
            .or_insert(parsed_vendor)
            .clone();
        let Some(file_name) = src_path.file_name() else {
            summary.skipped += 1;
            progress.skipped = summary.skipped;
            progress.processed = idx + 1;
            on_progress(&progress);
            continue;
        };

        let dst_dir = library_root.join(&vendor).join(&model);
        let dst_path = dst_dir.join(file_name);

        if dst_path.exists() {
            match files_have_equal_bytes(&dst_path, &src_bytes) {
                Ok(true) => {
                    summary.unchanged += 1;
                    progress.unchanged = summary.unchanged;
                }
                Ok(false) => {
                    summary.conflicts += 1;
                    summary.conflict_messages.push(format!(
                        "CONFLICT: '{}' differs from existing '{}'; kept existing",
                        src_path.display(),
                        dst_path.display()
                    ));
                    progress.conflicts = summary.conflicts;
                }
                Err(e) => {
                    summary.skipped += 1;
                    summary.skipped_messages.push(e.clone());
                    push_bounded_error(&mut summary.error_messages, e);
                    progress.skipped = summary.skipped;
                }
            }
            progress.processed = idx + 1;
            on_progress(&progress);
            continue;
        }

        if let Some(prev_src) = planned_sources.get(&dst_path) {
            match fs::read(prev_src) {
                Ok(prev_bytes) if prev_bytes == src_bytes => {
                    summary.unchanged += 1;
                    progress.unchanged = summary.unchanged;
                }
                Ok(_) => {
                    summary.conflicts += 1;
                    summary.conflict_messages.push(format!(
                        "CONFLICT: '{}' differs from planned '{}'; kept first",
                        src_path.display(),
                        dst_path.display()
                    ));
                    progress.conflicts = summary.conflicts;
                }
                Err(e) => {
                    summary.skipped += 1;
                    let msg = format!("Failed to read '{}': {e}", prev_src.display());
                    summary.skipped_messages.push(msg.clone());
                    push_bounded_error(&mut summary.error_messages, msg);
                    progress.skipped = summary.skipped;
                }
            }
            progress.processed = idx + 1;
            on_progress(&progress);
            continue;
        }

        if !options.dry_run {
            if let Err(e) = fs::create_dir_all(&dst_dir) {
                if e.kind() == ErrorKind::PermissionDenied {
                    return Err(format!(
                        "Permission denied creating directory '{}': {e}",
                        dst_dir.display()
                    ));
                }
                summary.skipped += 1;
                let msg = format!("Failed to create directory '{}': {e}", dst_dir.display());
                summary.skipped_messages.push(msg.clone());
                push_bounded_error(&mut summary.error_messages, msg);
                progress.skipped = summary.skipped;
                progress.processed = idx + 1;
                on_progress(&progress);
                continue;
            }
            if let Err(e) = fs::write(&dst_path, &src_bytes) {
                if e.kind() == ErrorKind::PermissionDenied {
                    return Err(format!(
                        "Permission denied writing '{}': {e}",
                        dst_path.display()
                    ));
                }
                summary.skipped += 1;
                let msg = format!("Failed to write '{}': {e}", dst_path.display());
                summary.skipped_messages.push(msg.clone());
                push_bounded_error(&mut summary.error_messages, msg);
                progress.skipped = summary.skipped;
                progress.processed = idx + 1;
                on_progress(&progress);
                continue;
            }
        } else {
            planned_sources.insert(dst_path, src_path);
        }

        summary.copied += 1;
        dry_vendors.insert(vendor.clone());
        dry_models.insert((vendor, model));
        progress.copied = summary.copied;
        progress.processed = idx + 1;
        on_progress(&progress);
    }

    if options.dry_run {
        summary.vendors = dry_vendors.len();
        summary.models = dry_models.len();
    } else if summary.copied > 0
        || summary.unchanged > 0
        || library_root.join(INDEX_FILENAME).is_file()
    {
        let (vendors, models) = rebuild_library_index(library_root)?;
        summary.vendors = vendors;
        summary.models = models;
    }

    Ok(summary)
}

/// Imports `.dcp` profiles from Adobe CameraRaw's `Camera/` and `Adobe Standard/`
/// directories into `<library_root>/<Vendor>/<Model>/<file>.dcp` and rebuilds `index.tsv`.
pub fn import_adobe_profiles(
    adobe_root: &Path,
    library_root: &Path,
    dry_run: bool,
) -> Result<ImportSummary, String> {
    if !adobe_root.is_dir() {
        return Err(format!(
            "Adobe CameraProfiles directory does not exist: '{}'",
            adobe_root.display()
        ));
    }
    let cancel = AtomicBool::new(false);
    import_dcp_sources(
        &ImportSource::AdobeDirs(vec![adobe_root.to_path_buf()]),
        library_root,
        ImportOptions {
            supported_vendors_only: false,
            dry_run,
        },
        &cancel,
        |_| {},
    )
}

#[cfg(test)]
mod tests {
    use super::*;

    struct TempDirGuard(PathBuf);
    impl Drop for TempDirGuard {
        fn drop(&mut self) {
            let _ = fs::remove_dir_all(&self.0);
        }
    }

    fn make_temp_dir(prefix: &str) -> TempDirGuard {
        let unique = format!(
            "{prefix}_{}_{}",
            std::process::id(),
            std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .map(|d| d.as_nanos())
                .unwrap_or(0)
        );
        let root = std::env::temp_dir().join(unique);
        fs::create_dir_all(&root).unwrap();
        TempDirGuard(root)
    }

    fn build_dcp_with_ucm(ucm: Option<&str>, extra_pad: u8) -> Vec<u8> {
        let mut entries: Vec<(u16, u16, u32, Vec<u8>)> = Vec::new();
        if let Some(m) = ucm {
            let mut b = m.as_bytes().to_vec();
            b.push(0);
            entries.push((0xC614, 2, b.len() as u32, b));
        }
        // Minimal ColorMatrix1 (9 SRATIONALs) so it is a valid DCP too
        let mut cm1 = Vec::with_capacity(72);
        for i in 0..9 {
            let num: i32 = if i % 4 == 0 { 10000 } else { 0 };
            cm1.extend_from_slice(&num.to_le_bytes());
            cm1.extend_from_slice(&10000i32.to_le_bytes());
        }
        entries.push((0xC621, 10, 9, cm1));
        if extra_pad > 0 {
            entries.push((0xC6F8, 2, 2, vec![b'A' + extra_pad, 0]));
        }

        let mut buf = Vec::new();
        buf.extend_from_slice(b"II");
        buf.extend_from_slice(&0x4352u16.to_le_bytes());
        buf.extend_from_slice(&8u32.to_le_bytes());
        buf.extend_from_slice(&(entries.len() as u16).to_le_bytes());

        let mut data_cursor = buf.len() + entries.len() * 12 + 4;
        let mut extra = Vec::new();
        for (tag, ft, cnt, data) in &entries {
            buf.extend_from_slice(&tag.to_le_bytes());
            buf.extend_from_slice(&ft.to_le_bytes());
            buf.extend_from_slice(&cnt.to_le_bytes());
            if data.len() <= 4 {
                let mut padded = [0u8; 4];
                padded[..data.len()].copy_from_slice(data);
                buf.extend_from_slice(&padded);
            } else {
                buf.extend_from_slice(&(data_cursor as u32).to_le_bytes());
                extra.extend_from_slice(data);
                data_cursor += data.len();
            }
        }
        buf.extend_from_slice(&0u32.to_le_bytes());
        buf.extend_from_slice(&extra);
        buf
    }

    #[test]
    fn test_vendor_and_model_mapping_and_sanitize() {
        assert_eq!(
            vendor_and_model_from_ucm("Nikon D300S"),
            Some(("Nikon".to_string(), "D300S".to_string()))
        );
        assert_eq!(
            vendor_and_model_from_ucm("NIKON Z 8"),
            Some(("Nikon".to_string(), "Z 8".to_string()))
        );
        assert_eq!(
            vendor_and_model_from_ucm("Canon EOS R5"),
            Some(("Canon".to_string(), "EOS R5".to_string()))
        );
        assert_eq!(
            vendor_and_model_from_ucm("SONY ILCE-7M4"),
            Some(("Sony".to_string(), "ILCE-7M4".to_string()))
        );
        assert_eq!(
            vendor_and_model_from_ucm("FUJIFILM X-T5"),
            Some(("Fujifilm".to_string(), "X-T5".to_string()))
        );
        assert_eq!(
            vendor_and_model_from_ucm("OM Digital Solutions OM-1"),
            Some(("OM System".to_string(), "OM-1".to_string()))
        );
        assert_eq!(
            vendor_and_model_from_ucm("OM System OM-1"),
            Some(("OM System".to_string(), "OM-1".to_string()))
        );
        assert_eq!(
            vendor_and_model_from_ucm("OLYMPUS E-M1MarkIII"),
            Some(("Olympus".to_string(), "E-M1MarkIII".to_string()))
        );
        assert_eq!(
            vendor_and_model_from_ucm("PENTAX K-1"),
            Some(("Pentax".to_string(), "K-1".to_string()))
        );
        assert_eq!(
            vendor_and_model_from_ucm("RICOH GR III"),
            Some(("Ricoh".to_string(), "GR III".to_string()))
        );
        assert_eq!(
            vendor_and_model_from_ucm("SIGMA fp L"),
            Some(("Sigma".to_string(), "fp L".to_string()))
        );
        assert_eq!(
            vendor_and_model_from_ucm("Hasselblad X2D 100C"),
            Some(("Hasselblad".to_string(), "X2D 100C".to_string()))
        );
        assert_eq!(
            vendor_and_model_from_ucm("iPhone10,1 back camera"),
            Some(("Apple".to_string(), "iPhone10,1 back camera".to_string()))
        );
        assert_eq!(
            vendor_and_model_from_ucm("M8 Digital Camera"),
            Some(("Leica".to_string(), "M8 Digital Camera".to_string()))
        );
        assert_eq!(
            vendor_and_model_from_ucm("CASIO EX-ZR100"),
            Some(("Casio".to_string(), "EX-ZR100".to_string()))
        );
        assert_eq!(
            vendor_and_model_from_ucm("Casio EX-F1"),
            Some(("Casio".to_string(), "EX-F1".to_string()))
        );
        assert_eq!(
            vendor_and_model_from_ucm("HUAWEI P30"),
            Some(("Huawei".to_string(), "P30".to_string()))
        );
        assert_eq!(
            vendor_and_model_from_ucm("Phase One IQ4"),
            Some(("Phase One".to_string(), "IQ4".to_string()))
        );
        assert_eq!(
            vendor_and_model_from_ucm("Pixel 7 Pro"),
            Some(("Google".to_string(), "Pixel 7 Pro".to_string()))
        );
        assert_eq!(
            vendor_and_model_from_ucm("GR III"),
            Some(("Ricoh".to_string(), "GR III".to_string()))
        );
        assert_eq!(
            vendor_and_model_from_ucm("Konica Minolta DYNAX 7D"),
            Some(("Konica Minolta".to_string(), "DYNAX 7D".to_string()))
        );
        assert_eq!(
            vendor_and_model_from_ucm("SOMEBRAND X1"),
            Some(("Somebrand".to_string(), "X1".to_string()))
        );
        assert_eq!(sanitize_path_component("A/B:C*?. "), "A_B_C__");
        assert_eq!(vendor_and_model_from_ucm("   "), None);
    }

    #[test]
    fn test_parse_tsv_strict_and_path_safety() {
        let tsv = "# comment\r\n\
            \r\n\
            Canon EOS R5\tCanon/EOS R5\r\n\
            Bad3Col\tCanon/EOS R5\textra\r\n\
            Bad1Col\r\n\
            BadTraversal1\t..\\..\\etc\r\n\
            BadTraversal2\tNikon/../x\r\n\
            BadAbs\t/abs/x\r\n\
            BadDepth1\tNikon\r\n\
            BadDepth3\tNikon/D300S/sub\r\n\
            BadColon\tC:/Nikon\r\n\
            Nikon D300S\tNikon/D300S\n";

        let index = DcpLibraryIndex::parse_tsv(tsv);
        let root = Path::new("/tmp/dcp_lib");
        assert_eq!(
            index.resolve_model_dir(root, "Canon", "Canon EOS R5"),
            Some(root.join("Canon/EOS R5"))
        );
        assert_eq!(
            index.resolve_model_dir(root, "NIKON CORPORATION", "NIKON D300S"),
            Some(root.join("Nikon/D300S"))
        );
        assert_eq!(index.resolve_model_dir(root, "", "Bad3Col"), None);
        assert_eq!(index.resolve_model_dir(root, "", "Bad1Col"), None);
        assert_eq!(index.resolve_model_dir(root, "", "BadTraversal1"), None);
        assert_eq!(index.resolve_model_dir(root, "", "BadTraversal2"), None);
        assert_eq!(index.resolve_model_dir(root, "", "BadAbs"), None);
        assert_eq!(index.resolve_model_dir(root, "", "BadDepth1"), None);
        assert_eq!(index.resolve_model_dir(root, "", "BadDepth3"), None);
        assert_eq!(index.resolve_model_dir(root, "", "BadColon"), None);
        assert!(!is_safe_relative_dir("..\\..\\etc"));
        assert!(!is_safe_relative_dir("Nikon/../x"));
        assert!(!is_safe_relative_dir("/abs/x"));
        assert!(is_safe_relative_dir("Phase One/IQ4"));
    }

    #[test]
    fn test_index_resolve_examples() {
        let tsv = "\
# UniqueCameraModel\tVendor/Model
Canon EOS R5\tCanon/EOS R5
NIKON Z 8\tNikon/Z 8
Nikon D300S\tNikon/D300S
Sony ILCE-7M4\tSony/ILCE-7M4
";
        let index = DcpLibraryIndex::parse_tsv(tsv);
        let root = Path::new("/tmp/dcp_lib");

        assert_eq!(
            index.resolve_model_dir(root, "NIKON CORPORATION", "NIKON D300S"),
            Some(root.join("Nikon/D300S"))
        );
        assert_eq!(
            index.resolve_model_dir(root, "NIKON CORPORATION", "NIKON Z 8"),
            Some(root.join("Nikon/Z 8"))
        );
        assert_eq!(
            index.resolve_model_dir(root, "SONY", "ILCE-7M4"),
            Some(root.join("Sony/ILCE-7M4"))
        );
        assert_eq!(
            index.resolve_model_dir(root, "Canon", "Canon EOS R5"),
            Some(root.join("Canon/EOS R5"))
        );
        assert_eq!(index.resolve_model_dir(root, "NIKON", "   "), None);
    }

    #[test]
    fn test_import_idempotent_conflict_skip_and_dry_run() {
        let guard = make_temp_dir("rawpicker_dcp_import_test");
        let adobe = guard.0.join("adobe");
        let lib = guard.0.join("lib");

        let cam_d300s = adobe.join("Camera").join("Nikon D300S");
        let cam_sony = adobe.join("Camera").join("Sony ILCE-7M4");
        let std_dir = adobe.join("Adobe Standard");
        fs::create_dir_all(&cam_d300s).unwrap();
        fs::create_dir_all(&cam_sony).unwrap();
        fs::create_dir_all(&std_dir).unwrap();

        let d300s_neutral = build_dcp_with_ucm(Some("Nikon D300S"), 0);
        let d300s_std = build_dcp_with_ucm(Some("Nikon D300S"), 1);
        let sony_std = build_dcp_with_ucm(Some("Sony ILCE-7M4"), 0);
        let no_ucm = build_dcp_with_ucm(None, 0);

        fs::write(
            cam_d300s.join("Nikon D300S Camera Neutral v4.dcp"),
            &d300s_neutral,
        )
        .unwrap();
        fs::write(std_dir.join("Nikon D300S Adobe Standard.dcp"), &d300s_std).unwrap();
        fs::write(cam_sony.join("Sony ILCE-7M4 Adobe Standard.DCP"), &sony_std).unwrap();
        fs::write(cam_sony.join("broken_no_ucm.dcp"), &no_ucm).unwrap();

        // Dry run must not write anything
        let dry = import_adobe_profiles(&adobe, &lib, true).unwrap();
        assert_eq!(dry.copied, 3);
        assert_eq!(dry.skipped, 1);
        assert_eq!(dry.conflicts, 0);
        assert_eq!(dry.vendors, 2);
        assert_eq!(dry.models, 2);
        assert!(!lib.exists());

        // Real import
        let res1 = import_adobe_profiles(&adobe, &lib, false).unwrap();
        assert_eq!(res1.copied, 3);
        assert_eq!(res1.unchanged, 0);
        assert_eq!(res1.conflicts, 0);
        assert_eq!(res1.skipped, 1);
        assert_eq!(res1.vendors, 2);
        assert_eq!(res1.models, 2);
        assert!(lib
            .join("Nikon/D300S/Nikon D300S Camera Neutral v4.dcp")
            .is_file());
        assert!(lib
            .join("Nikon/D300S/Nikon D300S Adobe Standard.dcp")
            .is_file());
        assert!(lib
            .join("Sony/ILCE-7M4/Sony ILCE-7M4 Adobe Standard.DCP")
            .is_file());

        let index_txt = fs::read_to_string(lib.join(INDEX_FILENAME)).unwrap();
        assert!(index_txt.starts_with('#'));
        assert!(index_txt.contains("Nikon D300S\tNikon/D300S"));
        assert!(index_txt.contains("Sony ILCE-7M4\tSony/ILCE-7M4"));

        // Re-run idempotent
        let res2 = import_adobe_profiles(&adobe, &lib, false).unwrap();
        assert_eq!(res2.copied, 0);
        assert_eq!(res2.unchanged, 3);
        assert_eq!(res2.conflicts, 0);
        assert_eq!(res2.skipped, 1);

        // Modify source to create a conflict; existing must be preserved
        let modified = build_dcp_with_ucm(Some("Nikon D300S"), 9);
        fs::write(
            cam_d300s.join("Nikon D300S Camera Neutral v4.dcp"),
            &modified,
        )
        .unwrap();
        let res3 = import_adobe_profiles(&adobe, &lib, false).unwrap();
        assert_eq!(res3.copied, 0);
        assert_eq!(res3.unchanged, 2);
        assert_eq!(res3.conflicts, 1);
        assert_eq!(
            fs::read(lib.join("Nikon/D300S/Nikon D300S Camera Neutral v4.dcp")).unwrap(),
            d300s_neutral
        );
    }

    #[test]
    fn resolve_matches_om_digital_to_om_system_dcp() {
        let tmp = std::env::temp_dir().join(format!(
            "rawpicker_dcp_om_{}",
            std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .map(|d| d.as_nanos())
                .unwrap_or(0)
        ));
        let om_dir = tmp.join("OM System").join("OM-1");
        fs::create_dir_all(&om_dir).unwrap();
        let dcp_path = om_dir.join("OM System OM-1 Adobe Standard.dcp");
        fs::write(&dcp_path, &build_dcp_with_ucm(Some("OM System OM-1"), 0)).unwrap();

        let idx = DcpLibraryIndex::parse_tsv("OM System OM-1\tOM System/OM-1\n");
        let resolved = idx.resolve_model_dir(&tmp, "OM Digital Solutions", "OM-1");
        assert_eq!(resolved.as_deref(), Some(om_dir.as_path()));
        let _ = fs::remove_dir_all(&tmp);
    }

    #[test]
    fn test_folder_and_files_import_never_filter_vendors() {
        let guard = make_temp_dir("rawpicker_dcp_folder_files");
        let src_dir = guard.0.join("src");
        let nested = src_dir.join("sub").join("deep");
        let lib = guard.0.join("lib");
        fs::create_dir_all(&nested).unwrap();

        let fuji = build_dcp_with_ucm(Some("Fujifilm X-T5"), 0);
        let nikon = build_dcp_with_ucm(Some("NIKON Z 8"), 0);
        let leica = build_dcp_with_ucm(Some("M8 Digital Camera"), 0);

        let f1 = src_dir.join("Fujifilm X-T5 Provia.dcp");
        let f2 = nested.join("NIKON Z 8 Camera Standard.dcp");
        let f3 = src_dir.join("Leica M8.DCP");
        let ignored = src_dir.join("notes.txt");
        fs::write(&f1, &fuji).unwrap();
        fs::write(&f2, &nikon).unwrap();
        fs::write(&f3, &leica).unwrap();
        fs::write(&ignored, b"not a dcp").unwrap();

        let cancel = AtomicBool::new(false);
        let mut progress_events = 0usize;
        let summary = import_dcp_sources(
            &ImportSource::Folder(src_dir.clone()),
            &lib,
            ImportOptions {
                supported_vendors_only: true,
                dry_run: false,
            },
            &cancel,
            |_| {
                progress_events += 1;
            },
        )
        .unwrap();

        assert!(!summary.cancelled);
        assert_eq!(summary.copied, 3);
        assert_eq!(summary.skipped, 0);
        assert_eq!(summary.vendors, 3);
        assert_eq!(summary.models, 3);
        assert!(progress_events > 0);
        assert!(lib.join("Fujifilm/X-T5/Fujifilm X-T5 Provia.dcp").is_file());
        assert!(lib
            .join("Nikon/Z 8/NIKON Z 8 Camera Standard.dcp")
            .is_file());
        assert!(lib.join("Leica/M8 Digital Camera/Leica M8.DCP").is_file());

        // Multi-file import to fresh lib ignores non-.dcp and also ignores vendor filter
        let lib2 = guard.0.join("lib2");
        let summary2 = import_dcp_sources(
            &ImportSource::Files(vec![f1, ignored]),
            &lib2,
            ImportOptions {
                supported_vendors_only: true,
                dry_run: false,
            },
            &cancel,
            |_| {},
        )
        .unwrap();
        assert_eq!(summary2.copied, 1);
        assert_eq!(summary2.vendors, 1);
        assert_eq!(summary2.models, 1);
    }

    #[test]
    fn test_adobe_supported_vendors_only_filter() {
        let guard = make_temp_dir("rawpicker_dcp_vendor_filter");
        let adobe = guard.0.join("adobe");
        let cam_dir = adobe.join("Camera");
        let std_dir = adobe.join("Adobe Standard");
        let lib = guard.0.join("lib");
        fs::create_dir_all(&cam_dir).unwrap();
        fs::create_dir_all(&std_dir).unwrap();

        fs::write(
            cam_dir.join("nikon.dcp"),
            build_dcp_with_ucm(Some("Nikon Z 8"), 0),
        )
        .unwrap();
        fs::write(
            cam_dir.join("sony.dcp"),
            build_dcp_with_ucm(Some("Sony ILCE-7M4"), 0),
        )
        .unwrap();
        fs::write(
            cam_dir.join("canon.dcp"),
            build_dcp_with_ucm(Some("Canon EOS R5"), 0),
        )
        .unwrap();
        fs::write(
            cam_dir.join("oly.dcp"),
            build_dcp_with_ucm(Some("OLYMPUS E-M1MarkIII"), 0),
        )
        .unwrap();
        fs::write(
            cam_dir.join("om.dcp"),
            build_dcp_with_ucm(Some("OM Digital Solutions OM-1"), 0),
        )
        .unwrap();
        fs::write(
            std_dir.join("fuji.dcp"),
            build_dcp_with_ucm(Some("Fujifilm X-T5"), 0),
        )
        .unwrap();
        fs::write(
            std_dir.join("pana.dcp"),
            build_dcp_with_ucm(Some("Panasonic DC-S5"), 0),
        )
        .unwrap();

        let cancel = AtomicBool::new(false);
        let summary = import_dcp_sources(
            &ImportSource::AdobeDirs(vec![adobe]),
            &lib,
            ImportOptions {
                supported_vendors_only: true,
                dry_run: false,
            },
            &cancel,
            |_| {},
        )
        .unwrap();

        assert_eq!(summary.copied, 5);
        assert_eq!(summary.skipped, 2);
        assert!(summary.error_messages.is_empty());
        assert_eq!(summary.vendors, 5);
        assert_eq!(summary.models, 5);
        assert!(!lib.join("Fujifilm").exists());
        assert!(!lib.join("Panasonic").exists());
    }

    #[test]
    fn test_corrupt_single_file_skipped_without_abort_and_errors_capped() {
        let guard = make_temp_dir("rawpicker_dcp_corrupt_skip");
        let src = guard.0.join("src");
        let lib = guard.0.join("lib");
        fs::create_dir_all(&src).unwrap();

        fs::write(
            src.join("00_valid.dcp"),
            build_dcp_with_ucm(Some("Nikon Z 8"), 0),
        )
        .unwrap();
        for i in 0..25 {
            fs::write(src.join(format!("01_corrupt_{i:02}.dcp")), b"CORRUPT").unwrap();
        }
        fs::write(
            src.join("99_valid.dcp"),
            build_dcp_with_ucm(Some("Canon EOS R5"), 0),
        )
        .unwrap();

        let cancel = AtomicBool::new(false);
        let summary = import_dcp_sources(
            &ImportSource::Folder(src),
            &lib,
            ImportOptions::default(),
            &cancel,
            |_| {},
        )
        .unwrap();

        assert_eq!(summary.copied, 2);
        assert_eq!(summary.skipped, 25);
        assert_eq!(summary.error_messages.len(), MAX_ERROR_MESSAGES);
        assert_eq!(summary.vendors, 2);
        assert_eq!(summary.models, 2);
    }

    #[test]
    fn test_import_cancellation_stops_cleanly() {
        let guard = make_temp_dir("rawpicker_dcp_cancel");
        let src = guard.0.join("src");
        let lib = guard.0.join("lib");
        fs::create_dir_all(&src).unwrap();

        for i in 0..6 {
            fs::write(
                src.join(format!("cam_{i:02}.dcp")),
                build_dcp_with_ucm(Some(&format!("Nikon Z {i}")), i as u8),
            )
            .unwrap();
        }

        let cancel = AtomicBool::new(false);
        let summary = import_dcp_sources(
            &ImportSource::Folder(src),
            &lib,
            ImportOptions::default(),
            &cancel,
            |p| {
                if p.copied >= 2 {
                    cancel.store(true, Ordering::Relaxed);
                }
            },
        )
        .unwrap();

        assert!(summary.cancelled);
        assert_eq!(summary.copied, 2);
        assert!(lib.join(INDEX_FILENAME).is_file());
        assert_eq!(summary.vendors, 1);
        assert_eq!(summary.models, 2);
    }

    #[test]
    fn test_rebuild_library_index_atomic_and_stats() {
        let guard = make_temp_dir("rawpicker_dcp_rebuild");
        let lib = guard.0.join("lib");
        let nikon_dir = lib.join("Nikon").join("Z 8");
        let sony_dir = lib.join("Sony").join("ILCE-7M4");
        fs::create_dir_all(&nikon_dir).unwrap();
        fs::create_dir_all(&sony_dir).unwrap();

        fs::write(
            nikon_dir.join("z8_std.dcp"),
            build_dcp_with_ucm(Some("NIKON Z 8"), 0),
        )
        .unwrap();
        fs::write(
            nikon_dir.join("z8_vivid.dcp"),
            build_dcp_with_ucm(Some("Nikon Z 8"), 1),
        )
        .unwrap();
        fs::write(
            sony_dir.join("a7m4.dcp"),
            build_dcp_with_ucm(Some("Sony ILCE-7M4"), 0),
        )
        .unwrap();

        let (vendors, models) = rebuild_library_index(&lib).unwrap();
        assert_eq!((vendors, models), (2, 2));
        assert!(lib.join(INDEX_FILENAME).is_file());
        assert!(!lib.join("index.tsv.tmp").exists());

        let loaded = DcpLibraryIndex::load_from_root(&lib).unwrap();
        assert_eq!(loaded.stats(), (2, 2));
    }

    #[test]
    fn test_detect_adobe_sources_helpers() {
        let guard = make_temp_dir("rawpicker_adobe_detect");
        let prog_data = guard.0.join("ProgramData");
        let app_data = guard.0.join("AppData");
        let sys_cam = prog_data.join("Adobe/CameraRaw/CameraProfiles");
        let usr_cam = app_data.join("Adobe/CameraRaw/CameraProfiles");
        fs::create_dir_all(&sys_cam).unwrap();
        fs::create_dir_all(&usr_cam).unwrap();

        let win =
            detect_windows_adobe_sources(Some(prog_data.as_os_str()), Some(app_data.as_os_str()));
        assert_eq!(win.len(), 2);
        assert!(!win[0].is_user_dir);
        assert!(win[1].is_user_dir);

        // macOS fallback to DNG Converter.app only when system CameraProfiles is absent
        let mac_sys = guard.0.join("mac_sys_missing");
        let mac_dng = guard.0.join("dng_converter");
        let mac_home = guard.0.join("home");
        fs::create_dir_all(&mac_dng).unwrap();
        let mac1 = detect_macos_adobe_sources(&mac_sys, &mac_dng, Some(mac_home.as_os_str()));
        assert_eq!(mac1.len(), 1);
        assert_eq!(mac1[0].path, mac_dng);

        fs::create_dir_all(&mac_sys).unwrap();
        let mac2 = detect_macos_adobe_sources(&mac_sys, &mac_dng, Some(mac_home.as_os_str()));
        assert_eq!(mac2.len(), 1);
        assert_eq!(mac2[0].path, mac_sys);
    }

    #[test]
    fn test_import_empty_or_unusable_folder_does_not_create_index() {
        let guard = make_temp_dir("rawpicker_dcp_empty_import");
        let empty_src = guard.0.join("empty_src");
        let corrupt_src = guard.0.join("corrupt_src");
        let lib = guard.0.join("lib");
        fs::create_dir_all(&empty_src).unwrap();
        fs::create_dir_all(&corrupt_src).unwrap();
        fs::write(corrupt_src.join("broken.dcp"), b"not a valid dcp").unwrap();

        let cancel = AtomicBool::new(false);
        let empty_summary = import_dcp_sources(
            &ImportSource::Folder(empty_src),
            &lib,
            ImportOptions::default(),
            &cancel,
            |_| {},
        )
        .unwrap();
        assert_eq!(empty_summary.copied, 0);
        assert_eq!(empty_summary.unchanged, 0);
        assert_eq!(empty_summary.vendors, 0);
        assert_eq!(empty_summary.models, 0);
        assert!(!lib.join(INDEX_FILENAME).exists());

        let corrupt_summary = import_dcp_sources(
            &ImportSource::Folder(corrupt_src),
            &lib,
            ImportOptions::default(),
            &cancel,
            |_| {},
        )
        .unwrap();
        assert_eq!(corrupt_summary.copied, 0);
        assert_eq!(corrupt_summary.unchanged, 0);
        assert_eq!(corrupt_summary.skipped, 1);
        assert_eq!(corrupt_summary.vendors, 0);
        assert_eq!(corrupt_summary.models, 0);
        assert!(!lib.join(INDEX_FILENAME).exists());
    }

    #[test]
    fn test_build_index_and_existing_models_ignore_luts_directory() {
        let guard = make_temp_dir("rawpicker_dcp_ignore_luts");
        let lib = guard.0.join("lib");

        let nikon_dir = lib.join("Nikon").join("Z 8");
        fs::create_dir_all(&nikon_dir).unwrap();
        fs::write(
            nikon_dir.join("z8_std.dcp"),
            build_dcp_with_ucm(Some("NIKON Z 8"), 0),
        )
        .unwrap();

        // Populate `<lib>/luts/...` including a stray `.dcp` at depth 2 (`luts/Nikon/stray.dcp`)
        // to ensure `luts/` is never treated as a camera vendor directory.
        let luts_vendor_dir = lib.join("luts").join("Nikon");
        let luts_model_dir = luts_vendor_dir.join("Z 8");
        fs::create_dir_all(&luts_model_dir).unwrap();
        fs::write(luts_model_dir.join("NX_Studio.cube"), b"LUT_3D_SIZE 2\n").unwrap();
        fs::write(
            luts_vendor_dir.join("stray.dcp"),
            build_dcp_with_ucm(Some("Fake LUT Camera"), 0),
        )
        .unwrap();

        let (tsv, vendors, models) = build_index_tsv_from_library(&lib).unwrap();
        assert_eq!((vendors, models), (1, 1));
        assert!(tsv.contains("NIKON Z 8\tNikon/Z 8"));
        assert!(!tsv.contains("luts/"));
        assert!(!tsv.contains("Fake LUT Camera"));

        let mut dry_vendors = BTreeSet::new();
        let mut dry_models = BTreeSet::new();
        collect_existing_library_models(&lib, &mut dry_vendors, &mut dry_models);
        assert_eq!(dry_vendors.len(), 1);
        assert!(dry_vendors.contains("Nikon"));
        assert!(!dry_vendors.contains("luts"));
        assert_eq!(dry_models.len(), 1);
    }
}
