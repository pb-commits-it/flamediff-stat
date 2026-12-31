//! Multi-metric differential analysis (CPU, allocations, off-CPU switch events, custom channels)
//! and iterative call-path attribution trees.
//!
//! Determinism: channel ordering, pooled FDR ordering `(channel_name, pre-order node)`, cross-metric
//! path alignment, and seeded bootstrap intervals are 100% deterministic across processes for a
//! fixed input order.

use std::collections::{BTreeMap, HashSet};

use crate::compare::{CompareOptions, Comparison, Verdict, compare, recompute_origins};
use crate::error::Error;
use crate::profile::{Fnv1a64, FrameId, Profile};
use crate::stats::{self, Fdr, FdrDiagnostics};
use crate::tree::NodeId;

/// Maximum hops stored in one [`PathAttribution::blame_chain`], keeping attribution memory linear
/// even on arbitrarily deep stacks.
const MAX_BLAME_CHAIN: usize = 64;

/// Maximum node depth at which unflagged nodes materialize an owned `path` vector. Flagged nodes
/// always materialize their path, and [`crate::tree::CallTree::path`] recovers any node's path.
const INLINE_PATH_MAX_DEPTH: u32 = 64;

/// High-level category of a profiling metric channel.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum MetricKind {
    /// CPU time, cycles, instructions, or CPU samples.
    Cpu,
    /// Heap allocation bytes or object counts.
    Allocations,
    /// Off-CPU switch events or blocking/contention samples.
    ///
    /// Note: `perf` `sched:sched_switch` samples count context-switch events ("off-CPU switch
    /// events"), not off-CPU wall duration.
    OffCpu,
    /// Any other user-defined or unrecognized metric.
    Custom,
}

impl MetricKind {
    /// Stable lowercase name.
    pub fn name(self) -> &'static str {
        match self {
            MetricKind::Cpu => "cpu",
            MetricKind::Allocations => "allocations",
            MetricKind::OffCpu => "off-cpu",
            MetricKind::Custom => "custom",
        }
    }

    /// Honest human-readable description of what this channel category measures.
    pub fn label(self) -> &'static str {
        match self {
            MetricKind::Cpu => "CPU",
            MetricKind::Allocations => "allocations",
            MetricKind::OffCpu => "off-CPU switch events",
            MetricKind::Custom => "custom metric",
        }
    }
}

/// Infer [`MetricKind`] from a channel label and unit string.
///
/// `sched:sched_switch` events are classified as [`MetricKind::OffCpu`] (off-CPU switch events,
/// not off-CPU wall duration).
pub fn infer_metric_kind(label: &str, unit: &str) -> MetricKind {
    let hay = format!(
        "{} {}",
        label.to_ascii_lowercase(),
        unit.to_ascii_lowercase()
    );
    if hay.contains("alloc")
        || hay.contains("inuse_space")
        || hay.contains("inuse_objects")
        || hay.contains("heap")
        || hay.contains("malloc")
    {
        return MetricKind::Allocations;
    }
    if hay.contains("offcpu")
        || hay.contains("off-cpu")
        || hay.contains("off_cpu")
        || hay.contains("sched_switch")
        || hay.contains("sched:sched_switch")
        || hay.contains("block")
        || hay.contains("mutex")
        || hay.contains("contention")
        || hay.contains("sleep")
        || hay.contains("delay")
    {
        return MetricKind::OffCpu;
    }
    if hay.contains("cpu")
        || hay.contains("cycle")
        || hay.contains("instruction")
        || hay.contains("sample")
        || hay.contains("nanosecond")
        || hay.contains("clock")
    {
        return MetricKind::Cpu;
    }
    MetricKind::Custom
}

/// Self-vs-callee change attribution for one node in a [`Comparison`] call tree.
#[derive(Clone, Debug)]
pub struct PathAttribution {
    /// Node id in [`Comparison::tree`].
    pub node: NodeId,
    /// Root-child-first frame path (always populated for flagged nodes and depths `<= 64`; call
    /// `cmp.tree.path(node)` for deeper unflagged nodes).
    pub path: Vec<FrameId>,
    /// Mean change in self weight (`cand_self_mean - base_self_mean`).
    pub self_delta_mean: f64,
    /// Sum of `(child.cand_mean - child.base_mean)` over ALL direct children in the tree,
    /// including `Verdict::Untested` children.
    pub callee_delta_mean: f64,
    /// Mean change in inclusive weight (`cand_mean - base_mean`).
    pub inclusive_delta_mean: f64,
    /// Fraction of inclusive mean change attributable to this frame's own self weight; `None`
    /// when `|inclusive_delta_mean| < 1e-12 * cmp.scale` or non-finite.
    pub self_share_of_change: Option<f64>,
    /// Downward chain of dominant same-direction callees starting at `node` (up to 64 hops).
    pub blame_chain: Vec<NodeId>,
    /// Mirrors [`crate::compare::PathStat::origin`].
    pub is_origin: bool,
}

