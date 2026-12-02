use std::env;
use std::fs::{self, File};
use std::io::{BufWriter, Write};
use std::path::{Path, PathBuf};
use std::process;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::time::Instant;

use rawler::decoders::RawDecodeParams;
use rawler::rawsource::RawSource;
use rawler::RawImageData;
use rayon::prelude::*;

use rawpicker::black_level_fix::{self, BlackLevelFixResult};
use rawpicker::focus::{
    analyze_image, compute_reference_stats, parse_groups_tsv, rank_groups, AfBox, BayerLayout,
    FocusAnalysis, FocusParams, GroupFileEntry, GroupFileResult, Order, PairwiseComparisonRow,
    ReferenceStats, RegionState, DEFAULT_SIGMA_SCALE,
};
use rawpicker::focus_gpu::{FocusGpuEngine, FocusGpuTiming};

struct CliArgs {
    manifest: PathBuf,
    out_dir: PathBuf,
    groups: Option<PathBuf>,
    order: Order,
    gate_k: Option<f64>,
    gate_n_min: Option<u32>,
    force_equalize: bool,
    z_low: Option<f64>,
    sigma_scale: f64,
    gpu: bool,
    bl_fix: bool,
}

struct ManifestRow {
    raw_fields: Vec<String>,
    file_path: String,
    af_box: Option<AfBox>,
}

fn print_usage(program: &str) {
    eprintln!(
        "Usage: {program} --manifest <manifest.tsv> --out <dir> [--groups <groups.tsv>] [--order L|G] [--gate-k <f64>] [--gate-nmin <u32>] [--force-equalize] [--z-low <f64>] [--sigma-scale <f64>] [--gpu] [--no-bl-fix]"
    );
}

fn parse_order(s: &str) -> Result<Order, String> {
    match s.trim() {
        "L" | "l" => Ok(Order::L),
        "G" | "g" => Ok(Order::G),
        other => Err(format!("Invalid --order '{other}': expected L or G")),
    }
}

fn parse_args() -> Result<CliArgs, String> {
    let mut args = env::args();
    let program = args.next().unwrap_or_else(|| "focus_map".to_string());

    let mut manifest: Option<PathBuf> = None;
    let mut out_dir: Option<PathBuf> = None;
    let mut groups: Option<PathBuf> = None;
    let mut order = Order::L;
    let mut order_set = false;
    let mut gate_k: Option<f64> = None;
    let mut gate_n_min: Option<u32> = None;
    let mut force_equalize = false;
    let mut z_low: Option<f64> = None;
    let mut sigma_scale: f64 = DEFAULT_SIGMA_SCALE;
    let mut gpu = false;
    let mut bl_fix = true;

    while let Some(arg) = args.next() {
        if arg == "-h" || arg == "--help" {
            print_usage(&program);
            process::exit(0);
        } else if arg == "--manifest" {
            let v = args
                .next()
                .ok_or_else(|| "Missing value after --manifest".to_string())?;
            manifest = Some(PathBuf::from(v));
        } else if let Some(v) = arg.strip_prefix("--manifest=") {
            manifest = Some(PathBuf::from(v));
        } else if arg == "--out" {
            let v = args
                .next()
                .ok_or_else(|| "Missing value after --out".to_string())?;
            out_dir = Some(PathBuf::from(v));
        } else if let Some(v) = arg.strip_prefix("--out=") {
            out_dir = Some(PathBuf::from(v));
        } else if arg == "--groups" {
            let v = args
                .next()
                .ok_or_else(|| "Missing value after --groups".to_string())?;
            groups = Some(PathBuf::from(v));
        } else if let Some(v) = arg.strip_prefix("--groups=") {
            groups = Some(PathBuf::from(v));
        } else if arg == "--order" {
            let v = args
                .next()
                .ok_or_else(|| "Missing value after --order".to_string())?;
            order = parse_order(&v)?;
            order_set = true;
        } else if let Some(v) = arg.strip_prefix("--order=") {
            order = parse_order(v)?;
            order_set = true;
        } else if arg == "--gate-k" {
            let v = args
                .next()
                .ok_or_else(|| "Missing value after --gate-k".to_string())?;
            gate_k = Some(
                v.trim()
                    .parse::<f64>()
                    .map_err(|_| format!("Invalid --gate-k '{v}'"))?,
            );
        } else if let Some(v) = arg.strip_prefix("--gate-k=") {
            gate_k = Some(
                v.trim()
                    .parse::<f64>()
                    .map_err(|_| format!("Invalid --gate-k '{v}'"))?,
            );
        } else if arg == "--gate-nmin" {
            let v = args
                .next()
                .ok_or_else(|| "Missing value after --gate-nmin".to_string())?;
            gate_n_min = Some(
                v.trim()
                    .parse::<u32>()
                    .map_err(|_| format!("Invalid --gate-nmin '{v}'"))?,
            );
        } else if let Some(v) = arg.strip_prefix("--gate-nmin=") {
            gate_n_min = Some(
                v.trim()
                    .parse::<u32>()
                    .map_err(|_| format!("Invalid --gate-nmin '{v}'"))?,
            );
        } else if arg == "--force-equalize" {
            force_equalize = true;
        } else if arg == "--z-low" {
            let v = args
                .next()
                .ok_or_else(|| "Missing value after --z-low".to_string())?;
            z_low = Some(
                v.trim()
                    .parse::<f64>()
                    .map_err(|_| format!("Invalid --z-low '{v}'"))?,
            );
        } else if let Some(v) = arg.strip_prefix("--z-low=") {
            z_low = Some(
                v.trim()
                    .parse::<f64>()
                    .map_err(|_| format!("Invalid --z-low '{v}'"))?,
            );
        } else if arg == "--sigma-scale" {
            let v = args
                .next()
                .ok_or_else(|| "Missing value after --sigma-scale".to_string())?;
            sigma_scale = v
                .trim()
                .parse::<f64>()
                .map_err(|_| format!("Invalid --sigma-scale '{v}'"))?;
        } else if let Some(v) = arg.strip_prefix("--sigma-scale=") {
            sigma_scale = v
                .trim()
                .parse::<f64>()
                .map_err(|_| format!("Invalid --sigma-scale '{v}'"))?;
        } else if arg == "--gpu" {
            gpu = true;
        } else if arg == "--no-bl-fix" {
            bl_fix = false;
        } else {
            return Err(format!("Unknown argument '{arg}'"));
        }
    }

    let manifest = manifest.ok_or_else(|| "Missing required --manifest <manifest.tsv>".to_string())?;
    let out_dir = out_dir.ok_or_else(|| "Missing required --out <dir>".to_string())?;
    if let Some(k) = gate_k {
        if !k.is_finite() || k <= 0.0 {
            return Err(format!("--gate-k must be positive finite, got {k}"));
        }
    }
    if let Some(n) = gate_n_min {
        if n == 0 {
            return Err("--gate-nmin must be >= 1".to_string());
        }
    }
    if let Some(zl) = z_low {
        if !zl.is_finite() || zl < 0.0 {
            return Err(format!("--z-low must be non-negative finite, got {zl}"));
        }
    }
    if !sigma_scale.is_finite() || sigma_scale < 0.0 {
        return Err(format!(
            "--sigma-scale must be non-negative finite, got {sigma_scale}"
        ));
    }

    if gpu && !order_set {
        order = Order::G;
    }
    if gpu && order != Order::G {
        return Err("--gpu supports only --order G".to_string());
    }

    Ok(CliArgs {
        manifest,
        out_dir,
        groups,
        order,
        gate_k,
        gate_n_min,
        force_equalize,
        z_low,
        sigma_scale,
        gpu,
        bl_fix,
    })
}

