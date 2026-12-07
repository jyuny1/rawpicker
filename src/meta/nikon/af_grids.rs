//! Nikon phase-detect AF point grids and model mapping.

use crate::meta::model::NormRect;

/// Supported discrete Nikon AF point grids.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum AfGridId {
    /// 51-point Multi-CAM 3500DX coverage (e.g. D300, D300S).
    Nikon51Dx,
    /// 51-point Multi-CAM 3500FX coverage (e.g. D3, D3S, D3X, D700).
    Nikon51Fx,
    /// 153-point Multi-CAM 20K FX coverage (e.g. D850, D5, D6).
    Nikon153Fx,
    /// 153-point Multi-CAM 20K DX coverage (e.g. D500).
    Nikon153Dx,
}

/// Maps an EXIF `Model` string (trimmed, ASCII case-insensitive, exact match) to an [`AfGridId`].
///
/// Exact matching avoids false positives such as `"NIKON D3000"` or `"NIKON D3100"`.
pub fn grid_for_model(model: &str) -> Option<AfGridId> {
    let trimmed = model.trim();
    if trimmed.eq_ignore_ascii_case("NIKON D300")
        || trimmed.eq_ignore_ascii_case("NIKON D300S")
        || trimmed.eq_ignore_ascii_case("NIKON D7100")
        || trimmed.eq_ignore_ascii_case("NIKON D7200")
        || trimmed.eq_ignore_ascii_case("NIKON D7500")
    {
        Some(AfGridId::Nikon51Dx)
    } else if trimmed.eq_ignore_ascii_case("NIKON D3")
        || trimmed.eq_ignore_ascii_case("NIKON D3S")
        || trimmed.eq_ignore_ascii_case("NIKON D3X")
        || trimmed.eq_ignore_ascii_case("NIKON D4")
        || trimmed.eq_ignore_ascii_case("NIKON D4S")
        || trimmed.eq_ignore_ascii_case("NIKON D700")
        || trimmed.eq_ignore_ascii_case("NIKON D750")
        || trimmed.eq_ignore_ascii_case("NIKON D780")
        || trimmed.eq_ignore_ascii_case("NIKON D800")
        || trimmed.eq_ignore_ascii_case("NIKON D800E")
        || trimmed.eq_ignore_ascii_case("NIKON D810")
        || trimmed.eq_ignore_ascii_case("NIKON D810A")
    {
        Some(AfGridId::Nikon51Fx)
    } else if trimmed.eq_ignore_ascii_case("NIKON D850")
        || trimmed.eq_ignore_ascii_case("NIKON D5")
        || trimmed.eq_ignore_ascii_case("NIKON D6")
    {
        Some(AfGridId::Nikon153Fx)
    } else if trimmed.eq_ignore_ascii_case("NIKON D500") {
        Some(AfGridId::Nikon153Dx)
    } else {
        None
    }
}

/// Maps a 1-based Nikon 51-point AF point index (`%afPoints51` in ExifTool `Nikon.pm`) to its label.
pub fn point51_label(n: u8) -> Option<&'static str> {
    match n {
        1 => Some("C6"),
        2 => Some("B6"),
        3 => Some("A5"),
        4 => Some("D6"),
        5 => Some("E5"),
        6 => Some("C7"),
        7 => Some("B7"),
        8 => Some("A6"),
        9 => Some("D7"),
        10 => Some("E6"),
        11 => Some("C5"),
        12 => Some("B5"),
        13 => Some("A4"),
        14 => Some("D5"),
        15 => Some("E4"),
        16 => Some("C8"),
        17 => Some("B8"),
        18 => Some("A7"),
        19 => Some("D8"),
        20 => Some("E7"),
        21 => Some("C9"),
        22 => Some("B9"),
        23 => Some("A8"),
        24 => Some("D9"),
        25 => Some("E8"),
        26 => Some("C10"),
        27 => Some("B10"),
        28 => Some("A9"),
        29 => Some("D10"),
        30 => Some("E9"),
        31 => Some("C11"),
        32 => Some("B11"),
        33 => Some("D11"),
        34 => Some("C4"),
        35 => Some("B4"),
        36 => Some("A3"),
        37 => Some("D4"),
        38 => Some("E3"),
        39 => Some("C3"),
        40 => Some("B3"),
        41 => Some("A2"),
        42 => Some("D3"),
        43 => Some("E2"),
        44 => Some("C2"),
        45 => Some("B2"),
        46 => Some("A1"),
        47 => Some("D2"),
        48 => Some("E1"),
        49 => Some("C1"),
        50 => Some("B1"),
        51 => Some("D1"),
        _ => None,
    }
}