/// Call-path attribution tree built iteratively in post-order from a [`Comparison`].
#[derive(Clone, Debug)]
pub struct AttributionTree {
    /// One [`PathAttribution`] entry per tree node, indexed by [`NodeId`].
    pub nodes: Vec<PathAttribution>,
}

impl AttributionTree {
    /// Build an [`AttributionTree`] iteratively via [`crate::tree::CallTree::postorder`].
    pub fn from_comparison(cmp: &Comparison) -> Self {
        let n = cmp.tree.len();
        let mut nodes: Vec<Option<PathAttribution>> = vec![None; n];
        let mut dominant_child: Vec<Option<NodeId>> = vec![None; n];
        let eps = 1e-12 * cmp.scale;

        for node in cmp.tree.postorder() {
            let s = &cmp.stats[node as usize];
            let self_delta_mean = s.cand_self_mean - s.base_self_mean;
            let inclusive_delta_mean = s.delta_mean;
            let mut callee_delta_mean = 0.0;
            let mut best_child: Option<(NodeId, f64)> = None;
            let own_sign = inclusive_delta_mean.signum();

            // Sum over ALL direct children, including untested ones, for exact conservation.
            for &c in &cmp.tree.children[node as usize] {
                let cs = &cmp.stats[c as usize];
                let cd = cs.cand_mean - cs.base_mean;
                callee_delta_mean += cd;
                if inclusive_delta_mean != 0.0 && cd * own_sign > 0.0 {
                    let mag = cd.abs();
                    if best_child.is_none_or(|(_, best)| mag > best) {
                        best_child = Some((c, mag));
                    }
                }
            }
            dominant_child[node as usize] = best_child.map(|(c, _)| c);

            let self_share_of_change = if inclusive_delta_mean.abs() < eps {
                None
            } else {
                let r = self_delta_mean / inclusive_delta_mean;
                if r.is_finite() { Some(r) } else { None }
            };

            let flagged = matches!(s.verdict, Verdict::Regression | Verdict::Improvement);
            let path = if flagged || cmp.tree.depth[node as usize] <= INLINE_PATH_MAX_DEPTH {
                cmp.tree.path(node)
            } else {
                Vec::new()
            };

            let mut blame_chain = Vec::new();
            if flagged {
                let mut cur = node;
                for _ in 0..MAX_BLAME_CHAIN {
                    blame_chain.push(cur);
                    let cur_s = &cmp.stats[cur as usize];
                    let cur_self = cur_s.cand_self_mean - cur_s.base_self_mean;
                    if cur_s.origin
                        || cur_self * cur_s.delta_mean.signum() >= 0.5 * cur_s.delta_mean.abs()
                    {
                        break;
                    }
                    match dominant_child[cur as usize] {
                        Some(next) => cur = next,
                        None => break,
                    }
                }
            }

            nodes[node as usize] = Some(PathAttribution {
                node,
                path,
                self_delta_mean,
                callee_delta_mean,
                inclusive_delta_mean,
                self_share_of_change,
                blame_chain,
                is_origin: s.origin && flagged,
            });
        }

        AttributionTree {
            nodes: nodes
                .into_iter()
                .map(|o| o.expect("postorder visits every node"))
                .collect(),
        }
    }

    /// Flagged origin nodes ranked by `|inclusive_delta_mean|` descending, breaking ties by node id.
    pub fn origins_ranked(&self) -> Vec<&PathAttribution> {
        let mut out: Vec<&PathAttribution> = self.nodes.iter().filter(|n| n.is_origin).collect();
        out.sort_by(|a, b| {
            b.inclusive_delta_mean
                .abs()
                .total_cmp(&a.inclusive_delta_mean.abs())
                .then(a.node.cmp(&b.node))
        });
        out
    }
}

/// One metric channel fed into [`compare_multi`].
#[derive(Clone, Debug)]
pub struct MetricChannel {
    /// Unique channel label (e.g. `"cpu"`, `"alloc_space"`, `"sched:sched_switch"`).
    pub name: String,
    /// Metric category used to classify cross-metric tradeoffs.
    pub kind: MetricKind,
    /// Baseline runs for this channel.
    pub baseline: Vec<Profile>,
    /// Candidate runs for this channel.
    pub candidate: Vec<Profile>,
}

