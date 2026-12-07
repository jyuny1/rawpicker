//! Folder-keyed photo triage persistence stored outside photo folders.

use std::collections::{BTreeMap, BTreeSet};
use std::fs;
use std::path::{Path, PathBuf};

/// Triage mark assigned to an image file.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Default)]
pub enum TriageMark {
    #[default]
    Unmarked,
    Picked,
    Rejected,
}

/// Sparse per-photo overrides persisted alongside folder triage metadata.
///
/// Only fields explicitly modified away from defaults are stored.
#[derive(Debug, Clone, PartialEq, Default, serde::Serialize, serde::Deserialize)]
#[serde(default)]
pub struct PhotoSettings {
    #[serde(skip_serializing_if = "Option::is_none")]
    pub exposure_ev: Option<f32>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub tone: Option<crate::focus_gpu::ToneAdjustments>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub wb_temp_k: Option<f32>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub wet_lens: Option<crate::optics::WetLensDiopter>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub optics_port: Option<crate::optics::OpticalPort>,
}

impl PhotoSettings {
    /// Normalizes fields by clamping valid values and clearing defaults/non-finite numbers.
    pub fn sanitize(&mut self) {
        self.exposure_ev = self
            .exposure_ev
            .filter(|v| v.is_finite() && v.abs() > 1e-4)
            .map(|v| v.clamp(-5.0, 5.0));
        self.tone = self.tone.map(|t| t.clamped()).filter(|t| !t.is_default());
        self.wb_temp_k = self
            .wb_temp_k
            .filter(|v| v.is_finite() && (1500.0..=50000.0).contains(v));
        if self.wet_lens == Some(crate::optics::WetLensDiopter::None) {
            self.wet_lens = None;
        }
    }

    /// Returns `true` when no per-photo overrides are set.
    pub fn is_empty(&self) -> bool {
        self.exposure_ev.is_none()
            && self.tone.is_none()
            && self.wb_temp_k.is_none()
            && self.wet_lens.is_none()
            && self.optics_port.is_none()
    }
}

/// Persisted triage state for a single photo folder.
#[derive(Debug, Clone, PartialEq, Default)]
pub struct FolderTriageState {
    /// Marks keyed by filename basename (for example, `"_DBJ1934.NEF"`).
    pub marks: BTreeMap<String, TriageMark>,
    /// Basename of the last selected image in the folder.
    pub last_selected_file: Option<String>,
    /// Basenames of files whose black level was fixed (BL-fixed); persisted across sessions.
    pub bl_fixed_files: BTreeSet<String>,
    /// Per-photo Tone / WB / Diopter / Port overrides keyed by filename basename.
    pub photo_settings: BTreeMap<String, PhotoSettings>,
}

#[cfg(windows)]
pub(crate) fn data_base_dir() -> Option<PathBuf> {
    std::env::var_os("LOCALAPPDATA")
        .filter(|v| !v.is_empty())
        .map(PathBuf::from)
}

#[cfg(target_os = "macos")]
pub(crate) fn data_base_dir() -> Option<PathBuf> {
    resolve_macos_data_base_dir(
        std::env::var_os("XDG_DATA_HOME").as_deref(),
        std::env::var_os("HOME").as_deref(),
    )
}

#[cfg(any(target_os = "macos", test))]
fn resolve_macos_data_base_dir(
    xdg_data_home: Option<&std::ffi::OsStr>,
    home: Option<&std::ffi::OsStr>,
) -> Option<PathBuf> {
    if let Some(xdg) = xdg_data_home.filter(|v| !v.is_empty()) {
        return Some(PathBuf::from(xdg));
    }
    home.filter(|v| !v.is_empty())
        .map(|home| PathBuf::from(home).join("Library").join("Application Support"))
}

#[cfg(all(not(windows), not(target_os = "macos")))]
pub(crate) fn data_base_dir() -> Option<PathBuf> {
    if let Some(xdg) = std::env::var_os("XDG_DATA_HOME").filter(|v| !v.is_empty()) {
        return Some(PathBuf::from(xdg));
    }
    std::env::var_os("HOME")
        .filter(|v| !v.is_empty())
        .map(|home| PathBuf::from(home).join(".local/share"))
}

