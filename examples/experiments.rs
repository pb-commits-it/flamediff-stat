//! Reproducible experiments behind the README numbers.
//!
//! ```text
//! cargo run --release --example experiments -- <corpus-dir> <out.json> [--alpha A] [--splits K] [--synthetic N]
//! ```
//!
//! `<corpus-dir>` holds `perf/`, `pprof/`, `pyspy/` with `base-NN`, `slow3-NN`, `slow10-NN` runs
//! (see `bench/corpus/README.md`). Everything uses the library defaults unless overridden, and a
//! fixed seed, so a rerun on the same corpus gives the same numbers.

use std::collections::{HashMap, HashSet};
use std::fmt::Write as _;
use std::path::{Path, PathBuf};
use std::time::Instant;

use flamediff_stat::normalize::NormalizeOptions;
use flamediff_stat::report::{json_num, json_str};
use flamediff_stat::stats::{Rng, mean};
use flamediff_stat::tree::CallTree;
use flamediff_stat::{
    CompareOptions, Comparison, Format, FrameTable, Metric, ParseOptions, Profile, Verdict,
    compare, parse_profile,
};

struct Args {
    corpus: PathBuf,
    out: PathBuf,
    alpha: Option<f64>,
    metric: Option<String>,
    splits: u32,
    synthetic: u32,
}

fn parse_args() -> Args {
    let mut it = std::env::args().skip(1);
    let corpus = PathBuf::from(it.next().expect("corpus dir"));
    let out = PathBuf::from(it.next().expect("output json"));
    let mut a = Args {
        corpus,
        out,
        alpha: None,
        metric: None,
        splits: 200,
        synthetic: 2000,
    };
    while let Some(flag) = it.next() {
        let v = it.next().expect("flag value");
        match flag.as_str() {
            "--alpha" => a.alpha = Some(v.parse().unwrap()),
            "--metric" => a.metric = Some(v),
            "--splits" => a.splits = v.parse().unwrap(),
            "--synthetic" => a.synthetic = v.parse().unwrap(),
            _ => panic!("unknown flag {flag}"),
        }
    }
    a
}

fn files(dir: &Path, prefix: &str) -> Vec<PathBuf> {
    let mut v: Vec<PathBuf> = std::fs::read_dir(dir)
        .unwrap_or_else(|e| panic!("{}: {e}", dir.display()))
        .map(|e| e.unwrap().path())
        .filter(|p| {
            let n = p.file_name().unwrap().to_string_lossy().to_string();
            n.starts_with(&format!("{prefix}-")) && !n.ends_with(".txt")
        })
        .collect();
    v.sort();
    v
}

fn load(paths: &[PathBuf], table: &mut FrameTable) -> Vec<Profile> {
    paths
        .iter()
        .map(|p| {
            let bytes = std::fs::read(p).unwrap();
            parse_profile(
                &p.display().to_string(),
                &bytes,
                None,
                &ParseOptions::default(),
                table,
            )
            .unwrap()
        })
        .collect()
}

fn shuffle(rng: &mut Rng, v: &mut [usize]) {
    for i in (1..v.len()).rev() {
        let j = rng.below(i as u64 + 1) as usize;
        v.swap(i, j);
    }
}

fn pick(runs: &[Profile], idx: &[usize]) -> Vec<Profile> {
    idx.iter().map(|&i| runs[i].clone()).collect()
}

