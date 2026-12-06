use std::env;
use std::fs::{self, File};
use std::io::{BufWriter, Write};
use std::path::{Path, PathBuf};
use std::process;

use rawler::cfa::CFA;
use rawler::decoders::RawDecodeParams;
use rawler::rawsource::RawSource;

use rawpicker::nef_writer::{inspect_nef_raw_spec, replace_nef_raw_pixels};

const LUT_SIZE: usize = 33;
const TOTAL_PATCHES: usize = LUT_SIZE * LUT_SIZE * LUT_SIZE;
const GRID_COLS: usize = 220;
const GRID_ROWS: usize = 164;
const PATCH_SIZE: usize = 24;
const CHART_WIDTH: usize = GRID_COLS * PATCH_SIZE; // 5280
const CHART_HEIGHT: usize = GRID_ROWS * PATCH_SIZE; // 3936
const SHAPER_GAMMA: f64 = 2.2;

const SAMPLE_OFFSET: usize = 8;
const SAMPLE_SIZE: usize = 8;

const _: () = assert!(GRID_COLS * GRID_ROWS >= TOTAL_PATCHES);
const _: () = assert!(SAMPLE_OFFSET + SAMPLE_SIZE <= PATCH_SIZE);

#[derive(Debug, Clone, Copy)]
struct BayerLayout {
    r_pos: (usize, usize),
    g1_pos: (usize, usize),
    g2_pos: (usize, usize),
    b_pos: (usize, usize),
}

fn detect_bayer_layout(cfa: &CFA) -> Result<BayerLayout, String> {
    if cfa.width != 2 || cfa.height != 2 {
        return Err(format!(
            "Unsupported CFA dimensions {}x{} (expected 2x2 Bayer)",
            cfa.width, cfa.height
        ));
    }

    let mut r_pos = None;
    let mut b_pos = None;
    let mut g_positions = Vec::with_capacity(2);

    for dy in 0..2 {
        for dx in 0..2 {
            match cfa.color_at(dy, dx) {
                0 => r_pos = Some((dy, dx)),
                1 => g_positions.push((dy, dx)),
                2 => b_pos = Some((dy, dx)),
                other => {
                    return Err(format!(
                        "Unsupported CFA color index {other} at ({dy},{dx}) in pattern '{cfa}'"
                    ));
                }
            }
        }
    }

    let r_pos = r_pos.ok_or_else(|| format!("CFA '{cfa}' is missing Red channel"))?;
    let b_pos = b_pos.ok_or_else(|| format!("CFA '{cfa}' is missing Blue channel"))?;
    if g_positions.len() != 2 {
        return Err(format!(
            "CFA '{cfa}' expected 2 Green pixels per 2x2 cell, found {}",
            g_positions.len()
        ));
    }

    Ok(BayerLayout {
        r_pos,
        g1_pos: g_positions[0],
        g2_pos: g_positions[1],
        b_pos,
    })
}

fn paths_refer_to_same_file(src_path: &Path, out_path: &Path) -> bool {
    if src_path == out_path {
        return true;
    }
    let Ok(src_canon) = fs::canonicalize(src_path) else {
        return false;
    };
    if let Ok(out_canon) = fs::canonicalize(out_path) {
        return src_canon == out_canon;
    }
    if let Some(file_name) = out_path.file_name() {
        let out_parent = match out_path.parent() {
            Some(p) if !p.as_os_str().is_empty() => p,
            _ => Path::new("."),
        };
        if let Ok(parent_canon) = fs::canonicalize(out_parent) {
            if parent_canon.join(file_name) == src_canon {
                return true;
            }
        }
    }
    false
}

// ─── Subcommand: generate ────────────────────────────────────────────────────

