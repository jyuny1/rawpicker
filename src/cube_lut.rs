use std::collections::{HashMap, HashSet};
use std::fs::{self, File, OpenOptions};
use std::io::{BufRead, BufReader, Write};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};

use crate::dcp_library::{
    sanitize_path_component, starts_with_known_vendor, vendor_and_model_from_ucm,
};

const MIN_LUT_SIZE: u32 = 2;
const MAX_LUT_SIZE: u32 = 129;
const DEFAULT_SHAPER_GAMMA: f32 = 2.2;

static LUT_LIBRARY_GENERATION: AtomicU64 = AtomicU64::new(1);
static TMP_WRITE_COUNTER: AtomicU64 = AtomicU64::new(1);

/// Input color space expected by a `.cube` 3D LUT.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum CubeInputSpace {
    /// Standard display-referred sRGB 3D LUT (Stage 2 creative look, no shaper gamma).
    Srgb,
    /// Camera-calibrated linear RAW 3D LUT (`wb_applied_cam_rgb` + `shaper_gamma`, Stage 1 bypass).
    CameraRaw,
}

/// Parsed Adobe/Iridas `.cube` 3D LUT ready for GPU upload.
#[derive(Debug, Clone, PartialEq)]
pub struct CubeLut {
    pub title: String,
    pub size: u32,
    pub shaper_gamma: f32,
    pub input_space: CubeInputSpace,
    pub domain_min: [f32; 3],
    pub domain_max: [f32; 3],
    pub camera_model: Option<String>,
    /// `size * size * size * 4` floats (`[r, g, b, 0.0]` per entry, 16-byte aligned for WGSL),
    /// ordered with R fastest, then G, then B: `idx = (b * size + g) * size + r`.
    pub data_rgba: Vec<f32>,
}

/// Lightweight header metadata parsed by [`peek_cube_header`] without reading the 3D table body.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct CubeLutHeader {
    pub title: String,
    pub size: u32,
    pub input_space: CubeInputSpace,
    pub camera_model: Option<String>,
}

/// Discovered `.cube` LUT entry for UI dropdowns and auto-matching.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct CubeLutEntry {
    pub path: PathBuf,
    pub stem: String,
    pub title: String,
    pub size: u32,
    pub input_space: CubeInputSpace,
    pub camera_model: Option<String>,
}

/// Result of importing a `.cube` LUT via [`import_cube_lut`] or [`import_cube_lut_to_root`].
#[derive(Debug, Clone, PartialEq)]
pub struct ImportedCubeLut {
    pub path: PathBuf,
    pub lut: CubeLut,
    /// Canonical `"<vendor_lower>:<compact_model_lower>"` key for `CameraRaw` LUTs (`None` for `Srgb`).
    pub model_key: Option<String>,
}

/// Returns the monotonic `.cube` LUT library generation counter (starts at `1`).
pub fn library_generation() -> u64 {
    LUT_LIBRARY_GENERATION.load(Ordering::Acquire)
}

/// Increments the `.cube` LUT library generation counter so caches rescan disk.
pub fn invalidate_library_cache() -> u64 {
    LUT_LIBRARY_GENERATION
        .fetch_add(1, Ordering::AcqRel)
        .wrapping_add(1)
}

/// Checks whether a filename has a `.cube` extension (case-insensitive).
pub fn is_cube_file_name(name: &str) -> bool {
    Path::new(name)
        .extension()
        .and_then(|ext| ext.to_str())
        .is_some_and(|ext| ext.eq_ignore_ascii_case("cube"))
}

fn parse_shaper_gamma_comment(comment: &str) -> Option<f32> {
    let lower = comment.to_ascii_lowercase();
    let pos = lower.find("shaper_gamma=")?;
    let rest = &comment[pos + "shaper_gamma=".len()..];
    let token: String = rest
        .chars()
        .take_while(|c| c.is_ascii_digit() || *c == '.' || *c == '+' || *c == '-' || *c == 'e' || *c == 'E')
        .collect();
    if token.is_empty() {
        return None;
    }
    let g: f32 = token.parse().ok()?;
    if g.is_finite() && g > 0.0 && g <= 10.0 {
        Some(g)
    } else {
        None
    }
}

fn comment_indicates_camera_raw(comment: &str) -> bool {
    let lower = comment.to_ascii_lowercase();
    if lower.contains("wb_applied_cam_rgb") {
        return true;
    }
    // Accept `input_space=camera_raw` with optional spaces around `=`.
    if let Some(pos) = lower.find("input_space") {
        let after = lower[pos + "input_space".len()..].trim_start();
        if let Some(val) = after.strip_prefix('=') {
            let val_tok = val
                .trim_start()
                .trim_start_matches('"')
                .split(|c: char| c.is_ascii_whitespace() || matches!(c, ',' | ')' | ';' | '"'))
                .next()
                .unwrap_or("");
            if val_tok == "camera_raw" {
                return true;
            }
        }
    }
    false
}

fn parse_camera_model_comment(comment: &str) -> Option<String> {
    let body = comment.trim_start_matches('#').trim();
    let lower = body.to_ascii_lowercase();
    let pos = lower.find("camera_model")?;
    let after_key = &body[pos + "camera_model".len()..];
    let after_ws = after_key.trim_start();
    let val_raw = after_ws.strip_prefix('=')?.trim_start();

    // If `# camera_model=...` is a standalone directive, preserve the full remainder (including spaces).
    // If embedded inside parenthesized/comma-separated metadata, stop at `,`, `)`, or `;`.
    let raw_slice = if pos == 0 {
        val_raw
    } else {
        let end = val_raw
            .find(|c: char| matches!(c, ',' | ')' | ';'))
            .unwrap_or(val_raw.len());
        &val_raw[..end]
    };

    let trimmed = raw_slice.trim();
    let unquoted = if trimmed.starts_with('"') && trimmed.ends_with('"') && trimmed.len() >= 2 {
        trimmed[1..trimmed.len() - 1].trim()
    } else {
        trimmed
    };
    if unquoted.is_empty() {
        None
    } else {
        Some(unquoted.to_string())
    }
}

fn parse_domain_triplet(keyword: &str, rest: &str, line_num: usize) -> Result<[f32; 3], String> {
    let parts: Vec<&str> = rest.split_whitespace().collect();
    if parts.len() != 3 {
        return Err(format!(
            "Line {line_num}: {keyword} expects 3 floats, found {}",
            parts.len()
        ));
    }
    let mut vals = [0.0f32; 3];
    for (i, p) in parts.iter().enumerate() {
        let v: f32 = p
            .parse()
            .map_err(|_| format!("Line {line_num}: invalid {keyword} float '{p}'"))?;
        if !v.is_finite() {
            return Err(format!("Line {line_num}: non-finite {keyword} float '{p}'"));
        }
        vals[i] = v;
    }
    Ok(vals)
}

fn parse_title_value(rest: &str) -> String {
    let t = rest.trim();
    if t.starts_with('"') && t.ends_with('"') && t.len() >= 2 {
        t[1..t.len() - 1].to_string()
    } else {
        t.to_string()
    }
}

fn parse_rgb_triplet(line: &str) -> Option<[f32; 3]> {
    let mut it = line.split_whitespace();
    let r: f32 = it.next()?.parse().ok()?;
    let g: f32 = it.next()?.parse().ok()?;
    let b: f32 = it.next()?.parse().ok()?;
    if it.next().is_some() || !r.is_finite() || !g.is_finite() || !b.is_finite() {
        return None;
    }
    Some([r, g, b])
}