/// Clopper–Pearson 95% interval for k successes in n trials (bisection on the binomial CDF).
fn clopper_pearson(k: u64, n: u64) -> (f64, f64) {
    fn cdf(k: u64, n: u64, p: f64) -> f64 {
        // P(X <= k), computed in log space
        let mut total = 0.0;
        let mut logc = 0.0f64; // log C(n, 0)
        for i in 0..=k {
            if i > 0 {
                logc += ((n - i + 1) as f64).ln() - (i as f64).ln();
            }
            let lp = if p <= 0.0 {
                if i == 0 { 0.0 } else { f64::NEG_INFINITY }
            } else if p >= 1.0 {
                if i == n { 0.0 } else { f64::NEG_INFINITY }
            } else {
                logc + i as f64 * p.ln() + (n - i) as f64 * (1.0 - p).ln()
            };
            total += lp.exp();
        }
        total.min(1.0)
    }
    let solve = |f: &dyn Fn(f64) -> bool| {
        let (mut lo, mut hi) = (0.0f64, 1.0f64);
        for _ in 0..100 {
            let mid = (lo + hi) / 2.0;
            if f(mid) { hi = mid } else { lo = mid }
        }
        (lo + hi) / 2.0
    };
    let lower = if k == 0 {
        0.0
    } else {
        // smallest p with P(X >= k) >= 0.025  <=>  1 - cdf(k-1) >= 0.025
        solve(&|p| 1.0 - cdf(k - 1, n, p) >= 0.025)
    };
    let upper = if k == n {
        1.0
    } else {
        // smallest p with cdf(k) <= 0.025
        solve(&|p| cdf(k, n, p) <= 0.025)
    };
    (lower, upper)
}

/// Leaf of the injected change in each workload.
fn is_target(names: &[&str]) -> bool {
    names
        .last()
        .is_some_and(|l| *l == "fds_workload::mix" || *l == "main.mix" || l.starts_with("mix ("))
}

struct SourceResult {
    json: String,
    summary: String,
}