fn run_generate(template_path: &Path, out_path: &Path) -> Result<(), String> {
    if paths_refer_to_same_file(template_path, out_path) {
        return Err("Refusing to overwrite template NEF: --out matches --template".to_string());
    }

    let template_bytes = fs::read(template_path)
        .map_err(|e| format!("Failed to read '{}': {e}", template_path.display()))?;

    let spec = inspect_nef_raw_spec(&template_bytes)?;

    let rawfile = RawSource::new_from_slice(&template_bytes);
    let decoder =
        rawler::get_decoder(&rawfile).map_err(|e| format!("RAW decoder init failed: {e}"))?;
    let raw = decoder
        .raw_image(&rawfile, &RawDecodeParams::default(), false)
        .map_err(|e| format!("RAW metadata decode failed: {e}"))?;

    if raw.width != spec.width || raw.height != spec.height {
        return Err(format!(
            "RAW dimension mismatch: rawler reported {}x{}, NEF SubIFD has {}x{}",
            raw.width, raw.height, spec.width, spec.height
        ));
    }

    let layout = detect_bayer_layout(&raw.camera.cfa)?;

    let black_bayer = if raw.blacklevel.levels.is_empty() {
        [0.0f32; 4]
    } else {
        raw.blacklevel.as_bayer_array()
    };
    let black_r = black_bayer[layout.r_pos.0 * 2 + layout.r_pos.1] as f64;
    let black_g1 = black_bayer[layout.g1_pos.0 * 2 + layout.g1_pos.1] as f64;
    let black_g2 = black_bayer[layout.g2_pos.0 * 2 + layout.g2_pos.1] as f64;
    let black_b = black_bayer[layout.b_pos.0 * 2 + layout.b_pos.1] as f64;
    let black_g = 0.5 * (black_g1 + black_g2);

    if raw.whitelevel.0.is_empty() {
        return Err("RAW metadata missing whitelevel".to_string());
    }
    let white_bayer = raw.whitelevel.as_bayer_array();
    let mut white = f64::INFINITY;
    for &w in &white_bayer {
        let wf = w as f64;
        if !wf.is_finite() || wf <= 0.0 {
            return Err(format!("Invalid RAW whitelevel value: {w}"));
        }
        if wf < white {
            white = wf;
        }
    }
    if white <= black_r || white <= black_g1 || white <= black_g2 || white <= black_b {
        return Err(format!(
            "RAW whitelevel ({white}) must exceed all black levels ({black_r}, {black_g1}, {black_g2}, {black_b})"
        ));
    }

    let wb = raw.wb_coeffs;
    if !wb[0].is_finite()
        || !wb[1].is_finite()
        || !wb[2].is_finite()
        || wb[0] <= 0.0
        || wb[1] <= 0.0
        || wb[2] <= 0.0
    {
        return Err(format!("RAW metadata has invalid wb_coeffs: {:?}", wb));
    }
    let wb_r = wb[0] as f64 / wb[1] as f64;
    let wb_g = 1.0_f64;
    let wb_b = wb[2] as f64 / wb[1] as f64;

    let (crop_x, crop_y, active_w, active_h) = match raw.crop_area {
        Some(rect) => (rect.p.x, rect.p.y, rect.d.w, rect.d.h),
        None => (0, 0, raw.width, raw.height),
    };
    if active_w < CHART_WIDTH || active_h < CHART_HEIGHT {
        return Err(format!(
            "Active area {}x{} is smaller than required {}x{} HALD chart",
            active_w, active_h, CHART_WIDTH, CHART_HEIGHT
        ));
    }

    let crop_x_even = crop_x & !1;
    let crop_y_even = crop_y & !1;
    let chart_x0_active = ((active_w - CHART_WIDTH) / 2) & !1;
    let chart_y0_active = ((active_h - CHART_HEIGHT) / 2) & !1;

    let chart_x0_raw = crop_x_even
        .checked_add(chart_x0_active)
        .ok_or_else(|| "chart_x0_raw overflow".to_string())?;
    let chart_y0_raw = crop_y_even
        .checked_add(chart_y0_active)
        .ok_or_else(|| "chart_y0_raw overflow".to_string())?;
    let chart_x1_raw = chart_x0_raw
        .checked_add(CHART_WIDTH)
        .ok_or_else(|| "chart_x1_raw overflow".to_string())?;
    let chart_y1_raw = chart_y0_raw
        .checked_add(CHART_HEIGHT)
        .ok_or_else(|| "chart_y1_raw overflow".to_string())?;

    if chart_x1_raw > raw.width || chart_y1_raw > raw.height {
        return Err(format!(
            "HALD chart [{}..{}, {}..{}] exceeds RAW bounds {}x{}",
            chart_x0_raw, chart_x1_raw, chart_y0_raw, chart_y1_raw, raw.width, raw.height
        ));
    }

    let total_pixels = raw
        .width
        .checked_mul(raw.height)
        .ok_or_else(|| "RAW pixel count overflow".to_string())?;
    let nominal_black = black_g.round().clamp(0.0, white) as u16;
    let mut pixels = vec![nominal_black; total_pixels];

    let range_r = white - black_r;
    let range_g1 = white - black_g1;
    let range_g2 = white - black_g2;
    let range_b = white - black_b;
    let denom_lut = (LUT_SIZE - 1) as f64;

    for idx in 0..TOTAL_PATCHES {
        let r_i = idx % LUT_SIZE;
        let g_i = (idx / LUT_SIZE) % LUT_SIZE;
        let b_i = idx / (LUT_SIZE * LUT_SIZE);

        let r_lin = (r_i as f64 / denom_lut).powf(SHAPER_GAMMA);
        let g_lin = (g_i as f64 / denom_lut).powf(SHAPER_GAMMA);
        let b_lin = (b_i as f64 / denom_lut).powf(SHAPER_GAMMA);

        let r_dn = (black_r + (r_lin * range_r / wb_r))
            .round()
            .clamp(0.0, white) as u16;
        let g1_dn = (black_g1 + (g_lin * range_g1 / wb_g))
            .round()
            .clamp(0.0, white) as u16;
        let g2_dn = (black_g2 + (g_lin * range_g2 / wb_g))
            .round()
            .clamp(0.0, white) as u16;
        let b_dn = (black_b + (b_lin * range_b / wb_b))
            .round()
            .clamp(0.0, white) as u16;

        let col = idx % GRID_COLS;
        let row = idx / GRID_COLS;
        let x0 = chart_x0_raw + col * PATCH_SIZE;
        let y0 = chart_y0_raw + row * PATCH_SIZE;

        for cy in (0..PATCH_SIZE).step_by(2) {
            let row_r = (y0 + cy + layout.r_pos.0) * raw.width;
            let row_g1 = (y0 + cy + layout.g1_pos.0) * raw.width;
            let row_g2 = (y0 + cy + layout.g2_pos.0) * raw.width;
            let row_b = (y0 + cy + layout.b_pos.0) * raw.width;
            for cx in (0..PATCH_SIZE).step_by(2) {
                pixels[row_r + x0 + cx + layout.r_pos.1] = r_dn;
                pixels[row_g1 + x0 + cx + layout.g1_pos.1] = g1_dn;
                pixels[row_g2 + x0 + cx + layout.g2_pos.1] = g2_dn;
                pixels[row_b + x0 + cx + layout.b_pos.1] = b_dn;
            }
        }
    }

    let out_bytes = replace_nef_raw_pixels(&template_bytes, &pixels)?;
    let mut file = File::create(out_path)
        .map_err(|e| format!("Failed to create '{}': {e}", out_path.display()))?;
    file.write_all(&out_bytes)
        .map_err(|e| format!("Failed to write '{}': {e}", out_path.display()))?;
    file.sync_all()
        .map_err(|e| format!("Failed to sync '{}': {e}", out_path.display()))?;

    println!("Generated HALD CLUT NEF: {}", out_path.display());
    println!(
        "  raw_dims        : {}x{} ({}-bit lossless)",
        raw.width, raw.height, spec.bps
    );
    println!(
        "  active_area     : {}x{} (crop_even={}, {})",
        active_w, active_h, crop_x_even, crop_y_even
    );
    println!(
        "  chart_geometry  : chart_x0_active={}, chart_y0_active={}, size={}x{} ({} patches, {}x{}x{}px)",
        chart_x0_active,
        chart_y0_active,
        CHART_WIDTH,
        CHART_HEIGHT,
        TOTAL_PATCHES,
        GRID_COLS,
        GRID_ROWS,
        PATCH_SIZE
    );
    println!(
        "  levels          : black=[{:.1}, {:.1}, {:.1}, {:.1}], white={:.1}",
        black_r, black_g1, black_g2, black_b, white
    );
    println!(
        "  wb_normalized   : wb_r={:.6}, wb_g={:.6}, wb_b={:.6}",
        wb_r, wb_g, wb_b
    );
    println!("  out_bytes       : {}", out_bytes.len());

    Ok(())
}

