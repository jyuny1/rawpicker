use std::fs::File;
use std::io::{BufWriter, Write};
use std::path::Path;

use rayon::prelude::*;

pub const TILE_SIZE: usize = 128;

pub struct TileConfig {
    pub width: usize,
    pub height: usize,
    pub g1_pos: (usize, usize),
    pub g2_pos: (usize, usize),
    pub black_g: f32,
    pub clip_thresh: u16,
}

pub struct TileStats {
    pub tx: usize,
    pub ty: usize,
    pub x0: usize,
    pub y0: usize,
    pub w: usize,
    pub h: usize,
    pub cells: usize,
    pub g_mean: f32,
    pub g_std: f32,
    pub g_p05: f32,
    pub g_p95: f32,
    pub noise_sigma: f32,
    pub lap_mean: f32,
    pub lap_p90: f32,
    pub clip_frac: f32,
}

fn percentile_sorted(sorted: &[f32], p: f32) -> f32 {
    if sorted.is_empty() {
        return 0.0;
    }
    if sorted.len() == 1 {
        return sorted[0];
    }
    let idx = p.clamp(0.0, 1.0) * (sorted.len() - 1) as f32;
    let lo = idx.floor() as usize;
    let hi = idx.ceil() as usize;
    let frac = idx - lo as f32;
    sorted[lo] * (1.0 - frac) + sorted[hi] * frac
}

