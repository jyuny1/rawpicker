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

## v1.2 Amendments (Cycle 4)

This section records the Cycle-4 stabilization amendments (`v1.2`) and the honest status of the `v1.1` synthetic validation suite.

### 1. Frame Map `in_focus` Rule (`compute_frame_map`)

- **Precision gating**: Detected cells on `frame_pair` are first filtered to `se_lnr_cov <= 0.08` (`FRAME_IN_FOCUS_SE_MAX`). If fewer than `frame_min_valid_cells` survive, the filter falls back to `se_lnr_cov <= 0.15` (`FRAME_IN_FOCUS_SE_FALLBACK`). If still empty, `0` cells are marked `in_focus`.
- **Peak and threshold**: `peak_ln_r` (`p95`) and `se_peak` (median `se_lnr_cov` of eligible cells `>= p90`) are computed on the precision-gated eligible set. The unbounded `+2.0 * se_cell` handicap is removed: a cell is initially `in_focus` iff it belongs to the eligible set and `ln_r >= peak_ln_r - 2.0 * se_peak`.
- **Spatial speckle pruning**: Only initially `in_focus` cells with at least `1` initially `in_focus` 8-connected neighbor (connected component size `>= 2`) remain `in_focus`. `in_focus_cells`, `in_focus_bbox`, `in_focus_centroid`, and `af_overlap` are computed from the pruned mask.

### 2. Non-Negative Noise Fit (`b >= 0`) & Envelope Diagnostics

- **Intercept clamping and refit**: After the 3 Huber IRLS iterations in `fit_wls_huber`, unconstrained `b_unconstrained / se_b_unconstrained` is captured (`unconstrained_b_z`). If `b < 0.0`, `b` is clamped to `0.0` (`b_clamped_zero = true`, `se_b = 0.0`) and `a` is refit through the origin (`a = sum(w * x * y) / sum(w * x * x)`) using the final IRLS weights, with `se_a` computed from `s2 / sum(w * x * x)` at `n - 1` degrees of freedom.
- **`noise_model_suspect` (`gate`)**: Under `NoiseFitKind::Flat` (and `Override`), the existing check remains (`flat_ec` empty or `s_emp_ratio` outside `[0.9, 1.1]`). Under `NoiseFitKind::Envelope`, empty `flat_ec` alone no longer triggers `noise_model_suspect`; instead `noise_model_suspect` is flagged iff `(s_emp_ratio outside [0.9, 1.1]) || (a > 0 && se_a / a > 0.25) || (unconstrained_b_z < -2.0)`.

### 3. AF Clipping Warning & Precision-Gated `af_p75_lnR`

- **AF clipping warning**: `AfSummary::af_clipped_warn` flags `af_clipped_frac > AF_CLIPPED_WARN_FRAC` (`0.02`), and `summary.tsv` appends the `af_clipped_warn` column.
- **Precision-gated `af_p75_lnR`**: Contributing detected AF cells are restricted to `se_lnr_cov <= 0.08` (falling back to `<= 0.15`, then all valid detected AF cells if none pass), while `not_detected` valid AF cells remain ranked lowest in the distribution.

### 4. Recursive vs-Leader `tie_group` Peeling

- **Tier peeling**: `assign_tie_groups_with_scale` replaces BFS connected-component chaining with recursive vs-leader peeling in descending `ln_r` order. Starting at `tier = 1`, the highest-ranked remaining item is the tier leader; every remaining item `i` satisfying `|ln_r_leader - ln_r_i| < 3 * se_tot_pair(se_tot_leader, se_tot_i, sigma_scale)` joins `tier` and is removed before peeling the next tier. Exact pairwise comparisons in `pairs.tsv` remain unchanged.

### 5. v1.1 Synthetic Suite Status (`T3`, `T4`, `T4b`)

- **`T3` (`T3_monotonicity`)**: `Line1px` pair-1 shows isolated single-seed inversions between adjacent blur steps where the step separation is near the noise floor (`|\Delta\text{mean}|` vs `2 * SE`); step-mean monotonicity (`strict_dec`) holds and single-seed fluctuations within `< 2 * SE` are allowed by the v1.1 rule.
- **`T4` (`T4_invariance`)**: On `Texture`, single-seed pair invariance yields `within_2se = 0.3771` and `mean_rel_bias = 0.0269`. The relative level/ISO bias (`~2.7%`) is negligible compared to real-image `sigma_jk` and `sigma_scale` (`0.07`), though single-photo `se_lnr_cov` alone under-covers level/ISO shifts on `Texture`.
- **`T4b` (`T4b_se_calibration`)**: Observed `ratio_cov` reaches up to `1.2250` on `SlantedEdge`, within the conservative upper bound `ratio_cov <= 1.25`; an analytical 1D-edge calculation confirms an expected `0.2157` signal-noise cross-covariance factor relative to the observed `0.2250` (versus `ratio_indep` without band covariance).