/// Parses an Adobe/Iridas `.cube` 3D LUT file.
pub fn parse_cube(text: &str) -> Result<CubeLut, String> {
    let mut title = String::new();
    let mut lut_size: Option<u32> = None;
    let mut shaper_gamma = DEFAULT_SHAPER_GAMMA;
    let mut input_space = CubeInputSpace::Srgb;
    let mut domain_min = [0.0f32; 3];
    let mut domain_max = [1.0f32; 3];
    let mut camera_model: Option<String> = None;
    let mut data_rgba: Vec<f32> = Vec::new();

    for (line_idx, raw_line) in text.lines().enumerate() {
        let line_num = line_idx + 1;
        let line = if line_idx == 0 {
            raw_line.trim_start_matches('\u{FEFF}').trim()
        } else {
            raw_line.trim()
        };
        if line.is_empty() {
            continue;
        }
        if line.starts_with('#') {
            if let Some(g) = parse_shaper_gamma_comment(line) {
                shaper_gamma = g;
            }
            if comment_indicates_camera_raw(line) {
                input_space = CubeInputSpace::CameraRaw;
            }
            if let Some(cm) = parse_camera_model_comment(line) {
                camera_model = Some(cm);
            }
            continue;
        }

        let mut split = line.splitn(2, |c: char| c.is_ascii_whitespace());
        let first = split.next().unwrap_or("");
        let rest = split.next().unwrap_or("").trim();

        match first {
            "TITLE" => {
                title = parse_title_value(rest);
                continue;
            }
            "LUT_1D_SIZE" => {
                return Err(format!(
                    "Line {line_num}: 1D LUTs (LUT_1D_SIZE) are not supported"
                ));
            }
            "LUT_3D_SIZE" => {
                if lut_size.is_some() {
                    return Err(format!("Line {line_num}: duplicate LUT_3D_SIZE directive"));
                }
                let sz: u32 = rest
                    .parse()
                    .map_err(|_| format!("Line {line_num}: invalid LUT_3D_SIZE '{rest}'"))?;
                if !(MIN_LUT_SIZE..=MAX_LUT_SIZE).contains(&sz) {
                    return Err(format!(
                        "Line {line_num}: LUT_3D_SIZE {sz} out of supported range [{MIN_LUT_SIZE}, {MAX_LUT_SIZE}]"
                    ));
                }
                lut_size = Some(sz);
                let total_entries = (sz as usize)
                    .checked_mul(sz as usize)
                    .and_then(|v| v.checked_mul(sz as usize))
                    .and_then(|v| v.checked_mul(4))
                    .ok_or_else(|| "LUT_3D_SIZE allocation overflow".to_string())?;
                data_rgba.reserve(total_entries);
                continue;
            }
            "DOMAIN_MIN" => {
                domain_min = parse_domain_triplet("DOMAIN_MIN", rest, line_num)?;
                continue;
            }
            "DOMAIN_MAX" => {
                domain_max = parse_domain_triplet("DOMAIN_MAX", rest, line_num)?;
                continue;
            }
            "LUT_3D_INPUT_RANGE" | "LUT_1D_INPUT_RANGE" => {
                continue;
            }
            _ => {}
        }

        let parts: Vec<&str> = line.split_whitespace().collect();
        if parts.len() != 3 {
            return Err(format!(
                "Line {line_num}: expected 3 RGB floats or header keyword, got '{line}'"
            ));
        }
        let r: f32 = parts[0]
            .parse()
            .map_err(|_| format!("Line {line_num}: invalid R float '{}'", parts[0]))?;
        let g: f32 = parts[1]
            .parse()
            .map_err(|_| format!("Line {line_num}: invalid G float '{}'", parts[1]))?;
        let b: f32 = parts[2]
            .parse()
            .map_err(|_| format!("Line {line_num}: invalid B float '{}'", parts[2]))?;
        if !r.is_finite() || !g.is_finite() || !b.is_finite() {
            return Err(format!(
                "Line {line_num}: non-finite RGB value ({r}, {g}, {b})"
            ));
        }
        data_rgba.push(r);
        data_rgba.push(g);
        data_rgba.push(b);
        data_rgba.push(0.0);
    }

    for i in 0..3 {
        if !(domain_min[i] < domain_max[i]) {
            return Err(format!(
                "Invalid DOMAIN_MIN/DOMAIN_MAX on channel {i}: {} >= {}",
                domain_min[i], domain_max[i]
            ));
        }
    }

    let size = lut_size.ok_or_else(|| "Missing LUT_3D_SIZE directive in .cube file".to_string())?;
    let expected_entries = (size as usize) * (size as usize) * (size as usize);
    let actual_entries = data_rgba.len() / 4;
    if actual_entries != expected_entries {
        return Err(format!(
            "LUT_3D_SIZE {size} expects {expected_entries} RGB entries, found {actual_entries}"
        ));
    }

    Ok(CubeLut {
        title,
        size,
        shaper_gamma,
        input_space,
        domain_min,
        domain_max,
        camera_model,
        data_rgba,
    })
}

/// Loads and parses a `.cube` file from disk.
pub fn load_cube_file(path: &Path) -> Result<CubeLut, String> {
    let text = fs::read_to_string(path)
        .map_err(|e| format!("Failed to read '{}': {e}", path.display()))?;
    let mut lut = parse_cube(&text)?;
    if lut.title.is_empty() {
        if let Some(stem) = path.file_stem().and_then(|s| s.to_str()) {
            lut.title = stem.to_string();
        }
    }
    Ok(lut)
}

/// Fast header-only scanner for `.cube` files; stops at the first numeric RGB data row.
pub fn peek_cube_header(path: &Path) -> Result<CubeLutHeader, String> {
    let file =
        File::open(path).map_err(|e| format!("Failed to open '{}': {e}", path.display()))?;
    let mut reader = BufReader::new(file);
    let mut buf = String::new();

    let mut title = String::new();
    let mut lut_size: Option<u32> = None;
    let mut input_space = CubeInputSpace::Srgb;
    let mut camera_model: Option<String> = None;
    let mut domain_min = [0.0f32; 3];
    let mut domain_max = [1.0f32; 3];
    let mut line_idx = 0usize;

    loop {
        buf.clear();
        let n = reader
            .read_line(&mut buf)
            .map_err(|e| format!("Failed to read '{}': {e}", path.display()))?;
        if n == 0 {
            break;
        }
        let line_num = line_idx + 1;
        let line = if line_idx == 0 {
            buf.trim_start_matches('\u{FEFF}').trim()
        } else {
            buf.trim()
        };
        line_idx += 1;

        if line.is_empty() {
            continue;
        }
        if line.starts_with('#') {
            if comment_indicates_camera_raw(line) {
                input_space = CubeInputSpace::CameraRaw;
            }
            if let Some(cm) = parse_camera_model_comment(line) {
                camera_model = Some(cm);
            }
            continue;
        }

        let mut split = line.splitn(2, |c: char| c.is_ascii_whitespace());
        let first = split.next().unwrap_or("");
        let rest = split.next().unwrap_or("").trim();

        match first {
            "TITLE" => {
                title = parse_title_value(rest);
                continue;
            }
            "LUT_1D_SIZE" => {
                return Err(format!(
                    "Line {line_num}: 1D LUTs (LUT_1D_SIZE) are not supported"
                ));
            }
            "LUT_3D_SIZE" => {
                if lut_size.is_some() {
                    return Err(format!("Line {line_num}: duplicate LUT_3D_SIZE directive"));
                }
                let sz: u32 = rest
                    .parse()
                    .map_err(|_| format!("Line {line_num}: invalid LUT_3D_SIZE '{rest}'"))?;
                if !(MIN_LUT_SIZE..=MAX_LUT_SIZE).contains(&sz) {
                    return Err(format!(
                        "Line {line_num}: LUT_3D_SIZE {sz} out of supported range [{MIN_LUT_SIZE}, {MAX_LUT_SIZE}]"
                    ));
                }
                lut_size = Some(sz);
                continue;
            }
            "DOMAIN_MIN" => {
                domain_min = parse_domain_triplet("DOMAIN_MIN", rest, line_num)?;
                continue;
            }
            "DOMAIN_MAX" => {
                domain_max = parse_domain_triplet("DOMAIN_MAX", rest, line_num)?;
                continue;
            }
            "LUT_3D_INPUT_RANGE" | "LUT_1D_INPUT_RANGE" => {
                continue;
            }
            _ => {}
        }

        if parse_rgb_triplet(line).is_some() {
            // Reached the first numeric RGB table row — stop scanning!
            break;
        }
        return Err(format!(
            "Line {line_num}: expected 3 RGB floats or header keyword, got '{line}'"
        ));
    }

    for i in 0..3 {
        if !(domain_min[i] < domain_max[i]) {
            return Err(format!(
                "Invalid DOMAIN_MIN/DOMAIN_MAX on channel {i}: {} >= {}",
                domain_min[i], domain_max[i]
            ));
        }
    }

    let size = lut_size.ok_or_else(|| "Missing LUT_3D_SIZE directive in .cube file".to_string())?;
    if title.is_empty() {
        if let Some(stem) = path.file_stem().and_then(|s| s.to_str()) {
            title = stem.to_string();
        }
    }

    Ok(CubeLutHeader {
        title,
        size,
        input_space,
        camera_model,
    })
}

/// Returns deduplicated `.cube` search roots in priority order:
/// 1. `crate::dcp::dcp_library_root()` (`RAWPICKER_PROFILES` / portable / per-user OS data dir)
/// 2. `<exe>/profiles` (and macOS `Contents/Resources/profiles`)
/// 3. `./profiles`
pub fn cube_search_roots() -> Vec<PathBuf> {
    let mut raw_roots = Vec::with_capacity(4);
    raw_roots.push(crate::dcp::dcp_library_root());

    if let Ok(exe) = std::env::current_exe() {
        if let Some(exe_dir) = exe.parent() {
            raw_roots.push(exe_dir.join("profiles"));
            #[cfg(target_os = "macos")]
            {
                if let Some(contents_dir) = exe_dir.parent() {
                    raw_roots.push(contents_dir.join("Resources").join("profiles"));
                }
            }
        }
    }
    raw_roots.push(PathBuf::from("profiles"));

    let mut out = Vec::with_capacity(raw_roots.len());
    let mut seen = HashSet::new();
    for root in raw_roots {
        let key = fs::canonicalize(&root).unwrap_or_else(|_| root.clone());
        if seen.insert(key) {
            out.push(root);
        }
    }
    out
}