/// Options for [`compare_multi`].
#[derive(Clone, Debug)]
pub struct MultiCompareOptions {
    /// Per-channel statistical comparison options.
    pub compare: CompareOptions,
    /// Pool all tested p-values across channels into one global FDR family (`true` by default).
    pub global_fdr: bool,
}

impl Default for MultiCompareOptions {
    fn default() -> Self {
        MultiCompareOptions {
            compare: CompareOptions::default(),
            global_fdr: true,
        }
    }
}

/// Classification of how a call path changed across multiple metric channels.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum TradeoffKind {
    /// Path regressed in two or more channels with no improvements.
    RegressionAcrossMetrics,
    /// Path improved in two or more channels with no regressions.
    ImprovementAcrossMetrics,
    /// Opposite significant changes between a CPU channel and an Allocations channel.
    CpuAllocTradeoff,
    /// Opposite significant changes between a CPU channel and an Off-CPU channel.
    CpuOffCpuTradeoff,
    /// Opposite significant changes across other channel combinations.
    MixedTradeoff,
}

impl TradeoffKind {
    /// Stable lowercase name.
    pub fn name(self) -> &'static str {
        match self {
            TradeoffKind::RegressionAcrossMetrics => "regression-across-metrics",
            TradeoffKind::ImprovementAcrossMetrics => "improvement-across-metrics",
            TradeoffKind::CpuAllocTradeoff => "cpu-alloc-tradeoff",
            TradeoffKind::CpuOffCpuTradeoff => "cpu-offcpu-tradeoff",
            TradeoffKind::MixedTradeoff => "mixed-tradeoff",
        }
    }
}

/// One channel's verdict for a path aligned across channels.
#[derive(Clone, Debug)]
pub struct CrossMetricEntry {
    /// Channel name.
    pub channel: String,
    /// Channel category.
    pub kind: MetricKind,
    /// Node id in that channel's call tree.
    pub node: NodeId,
    /// Final verdict in that channel.
    pub verdict: Verdict,
    /// Origin flag in that channel.
    pub origin: bool,
    /// Hodges-Lehmann shift divided by the channel's scale.
    pub hl_of_total: f64,
    /// Mean change divided by the channel's scale.
    pub delta_of_total: f64,
    /// Final (pooled or local) q-value in that channel.
    pub q: f64,
}

/// A call path flagged in two or more metric channels.
#[derive(Clone, Debug)]
pub struct CrossMetricPath {
    /// Normalized frame path (root's child first).
    pub path: Vec<FrameId>,
    /// Classified cross-metric relationship.
    pub tradeoff: TradeoffKind,
    /// Entries per channel in deterministic channel-name order.
    pub entries: Vec<CrossMetricEntry>,
}

/// Per-channel output of [`compare_multi`].
#[derive(Debug)]
pub struct ChannelResult {
    /// Channel label.
    pub name: String,
    /// Channel category.
    pub kind: MetricKind,
    /// Statistical comparison result (with final pooled q-values and verdicts when `global_fdr`).
    pub comparison: Comparison,
    /// Call-path attribution tree built from the final comparison verdicts.
    pub attribution: AttributionTree,
}

/// Output of [`compare_multi`].
#[derive(Debug)]
pub struct MultiComparison {
    /// Per-channel results in deterministic sorted `name` order.
    pub channels: Vec<ChannelResult>,
    /// Call paths flagged across multiple channels, in deterministic sorted path order.
    pub cross_metric: Vec<CrossMetricPath>,
    /// Whether p-values were pooled across channels for global FDR.
    pub global_fdr: bool,
    /// Summary FDR diagnostics across the combined tested family.
    pub global_fdr_diag: FdrDiagnostics,
    /// Cross-metric warnings (including PRDS caution when pooled BH is used on >= 2 channels).
    pub warnings: Vec<String>,
}

impl MultiComparison {
    /// True if any channel has at least one flagged regression.
    pub fn any_regression(&self) -> bool {
        self.channels.iter().any(|c| c.comparison.regressions() > 0)
    }

    /// Total number of flagged regressions summed across all channels.
    pub fn total_regressions(&self) -> usize {
        self.channels
            .iter()
            .map(|c| c.comparison.regressions())
            .sum()
    }

    /// Total number of flagged improvements summed across all channels.
    pub fn total_improvements(&self) -> usize {
        self.channels
            .iter()
            .map(|c| c.comparison.improvements())
            .sum()
    }

