//! Parser and discovery helpers for `.cube` 3D LUTs (NX Studio calibrated Picture Controls).

use std::fs;
use std::path::{Path, PathBuf};
use std::sync::OnceLock;

#[derive(Debug, Clone, PartialEq)]
pub struct CubeLut {
    pub title: String,
    pub size: u32,
    pub shaper_gamma: f32,
    /// `size * size * size * 4` floats (`[r, g, b, 0.0]` per entry, 16-byte aligned for WGSL),
    /// ordered with R fastest, then G, then B: `idx = (b * size + g) * size + r`.
    pub data_rgba: Vec<f32>,
}

const DEFAULT_SHAPER_GAMMA: f32 = 2.2;
const MIN_LUT_SIZE: u32 = 2;
const MAX_LUT_SIZE: u32 = 65;

fn parse_shaper_gamma_comment(comment: &str) -> Result<Option<f32>, String> {
    let marker = "shaper_gamma=";
    let Some(pos) = comment.find(marker) else {
        return Ok(None);
    };
    let rest = &comment[pos + marker.len()..];
    let token: String = rest
        .chars()
        .take_while(|c| !c.is_whitespace() && *c != ',' && *c != ')' && *c != ';')
        .collect();
    if token.is_empty() {
        return Err("Missing value after shaper_gamma= in .cube comment".to_string());
    }
    let val: f32 = token
        .parse()
        .map_err(|_| format!("Invalid shaper_gamma value '{token}' in .cube comment"))?;
    if !val.is_finite() || val <= 0.0 {
        return Err(format!(
            "shaper_gamma must be finite and positive, got {val}"
        ));
    }
    Ok(Some(val))
}

fn parse_domain_triplet(keyword: &str, rest: &str, line_num: usize) -> Result<(), String> {
    let parts: Vec<&str> = rest.split_whitespace().collect();
    if parts.len() != 3 {
        return Err(format!(
            "Line {line_num}: {keyword} expected 3 values, found {}",
            parts.len()
        ));
    }
    for (idx, part) in parts.iter().enumerate() {
        let v: f32 = part
            .parse()
            .map_err(|_| format!("Line {line_num}: invalid {keyword} float[{idx}] '{part}'"))?;
        if !v.is_finite() {
            return Err(format!(
                "Line {line_num}: non-finite {keyword} value '{part}'"
            ));
        }
    }
    Ok(())
}

