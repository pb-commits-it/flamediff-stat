//! Leave-one-out (LOO) stability, bimodality heuristics, and spread-inflation diagnostics.

use crate::compare::Verdict;
use crate::stats::{hodges_lehmann, mean, median, quantile_sorted};

/// Which run group an influential run belongs to.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum RunGroup {
    /// Baseline group (`0..n_base`).
    Baseline,
    /// Candidate group (`0..n_cand`).
    Candidate,
}

impl RunGroup {
    /// Stable lowercase name.
    pub fn name(self) -> &'static str {
        match self {
            RunGroup::Baseline => "baseline",
            RunGroup::Candidate => "candidate",
        }
    }
}

/// Sarle's bimodality heuristic threshold (`5 / 9`, the value of a uniform distribution).
pub const SARLE_BIMODALITY_THRESHOLD: f64 = 5.0 / 9.0;

/// Maximum combined run count (`nb + nc`) for exhaustive leave-one-out evaluation. Above this,
/// bounded LOO evaluates the 20 smallest and 20 largest runs per side (at most 80 evaluations).
pub const EXACT_LOO_MAX_RUNS: usize = 80;

/// Stability and distributional diagnostics for one call path.
#[derive(Clone, Debug)]
pub struct StabilityDiag {
    /// Minimum Hodges-Lehmann shift across all evaluated leave-one-out replicates (`NaN` if none).
    pub loo_hl_min: f64,
    /// Maximum Hodges-Lehmann shift across all evaluated leave-one-out replicates (`NaN` if none).
    pub loo_hl_max: f64,
    /// True iff every evaluated LOO replicate keeps the strict sign of `hl` (or all are 0 when `hl == 0`).
    pub loo_sign_stable: bool,
    /// Maximum relative LOO shift perturbation `max_k |HL_(k) - hl| / max(|hl|, min_delta_abs)`.
    pub loo_max_influence: f64,
    /// Run whose omission changed `hl` the most (tie-break: baseline before candidate, lowest index).
    pub most_influential_run: Option<(RunGroup, usize)>,
    /// True when the path is flagged and omitting a single run drops it below `min_delta` or flips its sign.
    pub outlier_driven: bool,
    /// Sarle's bimodality coefficient heuristic on baseline runs (`NaN` if `n < 4` or zero variance).
    /// Heuristic only: skewed unimodal shapes (e.g. Gamma(k=0.5)) also exceed `5/9`.
    pub base_bimodality: f64,
    /// Sarle's bimodality coefficient heuristic on candidate runs (`NaN` if `n < 4` or zero variance).
    /// Heuristic only: skewed unimodal shapes (e.g. Gamma(k=0.5)) also exceed `5/9`.
    pub cand_bimodality: f64,
    /// Robust spread ratio (candidate MAD/IQR over baseline MAD/IQR; `NaN` if undefined).
    pub spread_ratio: f64,
    /// True when bounded extreme-run LOO (`nb + nc > 80`) was used instead of exhaustive LOO.
    pub loo_bounded: bool,
}

impl Default for StabilityDiag {
    fn default() -> Self {
        StabilityDiag {
            loo_hl_min: f64::NAN,
            loo_hl_max: f64::NAN,
            loo_sign_stable: true,
            loo_max_influence: 0.0,
            most_influential_run: None,
            outlier_driven: false,
            base_bimodality: f64::NAN,
            cand_bimodality: f64::NAN,
            spread_ratio: f64::NAN,
            loo_bounded: false,
        }
    }
}

impl StabilityDiag {
    /// Evaluate whether `verdict` is outlier-driven using the stored LOO extremes and `min_delta_abs`.
    pub fn is_outlier_driven(&self, verdict: Verdict, min_delta_abs: f64) -> bool {
        if !self.loo_hl_min.is_finite() || !self.loo_hl_max.is_finite() {
            return false;
        }
        match verdict {
            Verdict::Regression => (self.loo_hl_min < min_delta_abs) || !self.loo_sign_stable,
            Verdict::Improvement => (-self.loo_hl_max < min_delta_abs) || !self.loo_sign_stable,
            Verdict::Unchanged | Verdict::Untested => false,
        }
    }