// ─── Minimal Pure-Rust Uncompressed RGB TIFF Reader ──────────────────────────

const TIFF_TYPE_SHORT: u16 = 3;
const TIFF_TYPE_LONG: u16 = 4;

const TIFF_TAG_IMAGE_WIDTH: u16 = 0x0100;
const TIFF_TAG_IMAGE_LENGTH: u16 = 0x0101;
const TIFF_TAG_BITS_PER_SAMPLE: u16 = 0x0102;
const TIFF_TAG_COMPRESSION: u16 = 0x0103;
const TIFF_TAG_PHOTOMETRIC: u16 = 0x0106;
const TIFF_TAG_STRIP_OFFSETS: u16 = 0x0111;
const TIFF_TAG_SAMPLES_PER_PIXEL: u16 = 0x0115;
const TIFF_TAG_ROWS_PER_STRIP: u16 = 0x0116;
const TIFF_TAG_STRIP_BYTE_COUNTS: u16 = 0x0117;
const TIFF_TAG_PLANAR_CONFIG: u16 = 0x011C;
const TIFF_TAG_PREDICTOR: u16 = 0x013D;
const TIFF_TAG_TILE_WIDTH: u16 = 0x0142;
const TIFF_TAG_TILE_LENGTH: u16 = 0x0143;
const TIFF_TAG_SAMPLE_FORMAT: u16 = 0x0153;

#[derive(Debug, Clone, Copy)]
struct TiffEndian {
    little_endian: bool,
}

impl TiffEndian {
    fn u16(self, b: [u8; 2]) -> u16 {
        if self.little_endian {
            u16::from_le_bytes(b)
        } else {
            u16::from_be_bytes(b)
        }
    }

    fn u32(self, b: [u8; 4]) -> u32 {
        if self.little_endian {
            u32::from_le_bytes(b)
        } else {
            u32::from_be_bytes(b)
        }
    }

    fn u16_at(self, data: &[u8], offset: usize) -> Result<u16, String> {
        let end = offset
            .checked_add(2)
            .ok_or_else(|| "TIFF: u16 offset overflow".to_string())?;
        let s = data
            .get(offset..end)
            .ok_or_else(|| format!("TIFF: truncated u16 at {offset}"))?;
        Ok(self.u16([s[0], s[1]]))
    }
}

#[derive(Debug, Clone, Copy)]
struct TiffEntry {
    tag: u16,
    field_type: u16,
    count: u32,
    value_bytes: [u8; 4],
}

fn read_tiff_u32_array(
    data: &[u8],
    endian: TiffEndian,
    entry: &TiffEntry,
) -> Result<Vec<u32>, String> {
    let elem_size = match entry.field_type {
        TIFF_TYPE_SHORT => 2usize,
        TIFF_TYPE_LONG => 4usize,
        other => {
            return Err(format!(
                "TIFF tag 0x{:04X}: expected SHORT or LONG, got type {other}",
                entry.tag
            ));
        }
    };
    let n = entry.count as usize;
    if n == 0 {
        return Ok(Vec::new());
    }
    let total_bytes = n
        .checked_mul(elem_size)
        .ok_or_else(|| "TIFF: tag array byte size overflow".to_string())?;

    let slice = if total_bytes <= 4 {
        entry
            .value_bytes
            .get(..total_bytes)
            .ok_or_else(|| "TIFF: inline array slice error".to_string())?
    } else {
        let offset = endian.u32(entry.value_bytes) as usize;
        let end = offset
            .checked_add(total_bytes)
            .ok_or_else(|| "TIFF: tag array end overflow".to_string())?;
        data.get(offset..end)
            .ok_or_else(|| format!("TIFF: tag 0x{:04X} array truncated at {offset}", entry.tag))?
    };

    let mut out = Vec::with_capacity(n);
    for chunk in slice.chunks_exact(elem_size) {
        let v = match entry.field_type {
            TIFF_TYPE_SHORT => endian.u16([chunk[0], chunk[1]]) as u32,
            _ => endian.u32([chunk[0], chunk[1], chunk[2], chunk[3]]),
        };
        out.push(v);
    }
    Ok(out)
}

fn read_tiff_scalar(
    data: &[u8],
    endian: TiffEndian,
    entry: &TiffEntry,
) -> Result<u32, String> {
    if entry.count != 1 {
        return Err(format!(
            "TIFF tag 0x{:04X}: expected count 1, got {}",
            entry.tag, entry.count
        ));
    }
    let vals = read_tiff_u32_array(data, endian, entry)?;
    vals.first()
        .copied()
        .ok_or_else(|| format!("TIFF tag 0x{:04X}: empty value", entry.tag))
}

struct TiffImage<'a> {
    data: &'a [u8],
    endian: TiffEndian,
    width: usize,
    height: usize,
    bps: u32,
    rows_per_strip: usize,
    row_bytes: usize,
    strip_offsets: Vec<usize>,
}