// APPROXIMATE — calibrate against real files.
// 51-point grid geometry in normalized pre-orientation camera output coordinates.
const DX_X0: f32 = 0.22;
const DX_DX: f32 = 0.056;
const DX_ROW_Y: [f32; 5] = [0.32, 0.41, 0.50, 0.59, 0.68];
const DX_PT_W: f32 = 0.025;
const DX_PT_H: f32 = 0.045;

const FX_X0: f32 = 0.33;
const FX_DX: f32 = 0.034;
const FX_ROW_Y: [f32; 5] = [0.38, 0.44, 0.50, 0.56, 0.62];
const FX_PT_W: f32 = 0.016;
const FX_PT_H: f32 = 0.028;

/// Computes the approximate normalized rectangle for a 51-point AF label (e.g. `"C6"`, `"A1"`).
///
/// Rows `B`, `C`, `D` have 11 points (`1..=11`); rows `A` and `E` have 9 points (`1..=9`) offset
/// by one column so `A1`/`E1` align with column 2.
pub fn point51_rect(grid: AfGridId, label: &str) -> Option<NormRect> {
    let mut bytes = label.as_bytes().iter();
    let row_byte = *bytes.next()?;
    let col_str = label.get(1..)?;
    let k: usize = col_str.parse().ok()?;

    let (row_idx, max_k, col_offset) = match row_byte {
        b'A' => (0usize, 9usize, 1usize),
        b'B' => (1usize, 11usize, 0usize),
        b'C' => (2usize, 11usize, 0usize),
        b'D' => (3usize, 11usize, 0usize),
        b'E' => (4usize, 9usize, 1usize),
        _ => return None,
    };

    if k == 0 || k > max_k {
        return None;
    }
    let c = k + col_offset; // 1..=11

    let (x0, dx, row_ys, w, h) = match grid {
        AfGridId::Nikon51Dx => (DX_X0, DX_DX, &DX_ROW_Y, DX_PT_W, DX_PT_H),
        AfGridId::Nikon51Fx => (FX_X0, FX_DX, &FX_ROW_Y, FX_PT_W, FX_PT_H),
        AfGridId::Nikon153Fx | AfGridId::Nikon153Dx => return None,
    };

    let cx = x0 + (c - 1) as f32 * dx;
    let cy = row_ys[row_idx];
    Some(NormRect::from_center_size(cx, cy, w, h))
}

/// Maps a 1-based Nikon 153-point Multi-CAM 20K AF point index (`%afPoints153` in ExifTool
/// `Nikon.pm`) to its label (`"A1"..="I17"`, with `1 => "E9"` at center).
pub fn point153_label(n: u8) -> Option<String> {
    if n == 0 || n > 153 {
        return None;
    }
    const ROWS: [char; 9] = ['E', 'D', 'C', 'B', 'A', 'F', 'G', 'H', 'I'];
    const COLS: [u8; 17] = [9, 10, 11, 8, 7, 12, 13, 14, 15, 16, 17, 6, 5, 4, 3, 2, 1];
    let idx = usize::from(n - 1);
    let row = ROWS[idx % 9];
    let col = COLS[idx / 9];
    Some(format!("{row}{col}"))
}

// APPROXIMATE — Multi-CAM 20K 153-point (9 rows A..I x 17 cols 1..17) coverage.
const FX153_X0: f32 = 0.19;
const FX153_DX: f32 = 0.03875;
const FX153_Y0: f32 = 0.26;
const FX153_DY: f32 = 0.06;
const FX153_PT_W: f32 = 0.022;
const FX153_PT_H: f32 = 0.036;

const DX153_X0: f32 = 0.03;
const DX153_DX: f32 = 0.05875;
const DX153_Y0: f32 = 0.14;
const DX153_DY: f32 = 0.09;
const DX153_PT_W: f32 = 0.033;
const DX153_PT_H: f32 = 0.054;

