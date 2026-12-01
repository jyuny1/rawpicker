//! Synthetic validation harness for the v1 CPU sharpness pipeline.

use std::process;

use rawpicker::sharpness::{
    analyze, region_score_min_edges, BayerLayout, Params,
};
use rawpicker::synth::{
    generate_constant_flat, generate_scene, Iso, Structure, BLACK_LEVEL, HEIGHT,
    STRUCTURE_CELL_RECT, WIDTH,
};
use rayon::prelude::*;

const SIGMA_BS: [f32; 6] = [0.0, 0.5, 1.0, 1.5, 2.0, 3.0];
const LEVELS: [f32; 3] = [300.0, 1200.0, 4800.0];
const ISOS: [Iso; 2] = [Iso::Iso64, Iso::Iso500];

#[derive(Debug, Clone)]
struct CaseResult {
    structure_idx: usize,
    sigma_idx: usize,
    level_idx: usize,
    iso_idx: usize,
    structure: Structure,
    sigma_b: f32,
    level: f32,
    iso: Iso,
    a_fit: f32,
    b_fit: f32,
    s_emp: f32,
    s_analytic: f32,
    edge_px: usize,
    score_p80: Option<f32>,
    score_se: Option<f32>,
}

fn median_f64(vals: &[f64]) -> Option<f64> {
    if vals.is_empty() {
        return None;
    }
    let mut s = vals.to_vec();
    s.sort_unstable_by(f64::total_cmp);
    let mid = s.len() / 2;
    if s.len() % 2 == 1 {
        Some(s[mid])
    } else {
        Some(0.5 * (s[mid - 1] + s[mid]))
    }
}

fn min_f64(vals: &[f64]) -> Option<f64> {
    vals.iter().copied().min_by(f64::total_cmp)
}

fn max_f64(vals: &[f64]) -> Option<f64> {
    vals.iter().copied().max_by(f64::total_cmp)
}

fn max_rel_dev(scores: &[f64]) -> Option<f64> {
    if scores.is_empty() {
        return None;
    }
    let mean = scores.iter().sum::<f64>() / scores.len() as f64;
    if mean <= 0.0 {
        return None;
    }
    scores
        .iter()
        .map(|&v| (v - mean).abs() / mean)
        .max_by(f64::total_cmp)
}

