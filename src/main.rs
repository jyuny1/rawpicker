use std::env;
use std::error::Error;
use std::fs;
use std::path::Path;
use std::process;
use std::time::Instant;

use rawler::decoders::RawDecodeParams;
use rawler::rawsource::RawSource;
use rawler::RawImageData;
use rayon::prelude::*;
use zune_jpeg::zune_core::bytestream::ZCursor;
use zune_jpeg::JpegDecoder;

mod gpu;
mod tiles;

#[derive(Debug, Clone, Copy)]
struct Roi {
    x: usize,
    y: usize,
    w: usize,
    h: usize,
}

struct CliArgs {
    path: String,
    roi: Option<Roi>,
    tiles_out: Option<String>,
    no_gpu: bool,
}

struct StepTiming {
    name: &'static str,
    ms: f64,
}

#[derive(Default)]
struct BayerLayout {
    r_pos: (usize, usize),
    g1_pos: (usize, usize),
    g2_pos: (usize, usize),
    b_pos: (usize, usize),
    row_colors: [[usize; 2]; 2],
}

struct SharpnessStats {
    global_count: u64,
    global_sum: u64,
    above_thresh_count: u64,
    roi_count: u64,
    roi_sum: u64,
    roi_max: u32,
    hist: Vec<u64>,
}

#[derive(Default)]
struct ClippingStats {
    r_total: u64,
    r_clipped: u64,
    g_total: u64,
    g_clipped: u64,
    b_total: u64,
    b_clipped: u64,
}

fn print_usage(program: &str) {
    eprintln!("Usage: {program} <nef_path> [--roi x,y,w,h] [--tiles-out <path>] [--no-gpu]");
    eprintln!("  <nef_path>           Path to a Nikon NEF (or supported RAW) file");
    eprintln!("  --roi x,y,w,h        Optional focus ROI (defaults to center 418x418)");
    eprintln!("  --tiles-out <path>   Optional CSV output path for per-tile Bayer stats");
    eprintln!("  --no-gpu             Skip Step 6 (GPU benchmark)");
}

fn parse_roi(spec: &str) -> Result<Roi, String> {
    let parts: Vec<&str> = spec.split(',').collect();
    if parts.len() != 4 {
        return Err(format!("Invalid --roi '{spec}': expected 4 values x,y,w,h"));
    }
    let parse_dim = |s: &str, label: &str| -> Result<usize, String> {
        s.trim()
            .parse::<usize>()
            .map_err(|_| format!("Invalid --roi {label} value '{s}'"))
    };
    let x = parse_dim(parts[0], "x")?;
    let y = parse_dim(parts[1], "y")?;
    let w = parse_dim(parts[2], "w")?;
    let h = parse_dim(parts[3], "h")?;
    if w == 0 || h == 0 {
        return Err("Invalid --roi: width and height must be > 0".to_string());
    }
    Ok(Roi { x, y, w, h })
}

fn parse_args() -> Result<CliArgs, String> {
    let mut args = env::args();
    let program = args.next().unwrap_or_else(|| "rawpicker".to_string());

    let mut path: Option<String> = None;
    let mut roi: Option<Roi> = None;
    let mut tiles_out: Option<String> = None;
    let mut no_gpu = false;

    while let Some(arg) = args.next() {
        if arg == "-h" || arg == "--help" {
            print_usage(&program);
            process::exit(1);
        } else if arg == "--roi" {
            let val = args
                .next()
                .ok_or_else(|| "Missing value after --roi".to_string())?;
            roi = Some(parse_roi(&val)?);
        } else if let Some(val) = arg.strip_prefix("--roi=") {
            roi = Some(parse_roi(val)?);
        } else if arg == "--tiles-out" {
            let val = args
                .next()
                .ok_or_else(|| "Missing value after --tiles-out".to_string())?;
            if val.trim().is_empty() {
                return Err("Invalid --tiles-out: path cannot be empty".to_string());
            }
            tiles_out = Some(val);
        } else if let Some(val) = arg.strip_prefix("--tiles-out=") {
            if val.trim().is_empty() {
                return Err("Invalid --tiles-out: path cannot be empty".to_string());
            }
            tiles_out = Some(val.to_string());
        } else if arg == "--no-gpu" {
            no_gpu = true;
        } else if arg.starts_with('-') {
            return Err(format!("Unknown option '{arg}'"));
        } else if path.is_none() {
            path = Some(arg);
        } else {
            return Err(format!("Unexpected positional argument '{arg}'"));
        }
    }

    let path = match path {
        Some(p) => p,
        None => {
            print_usage(&program);
            process::exit(1);
        }
    };

    Ok(CliArgs {
        path,
        roi,
        tiles_out,
        no_gpu,
    })
}