fn run_source(name: &str, dir: &Path, opts: &CompareOptions, splits: u32) -> SourceResult {
    let mut table = FrameTable::new(NormalizeOptions::default());
    let base = load(&files(dir, "base"), &mut table);
    let slow3 = load(&files(dir, "slow3"), &mut table);
    let slow10 = load(&files(dir, "slow10"), &mut table);
    let n = base.len();
    let half = n / 2;
    let mut rng = Rng::new(0x5eed_0001);

    // C1: A/A resplits of the base runs. C3: single-run naive diff on the same splits.
    let mut aa_flagged = 0usize;
    let mut aa_splits_flagged = 0u32;
    let mut aa_tested = 0usize;
    let mut naive_flagged_total = 0usize;
    let mut naive_pairs_flagged = 0u32;
    let mut aa_ms = Vec::new();
    for _ in 0..splits {
        let mut idx: Vec<usize> = (0..n).collect();
        shuffle(&mut rng, &mut idx);
        let (b, c) = (pick(&base, &idx[..half]), pick(&base, &idx[half..]));
        let t0 = Instant::now();
        let cmp = compare(&b, &c, opts).unwrap();
        aa_ms.push(t0.elapsed().as_secs_f64() * 1e3);
        let f = cmp.regressions() + cmp.improvements();
        aa_tested = cmp.tested;
        aa_flagged += f;
        if f > 0 {
            aa_splits_flagged += 1;
        }
        let k = naive_diff(&b[0], &c[0], opts.min_delta);
        naive_flagged_total += k;
        if k > 0 {
            naive_pairs_flagged += 1;
        }
    }

    // C4: power on the injected regressions, 10 vs 10 and 5 vs 5 subsets of 20 vs 20 runs.
    let mut power_json = Vec::new();
    let mut power_summary = String::new();
    for (vname, cand) in [("slow3", &slow3), ("slow10", &slow10)] {
        for k in [5usize, 10] {
            let mut hit = 0u32;
            let mut other_origins = 0usize;
            let mut deltas = Vec::new();
            for _ in 0..splits {
                let mut bi: Vec<usize> = (0..base.len()).collect();
                let mut ci: Vec<usize> = (0..cand.len()).collect();
                shuffle(&mut rng, &mut bi);
                shuffle(&mut rng, &mut ci);
                let cmp = compare(&pick(&base, &bi[..k]), &pick(cand, &ci[..k]), opts).unwrap();
                let mut found = false;
                for s in cmp.flagged(Verdict::Regression) {
                    let names = cmp.path_names(s.node, &table);
                    if is_target(&names) {
                        found = true;
                        deltas.push(s.delta_mean / cmp.scale);
                    } else if s.origin {
                        other_origins += 1;
                    }
                }
                for s in cmp.flagged(Verdict::Improvement) {
                    if s.origin {
                        other_origins += 1;
                    }
                }
                if found {
                    hit += 1;
                }
            }
            let rate = f64::from(hit) / f64::from(splits);
            let _ = write!(power_summary, " {vname}@{k}v{k}={:.1}%", rate * 100.0);
            power_json.push(format!(
                "{{\"variant\": {}, \"runs_per_side\": {k}, \"subsets\": {splits}, \"target_flagged\": {hit}, \"rate\": {}, \"other_origins_flagged\": {other_origins}, \"median_delta_of_total\": {}}}",
                json_str(vname),
                json_num(rate),
                json_num(if deltas.is_empty() { f64::NAN } else { flamediff_stat::stats::median(&deltas) })
            ));
        }
    }

    // Full 20 vs 20 comparisons, as the README tables show them.
    let full10 = compare(&base, &slow10, opts).unwrap();
    let full3 = compare(&base, &slow3, opts).unwrap();
    let describe = |cmp: &Comparison| {
        let origins: Vec<String> = cmp
            .flagged(Verdict::Regression)
            .into_iter()
            .chain(cmp.flagged(Verdict::Improvement))
            .filter(|s| s.origin)
            .map(|s| {
                format!(
                    "{{\"path_leaf\": {}, \"verdict\": {}, \"delta_of_total\": {}, \"relative\": {}, \"ci_of_total\": [{}, {}], \"q\": {}}}",
                    json_str(cmp.path_names(s.node, &table).last().copied().unwrap_or("all")),
                    json_str(s.verdict.name()),
                    json_num(s.delta_mean / cmp.scale),
                    json_num(s.delta_mean / s.base_mean),
                    json_num(s.ci.0 / cmp.scale),
                    json_num(s.ci.1 / cmp.scale),
                    json_num(s.q)
                )
            })
            .collect();
        format!(
            "{{\"tested\": {}, \"regressions\": {}, \"improvements\": {}, \"total_change\": {}, \"origins\": [{}]}}",
            cmp.tested,
            cmp.regressions(),
            cmp.improvements(),
            json_num((cmp.cand_total_mean - cmp.base_total_mean) / cmp.base_total_mean),
            origins.join(", ")
        )
    };

    // Run-to-run noise: coefficient of variation of the run totals.
    let totals: Vec<f64> = base.iter().map(|p| p.meta.total_weight).collect();
    let m = mean(&totals);
    let cv = (totals.iter().map(|t| (t - m) * (t - m)).sum::<f64>() / (totals.len() - 1) as f64)
        .sqrt()
        / m;
    let tree = CallTree::build(&base.iter().collect::<Vec<_>>(), usize::MAX).unwrap();

    let summary = format!(
        "{name}: A/A {aa_flagged} flagged paths in {aa_splits_flagged}/{splits} splits ({aa_tested} tested); naive single-run diff flagged >=1 path in {naive_pairs_flagged}/{splits} pairs ({naive_flagged_total} paths); power{power_summary}; run-total CV {:.1}%",
        cv * 100.0
    );
    let json = format!(
        "{{\"source\": {}, \"runs\": {{\"base\": {}, \"slow3\": {}, \"slow10\": {}}}, \"tree_nodes\": {}, \"run_total_cv\": {}, \"aa\": {{\"splits\": {splits}, \"runs_per_side\": {half}, \"tested_paths\": {aa_tested}, \"flagged_paths\": {aa_flagged}, \"splits_with_flags\": {aa_splits_flagged}, \"median_ms_per_compare\": {}}}, \"naive_single_run\": {{\"pairs\": {splits}, \"pairs_with_flags\": {naive_pairs_flagged}, \"flagged_paths\": {naive_flagged_total}, \"rule\": \"|share difference| >= min_delta on any path\"}}, \"power\": [{}], \"full_20v20\": {{\"slow3\": {}, \"slow10\": {}}}}}",
        json_str(name),
        base.len(),
        slow3.len(),
        slow10.len(),
        tree.len(),
        json_num(cv),
        json_num(flamediff_stat::stats::median(&aa_ms)),
        power_json.join(", "),
        describe(&full3),
        describe(&full10),
    );
    SourceResult { json, summary }
}

