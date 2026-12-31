//! The comparison: align runs into one call tree, test every sufficiently heavy path, apply the
//! multiple-testing correction and the practical-significance gates.
//!
//! Per path and run the observation is the path's inclusive weight (`absolute`) or its fraction of
//! the run total (`share`). Runs are the independent observations.
//!
//! 1. **Tested family.** Paths whose pooled mean over all runs (label-invariant) is at least
//!    `min_weight` of the pooled mean run total. Fixed before any effect is looked at.
//! 2. **Test.** Two-sided Mann–Whitney U ([`crate::stats::mwu`]).
//! 3. **Multiplicity.** Benjamini–Hochberg (default) or Benjamini–Yekutieli q-values over the
//!    tested family.
//! 4. **Gates.** A regression needs `q <= alpha`, a Hodges–Lehmann shift of at least `min_delta`
//!    (fraction of the baseline mean run total) whose bootstrap CI excludes 0, a positive mean
//!    difference and, if set, a CI no wider than `max_ci_width`. Improvements mirror this. The
//!    gates only remove BH discoveries; the FDR statement applies to the BH set.
//! 5. **Origin** (heuristic): a flagged path whose same-direction flagged children carry less than
//!    half of its mean change; the change is not explained by its callees.

use std::collections::HashSet;

use crate::error::Error;
use crate::limits::Limits;
use crate::profile::FrameTable;
use crate::profile::{Profile, ProfileMeta, fnv1a64};
use crate::stats::mwu::{ExactCache, mann_whitney, min_attainable_p};
use crate::stats::stability::{StabilityDiag, analyze_stability, loo_eval_count};
use crate::stats::{self, CiMethod, Fdr, FdrDiagnostics, Rng};
use crate::tree::{CallTree, NodeId};

/// What one observation measures.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Metric {
    /// Weight per run (fixed-work experiments: CPU time when sampling at a fixed rate).
    Absolute,
    /// Fraction of the run's total weight (fixed-duration runs; cannot show an overall slowdown).
    Share,
}

impl Metric {
    /// Stable name.
    pub fn name(self) -> &'static str {
        match self {
            Metric::Absolute => "absolute",
            Metric::Share => "share",
        }
    }
}

/// Settings of a comparison. `Default` gives the documented defaults.
#[derive(Clone, Debug)]
pub struct CompareOptions {
    /// FDR level for q-values.
    pub alpha: f64,
    /// Minimum pooled mean weight to be tested, as a fraction of the pooled mean run total.
    pub min_weight: f64,
    /// Minimum mean change to be reported, as a fraction of the baseline mean run total.
    pub min_delta: f64,
    /// Maximum bootstrap CI width, as a fraction of the baseline mean run total.
    pub max_ci_width: Option<f64>,
    /// Bootstrap resamples.
    pub bootstrap: u32,
    /// Bootstrap CI level.
    pub ci_level: f64,
    /// Bootstrap CI endpoint method (`Percentile` or `Bca`).
    pub ci_method: CiMethod,
    /// Demote flagged paths whose verdict depends on a single influential run.
    pub require_stable: bool,
    /// Seed for the bootstrap.
    pub seed: u64,
    /// Observation metric.
    pub metric: Metric,
    /// Multiple-testing correction.
    pub fdr: Fdr,
    /// Resource bounds.
    pub limits: Limits,
}

impl Default for CompareOptions {
    fn default() -> Self {
        CompareOptions {
            alpha: 0.01,
            min_weight: 0.005,
            min_delta: 0.005,
            max_ci_width: None,
            bootstrap: 2000,
            ci_level: 0.95,
            ci_method: CiMethod::Percentile,
            require_stable: false,
            seed: 0,
            metric: Metric::Absolute,
            fdr: Fdr::Bh,
            limits: Limits::default(),
        }
    }
}

/// Outcome for one path.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Verdict {
    /// Passed every gate, increased.
    Regression,
    /// Passed every gate, decreased.
    Improvement,
    /// Tested, not significant or below the practical thresholds.
    Unchanged,
    /// Below `min_weight`; not tested.
    Untested,
}

impl Verdict {
    /// Stable name.
    pub fn name(self) -> &'static str {
        match self {
            Verdict::Regression => "regression",
            Verdict::Improvement => "improvement",
            Verdict::Unchanged => "unchanged",
            Verdict::Untested => "untested",
        }
    }
}