impl<'a> TiffImage<'a> {
    fn parse(data: &'a [u8]) -> Result<Self, String> {
        let hdr = data
            .get(0..8)
            .ok_or_else(|| "TIFF: file smaller than 8-byte header".to_string())?;
        let little_endian = match &hdr[0..2] {
            b"II" => true,
            b"MM" => false,
            other => return Err(format!("TIFF: invalid endian mark {other:02X?}")),
        };
        let endian = TiffEndian { little_endian };
        let magic = endian.u16([hdr[2], hdr[3]]);
        if magic != 0x002A {
            return Err(format!("TIFF: unsupported magic 0x{magic:04X} (expected 0x002A)"));
        }
        let ifd0_offset = endian.u32([hdr[4], hdr[5], hdr[6], hdr[7]]) as usize;
        let entry_count = endian.u16_at(data, ifd0_offset)? as usize;
        if entry_count == 0 || entry_count > 1024 {
            return Err(format!("TIFF: implausible IFD0 entry count {entry_count}"));
        }

        let entries_start = ifd0_offset
            .checked_add(2)
            .ok_or_else(|| "TIFF: IFD0 offset overflow".to_string())?;
        let entries_bytes = entry_count
            .checked_mul(12)
            .ok_or_else(|| "TIFF: IFD0 size overflow".to_string())?;
        let entries_end = entries_start
            .checked_add(entries_bytes)
            .ok_or_else(|| "TIFF: IFD0 end overflow".to_string())?;
        let entries_buf = data
            .get(entries_start..entries_end)
            .ok_or_else(|| "TIFF: IFD0 entries truncated".to_string())?;

        let mut entries = Vec::with_capacity(entry_count);
        for chunk in entries_buf.chunks_exact(12) {
            entries.push(TiffEntry {
                tag: endian.u16([chunk[0], chunk[1]]),
                field_type: endian.u16([chunk[2], chunk[3]]),
                count: endian.u32([chunk[4], chunk[5], chunk[6], chunk[7]]),
                value_bytes: [chunk[8], chunk[9], chunk[10], chunk[11]],
            });
        }

        let find = |tag: u16| entries.iter().find(|e| e.tag == tag);

        if find(TIFF_TAG_TILE_WIDTH).is_some() || find(TIFF_TAG_TILE_LENGTH).is_some() {
            return Err("TIFF: tiled TIFFs are not supported (expected stripped RGB)".to_string());
        }

        let width = find(TIFF_TAG_IMAGE_WIDTH)
            .ok_or_else(|| "TIFF: missing ImageWidth".to_string())
            .and_then(|e| read_tiff_scalar(data, endian, e))? as usize;
        let height = find(TIFF_TAG_IMAGE_LENGTH)
            .ok_or_else(|| "TIFF: missing ImageLength".to_string())
            .and_then(|e| read_tiff_scalar(data, endian, e))? as usize;
        if width == 0 || height == 0 {
            return Err(format!("TIFF: invalid dimensions {width}x{height}"));
        }

        let samples_per_pixel = find(TIFF_TAG_SAMPLES_PER_PIXEL)
            .map(|e| read_tiff_scalar(data, endian, e))
            .transpose()?
            .unwrap_or(1);
        if samples_per_pixel != 3 {
            return Err(format!(
                "TIFF: unsupported SamplesPerPixel {samples_per_pixel} (expected 3 for RGB)"
            ));
        }

        let photometric = find(TIFF_TAG_PHOTOMETRIC)
            .ok_or_else(|| "TIFF: missing PhotometricInterpretation".to_string())
            .and_then(|e| read_tiff_scalar(data, endian, e))?;
        if photometric != 2 {
            return Err(format!(
                "TIFF: unsupported PhotometricInterpretation {photometric} (expected 2 for RGB)"
            ));
        }

        let compression = find(TIFF_TAG_COMPRESSION)
            .map(|e| read_tiff_scalar(data, endian, e))
            .transpose()?
            .unwrap_or(1);
        if compression != 1 {
            return Err(format!(
                "TIFF: unsupported Compression {compression} (expected 1 / uncompressed)"
            ));
        }

        if let Some(planar_entry) = find(TIFF_TAG_PLANAR_CONFIG) {
            let planar = read_tiff_scalar(data, endian, planar_entry)?;
            if planar != 1 {
                return Err(format!(
                    "TIFF: unsupported PlanarConfiguration {planar} (expected 1 / chunky RGB)"
                ));
            }
        }

        if let Some(pred_entry) = find(TIFF_TAG_PREDICTOR) {
            let pred = read_tiff_scalar(data, endian, pred_entry)?;
            if pred != 1 {
                return Err(format!("TIFF: unsupported Predictor {pred} (expected 1)"));
            }
        }

        if let Some(sf_entry) = find(TIFF_TAG_SAMPLE_FORMAT) {
            let formats = read_tiff_u32_array(data, endian, sf_entry)?;
            if formats.iter().any(|&f| f != 1) {
                return Err(format!(
                    "TIFF: unsupported SampleFormat {:?} (expected unsigned int = 1)",
                    formats
                ));
            }
        }

        let bps_entry = find(TIFF_TAG_BITS_PER_SAMPLE)
            .ok_or_else(|| "TIFF: missing BitsPerSample".to_string())?;
        let bps_vals = read_tiff_u32_array(data, endian, bps_entry)?;
        if bps_vals.len() != 1 && bps_vals.len() != 3 {
            return Err(format!(
                "TIFF: unexpected BitsPerSample count {} (expected 1 or 3)",
                bps_vals.len()
            ));
        }
        let bps = bps_vals[0];
        if bps != 8 && bps != 16 {
            return Err(format!(
                "TIFF: unsupported BitsPerSample {bps} (expected 8 or 16)"
            ));
        }
        if bps_vals.iter().any(|&v| v != bps) {
            return Err(format!(
                "TIFF: non-uniform BitsPerSample {:?} is unsupported",
                bps_vals
            ));
        }

        let rows_per_strip_raw = find(TIFF_TAG_ROWS_PER_STRIP)
            .map(|e| read_tiff_scalar(data, endian, e))
            .transpose()?
            .unwrap_or(u32::MAX) as usize;
        if rows_per_strip_raw == 0 {
            return Err("TIFF: RowsPerStrip cannot be 0".to_string());
        }
        let rows_per_strip = rows_per_strip_raw.min(height);

        let offsets_entry = find(TIFF_TAG_STRIP_OFFSETS)
            .ok_or_else(|| "TIFF: missing StripOffsets".to_string())?;
        let counts_entry = find(TIFF_TAG_STRIP_BYTE_COUNTS)
            .ok_or_else(|| "TIFF: missing StripByteCounts".to_string())?;
        let strip_offsets_u32 = read_tiff_u32_array(data, endian, offsets_entry)?;
        let strip_counts_u32 = read_tiff_u32_array(data, endian, counts_entry)?;

        if strip_offsets_u32.len() != strip_counts_u32.len() || strip_offsets_u32.is_empty() {
            return Err(format!(
                "TIFF: StripOffsets ({}) and StripByteCounts ({}) mismatch",
                strip_offsets_u32.len(),
                strip_counts_u32.len()
            ));
        }

        let expected_strips = height.div_ceil(rows_per_strip);
        if strip_offsets_u32.len() != expected_strips {
            return Err(format!(
                "TIFF: expected {expected_strips} strips for height={height}, rows_per_strip={rows_per_strip}, got {}",
                strip_offsets_u32.len()
            ));
        }

        let sample_bytes = (bps / 8) as usize;
        let row_bytes = width
            .checked_mul(3)
            .and_then(|v| v.checked_mul(sample_bytes))
            .ok_or_else(|| "TIFF: row_bytes overflow".to_string())?;

        let mut strip_offsets = Vec::with_capacity(expected_strips);
        for (strip_idx, (&off_u32, &cnt_u32)) in
            strip_offsets_u32.iter().zip(&strip_counts_u32).enumerate()
        {
            let row_start = strip_idx * rows_per_strip;
            let strip_rows = (height - row_start).min(rows_per_strip);
            let min_bytes = strip_rows
                .checked_mul(row_bytes)
                .ok_or_else(|| "TIFF: strip byte size overflow".to_string())?;
            let off = off_u32 as usize;
            let cnt = cnt_u32 as usize;
            if cnt < min_bytes {
                return Err(format!(
                    "TIFF: strip {strip_idx} byte count {cnt} < expected {min_bytes}"
                ));
            }
            let end = off
                .checked_add(min_bytes)
                .ok_or_else(|| "TIFF: strip end offset overflow".to_string())?;
            if end > data.len() {
                return Err(format!(
                    "TIFF: strip {strip_idx} [{}..{}] exceeds file length {}",
                    off,
                    end,
                    data.len()
                ));
            }
            strip_offsets.push(off);
        }

        Ok(TiffImage {
            data,
            endian,
            width,
            height,
            bps,
            rows_per_strip,
            row_bytes,
            strip_offsets,
        })
    }