fn make_vendor_prefix(make: &str) -> String {
    let t = make.trim();
    let lower = t.to_ascii_lowercase();
    if lower.starts_with("om digital solutions") {
        return "OM Digital Solutions".to_string();
    }
    if lower.starts_with("om system") {
        return "OM System".to_string();
    }
    if lower.starts_with("konica minolta") {
        return "Konica Minolta".to_string();
    }
    if lower.starts_with("phase one") {
        return "Phase One".to_string();
    }
    t.split_whitespace().next().unwrap_or("").to_string()
}

fn starts_with_prefix_word(text: &str, prefix: &str) -> bool {
    if prefix.is_empty() {
        return false;
    }
    if !text
        .get(..prefix.len())
        .is_some_and(|p| p.eq_ignore_ascii_case(prefix))
    {
        return false;
    }
    text.len() == prefix.len()
        || text
            .as_bytes()
            .get(prefix.len())
            .is_some_and(u8::is_ascii_whitespace)
}

/// Resolves sanitized `(Vendor, Model)` directory names for `(make, model)` using
/// `dcp_library::vendor_and_model_from_ucm`.
pub fn resolve_vendor_model(make: &str, model: &str) -> Option<(String, String)> {
    let model_t = model.trim();
    if model_t.is_empty() {
        return None;
    }
    let make_t = make.trim();
    if make_t.is_empty() {
        return vendor_and_model_from_ucm(model_t);
    }
    let prefix = make_vendor_prefix(make_t);
    if prefix.is_empty() || starts_with_prefix_word(model_t, &prefix) {
        vendor_and_model_from_ucm(model_t)
    } else {
        // Also avoid double-prefixing if model already starts with canonical vendor name
        // (e.g., make="OM Digital Solutions", model="OM System OM-1").
        let combined = format!("{prefix} {model_t}");
        if let Some((canon_v, _)) = vendor_and_model_from_ucm(&prefix) {
            if starts_with_prefix_word(model_t, &canon_v) {
                return vendor_and_model_from_ucm(model_t);
            }
        }
        vendor_and_model_from_ucm(&combined)
    }
}

fn compact_model_lower(model: &str) -> String {
    model
        .chars()
        .filter(|c| !c.is_ascii_whitespace())
        .map(|c| c.to_ascii_lowercase())
        .collect()
}

/// Canonical normalized camera key `"<vendor_lower>:<compact_model_lower>"` (e.g. `"nikon:z8"`).
pub fn normalized_camera_model_key(make: &str, model: &str) -> Option<String> {
    let (vendor, model_clean) = resolve_vendor_model(make, model)?;
    let compact = compact_model_lower(&model_clean);
    if vendor.is_empty() || compact.is_empty() {
        return None;
    }
    Some(format!("{}:{}", vendor.to_ascii_lowercase(), compact))
}

fn camera_model_header_matches(header_camera_model: &str, make: &str, model: &str) -> bool {
    let Some(target_key) = normalized_camera_model_key(make, model) else {
        return false;
    };
    if let Some(hdr_key) = normalized_camera_model_key("", header_camera_model) {
        if hdr_key == target_key {
            return true;
        }
    }
    // Also handle `# camera_model=Z 8` (without vendor) when compared against same make?
    // Strict: require vendor match unless header includes vendor; above `resolve_vendor_model("", ...)`
    // handles `"Nikon Z 8"`, `"Canon EOS R5"`, `"Sony ILCE-7RM5"`, `"OM Digital Solutions OM-1"`, etc.
    false
}

/// Tokenizes text into lowercased runs of `[a-z0-9_-]+`.
fn tokenize_alnum_words(text: &str) -> Vec<String> {
    let mut tokens = Vec::new();
    let mut cur = String::new();
    for ch in text.chars() {
        if ch.is_ascii_alphanumeric() || ch == '_' || ch == '-' {
            cur.push(ch.to_ascii_lowercase());
        } else if !cur.is_empty() {
            tokens.push(std::mem::take(&mut cur));
        }
    }
    if !cur.is_empty() {
        tokens.push(cur);
    }
    tokens
}

fn find_subslice(haystack: &[String], needle: &[String]) -> Option<usize> {
    if needle.is_empty() || needle.len() > haystack.len() {
        return None;
    }
    haystack.windows(needle.len()).position(|w| w == needle)
}

/// Strict whole-token `TITLE` matcher for legacy flat `CameraRaw` `.cube` files lacking `# camera_model=`.
///
/// Matches iff tokenized `[a-z0-9_-]+` words contain the vendor sequence AND either the
/// contiguous model token sequence (e.g. `["z", "8"]`) or the single joined whole token (`"z8"`),
/// preventing `z8` from matching `z80`, `z9`, or `z6_2`.
pub fn title_matches_camera(title: &str, make: &str, model: &str) -> bool {
    let Some((vendor, model_clean)) = resolve_vendor_model(make, model) else {
        return false;
    };
    let title_tokens = tokenize_alnum_words(title);
    let vendor_tokens = tokenize_alnum_words(&vendor);
    let model_tokens = tokenize_alnum_words(&model_clean);
    if title_tokens.is_empty() || vendor_tokens.is_empty() || model_tokens.is_empty() {
        return false;
    }

    let Some(v_pos) = find_subslice(&title_tokens, &vendor_tokens) else {
        return false;
    };

    // Match model tokens outside the matched vendor span so vendor words never masquerade as model.
    let mut non_vendor_runs: Vec<&[String]> = Vec::with_capacity(2);
    if v_pos > 0 {
        non_vendor_runs.push(&title_tokens[..v_pos]);
    }
    let after_v = v_pos + vendor_tokens.len();
    if after_v < title_tokens.len() {
        non_vendor_runs.push(&title_tokens[after_v..]);
    }

    let joined_model = model_tokens.concat();

    for run in non_vendor_runs {
        if find_subslice(run, &model_tokens).is_some() {
            return true;
        }
        if run.iter().any(|t| t == &joined_model) {
            return true;
        }
        // Handle e.g. camera model `"Z8"` (1 token) matching title `"Nikon Z 8"` (`["z", "8"]`),
        // without matching `"Nikon Z 80"` (`"z" + "80" == "z80" != "z8"`).
        if model_tokens.len() == 1 && run.len() >= 2 {
            for win_len in 2..=3.min(run.len()) {
                for w in run.windows(win_len) {
                    if w.concat() == joined_model {
                        return true;
                    }
                }
            }
        }
    }
    false
}

fn collect_cube_files_in_dir(dir: &Path) -> Vec<PathBuf> {
    let Ok(entries) = fs::read_dir(dir) else {
        return Vec::new();
    };
    let mut files = Vec::new();
    for entry_res in entries {
        let Ok(entry) = entry_res else {
            continue;
        };
        let path = entry.path();
        if path.is_file()
            && path
                .file_name()
                .and_then(|n| n.to_str())
                .is_some_and(is_cube_file_name)
        {
            files.push(path);
        }
    }
    files.sort_by(|a, b| {
        let sa = a.file_name().and_then(|s| s.to_str()).unwrap_or("");
        let sb = b.file_name().and_then(|s| s.to_str()).unwrap_or("");
        sa.to_ascii_lowercase().cmp(&sb.to_ascii_lowercase())
    });
    files
}

fn entry_from_header(path: PathBuf, hdr: CubeLutHeader) -> Option<CubeLutEntry> {
    let stem = path.file_stem()?.to_str()?.trim().to_string();
    if stem.is_empty() {
        return None;
    }
    Some(CubeLutEntry {
        path,
        stem,
        title: hdr.title,
        size: hdr.size,
        input_space: hdr.input_space,
        camera_model: hdr.camera_model,
    })
}

/// Lists global standard sRGB `.cube` LUTs from `<root>/luts/*.cube` across the given search roots.
pub fn list_global_srgb_luts_from_roots(roots: &[PathBuf]) -> Vec<CubeLutEntry> {
    let mut by_stem_lower: HashMap<String, CubeLutEntry> = HashMap::new();
    for root in roots {
        let luts_dir = root.join("luts");
        for path in collect_cube_files_in_dir(&luts_dir) {
            let Ok(hdr) = peek_cube_header(&path) else {
                continue;
            };
            if hdr.input_space != CubeInputSpace::Srgb {
                continue;
            }
            if let Some(entry) = entry_from_header(path, hdr) {
                by_stem_lower
                    .entry(entry.stem.to_ascii_lowercase())
                    .or_insert(entry);
            }
        }
    }
    let mut out: Vec<CubeLutEntry> = by_stem_lower.into_values().collect();
    out.sort_by(|a, b| {
        a.stem
            .to_ascii_lowercase()
            .cmp(&b.stem.to_ascii_lowercase())
            .then_with(|| a.stem.cmp(&b.stem))
    });
    out
}

/// Lists global standard sRGB `.cube` LUTs from `<root>/luts/*.cube` across default search roots.
pub fn list_global_srgb_luts() -> Vec<CubeLutEntry> {
    let roots = cube_search_roots();
    list_global_srgb_luts_from_roots(&roots)
}