/// Statistics for one call path (one tree node).
#[derive(Clone, Debug)]
pub struct PathStat {
    /// Node in [`Comparison::tree`].
    pub node: NodeId,
    /// Mean over baseline runs.
    pub base_mean: f64,
    /// Mean over candidate runs.
    pub cand_mean: f64,
    /// Pooled mean over all runs (used for the tested-family filter and icicle widths).
    pub pooled_mean: f64,
    /// `cand_mean - base_mean`.
    pub delta_mean: f64,
    /// Bootstrap CI of the Hodges–Lehmann shift (NaN when not tested).
    pub ci: (f64, f64),
    /// Hodges–Lehmann shift (NaN when not tested).
    pub hl: f64,
    /// Two-sided Mann–Whitney p (1 when not tested).
    pub p: f64,
    /// Adjusted q-value (1 when not tested).
    pub q: f64,
    /// Exact or normal-approximation p.
    pub exact: bool,
    /// Outcome.
    pub verdict: Verdict,
    /// Origin heuristic (see module docs).
    pub origin: bool,
    /// Mean self weight (inclusive minus children) over baseline runs.
    pub base_self_mean: f64,
    /// Mean self weight over candidate runs.
    pub cand_self_mean: f64,
    /// Cliff's delta rank effect size in `[-1, 1]` (NaN when not tested).
    pub cliffs_delta: f64,
    /// Effective bootstrap CI method used for this path.
    pub ci_method_effective: CiMethod,
    /// True when BCa fell back to `a = 0` or percentile endpoints.
    pub bca_acceleration_fallback: bool,
    /// Leave-one-out stability and bimodality diagnostics.
    pub stability: StabilityDiag,
    /// True when `--require-stable` demoted this path from flagged to unchanged.
    pub demoted_unstable: bool,
}

/// Result of [`compare`].
#[derive(Debug)]
pub struct Comparison {
    /// Merged call tree; runs `0..n_base` are the baseline.
    pub tree: CallTree,
    /// Baseline run count.
    pub n_base: usize,
    /// Candidate run count.
    pub n_cand: usize,
    /// Mean run total, baseline.
    pub base_total_mean: f64,
    /// Mean run total, candidate.
    pub cand_total_mean: f64,
    /// Mean run total over all runs.
    pub pooled_total_mean: f64,
    /// One entry per tree node, indexed by node id.
    pub stats: Vec<PathStat>,
    /// Size of the tested family.
    pub tested: usize,
    /// Human-readable cautions (low power, share metric, ...).
    pub warnings: Vec<String>,
    /// Settings used.
    pub options: CompareOptions,
    /// Common unit of all inputs.
    pub unit: String,
    /// Metadata of baseline then candidate runs.
    pub inputs: Vec<ProfileMeta>,
    /// Denominator for `min_delta` and reported percentages (baseline mean total, or 1 for share).
    pub scale: f64,
    /// Summary diagnostics for the multiple-testing family.
    pub fdr_diag: FdrDiagnostics,
    /// Number of flagged paths demoted to unchanged by `--require-stable`.
    pub demoted_unstable: usize,
}

impl Comparison {
    /// Paths with the given verdict, largest absolute mean change first.
    pub fn flagged(&self, v: Verdict) -> Vec<&PathStat> {
        let mut out: Vec<&PathStat> = self.stats.iter().filter(|s| s.verdict == v).collect();
        out.sort_by(|a, b| {
            b.delta_mean
                .abs()
                .total_cmp(&a.delta_mean.abs())
                .then(a.node.cmp(&b.node))
        });
        out
    }

    /// Number of regressions.
    pub fn regressions(&self) -> usize {
        self.stats
            .iter()
            .filter(|s| s.verdict == Verdict::Regression)
            .count()
    }

    /// Number of improvements.
    pub fn improvements(&self) -> usize {
        self.stats
            .iter()
            .filter(|s| s.verdict == Verdict::Improvement)
            .count()
    }

    /// Names along the path of `node`, root's child first.
    pub fn path_names<'t>(&self, node: NodeId, table: &'t FrameTable) -> Vec<&'t str> {
        self.tree
            .path(node)
            .into_iter()
            .map(|f| table.name(f))
            .collect()
    }
}