    /// Total number of paths demoted by `--require-stable` across all channels.
    pub fn total_demoted_unstable(&self) -> usize {
        self.channels
            .iter()
            .map(|c| c.comparison.demoted_unstable)
            .sum()
    }
}

/// Derive a channel-specific bootstrap seed so channels sharing one [`crate::FrameTable`] receive
/// independent bootstrap RNG streams.
pub fn channel_seed(base_seed: u64, channel_name: &str) -> u64 {
    let mut h = Fnv1a64::new();
    h.update(b"fds-chan-v1\0");
    h.update(channel_name.as_bytes());
    base_seed ^ h.finish()
}

fn classify_tradeoff(entries: &[CrossMetricEntry]) -> TradeoffKind {
    let has_reg = entries.iter().any(|e| e.verdict == Verdict::Regression);
    let has_imp = entries.iter().any(|e| e.verdict == Verdict::Improvement);
    if has_reg && !has_imp {
        return TradeoffKind::RegressionAcrossMetrics;
    }
    if has_imp && !has_reg {
        return TradeoffKind::ImprovementAcrossMetrics;
    }
    let opposite = |a: MetricKind, b: MetricKind| -> bool {
        let mut a_reg = false;
        let mut a_imp = false;
        let mut b_reg = false;
        let mut b_imp = false;
        for e in entries {
            if e.kind == a {
                a_reg |= e.verdict == Verdict::Regression;
                a_imp |= e.verdict == Verdict::Improvement;
            }
            if e.kind == b {
                b_reg |= e.verdict == Verdict::Regression;
                b_imp |= e.verdict == Verdict::Improvement;
            }
        }
        (a_reg && b_imp) || (a_imp && b_reg)
    };
    if opposite(MetricKind::Cpu, MetricKind::Allocations) {
        TradeoffKind::CpuAllocTradeoff
    } else if opposite(MetricKind::Cpu, MetricKind::OffCpu) {
        TradeoffKind::CpuOffCpuTradeoff
    } else {
        TradeoffKind::MixedTradeoff
    }
}

