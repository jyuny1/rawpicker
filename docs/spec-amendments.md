# focus_map v1.1 — Spec Amendments (Cycle 3)

This document records the Cycle-3 specification amendments to `focus_map` v1 (`v1.1`).

## 1. T3 Monotonicity Rule (`focus_synth`)

- **Step means**: For each evaluated `(structure, sigma_sys, level, ISO, pair)` group with `>= 3` steps having `>= 6` of 8 unclipped detected seeds, step mean `lnR` must strictly decrease with total blur (`mean_{i+1} < mean_i`, `strict_dec`).
- **Allowed per-seed inversions**: Per-seed inversions between adjacent detected steps `(i, i+1)` (`lnR_{i+1} >= lnR_i`) are allowed only where:
  `|\Delta\text{mean}| < 2 \cdot \text{SE}`, with `\text{SE} = \sqrt{se_i^2 + se_{i+1}^2}`,
  where `se_i` is the mean per-image `se_lnr_cov` at step `i` for that pair.
- **Pass rule**: `strict_dec` AND zero disallowed per-seed inversions (`disallowed_inversions == 0`, counting inversions where `|\Delta\text{mean}| >= 2 \cdot \text{SE}`). This replaces the v1 `median_spearman_rho <= -0.9` pass rule in `focus_synth`; `median_spearman_rho` remains an informational column.

## 2. Magnification Uncertainty (`sigma_scale`)

- **Constraint**: EXIF focus distance may be used only as an error term (`sigma_scale`), never in a focus score or gate.
- **v1.1 default**: Flat `sigma_scale = 0.07`, derived from the toy-run worst case for +/-10% magnification on texture (configurable via `--sigma-scale`).
- **Pairwise error**: When comparing two photos `(i, j)` in a ranking group, `SE_tot_pair(i, j) = sqrt(SE_tot_i^2 + SE_tot_j^2 + sigma_scale^2)`.

## 3. Ranking Scope

- **Group scope**: Multi-photo ranking applies only within groups of photos sharing the same EXIF `FNumber` AND user-confirmed same feature (`eye = 1` in the `--groups` TSV file, group size `>= 2`).
- **Excluded photos**: Photos without `eye = 1`, singletons in an `FNumber` group, or photos without a common valid band pair receive per-photo metrics only, with an empty rank column and an explicit `rank_reason` (`not eye`, `single in f-number group`, or `no common pair`).
- **Nikon Z MC lenses**: EXIF `FNumber` on Nikon Z MC lenses reports the effective aperture (incorporating extension/bellows factor), not the nominal f-stop; grouping by EXIF `FNumber` directly matches effective aperture.

## 4. Band Covariance SE (`se_lnr_cov`) vs Legacy `*_se` Columns

- **Decisions**: `focus_map` and `focus_synth` use `se_lnr_cov` (band-covariance-adjusted SE using noise-only correlation `rho0_k`, floored at `>= sqrt(0.25 * (rel_k^2 + rel_{k+1}^2))`) for all decisions: in-focus cell classification, `SE_tot_photo = sqrt(se_lnr_cov^2 + sigma_jk^2)`, pairwise tie tests (`|ΔlnR| >= 3 * SE_tot_pair`), and synthetic validation checks.
- **Legacy `*_se` columns**: Legacy `*_se` columns in `cells.csv` (`L_se0`, `L_se1`, `G_se0`, `G_se1`, `frame_se`) and `summary.tsv` (`af_se`, `common_se`, `af_se_alt`, `common_se_alt`) retain independent-band SE (`se_lnr_indep`) for backwards comparison, while explicit `*_se_cov` / `se_lnr_cov` columns report the covariance-adjusted value.