fn normalize_folder_for_hash(folder: &Path) -> String {
    let resolved = fs::canonicalize(folder).unwrap_or_else(|_| folder.to_path_buf());
    let mut s = resolved.to_string_lossy().into_owned();
    if let Some(rest) = s.strip_prefix("\\\\?\\UNC\\") {
        s = format!("\\\\{rest}");
    } else if let Some(rest) = s.strip_prefix("\\\\?\\") {
        s = rest.to_string();
    }
    s = s.replace('\\', "/");
    while s.len() > 1 && s.ends_with('/') {
        if s.len() == 3 && s.as_bytes().get(1) == Some(&b':') {
            break;
        }
        s.pop();
    }
    if cfg!(windows) {
        s.make_ascii_lowercase();
    }
    s
}

fn fnv1a_64(bytes: &[u8]) -> u64 {
    const OFFSET_BASIS: u64 = 0xcbf2_9ce4_8422_2325;
    const PRIME: u64 = 0x0000_0100_0000_01b3;
    let mut hash = OFFSET_BASIS;
    for &b in bytes {
        hash ^= b as u64;
        hash = hash.wrapping_mul(PRIME);
    }
    hash
}

/// Returns the external JSON path used to persist triage marks for `folder`.
///
/// Never points inside `folder` itself.
pub fn triage_store_path(folder: &Path) -> Option<PathBuf> {
    let base = data_base_dir()?;
    let normalized = normalize_folder_for_hash(folder);
    let hash = fnv1a_64(normalized.as_bytes());
    Some(
        base.join("rawpicker")
            .join("triage")
            .join(format!("{hash:016x}.json")),
    )
}

/// Loads persisted triage state for `folder`.
///
/// Returns `FolderTriageState::default()` if the file is missing, unreadable,
/// or contains malformed JSON.
pub fn load_folder_triage(folder: &Path) -> FolderTriageState {
    let Some(path) = triage_store_path(folder) else {
        return FolderTriageState::default();
    };
    load_triage_from_path(&path)
}

/// Saves `state` for `folder` into the external triage store.
///
/// Omits `TriageMark::Unmarked` entries and writes atomically via a `.tmp`
/// file when possible.
pub fn save_folder_triage(folder: &Path, state: &FolderTriageState) -> Result<(), String> {
    let path = triage_store_path(folder)
        .ok_or_else(|| "Unable to determine triage storage directory".to_string())?;
    save_triage_to_path(&path, folder, state)
}

fn load_triage_from_path(path: &Path) -> FolderTriageState {
    let Ok(text) = fs::read_to_string(path) else {
        return FolderTriageState::default();
    };
    parse_triage_json(&text).unwrap_or_default()
}

fn save_triage_to_path(
    path: &Path,
    folder: &Path,
    state: &FolderTriageState,
) -> Result<(), String> {
    if let Some(parent) = path.parent() {
        fs::create_dir_all(parent)
            .map_err(|e| format!("Failed to create triage directory {}: {e}", parent.display()))?;
    }

    let json = serialize_triage_json(folder, state);
    let tmp_path = path.with_extension("json.tmp");

    if fs::write(&tmp_path, json.as_bytes()).is_ok() {
        if fs::rename(&tmp_path, path).is_ok() {
            return Ok(());
        }
        let _ = fs::remove_file(&tmp_path);
    }

    fs::write(path, json.as_bytes())
        .map_err(|e| format!("Failed to write triage file {}: {e}", path.display()))
}

fn push_json_escaped(out: &mut String, s: &str) {
    out.push('"');
    for ch in s.chars() {
        match ch {
            '"' => out.push_str("\\\""),
            '\\' => out.push_str("\\\\"),
            '\x08' => out.push_str("\\b"),
            '\x0c' => out.push_str("\\f"),
            '\n' => out.push_str("\\n"),
            '\r' => out.push_str("\\r"),
            '\t' => out.push_str("\\t"),
            c if (c as u32) < 0x20 => {
                use std::fmt::Write as _;
                let _ = write!(out, "\\u{:04x}", c as u32);
            }
            c => out.push(c),
        }
    }
    out.push('"');
}