fn parse_optional_f64(s: &str) -> Option<f64> {
    let t = s.trim();
    if t.is_empty() || t.eq_ignore_ascii_case("na") || t.eq_ignore_ascii_case("none") || t == "-" {
        return None;
    }
    t.parse::<f64>().ok().filter(|v| v.is_finite())
}

fn read_manifest(path: &Path) -> Result<(Vec<String>, Vec<ManifestRow>), String> {
    let content = fs::read_to_string(path)
        .map_err(|e| format!("Failed to read manifest '{}': {e}", path.display()))?;
    let mut lines = content.lines().filter(|l| !l.trim().is_empty());

    let header_line = lines
        .next()
        .ok_or_else(|| format!("Manifest '{}' is empty", path.display()))?;
    let headers: Vec<String> = header_line.split('\t').map(|s| s.to_string()).collect();

    let find_col = |name: &str| -> Result<usize, String> {
        headers
            .iter()
            .position(|h| h.trim() == name)
            .ok_or_else(|| format!("Manifest '{}' missing required column '{name}'", path.display()))
    };

    let idx_file = find_col("file")?;
    let idx_x = find_col("af_x")?;
    let idx_y = find_col("af_y")?;
    let idx_w = find_col("af_w")?;
    let idx_h = find_col("af_h")?;

    let mut rows = Vec::new();
    for (line_no, line) in lines.enumerate() {
        let mut fields: Vec<String> = line.split('\t').map(|s| s.to_string()).collect();
        if fields.len() < headers.len() {
            fields.resize(headers.len(), String::new());
        } else if fields.len() > headers.len() {
            return Err(format!(
                "Manifest line {} has {} columns, expected {}",
                line_no + 2,
                fields.len(),
                headers.len()
            ));
        }

        let file_path = fields[idx_file].trim().to_string();
        if file_path.is_empty() {
            return Err(format!("Manifest line {} has empty 'file' column", line_no + 2));
        }

        let af_box = match (
            parse_optional_f64(&fields[idx_x]),
            parse_optional_f64(&fields[idx_y]),
            parse_optional_f64(&fields[idx_w]),
            parse_optional_f64(&fields[idx_h]),
        ) {
            (Some(cx), Some(cy), Some(w), Some(h)) if w > 0.0 && h > 0.0 => {
                Some(AfBox { cx, cy, w, h })
            }
            _ => None,
        };

        rows.push(ManifestRow {
            raw_fields: fields,
            file_path,
            af_box,
        });
    }

    Ok((headers, rows))
}