fn validate(base: &[Profile], cand: &[Profile], limits: &Limits) -> Result<String, Error> {
    if base.len() < 2 || cand.len() < 2 {
        return Err(Error::Input(format!(
            "need at least 2 runs per side (got {} baseline, {} candidate); 8 or more are recommended",
            base.len(),
            cand.len()
        )));
    }
    if base.len() > limits.max_runs_per_side || cand.len() > limits.max_runs_per_side {
        return Err(Error::limit(
            "compare",
            "runs per side (--max-runs-per-side)",
            limits.max_runs_per_side as u64,
        ));
    }
    let unit = base[0].meta.unit.clone();
    if unit.len() > 256 {
        return Err(Error::Input(format!(
            "unit name is {} bytes long; at most 256 are accepted",
            unit.len()
        )));
    }
    let mut seen: HashSet<u64> = HashSet::new();
    for p in base.iter().chain(cand) {
        if p.meta.unit != unit {
            return Err(Error::Input(format!(
                "inputs measure different things: {} is \"{}\" but {} is \"{}\"; compare like with like",
                crate::report::sanitize(&base[0].meta.source),
                crate::report::sanitize(&unit),
                crate::report::sanitize(&p.meta.source),
                crate::report::sanitize(&p.meta.unit)
            )));
        }
        if p.meta.total_weight <= 0.0 {
            return Err(Error::Input(format!(
                "{} has no samples",
                crate::report::sanitize(&p.meta.source)
            )));
        }
        if !seen.insert(p.meta.content_hash) {
            return Err(Error::Input(format!(
                "{} is a duplicate of another input (identical content); every run must be a separate recording",
                crate::report::sanitize(&p.meta.source)
            )));
        }
    }
    Ok(unit)
}