fn serialize_triage_json(folder: &Path, state: &FolderTriageState) -> String {
    let mut out = String::from("{\n  \"version\": 1,\n  \"folder\": ");
    push_json_escaped(&mut out, &folder.to_string_lossy());
    out.push_str(",\n  \"last_selected_file\": ");
    match &state.last_selected_file {
        Some(name) => push_json_escaped(&mut out, name),
        None => out.push_str("null"),
    }
    out.push_str(",\n  \"marks\": {");

    let mut first = true;
    for (filename, mark) in &state.marks {
        let label = match mark {
            TriageMark::Unmarked => continue,
            TriageMark::Picked => "picked",
            TriageMark::Rejected => "rejected",
        };
        if first {
            out.push('\n');
            first = false;
        } else {
            out.push_str(",\n");
        }
        out.push_str("    ");
        push_json_escaped(&mut out, filename);
        out.push_str(": ");
        push_json_escaped(&mut out, label);
    }

    if !first {
        out.push('\n');
        out.push_str("  }");
    } else {
        out.push('}');
    }

    out.push_str(",\n  \"bl_fixed_files\": [");
    let mut first_bl = true;
    for filename in &state.bl_fixed_files {
        if first_bl {
            out.push('\n');
            first_bl = false;
        } else {
            out.push_str(",\n");
        }
        out.push_str("    ");
        push_json_escaped(&mut out, filename);
    }
    if !first_bl {
        out.push_str("\n  ");
    }
    out.push(']');

    let clean_settings: BTreeMap<&String, PhotoSettings> = state
        .photo_settings
        .iter()
        .filter_map(|(k, v)| {
            let mut s = v.clone();
            s.sanitize();
            (!s.is_empty()).then_some((k, s))
        })
        .collect();
    if !clean_settings.is_empty() {
        if let Ok(settings_json) = serde_json::to_string_pretty(&clean_settings) {
            out.push_str(",\n  \"photo_settings\": ");
            for (i, line) in settings_json.lines().enumerate() {
                if i > 0 {
                    out.push_str("\n  ");
                }
                out.push_str(line);
            }
        }
    }

    out.push_str("\n}\n");
    out
}

struct JsonScanner<'a> {
    src: &'a str,
    pos: usize,
}

impl<'a> JsonScanner<'a> {
    fn new(src: &'a str) -> Self {
        let trimmed = src.strip_prefix('\u{FEFF}').unwrap_or(src);
        Self {
            src: trimmed,
            pos: 0,
        }
    }

    fn bytes(&self) -> &[u8] {
        self.src.as_bytes()
    }