fn detect_bayer_layout(cfa: &rawler::cfa::CFA) -> Result<BayerLayout, String> {
    if cfa.width != 2 || cfa.height != 2 {
        return Err(format!(
            "Unsupported CFA dimensions {}x{} (expected 2x2 Bayer)",
            cfa.width, cfa.height
        ));
    }

    let mut r = None;
    let mut b = None;
    let mut g = Vec::with_capacity(2);

    for dy in 0..2 {
        for dx in 0..2 {
            match cfa.color_at(dy, dx) {
                0 => r = Some((dx, dy)),
                1 => g.push((dx, dy)),
                2 => b = Some((dx, dy)),
                other => {
                    return Err(format!(
                        "Unsupported CFA color index {other} at ({dx},{dy}) in '{cfa}'"
                    ));
                }
            }
        }
    }

    let r = r.ok_or_else(|| format!("CFA '{cfa}' is missing Red channel"))?;
    let b = b.ok_or_else(|| format!("CFA '{cfa}' is missing Blue channel"))?;
    if g.len() != 2 {
        return Err(format!("CFA '{cfa}' expected 2 Green pixels, found {}", g.len()));
    }

    let layout = BayerLayout {
        r,
        g1: g[0],
        g2: g[1],
        b,
    };
    layout.validate()?;
    Ok(layout)
}

struct DecodedRaw {
    data: Vec<u16>,
    width: usize,
    height: usize,
    layout: BayerLayout,
    black: [f64; 4],
    white: [f64; 4],
    crop_area: Option<(usize, usize, usize, usize)>,
    bl_fix_result: BlackLevelFixResult,
}

fn decode_raw_for_focus(
    row: &ManifestRow,
    manifest_dir: Option<&Path>,
    bl_fix: bool,
) -> Result<DecodedRaw, String> {
    let direct_path = Path::new(&row.file_path);
    let resolved = if direct_path.exists() {
        direct_path.to_path_buf()
    } else if let Some(dir) = manifest_dir {
        let candidate = dir.join(direct_path);
        if candidate.exists() {
            candidate
        } else {
            direct_path.to_path_buf()
        }
    } else {
        direct_path.to_path_buf()
    };

    let bytes = fs::read(&resolved)
        .map_err(|e| format!("Failed to read '{}': {e}", resolved.display()))?;
    let rawfile = RawSource::new_from_slice(&bytes);
    let decoder =
        rawler::get_decoder(&rawfile).map_err(|e| format!("Decoder init failed: {e}"))?;
    let raw = decoder
        .raw_image(&rawfile, &RawDecodeParams::default(), false)
        .map_err(|e| format!("RAW decode failed: {e}"))?;

    let width = raw.width;
    let height = raw.height;
    let cpp = raw.cpp;
    let clean_make = raw.camera.clean_make.clone();
    let clean_model = raw.camera.clean_model.clone();
    let layout = detect_bayer_layout(&raw.camera.cfa)?;
    let black_opt = (!raw.blacklevel.levels.is_empty()).then(|| raw.blacklevel.as_bayer_array());
    let black_f32 = black_opt.unwrap_or([0.0; 4]);
    if raw.whitelevel.0.is_empty() {
        return Err("RAW metadata missing whitelevel".to_string());
    }
    let white_f32 = raw.whitelevel.as_bayer_array();
    let crop_area = raw.crop_area.map(|r| (r.p.x, r.p.y, r.d.w, r.d.h));

    let mut data = match raw.data {
        RawImageData::Integer(buf) => buf,
        RawImageData::Float(_) => {
            return Err("Expected RawImageData::Integer(u16), got Float".to_string());
        }
    };
    if cpp != 1 {
        return Err(format!("Expected cpp=1 Bayer data, got cpp={cpp}"));
    }

    let bl_fix_result = if bl_fix
        && rawpicker::meta::quirks::quirks_for(&clean_make, &clean_model).black_level_notch_fix
    {
        let bl = black_level_fix::green_black_level_or_default(black_opt, layout.g1, layout.g2);
        black_level_fix::fix_black_level_in_place(&mut data, width, height, bl)
    } else {
        BlackLevelFixResult::default()
    };

    let black = [
        black_f32[0] as f64,
        black_f32[1] as f64,
        black_f32[2] as f64,
        black_f32[3] as f64,
    ];
    let white = [
        white_f32[0] as f64,
        white_f32[1] as f64,
        white_f32[2] as f64,
        white_f32[3] as f64,
    ];

    Ok(DecodedRaw {
        data,
        width,
        height,
        layout,
        black,
        white,
        crop_area,
        bl_fix_result,
    })
}

fn process_one_file(
    row: &ManifestRow,
    manifest_dir: Option<&Path>,
    ref_stats: &ReferenceStats,
    params: &FocusParams,
    bl_fix: bool,
) -> Result<(FocusAnalysis, BlackLevelFixResult), String> {
    let raw = decode_raw_for_focus(row, manifest_dir, bl_fix)?;
    let an = analyze_image(
        &raw.data,
        raw.width,
        raw.height,
        raw.layout,
        raw.black,
        raw.white,
        raw.crop_area,
        row.af_box,
        ref_stats,
        params,
    )?;
    Ok((an, raw.bl_fix_result))
}