/// `difffolded.pl` semantics: one run each, any path whose share changed by at least `min_delta`.
fn naive_diff(a: &Profile, b: &Profile, min_delta: f64) -> usize {
    let tree = CallTree::build(&[a, b], usize::MAX).unwrap();
    let (ta, tb) = (a.meta.total_weight, b.meta.total_weight);
    (1..tree.len() as u32)
        .filter(|&n| {
            let r = tree.row(n);
            (r[1] / tb - r[0] / ta).abs() >= min_delta
        })
        .count()
}

/// C5: alignment of candidate weight to baseline paths across two builds, raw vs normalized, and
/// within-build merges (distinct raw symbols of one build that normalize to the same name).
fn alignment(dir: &Path) -> String {
    let mut out = Vec::new();
    for (label, opts) in [
        ("raw", NormalizeOptions::none()),
        ("normalized", NormalizeOptions::default()),
    ] {
        let mut table = FrameTable::new(opts);
        let base = load(&files(dir, "base"), &mut table);
        let cand = load(&files(dir, "slow10"), &mut table);
        let mut base_paths: HashSet<&[u32]> = HashSet::new();
        for p in &base {
            for k in p.stacks.keys() {
                base_paths.insert(k);
            }
        }
        let unknown = table.lookup("[unknown]");
        let (mut total, mut aligned, mut unknown_w) = (0.0, 0.0, 0.0);
        for p in &cand {
            for (k, w) in &p.stacks {
                total += w;
                if unknown.is_some() && k.last().copied() == unknown {
                    unknown_w += w;
                } else if base_paths.contains(&k[..]) {
                    aligned += w;
                }
            }
        }
        out.push(format!(
            "\"{label}\": {{\"aligned_weight_fraction\": {}, \"unknown_leaf_fraction\": {}, \"distinct_frames\": {}}}",
            json_num(aligned / (total - unknown_w)),
            json_num(unknown_w / total),
            table.len()
        ));
    }
    // Within-build merges, on the baseline build's raw symbols.
    let mut raw = FrameTable::new(NormalizeOptions::none());
    let _ = load(&files(dir, "base"), &mut raw);
    let mut by_norm: HashMap<String, Vec<String>> = HashMap::new();
    for id in 0..raw.len() as u32 {
        let r = raw.name(id).to_string();
        let n = flamediff_stat::normalize::normalize_symbol(&r, &NormalizeOptions::default())
            .into_owned();
        by_norm.entry(n).or_default().push(r);
    }
    let mut merges: Vec<String> = by_norm
        .iter()
        .filter(|(_, v)| v.len() > 1)
        .map(|(k, v)| format!("{{\"normalized\": {}, \"raw\": {}}}", json_str(k), v.len()))
        .collect();
    merges.sort();
    format!(
        "{{{}, \"within_build_merges\": [{}]}}",
        out.join(", "),
        merges.join(", ")
    )
}

/// Synthetic runs: a fixed call tree; per run a host speed factor and per-path jitter (lognormal),
/// then Poisson sampling of each leaf's self weight.
struct Synth {
    /// (path frames, expected samples) per leaf
    leaves: Vec<(Vec<u32>, f64)>,
    sigma_run: f64,
    sigma_path: f64,
}

fn normal(rng: &mut Rng) -> f64 {
    let u1 = rng.unit().max(1e-300);
    let u2 = rng.unit();
    (-2.0 * u1.ln()).sqrt() * (std::f64::consts::TAU * u2).cos()
}

fn poisson(rng: &mut Rng, lambda: f64) -> f64 {
    if lambda < 50.0 {
        let l = (-lambda).exp();
        let mut k = 0.0;
        let mut p = 1.0;
        loop {
            p *= rng.unit();
            if p <= l {
                return k;
            }
            k += 1.0;
        }
    }
    (lambda + lambda.sqrt() * normal(rng)).round().max(0.0)
}

