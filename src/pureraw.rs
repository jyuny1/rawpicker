//! DxO PureRAW 5 executable discovery, preset parsing, and launch helpers.

use std::collections::HashSet;
use std::fs;
use std::path::{Path, PathBuf};
use std::process::Command;
use std::time::{SystemTime, UNIX_EPOCH};

const MAX_UI_CMD_CHARS: usize = 28_000;
const BUILTIN_DEFAULT_PRESET_NAME: &str = "DeepPRIME 3 - DNG";
const LAST_USED_PRESET_NAME: &str = "PureRawPresetLastUsed";

/// Metadata for a DxO PureRAW 5 processing preset.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PureRawPreset {
    pub name: String,
    pub smart_object: bool,
    pub export_to_app: bool,
    pub is_default: bool,
}

/// Returns whether headless `--batch-file` PureRAW 5 launching is supported on this OS.
pub const fn batch_supported() -> bool {
    !cfg!(target_os = "macos")
}

/// Returns the platform-specific DxO PureRAW 5 executable or app bundle display name.
pub const fn executable_display_name() -> &'static str {
    if cfg!(target_os = "macos") {
        "DxO PureRAW 5.app"
    } else {
        "PureRAWv5.exe"
    }
}

#[cfg(any(target_os = "macos", test))]
fn is_macos_app_bundle(path: &Path) -> bool {
    path.is_dir() && path.join("Contents").join("Info.plist").is_file()
}

/// Locates DxO PureRAW 5 (`PureRAWv5.exe` on Windows/WSL or `DxO PureRAW 5.app` on macOS)
/// if installed in standard paths.
pub fn find_pureraw5_exe() -> Option<PathBuf> {
    #[cfg(target_os = "macos")]
    {
        let mut candidates: Vec<PathBuf> = vec![PathBuf::from("/Applications/DxO PureRAW 5.app")];
        if let Some(home) = std::env::var_os("HOME").filter(|v| !v.is_empty()) {
            candidates.push(
                PathBuf::from(home)
                    .join("Applications")
                    .join("DxO PureRAW 5.app"),
            );
        }
        candidates.into_iter().find(|p| is_macos_app_bundle(p))
    }

    #[cfg(not(target_os = "macos"))]
    {
        let mut candidates: Vec<PathBuf> = Vec::new();
        if let Some(pf) = std::env::var_os("PROGRAMFILES").filter(|v| !v.is_empty()) {
            candidates.push(
                PathBuf::from(pf)
                    .join("DxO")
                    .join("DxO PureRAW 5")
                    .join("PureRAWv5.exe"),
            );
        }
        if let Some(pf64) = std::env::var_os("ProgramW6432").filter(|v| !v.is_empty()) {
            candidates.push(
                PathBuf::from(pf64)
                    .join("DxO")
                    .join("DxO PureRAW 5")
                    .join("PureRAWv5.exe"),
            );
        }
        candidates.push(PathBuf::from(
            r"C:\Program Files\DxO\DxO PureRAW 5\PureRAWv5.exe",
        ));
        candidates.push(PathBuf::from(
            "/mnt/c/Program Files/DxO/DxO PureRAW 5/PureRAWv5.exe",
        ));

        candidates.into_iter().find(|p| p.is_file())
    }
}

/// Parses a DxO `ProcessingPresets.json` array into [`PureRawPreset`] entries.
///
/// Uses a minimal hand-rolled JSON scanner and never panics on malformed input.
pub fn parse_processing_presets_json(json_text: &str) -> Vec<PureRawPreset> {
    let mut scanner = JsonScanner::new(json_text);
    let mut presets = Vec::new();

    if scanner.expect_byte(b'[').is_none() {
        return presets;
    }
    scanner.skip_ws();
    if scanner.peek_byte() == Some(b']') {
        return presets;
    }

    loop {
        scanner.skip_ws();
        match scanner.peek_byte() {
            Some(b'{') => {
                if let Some(preset) = parse_preset_object(&mut scanner) {
                    if let Some(p) = preset {
                        presets.push(p);
                    }
                } else {
                    break;
                }
            }
            Some(_) => {
                if scanner.skip_value(0).is_none() {
                    break;
                }
            }
            None => break,
        }

        scanner.skip_ws();
        match scanner.next_byte() {
            Some(b',') => continue,
            Some(b']') | None => break,
            Some(_) => break,
        }
    }

    presets
}