    fn rest(&self) -> &'a str {
        &self.src[self.pos..]
    }

    fn skip_ws(&mut self) {
        while let Some(&b) = self.bytes().get(self.pos) {
            if matches!(b, b' ' | b'\t' | b'\r' | b'\n') {
                self.pos += 1;
            } else {
                break;
            }
        }
    }

    fn peek_byte(&self) -> Option<u8> {
        self.bytes().get(self.pos).copied()
    }

    fn next_byte(&mut self) -> Option<u8> {
        let b = self.peek_byte()?;
        self.pos += 1;
        Some(b)
    }

    fn expect_byte(&mut self, expected: u8) -> Option<()> {
        self.skip_ws();
        if self.peek_byte() == Some(expected) {
            self.pos += 1;
            Some(())
        } else {
            None
        }
    }

    fn parse_hex4(&mut self) -> Option<u16> {
        let hex = self.rest().get(0..4)?;
        if !hex.is_ascii() {
            return None;
        }
        let val = u16::from_str_radix(hex, 16).ok()?;
        self.pos += 4;
        Some(val)
    }

    fn parse_string(&mut self) -> Option<String> {
        self.skip_ws();
        if self.next_byte()? != b'"' {
            return None;
        }
        let mut out = String::new();
        loop {
            let b = self.peek_byte()?;
            if b < 0x80 {
                match b {
                    b'"' => {
                        self.pos += 1;
                        return Some(out);
                    }
                    b'\\' => {
                        self.pos += 1;
                        let esc = self.next_byte()?;
                        match esc {
                            b'"' => out.push('"'),
                            b'\\' => out.push('\\'),
                            b'/' => out.push('/'),
                            b'b' => out.push('\x08'),
                            b'f' => out.push('\x0c'),
                            b'n' => out.push('\n'),
                            b'r' => out.push('\r'),
                            b't' => out.push('\t'),
                            b'u' => {
                                let code = self.parse_hex4()?;
                                if (0xD800..=0xDBFF).contains(&code) {
                                    if self.rest().starts_with("\\u") {
                                        let saved = self.pos;
                                        self.pos += 2;
                                        if let Some(low) = self.parse_hex4() {
                                            if (0xDC00..=0xDFFF).contains(&low) {
                                                let cp = 0x10000
                                                    + (((code as u32 - 0xD800) << 10)
                                                        | (low as u32 - 0xDC00));
                                                out.push(char::from_u32(cp).unwrap_or('\u{FFFD}'));
                                                continue;
                                            }
                                        }
                                        self.pos = saved;
                                    }
                                    out.push('\u{FFFD}');
                                } else {
                                    out.push(char::from_u32(code as u32).unwrap_or('\u{FFFD}'));
                                }
                            }
                            _ => return None,
                        }
                    }
                    0x00..=0x1F => return None,
                    _ => {
                        out.push(b as char);
                        self.pos += 1;
                    }
                }
            } else {
                let ch = self.rest().chars().next()?;
                out.push(ch);
                self.pos += ch.len_utf8();
            }
        }
    }

    fn parse_null(&mut self) -> Option<()> {
        self.skip_ws();
        if self.rest().starts_with("null") {
            self.pos += 4;
            Some(())
        } else {
            None
        }
    }

    fn skip_value(&mut self, depth: usize) -> Option<()> {
        if depth > 64 {
            return None;
        }
        self.skip_ws();
        match self.peek_byte()? {
            b'"' => {
                let _ = self.parse_string()?;
                Some(())
            }
            b'{' => {
                self.pos += 1;
                self.skip_ws();
                if self.peek_byte() == Some(b'}') {
                    self.pos += 1;
                    return Some(());
                }
                loop {
                    let _ = self.parse_string()?;
                    self.expect_byte(b':')?;
                    self.skip_value(depth + 1)?;
                    self.skip_ws();
                    match self.next_byte()? {
                        b',' => continue,
                        b'}' => return Some(()),
                        _ => return None,
                    }
                }
            }
            b'[' => {
                self.pos += 1;
                self.skip_ws();
                if self.peek_byte() == Some(b']') {
                    self.pos += 1;
                    return Some(());
                }
                loop {
                    self.skip_value(depth + 1)?;
                    self.skip_ws();
                    match self.next_byte()? {
                        b',' => continue,
                        b']' => return Some(()),
                        _ => return None,
                    }
                }
            }
            b't' => {
                if self.rest().starts_with("true") {
                    self.pos += 4;
                    Some(())
                } else {
                    None
                }
            }
            b'f' => {
                if self.rest().starts_with("false") {
                    self.pos += 5;
                    Some(())
                } else {
                    None
                }
            }
            b'n' => self.parse_null(),
            b'-' | b'0'..=b'9' => {
                if self.peek_byte() == Some(b'-') {
                    self.pos += 1;
                }
                let mut saw_digit = false;
                while let Some(b) = self.peek_byte() {
                    if b.is_ascii_digit() {
                        saw_digit = true;
                        self.pos += 1;
                    } else {
                        break;
                    }
                }
                if !saw_digit {
                    return None;
                }
                if self.peek_byte() == Some(b'.') {
                    self.pos += 1;
                    let mut saw_frac = false;
                    while let Some(b) = self.peek_byte() {
                        if b.is_ascii_digit() {
                            saw_frac = true;
                            self.pos += 1;
                        } else {
                            break;
                        }
                    }
                    if !saw_frac {
                        return None;
                    }
                }
                if matches!(self.peek_byte(), Some(b'e' | b'E')) {
                    self.pos += 1;
                    if matches!(self.peek_byte(), Some(b'+' | b'-')) {
                        self.pos += 1;
                    }
                    let mut saw_exp = false;
                    while let Some(b) = self.peek_byte() {
                        if b.is_ascii_digit() {
                            saw_exp = true;
                            self.pos += 1;
                        } else {
                            break;
                        }
                    }
                    if !saw_exp {
                        return None;
                    }
                }
                Some(())
            }
            _ => None,
        }
    }
}