impl Synth {
    fn new(table: &mut FrameTable) -> Synth {
        // 24 leaves under 6 mid-level functions under main; Zipf-like weights, 2,000 samples/run.
        let main = table.intern_normalized("synth", "main").unwrap();
        let mut leaves = Vec::new();
        let mut weights = Vec::new();
        for m in 0..6 {
            let mid = table
                .intern_normalized("synth", &format!("stage{m}"))
                .unwrap();
            for l in 0..4 {
                let leaf = table
                    .intern_normalized("synth", &format!("stage{m}::leaf{l}"))
                    .unwrap();
                leaves.push(vec![main, mid, leaf]);
                weights.push(1.0 / (1.0 + (m * 4 + l) as f64));
            }
        }
        let sum: f64 = weights.iter().sum();
        Synth {
            leaves: leaves
                .into_iter()
                .zip(weights)
                .map(|(p, w)| (p, 2000.0 * w / sum))
                .collect(),
            sigma_run: 0.05,
            sigma_path: 0.03,
        }
    }

    fn run(&self, rng: &mut Rng, id: u64, slow_leaf: Option<(usize, f64)>) -> Profile {
        let speed = (self.sigma_run * normal(rng)).exp();
        let mut stacks = Vec::with_capacity(self.leaves.len());
        for (i, (path, lambda)) in self.leaves.iter().enumerate() {
            let jitter = (self.sigma_path * normal(rng)).exp();
            let mut l = lambda * speed * jitter;
            if let Some((leaf, f)) = slow_leaf {
                if leaf == i {
                    l *= 1.0 + f;
                }
            }
            stacks.push((path.clone(), poisson(rng, l)));
        }
        Profile::from_stacks(
            &format!("synth-{id}"),
            Format::Collapsed,
            "samples",
            &stacks,
        )
        .unwrap()
    }

    /// The leaf's weight in one run (same model as `run`, without building a profile).
    fn leaf_weight(&self, rng: &mut Rng, leaf: usize, slow: f64) -> f64 {
        let speed = (self.sigma_run * normal(rng)).exp();
        let mut w = 0.0;
        for (i, (_, lambda)) in self.leaves.iter().enumerate() {
            let jitter = (self.sigma_path * normal(rng)).exp();
            if i == leaf {
                w = poisson(rng, lambda * speed * jitter * (1.0 + slow));
            }
        }
        w
    }

    /// Population Hodges–Lehmann shift of the leaf (the estimand of the CI): the median of
    /// candidate − baseline differences, from 3,000 x 3,000 simulated runs.
    fn population_hl(&self, rng: &mut Rng, leaf: usize, slow: f64) -> f64 {
        let b: Vec<f64> = (0..3000)
            .map(|_| self.leaf_weight(rng, leaf, 0.0))
            .collect();
        let c: Vec<f64> = (0..3000)
            .map(|_| self.leaf_weight(rng, leaf, slow))
            .collect();
        flamediff_stat::stats::hodges_lehmann(&b, &c)
    }
}