fn process_one_file_gpu(
    gpu_engine: &mut FocusGpuEngine,
    row: &ManifestRow,
    manifest_dir: Option<&Path>,
    ref_stats: &ReferenceStats,
    params: &FocusParams,
    bl_fix: bool,
) -> Result<(FocusAnalysis, FocusGpuTiming, BlackLevelFixResult), String> {
    let raw = decode_raw_for_focus(row, manifest_dir, bl_fix)?;
    let (an, timing) = gpu_engine.analyze_image_u16(
        &raw.data,
        raw.width,
        raw.height,
        raw.layout,
        raw.black,
        raw.white,
        raw.crop_area,
        row.af_box,
        ref_stats,
        params,
    )?;
    Ok((an, timing, raw.bl_fix_result))
}

fn fmt_opt_f64(v: Option<f64>, prec: usize) -> String {
    match v {
        Some(x) if x.is_finite() => format!("{x:.prec$}"),
        _ => "NA".to_string(),
    }
}

fn fmt_opt_usize(v: Option<usize>) -> String {
    match v {
        Some(x) => x.to_string(),
        None => "NA".to_string(),
    }
}

fn write_cells_csv(path: &Path, an: &FocusAnalysis, default_order: Order) -> Result<(), String> {
    let file =
        File::create(path).map_err(|e| format!("Failed to create '{}': {e}", path.display()))?;
    let mut w = BufWriter::new(file);

    writeln!(
        w,
        "cx,cy,x0,y0,textured,clumps,clip_px,n_R,\
        L_P0,L_SE0,L_z0,L_P1,L_SE1,L_z1,L_P2,L_SE2,L_z2,\
        G_P0,G_SE0,G_z0,G_P1,G_SE1,G_z1,G_P2,G_SE2,G_z2,\
        L_lnR0,L_se0,L_lnR1,L_se1,G_lnR0,G_se0,G_lnR1,G_se1,\
        frame_lnR,frame_se,frame_state,in_focus,\
        L_se_cov0,L_se_cov1,G_se_cov0,G_se_cov1,frame_se_cov"
    )
    .map_err(|e| format!("Write failed for '{}': {e}", path.display()))?;

    let frame = &an.frame[default_order.idx()];
    for (idx, c) in an.cells.iter().enumerate() {
        let frame_se_indep = frame
            .frame_pair
            .and_then(|kf| c.ratios[default_order.idx()][kf].se_lnr_indep);
        writeln!(
            w,
            "{},{},{},{},{},{},{},{},\
            {:.4},{:.4},{:.4},{:.4},{:.4},{:.4},{:.4},{:.4},{:.4},\
            {:.4},{:.4},{:.4},{:.4},{:.4},{:.4},{:.4},{:.4},{:.4},\
            {},{},{},{},{},{},{},{},\
            {},{},{},{},\
            {},{},{},{},{}",
            c.cx,
            c.cy,
            c.x0,
            c.y0,
            c.textured,
            c.clumps,
            c.clip_px,
            c.n_r,
            c.bands[0][0].p,
            c.bands[0][0].se,
            c.bands[0][0].z,
            c.bands[0][1].p,
            c.bands[0][1].se,
            c.bands[0][1].z,
            c.bands[0][2].p,
            c.bands[0][2].se,
            c.bands[0][2].z,
            c.bands[1][0].p,
            c.bands[1][0].se,
            c.bands[1][0].z,
            c.bands[1][1].p,
            c.bands[1][1].se,
            c.bands[1][1].z,
            c.bands[1][2].p,
            c.bands[1][2].se,
            c.bands[1][2].z,
            fmt_opt_f64(c.ratios[0][0].ln_r, 5),
            fmt_opt_f64(c.ratios[0][0].se_lnr_indep, 5),
            fmt_opt_f64(c.ratios[0][1].ln_r, 5),
            fmt_opt_f64(c.ratios[0][1].se_lnr_indep, 5),
            fmt_opt_f64(c.ratios[1][0].ln_r, 5),
            fmt_opt_f64(c.ratios[1][0].se_lnr_indep, 5),
            fmt_opt_f64(c.ratios[1][1].ln_r, 5),
            fmt_opt_f64(c.ratios[1][1].se_lnr_indep, 5),
            fmt_opt_f64(frame.cell_frame_ln_r[idx], 5),
            fmt_opt_f64(frame_se_indep, 5),
            frame.cell_frame_state[idx].label(),
            frame.cell_in_focus[idx],
            fmt_opt_f64(c.ratios[0][0].se_lnr_cov, 5),
            fmt_opt_f64(c.ratios[0][1].se_lnr_cov, 5),
            fmt_opt_f64(c.ratios[1][0].se_lnr_cov, 5),
            fmt_opt_f64(c.ratios[1][1].se_lnr_cov, 5),
            fmt_opt_f64(frame.cell_frame_se[idx], 5)
        )
        .map_err(|e| format!("Write failed for '{}': {e}", path.display()))?;
    }

    w.flush()
        .map_err(|e| format!("Flush failed for '{}': {e}", path.display()))?;
    Ok(())
}

const CAVEAT_TEXT: &str =
    "frame map is relative to the sharpest content in this photo; not a depth-of-field map; cross-photo labels are provisional";