    fn read_pixel_raw(&self, x: usize, y: usize) -> Result<(u64, u64, u64), String> {
        if x >= self.width || y >= self.height {
            return Err(format!(
                "TIFF pixel ({x},{y}) out of bounds {}x{}",
                self.width, self.height
            ));
        }
        let strip_idx = y / self.rows_per_strip;
        let row_in_strip = y % self.rows_per_strip;
        let strip_off = *self
            .strip_offsets
            .get(strip_idx)
            .ok_or_else(|| format!("TIFF: missing strip {strip_idx}"))?;
        let sample_bytes = (self.bps / 8) as usize;
        let px_off = strip_off + row_in_strip * self.row_bytes + x * 3 * sample_bytes;

        if self.bps == 8 {
            let s = self
                .data
                .get(px_off..px_off + 3)
                .ok_or_else(|| "TIFF: 8-bit pixel slice out of bounds".to_string())?;
            Ok((s[0] as u64, s[1] as u64, s[2] as u64))
        } else {
            let s = self
                .data
                .get(px_off..px_off + 6)
                .ok_or_else(|| "TIFF: 16-bit pixel slice out of bounds".to_string())?;
            let r = self.endian.u16([s[0], s[1]]) as u64;
            let g = self.endian.u16([s[2], s[3]]) as u64;
            let b = self.endian.u16([s[4], s[5]]) as u64;
            Ok((r, g, b))
        }
    }
}

// ─── Subcommand: extract ─────────────────────────────────────────────────────

fn sanitize_cube_title(raw: &str) -> String {
    raw.chars()
        .map(|c| match c {
            '"' => '\'',
            '\r' | '\n' => ' ',
            other => other,
        })
        .collect()
}

fn write_cube_header<W: Write>(
    writer: &mut W,
    cube_title: &str,
    camera_model: Option<&str>,
    lut_size: usize,
) -> std::io::Result<()> {
    writeln!(writer, "TITLE \"{}\"", cube_title)?;
    writeln!(
        writer,
        "# Generated by rawpicker clut_tool (shaper_gamma=2.2, wb_applied_cam_rgb)"
    )?;
    if let Some(model) = camera_model {
        writeln!(writer, "# camera_model={}", model)?;
    }
    writeln!(writer, "LUT_3D_SIZE {}", lut_size)?;
    writeln!(writer, "DOMAIN_MIN 0.0 0.0 0.0")?;
    writeln!(writer, "DOMAIN_MAX 1.0 1.0 1.0")?;
    Ok(())
}