fn synthetic(opts: &CompareOptions, experiments: u32) -> String {
    let mut table = FrameTable::new(NormalizeOptions::none());
    let synth = Synth::new(&mut table);
    let mut rng = Rng::new(0x5eed_0002);
    let mut id = 0u64;
    let mut parts = Vec::new();
    for n in [5usize, 10, 20] {
        // Complete null.
        let mut with_flags = 0u64;
        for _ in 0..experiments {
            let mut runs = Vec::with_capacity(2 * n);
            for _ in 0..2 * n {
                id += 1;
                runs.push(synth.run(&mut rng, id, None));
            }
            let cmp = compare(&runs[..n], &runs[n..], opts).unwrap();
            if cmp.regressions() + cmp.improvements() > 0 {
                with_flags += 1;
            }
        }
        let (lo, hi) = clopper_pearson(with_flags, u64::from(experiments));
        // Mixed null: leaf 2 (about 9% of samples) is 10% slower in the candidate.
        let leaf = 2usize;
        let truth = synth.population_hl(&mut Rng::new(0x5eed_0003), leaf, 0.10);
        let (mut detected, mut covered, mut tested, mut false_disc, mut discoveries) =
            (0u64, 0u64, 0u64, 0u64, 0u64);
        for _ in 0..experiments {
            let mut b = Vec::with_capacity(n);
            let mut c = Vec::with_capacity(n);
            for _ in 0..n {
                id += 1;
                b.push(synth.run(&mut rng, id, None));
                id += 1;
                c.push(synth.run(&mut rng, id, Some((leaf, 0.10))));
            }
            let cmp = compare(&b, &c, opts).unwrap();
            let target_path = &synth.leaves[leaf].0;
            for s in &cmp.stats {
                if !matches!(s.verdict, Verdict::Regression | Verdict::Improvement) {
                    continue;
                }
                discoveries += 1;
                let path = cmp.tree.path(s.node);
                // true changes: the leaf and its ancestors (prefixes of its path)
                let truly_changed =
                    path.len() <= target_path.len() && target_path[..path.len()] == path[..];
                if !truly_changed {
                    false_disc += 1;
                }
            }
            for s in &cmp.stats {
                if cmp.tree.path(s.node) == *target_path && s.verdict != Verdict::Untested {
                    tested += 1;
                    if s.ci.0 <= truth && truth <= s.ci.1 {
                        covered += 1;
                    }
                    if s.verdict == Verdict::Regression {
                        detected += 1;
                    }
                }
            }
        }
        let fdp = if discoveries == 0 {
            0.0
        } else {
            false_disc as f64 / discoveries as f64
        };
        parts.push(format!(
            "{{\"runs_per_side\": {n}, \"experiments\": {experiments}, \"null_experiments_with_flags\": {with_flags}, \"null_fwer\": {}, \"null_fwer_ci95\": [{}, {}], \"injected_leaf_share\": {}, \"injected_relative\": 0.1, \"power\": {}, \"false_discovery_proportion\": {}, \"ci_coverage\": {}, \"ci_nominal\": {}, \"ci_estimand\": \"population Hodges-Lehmann shift\", \"ci_truth\": {}}}",
            json_num(with_flags as f64 / f64::from(experiments)),
            json_num(lo),
            json_num(hi),
            json_num(synth.leaves[leaf].1 / 2000.0),
            json_num(detected as f64 / f64::from(experiments)),
            json_num(fdp),
            json_num(if tested == 0 { f64::NAN } else { covered as f64 / tested as f64 }),
            json_num(opts.ci_level),
            json_num(truth),
        ));
        eprintln!(
            "synthetic n={n}: null FWER {with_flags}/{experiments} (95% CI {lo:.4}-{hi:.4}); power {}/{experiments}; FDP {fdp:.4}; CI coverage {covered}/{tested}",
            detected
        );
    }
    format!("[{}]", parts.join(", "))
}

fn main() {
    let a = parse_args();
    let mut opts = CompareOptions::default();
    if let Some(alpha) = a.alpha {
        opts.alpha = alpha;
    }
    if let Some(m) = &a.metric {
        opts.metric = match m.as_str() {
            "absolute" => Metric::Absolute,
            "share" => Metric::Share,
            _ => panic!("unknown metric {m}"),
        };
    }
    let t0 = Instant::now();
    let mut sources = Vec::new();
    for s in ["perf", "pprof", "pyspy"] {
        let dir = a.corpus.join(s);
        if !dir.is_dir() {
            continue;
        }
        let r = run_source(s, &dir, &opts, a.splits);
        eprintln!("{}", r.summary);
        sources.push(r.json);
    }
    let align = alignment(&a.corpus.join("perf"));
    eprintln!("alignment: {align}");
    let synth = if a.synthetic > 0 {
        synthetic(&opts, a.synthetic)
    } else {
        "[]".into()
    };
    let json = format!(
        "{{\n  \"schema\": 1,\n  \"settings\": {{\"alpha\": {}, \"min_weight\": {}, \"min_delta\": {}, \"bootstrap\": {}, \"ci_level\": {}, \"fdr\": \"bh\", \"metric\": {}, \"splits\": {}}},\n  \"sources\": [\n    {}\n  ],\n  \"alignment_perf_base_vs_slow10\": {},\n  \"synthetic\": {},\n  \"elapsed_s\": {}\n}}\n",
        json_num(opts.alpha),
        json_num(opts.min_weight),
        json_num(opts.min_delta),
        opts.bootstrap,
        json_num(opts.ci_level),
        json_str(opts.metric.name()),
        a.splits,
        sources.join(",\n    "),
        align,
        synth,
        json_num(t0.elapsed().as_secs_f64())
    );
    std::fs::write(&a.out, json).unwrap();
}