fn candidate_lut_camera_dirs(root: &Path, make: &str, model: &str) -> Vec<PathBuf> {
    let luts_root = root.join("luts");
    if !luts_root.is_dir() {
        return Vec::new();
    }

    let mut dirs = Vec::new();
    let mut seen = HashSet::new();

    let mut push_dir = |d: PathBuf| {
        if !d.is_dir() {
            return;
        }
        let key = fs::canonicalize(&d).unwrap_or_else(|_| d.clone());
        if seen.insert(key) {
            dirs.push(d);
        }
    };

    if let Some(idx_dir) = crate::dcp::library_model_dir(root, make, model) {
        if let Ok(rel) = idx_dir.strip_prefix(root) {
            push_dir(luts_root.join(rel));
        }
    }
    if let Some((vendor, model_clean)) = resolve_vendor_model(make, model) {
        push_dir(luts_root.join(&vendor).join(&model_clean));

        // Scan `<root>/luts/` for case-insensitive vendor matches and compact-normalized model matches
        // (e.g. `luts/nikon/Z8/` when EXIF says `NIKON Z 8`, or vice versa).
        let target_compact = compact_model_lower(&model_clean);
        if let Ok(vendor_entries) = fs::read_dir(&luts_root) {
            let mut vendor_dirs: Vec<PathBuf> = vendor_entries
                .filter_map(Result::ok)
                .map(|e| e.path())
                .filter(|p| {
                    p.is_dir()
                        && p.file_name()
                            .and_then(|s| s.to_str())
                            .is_some_and(|n| n.eq_ignore_ascii_case(&vendor))
                })
                .collect();
            vendor_dirs.sort();

            for vendor_dir in vendor_dirs {
                if let Ok(entries) = fs::read_dir(&vendor_dir) {
                    let mut subdirs: Vec<PathBuf> = entries
                        .filter_map(Result::ok)
                        .map(|e| e.path())
                        .filter(|p| p.is_dir())
                        .collect();
                    subdirs.sort();
                    for sub in subdirs {
                        if let Some(name) = sub.file_name().and_then(|s| s.to_str()) {
                            if compact_model_lower(name) == target_compact {
                                push_dir(sub);
                            }
                        }
                    }
                }
            }
        }
    }

    dirs
}

fn candidate_legacy_camera_dirs(root: &Path, make: &str, model: &str) -> Vec<PathBuf> {
    let mut dirs = Vec::new();
    let mut seen = HashSet::new();

    let mut push_dir = |d: PathBuf| {
        if !d.is_dir() {
            return;
        }
        let key = fs::canonicalize(&d).unwrap_or_else(|_| d.clone());
        if seen.insert(key) {
            dirs.push(d);
        }
    };

    if let Some(idx_dir) = crate::dcp::library_model_dir(root, make, model) {
        push_dir(idx_dir);
    }
    if let Some((vendor, model_clean)) = resolve_vendor_model(make, model) {
        push_dir(root.join(&vendor).join(&model_clean));

        // Also match sibling folders under `<root>/<Vendor>/` whose normalized model matches
        // (e.g. `Nikon/Z8/` when EXIF says `NIKON Z 8`, or vice versa).
        let target_compact = compact_model_lower(&model_clean);
        let vendor_dir = root.join(&vendor);
        if let Ok(entries) = fs::read_dir(&vendor_dir) {
            let mut subdirs: Vec<PathBuf> = entries
                .filter_map(Result::ok)
                .map(|e| e.path())
                .filter(|p| p.is_dir())
                .collect();
            subdirs.sort();
            for sub in subdirs {
                if let Some(name) = sub.file_name().and_then(|s| s.to_str()) {
                    if compact_model_lower(name) == target_compact {
                        push_dir(sub);
                    }
                }
            }
        }
    }

    dirs
}

/// Lists camera-calibrated `CameraRaw` `.cube` LUTs matching `(make, model)` from the given roots.
///
/// Priority order for deduplicating identical stems:
/// 1. `<root>/luts/<Vendor>/<Model>/*.cube` (canonical layout, higher-priority root first)
/// 2. `<root>/<Vendor>/<Model>/*.cube` (legacy read-only camera-dir fallback, higher-priority root first)
/// 3. `<root>/*.cube` (legacy flat fallback where header `# camera_model=` or strict `TITLE` matches)
pub fn list_camera_raw_luts_from_roots(
    roots: &[PathBuf],
    make: &str,
    model: &str,
) -> Vec<CubeLutEntry> {
    if model.trim().is_empty() {
        return Vec::new();
    }

    let mut by_stem_lower: HashMap<String, CubeLutEntry> = HashMap::new();

    // Pass 1 (Canonical): `<root>/luts/<Vendor>/<Model>/*.cube` across roots in priority order.
    for root in roots {
        for cam_dir in candidate_lut_camera_dirs(root, make, model) {
            for path in collect_cube_files_in_dir(&cam_dir) {
                let Ok(hdr) = peek_cube_header(&path) else {
                    continue;
                };
                if hdr.input_space != CubeInputSpace::CameraRaw {
                    continue;
                }
                if let Some(entry) = entry_from_header(path, hdr) {
                    by_stem_lower
                        .entry(entry.stem.to_ascii_lowercase())
                        .or_insert(entry);
                }
            }
        }
    }

    // Pass 2 (Legacy camera-dir fallback): `<root>/<Vendor>/<Model>/*.cube` across roots in priority order.
    for root in roots {
        for cam_dir in candidate_legacy_camera_dirs(root, make, model) {
            for path in collect_cube_files_in_dir(&cam_dir) {
                let Ok(hdr) = peek_cube_header(&path) else {
                    continue;
                };
                if hdr.input_space != CubeInputSpace::CameraRaw {
                    continue;
                }
                if let Some(entry) = entry_from_header(path, hdr) {
                    by_stem_lower
                        .entry(entry.stem.to_ascii_lowercase())
                        .or_insert(entry);
                }
            }
        }
    }

    // Pass 3 (Legacy flat fallback): `<root>/*.cube` strictly filtered by camera model or strict TITLE tokens.
    for root in roots {
        for path in collect_cube_files_in_dir(root) {
            let Ok(hdr) = peek_cube_header(&path) else {
                continue;
            };
            if hdr.input_space != CubeInputSpace::CameraRaw {
                continue;
            }
            let matches = if let Some(ref hdr_model) = hdr.camera_model {
                camera_model_header_matches(hdr_model, make, model)
            } else {
                title_matches_camera(&hdr.title, make, model)
            };
            if !matches {
                continue;
            }
            if let Some(entry) = entry_from_header(path, hdr) {
                by_stem_lower
                    .entry(entry.stem.to_ascii_lowercase())
                    .or_insert(entry);
            }
        }
    }

    let mut out: Vec<CubeLutEntry> = by_stem_lower.into_values().collect();
    out.sort_by(|a, b| {
        a.stem
            .to_ascii_lowercase()
            .cmp(&b.stem.to_ascii_lowercase())
            .then_with(|| a.stem.cmp(&b.stem))
    });
    out
}

/// Lists camera-calibrated `CameraRaw` `.cube` LUTs matching `(make, model)` across default roots.
pub fn list_camera_raw_luts(make: &str, model: &str) -> Vec<CubeLutEntry> {
    let roots = cube_search_roots();
    list_camera_raw_luts_from_roots(&roots, make, model)
}

/// Auto-matches a camera-calibrated `CameraRaw` `.cube` LUT for `(make, model, look_name, look_base)`
/// within the provided search roots.
///
/// Never returns global sRGB LUTs or LUTs calibrated for another camera model.
pub fn find_auto_camera_lut_from_roots(
    roots: &[PathBuf],
    make: &str,
    model: &str,
    look_name: Option<&str>,
    look_base: Option<&str>,
) -> Option<PathBuf> {
    let mut candidates: Vec<&str> = Vec::with_capacity(2);
    if let Some(name) = look_name.map(str::trim).filter(|s| !s.is_empty()) {
        candidates.push(name);
    }
    if let Some(base) = look_base.map(str::trim).filter(|s| !s.is_empty()) {
        if !candidates.iter().any(|c| c.eq_ignore_ascii_case(base)) {
            candidates.push(base);
        }
    }
    if candidates.is_empty() {
        return None;
    }

    let entries = list_camera_raw_luts_from_roots(roots, make, model);
    for cand in candidates {
        if let Some(found) = entries
            .iter()
            .find(|e| e.stem.eq_ignore_ascii_case(cand))
        {
            return Some(found.path.clone());
        }
    }
    None
}

/// Auto-matches a camera-calibrated `CameraRaw` `.cube` LUT across default search roots.
pub fn find_auto_camera_lut(
    make: &str,
    model: &str,
    look_name: Option<&str>,
    look_base: Option<&str>,
) -> Option<PathBuf> {
    let roots = cube_search_roots();
    find_auto_camera_lut_from_roots(&roots, make, model, look_name, look_base)
}