/// Compare baseline runs against candidate runs. All profiles must share `table`.
pub fn compare(
    base: &[Profile],
    cand: &[Profile],
    opts: &CompareOptions,
) -> Result<Comparison, Error> {
    if !(opts.alpha > 0.0 && opts.alpha < 1.0) {
        return Err(Error::Input("alpha must be in (0, 1)".into()));
    }
    if !(opts.ci_level > 0.0 && opts.ci_level < 1.0) {
        return Err(Error::Input("CI level must be in (0, 1)".into()));
    }
    if opts.bootstrap < 100 {
        return Err(Error::Input("use at least 100 bootstrap resamples".into()));
    }
    let unit = validate(base, cand, &opts.limits)?;
    let nb = base.len();
    let nc = cand.len();
    let runs: Vec<&Profile> = base.iter().chain(cand).collect();
    let tree = CallTree::build_bounded(
        &runs,
        opts.limits.max_tree_nodes,
        opts.limits.max_matrix_cells,
    )?;
    let totals: Vec<f64> = runs.iter().map(|p| p.meta.total_weight).collect();
    let base_total_mean = stats::mean(&totals[..nb]);
    let cand_total_mean = stats::mean(&totals[nb..]);
    let pooled_total_mean = stats::mean(&totals);

    let mut warnings = Vec::new();
    let value = |node: NodeId, r: usize| -> f64 {
        let w = tree.row(node)[r];
        match opts.metric {
            Metric::Absolute => w,
            Metric::Share => w / totals[r],
        }
    };
    let (scale, pooled_scale) = match opts.metric {
        Metric::Absolute => (base_total_mean, pooled_total_mean),
        Metric::Share => (1.0, 1.0),
    };

    let n_nodes = tree.len();
    let mut stats_v: Vec<PathStat> = Vec::with_capacity(n_nodes);
    let mut tested_nodes: Vec<NodeId> = Vec::new();
    let mut bv = vec![0.0; nb];
    let mut cv = vec![0.0; nc];
    for node in 0..n_nodes as NodeId {
        for (r, x) in bv.iter_mut().enumerate() {
            *x = value(node, r);
        }
        for (r, x) in cv.iter_mut().enumerate() {
            *x = value(node, nb + r);
        }
        let self_of = |r: usize| -> f64 {
            let own = value(node, r);
            let kids: f64 = tree.children[node as usize]
                .iter()
                .map(|&c| value(c, r))
                .sum();
            (own - kids).max(0.0)
        };
        let base_self_mean = (0..nb).map(self_of).sum::<f64>() / nb as f64;
        let cand_self_mean = (nb..nb + nc).map(self_of).sum::<f64>() / nc as f64;
        let base_mean = stats::mean(&bv);
        let cand_mean = stats::mean(&cv);
        let pooled_mean = (base_mean * nb as f64 + cand_mean * nc as f64) / (nb + nc) as f64;
        if pooled_mean >= opts.min_weight * pooled_scale {
            tested_nodes.push(node);
        }
        stats_v.push(PathStat {
            node,
            base_mean,
            cand_mean,
            pooled_mean,
            delta_mean: cand_mean - base_mean,
            ci: (f64::NAN, f64::NAN),
            hl: f64::NAN,
            p: 1.0,
            q: 1.0,
            exact: true,
            verdict: Verdict::Untested,
            origin: false,
            base_self_mean,
            cand_self_mean,
            cliffs_delta: f64::NAN,
            ci_method_effective: opts.ci_method,
            bca_acceleration_fallback: false,
            stability: StabilityDiag::default(),
            demoted_unstable: false,
        });
    }

    let boot_per_path = u64::from(opts.bootstrap).saturating_mul((nb * nc + nb + nc) as u64);
    let jack_per_path = if opts.ci_method == CiMethod::Bca && nb + nc <= 120 && nb >= 2 && nc >= 2 {
        ((nb + nc) as u64).saturating_mul((nb * nc) as u64)
    } else {
        0
    };
    let loo_per_path = (loo_eval_count(nb, nc) as u64).saturating_mul((nb * nc) as u64);
    let work = (tested_nodes.len() as u64).saturating_mul(
        boot_per_path
            .saturating_add(jack_per_path)
            .saturating_add(loo_per_path),
    );
    if work > opts.limits.max_bootstrap_work {
        return Err(Error::limit(
            "compare",
            "bootstrap work = resamples x tested paths x (run pairs + runs) (--max-bootstrap-work; or lower --bootstrap / raise --min-weight)",
            opts.limits.max_bootstrap_work,
        ));
    }

    let mut cache = ExactCache::default();
    let mut pvals = Vec::with_capacity(tested_nodes.len());
    for &node in &tested_nodes {
        for (r, x) in bv.iter_mut().enumerate() {
            *x = value(node, r);
        }
        for (r, x) in cv.iter_mut().enumerate() {
            *x = value(node, nb + r);
        }
        let m = mann_whitney(&bv, &cv, &mut cache);
        let path_hash = {
            let mut bytes = Vec::new();
            for f in tree.path(node) {
                bytes.extend_from_slice(&f.to_le_bytes());
            }
            fnv1a64(&bytes)
        };
        let mut rng = Rng::new(opts.seed ^ path_hash);
        let (ci, ci_method_effective, bca_acceleration_fallback) = match opts.ci_method {
            CiMethod::Percentile => (
                stats::bootstrap_hl_ci(&bv, &cv, opts.bootstrap, opts.ci_level, &mut rng),
                CiMethod::Percentile,
                false,
            ),
            CiMethod::Bca => {
                let bca =
                    stats::bootstrap_hl_bca_ci(&bv, &cv, opts.bootstrap, opts.ci_level, &mut rng);
                (bca.ci, bca.method_effective, bca.acceleration_fallback)
            }
        };
        let s = &mut stats_v[node as usize];
        s.p = m.p;
        s.exact = m.exact;
        s.hl = stats::hodges_lehmann(&bv, &cv);
        s.ci = ci;
        s.ci_method_effective = ci_method_effective;
        s.bca_acceleration_fallback = bca_acceleration_fallback;
        s.cliffs_delta = stats::cliffs_delta_from_u(m.u, nb, nc);
        s.verdict = Verdict::Unchanged;
        pvals.push(m.p);
    }
    let qvals = stats::adjust(&pvals, opts.fdr);
    let fdr_diag = stats::fdr_diagnostics(&pvals, &qvals, opts.alpha);
    let min_delta = opts.min_delta * scale;
    for (i, &node) in tested_nodes.iter().enumerate() {
        let s = &mut stats_v[node as usize];
        s.q = qvals[i];
        if s.q > opts.alpha {
            continue;
        }
        if let Some(w) = opts.max_ci_width {
            if s.ci.1 - s.ci.0 > w * scale {
                continue;
            }
        }
        if s.hl >= min_delta && s.delta_mean > 0.0 && s.ci.0 > 0.0 {
            s.verdict = Verdict::Regression;
        } else if -s.hl >= min_delta && s.delta_mean < 0.0 && s.ci.1 < 0.0 {
            s.verdict = Verdict::Improvement;
        }
    }
    recompute_origins(&tree, &mut stats_v);

    // Compute LOO stability and bimodality diagnostics on every tested path, then apply
    // `--require-stable` demotion and recompute origins if requested.
    let mut demoted_unstable = 0usize;
    for &node in &tested_nodes {
        for (r, x) in bv.iter_mut().enumerate() {
            *x = value(node, r);
        }
        for (r, x) in cv.iter_mut().enumerate() {
            *x = value(node, nb + r);
        }
        let s = &mut stats_v[node as usize];
        let diag = analyze_stability(&bv, &cv, s.hl, min_delta, s.verdict);
        s.stability = diag;
        if opts.require_stable
            && matches!(s.verdict, Verdict::Regression | Verdict::Improvement)
            && s.stability.outlier_driven
        {
            s.verdict = Verdict::Unchanged;
            s.demoted_unstable = true;
            demoted_unstable += 1;
        }
    }
    if demoted_unstable > 0 {
        recompute_origins(&tree, &mut stats_v);
    }

    let tested = tested_nodes.len();
    if tested > 0 {
        let min_p = min_attainable_p(nb, nc);
        let c = match opts.fdr {
            Fdr::Bh => 1.0,
            Fdr::By => (1..=tested).map(|i| 1.0 / i as f64).sum(),
        };
        if min_p * tested as f64 * c > opts.alpha {
            warnings.push(format!(
                "low power: with {nb} vs {nc} runs and no ties the smallest exact p is {min_p:.2e}, above the {:.1e} a single changed path among {tested} tested needs; record more runs",
                opts.alpha / (tested as f64 * c)
            ));
        } else if nb.min(nc) < 8 {
            warnings.push(format!(
                "only {} runs on one side; 8 or more per side are recommended",
                nb.min(nc)
            ));
        }
        if opts.ci_method == CiMethod::Bca && nb + nc > 120 {
            warnings.push(format!(
                "BCa acceleration fallback: with {nb} vs {nc} runs (N > 120), jackknife acceleration a is set to 0 (bias-corrected bootstrap)"
            ));
        }
    }
    let bimodal_origins = stats_v
        .iter()
        .filter(|s| {
            s.origin
                && matches!(s.verdict, Verdict::Regression | Verdict::Improvement)
                && s.stability.is_bimodal_heuristic()
        })
        .count();
    if bimodal_origins > 0 {
        warnings.push(format!(
            "bimodality heuristic: {bimodal_origins} flagged origin(s) exceed Sarle's b > 5/9 (heuristic; skewed unimodal distributions can also trigger)"
        ));
    }
    if opts.metric == Metric::Share {
        warnings.push(
            "share metric: fractions of each run's total; an overall slowdown is invisible and one regression lowers every other share"
                .into(),
        );
    }

    Ok(Comparison {
        tree,
        n_base: nb,
        n_cand: nc,
        base_total_mean,
        cand_total_mean,
        pooled_total_mean,
        stats: stats_v,
        tested,
        warnings,
        options: opts.clone(),
        unit,
        inputs: runs.iter().map(|p| p.meta.clone()).collect(),
        scale,
        fdr_diag,
        demoted_unstable,
    })
}

/// Recompute the `origin` flag for every node in `stats_v` from current verdicts.
/// Must be called after any step that changes verdicts (initial gates, stability demotion, or
/// cross-metric FDR re-evaluation).
pub(crate) fn recompute_origins(tree: &CallTree, stats_v: &mut [PathStat]) {
    for s in stats_v.iter_mut() {
        s.origin = false;
    }
    for node in 0..stats_v.len() {
        let v = stats_v[node].verdict;
        if !matches!(v, Verdict::Regression | Verdict::Improvement) {
            continue;
        }
        // Net change of all flagged callees (offsetting ones included), in this path's direction.
        let explained: f64 = tree.children[node]
            .iter()
            .filter(|&&c| {
                matches!(
                    stats_v[c as usize].verdict,
                    Verdict::Regression | Verdict::Improvement
                )
            })
            .map(|&c| stats_v[c as usize].delta_mean)
            .sum();
        let own = stats_v[node].delta_mean;
        stats_v[node].origin = explained * own.signum() < 0.5 * own.abs();
    }
}