fn parse_triage_json(json_text: &str) -> Option<FolderTriageState> {
    let mut scanner = JsonScanner::new(json_text);
    scanner.expect_byte(b'{')?;
    scanner.skip_ws();

    let mut state = FolderTriageState::default();
    if scanner.peek_byte() == Some(b'}') {
        scanner.pos += 1;
        scanner.skip_ws();
        return if scanner.pos == scanner.src.len() {
            Some(state)
        } else {
            None
        };
    }

    loop {
        let key = scanner.parse_string()?;
        scanner.expect_byte(b':')?;
        scanner.skip_ws();

        match key.as_str() {
            "last_selected_file" => {
                if scanner.peek_byte() == Some(b'n') {
                    scanner.parse_null()?;
                    state.last_selected_file = None;
                } else {
                    state.last_selected_file = Some(scanner.parse_string()?);
                }
            }
            "marks" => {
                scanner.expect_byte(b'{')?;
                scanner.skip_ws();
                if scanner.peek_byte() == Some(b'}') {
                    scanner.pos += 1;
                } else {
                    loop {
                        let filename = scanner.parse_string()?;
                        scanner.expect_byte(b':')?;
                        let val = scanner.parse_string()?;
                        if val.eq_ignore_ascii_case("picked") {
                            state.marks.insert(filename, TriageMark::Picked);
                        } else if val.eq_ignore_ascii_case("rejected") {
                            state.marks.insert(filename, TriageMark::Rejected);
                        }
                        scanner.skip_ws();
                        match scanner.next_byte()? {
                            b',' => continue,
                            b'}' => break,
                            _ => return None,
                        }
                    }
                }
            }
            "bl_fixed_files" => {
                if scanner.peek_byte() == Some(b'n') {
                    scanner.parse_null()?;
                } else {
                    scanner.expect_byte(b'[')?;
                    scanner.skip_ws();
                    if scanner.peek_byte() == Some(b']') {
                        scanner.pos += 1;
                    } else {
                        loop {
                            let filename = scanner.parse_string()?;
                            state.bl_fixed_files.insert(filename);
                            scanner.skip_ws();
                            match scanner.next_byte()? {
                                b',' => continue,
                                b']' => break,
                                _ => return None,
                            }
                        }
                    }
                }
            }
            "photo_settings" => {
                if scanner.peek_byte() == Some(b'n') {
                    scanner.parse_null()?;
                } else {
                    let start = scanner.pos;
                    scanner.skip_value(0)?;
                    let raw_slice = &scanner.src[start..scanner.pos];
                    if let Ok(map) =
                        serde_json::from_str::<BTreeMap<String, PhotoSettings>>(raw_slice)
                    {
                        for (filename, mut s) in map {
                            s.sanitize();
                            if !s.is_empty() {
                                state.photo_settings.insert(filename, s);
                            }
                        }
                    }
                }
            }
            _ => {
                scanner.skip_value(0)?;
            }
        }

        scanner.skip_ws();
        match scanner.next_byte()? {
            b',' => continue,
            b'}' => break,
            _ => return None,
        }
    }

    scanner.skip_ws();
    if scanner.pos == scanner.src.len() {
        Some(state)
    } else {
        None
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn test_serialize_and_parse_roundtrip_with_special_filenames() {
        let mut state = FolderTriageState {
            marks: BTreeMap::new(),
            last_selected_file: Some("photo \"01\" \\ test\t1.NEF".to_string()),
            bl_fixed_files: BTreeSet::new(),
            photo_settings: BTreeMap::new(),
        };
        state
            .marks
            .insert("_DBJ1934.NEF".to_string(), TriageMark::Picked);
        state
            .marks
            .insert("img with spaces.NEF".to_string(), TriageMark::Rejected);
        state
            .marks
            .insert("quote\"and\\slash.NEF".to_string(), TriageMark::Picked);
        state
            .marks
            .insert("ignored_unmarked.NEF".to_string(), TriageMark::Unmarked);

        let folder = Path::new("/photos/2026 \"Spring\"\\Shoot");
        let json = serialize_triage_json(folder, &state);
        assert!(!json.contains("ignored_unmarked.NEF"));

        let parsed = parse_triage_json(&json).expect("valid triage json should parse");
        assert_eq!(parsed.last_selected_file, state.last_selected_file);
        assert_eq!(parsed.marks.len(), 3);
        assert_eq!(parsed.marks.get("_DBJ1934.NEF"), Some(&TriageMark::Picked));
        assert_eq!(
            parsed.marks.get("img with spaces.NEF"),
            Some(&TriageMark::Rejected)
        );
        assert_eq!(
            parsed.marks.get("quote\"and\\slash.NEF"),
            Some(&TriageMark::Picked)
        );
        assert_eq!(parsed.marks.get("ignored_unmarked.NEF"), None);
    }

    #[test]
    fn test_bl_fixed_files_roundtrip_with_special_names() {
        let mut state = FolderTriageState::default();
        state
            .marks
            .insert("a.ARW".to_string(), TriageMark::Picked);
        state.bl_fixed_files.insert("a.ARW".to_string());
        state.bl_fixed_files.insert("we\"ird\\name\t.ARW".to_string());
        state.bl_fixed_files.insert("日本語.ARW".to_string());

        let json = serialize_triage_json(Path::new("/photos/x"), &state);
        let parsed = parse_triage_json(&json).expect("valid triage json should parse");
        assert_eq!(parsed, state);
    }

    #[test]
    fn test_bl_fixed_only_state_roundtrips_via_file() {
        let unique = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .map(|d| d.as_nanos())
            .unwrap_or(0);
        let store_file = std::env::temp_dir().join(format!("rawpicker_triage_bl_only_{unique}.json"));
        let mut state = FolderTriageState::default();
        state.bl_fixed_files.insert("only.ARW".to_string());

        save_triage_to_path(&store_file, Path::new("/tmp/photos"), &state)
            .expect("save should succeed");
        let loaded = load_triage_from_path(&store_file);
        assert_eq!(loaded, state);
        assert!(loaded.marks.is_empty());

        let _ = fs::remove_file(&store_file);
    }

    #[test]
    fn test_empty_state_serializes_empty_bl_fixed_array() {
        let json = serialize_triage_json(Path::new("/photos/x"), &FolderTriageState::default());
        assert!(json.contains("\"bl_fixed_files\": []"));
        let parsed = parse_triage_json(&json).expect("valid triage json should parse");
        assert_eq!(parsed, FolderTriageState::default());
    }

    #[test]
    fn test_legacy_json_without_bl_fixed_files_loads() {
        let legacy = "{\n  \"version\": 1,\n  \"folder\": \"/photos/old\",\n  \"last_selected_file\": \"b.NEF\",\n  \"marks\": {\n    \"a.NEF\": \"picked\",\n    \"b.NEF\": \"rejected\"\n  }\n}\n";
        let parsed = parse_triage_json(legacy).expect("legacy json should parse");
        assert!(parsed.bl_fixed_files.is_empty());
        assert_eq!(parsed.last_selected_file.as_deref(), Some("b.NEF"));
        assert_eq!(parsed.marks.get("a.NEF"), Some(&TriageMark::Picked));
        assert_eq!(parsed.marks.get("b.NEF"), Some(&TriageMark::Rejected));
    }

    #[test]
    fn test_missing_and_malformed_files_return_default() {
        let unique = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .map(|d| d.as_nanos())
            .unwrap_or(0);
        let missing = std::env::temp_dir().join(format!("rawpicker_triage_missing_{unique}.json"));
        assert_eq!(load_triage_from_path(&missing), FolderTriageState::default());

        assert_eq!(parse_triage_json(""), None);
        assert_eq!(parse_triage_json("{not valid json"), None);
        assert_eq!(
            parse_triage_json("{\"marks\":{\"a.NEF\":\"picked\"}"),
            None
        );

        let store_file =
            std::env::temp_dir().join(format!("rawpicker_triage_roundtrip_{unique}.json"));
        let mut state = FolderTriageState::default();
        state
            .marks
            .insert("A \"1\"\\B.NEF".to_string(), TriageMark::Rejected);
        state.last_selected_file = Some("A \"1\"\\B.NEF".to_string());

        save_triage_to_path(&store_file, Path::new("/tmp/photos"), &state)
            .expect("save should succeed");
        let loaded = load_triage_from_path(&store_file);
        assert_eq!(loaded, state);

        let _ = fs::remove_file(&store_file);
    }

    #[test]
    fn test_triage_store_path_never_inside_photo_folder() {
        let photo_dir = Path::new("/tmp/my_raw_photos");
        if let Some(store_path) = triage_store_path(photo_dir) {
            assert!(!store_path.starts_with(photo_dir));
            assert_eq!(
                store_path.extension().and_then(|e| e.to_str()),
                Some("json")
            );
        }
    }

    #[test]
    fn test_macos_data_base_dir_resolution() {
        use std::ffi::OsStr;

        assert_eq!(
            resolve_macos_data_base_dir(
                Some(OsStr::new("/custom/xdg")),
                Some(OsStr::new("/Users/alice")),
            ),
            Some(PathBuf::from("/custom/xdg"))
        );
        assert_eq!(
            resolve_macos_data_base_dir(
                Some(OsStr::new("")),
                Some(OsStr::new("/Users/alice")),
            ),
            Some(PathBuf::from("/Users/alice/Library/Application Support"))
        );
        assert_eq!(
            resolve_macos_data_base_dir(None, Some(OsStr::new("/Users/alice"))),
            Some(PathBuf::from("/Users/alice/Library/Application Support"))
        );
        assert_eq!(
            resolve_macos_data_base_dir(None, Some(OsStr::new(""))),
            None
        );
        assert_eq!(resolve_macos_data_base_dir(None, None), None);
    }

    #[test]
    fn test_photo_settings_roundtrip_and_sanitization() {
        let mut state = FolderTriageState::default();
        state.photo_settings.insert(
            "DSC_4640.NEF".to_string(),
            PhotoSettings {
                exposure_ev: Some(0.75),
                tone: Some(crate::focus_gpu::ToneAdjustments {
                    contrast: 15.0,
                    highlights: -20.0,
                    shadows: 30.0,
                    whites: 5.0,
                    blacks: -10.0,
                }),
                wb_temp_k: Some(5800.0),
                wet_lens: Some(crate::optics::WetLensDiopter::Plus10),
                optics_port: Some(crate::optics::OpticalPort::Air),
            },
        );
        // Neutral/default-only entry must be omitted during serialization
        state.photo_settings.insert(
            "NEUTRAL.NEF".to_string(),
            PhotoSettings {
                exposure_ev: Some(0.0),
                tone: Some(crate::focus_gpu::ToneAdjustments::default()),
                wb_temp_k: None,
                wet_lens: Some(crate::optics::WetLensDiopter::None),
                optics_port: None,
            },
        );

        let json = serialize_triage_json(Path::new("/photos/dive"), &state);
        assert!(json.contains("\"photo_settings\""));
        assert!(!json.contains("NEUTRAL.NEF"));

        let parsed = parse_triage_json(&json).expect("photo_settings JSON should parse");
        assert_eq!(parsed.photo_settings.len(), 1);
        let s = parsed
            .photo_settings
            .get("DSC_4640.NEF")
            .expect("DSC_4640 settings");
        assert_eq!(s.exposure_ev, Some(0.75));
        assert_eq!(s.wb_temp_k, Some(5800.0));
        assert_eq!(s.wet_lens, Some(crate::optics::WetLensDiopter::Plus10));
        assert_eq!(s.optics_port, Some(crate::optics::OpticalPort::Air));
        assert_eq!(s.tone.expect("tone").shadows, 30.0);
    }
}