fn extract_largest_embedded_jpeg(bytes: &[u8]) -> Option<&[u8]> {
    let mut best: Option<&[u8]> = None;
    let mut i = 0usize;
    while i + 3 < bytes.len() {
        if bytes[i] == 0xFF && bytes[i + 1] == 0xD8 && bytes[i + 2] == 0xFF {
            let start = i;
            let mut j = i + 3;
            while j + 1 < bytes.len() {
                if bytes[j] == 0xFF && bytes[j + 1] == 0xD9 {
                    let end = j + 2;
                    let candidate = &bytes[start..end];
                    if best.map_or(true, |b| candidate.len() > b.len()) {
                        best = Some(candidate);
                    }
                    i = end;
                    break;
                }
                j += 1;
            }
            if j + 1 >= bytes.len() {
                break;
            }
        } else {
            i += 1;
        }
    }
    best
}

fn decode_jpeg_with_zune(jpeg_bytes: &[u8]) -> Result<(usize, usize, usize), String> {
    let mut decoder = JpegDecoder::new(ZCursor::new(jpeg_bytes));
    let pixels = decoder
        .decode()
        .map_err(|e| format!("zune-jpeg decode error: {e:?}"))?;
    let (w, h) = decoder
        .dimensions()
        .ok_or_else(|| "zune-jpeg did not report dimensions".to_string())?;
    Ok((w, h, pixels.len()))
}