pub fn parse_cube(text: &str) -> Result<CubeLut, String> {
    let clean = text.strip_prefix('\u{feff}').unwrap_or(text);

    let mut title = String::new();
    let mut lut_size: Option<u32> = None;
    let mut shaper_gamma = DEFAULT_SHAPER_GAMMA;
    let mut data_rgba: Vec<f32> = Vec::new();
    let mut entry_count: usize = 0;

    for (line_idx, raw_line) in clean.lines().enumerate() {
        let line_num = line_idx + 1;
        let trimmed = raw_line.trim();
        if trimmed.is_empty() {
            continue;
        }
        if trimmed.starts_with('#') {
            if let Some(gamma) = parse_shaper_gamma_comment(trimmed)? {
                shaper_gamma = gamma;
            }
            continue;
        }

        let mut split = trimmed.splitn(2, char::is_whitespace);
        let keyword = split.next().unwrap_or("");
        let rest = split.next().unwrap_or("").trim();

        if keyword.eq_ignore_ascii_case("TITLE") {
            let unquoted = if rest.len() >= 2 && rest.starts_with('"') && rest.ends_with('"') {
                &rest[1..rest.len() - 1]
            } else {
                rest
            };
            title = unquoted.trim().to_string();
            continue;
        }

        if keyword.eq_ignore_ascii_case("LUT_3D_SIZE") {
            if lut_size.is_some() {
                return Err(format!("Line {line_num}: duplicate LUT_3D_SIZE"));
            }
            let n_str = rest.split_whitespace().next().unwrap_or("");
            if n_str.is_empty() || rest.split_whitespace().count() != 1 {
                return Err(format!(
                    "Line {line_num}: LUT_3D_SIZE expected a single integer, got '{rest}'"
                ));
            }
            let n: u32 = n_str
                .parse()
                .map_err(|_| format!("Line {line_num}: invalid LUT_3D_SIZE '{n_str}'"))?;
            if !(MIN_LUT_SIZE..=MAX_LUT_SIZE).contains(&n) {
                return Err(format!(
                    "Line {line_num}: LUT_3D_SIZE {n} out of supported range [{MIN_LUT_SIZE}, {MAX_LUT_SIZE}]"
                ));
            }
            let total = (n as usize) * (n as usize) * (n as usize);
            data_rgba.reserve(total * 4);
            lut_size = Some(n);
            continue;
        }

        if keyword.eq_ignore_ascii_case("LUT_1D_SIZE") {
            return Err(format!(
                "Line {line_num}: 1D LUTs (LUT_1D_SIZE) are not supported"
            ));
        }

        if keyword.eq_ignore_ascii_case("DOMAIN_MIN") {
            parse_domain_triplet("DOMAIN_MIN", rest, line_num)?;
            continue;
        }

        if keyword.eq_ignore_ascii_case("DOMAIN_MAX") {
            parse_domain_triplet("DOMAIN_MAX", rest, line_num)?;
            continue;
        }

        let parts: Vec<&str> = trimmed.split_whitespace().collect();
        if parts.len() != 3 {
            return Err(format!(
                "Line {line_num}: expected 3 RGB floats, found {} in '{trimmed}'",
                parts.len()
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
                "Line {line_num}: non-finite RGB entry ({}, {}, {})",
                parts[0], parts[1], parts[2]
            ));
        }

        data_rgba.push(r);
        data_rgba.push(g);
        data_rgba.push(b);
        data_rgba.push(0.0);
        entry_count += 1;
    }

    let size = lut_size.ok_or_else(|| "Missing LUT_3D_SIZE in .cube file".to_string())?;
    let expected = (size as usize) * (size as usize) * (size as usize);
    if entry_count != expected {
        return Err(format!(
            "Expected {expected} RGB entries for LUT_3D_SIZE {size}, found {entry_count}"
        ));
    }

    Ok(CubeLut {
        title,
        size,
        shaper_gamma,
        data_rgba,
    })
}

pub fn load_cube_file(path: &Path) -> Result<CubeLut, String> {
    let text = fs::read_to_string(path)
        .map_err(|e| format!("Failed to read .cube file '{}': {e}", path.display()))?;
    let mut lut = parse_cube(&text)?;
    if lut.title.is_empty() {
        if let Some(stem) = path.file_stem().and_then(|s| s.to_str()) {
            lut.title = stem.to_string();
        }
    }
    Ok(lut)
}

fn find_file_case_insensitive(dir: &Path, target_name: &str) -> Option<PathBuf> {
    let exact = dir.join(target_name);
    if exact.is_file() {
        return Some(exact);
    }
    let entries = fs::read_dir(dir).ok()?;
    for entry_res in entries {
        let Ok(entry) = entry_res else {
            continue;
        };
        let path = entry.path();
        if !path.is_file() {
            continue;
        }
        if path
            .file_name()
            .and_then(|n| n.to_str())
            .is_some_and(|n| n.eq_ignore_ascii_case(target_name))
        {
            return Some(path);
        }
    }
    None
}

fn candidate_cube_filename(raw: &str) -> Option<String> {
    let trimmed = raw.trim();
    if trimmed.is_empty() {
        return None;
    }
    let bytes = trimmed.as_bytes();
    if bytes.len() >= 5 && bytes[bytes.len() - 5..].eq_ignore_ascii_case(b".cube") {
        Some(trimmed.to_string())
    } else {
        Some(format!("{trimmed}.cube"))
    }
}