/// Run multi-metric differential analysis across `channels` with optional global FDR pooling,
/// call-path attribution trees, and cross-metric tradeoff detection.
pub fn compare_multi(
    channels: &[MetricChannel],
    opts: &MultiCompareOptions,
) -> Result<MultiComparison, Error> {
    if channels.is_empty() {
        return Err(Error::Input(
            "multi-metric comparison requires at least one channel".into(),
        ));
    }
    let mut seen_names: HashSet<&str> = HashSet::with_capacity(channels.len());
    for ch in channels {
        if ch.name.trim().is_empty() {
            return Err(Error::Input("channel name must not be empty".into()));
        }
        if !seen_names.insert(ch.name.as_str()) {
            return Err(Error::Input(format!(
                "duplicate channel name {:?}",
                crate::report::sanitize(&ch.name)
            )));
        }
    }

    // Sort channels deterministically by name before running comparisons and pooling FDR.
    let mut order: Vec<usize> = (0..channels.len()).collect();
    order.sort_by(|&a, &b| channels[a].name.cmp(&channels[b].name));

    let mut raw_results: Vec<(String, MetricKind, Comparison)> = Vec::with_capacity(channels.len());
    for idx in order {
        let ch = &channels[idx];
        let mut ch_opts = opts.compare.clone();
        ch_opts.seed = channel_seed(opts.compare.seed, &ch.name);
        let cmp = compare(&ch.baseline, &ch.candidate, &ch_opts)?;
        raw_results.push((ch.name.clone(), ch.kind, cmp));
    }

    // Collect tested hypotheses in deterministic (channel_name_sorted, pre-order node) order.
    let mut pooled_entries: Vec<(usize, NodeId)> = Vec::new();
    let mut pooled_p: Vec<f64> = Vec::new();
    for (ch_idx, (_, _, cmp)) in raw_results.iter().enumerate() {
        for node in cmp.tree.preorder() {
            let s = &cmp.stats[node as usize];
            if s.verdict != Verdict::Untested {
                pooled_entries.push((ch_idx, node));
                pooled_p.push(s.p);
            }
        }
    }

    let global_fdr_diag = if opts.global_fdr {
        let pooled_q = stats::adjust(&pooled_p, opts.compare.fdr);
        let diag = stats::fdr_diagnostics(&pooled_p, &pooled_q, opts.compare.alpha);

        // Reset demotion counters before re-evaluating verdicts under global q-values.
        for (_, _, cmp) in &mut raw_results {
            cmp.demoted_unstable = 0;
            for s in &mut cmp.stats {
                s.demoted_unstable = false;
            }
        }

        for (k, &(ch_idx, node)) in pooled_entries.iter().enumerate() {
            let cmp = &mut raw_results[ch_idx].2;
            let min_delta = cmp.options.min_delta * cmp.scale;
            let s = &mut cmp.stats[node as usize];
            s.q = pooled_q[k];
            let ci_ok = cmp
                .options
                .max_ci_width
                .is_none_or(|w| s.ci.1 - s.ci.0 <= w * cmp.scale);
            let mut v = Verdict::Unchanged;
            if s.q <= cmp.options.alpha && ci_ok {
                if s.hl >= min_delta && s.delta_mean > 0.0 && s.ci.0 > 0.0 {
                    v = Verdict::Regression;
                } else if -s.hl >= min_delta && s.delta_mean < 0.0 && s.ci.1 < 0.0 {
                    v = Verdict::Improvement;
                }
            }
            // Derive outlier_driven from the stored LOO extremes using the FINAL pooled verdict
            // so paths flagged only after pooling are never skipped by `--require-stable`.
            s.stability.outlier_driven = s.stability.is_outlier_driven(v, min_delta);
            if cmp.options.require_stable
                && matches!(v, Verdict::Regression | Verdict::Improvement)
                && s.stability.outlier_driven
            {
                s.verdict = Verdict::Unchanged;
                s.demoted_unstable = true;
                cmp.demoted_unstable += 1;
            } else {
                s.verdict = v;
                s.demoted_unstable = false;
            }
        }

        for (_, _, cmp) in &mut raw_results {
            recompute_origins(&cmp.tree, &mut cmp.stats);
            let mut ch_p = Vec::with_capacity(cmp.tested);
            let mut ch_q = Vec::with_capacity(cmp.tested);
            for node in cmp.tree.preorder() {
                let s = &cmp.stats[node as usize];
                if s.verdict != Verdict::Untested {
                    ch_p.push(s.p);
                    ch_q.push(s.q);
                }
            }
            cmp.fdr_diag = stats::fdr_diagnostics(&ch_p, &ch_q, cmp.options.alpha);
        }
        diag
    } else {
        let local_q: Vec<f64> = pooled_entries
            .iter()
            .map(|&(ch_idx, node)| raw_results[ch_idx].2.stats[node as usize].q)
            .collect();
        stats::fdr_diagnostics(&pooled_p, &local_q, opts.compare.alpha)
    };

    let mut channel_results = Vec::with_capacity(raw_results.len());
    for (name, kind, cmp) in raw_results {
        let attribution = AttributionTree::from_comparison(&cmp);
        channel_results.push(ChannelResult {
            name,
            kind,
            comparison: cmp,
            attribution,
        });
    }

    // Align flagged call paths across channels in deterministic sorted order.
    let mut by_path: BTreeMap<Vec<FrameId>, Vec<CrossMetricEntry>> = BTreeMap::new();
    for ch in &channel_results {
        for node in ch.comparison.tree.preorder() {
            if node == 0 {
                continue;
            }
            let s = &ch.comparison.stats[node as usize];
            if !matches!(s.verdict, Verdict::Regression | Verdict::Improvement) {
                continue;
            }
            let path = ch.comparison.tree.path(node);
            by_path.entry(path).or_default().push(CrossMetricEntry {
                channel: ch.name.clone(),
                kind: ch.kind,
                node,
                verdict: s.verdict,
                origin: s.origin,
                hl_of_total: s.hl / ch.comparison.scale,
                delta_of_total: s.delta_mean / ch.comparison.scale,
                q: s.q,
            });
        }
    }
    let mut cross_metric = Vec::new();
    for (path, entries) in by_path {
        if entries.len() < 2 {
            continue;
        }
        let tradeoff = classify_tradeoff(&entries);
        cross_metric.push(CrossMetricPath {
            path,
            tradeoff,
            entries,
        });
    }

    let mut warnings = Vec::new();
    if opts.global_fdr && opts.compare.fdr == Fdr::Bh && channel_results.len() >= 2 {
        warnings.push(
            "pooled BH assumes positive dependence (PRDS), which negatively correlated cross-metric tradeoffs (e.g. CPU vs allocations) can violate; use --fdr by for multi-metric CI gating"
                .into(),
        );
    }

    Ok(MultiComparison {
        channels: channel_results,
        cross_metric,
        global_fdr: opts.global_fdr,
        global_fdr_diag,
        warnings,
    })
}