/// Computes the approximate normalized rectangle for a 153-point AF label (e.g. `"E9"`, `"A1"`).
pub fn point153_rect(grid: AfGridId, label: &str) -> Option<NormRect> {
    let row_byte = *label.as_bytes().first()?;
    if !(b'A'..=b'I').contains(&row_byte) {
        return None;
    }
    let row_idx = usize::from(row_byte - b'A');
    let col: usize = label.get(1..)?.parse().ok()?;
    if col == 0 || col > 17 {
        return None;
    }
    let (x0, dx, y0, dy, w, h) = match grid {
        AfGridId::Nikon153Fx => (FX153_X0, FX153_DX, FX153_Y0, FX153_DY, FX153_PT_W, FX153_PT_H),
        AfGridId::Nikon153Dx => (DX153_X0, DX153_DX, DX153_Y0, DX153_DY, DX153_PT_W, DX153_PT_H),
        AfGridId::Nikon51Dx | AfGridId::Nikon51Fx => return None,
    };
    let cx = x0 + (col - 1) as f32 * dx;
    let cy = y0 + row_idx as f32 * dy;
    Some(NormRect::from_center_size(cx, cy, w, h))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn test_point51_label_mapping() {
        assert_eq!(point51_label(1), Some("C6"));
        assert_eq!(point51_label(31), Some("C11"));
        assert_eq!(point51_label(46), Some("A1"));
        assert_eq!(point51_label(48), Some("E1"));
        assert_eq!(point51_label(51), Some("D1"));
        assert_eq!(point51_label(0), None);
        assert_eq!(point51_label(52), None);
    }

    #[test]
    fn test_grid_for_model() {
        assert_eq!(grid_for_model("NIKON D300S"), Some(AfGridId::Nikon51Dx));
        assert_eq!(grid_for_model("  nikon d300  "), Some(AfGridId::Nikon51Dx));
        assert_eq!(grid_for_model("NIKON D3"), Some(AfGridId::Nikon51Fx));
        assert_eq!(grid_for_model("NIKON D3S"), Some(AfGridId::Nikon51Fx));
        assert_eq!(grid_for_model("NIKON D3X"), Some(AfGridId::Nikon51Fx));
        assert_eq!(grid_for_model("NIKON D700"), Some(AfGridId::Nikon51Fx));
        assert_eq!(grid_for_model("NIKON D3000"), None);
        assert_eq!(grid_for_model("NIKON D3100"), None);
        assert_eq!(grid_for_model("NIKON Z 8"), None);
    }

    #[test]
    fn test_point51_rect_geometry() {
        for grid in [AfGridId::Nikon51Dx, AfGridId::Nikon51Fx] {
            let c6 = point51_rect(grid, "C6").expect("C6 rect");
            let (cx, cy) = c6.center();
            assert!((cx - 0.50).abs() < 1e-5, "C6 cx={cx}");
            assert!((cy - 0.50).abs() < 1e-5, "C6 cy={cy}");

            let a1 = point51_rect(grid, "A1").expect("A1 rect");
            let b2 = point51_rect(grid, "B2").expect("B2 rect");
            let e1 = point51_rect(grid, "E1").expect("E1 rect");
            assert!((a1.center().0 - b2.center().0).abs() < 1e-6);
            assert!((e1.center().0 - b2.center().0).abs() < 1e-6);
        }

        assert_eq!(point51_rect(AfGridId::Nikon51Dx, "A10"), None);
        assert_eq!(point51_rect(AfGridId::Nikon51Dx, "B12"), None);
        assert_eq!(point51_rect(AfGridId::Nikon51Dx, "F1"), None);
    }

    #[test]
    fn test_point153_label_and_rect_geometry() {
        assert_eq!(grid_for_model("NIKON D850"), Some(AfGridId::Nikon153Fx));
        assert_eq!(grid_for_model("NIKON D500"), Some(AfGridId::Nikon153Dx));
        assert_eq!(point153_label(1).as_deref(), Some("E9"));
        assert_eq!(point153_label(153).as_deref(), Some("I1"));
        assert_eq!(point153_label(0), None);
        assert_eq!(point153_label(154), None);

        for grid in [AfGridId::Nikon153Fx, AfGridId::Nikon153Dx] {
            let e9 = point153_rect(grid, "E9").expect("E9 rect");
            let (cx, cy) = e9.center();
            assert!((cx - 0.50).abs() < 1e-5, "E9 cx={cx}");
            assert!((cy - 0.50).abs() < 1e-5, "E9 cy={cy}");
        }
        assert_eq!(point153_rect(AfGridId::Nikon153Fx, "J1"), None);
        assert_eq!(point153_rect(AfGridId::Nikon153Fx, "A18"), None);
    }
}