    /// True if either group exceeds Sarle's bimodality heuristic threshold (`5/9`).
    pub fn is_bimodal_heuristic(&self) -> bool {
        (self.base_bimodality.is_finite() && self.base_bimodality > SARLE_BIMODALITY_THRESHOLD)
            || (self.cand_bimodality.is_finite()
                && self.cand_bimodality > SARLE_BIMODALITY_THRESHOLD)
    }
}

/// Number of LOO Hodges-Lehmann evaluations performed for `n_base` vs `n_cand` runs.
pub fn loo_eval_count(n_base: usize, n_cand: usize) -> usize {
    if n_base < 2 || n_cand < 2 {
        return 0;
    }
    if n_base + n_cand <= EXACT_LOO_MAX_RUNS {
        n_base + n_cand
    } else {
        n_base.min(40) + n_cand.min(40)
    }
}

fn select_loo_indices(v: &[f64], bounded: bool) -> Vec<usize> {
    if !bounded || v.len() <= 40 {
        return (0..v.len()).collect();
    }
    let mut order: Vec<usize> = (0..v.len()).collect();
    order.sort_by(|&a, &b| v[a].total_cmp(&v[b]).then(a.cmp(&b)));
    let mut picked = Vec::with_capacity(40);
    picked.extend_from_slice(&order[..20]);
    picked.extend_from_slice(&order[order.len() - 20..]);
    picked.sort_unstable();
    picked.dedup();
    picked
}

/// Compute LOO stability, Sarle's bimodality heuristic, and robust spread ratio for one path.
pub fn analyze_stability(
    base: &[f64],
    cand: &[f64],
    hl: f64,
    min_delta_abs: f64,
    pre_verdict: Verdict,
) -> StabilityDiag {
    let nb = base.len();
    let nc = cand.len();
    let base_bimodality = sarle_bimodality(base);
    let cand_bimodality = sarle_bimodality(cand);
    let spread_ratio = robust_spread_ratio(base, cand);

    if nb < 2 || nc < 2 || !hl.is_finite() {
        return StabilityDiag {
            base_bimodality,
            cand_bimodality,
            spread_ratio,
            ..StabilityDiag::default()
        };
    }

    let loo_bounded = nb + nc > EXACT_LOO_MAX_RUNS;
    let base_idx = select_loo_indices(base, loo_bounded);
    let cand_idx = select_loo_indices(cand, loo_bounded);

    let mut loo_hl_min = f64::INFINITY;
    let mut loo_hl_max = f64::NEG_INFINITY;
    let mut loo_sign_stable = true;
    let mut best_diff = -1.0f64;
    let mut most_influential_run = None;

    let mut scratch_b = Vec::with_capacity(nb - 1);
    for i in base_idx {
        scratch_b.clear();
        scratch_b.extend_from_slice(&base[..i]);
        scratch_b.extend_from_slice(&base[i + 1..]);
        let h = hodges_lehmann(&scratch_b, cand);
        if h < loo_hl_min {
            loo_hl_min = h;
        }
        if h > loo_hl_max {
            loo_hl_max = h;
        }
        let same_sign = if hl > 0.0 {
            h > 0.0
        } else if hl < 0.0 {
            h < 0.0
        } else {
            h == 0.0
        };
        loo_sign_stable &= same_sign;
        let diff = (h - hl).abs();
        if diff > best_diff {
            best_diff = diff;
            most_influential_run = Some((RunGroup::Baseline, i));
        }
    }

    let mut scratch_c = Vec::with_capacity(nc - 1);
    for j in cand_idx {
        scratch_c.clear();
        scratch_c.extend_from_slice(&cand[..j]);
        scratch_c.extend_from_slice(&cand[j + 1..]);
        let h = hodges_lehmann(base, &scratch_c);
        if h < loo_hl_min {
            loo_hl_min = h;
        }
        if h > loo_hl_max {
            loo_hl_max = h;
        }
        let same_sign = if hl > 0.0 {
            h > 0.0
        } else if hl < 0.0 {
            h < 0.0
        } else {
            h == 0.0
        };
        loo_sign_stable &= same_sign;
        let diff = (h - hl).abs();
        if diff > best_diff {
            best_diff = diff;
            most_influential_run = Some((RunGroup::Candidate, j));
        }
    }

    let max_abs_diff = best_diff.max(0.0);
    let loo_max_influence = if hl == 0.0 && min_delta_abs == 0.0 && max_abs_diff == 0.0 {
        0.0
    } else {
        max_abs_diff / hl.abs().max(min_delta_abs).max(f64::MIN_POSITIVE)
    };

    let mut diag = StabilityDiag {
        loo_hl_min,
        loo_hl_max,
        loo_sign_stable,
        loo_max_influence,
        most_influential_run,
        outlier_driven: false,
        base_bimodality,
        cand_bimodality,
        spread_ratio,
        loo_bounded,
    };
    diag.outlier_driven = diag.is_outlier_driven(pre_verdict, min_delta_abs);
    diag
}