fn parse_preset_object(scanner: &mut JsonScanner<'_>) -> Option<Option<PureRawPreset>> {
    scanner.expect_byte(b'{')?;
    scanner.skip_ws();
    if scanner.peek_byte() == Some(b'}') {
        scanner.pos += 1;
        return Some(None);
    }

    let mut name: Option<String> = None;
    let mut smart_object = false;
    let mut export_to_app = false;
    let mut is_default = false;

    loop {
        let key = scanner.parse_string()?;
        scanner.expect_byte(b':')?;
        scanner.skip_ws();

        match key.as_str() {
            "name" => {
                if scanner.peek_byte() == Some(b'"') {
                    name = Some(scanner.parse_string()?);
                } else {
                    scanner.skip_value(0)?;
                }
            }
            "SmartObjectFormat" => {
                if let Some(b) = scanner.try_parse_bool() {
                    smart_object = b;
                } else {
                    scanner.skip_value(0)?;
                }
            }
            "ExportToApplicationActivatedValue" => {
                if let Some(b) = scanner.try_parse_bool() {
                    export_to_app = b;
                } else {
                    scanner.skip_value(0)?;
                }
            }
            "isDefault" => {
                if let Some(b) = scanner.try_parse_bool() {
                    is_default = b;
                } else {
                    scanner.skip_value(0)?;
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

    let Some(name) = name.filter(|n| !n.is_empty()) else {
        return Some(None);
    };

    Some(Some(PureRawPreset {
        name,
        smart_object,
        export_to_app,
        is_default,
    }))
}

/// Discovers available DxO PureRAW 5 presets from user and system locations.
///
/// Deduplicates by name preserving order, ensures `"DeepPRIME 3 - DNG"` is
/// available if no preset files are found, and appends `"PureRawPresetLastUsed"`
/// if not already present.
pub fn discover_pureraw5_presets() -> Vec<PureRawPreset> {
    let mut candidates: Vec<PathBuf> = Vec::new();
    if let Some(local_app_data) = std::env::var_os("LOCALAPPDATA").filter(|v| !v.is_empty()) {
        candidates.push(
            PathBuf::from(local_app_data)
                .join("DxO_Labs")
                .join("DxO PureRAW 5")
                .join("ProcessingPresets.json"),
        );
    }
    if let Some(pf) = std::env::var_os("PROGRAMFILES").filter(|v| !v.is_empty()) {
        candidates.push(
            PathBuf::from(pf)
                .join("DxO")
                .join("DxO PureRAW 5")
                .join("ProcessingPresets.json"),
        );
    }
    candidates.push(PathBuf::from(
        r"C:\Program Files\DxO\DxO PureRAW 5\ProcessingPresets.json",
    ));
    candidates.push(PathBuf::from(
        "/mnt/c/Program Files/DxO/DxO PureRAW 5/ProcessingPresets.json",
    ));

    let mut presets: Vec<PureRawPreset> = Vec::new();
    let mut seen_names: HashSet<String> = HashSet::new();
    let mut found_any_file = false;

    for path in candidates {
        if let Ok(text) = fs::read_to_string(&path) {
            found_any_file = true;
            for preset in parse_processing_presets_json(&text) {
                if seen_names.insert(preset.name.clone()) {
                    presets.push(preset);
                }
            }
        }
    }

    if !found_any_file || presets.is_empty() {
        if seen_names.insert(BUILTIN_DEFAULT_PRESET_NAME.to_string()) {
            presets.push(PureRawPreset {
                name: BUILTIN_DEFAULT_PRESET_NAME.to_string(),
                smart_object: false,
                export_to_app: false,
                is_default: true,
            });
        }
    }

    if seen_names.insert(LAST_USED_PRESET_NAME.to_string()) {
        presets.push(PureRawPreset {
            name: LAST_USED_PRESET_NAME.to_string(),
            smart_object: false,
            export_to_app: false,
            is_default: false,
        });
    }

    presets
}

/// Chooses the default batch preset index from `presets`.
///
/// Prefers `"DeepPRIME 3 - DNG"`, then the first preset with
/// `!smart_object && !export_to_app`, otherwise `0`.
pub fn preferred_batch_preset_index(presets: &[PureRawPreset]) -> usize {
    if let Some(idx) = presets
        .iter()
        .position(|p| p.name == BUILTIN_DEFAULT_PRESET_NAME)
    {
        return idx;
    }
    if let Some(idx) = presets
        .iter()
        .position(|p| !p.smart_object && !p.export_to_app)
    {
        return idx;
    }
    0
}

/// Writes `paths` as UTF-8 (no BOM), one path per line, to a temporary batch file.
pub fn write_batch_file(paths: &[PathBuf]) -> Result<PathBuf, String> {
    if paths.is_empty() {
        return Err("Cannot write PureRAW batch file for an empty path list".to_string());
    }

    #[cfg(windows)]
    const LINE_ENDING: &str = "\r\n";
    #[cfg(not(windows))]
    const LINE_ENDING: &str = "\n";

    let timestamp_ms = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_millis())
        .unwrap_or(0);
    let batch_path = std::env::temp_dir().join(format!("rawpicker_pureraw_{timestamp_ms}.txt"));

    let mut content = String::new();
    for path in paths {
        content.push_str(&path.to_string_lossy());
        content.push_str(LINE_ENDING);
    }

    fs::write(&batch_path, content.as_bytes()).map_err(|e| {
        format!(
            "Failed to write PureRAW batch file {}: {e}",
            batch_path.display()
        )
    })?;
    Ok(batch_path)
}

/// Spawns DxO PureRAW 5 in headless `--batch-file` mode for `paths`.
#[cfg(target_os = "macos")]
pub fn launch_pureraw_batch(
    _exe: &Path,
    _preset: &PureRawPreset,
    _paths: &[PathBuf],
) -> Result<PathBuf, String> {
    Err("Headless PureRAW 5 batch mode is not supported on macOS yet; use 'Open in PureRAW UI' instead".to_string())
}

/// Spawns DxO PureRAW 5 in headless `--batch-file` mode for `paths`.
#[cfg(not(target_os = "macos"))]
pub fn launch_pureraw_batch(
    exe: &Path,
    preset: &PureRawPreset,
    paths: &[PathBuf],
) -> Result<PathBuf, String> {
    if paths.is_empty() {
        return Err("No image paths provided for PureRAW batch launch".to_string());
    }
    if preset.smart_object && paths.len() > 1 {
        return Err(
            "Smart Object preset only supports single-image processing in PureRAW 5".to_string(),
        );
    }

    let batch_path = write_batch_file(paths)?;
    Command::new(exe)
        .arg(format!("--preset-name={}", preset.name))
        .arg(format!("--batch-file={}", batch_path.display()))
        .spawn()
        .map_err(|e| format!("Failed to launch PureRAW 5 ({}): {e}", exe.display()))?;

    Ok(batch_path)
}

fn chunk_ui_paths<'a>(
    exe: &Path,
    paths: &'a [PathBuf],
    max_cmd_chars: usize,
) -> Vec<Vec<&'a Path>> {
    if paths.is_empty() {
        return Vec::new();
    }

    let base_chars = exe.as_os_str().to_string_lossy().chars().count() + 3;
    let mut chunks: Vec<Vec<&'a Path>> = Vec::new();
    let mut current: Vec<&'a Path> = Vec::new();
    let mut current_chars = base_chars;

    for path in paths {
        let arg_chars = path.as_os_str().to_string_lossy().chars().count() + 3;
        if !current.is_empty() && current_chars.saturating_add(arg_chars) >= max_cmd_chars {
            chunks.push(current);
            current = Vec::new();
            current_chars = base_chars;
        }
        current.push(path.as_path());
        current_chars = current_chars.saturating_add(arg_chars);
    }

    if !current.is_empty() {
        chunks.push(current);
    }
    chunks
}

/// Spawns DxO PureRAW 5 GUI with `paths`, chunked to stay under command-line limits.
pub fn launch_pureraw_ui(exe: &Path, paths: &[PathBuf]) -> Result<usize, String> {
    let chunks = chunk_ui_paths(exe, paths, MAX_UI_CMD_CHARS);
    let count = chunks.len();
    for chunk in chunks {
        #[cfg(target_os = "macos")]
        let mut cmd = {
            let mut c = Command::new("/usr/bin/open");
            c.arg("-a").arg(exe).args(chunk);
            c
        };
        #[cfg(not(target_os = "macos"))]
        let mut cmd = {
            let mut c = Command::new(exe);
            c.args(chunk);
            c
        };
        cmd.spawn()
            .map_err(|e| format!("Failed to launch PureRAW 5 UI ({}): {e}", exe.display()))?;
    }
    Ok(count)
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

    fn try_parse_bool(&mut self) -> Option<bool> {
        self.skip_ws();
        if self.rest().starts_with("true") {
            self.pos += 4;
            Some(true)
        } else if self.rest().starts_with("false") {
            self.pos += 5;
            Some(false)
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
            b'n' => {
                if self.rest().starts_with("null") {
                    self.pos += 4;
                    Some(())
                } else {
                    None
                }
            }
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

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn test_parse_processing_presets_json_and_preferred_index() {
        let sample = r#"[
          {
            "name": "strong",
            "SmartObjectFormat": false,
            "ExportToApplicationActivatedValue": true,
            "isDefault": false,
            "nested": { "name": "should_not_override", "SmartObjectFormat": true }
          },
          {
            "name": "DeepPRIME 3 - DNG",
            "SmartObjectFormat": false,
            "ExportToApplicationActivatedValue": false,
            "isDefault": true
          },
          {
            "name": "PS \"Smart\" \\ Object",
            "SmartObjectFormat": true,
            "ExportToApplicationActivatedValue": false,
            "isDefault": false
          }
        ]"#;

        let presets = parse_processing_presets_json(sample);
        assert_eq!(
            presets,
            vec![
                PureRawPreset {
                    name: "strong".to_string(),
                    smart_object: false,
                    export_to_app: true,
                    is_default: false,
                },
                PureRawPreset {
                    name: "DeepPRIME 3 - DNG".to_string(),
                    smart_object: false,
                    export_to_app: false,
                    is_default: true,
                },
                PureRawPreset {
                    name: "PS \"Smart\" \\ Object".to_string(),
                    smart_object: true,
                    export_to_app: false,
                    is_default: false,
                },
            ]
        );
        assert_eq!(preferred_batch_preset_index(&presets), 1);

        let no_builtin = vec![
            presets[0].clone(),
            presets[2].clone(),
            PureRawPreset {
                name: "Clean DNG".to_string(),
                smart_object: false,
                export_to_app: false,
                is_default: false,
            },
        ];
        assert_eq!(preferred_batch_preset_index(&no_builtin), 2);

        // Malformed inputs never panic.
        assert!(parse_processing_presets_json("").is_empty());
        assert!(parse_processing_presets_json("not json").is_empty());
    }

    #[test]
    fn test_launch_pureraw_batch_rejects_smart_object_multi_file() {
        let smart_preset = PureRawPreset {
            name: "SmartObj".to_string(),
            smart_object: true,
            export_to_app: false,
            is_default: false,
        };
        let exe = Path::new(executable_display_name());
        let paths = vec![PathBuf::from("a.NEF"), PathBuf::from("b.NEF")];
        let err = launch_pureraw_batch(exe, &smart_preset, &paths).unwrap_err();
        if batch_supported() {
            assert!(err.contains("Smart Object"));
        } else {
            assert!(err.contains("not supported on macOS"));
        }

        let empty_err = launch_pureraw_batch(exe, &smart_preset, &[]).unwrap_err();
        assert!(!empty_err.is_empty());
    }

    #[test]
    fn test_platform_batch_supported_and_display_name() {
        if cfg!(target_os = "macos") {
            assert!(!batch_supported());
            assert_eq!(executable_display_name(), "DxO PureRAW 5.app");
        } else {
            assert!(batch_supported());
            assert_eq!(executable_display_name(), "PureRAWv5.exe");
        }
    }

    #[test]
    fn test_macos_app_bundle_detection_helper() {
        let unique = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .map(|d| d.as_nanos())
            .unwrap_or(0);
        let root = std::env::temp_dir().join(format!("rawpicker_pureraw_bundle_{unique}"));
        let app = root.join("DxO PureRAW 5.app");
        let contents = app.join("Contents");
        fs::create_dir_all(&contents).unwrap();

        assert!(!is_macos_app_bundle(&app));

        let plist = contents.join("Info.plist");
        fs::write(&plist, b"<plist/>").unwrap();
        assert!(is_macos_app_bundle(&app));
        assert!(!is_macos_app_bundle(&plist));

        let _ = fs::remove_dir_all(&root);
    }

    #[test]
    fn test_ui_command_line_chunking_under_28000_chars() {
        let exe = Path::new(r"C:\Program Files\DxO\DxO PureRAW 5\PureRAWv5.exe");
        let paths: Vec<PathBuf> = (0..400)
            .map(|i| {
                PathBuf::from(format!(
                    r"D:\Photos\2026_Wildlife_Trip\Camera_Z9_Session_Alpha\Subfolder_Long_Name\DSC_{i:04}_very_long_filename_padding.NEF"
                ))
            })
            .collect();

        let chunks = chunk_ui_paths(exe, &paths, MAX_UI_CMD_CHARS);
        assert!(chunks.len() > 1);
        let total: usize = chunks.iter().map(|c| c.len()).sum();
        assert_eq!(total, paths.len());

        let exe_chars = exe.as_os_str().to_string_lossy().chars().count() + 3;
        for chunk in chunks {
            let cmd_chars: usize = exe_chars
                + chunk
                    .iter()
                    .map(|p| p.as_os_str().to_string_lossy().chars().count() + 3)
                    .sum::<usize>();
            assert!(cmd_chars < MAX_UI_CMD_CHARS);
        }
    }
}