fn find_camera_dir_matching_title_in(
    base: &Path,
    title: &str,
    skip_luts: bool,
) -> Option<(String, String)> {
    let Ok(vendors) = fs::read_dir(base) else {
        return None;
    };
    let mut vendor_paths: Vec<PathBuf> = vendors
        .filter_map(Result::ok)
        .map(|e| e.path())
        .filter(|p| {
            p.is_dir()
                && p.file_name()
                    .and_then(|s| s.to_str())
                    .is_some_and(|n| !skip_luts || !n.eq_ignore_ascii_case("luts"))
        })
        .collect();
    vendor_paths.sort();

    for v_path in vendor_paths {
        let Some(vendor_name) = v_path.file_name().and_then(|s| s.to_str()) else {
            continue;
        };
        let Ok(models) = fs::read_dir(&v_path) else {
            continue;
        };
        let mut model_paths: Vec<PathBuf> = models
            .filter_map(Result::ok)
            .map(|e| e.path())
            .filter(|p| p.is_dir())
            .collect();
        model_paths.sort();
        for m_path in model_paths {
            let Some(model_name) = m_path.file_name().and_then(|s| s.to_str()) else {
                continue;
            };
            if title_matches_camera(title, vendor_name, model_name) {
                return Some((vendor_name.to_string(), model_name.to_string()));
            }
        }
    }
    None
}

fn find_existing_camera_dir_matching_title(root: &Path, title: &str) -> Option<(String, String)> {
    if let Some(found) = find_camera_dir_matching_title_in(&root.join("luts"), title, false) {
        return Some(found);
    }
    find_camera_dir_matching_title_in(root, title, true)
}

fn infer_vendor_model_from_title(
    root: &Path,
    title: &str,
    active_camera: Option<(&str, &str)>,
) -> Option<(String, String)> {
    let trimmed = title.trim();
    if trimmed.is_empty() {
        return None;
    }

    // 1. If active camera matches the TITLE tokens, preserve exact active camera `(Vendor, Model)`.
    if let Some((make, model)) = active_camera {
        if title_matches_camera(trimmed, make, model) {
            if let Some(vm) = resolve_vendor_model(make, model) {
                return Some(vm);
            }
        }
    }

    // 2. If an existing `<root>/luts/<Vendor>/<Model>` or `<root>/<Vendor>/<Model>` folder matches the TITLE tokens, reuse it.
    if let Some(vm) = find_existing_camera_dir_matching_title(root, trimmed) {
        return Some(vm);
    }

    // 3. Otherwise, only accept titles that cleanly look like `<KnownVendor> <Model>` (1–2 model words).
    const KNOWN_VENDORS: &[&str] = &[
        "nikon",
        "sony",
        "canon",
        "olympus",
        "om digital solutions",
        "om system",
        "fujifilm",
        "panasonic",
        "leica",
        "pentax",
        "ricoh",
        "hasselblad",
        "sigma",
        "apple",
        "google",
        "dji",
        "gopro",
        "phase one",
        "konica minolta",
    ];
    let lower = trimmed.to_ascii_lowercase();
    let starts_known = KNOWN_VENDORS
        .iter()
        .any(|v| starts_with_prefix_word(&lower, v));
    if starts_known {
        if let Some((vendor, model_rest)) = vendor_and_model_from_ucm(trimmed) {
            let words: Vec<&str> = model_rest.split_whitespace().collect();
            if !words.is_empty() && words.len() <= 2 && model_rest != vendor {
                return Some((vendor, model_rest));
            }
        }
    }

    None
}

fn dir_has_vendor_prefix(base: &Path, first_word: &str, skip_luts: bool) -> bool {
    let Ok(entries) = fs::read_dir(base) else {
        return false;
    };
    entries.filter_map(Result::ok).any(|e| {
        let p = e.path();
        p.is_dir()
            && p.file_name().and_then(|s| s.to_str()).is_some_and(|n| {
                (!skip_luts || !n.eq_ignore_ascii_case("luts"))
                    && n.eq_ignore_ascii_case(first_word)
            })
    })
}

fn existing_vendor_dir_matches_prefix(root: &Path, text: &str) -> bool {
    let Some(first_word) = text.split_whitespace().next() else {
        return false;
    };
    dir_has_vendor_prefix(&root.join("luts"), first_word, false)
        || dir_has_vendor_prefix(root, first_word, true)
}

fn resolve_camera_model_header_for_import(
    root: &Path,
    cm: &str,
    active_camera: Option<(&str, &str)>,
) -> Option<(String, String)> {
    let trimmed = cm.trim();
    if trimmed.is_empty() {
        return None;
    }
    if starts_with_known_vendor(trimmed) || existing_vendor_dir_matches_prefix(root, trimmed) {
        return resolve_vendor_model("", trimmed);
    }
    // Vendor-less `# camera_model=` (e.g. `Z 8`): pair with active camera's make first.
    if let Some((make, _)) = active_camera {
        if !make.trim().is_empty() {
            if let Some(vm) = resolve_vendor_model(make, trimmed) {
                return Some(vm);
            }
        }
    }
    None
}

fn atomic_write_new_file(dst: &Path, bytes: &[u8]) -> Result<(), String> {
    let parent = dst
        .parent()
        .ok_or_else(|| format!("Invalid destination path '{}'", dst.display()))?;
    fs::create_dir_all(parent)
        .map_err(|e| format!("Failed to create '{}': {e}", parent.display()))?;

    let mut tmp_path = None;
    let mut file = None;
    for _ in 0..64 {
        let seq = TMP_WRITE_COUNTER.fetch_add(1, Ordering::Relaxed);
        let cand = parent.join(format!(".rawpicker_lut_{}_{}.tmp", std::process::id(), seq));
        match OpenOptions::new().write(true).create_new(true).open(&cand) {
            Ok(f) => {
                tmp_path = Some(cand);
                file = Some(f);
                break;
            }
            Err(e) if e.kind() == std::io::ErrorKind::AlreadyExists => continue,
            Err(e) => {
                return Err(format!(
                    "Failed to create temp file '{}': {e}",
                    cand.display()
                ));
            }
        }
    }
    let (Some(tmp_path), Some(mut file)) = (tmp_path, file) else {
        return Err(format!(
            "Failed to allocate temp file in '{}'",
            parent.display()
        ));
    };

    if let Err(e) = file.write_all(bytes).and_then(|()| file.flush()) {
        drop(file);
        let _ = fs::remove_file(&tmp_path);
        return Err(format!(
            "Failed to write temp file '{}': {e}",
            tmp_path.display()
        ));
    }
    drop(file);

    if let Err(e) = fs::rename(&tmp_path, dst) {
        let _ = fs::remove_file(&tmp_path);
        return Err(format!("Failed to finalize '{}': {e}", dst.display()));
    }
    Ok(())
}

/// Validates and imports a `.cube` file into `root` (testable core of [`import_cube_lut`]).
///
/// - `CubeInputSpace::Srgb` -> `<root>/luts/<filename>.cube` (`model_key = None`)
/// - `CubeInputSpace::CameraRaw` -> `<root>/luts/<Vendor>/<Model>/<filename>.cube`, resolving
///   `(Vendor, Model)` from `lut.camera_model` -> `TITLE` -> `active_camera`, and returning
///   the exact canonical `model_key`.
///
/// Never silently overwrites an existing LUT with different contents (auto-renames to
/// `<stem>_1.cube`, `<stem>_2.cube`, ...), reuses identical-byte existing files, rejects
/// symlink targets, and writes atomically via `create_new(true)` temp file + `rename`.
pub fn import_cube_lut_to_root(
    root: &Path,
    src: &Path,
    active_camera: Option<(&str, &str)>,
) -> Result<ImportedCubeLut, String> {
    let bytes =
        fs::read(src).map_err(|e| format!("Failed to read '{}': {e}", src.display()))?;
    let text = std::str::from_utf8(&bytes)
        .map_err(|e| format!("'{}' is not valid UTF-8: {e}", src.display()))?;
    let mut lut = parse_cube(text)?;
    if lut.title.is_empty() {
        if let Some(stem) = src.file_stem().and_then(|s| s.to_str()) {
            lut.title = stem.to_string();
        }
    }

    let raw_stem = src
        .file_stem()
        .and_then(|s| s.to_str())
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .ok_or_else(|| format!("Invalid LUT filename '{}'", src.display()))?;
    let safe_stem = sanitize_path_component(raw_stem);

    let (dst_dir, model_key) = match lut.input_space {
        CubeInputSpace::Srgb => (root.join("luts"), None),
        CubeInputSpace::CameraRaw => {
            let vm = lut
                .camera_model
                .as_deref()
                .and_then(|cm| resolve_camera_model_header_for_import(root, cm, active_camera))
                .or_else(|| infer_vendor_model_from_title(root, &lut.title, active_camera))
                .or_else(|| {
                    active_camera.and_then(|(make, model)| resolve_vendor_model(make, model))
                });

            let (vendor, model) = vm.ok_or_else(|| {
                "Camera-calibrated RAW LUT requires a camera model: open a photo from that camera or add `# camera_model=<Make Model>` to the .cube header.".to_string()
            })?;
            let key = normalized_camera_model_key(&vendor, &model);
            (root.join("luts").join(&vendor).join(&model), key)
        }
    };

    let base_dst = dst_dir.join(format!("{safe_stem}.cube"));

    if let Ok(meta) = fs::symlink_metadata(&base_dst) {
        if meta.file_type().is_symlink() {
            return Err(format!(
                "Refusing to import LUT over symlink '{}'",
                base_dst.display()
            ));
        }
    }

    // Self-copy guard (if src already resides at base_dst)
    let is_same = src == base_dst
        || (fs::canonicalize(src)
            .ok()
            .zip(fs::canonicalize(&base_dst).ok())
            .is_some_and(|(a, b)| a == b));
    if is_same {
        invalidate_library_cache();
        return Ok(ImportedCubeLut {
            path: base_dst,
            lut,
            model_key,
        });
    }

    let final_dst = if fs::symlink_metadata(&base_dst).is_ok() {
        if fs::read(&base_dst).ok().as_deref() == Some(bytes.as_slice()) {
            invalidate_library_cache();
            return Ok(ImportedCubeLut {
                path: base_dst,
                lut,
                model_key,
            });
        }
        let mut chosen = None;
        for suffix in 1u32..=10_000 {
            let cand = dst_dir.join(format!("{safe_stem}_{suffix}.cube"));
            match fs::symlink_metadata(&cand) {
                Ok(meta) => {
                    if meta.file_type().is_symlink() {
                        continue;
                    }
                    if fs::read(&cand).ok().as_deref() == Some(bytes.as_slice()) {
                        invalidate_library_cache();
                        return Ok(ImportedCubeLut {
                            path: cand,
                            lut,
                            model_key,
                        });
                    }
                }
                Err(e) if e.kind() == std::io::ErrorKind::NotFound => {
                    chosen = Some(cand);
                    break;
                }
                Err(e) => {
                    return Err(format!("Failed to inspect '{}': {e}", cand.display()));
                }
            }
        }
        chosen.ok_or_else(|| {
            format!(
                "Unable to find an unused filename for '{safe_stem}.cube' in '{}'",
                dst_dir.display()
            )
        })?
    } else {
        base_dst
    };

    atomic_write_new_file(&final_dst, &bytes)?;
    invalidate_library_cache();

    Ok(ImportedCubeLut {
        path: final_dst,
        lut,
        model_key,
    })
}