fn detect_bayer_layout(cfa: &rawler::cfa::CFA) -> Result<BayerLayout, String> {
    if cfa.width != 2 || cfa.height != 2 {
        return Err(format!(
            "Unsupported CFA dimensions {}x{} (expected 2x2 Bayer)",
            cfa.width, cfa.height
        ));
    }

    let mut r_pos = None;
    let mut b_pos = None;
    let mut g_positions = Vec::with_capacity(2);
    let mut row_colors = [[0usize; 2]; 2];

    for dy in 0..2 {
        for dx in 0..2 {
            let color = cfa.color_at(dy, dx);
            row_colors[dy][dx] = color;
            match color {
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
        row_colors,
    })
}

fn half_size_fast_rgb_demosaic(
    data: &[u16],
    width: usize,
    height: usize,
    layout: &BayerLayout,
    black_bayer: [f32; 4],
    white_level: u32,
    wb_coeffs: [f32; 4],
) -> (usize, usize, Vec<u8>) {
    let out_w = width / 2;
    let out_h = height / 2;
    let mut rgb = vec![0u8; out_w * out_h * 3];

    let wb_g = if wb_coeffs[1].is_finite() && wb_coeffs[1] > 0.0 {
        wb_coeffs[1]
    } else {
        1.0
    };
    let wb_r = if wb_coeffs[0].is_finite() && wb_coeffs[0] > 0.0 {
        wb_coeffs[0] / wb_g
    } else {
        1.0
    };
    let wb_b = if wb_coeffs[2].is_finite() && wb_coeffs[2] > 0.0 {
        wb_coeffs[2] / wb_g
    } else {
        1.0
    };

    let black_r = black_bayer[layout.r_pos.0 * 2 + layout.r_pos.1];
    let black_g1 = black_bayer[layout.g1_pos.0 * 2 + layout.g1_pos.1];
    let black_g2 = black_bayer[layout.g2_pos.0 * 2 + layout.g2_pos.1];
    let black_g = 0.5 * (black_g1 + black_g2);
    let black_b = black_bayer[layout.b_pos.0 * 2 + layout.b_pos.1];

    let white = (white_level as f32).max(1.0);
    let max_lut_idx = 4095usize;
    let scale_r = (wb_r / (white - black_r).max(1.0)) * (max_lut_idx as f32);
    let scale_g = (1.0 / (white - black_g).max(1.0)) * (max_lut_idx as f32);
    let scale_b = (wb_b / (white - black_b).max(1.0)) * (max_lut_idx as f32);

    let mut gamma_lut = [0u8; 4096];
    for (i, slot) in gamma_lut.iter_mut().enumerate() {
        let norm = i as f32 / max_lut_idx as f32;
        *slot = (norm.powf(1.0 / 2.2) * 255.0).round().clamp(0.0, 255.0) as u8;
    }

    let (ry, rx) = layout.r_pos;
    let (g1y, g1x) = layout.g1_pos;
    let (g2y, g2x) = layout.g2_pos;
    let (by, bx) = layout.b_pos;

    rgb.par_chunks_exact_mut(out_w * 3)
        .enumerate()
        .for_each(|(oy, out_row)| {
            let y0 = oy * 2;
            let row_pair = [&data[y0 * width..y0 * width + width], &data[(y0 + 1) * width..(y0 + 1) * width + width]];

            for ox in 0..out_w {
                let x0 = ox * 2;
                let r_raw = row_pair[ry][x0 + rx] as f32;
                let g1_raw = row_pair[g1y][x0 + g1x] as f32;
                let g2_raw = row_pair[g2y][x0 + g2x] as f32;
                let b_raw = row_pair[by][x0 + bx] as f32;

                let r_idx = (((r_raw - black_r).max(0.0) * scale_r) as usize).min(max_lut_idx);
                let g_avg = 0.5 * (g1_raw + g2_raw);
                let g_idx = (((g_avg - black_g).max(0.0) * scale_g) as usize).min(max_lut_idx);
                let b_idx = (((b_raw - black_b).max(0.0) * scale_b) as usize).min(max_lut_idx);

                let dst = ox * 3;
                out_row[dst] = gamma_lut[r_idx];
                out_row[dst + 1] = gamma_lut[g_idx];
                out_row[dst + 2] = gamma_lut[b_idx];
            }
        });

    (out_w, out_h, rgb)
}

fn compute_green_sharpness(
    data: &[u16],
    width: usize,
    height: usize,
    layout: &BayerLayout,
    roi: Roi,
    peaking_thresh: u32,
) -> SharpnessStats {
    const HIST_BINS: usize = 16384;

    if width < 3 || height < 3 {
        return SharpnessStats {
            global_count: 0,
            global_sum: 0,
            above_thresh_count: 0,
            roi_count: 0,
            roi_sum: 0,
            roi_max: 0,
            hist: vec![0u64; HIST_BINS],
        };
    }

    let roi_x0 = roi.x.clamp(1, width - 1);
    let roi_x1 = (roi.x.saturating_add(roi.w)).clamp(1, width - 1);
    let roi_y0 = roi.y.clamp(1, height - 1);
    let roi_y1 = (roi.y.saturating_add(roi.h)).clamp(1, height - 1);

    (1..(height - 1))
        .into_par_iter()
        .fold(
            || SharpnessStats {
                global_count: 0,
                global_sum: 0,
                above_thresh_count: 0,
                roi_count: 0,
                roi_sum: 0,
                roi_max: 0,
                hist: vec![0u64; HIST_BINS],
            },
            |mut acc, y| {
                let start_x = if layout.row_colors[y & 1][0] == 1 {
                    2
                } else {
                    1
                };
                let prev_row = &data[(y - 1) * width..(y - 1) * width + width];
                let curr_row = &data[y * width..y * width + width];
                let next_row = &data[(y + 1) * width..(y + 1) * width + width];
                let in_roi_y = y >= roi_y0 && y < roi_y1;

                let mut x = start_x;
                while x < width - 1 {
                    let g_c = curr_row[x] as i32;
                    let g_tl = prev_row[x - 1] as i32;
                    let g_tr = prev_row[x + 1] as i32;
                    let g_bl = next_row[x - 1] as i32;
                    let g_br = next_row[x + 1] as i32;

                    let energy = ((4 * g_c - g_tl - g_tr - g_bl - g_br).abs() >> 2) as u32;

                    acc.global_count += 1;
                    acc.global_sum += energy as u64;
                    if energy >= peaking_thresh {
                        acc.above_thresh_count += 1;
                    }
                    let bin = (energy as usize).min(HIST_BINS - 1);
                    acc.hist[bin] += 1;

                    if in_roi_y && x >= roi_x0 && x < roi_x1 {
                        acc.roi_count += 1;
                        acc.roi_sum += energy as u64;
                        if energy > acc.roi_max {
                            acc.roi_max = energy;
                        }
                    }

                    x += 2;
                }
                acc
            },
        )
        .reduce(
            || SharpnessStats {
                global_count: 0,
                global_sum: 0,
                above_thresh_count: 0,
                roi_count: 0,
                roi_sum: 0,
                roi_max: 0,
                hist: vec![0u64; HIST_BINS],
            },
            |mut a, b| {
                a.global_count += b.global_count;
                a.global_sum += b.global_sum;
                a.above_thresh_count += b.above_thresh_count;
                a.roi_count += b.roi_count;
                a.roi_sum += b.roi_sum;
                if b.roi_max > a.roi_max {
                    a.roi_max = b.roi_max;
                }
                for (dst, src) in a.hist.iter_mut().zip(b.hist.iter()) {
                    *dst += *src;
                }
                a
            },
        )
}

fn histogram_percentile(hist: &[u64], total: u64, percentile: f64) -> u32 {
    if total == 0 {
        return 0;
    }
    let target = ((total as f64) * percentile).ceil() as u64;
    let mut cumulative = 0u64;
    for (bin, &count) in hist.iter().enumerate() {
        cumulative += count;
        if cumulative >= target {
            return bin as u32;
        }
    }
    (hist.len().saturating_sub(1)) as u32
}

fn compute_highlight_clipping(
    data: &[u16],
    width: usize,
    height: usize,
    layout: &BayerLayout,
    clip_thresh: u16,
) -> ClippingStats {
    data[..width * height]
        .par_chunks_exact(width)
        .enumerate()
        .fold(ClippingStats::default, |mut acc, (y, row)| {
            let c_even = layout.row_colors[y & 1][0];
            let c_odd = layout.row_colors[y & 1][1];

            let mut even_total = 0u64;
            let mut even_clipped = 0u64;
            let mut odd_total = 0u64;
            let mut odd_clipped = 0u64;

            for pair in row.chunks_exact(2) {
                even_total += 1;
                if pair[0] >= clip_thresh {
                    even_clipped += 1;
                }
                odd_total += 1;
                if pair[1] >= clip_thresh {
                    odd_clipped += 1;
                }
            }
            if width & 1 == 1 {
                even_total += 1;
                if row[width - 1] >= clip_thresh {
                    even_clipped += 1;
                }
            }

            match c_even {
                0 => {
                    acc.r_total += even_total;
                    acc.r_clipped += even_clipped;
                }
                1 => {
                    acc.g_total += even_total;
                    acc.g_clipped += even_clipped;
                }
                _ => {
                    acc.b_total += even_total;
                    acc.b_clipped += even_clipped;
                }
            }
            match c_odd {
                0 => {
                    acc.r_total += odd_total;
                    acc.r_clipped += odd_clipped;
                }
                1 => {
                    acc.g_total += odd_total;
                    acc.g_clipped += odd_clipped;
                }
                _ => {
                    acc.b_total += odd_total;
                    acc.b_clipped += odd_clipped;
                }
            }

            acc
        })
        .reduce(ClippingStats::default, |mut a, b| {
            a.r_total += b.r_total;
            a.r_clipped += b.r_clipped;
            a.g_total += b.g_total;
            a.g_clipped += b.g_clipped;
            a.b_total += b.b_total;
            a.b_clipped += b.b_clipped;
            a
        })
}

fn run() -> Result<(), Box<dyn Error>> {
    let cli = parse_args().map_err(|e| format!("Argument error: {e}"))?;
    let mut timings: Vec<StepTiming> = Vec::new();
    let total_start = Instant::now();

    println!("=== rawpicker NEF Benchmark ===");
    println!("Input file: {}", cli.path);

    // 2a. Read entire NEF file into memory
    let t0 = Instant::now();
    let bytes = fs::read(Path::new(&cli.path))
        .map_err(|e| format!("Failed to read '{}': {e}", cli.path))?;
    let read_ms = t0.elapsed().as_secs_f64() * 1000.0;
    let file_mb = bytes.len() as f64 / (1024.0 * 1024.0);
    println!("[Step 1] Read file: {:.2} MB ({} bytes) in {:.2} ms", file_mb, bytes.len(), read_ms);
    timings.push(StepTiming {
        name: "Read NEF into memory",
        ms: read_ms,
    });

    // 2b. Create RawSource and obtain decoder
    let t0 = Instant::now();
    let rawfile = RawSource::new_from_slice(&bytes);
    let decoder = rawler::get_decoder(&rawfile)?;
    let params = RawDecodeParams::default();
    let meta = decoder.raw_metadata(&rawfile, &params).ok();
    let init_ms = t0.elapsed().as_secs_f64() * 1000.0;

    let make = meta
        .as_ref()
        .map(|m| m.make.as_str())
        .unwrap_or("Unknown");
    let model = meta
        .as_ref()
        .map(|m| m.model.as_str())
        .unwrap_or("Unknown");
    println!(
        "[Step 2] Decoder init: format={:?}, make='{}', model='{}' in {:.2} ms",
        decoder.format_hint(),
        make,
        model,
        init_ms
    );
    timings.push(StepTiming {
        name: "Decoder init & metadata",
        ms: init_ms,
    });

    // 2c. Extract embedded full-size preview image (with preview_image and zune-jpeg fallbacks)
    let t0 = Instant::now();
    let preview_summary = match decoder.full_image(&rawfile, &params) {
        Ok(Some(img)) => format!("full_image {}x{}", img.width(), img.height()),
        Ok(None) | Err(_) => match decoder.preview_image(&rawfile, &params) {
            Ok(Some(img)) => format!("preview_image {}x{}", img.width(), img.height()),
            Ok(None) | Err(_) => {
                if let Some(jpeg_slice) = extract_largest_embedded_jpeg(&bytes) {
                    match decode_jpeg_with_zune(jpeg_slice) {
                        Ok((w, h, _)) => format!("zune-jpeg fallback {}x{}", w, h),
                        Err(e) => format!("unavailable ({e})"),
                    }
                } else {
                    "unavailable (no embedded preview found)".to_string()
                }
            }
        },
    };
    let preview_ms = t0.elapsed().as_secs_f64() * 1000.0;
    println!("[Step 3] Embedded preview: {} in {:.2} ms", preview_summary, preview_ms);
    timings.push(StepTiming {
        name: "Embedded preview decode",
        ms: preview_ms,
    });

    // 2d. Decode full 14-bit RAW image
    let t0 = Instant::now();
    let raw = decoder.raw_image(&rawfile, &params, false)?;
    let raw_decode_ms = t0.elapsed().as_secs_f64() * 1000.0;

    println!("[Step 4] Full RAW decode in {:.2} ms:", raw_decode_ms);
    println!("  Camera     : {} {} (clean: {} {})", raw.make, raw.model, raw.clean_make, raw.clean_model);
    println!("  Dimensions : {} x {} (cpp={})", raw.width, raw.height, raw.cpp);
    println!("  CFA        : {}", raw.camera.cfa);
    println!("  Whitelevel : {:?}", raw.whitelevel);
    println!("  Blacklevel : {:?}", raw.blacklevel);
    println!("  WB coeffs  : {:?}", raw.wb_coeffs);
    match &raw.crop_area {
        Some(crop) => println!("  Crop area  : {:?}", crop),
        None => println!("  Crop area  : None"),
    }
    timings.push(StepTiming {
        name: "14-bit RAW decode",
        ms: raw_decode_ms,
    });

    // 2e. Parallel Bayer processing with rayon
    let data = match raw.data {
        RawImageData::Integer(ref buf) => buf,
        RawImageData::Float(_) => {
            return Err("Expected RawImageData::Integer(u16), got Float".into());
        }
    };

    if raw.cpp != 1 {
        return Err(format!("Expected cpp=1 Bayer data, got cpp={}", raw.cpp).into());
    }
    if raw.width < 2 || raw.height < 2 {
        return Err(format!("RAW dimensions too small: {}x{}", raw.width, raw.height).into());
    }
    if data.len() < raw.width * raw.height {
        return Err(format!(
            "RAW buffer too small: {} < {}x{}",
            data.len(),
            raw.width,
            raw.height
        )
        .into());
    }

    let layout = detect_bayer_layout(&raw.camera.cfa)?;
    let black_bayer = raw.blacklevel.as_bayer_array();
    let white_level = raw.whitelevel.0.first().copied().unwrap_or(16383).max(1);

    // 2e-1: Half-size fast RGB demosaic
    let t0 = Instant::now();
    let (rgb_w, rgb_h, rgb_buf) = half_size_fast_rgb_demosaic(
        data,
        raw.width,
        raw.height,
        &layout,
        black_bayer,
        white_level,
        raw.wb_coeffs,
    );
    let demosaic_ms = t0.elapsed().as_secs_f64() * 1000.0;
    println!(
        "[Step 5a] Half-size fast RGB demosaic: {}x{} ({:.2} MB) in {:.2} ms",
        rgb_w,
        rgb_h,
        rgb_buf.len() as f64 / (1024.0 * 1024.0),
        demosaic_ms
    );
    timings.push(StepTiming {
        name: "Half-size RGB demosaic",
        ms: demosaic_ms,
    });

    // 2e-2: Green-channel Focus Peaking & Sharpness Score
    let default_roi = || {
        let w = 418usize.min(raw.width);
        let h = 418usize.min(raw.height);
        Roi {
            x: (raw.width - w) / 2,
            y: (raw.height - h) / 2,
            w,
            h,
        }
    };
    let roi = cli.roi.unwrap_or_else(default_roi);
    let black_g = 0.5
        * (black_bayer[layout.g1_pos.0 * 2 + layout.g1_pos.1]
            + black_bayer[layout.g2_pos.0 * 2 + layout.g2_pos.1]);
    let effective_range = ((white_level as f32) - black_g).max(1.0);
    let peaking_thresh = ((effective_range * 0.025).round() as u32).max(1);

    let t0 = Instant::now();
    let sharp = compute_green_sharpness(data, raw.width, raw.height, &layout, roi, peaking_thresh);
    let sharp_ms = t0.elapsed().as_secs_f64() * 1000.0;

    let global_mean = if sharp.global_count > 0 {
        sharp.global_sum as f64 / sharp.global_count as f64
    } else {
        0.0
    };
    let global_p99 = histogram_percentile(&sharp.hist, sharp.global_count, 0.99);
    let peaking_pct = if sharp.global_count > 0 {
        (sharp.above_thresh_count as f64 / sharp.global_count as f64) * 100.0
    } else {
        0.0
    };
    let roi_mean = if sharp.roi_count > 0 {
        sharp.roi_sum as f64 / sharp.roi_count as f64
    } else {
        0.0
    };

    println!("[Step 5b] Green-channel Focus Peaking & Sharpness in {:.2} ms:", sharp_ms);
    println!(
        "  Global     : mean={:.2}, p99={}, peaking(>={})={} / {} ({:.2}%)",
        global_mean,
        global_p99,
        peaking_thresh,
        sharp.above_thresh_count,
        sharp.global_count,
        peaking_pct
    );
    println!(
        "  ROI ({},{},{}x{}) : samples={}, mean={:.2}, max={}",
        roi.x, roi.y, roi.w, roi.h, sharp.roi_count, roi_mean, sharp.roi_max
    );
    timings.push(StepTiming {
        name: "Green focus & sharpness",
        ms: sharp_ms,
    });

    // 2e-3: RAW Highlight Clipping Stats
    let clip_thresh = ((white_level as f32) * 0.99).floor().max(1.0) as u16;
    let t0 = Instant::now();
    let clip = compute_highlight_clipping(data, raw.width, raw.height, &layout, clip_thresh);
    let clip_ms = t0.elapsed().as_secs_f64() * 1000.0;

    let pct = |clipped: u64, total: u64| -> f64 {
        if total > 0 {
            (clipped as f64 / total as f64) * 100.0
        } else {
            0.0
        }
    };
    let total_px = clip.r_total + clip.g_total + clip.b_total;
    let total_clipped = clip.r_clipped + clip.g_clipped + clip.b_clipped;

    println!(
        "[Step 5c] Highlight clipping (>= {} / white {}) in {:.2} ms:",
        clip_thresh, white_level, clip_ms
    );
    println!(
        "  R: {:.4}% ({}/{})  G: {:.4}% ({}/{})  B: {:.4}% ({}/{})  Total: {:.4}%",
        pct(clip.r_clipped, clip.r_total),
        clip.r_clipped,
        clip.r_total,
        pct(clip.g_clipped, clip.g_total),
        clip.g_clipped,
        clip.g_total,
        pct(clip.b_clipped, clip.b_total),
        clip.b_clipped,
        clip.b_total,
        pct(total_clipped, total_px)
    );
    timings.push(StepTiming {
        name: "Highlight clipping stats",
        ms: clip_ms,
    });

    // 2f. wgpu GPU Compute Benchmark
    let cpu_compute_total_ms = demosaic_ms + sharp_ms + clip_ms;
    let gpu_result = if cli.no_gpu {
        println!("[Step 6] wgpu GPU Compute Benchmark: skipped (--no-gpu)");
        None
    } else {
        let gpu_cfg = gpu::GpuBenchConfig {
            width: raw.width,
            height: raw.height,
            r_pos: layout.r_pos,
            g1_pos: layout.g1_pos,
            g2_pos: layout.g2_pos,
            b_pos: layout.b_pos,
            black_bayer,
            white_level,
            wb_coeffs: raw.wb_coeffs,
            peaking_threshold: peaking_thresh,
            clip_threshold: clip_thresh as u32,
            roi_x: roi.x,
            roi_y: roi.y,
            roi_w: roi.w,
            roi_h: roi.h,
        };

        println!("[Step 6] wgpu GPU Compute Benchmark:");
        match gpu::run_gpu_benchmark(data, &gpu_cfg) {
            Ok(res) => {
                println!(
                    "  Selected   : {} ({}, {})",
                    res.adapter_name, res.adapter_backend, res.adapter_device_type
                );
                println!(
                    "  Output     : {}x{} RGBA8 ({:.2} MB, checksum={})",
                    res.out_width,
                    res.out_height,
                    (res.out_width * res.out_height * 4) as f64 / (1024.0 * 1024.0),
                    res.output_checksum
                );
                println!(
                    "  Timings    : init={:.2} ms, upload={:.2} ms, cold={:.2} ms, warm(avg5)={:.2} ms",
                    res.init_ms, res.upload_ms, res.dispatch_cold_ms, res.dispatch_warm_ms
                );
                println!(
                    "  Readback   : stats(32B)={:.2} ms, full({:.2} MB)={:.2} ms",
                    res.stats_readback_ms,
                    (res.out_width * res.out_height * 4) as f64 / (1024.0 * 1024.0),
                    res.full_readback_ms
                );
                let gpu_roi_mean = if res.roi_count > 0 {
                    res.roi_sum as f64 / res.roi_count as f64
                } else {
                    0.0
                };
                println!(
                    "  GPU Stats  : peaking_cells={}, clipped(R/G/B)={}/{}/{}, ROI(samples={}, mean={:.2}, max={})",
                    res.peaking_count,
                    res.clipped_r,
                    res.clipped_g,
                    res.clipped_b,
                    res.roi_count,
                    gpu_roi_mean,
                    res.roi_max
                );
                timings.push(StepTiming {
                    name: "GPU init",
                    ms: res.init_ms,
                });
                timings.push(StepTiming {
                    name: "GPU upload",
                    ms: res.upload_ms,
                });
                timings.push(StepTiming {
                    name: "GPU compute (cold)",
                    ms: res.dispatch_cold_ms,
                });
                timings.push(StepTiming {
                    name: "GPU compute (warm avg5)",
                    ms: res.dispatch_warm_ms,
                });
                timings.push(StepTiming {
                    name: "GPU stats readback (32B)",
                    ms: res.stats_readback_ms,
                });
                Some(res)
            }
            Err(err) => {
                println!("  GPU benchmark unavailable/failed: {err}");
                None
            }
        }
    };

    // 2g. Per-tile analysis CSV export
    if let Some(ref tiles_out) = cli.tiles_out {
        let t0 = Instant::now();
        let tile_cfg = tiles::TileConfig {
            width: raw.width,
            height: raw.height,
            g1_pos: layout.g1_pos,
            g2_pos: layout.g2_pos,
            black_g,
            clip_thresh,
        };
        let tile_stats = tiles::compute_tile_stats(data, &tile_cfg)?;
        tiles::write_tiles_csv(Path::new(tiles_out), &tile_stats)?;
        let tiles_ms = t0.elapsed().as_secs_f64() * 1000.0;
        println!(
            "[Step 7] Tile export: {} tiles -> {} in {:.2} ms",
            tile_stats.len(),
            tiles_out,
            tiles_ms
        );
        timings.push(StepTiming {
            name: "Tile export",
            ms: tiles_ms,
        });
    }

    let total_ms = total_start.elapsed().as_secs_f64() * 1000.0;
    println!();
    println!("=== Summary ===");
    println!("{:<28} | {:>10}", "Step", "Time (ms)");
    println!("{:-<28}-+-{:-<10}", "", "");
    for step in &timings {
        println!("{:<28} | {:>10.2}", step.name, step.ms);
    }
    println!("{:-<28}-+-{:-<10}", "", "");
    println!("{:<28} | {:>10.2}", "Total wall-clock", total_ms);

    println!();
    println!("=== CPU (rayon) vs GPU (wgpu) Comparison ===");
    println!(
        "{:<42} | {:>10} | {:>12}",
        "Workload", "Time (ms)", "vs CPU"
    );
    println!("{:-<42}-+-{:-<10}-+-{:-<12}", "", "", "");
    println!(
        "{:<42} | {:>10.2} | {:>12}",
        "CPU (rayon) demosaic + peaking + clip", cpu_compute_total_ms, "1.00x"
    );
    if let Some(res) = &gpu_result {
        let gpu_first_frame_ms = res.upload_ms + res.dispatch_cold_ms + res.stats_readback_ms;
        let gpu_interactive_ms = res.dispatch_warm_ms + res.stats_readback_ms;
        let fmt_speedup = |gpu_ms: f64| -> String {
            if gpu_ms > 0.0 {
                format!("{:.2}x", cpu_compute_total_ms / gpu_ms)
            } else {
                "N/A".to_string()
            }
        };
        println!(
            "{:<42} | {:>10.2} | {:>12}",
            "GPU upload (RAW -> VRAM)", res.upload_ms, "-"
        );
        println!(
            "{:<42} | {:>10.2} | {:>12}",
            "GPU cold compute",
            res.dispatch_cold_ms,
            fmt_speedup(res.dispatch_cold_ms)
        );
        println!(
            "{:<42} | {:>10.2} | {:>12}",
            "GPU warm compute (avg 5)",
            res.dispatch_warm_ms,
            fmt_speedup(res.dispatch_warm_ms)
        );
        println!(
            "{:<42} | {:>10.2} | {:>12}",
            "GPU stats readback (32B)", res.stats_readback_ms, "-"
        );
        println!(
            "{:<42} | {:>10.2} | {:>12}",
            "GPU first frame (upload + cold + stats)",
            gpu_first_frame_ms,
            fmt_speedup(gpu_first_frame_ms)
        );
        println!(
            "{:<42} | {:>10.2} | {:>12}",
            "GPU interactive (warm + stats)",
            gpu_interactive_ms,
            fmt_speedup(gpu_interactive_ms)
        );
        println!(
            "{:<42} | {:>10.2} | {:>12}",
            "GPU full RGBA8 readback (staging copy)", res.full_readback_ms, "-"
        );
    } else if cli.no_gpu {
        println!(
            "{:<42} | {:>10} | {:>12}",
            "GPU (wgpu)", "skipped", "-"
        );
    } else {
        println!(
            "{:<42} | {:>10} | {:>12}",
            "GPU (wgpu)", "unavailable", "-"
        );
    }

    Ok(())
}

fn main() {
    if let Err(err) = run() {
        eprintln!("Error: {err}");
        process::exit(1);
    }
}