fn picture_control_cube_dirs() -> &'static [PathBuf] {
    static DIRS: OnceLock<Vec<PathBuf>> = OnceLock::new();
    DIRS.get_or_init(|| {
        let mut dirs: Vec<PathBuf> = Vec::with_capacity(6);
        if let Ok(exe_path) = std::env::current_exe() {
            if let Some(parent) = exe_path.parent() {
                dirs.push(parent.join("profiles"));
                #[cfg(target_os = "macos")]
                if let Some(contents_dir) = parent.parent() {
                    dirs.push(contents_dir.join("Resources").join("profiles"));
                }
            }
        }
        dirs.push(PathBuf::from("profiles"));
        dirs.push(PathBuf::from(r"E:\rawpicker\profiles"));
        dirs.push(PathBuf::from("/mnt/e/rawpicker/profiles"));
        let dcp_root = crate::dcp::dcp_library_root();
        if !dirs.contains(&dcp_root) {
            dirs.push(dcp_root);
        }
        dirs
    })
}

pub fn find_picture_control_cube(
    picture_control_name: Option<&str>,
    picture_control_base: Option<&str>,
) -> Option<PathBuf> {
    let dirs = picture_control_cube_dirs();

    if let Some(target_name) = picture_control_name.and_then(candidate_cube_filename) {
        for dir in dirs {
            if let Some(found) = find_file_case_insensitive(dir, &target_name) {
                return Some(found);
            }
        }
    }

    if let Some(target_base) = picture_control_base.and_then(candidate_cube_filename) {
        for dir in dirs {
            if let Some(found) = find_file_case_insensitive(dir, &target_base) {
                return Some(found);
            }
        }
    }

    None
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn test_parse_cube_2x2x2_layout_and_shaper() {
        let cube = r#"
TITLE "Nikon Z8 LJY"
# Generated by rawpicker clut_tool (shaper_gamma=2.4, wb_applied_cam_rgb)
LUT_3D_SIZE 2
DOMAIN_MIN 0.0 0.0 0.0
DOMAIN_MAX 1.0 1.0 1.0

0.00 0.01 0.02
1.00 0.01 0.02
0.00 1.00 0.02
1.00 1.00 0.02
0.00 0.01 1.00
1.00 0.01 1.00
0.00 1.00 1.00
1.00 1.00 1.00
"#;
        let lut = parse_cube(cube).unwrap();
        assert_eq!(lut.title, "Nikon Z8 LJY");
        assert_eq!(lut.size, 2);
        assert!((lut.shaper_gamma - 2.4).abs() < 1e-6);
        assert_eq!(lut.data_rgba.len(), 2 * 2 * 2 * 4);

        // idx = (b * size + g) * size + r
        // (r=1, g=0, b=1) -> idx = (1 * 2 + 0) * 2 + 1 = 5
        let idx5 = ((1 * 2 + 0) * 2 + 1) * 4;
        assert_eq!(&lut.data_rgba[idx5..idx5 + 4], &[1.0, 0.01, 1.0, 0.0]);

        // Every 4th float (alpha/padding) must be 0.0
        for entry in lut.data_rgba.chunks_exact(4) {
            assert_eq!(entry[3], 0.0);
        }
    }

    #[test]
    fn test_parse_cube_default_shaper_gamma() {
        let cube = "\
LUT_3D_SIZE 2
0 0 0
1 0 0
0 1 0
1 1 0
0 0 1
1 0 1
0 1 1
1 1 1
";
        let lut = parse_cube(cube).unwrap();
        assert_eq!(lut.shaper_gamma, 2.2);
        assert_eq!(lut.title, "");
    }

    #[test]
    fn test_parse_cube_rejects_invalid_count_and_non_finite() {
        let too_few = "\
LUT_3D_SIZE 2
0 0 0
1 0 0
0 1 0
";
        assert!(parse_cube(too_few).is_err());

        let too_many = "\
LUT_3D_SIZE 2
0 0 0
1 0 0
0 1 0
1 1 0
0 0 1
1 0 1
0 1 1
1 1 1
0.5 0.5 0.5
";
        assert!(parse_cube(too_many).is_err());

        let non_finite = "\
LUT_3D_SIZE 2
0 0 0
NaN 0 0
0 1 0
1 1 0
0 0 1
1 0 1
0 1 1
1 1 1
";
        assert!(parse_cube(non_finite).is_err());

        let bad_size = "\
LUT_3D_SIZE 1
0 0 0
";
        assert!(parse_cube(bad_size).is_err());
    }
}