fn run_extract(
    tiff_path: &Path,
    out_path: &Path,
    title: Option<&str>,
    camera_model: Option<&str>,
) -> Result<(), String> {
    if paths_refer_to_same_file(tiff_path, out_path) {
        return Err("Refusing to overwrite input TIFF: --out matches --tiff".to_string());
    }

    let tiff_bytes = fs::read(tiff_path)
        .map_err(|e| format!("Failed to read '{}': {e}", tiff_path.display()))?;
    let tif = TiffImage::parse(&tiff_bytes)?;

    if tif.width < CHART_WIDTH || tif.height < CHART_HEIGHT {
        return Err(format!(
            "TIFF dimensions {}x{} are smaller than required {}x{} HALD chart",
            tif.width, tif.height, CHART_WIDTH, CHART_HEIGHT
        ));
    }

    let chart_x0 = ((tif.width - CHART_WIDTH) / 2) & !1;
    let chart_y0 = ((tif.height - CHART_HEIGHT) / 2) & !1;

    let max_sample_val = if tif.bps == 16 { 65535.0 } else { 255.0 };
    let block_pixels = (SAMPLE_SIZE * SAMPLE_SIZE) as f64;
    let denom = block_pixels * max_sample_val;

    let cube_title = match title {
        Some(t) if !t.trim().is_empty() => sanitize_cube_title(t.trim()),
        _ => sanitize_cube_title(
            out_path
                .file_stem()
                .and_then(|s| s.to_str())
                .unwrap_or("NX Studio CLUT"),
        ),
    };
    let clean_camera_model = camera_model
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(sanitize_cube_title);

    let out_file = File::create(out_path)
        .map_err(|e| format!("Failed to create '{}': {e}", out_path.display()))?;
    let mut writer = BufWriter::new(out_file);

    write_cube_header(&mut writer, &cube_title, clean_camera_model.as_deref(), LUT_SIZE)
        .map_err(|e| format!("Failed to write '{}': {e}", out_path.display()))?;

    let mid_idx = 16 + 16 * LUT_SIZE + 16 * LUT_SIZE * LUT_SIZE;
    let mut black_corner = [0.0f64; 3];
    let mut mid_gray = [0.0f64; 3];
    let mut white_corner = [0.0f64; 3];

    for idx in 0..TOTAL_PATCHES {
        let col = idx % GRID_COLS;
        let row = idx / GRID_COLS;
        let px0 = chart_x0 + col * PATCH_SIZE;
        let py0 = chart_y0 + row * PATCH_SIZE;

        let mut sum_r = 0u64;
        let mut sum_g = 0u64;
        let mut sum_b = 0u64;

        for dy in SAMPLE_OFFSET..(SAMPLE_OFFSET + SAMPLE_SIZE) {
            let y = py0 + dy;
            for dx in SAMPLE_OFFSET..(SAMPLE_OFFSET + SAMPLE_SIZE) {
                let x = px0 + dx;
                let (r, g, b) = tif.read_pixel_raw(x, y)?;
                sum_r += r;
                sum_g += g;
                sum_b += b;
            }
        }

        let r_out = (sum_r as f64 / denom).clamp(0.0, 1.0);
        let g_out = (sum_g as f64 / denom).clamp(0.0, 1.0);
        let b_out = (sum_b as f64 / denom).clamp(0.0, 1.0);

        if idx == 0 {
            black_corner = [r_out, g_out, b_out];
        } else if idx == mid_idx {
            mid_gray = [r_out, g_out, b_out];
        } else if idx == TOTAL_PATCHES - 1 {
            white_corner = [r_out, g_out, b_out];
        }

        writeln!(writer, "{:.6} {:.6} {:.6}", r_out, g_out, b_out)
            .map_err(|e| format!("Failed to write '{}': {e}", out_path.display()))?;
    }

    writer
        .flush()
        .map_err(|e| format!("Failed to flush '{}': {e}", out_path.display()))?;
    let file = writer
        .into_inner()
        .map_err(|e| format!("Failed to finalize '{}': {e}", out_path.display()))?;
    file.sync_all()
        .map_err(|e| format!("Failed to sync '{}': {e}", out_path.display()))?;

    let endian_label = if tif.endian.little_endian {
        "LE (II)"
    } else {
        "BE (MM)"
    };
    println!("Extracted .cube 3D LUT: {}", out_path.display());
    println!(
        "  tiff_info       : {}x{}, {}-bit RGB, {}, rows_per_strip={}",
        tif.width, tif.height, tif.bps, endian_label, tif.rows_per_strip
    );
    println!(
        "  chart_geometry  : chart_x0={}, chart_y0={}, size={}x{} ({} patches, 8x8 center sample)",
        chart_x0, chart_y0, CHART_WIDTH, CHART_HEIGHT, TOTAL_PATCHES
    );
    println!(
        "  black (0,0,0)   : ({:.6}, {:.6}, {:.6})",
        black_corner[0], black_corner[1], black_corner[2]
    );
    println!(
        "  mid (16,16,16)  : ({:.6}, {:.6}, {:.6})",
        mid_gray[0], mid_gray[1], mid_gray[2]
    );
    println!(
        "  white (32,32,32): ({:.6}, {:.6}, {:.6})",
        white_corner[0], white_corner[1], white_corner[2]
    );

    Ok(())
}

// ─── CLI ─────────────────────────────────────────────────────────────────────

fn print_usage(program: &str) {
    eprintln!("Usage:");
    eprintln!("  {program} generate --template <template.NEF> --out <out.NEF>");
    eprintln!(
        "  {program} extract --tiff <exported.tif> --out <out.cube> [--title <name>] [--camera-model <model>]"
    );
}

enum Command {
    Generate {
        template: PathBuf,
        out: PathBuf,
    },
    Extract {
        tiff: PathBuf,
        out: PathBuf,
        title: Option<String>,
        camera_model: Option<String>,
    },
}