fn write_params_txt(
    path: &Path,
    params: &FocusParams,
    ref_stats: &ReferenceStats,
    cli: &CliArgs,
) -> Result<(), String> {
    let file =
        File::create(path).map_err(|e| format!("Failed to create '{}': {e}", path.display()))?;
    let mut w = BufWriter::new(file);

    let z_low_line = match cli.z_low {
        Some(zl) => format!("z_low={zl:.4}"),
        None => "z_low not set".to_string(),
    };
    let groups_line = match &cli.groups {
        Some(p) => format!("groups_file={}", p.display()),
        None => "groups_file=none".to_string(),
    };

    writeln!(w, "focus_map v1.1 parameters")
        .and_then(|_| writeln!(w, "caveat={CAVEAT_TEXT}"))
        .and_then(|_| {
            writeln!(
                w,
                "se_note=decisions use se_lnr_cov; legacy *_se columns are independent-band SE"
            )
        })
        .and_then(|_| writeln!(w, "{z_low_line}"))
        .and_then(|_| writeln!(w, "sigma_scale={:.4}", cli.sigma_scale))
        .and_then(|_| writeln!(w, "black_level_fix={}", if cli.bl_fix { "on" } else { "off" }))
        .and_then(|_| writeln!(w, "{groups_line}"))
        .and_then(|_| writeln!(w, "default_order={}", params.default_order.label()))
        .and_then(|_| writeln!(w, "alt_order={}", params.default_order.other().label()))
        .and_then(|_| writeln!(w, "tile_cells={}", params.tile_cells))
        .and_then(|_| writeln!(w, "cell_size_half_res={}", params.cell_size_half_res))
        .and_then(|_| writeln!(w, "pre_fit_clip_margin={:.2}", params.pre_fit_clip_margin))
        .and_then(|_| writeln!(w, "clip_margin_sigma={:.2}", params.clip_margin_sigma))
        .and_then(|_| writeln!(w, "b1_sigma={:.3}", params.b1_sigma))
        .and_then(|_| writeln!(w, "b2_sigma={:.3}", params.b2_sigma))
        .and_then(|_| writeln!(w, "r_max={}", params.r_max))
        .and_then(|_| writeln!(w, "gate_sigma={:.3}", params.gate_sigma))
        .and_then(|_| writeln!(w, "gate_k={:.4}", params.gate_k))
        .and_then(|_| writeln!(w, "gate_n_min={}", params.gate_n_min))
        .and_then(|_| writeln!(w, "gate_dilate_r={}", params.gate_dilate_r))
        .and_then(|_| writeln!(w, "force_equalize={}", params.force_equalize))
        .and_then(|_| writeln!(w, "z_thresh={:.2}", params.z_thresh))
        .and_then(|_| writeln!(w, "frame_min_valid_cells={}", params.frame_min_valid_cells))
        .and_then(|_| writeln!(w, "mc_images={}", params.mc_images))
        .and_then(|_| writeln!(w, "mc_size={}", params.mc_size))
        .and_then(|_| writeln!(w, "s_analytic={:.8}", ref_stats.s_analytic))
        .and_then(|_| {
            writeln!(
                w,
                "n_k_L=[{:.8}, {:.8}, {:.8}]",
                ref_stats.n_k[0][0], ref_stats.n_k[0][1], ref_stats.n_k[0][2]
            )
        })
        .and_then(|_| {
            writeln!(
                w,
                "n_k_L_analytic=[{:.8}, {:.8}, {:.8}]",
                ref_stats.n_k_analytic[0][0],
                ref_stats.n_k_analytic[0][1],
                ref_stats.n_k_analytic[0][2]
            )
        })
        .and_then(|_| {
            writeln!(
                w,
                "c_k_L=[{:.6}, {:.6}, {:.6}]",
                ref_stats.c_k[0][0], ref_stats.c_k[0][1], ref_stats.c_k[0][2]
            )
        })
        .and_then(|_| {
            writeln!(
                w,
                "rho0_k_L=[{:.6}, {:.6}]",
                ref_stats.rho0_k[0][0], ref_stats.rho0_k[0][1]
            )
        })
        .and_then(|_| {
            writeln!(
                w,
                "n_k_G=[{:.8}, {:.8}, {:.8}]",
                ref_stats.n_k[1][0], ref_stats.n_k[1][1], ref_stats.n_k[1][2]
            )
        })
        .and_then(|_| {
            writeln!(
                w,
                "n_k_G_analytic=[{:.8}, {:.8}, {:.8}]",
                ref_stats.n_k_analytic[1][0],
                ref_stats.n_k_analytic[1][1],
                ref_stats.n_k_analytic[1][2]
            )
        })
        .and_then(|_| {
            writeln!(
                w,
                "c_k_G=[{:.6}, {:.6}, {:.6}]",
                ref_stats.c_k[1][0], ref_stats.c_k[1][1], ref_stats.c_k[1][2]
            )
        })
        .and_then(|_| {
            writeln!(
                w,
                "rho0_k_G=[{:.6}, {:.6}]",
                ref_stats.rho0_k[1][0], ref_stats.rho0_k[1][1]
            )
        })
        .map_err(|e| format!("Failed to write '{}': {e}", path.display()))?;

    w.flush()
        .map_err(|e| format!("Failed to flush '{}': {e}", path.display()))?;
    Ok(())
}