pub fn compute_tile_stats(data: &[u16], cfg: &TileConfig) -> Result<Vec<TileStats>, String> {
    if cfg.width == 0 || cfg.height == 0 {
        return Err(format!(
            "Invalid image dimensions for tile export: {}x{}",
            cfg.width, cfg.height
        ));
    }
    let required = cfg
        .width
        .checked_mul(cfg.height)
        .ok_or_else(|| "Image dimensions overflow buffer size".to_string())?;
    if data.len() < required {
        return Err(format!(
            "RAW buffer too small for tile export: {} < {}",
            data.len(),
            required
        ));
    }

    let tiles_x = cfg.width.div_ceil(TILE_SIZE);
    let tiles_y = cfg.height.div_ceil(TILE_SIZE);

    let width = cfg.width;
    let height = cfg.height;
    let black_g = cfg.black_g;
    let clip_thresh = cfg.clip_thresh;
    let (g1y, g1x) = cfg.g1_pos;
    let (g2y, g2x) = cfg.g2_pos;

    let rows: Vec<Vec<TileStats>> = (0..tiles_y)
        .into_par_iter()
        .map(|ty| {
            let y0 = ty * TILE_SIZE;
            let h = (height - y0).min(TILE_SIZE);
            let cells_y = h / 2;

            let mut row_tiles = Vec::with_capacity(tiles_x);
            let max_cells = (TILE_SIZE / 2) * (TILE_SIZE / 2);
            let mut g_avgs = Vec::with_capacity(max_cells);
            let mut d_vals = Vec::with_capacity(max_cells);
            let mut lap_vals = Vec::with_capacity(max_cells * 2);

            for tx in 0..tiles_x {
                let x0 = tx * TILE_SIZE;
                let w = (width - x0).min(TILE_SIZE);
                let cells_x = w / 2;
                let cells = cells_x * cells_y;

                if cells == 0 {
                    row_tiles.push(TileStats {
                        tx,
                        ty,
                        x0,
                        y0,
                        w,
                        h,
                        cells: 0,
                        g_mean: 0.0,
                        g_std: 0.0,
                        g_p05: 0.0,
                        g_p95: 0.0,
                        noise_sigma: 0.0,
                        lap_mean: 0.0,
                        lap_p90: 0.0,
                        clip_frac: 0.0,
                    });
                    continue;
                }

                g_avgs.clear();
                d_vals.clear();
                lap_vals.clear();

                let mut g_sum = 0.0_f64;
                let mut lap_sum = 0.0_f64;
                let mut clipped_samples = 0_usize;

                for iy in 0..cells_y {
                    let cy = y0 + iy * 2;
                    let row0 = &data[cy * width..cy * width + width];
                    let row1 = &data[(cy + 1) * width..(cy + 1) * width + width];
                    let row_pair = [row0, row1];

                    for ix in 0..cells_x {
                        let cx = x0 + ix * 2;

                        let s00 = row0[cx];
                        let s01 = row0[cx + 1];
                        let s10 = row1[cx];
                        let s11 = row1[cx + 1];
                        clipped_samples += (s00 >= clip_thresh) as usize
                            + (s01 >= clip_thresh) as usize
                            + (s10 >= clip_thresh) as usize
                            + (s11 >= clip_thresh) as usize;

                        let g1_x = cx + g1x;
                        let g1_y = cy + g1y;
                        let g2_x = cx + g2x;
                        let g2_y = cy + g2y;

                        let g1 = (row_pair[g1y][g1_x] as f32 - black_g).max(0.0);
                        let g2 = (row_pair[g2y][g2_x] as f32 - black_g).max(0.0);

                        let g_avg = 0.5_f32 * (g1 + g2);
                        g_sum += g_avg as f64;
                        g_avgs.push(g_avg);
                        d_vals.push(g1 - g2);

                        if g1_x >= 1 && g1_x + 1 < width && g1_y >= 1 && g1_y + 1 < height {
                            let prev = &data[(g1_y - 1) * width..(g1_y - 1) * width + width];
                            let next = &data[(g1_y + 1) * width..(g1_y + 1) * width + width];
                            let tl = (prev[g1_x - 1] as f32 - black_g).max(0.0);
                            let tr = (prev[g1_x + 1] as f32 - black_g).max(0.0);
                            let bl = (next[g1_x - 1] as f32 - black_g).max(0.0);
                            let br = (next[g1_x + 1] as f32 - black_g).max(0.0);
                            let lap = (4.0_f32 * g1 - (tl + tr + bl + br)).abs() * 0.25_f32;
                            lap_sum += lap as f64;
                            lap_vals.push(lap);
                        }

                        if g2_x >= 1 && g2_x + 1 < width && g2_y >= 1 && g2_y + 1 < height {
                            let prev = &data[(g2_y - 1) * width..(g2_y - 1) * width + width];
                            let next = &data[(g2_y + 1) * width..(g2_y + 1) * width + width];
                            let tl = (prev[g2_x - 1] as f32 - black_g).max(0.0);
                            let tr = (prev[g2_x + 1] as f32 - black_g).max(0.0);
                            let bl = (next[g2_x - 1] as f32 - black_g).max(0.0);
                            let br = (next[g2_x + 1] as f32 - black_g).max(0.0);
                            let lap = (4.0_f32 * g2 - (tl + tr + bl + br)).abs() * 0.25_f32;
                            lap_sum += lap as f64;
                            lap_vals.push(lap);
                        }
                    }
                }

                let g_mean_f64 = g_sum / cells as f64;
                let mut var_sum = 0.0_f64;
                for &v in &g_avgs {
                    let diff = v as f64 - g_mean_f64;
                    var_sum += diff * diff;
                }
                let g_mean = g_mean_f64 as f32;
                let g_std = (var_sum / cells as f64).sqrt() as f32;

                g_avgs.sort_unstable_by(f32::total_cmp);
                let g_p05 = percentile_sorted(&g_avgs, 0.05);
                let g_p95 = percentile_sorted(&g_avgs, 0.95);

                d_vals.sort_unstable_by(f32::total_cmp);
                let med_d = percentile_sorted(&d_vals, 0.5);
                for v in &mut d_vals {
                    *v = (*v - med_d).abs();
                }
                d_vals.sort_unstable_by(f32::total_cmp);
                let mad = percentile_sorted(&d_vals, 0.5);
                let noise_sigma = 1.4826_f32 * mad / std::f32::consts::SQRT_2;

                let (lap_mean, lap_p90) = if lap_vals.is_empty() {
                    (0.0_f32, 0.0_f32)
                } else {
                    let mean = (lap_sum / lap_vals.len() as f64) as f32;
                    lap_vals.sort_unstable_by(f32::total_cmp);
                    let p90 = percentile_sorted(&lap_vals, 0.90);
                    (mean, p90)
                };

                let clip_frac = (clipped_samples as f64 / (cells * 4) as f64) as f32;

                row_tiles.push(TileStats {
                    tx,
                    ty,
                    x0,
                    y0,
                    w,
                    h,
                    cells,
                    g_mean,
                    g_std,
                    g_p05,
                    g_p95,
                    noise_sigma,
                    lap_mean,
                    lap_p90,
                    clip_frac,
                });
            }

            row_tiles
        })
        .collect();

    let mut tiles = Vec::with_capacity(tiles_x * tiles_y);
    for row in rows {
        tiles.extend(row);
    }
    Ok(tiles)
}

pub fn write_tiles_csv(path: &Path, tiles: &[TileStats]) -> Result<(), String> {
    let file = File::create(path)
        .map_err(|e| format!("Failed to create tile CSV '{}': {e}", path.display()))?;
    let mut writer = BufWriter::new(file);

    writeln!(
        writer,
        "tx,ty,x0,y0,w,h,cells,g_mean,g_std,g_p05,g_p95,noise_sigma,lap_mean,lap_p90,clip_frac"
    )
    .map_err(|e| format!("Failed to write header to '{}': {e}", path.display()))?;

    for t in tiles {
        writeln!(
            writer,
            "{},{},{},{},{},{},{},{:.3},{:.3},{:.3},{:.3},{:.3},{:.3},{:.3},{:.3}",
            t.tx,
            t.ty,
            t.x0,
            t.y0,
            t.w,
            t.h,
            t.cells,
            t.g_mean,
            t.g_std,
            t.g_p05,
            t.g_p95,
            t.noise_sigma,
            t.lap_mean,
            t.lap_p90,
            t.clip_frac
        )
        .map_err(|e| format!("Failed to write row to '{}': {e}", path.display()))?;
    }

    writer
        .flush()
        .map_err(|e| format!("Failed to flush tile CSV '{}': {e}", path.display()))?;

    Ok(())
}