fn parse_cli() -> Result<Command, String> {
    let mut args = env::args();
    let program = args.next().unwrap_or_else(|| "clut_tool".to_string());
    let Some(subcmd) = args.next() else {
        print_usage(&program);
        return Err("Missing subcommand (expected 'generate' or 'extract')".to_string());
    };

    if subcmd == "-h" || subcmd == "--help" {
        print_usage(&program);
        process::exit(0);
    }

    match subcmd.as_str() {
        "generate" => {
            let mut template: Option<PathBuf> = None;
            let mut out: Option<PathBuf> = None;
            while let Some(arg) = args.next() {
                match arg.as_str() {
                    "-h" | "--help" => {
                        print_usage(&program);
                        process::exit(0);
                    }
                    "--template" => {
                        let v = args
                            .next()
                            .ok_or_else(|| "Missing value after --template".to_string())?;
                        template = Some(PathBuf::from(v));
                    }
                    "--out" => {
                        let v = args
                            .next()
                            .ok_or_else(|| "Missing value after --out".to_string())?;
                        out = Some(PathBuf::from(v));
                    }
                    other => {
                        return Err(format!("Unknown argument for generate: {other}"));
                    }
                }
            }
            let template =
                template.ok_or_else(|| "generate requires --template <template.NEF>".to_string())?;
            let out = out.ok_or_else(|| "generate requires --out <out.NEF>".to_string())?;
            Ok(Command::Generate { template, out })
        }
        "extract" => {
            let mut tiff: Option<PathBuf> = None;
            let mut out: Option<PathBuf> = None;
            let mut title: Option<String> = None;
            let mut camera_model: Option<String> = None;
            while let Some(arg) = args.next() {
                match arg.as_str() {
                    "-h" | "--help" => {
                        print_usage(&program);
                        process::exit(0);
                    }
                    "--tiff" => {
                        let v = args
                            .next()
                            .ok_or_else(|| "Missing value after --tiff".to_string())?;
                        tiff = Some(PathBuf::from(v));
                    }
                    "--out" => {
                        let v = args
                            .next()
                            .ok_or_else(|| "Missing value after --out".to_string())?;
                        out = Some(PathBuf::from(v));
                    }
                    "--title" => {
                        let v = args
                            .next()
                            .ok_or_else(|| "Missing value after --title".to_string())?;
                        title = Some(v);
                    }
                    "--camera-model" => {
                        let v = args
                            .next()
                            .ok_or_else(|| "Missing value after --camera-model".to_string())?;
                        camera_model = Some(v);
                    }
                    other => {
                        return Err(format!("Unknown argument for extract: {other}"));
                    }
                }
            }
            let tiff = tiff.ok_or_else(|| "extract requires --tiff <exported.tif>".to_string())?;
            let out = out.ok_or_else(|| "extract requires --out <out.cube>".to_string())?;
            Ok(Command::Extract {
                tiff,
                out,
                title,
                camera_model,
            })
        }
        other => {
            print_usage(&program);
            Err(format!("Unknown subcommand '{other}' (expected 'generate' or 'extract')"))
        }
    }
}

