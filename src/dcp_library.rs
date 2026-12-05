//! On-disk DCP profile library layout, vendor/model normalization, Adobe CameraRaw
//! profile importer, and `index.tsv` indexing/lookup.

use std::collections::{BTreeMap, BTreeSet, HashMap};
use std::fs;
use std::path::{Component, Path, PathBuf};

use crate::dcp::read_unique_camera_model;

pub const INDEX_FILENAME: &str = "index.tsv";

#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct DcpLibraryIndex {
    /// Maps lowercased `UniqueCameraModel` to relative `<Vendor>/<Model>` path.
    by_ucm_lower: HashMap<String, String>,
}

#[derive(Debug, Clone, Default)]
pub struct ImportSummary {
    pub vendors: usize,
    pub models: usize,
    pub copied: usize,
    pub unchanged: usize,
    pub conflicts: usize,
    pub skipped: usize,
    pub conflict_messages: Vec<String>,
    pub skipped_messages: Vec<String>,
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

/// Sanitizes a single path component (`Vendor` or `Model`).
///
/// Replaces `/ \ : * ? " < > |` and control chars with `_`, trims leading spaces
/// and trailing dots/spaces, and falls back to `"_"` if empty or dot-only.
pub fn sanitize_path_component(raw: &str) -> String {
    let mut out = String::with_capacity(raw.len());
    for ch in raw.chars() {
        let bad = matches!(ch, '/' | '\\' | ':' | '*' | '?' | '"' | '<' | '>' | '|')
            || ch.is_control();
        out.push(if bad { '_' } else { ch });
    }
    let trimmed = out.trim_start_matches(' ').trim_end_matches(['.', ' ']);
    if trimmed.is_empty() || trimmed == "." || trimmed == ".." {
        "_".to_string()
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
        if let Some(rest) = match_multiword_vendor_prefix(trimmed, "om digital solutions") {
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
    if parts.iter().any(|p| p.is_empty() || *p == "." || *p == "..") {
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

fn collect_dcps_recursive(dir: &Path, out: &mut Vec<PathBuf>) {
    let Ok(entries) = fs::read_dir(dir) else {
        return;
    };
    let mut children: Vec<PathBuf> = entries
        .filter_map(Result::ok)
        .map(|e| e.path())
        .collect();
    children.sort();
    for path in children {
        if path.is_dir() {
            collect_dcps_recursive(&path, out);
        } else if path.is_file()
            && path
                .file_name()
                .and_then(|n| n.to_str())
                .is_some_and(is_dcp_file_name)
        {
            out.push(path);
        }
    }
}

fn collect_dcps_flat(dir: &Path, out: &mut Vec<PathBuf>) {
    let Ok(entries) = fs::read_dir(dir) else {
        return;
    };
    let mut children: Vec<PathBuf> = entries
        .filter_map(Result::ok)
        .map(|e| e.path())
        .collect();
    children.sort();
    for path in children {
        if path.is_file()
            && path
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
        let vendor_entries = fs::read_dir(library_root)
            .map_err(|e| format!("Failed to read library root '{}': {e}", library_root.display()))?;
        let mut vendor_dirs: Vec<PathBuf> = vendor_entries
            .filter_map(Result::ok)
            .map(|e| e.path())
            .filter(|p| p.is_dir())
            .collect();
        vendor_dirs.sort();

        for v_dir in vendor_dirs {
            let Some(v_name) = v_dir.file_name().and_then(|n| n.to_str()) else {
                continue;
            };
            let Ok(model_entries) = fs::read_dir(&v_dir) else {
                continue;
            };
            let mut model_dirs: Vec<PathBuf> = model_entries
                .filter_map(Result::ok)
                .map(|e| e.path())
                .filter(|p| p.is_dir())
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

    let mut sources = Vec::new();
    let camera_dir = adobe_root.join("Camera");
    if camera_dir.is_dir() {
        collect_dcps_recursive(&camera_dir, &mut sources);
    }
    let adobe_std_dir = adobe_root.join("Adobe Standard");
    if adobe_std_dir.is_dir() {
        collect_dcps_flat(&adobe_std_dir, &mut sources);
    }

    let mut summary = ImportSummary::default();
    let mut planned_sources: HashMap<PathBuf, PathBuf> = HashMap::new();
    let mut seen_vendors: HashMap<String, String> = HashMap::new();
    let mut dry_vendors: BTreeSet<String> = BTreeSet::new();
    let mut dry_models: BTreeSet<(String, String)> = BTreeSet::new();

    if dry_run && library_root.is_dir() {
        if let Ok(v_entries) = fs::read_dir(library_root) {
            for v_entry in v_entries.filter_map(Result::ok) {
                let v_path = v_entry.path();
                if !v_path.is_dir() {
                    continue;
                }
                let Some(v_name) = v_path.file_name().and_then(|n| n.to_str()) else {
                    continue;
                };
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
                            dry_vendors.insert(v_name.to_string());
                            dry_models.insert((v_name.to_string(), m_name.to_string()));
                        }
                    }
                }
            }
        }
    }

    for src_path in sources {
        let src_bytes = fs::read(&src_path)
            .map_err(|e| format!("Failed to read '{}': {e}", src_path.display()))?;
        let Some(ucm) = read_unique_camera_model(&src_bytes) else {
            summary.skipped += 1;
            summary.skipped_messages.push(format!(
                "SKIP (no UniqueCameraModel 0xC614): {}",
                src_path.display()
            ));
            continue;
        };
        let Some((parsed_vendor, model)) = vendor_and_model_from_ucm(&ucm) else {
            summary.skipped += 1;
            summary.skipped_messages.push(format!(
                "SKIP (empty UniqueCameraModel): {}",
                src_path.display()
            ));
            continue;
        };
        let vendor = seen_vendors
            .entry(parsed_vendor.to_ascii_lowercase())
            .or_insert(parsed_vendor)
            .clone();
        let Some(file_name) = src_path.file_name() else {
            summary.skipped += 1;
            continue;
        };

        let dst_dir = library_root.join(&vendor).join(&model);
        let dst_path = dst_dir.join(file_name);

        if dst_path.exists() {
            if files_have_equal_bytes(&dst_path, &src_bytes)? {
                summary.unchanged += 1;
            } else {
                summary.conflicts += 1;
                summary.conflict_messages.push(format!(
                    "CONFLICT: '{}' differs from existing '{}'; kept existing",
                    src_path.display(),
                    dst_path.display()
                ));
            }
            continue;
        }

        if let Some(prev_src) = planned_sources.get(&dst_path) {
            let prev_bytes = fs::read(prev_src)
                .map_err(|e| format!("Failed to read '{}': {e}", prev_src.display()))?;
            if prev_bytes == src_bytes {
                summary.unchanged += 1;
            } else {
                summary.conflicts += 1;
                summary.conflict_messages.push(format!(
                    "CONFLICT: '{}' differs from planned '{}'; kept first",
                    src_path.display(),
                    dst_path.display()
                ));
            }
            continue;
        }

        summary.copied += 1;
        dry_vendors.insert(vendor.clone());
        dry_models.insert((vendor, model));

        if dry_run {
            planned_sources.insert(dst_path, src_path);
        } else {
            fs::create_dir_all(&dst_dir).map_err(|e| {
                format!("Failed to create directory '{}': {e}", dst_dir.display())
            })?;
            fs::write(&dst_path, &src_bytes)
                .map_err(|e| format!("Failed to write '{}': {e}", dst_path.display()))?;
        }
    }

    if dry_run {
        summary.vendors = dry_vendors.len();
        summary.models = dry_models.len();
    } else {
        fs::create_dir_all(library_root).map_err(|e| {
            format!(
                "Failed to create library root '{}': {e}",
                library_root.display()
            )
        })?;
        let (tsv, vendors, models) = build_index_tsv_from_library(library_root)?;
        let index_path = library_root.join(INDEX_FILENAME);
        fs::write(&index_path, tsv)
            .map_err(|e| format!("Failed to write '{}': {e}", index_path.display()))?;
        summary.vendors = vendors;
        summary.models = models;
    }

    Ok(summary)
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

        fs::write(cam_d300s.join("Nikon D300S Camera Neutral v4.dcp"), &d300s_neutral).unwrap();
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
        assert!(lib.join("Nikon/D300S/Nikon D300S Camera Neutral v4.dcp").is_file());
        assert!(lib.join("Nikon/D300S/Nikon D300S Adobe Standard.dcp").is_file());
        assert!(lib.join("Sony/ILCE-7M4/Sony ILCE-7M4 Adobe Standard.DCP").is_file());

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
        fs::write(cam_d300s.join("Nikon D300S Camera Neutral v4.dcp"), &modified).unwrap();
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
}