fn run() -> Result<(), String> {
    let params = Params::default();
    let layout = BayerLayout::rggb();

    let mut jobs = Vec::with_capacity(144);
    for (si, &structure) in Structure::ALL.iter().enumerate() {
        for (bi, &sigma_b) in SIGMA_BS.iter().enumerate() {
            for (li, &level) in LEVELS.iter().enumerate() {
                for (ii, &iso) in ISOS.iter().enumerate() {
                    let seed = 0x1000_0000_u64
                        + (si as u64) * 1000
                        + (bi as u64) * 100
                        + (li as u64) * 10
                        + (ii as u64);
                    jobs.push((si, bi, li, ii, structure, sigma_b, level, iso, seed));
                }
            }
        }
    }

    let results: Result<Vec<CaseResult>, String> = jobs
        .into_par_iter()
        .map(
            |(si, bi, li, ii, structure, sigma_b, level, iso, seed)| {
                let mosaic = generate_scene(structure, sigma_b, level, iso, seed);
                let analysis = analyze(&mosaic, WIDTH, HEIGHT, layout, BLACK_LEVEL, &params)?;
                let region = region_score_min_edges(
                    &analysis.grid,
                    STRUCTURE_CELL_RECT,
                    params.min_cell_edge_pixels,
                    &params,
                );
                let (edge_px, score_p80, score_se) = match region {
                    Some(r) => (r.n_e, Some(r.p80), r.se),
                    None => (0, None, None),
                };
                Ok(CaseResult {
                    structure_idx: si,
                    sigma_idx: bi,
                    level_idx: li,
                    iso_idx: ii,
                    structure,
                    sigma_b,
                    level,
                    iso,
                    a_fit: analysis.noise_model.a,
                    b_fit: analysis.noise_model.b,
                    s_emp: analysis.s_emp,
                    s_analytic: analysis.s_analytic,
                    edge_px,
                    score_p80,
                    score_se,
                })
            },
        )
        .collect();

    let mut cases = results?;
    cases.sort_by_key(|c| (c.structure_idx, c.sigma_idx, c.level_idx, c.iso_idx));

    println!("structure,sigma_b,level,iso,a_fit,b_fit,s_emp,s_analytic,edge_px,score_p80,score_se");
    for c in &cases {
        let p80_str = match c.score_p80 {
            Some(v) => format!("{v:.6}"),
            None => "NA".to_string(),
        };
        let se_str = match c.score_se {
            Some(v) => format!("{v:.6}"),
            None => "NA".to_string(),
        };
        println!(
            "{},{:.1},{:.0},{},{:.4},{:.3},{:.5},{:.5},{},{},{}",
            c.structure.label(),
            c.sigma_b,
            c.level,
            c.iso.label(),
            c.a_fit,
            c.b_fit,
            c.s_emp,
            c.s_analytic,
            c.edge_px,
            p80_str,
            se_str
        );
    }

    // Lookup helper: grid [si][bi][li][ii]
    let find_case = |si: usize, bi: usize, li: usize, ii: usize| -> Option<&CaseResult> {
        cases.iter().find(|c| {
            c.structure_idx == si && c.sigma_idx == bi && c.level_idx == li && c.iso_idx == ii
        })
    };

    println!();
    println!("=== Summary ===");

    // 1. Monotonicity over sigma_b in {0.0, 0.5, 1.0, 1.5, 2.0} (indices 0..5)
    let mut mono_pass = 0usize;
    let mut mono_total = 0usize;
    let mut mono_failures = Vec::new();
    for si in 0..Structure::ALL.len() {
        for li in 0..LEVELS.len() {
            for ii in 0..ISOS.len() {
                mono_total += 1;
                let mut scores = Vec::with_capacity(5);
                let mut ok = true;
                for bi in 0..5 {
                    match find_case(si, bi, li, ii).and_then(|c| c.score_p80) {
                        Some(v) => scores.push(v),
                        None => {
                            ok = false;
                            break;
                        }
                    }
                }
                if ok {
                    for w in scores.windows(2) {
                        if !(w[0] > w[1]) {
                            ok = false;
                            break;
                        }
                    }
                }
                if ok {
                    mono_pass += 1;
                } else {
                    mono_failures.push(format!(
                        "  FAIL: {}, L={:.0}, {} -> scores={:?}",
                        Structure::ALL[si].label(),
                        LEVELS[li],
                        ISOS[ii].label(),
                        scores
                    ));
                }
            }
        }
    }
    println!(
        "1. Monotonicity (sigma_b in {{0, 0.5, 1.0, 1.5, 2.0}}): {mono_pass} / {mono_total} passing"
    );
    for f in &mono_failures {
        println!("{f}");
    }

    // 2. Exposure invariance
    let mut exp_hi_devs = Vec::new();
    let mut exp_all_devs = Vec::new();
    let mut exp_hi_worst: Option<(f64, String)> = None;
    let mut exp_all_worst: Option<(f64, String)> = None;

    for si in 0..Structure::ALL.len() {
        for bi in 0..SIGMA_BS.len() {
            for ii in 0..ISOS.len() {
                let s300 = find_case(si, bi, 0, ii).and_then(|c| c.score_p80).map(|v| v as f64);
                let s1200 = find_case(si, bi, 1, ii).and_then(|c| c.score_p80).map(|v| v as f64);
                let s4800 = find_case(si, bi, 2, ii).and_then(|c| c.score_p80).map(|v| v as f64);

                if let (Some(a), Some(b)) = (s1200, s4800) {
                    if let Some(dev) = max_rel_dev(&[a, b]) {
                        exp_hi_devs.push(dev);
                        let desc = format!(
                            "{}, sigma_b={:.1}, {}",
                            Structure::ALL[si].label(),
                            SIGMA_BS[bi],
                            ISOS[ii].label()
                        );
                        if exp_hi_worst.as_ref().map_or(true, |(w, _)| dev > *w) {
                            exp_hi_worst = Some((dev, desc));
                        }
                    }
                }
                if let (Some(a), Some(b), Some(c)) = (s300, s1200, s4800) {
                    if let Some(dev) = max_rel_dev(&[a, b, c]) {
                        exp_all_devs.push(dev);
                        let desc = format!(
                            "{}, sigma_b={:.1}, {}",
                            Structure::ALL[si].label(),
                            SIGMA_BS[bi],
                            ISOS[ii].label()
                        );
                        if exp_all_worst.as_ref().map_or(true, |(w, _)| dev > *w) {
                            exp_all_worst = Some((dev, desc));
                        }
                    }
                }
            }
        }
    }
    println!(
        "2. Exposure invariance (max |S - mean| / mean):"
    );
    println!(
        "   L in {{1200, 4800}}: median={:.2}%, worst={:.2}% ({})",
        median_f64(&exp_hi_devs).unwrap_or(0.0) * 100.0,
        exp_hi_worst.as_ref().map_or(0.0, |(w, _)| *w * 100.0),
        exp_hi_worst.as_ref().map_or("-", |(_, d)| d.as_str())
    );
    println!(
        "   L in {{300, 1200, 4800}}: median={:.2}%, worst={:.2}% ({})",
        median_f64(&exp_all_devs).unwrap_or(0.0) * 100.0,
        exp_all_worst.as_ref().map_or(0.0, |(w, _)| *w * 100.0),
        exp_all_worst.as_ref().map_or("-", |(_, d)| d.as_str())
    );

    // 3. ISO invariance
    let mut iso_devs = Vec::new();
    let mut iso_worst: Option<(f64, String)> = None;
    for si in 0..Structure::ALL.len() {
        for bi in 0..SIGMA_BS.len() {
            for li in 0..LEVELS.len() {
                let s64 = find_case(si, bi, li, 0).and_then(|c| c.score_p80).map(|v| v as f64);
                let s500 = find_case(si, bi, li, 1).and_then(|c| c.score_p80).map(|v| v as f64);
                if let (Some(a), Some(b)) = (s64, s500) {
                    let mean = 0.5 * (a + b);
                    if mean > 0.0 {
                        let dev = (a - b).abs() / mean;
                        iso_devs.push(dev);
                        let desc = format!(
                            "{}, sigma_b={:.1}, L={:.0}",
                            Structure::ALL[si].label(),
                            SIGMA_BS[bi],
                            LEVELS[li]
                        );
                        if iso_worst.as_ref().map_or(true, |(w, _)| dev > *w) {
                            iso_worst = Some((dev, desc));
                        }
                    }
                }
            }
        }
    }
    println!(
        "3. ISO invariance (|S_64 - S_500| / mean): median={:.2}%, worst={:.2}% ({})",
        median_f64(&iso_devs).unwrap_or(0.0) * 100.0,
        iso_worst.as_ref().map_or(0.0, |(w, _)| *w * 100.0),
        iso_worst.as_ref().map_or("-", |(_, d)| d.as_str())
    );

    // 4. Structure dependence at sigma_b=1.0 (idx 2), L=1200 (idx 1), ISO64 (idx 0)
    println!("4. Structure dependence (sigma_b=1.0, L=1200, ISO64):");
    for si in 0..Structure::ALL.len() {
        if let Some(c) = find_case(si, 2, 1, 0) {
            let p80 = c.score_p80.map_or("NA".to_string(), |v| format!("{v:.4}"));
            let se = c.score_se.map_or("NA".to_string(), |v| format!("{v:.4}"));
            println!(
                "   {:<8}: score_p80={}, score_se={}, edge_px={}",
                c.structure.label(),
                p80,
                se,
                c.edge_px
            );
        }
    }

    // 5. Noise check
    let ratios: Vec<f64> = cases
        .iter()
        .filter(|c| c.s_analytic > 0.0)
        .map(|c| c.s_emp as f64 / c.s_analytic as f64)
        .collect();
    println!(
        "5. Noise check: s_emp / s_analytic ratio (all 144): median={:.4}, min={:.4}, max={:.4}",
        median_f64(&ratios).unwrap_or(0.0),
        min_f64(&ratios).unwrap_or(0.0),
        max_f64(&ratios).unwrap_or(0.0)
    );
    for &st in &Structure::ALL {
        let st_ratios: Vec<f64> = cases
            .iter()
            .filter(|c| c.structure == st && c.s_analytic > 0.0)
            .map(|c| c.s_emp as f64 / c.s_analytic as f64)
            .collect();
        println!(
            "   {:<8} s_emp/s_analytic: median={:.4}, min={:.4}, max={:.4}",
            st.label(),
            median_f64(&st_ratios).unwrap_or(0.0),
            min_f64(&st_ratios).unwrap_or(0.0),
            max_f64(&st_ratios).unwrap_or(0.0)
        );
    }
    for &iso in &ISOS {
        let a_vals: Vec<f64> = cases
            .iter()
            .filter(|c| c.iso == iso)
            .map(|c| c.a_fit as f64)
            .collect();
        let b_vals: Vec<f64> = cases
            .iter()
            .filter(|c| c.iso == iso)
            .map(|c| c.b_fit as f64)
            .collect();
        println!(
            "   {:<6} fit vs true (a={:.2}, b={:.1}): a_fit med={:.3} [{:.3}, {:.3}], b_fit med={:.2} [{:.2}, {:.2}]",
            iso.label(),
            iso.a(),
            iso.b(),
            median_f64(&a_vals).unwrap_or(0.0),
            min_f64(&a_vals).unwrap_or(0.0),
            max_f64(&a_vals).unwrap_or(0.0),
            median_f64(&b_vals).unwrap_or(0.0),
            min_f64(&b_vals).unwrap_or(0.0),
            max_f64(&b_vals).unwrap_or(0.0)
        );
    }

    // 6. Pure-noise check (1024x1024 flat level 0 + noise, k=5 and k=4)
    println!("6. Pure-noise check (edge px per 32x32 half-res = 1024-px cell):");
    for (ii, &iso) in ISOS.iter().enumerate() {
        let mosaic = generate_constant_flat(WIDTH, HEIGHT, 0.0, iso, 0xFACE_0000 + ii as u64);
        for &k in &[5.0_f32, 4.0_f32] {
            let mut p = Params::default();
            p.edge_k = k;
            let res = analyze(&mosaic, WIDTH, HEIGHT, layout, BLACK_LEVEL, &p)?;
            let n_cells = res.grid.cells.len();
            let sum_edges: usize = res.grid.cells.iter().map(|c| c.n_e).sum();
            let max_edges: usize = res.grid.cells.iter().map(|c| c.n_e).max().unwrap_or(0);
            let mean_edges = if n_cells > 0 {
                sum_edges as f64 / n_cells as f64
            } else {
                0.0
            };
            println!(
                "   {:<6} k={:.0}: mean={:.4}, max={} (across {} cells, s_emp={:.5}, s_analytic={:.5})",
                iso.label(),
                k,
                mean_edges,
                max_edges,
                n_cells,
                res.s_emp,
                res.s_analytic
            );
        }
    }

    Ok(())
}

fn main() {
    if let Err(err) = run() {
        eprintln!("Error: {err}");
        process::exit(1);
    }
}