fn main() {
    let cmd = match parse_cli() {
        Ok(c) => c,
        Err(e) => {
            eprintln!("Error: {e}");
            process::exit(1);
        }
    };

    let result = match cmd {
        Command::Generate { template, out } => run_generate(&template, &out),
        Command::Extract {
            tiff,
            out,
            title,
            camera_model,
        } => run_extract(&tiff, &out, title.as_deref(), camera_model.as_deref()),
    };

    if let Err(e) = result {
        eprintln!("Error: {e}");
        process::exit(1);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn push_tiff_entry(
        buf: &mut Vec<u8>,
        le: bool,
        tag: u16,
        field_type: u16,
        count: u32,
        value_or_offset: u32,
    ) {
        let write_u16 = |b: &mut Vec<u8>, v: u16| {
            if le {
                b.extend_from_slice(&v.to_le_bytes());
            } else {
                b.extend_from_slice(&v.to_be_bytes());
            }
        };
        let write_u32 = |b: &mut Vec<u8>, v: u32| {
            if le {
                b.extend_from_slice(&v.to_le_bytes());
            } else {
                b.extend_from_slice(&v.to_be_bytes());
            }
        };
        write_u16(buf, tag);
        write_u16(buf, field_type);
        write_u32(buf, count);
        if field_type == TIFF_TYPE_SHORT && count == 1 {
            write_u16(buf, value_or_offset as u16);
            write_u16(buf, 0);
        } else {
            write_u32(buf, value_or_offset);
        }
    }

    fn build_synthetic_rgb_tiff(
        le: bool,
        width: usize,
        height: usize,
        bps: u16,
        rows_per_strip: usize,
        pixels: &[[u16; 3]],
    ) -> Vec<u8> {
        let write_u16 = |b: &mut Vec<u8>, v: u16| {
            if le {
                b.extend_from_slice(&v.to_le_bytes());
            } else {
                b.extend_from_slice(&v.to_be_bytes());
            }
        };
        let write_u32 = |b: &mut Vec<u8>, v: u32| {
            if le {
                b.extend_from_slice(&v.to_le_bytes());
            } else {
                b.extend_from_slice(&v.to_be_bytes());
            }
        };

        let num_strips = height.div_ceil(rows_per_strip);
        let ifd_offset = 8usize;
        let entry_count = 9usize;
        let after_ifd = ifd_offset + 2 + entry_count * 12 + 4;
        let bps_offset = after_ifd;
        let strip_offsets_offset = bps_offset + 6;
        let strip_counts_offset = strip_offsets_offset + if num_strips > 1 { num_strips * 4 } else { 0 };
        let data_offset = strip_counts_offset + if num_strips > 1 { num_strips * 4 } else { 0 };

        let sample_bytes = (bps / 8) as usize;
        let row_bytes = width * 3 * sample_bytes;
        let mut strip_offsets = Vec::with_capacity(num_strips);
        let mut strip_counts = Vec::with_capacity(num_strips);
        let mut cur = data_offset;
        for s in 0..num_strips {
            let rows = (height - s * rows_per_strip).min(rows_per_strip);
            let bytes = rows * row_bytes;
            strip_offsets.push(cur as u32);
            strip_counts.push(bytes as u32);
            cur += bytes;
        }

        let mut buf = Vec::with_capacity(cur);
        buf.extend_from_slice(if le { b"II" } else { b"MM" });
        write_u16(&mut buf, 0x002A);
        write_u32(&mut buf, ifd_offset as u32);

        write_u16(&mut buf, entry_count as u16);
        push_tiff_entry(&mut buf, le, TIFF_TAG_IMAGE_WIDTH, TIFF_TYPE_LONG, 1, width as u32);
        push_tiff_entry(&mut buf, le, TIFF_TAG_IMAGE_LENGTH, TIFF_TYPE_LONG, 1, height as u32);
        push_tiff_entry(&mut buf, le, TIFF_TAG_BITS_PER_SAMPLE, TIFF_TYPE_SHORT, 3, bps_offset as u32);
        push_tiff_entry(&mut buf, le, TIFF_TAG_COMPRESSION, TIFF_TYPE_SHORT, 1, 1);
        push_tiff_entry(&mut buf, le, TIFF_TAG_PHOTOMETRIC, TIFF_TYPE_SHORT, 1, 2);
        if num_strips == 1 {
            push_tiff_entry(&mut buf, le, TIFF_TAG_STRIP_OFFSETS, TIFF_TYPE_LONG, 1, strip_offsets[0]);
            push_tiff_entry(&mut buf, le, TIFF_TAG_STRIP_BYTE_COUNTS, TIFF_TYPE_LONG, 1, strip_counts[0]);
        } else {
            push_tiff_entry(
                &mut buf,
                le,
                TIFF_TAG_STRIP_OFFSETS,
                TIFF_TYPE_LONG,
                num_strips as u32,
                strip_offsets_offset as u32,
            );
            push_tiff_entry(
                &mut buf,
                le,
                TIFF_TAG_STRIP_BYTE_COUNTS,
                TIFF_TYPE_LONG,
                num_strips as u32,
                strip_counts_offset as u32,
            );
        }
        push_tiff_entry(&mut buf, le, TIFF_TAG_SAMPLES_PER_PIXEL, TIFF_TYPE_SHORT, 1, 3);
        push_tiff_entry(&mut buf, le, TIFF_TAG_ROWS_PER_STRIP, TIFF_TYPE_LONG, 1, rows_per_strip as u32);
        write_u32(&mut buf, 0);

        for _ in 0..3 {
            write_u16(&mut buf, bps);
        }
        if num_strips > 1 {
            for &o in &strip_offsets {
                write_u32(&mut buf, o);
            }
            for &c in &strip_counts {
                write_u32(&mut buf, c);
            }
        }
        assert_eq!(buf.len(), data_offset);

        for &[r, g, b] in pixels {
            if bps == 8 {
                buf.push(r as u8);
                buf.push(g as u8);
                buf.push(b as u8);
            } else {
                write_u16(&mut buf, r);
                write_u16(&mut buf, g);
                write_u16(&mut buf, b);
            }
        }
        buf
    }

    #[test]
    fn tiff_reader_supports_le_be_8bit_and_16bit_multistrip() {
        let w = 4usize;
        let h = 5usize;
        let mut pixels = Vec::with_capacity(w * h);
        for i in 0..(w * h) {
            pixels.push([(i as u16) * 10 + 1, (i as u16) * 20 + 2, (i as u16) * 30 + 3]);
        }

        for &(le, bps, rps) in &[
            (true, 16u16, 2usize),
            (false, 16u16, 3usize),
            (true, 8u16, 5usize),
            (false, 8u16, 2usize),
        ] {
            let bytes = build_synthetic_rgb_tiff(le, w, h, bps, rps, &pixels);
            let tif = TiffImage::parse(&bytes).unwrap();
            assert_eq!(tif.width, w);
            assert_eq!(tif.height, h);
            assert_eq!(tif.bps, bps as u32);
            let mask = if bps == 8 { 0xFFu64 } else { 0xFFFFu64 };
            for y in 0..h {
                for x in 0..w {
                    let expected = pixels[y * w + x];
                    let got = tif.read_pixel_raw(x, y).unwrap();
                    assert_eq!(
                        got,
                        (
                            (expected[0] as u64) & mask,
                            (expected[1] as u64) & mask,
                            (expected[2] as u64) & mask,
                        )
                    );
                }
            }
        }
    }

    #[test]
    fn cube_header_emits_camera_model_and_preserves_shaper_comment() {
        let mut buf = Vec::new();
        write_cube_header(&mut buf, "Nikon Z8 Standard", Some("Nikon Z 8"), 2).unwrap();
        for b in 0..2 {
            for g in 0..2 {
                for r in 0..2 {
                    writeln!(buf, "{r}.0 {g}.0 {b}.0").unwrap();
                }
            }
        }
        let text = String::from_utf8(buf).unwrap();
        let parsed = rawpicker::cube_lut::parse_cube(&text).expect("generated header parses");
        assert_eq!(parsed.title, "Nikon Z8 Standard");
        assert_eq!(parsed.input_space, rawpicker::cube_lut::CubeInputSpace::CameraRaw);
        assert!((parsed.shaper_gamma - 2.2).abs() < 1e-6);
        assert_eq!(parsed.camera_model.as_deref(), Some("Nikon Z 8"));
    }
}