fn format_order_cols(
    an: Option<&FocusAnalysis>,
    grp_res: &GroupFileResult,
    order: Order,
) -> Vec<String> {
    let Some(an) = an else {
        let mut cols = vec!["NA".to_string(); 15];
        cols.extend(vec![String::new(); 6]);
        return cols;
    };
    let oi = order.idx();
    let fr = &an.frame[oi];
    let af = &an.af[oi];
    let agg = &af.aggregate;

    let bbox_str = match fr.in_focus_bbox {
        Some((x, y, w, h)) => format!("{x},{y},{w},{h}"),
        None => "NA".to_string(),
    };
    let cent_str = match fr.in_focus_centroid {
        Some((cx, cy)) => format!("{cx:.1},{cy:.1}"),
        None => "NA".to_string(),
    };

    let (kc_str, c_lnr, c_se, c_p75, c_rank, c_grp) =
        match (grp_res.rank, grp_res.common_pair) {
            (Some(rank), Some(kc)) => {
                let lnr_s = match grp_res.state {
                    RegionState::Detected => fmt_opt_f64(grp_res.common_ln_r, 5),
                    _ => grp_res.state.label().to_string(),
                };
                (
                    kc.to_string(),
                    lnr_s,
                    fmt_opt_f64(grp_res.common_se_indep, 5),
                    fmt_opt_f64(grp_res.common_p75_ln_r, 5),
                    rank.to_string(),
                    fmt_opt_usize(grp_res.tie_group),
                )
            }
            _ => (
                String::new(),
                String::new(),
                String::new(),
                String::new(),
                String::new(),
                String::new(),
            ),
        };

    let af_lnr_str = match agg.state {
        RegionState::Detected => fmt_opt_f64(agg.ln_r, 5),
        _ => agg.state.label().to_string(),
    };
    let af_p75_str = match af.p75_state {
        RegionState::Detected => fmt_opt_f64(af.p75_ln_r, 5),
        _ => af.p75_state.label().to_string(),
    };

    vec![
        fmt_opt_usize(fr.frame_pair),
        fr.in_focus_cells.to_string(),
        bbox_str,
        cent_str,
        fr.af_overlap.to_string(),
        fmt_opt_usize(agg.pair),
        agg.state.label().to_string(),
        af_lnr_str,
        fmt_opt_f64(agg.se_lnr_indep, 5),
        fmt_opt_f64(agg.z_k, 3),
        fmt_opt_f64(agg.z_k1, 3),
        af_p75_str,
        af.p75_state.label().to_string(),
        format!("{:.4}", af.detected_frac),
        format!("{:.4}", agg.clipped_frac),
        kc_str,
        c_lnr,
        c_se,
        c_p75,
        c_rank,
        c_grp,
    ]
}

fn format_v11_cols(an: Option<&FocusAnalysis>, grp_res: &GroupFileResult, order: Order) -> Vec<String> {
    let group_str = grp_res.group.clone().unwrap_or_default();
    let reason_str = grp_res
        .rank_reason
        .map(|r| r.label().to_string())
        .unwrap_or_default();
    let tie_label_str = grp_res.grp_tie_label.clone().unwrap_or_default();

    let Some(an) = an else {
        return vec![
            group_str,
            reason_str,
            tie_label_str,
            "NA".to_string(),
            "NA".to_string(),
            "NA".to_string(),
            "NA".to_string(),
            "NA".to_string(),
            "NA".to_string(),
            "NA".to_string(),
            "NA".to_string(),
            "NA".to_string(),
            "NA".to_string(),
        ];
    };

    let af = &an.af[order.idx()];
    let agg = &af.aggregate;
    let clamped_str = if agg.se_lnr_cov.is_some() {
        agg.se_cov_clamped.to_string()
    } else {
        "NA".to_string()
    };
    let jk_flag_str = if af.jk_insufficient {
        "jk_insufficient".to_string()
    } else {
        String::new()
    };

    vec![
        group_str,
        reason_str,
        tie_label_str,
        fmt_opt_f64(agg.se_lnr_indep, 5),
        fmt_opt_f64(agg.se_lnr_cov, 5),
        clamped_str,
        fmt_opt_f64(af.sigma_jk, 5),
        fmt_opt_f64(af.se_tot_photo, 5),
        jk_flag_str,
        fmt_opt_f64(af.mean_level_dn, 2),
        fmt_opt_f64(af.z_k1, 3),
        af.low_snr.to_string(),
        af.af_clipped_warn.to_string(),
    ]
}

fn write_pairs_tsv(path: &Path, pairs: &[PairwiseComparisonRow]) -> Result<(), String> {
    let file =
        File::create(path).map_err(|e| format!("Failed to create '{}': {e}", path.display()))?;
    let mut w = BufWriter::new(file);

    writeln!(
        w,
        "group\tfile_i\tfile_j\tlnR_i\tlnR_j\tdlnR\tse_tot_pair\tlabel"
    )
    .map_err(|e| format!("Failed to write '{}': {e}", path.display()))?;

    for p in pairs {
        writeln!(
            w,
            "{}\t{}\t{}\t{}\t{}\t{}\t{}\t{}",
            p.group,
            p.file_i,
            p.file_j,
            fmt_opt_f64(p.ln_r_i, 5),
            fmt_opt_f64(p.ln_r_j, 5),
            fmt_opt_f64(p.dln_r, 5),
            fmt_opt_f64(p.se_tot_pair, 5),
            p.label
        )
        .map_err(|e| format!("Failed to write '{}': {e}", path.display()))?;
    }

    w.flush()
        .map_err(|e| format!("Failed to flush '{}': {e}", path.display()))?;
    Ok(())
}