/// Sarle's bimodality coefficient heuristic:
/// `b = (g1^2 + 1) / (g2 + 3 * (n - 1)^2 / ((n - 2) * (n - 3)))` for `n >= 4`, using adjusted
/// Fisher-Pearson sample skewness `g1` and excess kurtosis `g2`.
///
/// Diagnostic heuristic only: values above `5/9` suggest bimodality or heavy skew (skewed
/// unimodal distributions such as Gamma(k = 0.5) also exceed `5/9`, and small-n variance is high).
pub fn sarle_bimodality(v: &[f64]) -> f64 {
    let n = v.len();
    if n < 4 {
        return f64::NAN;
    }
    let nf = n as f64;
    let m = mean(v);
    let s2 = v.iter().map(|&x| (x - m) * (x - m)).sum::<f64>() / (nf - 1.0);
    if !s2.is_finite() || s2 <= 0.0 {
        return f64::NAN;
    }
    let s = s2.sqrt();
    let mut sum3 = 0.0;
    let mut sum4 = 0.0;
    for &x in v {
        let z = (x - m) / s;
        let z2 = z * z;
        sum3 += z2 * z;
        sum4 += z2 * z2;
    }
    let g1 = (nf / ((nf - 1.0) * (nf - 2.0))) * sum3;
    // g2 + 3*(n-1)^2 / ((n-2)*(n-3)) simplifies to the finite-sample fourth-moment term:
    let denom = (nf * (nf + 1.0) / ((nf - 1.0) * (nf - 2.0) * (nf - 3.0))) * sum4;
    if !denom.is_finite() || denom <= 0.0 {
        return f64::NAN;
    }
    let b = (g1 * g1 + 1.0) / denom;
    if b.is_finite() { b } else { f64::NAN }
}

fn mad(v: &[f64]) -> f64 {
    if v.is_empty() {
        return 0.0;
    }
    let med = median(v);
    let devs: Vec<f64> = v.iter().map(|&x| (x - med).abs()).collect();
    median(&devs)
}

fn iqr(v: &[f64]) -> f64 {
    if v.is_empty() {
        return 0.0;
    }
    let mut s = v.to_vec();
    s.sort_by(f64::total_cmp);
    quantile_sorted(&s, 0.75) - quantile_sorted(&s, 0.25)
}

/// Ratio of candidate robust spread to baseline robust spread (MAD first, falling back to IQR).
pub fn robust_spread_ratio(base: &[f64], cand: &[f64]) -> f64 {
    if base.is_empty() || cand.is_empty() {
        return f64::NAN;
    }
    let mb = mad(base);
    let mc = mad(cand);
    if mb > 0.0 {
        return mc / mb;
    }
    let ib = iqr(base);
    let ic = iqr(cand);
    if ib > 0.0 {
        return ic / ib;
    }
    if mc == 0.0 && ic == 0.0 {
        1.0
    } else {
        f64::NAN
    }
}