/// Validates and imports a `.cube` file into `crate::dcp::dcp_library_root()`.
pub fn import_cube_lut(
    src: &Path,
    active_camera: Option<(&str, &str)>,
) -> Result<ImportedCubeLut, String> {
    let root = crate::dcp::dcp_library_root();
    import_cube_lut_to_root(&root, src, active_camera)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn sample_cube_2x2x2(header_extra: &str) -> String {
        let mut s = String::from(
            "\u{FEFF}TITLE \"Test Look\"\n\
             LUT_3D_SIZE 2\n\
             DOMAIN_MIN 0.0 0.0 0.0\n\
             DOMAIN_MAX 1.0 1.0 1.0\n",
        );
        if !header_extra.is_empty() {
            s.push_str(header_extra);
            if !header_extra.ends_with('\n') {
                s.push('\n');
            }
        }
        // R fastest, then G, then B
        for b in 0..2 {
            for g in 0..2 {
                for r in 0..2 {
                    s.push_str(&format!("{}.0 {}.0 {}.0\n", r, g, b));
                }
            }
        }
        s
    }

    fn temp_test_dir(tag: &str) -> PathBuf {
        let seq = TMP_WRITE_COUNTER.fetch_add(1, Ordering::Relaxed);
        let dir = std::env::temp_dir().join(format!(
            "rawpicker_cube_lut_test_{tag}_{}_{}",
            std::process::id(),
            seq
        ));
        let _ = fs::remove_dir_all(&dir);
        fs::create_dir_all(&dir).unwrap();
        dir
    }

    #[test]
    fn parse_valid_2x2x2_standard_srgb_cube() {
        let lut = parse_cube(&sample_cube_2x2x2("")).expect("should parse valid 2x2x2 .cube");
        assert_eq!(lut.title, "Test Look");
        assert_eq!(lut.size, 2);
        assert_eq!(lut.input_space, CubeInputSpace::Srgb);
        assert_eq!(lut.domain_min, [0.0, 0.0, 0.0]);
        assert_eq!(lut.domain_max, [1.0, 1.0, 1.0]);
        assert_eq!(lut.camera_model, None);
        assert!((lut.shaper_gamma - 2.2).abs() < 1e-6);
        assert_eq!(lut.data_rgba.len(), 2 * 2 * 2 * 4);
        assert_eq!(&lut.data_rgba[0..4], &[0.0, 0.0, 0.0, 0.0]);
        assert_eq!(&lut.data_rgba[4..8], &[1.0, 0.0, 0.0, 0.0]);
        assert_eq!(&lut.data_rgba[8..12], &[0.0, 1.0, 0.0, 0.0]);
        assert_eq!(&lut.data_rgba[16..20], &[0.0, 0.0, 1.0, 0.0]);
        assert_eq!(&lut.data_rgba[28..32], &[1.0, 1.0, 1.0, 0.0]);
    }

    #[test]
    fn parse_input_space_camera_raw_and_camera_model_and_domain() {
        // Legacy clut_tool comment -> CameraRaw
        let lut_legacy = parse_cube(&sample_cube_2x2x2(
            "# Generated by rawpicker clut_tool (shaper_gamma=2.4, wb_applied_cam_rgb)\n",
        ))
        .unwrap();
        assert_eq!(lut_legacy.input_space, CubeInputSpace::CameraRaw);
        assert!((lut_legacy.shaper_gamma - 2.4).abs() < 1e-6);
        assert_eq!(lut_legacy.camera_model, None);

        // Explicit input_space=camera_raw + camera_model directive + custom DOMAIN_MIN/MAX
        let custom = "\
            TITLE \"Z8 Underwater\"\n\
            # input_space=camera_raw\n\
            # camera_model=Nikon Z 8\n\
            LUT_3D_SIZE 2\n\
            DOMAIN_MIN 0.1 0.2 0.3\n\
            DOMAIN_MAX 0.9 0.8 0.7\n\
            0 0 0\n1 0 0\n0 1 0\n1 1 0\n0 0 1\n1 0 1\n0 1 1\n1 1 1\n";
        let lut = parse_cube(custom).unwrap();
        assert_eq!(lut.input_space, CubeInputSpace::CameraRaw);
        assert_eq!(lut.camera_model.as_deref(), Some("Nikon Z 8"));
        assert_eq!(lut.domain_min, [0.1, 0.2, 0.3]);
        assert_eq!(lut.domain_max, [0.9, 0.8, 0.7]);
    }

    #[test]
    fn parse_rejects_invalid_domain_min_ge_max() {
        let bad_eq = "\
            LUT_3D_SIZE 2\n\
            DOMAIN_MIN 0.5 0.0 0.0\n\
            DOMAIN_MAX 0.5 1.0 1.0\n\
            0 0 0\n1 0 0\n0 1 0\n1 1 0\n0 0 1\n1 0 1\n0 1 1\n1 1 1\n";
        assert!(parse_cube(bad_eq).is_err());

        let bad_gt = "\
            LUT_3D_SIZE 2\n\
            DOMAIN_MIN 0.0 0.8 0.0\n\
            DOMAIN_MAX 1.0 0.2 1.0\n\
            0 0 0\n1 0 0\n0 1 0\n1 1 0\n0 0 1\n1 0 1\n0 1 1\n1 1 1\n";
        assert!(parse_cube(bad_gt).is_err());
    }

    #[test]
    fn parse_rejects_bad_count_1d_and_nan() {
        let missing_entry = "LUT_3D_SIZE 2\n0 0 0\n1 0 0\n";
        assert!(parse_cube(missing_entry).is_err());

        let lut_1d = "LUT_1D_SIZE 2\n0 0 0\n1 1 1\n";
        assert!(parse_cube(lut_1d).is_err());

        let with_nan = "\
            LUT_3D_SIZE 2\n\
            0 0 0\n1 0 0\n0 1 0\n1 1 0\n0 0 1\n1 0 1\n0 1 1\nNaN 1 1\n";
        assert!(parse_cube(with_nan).is_err());
    }

    #[test]
    fn peek_cube_header_reads_metadata_without_full_body_validation() {
        let dir = temp_test_dir("peek");
        let p = dir.join("Kodak2383.cube");
        fs::write(
            &p,
            "TITLE \"Kodak 2383\"\n# camera_model=Sony ILCE-7RM5\n# input_space=camera_raw\nLUT_3D_SIZE 33\n0.0 0.0 0.0\n",
        )
        .unwrap();
        let hdr = peek_cube_header(&p).expect("peek should succeed at first data row");
        assert_eq!(hdr.title, "Kodak 2383");
        assert_eq!(hdr.size, 33);
        assert_eq!(hdr.input_space, CubeInputSpace::CameraRaw);
        assert_eq!(hdr.camera_model.as_deref(), Some("Sony ILCE-7RM5"));
        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn strict_title_matcher_prevents_z8_prefix_false_positives() {
        // Positive matches for Nikon Z 8 / Z8
        assert!(title_matches_camera("Nikon Z8 NX Studio", "NIKON CORPORATION", "NIKON Z 8"));
        assert!(title_matches_camera("Nikon Z 8 Standard", "NIKON CORPORATION", "NIKON Z 8"));
        assert!(title_matches_camera("Nikon Z 8 NX Studio", "NIKON CORPORATION", "NIKON Z8"));
        assert!(title_matches_camera("Nikon Z8 NX Studio", "NIKON CORPORATION", "NIKON Z8"));

        // Negative matches: z8 must NEVER match z80, z9, z6_2, or another vendor
        assert!(!title_matches_camera("Nikon Z80 Standard", "NIKON CORPORATION", "NIKON Z 8"));
        assert!(!title_matches_camera("Nikon Z 80 Standard", "NIKON CORPORATION", "NIKON Z 8"));
        assert!(!title_matches_camera("Nikon Z9 Standard", "NIKON CORPORATION", "NIKON Z 8"));
        assert!(!title_matches_camera("Nikon Z 6_2 Standard", "NIKON CORPORATION", "NIKON Z 8"));
        assert!(!title_matches_camera("Nikon Z6_2 Standard", "NIKON CORPORATION", "NIKON Z 8"));
        assert!(!title_matches_camera("Sony Z8 Custom", "NIKON CORPORATION", "NIKON Z 8"));
        assert!(!title_matches_camera("Nikon Z8 NX Studio", "SONY", "ILCE-7RM5"));

        // Other vendors
        assert!(title_matches_camera("Sony ILCE-7RM5 Vivid", "SONY", "ILCE-7RM5"));
        assert!(title_matches_camera("Canon EOS R5 Portrait", "Canon", "Canon EOS R5"));
        assert!(!title_matches_camera("Canon EOS R50 Portrait", "Canon", "Canon EOS R5"));
    }

    #[test]
    fn list_and_auto_match_enforce_camera_scoping_and_root_priority() {
        let root_hi = temp_test_dir("hi");
        let root_lo = temp_test_dir("lo");

        // Global sRGB LUTs in <root>/luts/
        fs::create_dir_all(root_hi.join("luts")).unwrap();
        fs::create_dir_all(root_lo.join("luts")).unwrap();
        fs::write(
            root_hi.join("luts").join("Film.cube"),
            sample_cube_2x2x2(""),
        )
        .unwrap();
        fs::write(
            root_lo.join("luts").join("Film.cube"),
            sample_cube_2x2x2("").replace("Test Look", "Low Priority Film"),
        )
        .unwrap();
        fs::write(
            root_lo.join("luts").join("Underwater.cube"),
            sample_cube_2x2x2(""),
        )
        .unwrap();
        // A CameraRaw LUT mistakenly dropped in luts/ must NOT appear in global sRGB list
        fs::write(
            root_hi.join("luts").join("WrongRaw.cube"),
            sample_cube_2x2x2("# input_space=camera_raw\n"),
        )
        .unwrap();

        // Canonical camera-calibrated LUTs under `<root>/luts/<Vendor>/<Model>/`
        fs::create_dir_all(root_hi.join("luts").join("Nikon").join("Z 8")).unwrap();
        fs::write(
            root_hi
                .join("luts")
                .join("Nikon")
                .join("Z 8")
                .join("Standard.cube"),
            sample_cube_2x2x2("# wb_applied_cam_rgb\n# camera_model=Nikon Z 8\n"),
        )
        .unwrap();
        fs::create_dir_all(root_hi.join("luts").join("Sony").join("ILCE-7RM5")).unwrap();
        fs::write(
            root_hi
                .join("luts")
                .join("Sony")
                .join("ILCE-7RM5")
                .join("Vivid.cube"),
            sample_cube_2x2x2("# input_space=camera_raw\n# camera_model=Sony ILCE-7RM5\n"),
        )
        .unwrap();

        // Legacy flat CameraRaw LUT in root_lo for Nikon Z8 (TITLE-matched)
        fs::write(
            root_lo.join("LJY.cube"),
            sample_cube_2x2x2("# wb_applied_cam_rgb\n").replace("Test Look", "Nikon Z8 NX Studio"),
        )
        .unwrap();
        // Legacy flat Standard.cube in root_lo should be shadowed by canonical luts/Nikon/Z 8/Standard.cube
        fs::write(
            root_lo.join("Standard.cube"),
            sample_cube_2x2x2("# wb_applied_cam_rgb\n").replace("Test Look", "Nikon Z8 Legacy"),
        )
        .unwrap();

        let roots = vec![root_hi.clone(), root_lo.clone()];

        // 1. Global sRGB list: deduped (Film from root_hi wins), sorted, no CameraRaw, no nested LUTs
        let globals = list_global_srgb_luts_from_roots(&roots);
        assert_eq!(globals.len(), 2);
        assert_eq!(globals[0].stem, "Film");
        assert_eq!(globals[0].path, root_hi.join("luts").join("Film.cube"));
        assert_eq!(globals[1].stem, "Underwater");

        // 2. Nikon Z 8 camera LUTs: gets canonical Standard.cube (hi) + legacy flat LJY.cube (lo), NOT Sony Vivid
        let z8_luts = list_camera_raw_luts_from_roots(&roots, "NIKON CORPORATION", "NIKON Z 8");
        assert_eq!(z8_luts.len(), 2);
        assert_eq!(z8_luts[0].stem, "LJY");
        assert_eq!(z8_luts[1].stem, "Standard");
        assert_eq!(
            z8_luts[1].path,
            root_hi
                .join("luts")
                .join("Nikon")
                .join("Z 8")
                .join("Standard.cube")
        );

        // 3. Nikon Z 9 gets NOTHING (Z8 LUTs must NEVER leak to Z9!)
        let z9_luts = list_camera_raw_luts_from_roots(&roots, "NIKON CORPORATION", "NIKON Z 9");
        assert!(z9_luts.is_empty());

        // 4. Auto-match prefers look_name ("LJY") over look_base ("Standard"), and never returns sRGB LUTs
        let auto_ljy = find_auto_camera_lut_from_roots(
            &roots,
            "NIKON CORPORATION",
            "NIKON Z 8",
            Some("LJY"),
            Some("Standard"),
        );
        assert_eq!(auto_ljy, Some(root_lo.join("LJY.cube")));

        let auto_fallback = find_auto_camera_lut_from_roots(
            &roots,
            "NIKON CORPORATION",
            "NIKON Z 8",
            Some("UnknownPC"),
            Some("Standard"),
        );
        assert_eq!(
            auto_fallback,
            Some(
                root_hi
                    .join("luts")
                    .join("Nikon")
                    .join("Z 8")
                    .join("Standard.cube")
            )
        );

        // Never returns global sRGB LUT even if look name matches "Film"
        let auto_no_srgb = find_auto_camera_lut_from_roots(
            &roots,
            "NIKON CORPORATION",
            "NIKON Z 8",
            Some("Film"),
            None,
        );
        assert_eq!(auto_no_srgb, None);

        // Sony auto-match works too (no longer Nikon-only!)
        let auto_sony = find_auto_camera_lut_from_roots(
            &roots,
            "SONY",
            "ILCE-7RM5",
            Some("Vivid"),
            None,
        );
        assert_eq!(
            auto_sony,
            Some(
                root_hi
                    .join("luts")
                    .join("Sony")
                    .join("ILCE-7RM5")
                    .join("Vivid.cube")
            )
        );

        let _ = fs::remove_dir_all(&root_hi);
        let _ = fs::remove_dir_all(&root_lo);
    }

    #[test]
    fn canonical_luts_subdir_priority_legacy_fallback_and_global_isolation() {
        let root_hi = temp_test_dir("lut_sep_hi");
        let root_lo = temp_test_dir("lut_sep_lo");

        // Canonical without index.tsv, including case-insensitive vendor + Z8 <-> Z 8 normalization.
        let canonical_z8_dir = root_lo.join("luts").join("nikon").join("Z8");
        fs::create_dir_all(&canonical_z8_dir).unwrap();
        let canonical_same = canonical_z8_dir.join("Same.cube");
        fs::write(
            &canonical_same,
            sample_cube_2x2x2("# wb_applied_cam_rgb\n").replace("Test Look", "Canonical Same"),
        )
        .unwrap();
        // Stray sRGB LUT nested inside luts/<Vendor>/<Model>/ must NOT leak into global sRGB list.
        fs::write(
            canonical_z8_dir.join("StraySrgb.cube"),
            sample_cube_2x2x2("").replace("Test Look", "Stray Srgb"),
        )
        .unwrap();
        // Valid direct child global sRGB LUT.
        let global_ok = root_hi.join("luts").join("GlobalLook.cube");
        fs::create_dir_all(root_hi.join("luts")).unwrap();
        fs::write(&global_ok, sample_cube_2x2x2("")).unwrap();

        // Legacy camera-dir fallback in higher-priority root:
        // - `Same.cube` must lose to canonical Pass 1 (even from root_lo).
        // - `Legacy.cube` must still load via Pass 2 when absent from luts/.
        let legacy_z8_dir = root_hi.join("Nikon").join("Z 8");
        fs::create_dir_all(&legacy_z8_dir).unwrap();
        fs::write(
            legacy_z8_dir.join("Same.cube"),
            sample_cube_2x2x2("# wb_applied_cam_rgb\n").replace("Test Look", "Legacy CamDir Same"),
        )
        .unwrap();
        let legacy_only = legacy_z8_dir.join("Legacy.cube");
        fs::write(
            &legacy_only,
            sample_cube_2x2x2("# wb_applied_cam_rgb\n").replace("Test Look", "Legacy Only"),
        )
        .unwrap();

        // Legacy flat fallback in root_hi:
        // - `Same.cube` must lose to Pass 1.
        // - `FlatOnly.cube` still loads via Pass 3.
        fs::write(
            root_hi.join("Same.cube"),
            sample_cube_2x2x2("# wb_applied_cam_rgb\n# camera_model=Nikon Z 8\n")
                .replace("Test Look", "Legacy Flat Same"),
        )
        .unwrap();
        let flat_only = root_hi.join("FlatOnly.cube");
        fs::write(
            &flat_only,
            sample_cube_2x2x2("# wb_applied_cam_rgb\n# camera_model=Nikon Z 8\n")
                .replace("Test Look", "Flat Only"),
        )
        .unwrap();

        let roots = vec![root_hi.clone(), root_lo.clone()];

        // 1. CameraRaw discovery: canonical Z8 <-> Z 8 without index.tsv, priority order, legacy fallbacks.
        let z8_luts = list_camera_raw_luts_from_roots(&roots, "NIKON CORPORATION", "NIKON Z 8");
        assert_eq!(z8_luts.len(), 3);
        assert_eq!(z8_luts[0].stem, "FlatOnly");
        assert_eq!(z8_luts[0].path, flat_only);
        assert_eq!(z8_luts[1].stem, "Legacy");
        assert_eq!(z8_luts[1].path, legacy_only);
        assert_eq!(z8_luts[2].stem, "Same");
        assert_eq!(z8_luts[2].path, canonical_same);
        assert_eq!(z8_luts[2].title, "Canonical Same");

        // 2. Global sRGB isolation: neither CameraRaw nor stray Srgb under luts/<Vendor>/<Model>/ leaks.
        let globals = list_global_srgb_luts_from_roots(&roots);
        assert_eq!(globals.len(), 1);
        assert_eq!(globals[0].stem, "GlobalLook");
        assert_eq!(globals[0].path, global_ok);

        let _ = fs::remove_dir_all(&root_hi);
        let _ = fs::remove_dir_all(&root_lo);
    }

    #[test]
    fn import_cube_lut_routes_srgb_and_camera_raw_and_guards_errors() {
        let root = temp_test_dir("import_root");
        let src_dir = temp_test_dir("import_src");
        let gen0 = library_generation();

        // 1. Standard sRGB LUT -> <root>/luts/Cinema.cube
        let src_srgb = src_dir.join("Cinema.cube");
        fs::write(&src_srgb, sample_cube_2x2x2("")).unwrap();
        let imp_srgb = import_cube_lut_to_root(&root, &src_srgb, None).unwrap();
        assert_eq!(imp_srgb.path, root.join("luts").join("Cinema.cube"));
        assert_eq!(imp_srgb.lut.input_space, CubeInputSpace::Srgb);
        assert_eq!(imp_srgb.model_key, None);
        assert!(imp_srgb.path.is_file());
        assert!(library_generation() > gen0);

        // Self-copy guard succeeds without error
        let imp_same = import_cube_lut_to_root(&root, &imp_srgb.path, None).unwrap();
        assert_eq!(imp_same.path, imp_srgb.path);

        // Re-importing identical bytes from another source reuses the existing destination path
        let src_srgb_dup = src_dir.join("dup_sub");
        fs::create_dir_all(&src_srgb_dup).unwrap();
        let src_srgb_identical = src_srgb_dup.join("Cinema.cube");
        fs::write(&src_srgb_identical, sample_cube_2x2x2("")).unwrap();
        let imp_identical = import_cube_lut_to_root(&root, &src_srgb_identical, None).unwrap();
        assert_eq!(imp_identical.path, imp_srgb.path);

        // Re-importing DIFFERENT bytes with same filename auto-renames to Cinema_1.cube (never overwrites!)
        let src_srgb_diff = src_srgb_dup.join("Cinema.cube");
        fs::write(
            &src_srgb_diff,
            sample_cube_2x2x2("").replace("Test Look", "Cinema v2"),
        )
        .unwrap();
        let imp_renamed = import_cube_lut_to_root(&root, &src_srgb_diff, None).unwrap();
        assert_eq!(imp_renamed.path, root.join("luts").join("Cinema_1.cube"));
        assert_eq!(imp_renamed.lut.title, "Cinema v2");
        assert!(fs::read_to_string(&imp_srgb.path)
            .unwrap()
            .contains("Test Look"));

        // 2. CameraRaw LUT with # camera_model -> <root>/luts/Nikon/Z 8/MyPC.cube (even with no active photo)
        let src_raw_hdr = src_dir.join("MyPC.cube");
        fs::write(
            &src_raw_hdr,
            sample_cube_2x2x2("# wb_applied_cam_rgb\n# camera_model=Nikon Z 8\n"),
        )
        .unwrap();
        let imp_raw_hdr = import_cube_lut_to_root(&root, &src_raw_hdr, None).unwrap();
        assert_eq!(
            imp_raw_hdr.path,
            root.join("luts").join("Nikon").join("Z 8").join("MyPC.cube")
        );
        assert_eq!(imp_raw_hdr.model_key.as_deref(), Some("nikon:z8"));

        // 3. CameraRaw LUT with vendor-less `# camera_model=Z 8` uses active_camera's make
        let src_vendorless = src_dir.join("Vendorless.cube");
        fs::write(
            &src_vendorless,
            sample_cube_2x2x2("# wb_applied_cam_rgb\n# camera_model=Z 8\n"),
        )
        .unwrap();
        let imp_vendorless = import_cube_lut_to_root(
            &root,
            &src_vendorless,
            Some(("NIKON CORPORATION", "NIKON Z 8")),
        )
        .unwrap();
        assert_eq!(
            imp_vendorless.path,
            root.join("luts")
                .join("Nikon")
                .join("Z 8")
                .join("Vendorless.cube")
        );
        assert_eq!(imp_vendorless.model_key.as_deref(), Some("nikon:z8"));

        // 4. Cross-camera TITLE-detected CameraRaw LUT (Nikon Z8 imported while Sony photo is open)
        // must keep Nikon Z8 model_key and NEVER mis-bind to Sony!
        let src_title_z8 = src_dir.join("Z8Look.cube");
        fs::write(
            &src_title_z8,
            sample_cube_2x2x2("# wb_applied_cam_rgb\n").replace("Test Look", "Nikon Z8 NX Studio"),
        )
        .unwrap();
        let imp_cross =
            import_cube_lut_to_root(&root, &src_title_z8, Some(("SONY", "ILCE-7RM5"))).unwrap();
        assert_eq!(
            imp_cross.path,
            root.join("luts")
                .join("Nikon")
                .join("Z 8")
                .join("Z8Look.cube")
        );
        assert_eq!(imp_cross.model_key.as_deref(), Some("nikon:z8"));

        // 5. CameraRaw LUT without # camera_model or vendor title -> uses active_camera
        let src_raw_active = src_dir.join("DiveBlue.cube");
        fs::write(
            &src_raw_active,
            sample_cube_2x2x2("# input_space=camera_raw\n"),
        )
        .unwrap();
        // Error when active_camera is None
        let err = import_cube_lut_to_root(&root, &src_raw_active, None).unwrap_err();
        assert!(err.contains("camera model"));
        // Succeeds when active_camera is provided
        let imp_raw_active =
            import_cube_lut_to_root(&root, &src_raw_active, Some(("SONY", "ILCE-7RM5"))).unwrap();
        assert_eq!(
            imp_raw_active.path,
            root.join("luts")
                .join("Sony")
                .join("ILCE-7RM5")
                .join("DiveBlue.cube")
        );
        assert_eq!(imp_raw_active.model_key.as_deref(), Some("sony:ilce-7rm5"));

        // 6. Windows reserved device names are sanitized cleanly
        assert_eq!(sanitize_path_component("CON"), "_CON");
        assert_eq!(sanitize_path_component("nul"), "_nul");
        assert_eq!(sanitize_path_component("COM1"), "_COM1");
        assert_eq!(sanitize_path_component("lpt9"), "_lpt9");
        assert_eq!(sanitize_path_component("AUX.foo"), "_AUX.foo");
        assert_eq!(sanitize_path_component("Cinema"), "Cinema");

        let _ = fs::remove_dir_all(&root);
        let _ = fs::remove_dir_all(&src_dir);
    }
}