fn run() -> Result<(), String> {
    let cli = parse_args()?;
    fs::create_dir_all(&cli.out_dir)
        .map_err(|e| format!("Failed to create output dir '{}': {e}", cli.out_dir.display()))?;

    let (headers, rows) = read_manifest(&cli.manifest)?;
    let manifest_dir = cli.manifest.parent();

    let groups_map: Option<std::collections::BTreeMap<String, GroupFileEntry>> = match &cli.groups
    {
        Some(path) => {
            let content = fs::read_to_string(path)
                .map_err(|e| format!("Failed to read groups file '{}': {e}", path.display()))?;
            Some(parse_groups_tsv(&content)?)
        }
        None => None,
    };

    let mut params = FocusParams::default();
    params.default_order = cli.order;
    if let Some(k) = cli.gate_k {
        params.gate_k = k;
    }
    if let Some(n) = cli.gate_n_min {
        params.gate_n_min = n;
    }
    params.force_equalize = cli.force_equalize;
    if let Some(zl) = cli.z_low {
        params.z_low = zl;
    }

    let ref_stats = compute_reference_stats(&params)?;
    write_params_txt(&cli.out_dir.join("params.txt"), &params, &ref_stats, &cli)?;

    let total = rows.len();
    let results: Vec<Result<(FocusAnalysis, BlackLevelFixResult), String>> = if cli.gpu {
        let mut gpu_engine =
            FocusGpuEngine::new().map_err(|e| format!("GPU engine init failed: {e}"))?;
        println!("GPU adapter: {}", gpu_engine.adapter_info());
        let mut out = Vec::with_capacity(total);
        for (i, row) in rows.iter().enumerate() {
            let idx = i + 1;
            let t0 = Instant::now();
            let res = process_one_file_gpu(
                &mut gpu_engine,
                row,
                manifest_dir,
                &ref_stats,
                &params,
                cli.bl_fix,
            );
            let ms = t0.elapsed().as_secs_f64() * 1000.0;
            match res {
                Ok((an, timing, bl_res)) => {
                    let clamped_note = if an.af[cli.order.idx()].aggregate.se_cov_clamped {
                        " [se_cov clamped]"
                    } else {
                        ""
                    };
                    println!(
                        "[{idx}/{total}] {}: ok ({ms:.1} ms; gpu upload_ms={:.2} compute_ms={:.2} readback_ms={:.2} noise_fit_ms={:.2} finalize_ms={:.2}){clamped_note}",
                        row.file_path,
                        timing.upload_ms,
                        timing.compute_ms,
                        timing.readback_ms,
                        timing.noise_fit_ms,
                        timing.finalize_ms
                    );
                    out.push(Ok((an, bl_res)));
                }
                Err(err) => {
                    println!("[{idx}/{total}] {}: ERR ({err}) ({ms:.1} ms)", row.file_path);
                    out.push(Err(err));
                }
            }
        }
        out
    } else {
        let done_counter = AtomicUsize::new(0);
        rows.par_iter()
            .map(|row| {
                let t0 = Instant::now();
                let res = process_one_file(row, manifest_dir, &ref_stats, &params, cli.bl_fix);
                let ms = t0.elapsed().as_secs_f64() * 1000.0;
                let idx = done_counter.fetch_add(1, Ordering::Relaxed) + 1;
                match &res {
                    Ok((an, _)) => {
                        let clamped_note = if an.af[cli.order.idx()].aggregate.se_cov_clamped {
                            " [se_cov clamped]"
                        } else {
                            ""
                        };
                        println!("[{idx}/{total}] {}: ok ({ms:.1} ms){clamped_note}", row.file_path);
                    }
                    Err(err) => {
                        println!("[{idx}/{total}] {}: ERR ({err}) ({ms:.1} ms)", row.file_path)
                    }
                }
                res
            })
            .collect()
    };

    let mut n_ok = 0usize;
    let mut n_err = 0usize;
    for (row, res) in rows.iter().zip(results.iter()) {
        match res {
            Ok((an, _)) => {
                n_ok += 1;
                let stem = Path::new(&row.file_path)
                    .file_stem()
                    .and_then(|s| s.to_str())
                    .unwrap_or("image");
                let csv_path = cli.out_dir.join(format!("{stem}.cells.csv"));
                write_cells_csv(&csv_path, an, cli.order)?;
            }
            Err(_) => n_err += 1,
        }
    }

    let file_names: Vec<String> = rows.iter().map(|r| r.file_path.clone()).collect();
    let opt_refs: Vec<Option<&FocusAnalysis>> = results
        .iter()
        .map(|r| r.as_ref().ok().map(|(an, _)| an))
        .collect();
    let grp_main = rank_groups(
        &file_names,
        &opt_refs,
        groups_map.as_ref(),
        cli.order,
        cli.sigma_scale,
    );
    let grp_alt = rank_groups(
        &file_names,
        &opt_refs,
        groups_map.as_ref(),
        cli.order.other(),
        cli.sigma_scale,
    );

    write_pairs_tsv(&cli.out_dir.join("pairs.tsv"), &grp_main.pairs)?;

    // Write summary.tsv.
    let summary_path = cli.out_dir.join("summary.tsv");
    let summary_file = File::create(&summary_path)
        .map_err(|e| format!("Failed to create '{}': {e}", summary_path.display()))?;
    let mut sw = BufWriter::new(summary_file);

    writeln!(sw, "# {CAVEAT_TEXT}")
        .map_err(|e| format!("Failed to write '{}': {e}", summary_path.display()))?;

    let mut out_headers = headers.clone();
    out_headers.extend(
        [
            "status",
            "noise_fit",
            "a",
            "b",
            "se_a",
            "se_b",
            "eps",
            "se_eps",
            "equalized",
            "s_emp_ratio",
            "noise_model_suspect",
            "frame_pair",
            "in_focus_cells",
            "in_focus_bbox",
            "in_focus_centroid",
            "af_overlap",
            "af_pair",
            "af_state",
            "af_lnR",
            "af_se",
            "af_zk",
            "af_zk1",
            "af_p75_lnR",
            "af_p75_state",
            "af_detected_frac",
            "af_clipped_frac",
            "common_pair",
            "common_lnR",
            "common_se",
            "common_p75_lnR",
            "rank",
            "tie_group",
            "frame_pair_alt",
            "in_focus_cells_alt",
            "in_focus_bbox_alt",
            "in_focus_centroid_alt",
            "af_overlap_alt",
            "af_pair_alt",
            "af_state_alt",
            "af_lnR_alt",
            "af_se_alt",
            "af_zk_alt",
            "af_zk1_alt",
            "af_p75_lnR_alt",
            "af_p75_state_alt",
            "af_detected_frac_alt",
            "af_clipped_frac_alt",
            "common_pair_alt",
            "common_lnR_alt",
            "common_se_alt",
            "common_p75_lnR_alt",
            "rank_alt",
            "tie_group_alt",
            "group",
            "rank_reason",
            "grp_tie_label",
            "se_lnr_indep",
            "se_lnr_cov",
            "se_cov_clamped",
            "sigma_jk",
            "se_tot",
            "jk_flag",
            "af_mean_dn",
            "af_z_k1",
            "low_snr",
            "af_clipped_warn",
            "bl_fix_applied",
            "bl_fix_pixels",
            "bl_fix_thresholds",
        ]
        .iter()
        .map(|s| (*s).to_string()),
    );
    writeln!(sw, "{}", out_headers.join("\t"))
        .map_err(|e| format!("Failed to write '{}': {e}", summary_path.display()))?;

    for (idx, (row, res)) in rows.iter().zip(results.iter()).enumerate() {
        let mut cols = row.raw_fields.clone();
        match res {
            Ok((an, bl_res)) => {
                cols.push("ok".to_string());
                cols.push(an.noise_fit.kind.label().to_string());
                cols.push(format!("{:.6}", an.noise_fit.a));
                cols.push(format!("{:.4}", an.noise_fit.b));
                cols.push(format!("{:.6}", an.noise_fit.se_a));
                cols.push(format!("{:.4}", an.noise_fit.se_b));
                cols.push(format!("{:.6}", an.mismatch.eps));
                cols.push(format!("{:.6}", an.mismatch.se_eps));
                cols.push(an.mismatch.equalized.to_string());
                cols.push(fmt_opt_f64(an.gate.s_ratio, 4));
                cols.push(an.gate.noise_model_suspect.to_string());
                cols.extend(format_order_cols(Some(an), &grp_main.files[idx], cli.order));
                cols.extend(format_order_cols(
                    Some(an),
                    &grp_alt.files[idx],
                    cli.order.other(),
                ));
                cols.extend(format_v11_cols(Some(an), &grp_main.files[idx], cli.order));
                cols.push(bl_res.applied.to_string());
                cols.push(bl_res.pixels_fixed.to_string());
                cols.push(format!(
                    "{},{},{},{}",
                    bl_res.thresholds[0],
                    bl_res.thresholds[1],
                    bl_res.thresholds[2],
                    bl_res.thresholds[3]
                ));
            }
            Err(err) => {
                let sanitized = err.replace(['\t', '\n', '\r'], " ");
                cols.push(format!("error: {sanitized}"));
                cols.extend(vec!["NA".to_string(); 10]);
                cols.extend(format_order_cols(None, &grp_main.files[idx], cli.order));
                cols.extend(format_order_cols(
                    None,
                    &grp_alt.files[idx],
                    cli.order.other(),
                ));
                cols.extend(format_v11_cols(None, &grp_main.files[idx], cli.order));
                cols.push("NA".to_string());
                cols.push("NA".to_string());
                cols.push("NA".to_string());
            }
        }
        writeln!(sw, "{}", cols.join("\t"))
            .map_err(|e| format!("Failed to write '{}': {e}", summary_path.display()))?;
    }

    sw.flush()
        .map_err(|e| format!("Failed to flush '{}': {e}", summary_path.display()))?;

    println!("done: {n_ok} ok, {n_err} errors");
    Ok(())
}

fn main() {
    if let Err(err) = run() {
        eprintln!("Error: {err}");
        process::exit(1);
    }
}
