//! Deterministic adversarial noise and synthetic regression calibration suite across six
//! regimes: bimodal turbo/throttling, heavy-tailed non-negative noise + paired `--require-stable`,
//! zero-inflated tie-heavy paths, right-skewed BCa vs percentile CI coverage, correlated 5-level
//! hierarchy + CRN power monotonicity, and multi-metric global FDR & tradeoff recall.

use flamediff_stat::limits::MAX_EXACT_WEIGHT;
use flamediff_stat::multi::{
    MetricChannel, MetricKind, MultiCompareOptions, TradeoffKind, compare_multi,
};
use flamediff_stat::normalize::NormalizeOptions;
use flamediff_stat::stats::stability::{SARLE_BIMODALITY_THRESHOLD, sarle_bimodality};
use flamediff_stat::stats::{CiMethod, Fdr, Rng};
use flamediff_stat::{
    CompareOptions, Format, FrameId, FrameTable, Metric, Profile, Verdict, compare,
};

fn normal(rng: &mut Rng) -> f64 {
    let u1 = rng.unit().max(1e-300);
    let u2 = rng.unit();
    (-2.0 * u1.ln()).sqrt() * (std::f64::consts::TAU * u2).cos()
}

fn poisson(rng: &mut Rng, lambda: f64) -> f64 {
    let lam = lambda.clamp(0.0, 1.0e12);
    if lam <= 0.0 {
        return 0.0;
    }
    if lam < 50.0 {
        let l = (-lam).exp();
        let mut k = 0.0;
        let mut p = 1.0;
        loop {
            p *= rng.unit();
            if p <= l {
                return k;
            }
            k += 1.0;
            if k >= 1000.0 {
                return k;
            }
        }
    }
    (lam + lam.sqrt() * normal(rng))
        .round()
        .clamp(0.0, MAX_EXACT_WEIGHT)
}

/// 24-leaf Zipf-like tree (`2,000` expected samples/run), matching `examples/experiments.rs`.
struct Tree24 {
    leaves: Vec<(Vec<FrameId>, f64)>,
}

impl Tree24 {
    fn new(table: &mut FrameTable) -> Self {
        let main = table.intern_normalized("cal", "main").unwrap();
        let mut leaves = Vec::with_capacity(24);
        let mut weights = Vec::with_capacity(24);
        for m in 0..6 {
            let mid = table
                .intern_normalized("cal", &format!("stage{m}"))
                .unwrap();
            for l in 0..4 {
                let lf = table
                    .intern_normalized("cal", &format!("stage{m}::leaf{l}"))
                    .unwrap();
                leaves.push(vec![main, mid, lf]);
                weights.push(1.0 / (1.0 + (m * 4 + l) as f64));
            }
        }
        let sum: f64 = weights.iter().sum();
        Tree24 {
            leaves: leaves
                .into_iter()
                .zip(weights)
                .map(|(p, w)| (p, 2000.0 * w / sum))
                .collect(),
        }
    }

    fn make_run(
        &self,
        rng: &mut Rng,
        id: u64,
        run_mult: f64,
        sigma_path: f64,
        shift_leaf: Option<(usize, f64)>,
    ) -> Profile {
        let mut stacks = Vec::with_capacity(self.leaves.len());
        let mut total = 0.0;
        for (i, (path, lambda)) in self.leaves.iter().enumerate() {
            let jitter = (sigma_path * normal(rng)).exp();
            let mut lam = lambda * run_mult * jitter;
            if let Some((target, frac)) = shift_leaf {
                if target == i {
                    lam *= 1.0 + frac;
                }
            }
            let w = poisson(rng, lam).min(MAX_EXACT_WEIGHT / 64.0);
            total += w;
            stacks.push((path.clone(), w));
        }
        if total <= 0.0 {
            stacks[0].1 = 1.0;
        }
        Profile::from_stacks(&format!("cal-{id}"), Format::Collapsed, "samples", &stacks).unwrap()
    }
}

/// Exact population Hodges-Lehmann median of `c[j] - b[i]` via two-pointer counting in O((nb+nc) log R).
fn fast_hodges_lehmann(base: &[f64], cand: &[f64]) -> f64 {
    let mut b = base.to_vec();
    let mut c = cand.to_vec();
    b.sort_by(f64::total_cmp);
    c.sort_by(f64::total_cmp);
    let nb = b.len();
    let nc = c.len();
    let total = nb * nc;
    let count_le = |x: f64| -> usize {
        // Count pairs (i, j) with c[j] - b[i] <= x  <=>  b[i] >= c[j] - x
        let mut cnt = 0usize;
        let mut i = 0usize;
        for &cj in &c {
            let thresh = cj - x;
            while i < nb && b[i] < thresh {
                i += 1;
            }
            cnt += nb - i;
        }
        cnt
    };
    let kth = |k: usize| -> f64 {
        let mut lo = c[0] - b[nb - 1];
        let mut hi = c[nc - 1] - b[0];
        for _ in 0..70 {
            let mid = 0.5 * (lo + hi);
            if count_le(mid) > k {
                hi = mid;
            } else {
                lo = mid;
            }
        }
        0.5 * (lo + hi)
    };
    if total % 2 == 1 {
        kth(total / 2)
    } else {
        0.5 * (kth(total / 2 - 1) + kth(total / 2))
    }
}

#[test]
fn regime_1_bimodal_null_fwer_and_sarle_heuristic_rate() {
    let mut table = FrameTable::new(NormalizeOptions::none());
    let tree = Tree24::new(&mut table);
    let mut rng = Rng::new(0xca11_0001);
    let mut rng_uni = Rng::new(0xca11_1001);
    let opts = CompareOptions {
        alpha: 0.01,
        bootstrap: 300,
        ..CompareOptions::default()
    };

    let trials = 150usize;
    let n = 12usize;
    let mut id = 0u64;
    let mut fwer_hits = 0usize;
    let mut bimodal_sarle_hits = 0usize;
    let mut unimodal_sarle_hits = 0usize;

    for _ in 0..trials {
        let mut base = Vec::with_capacity(n);
        let mut cand = Vec::with_capacity(n);
        let mut base_totals = Vec::with_capacity(n);
        let mut uni_totals = Vec::with_capacity(n);
        for _ in 0..n {
            id += 1;
            let mult_b = if rng.unit() < 0.70 { 1.0 } else { 1.45 };
            let pb = tree.make_run(&mut rng, id, mult_b, 0.03, None);
            base_totals.push(pb.meta.total_weight);
            base.push(pb);

            id += 1;
            let mult_c = if rng.unit() < 0.70 { 1.0 } else { 1.45 };
            cand.push(tree.make_run(&mut rng, id, mult_c, 0.03, None));

            let uni_mult = (0.05 * normal(&mut rng_uni)).exp();
            uni_totals.push(2000.0 * uni_mult);
        }
        let cmp = compare(&base, &cand, &opts).unwrap();
        if cmp.regressions() + cmp.improvements() > 0 {
            fwer_hits += 1;
        }
        if sarle_bimodality(&base_totals) > SARLE_BIMODALITY_THRESHOLD {
            bimodal_sarle_hits += 1;
        }
        if sarle_bimodality(&uni_totals) > SARLE_BIMODALITY_THRESHOLD {
            unimodal_sarle_hits += 1;
        }
    }

    let fwer = fwer_hits as f64 / trials as f64;
    let bimodal_rate = bimodal_sarle_hits as f64 / trials as f64;
    let unimodal_rate = unimodal_sarle_hits as f64 / trials as f64;
    assert!(fwer <= 0.05, "bimodal null FWER {fwer:.4} > 0.05");
    assert!(
        bimodal_rate >= 0.60,
        "bimodal Sarle rate {bimodal_rate:.3} < 0.60"
    );
    assert!(
        unimodal_rate <= 0.25,
        "unimodal Sarle rate {unimodal_rate:.3} > 0.25"
    );
}

#[test]
fn regime_2_heavy_tailed_null_and_paired_require_stable_arms() {
    // Part A: Heavy-tailed strictly non-negative multiplicative noise null FWER.
    let mut table = FrameTable::new(NormalizeOptions::none());
    let tree = Tree24::new(&mut table);
    let mut rng = Rng::new(0xca11_0002);
    let opts = CompareOptions {
        alpha: 0.01,
        bootstrap: 300,
        ..CompareOptions::default()
    };

    let trials = 150usize;
    let n = 12usize;
    let mut id = 0u64;
    let mut fwer_hits = 0usize;
    let heavy_mult = |rng: &mut Rng| -> f64 {
        if rng.unit() < 0.90 {
            (0.05 * normal(rng)).exp()
        } else {
            // Strictly non-negative Pareto(xm=1.0, alpha=2.5), capped so weights stay <= 2^53.
            let u = rng.unit().max(1e-6);
            u.powf(-1.0 / 2.5).min(50.0)
        }
    };
    for _ in 0..trials {
        let mut base = Vec::with_capacity(n);
        let mut cand = Vec::with_capacity(n);
        for _ in 0..n {
            id += 1;
            let mb = heavy_mult(&mut rng);
            base.push(tree.make_run(&mut rng, id, mb, 0.03, None));
            id += 1;
            let mc = heavy_mult(&mut rng);
            cand.push(tree.make_run(&mut rng, id, mc, 0.03, None));
        }
        let cmp = compare(&base, &cand, &opts).unwrap();
        if cmp.regressions() + cmp.improvements() > 0 {
            fwer_hits += 1;
        }
    }
    let fwer = fwer_hits as f64 / trials as f64;
    assert!(fwer <= 0.05, "heavy-tailed null FWER {fwer:.4} > 0.05");

    // Part B: Non-vacuous paired `--require-stable` test on identical deterministic data
    // satisfying all four conditions simultaneously:
    //   1. HL_with_spike >= min_delta_abs (5.05 >= 5.0)
    //   2. HL_without_spike < min_delta_abs (4.95 < 5.0)
    //   3. q <= alpha (0.01)
    //   4. CI_lo > 0
    let mut t2 = FrameTable::new(NormalizeOptions::none());
    let main = t2.intern_normalized("t", "main").unwrap();
    let hot = t2.intern_normalized("t", "hot").unwrap();
    let steady = t2.intern_normalized("t", "steady").unwrap();
    let spike_base: Vec<Profile> = (0..12)
        .map(|i| {
            let h = 400.0 + 0.2 * f64::from(i);
            let s = 1000.0 - h;
            Profile::from_stacks(
                &format!("sb-{i}"),
                Format::Collapsed,
                "samples",
                &[(vec![main, hot], h), (vec![main, steady], s)],
            )
            .unwrap()
        })
        .collect();
    let spike_cand: Vec<Profile> = (0..12)
        .map(|j| {
            let h = if j < 11 {
                405.05 + 0.2 * f64::from(j)
            } else {
                1000.0
            };
            Profile::from_stacks(
                &format!("sc-{j}"),
                Format::Collapsed,
                "samples",
                &[(vec![main, hot], h), (vec![main, steady], 598.9)],
            )
            .unwrap()
        })
        .collect();

    let cmp_unstable = compare(
        &spike_base,
        &spike_cand,
        &CompareOptions {
            require_stable: false,
            ..CompareOptions::default()
        },
    )
    .unwrap();
    let hot_stat = cmp_unstable
        .stats
        .iter()
        .find(|s| cmp_unstable.path_names(s.node, &t2) == ["main", "hot"])
        .unwrap();
    let min_delta_abs = cmp_unstable.options.min_delta * cmp_unstable.scale;
    assert!(
        hot_stat.hl >= min_delta_abs && hot_stat.stability.loo_hl_min < min_delta_abs,
        "expected HL_with_spike ({}) >= min_delta_abs ({}) > HL_without_spike ({})",
        hot_stat.hl,
        min_delta_abs,
        hot_stat.stability.loo_hl_min
    );
    assert!(hot_stat.q <= cmp_unstable.options.alpha);
    assert!(hot_stat.ci.0 > 0.0);
    assert!(hot_stat.stability.outlier_driven);
    assert!(cmp_unstable.regressions() >= 1);

    let cmp_stable = compare(
        &spike_base,
        &spike_cand,
        &CompareOptions {
            require_stable: true,
            ..CompareOptions::default()
        },
    )
    .unwrap();
    assert_eq!(cmp_stable.regressions(), 0);
    assert!(cmp_stable.demoted_unstable >= 1);

    // Part C: Genuine uniform +18% shift arm is detected and NOT demoted under require_stable=true.
    let mut rng_gen = Rng::new(0xca11_2002);
    let mut gen_b = Vec::with_capacity(12);
    let mut gen_c = Vec::with_capacity(12);
    for i in 0..12u64 {
        let mb = (0.02 * normal(&mut rng_gen)).exp();
        let mc = (0.02 * normal(&mut rng_gen)).exp();
        let hb = (400.0 * mb * (0.02 * normal(&mut rng_gen)).exp()).round();
        let sb = (600.0 * mb * (0.02 * normal(&mut rng_gen)).exp()).round();
        let hc = (400.0 * 1.18 * mc * (0.02 * normal(&mut rng_gen)).exp()).round();
        let sc = (600.0 * mc * (0.02 * normal(&mut rng_gen)).exp()).round();
        gen_b.push(
            Profile::from_stacks(
                &format!("gb-{i}"),
                Format::Collapsed,
                "samples",
                &[(vec![main, hot], hb), (vec![main, steady], sb)],
            )
            .unwrap(),
        );
        gen_c.push(
            Profile::from_stacks(
                &format!("gc-{i}"),
                Format::Collapsed,
                "samples",
                &[(vec![main, hot], hc), (vec![main, steady], sc)],
            )
            .unwrap(),
        );
    }
    let cmp_gen = compare(
        &gen_b,
        &gen_c,
        &CompareOptions {
            require_stable: true,
            ..CompareOptions::default()
        },
    )
    .unwrap();
    let gen_hot = cmp_gen
        .stats
        .iter()
        .find(|s| cmp_gen.path_names(s.node, &t2) == ["main", "hot"])
        .unwrap();
    assert!(!gen_hot.stability.outlier_driven);
    assert_eq!(gen_hot.verdict, Verdict::Regression);
    assert!(gen_hot.origin);
}

#[test]
fn regime_3_zero_inflated_tie_heavy_paths_null_fwer() {
    let mut table = FrameTable::new(NormalizeOptions::none());
    let main = table.intern_normalized("zi", "main").unwrap();
    let steady = table.intern_normalized("zi", "steady").unwrap();
    let burst_leaves: Vec<FrameId> = (0..12)
        .map(|i| table.intern_normalized("zi", &format!("burst{i}")).unwrap())
        .collect();
    let mut rng = Rng::new(0xca11_0003);
    let opts = CompareOptions {
        alpha: 0.01,
        bootstrap: 300,
        ..CompareOptions::default()
    };

    let trials = 150usize;
    let n = 10usize;
    let mut id = 0u64;
    let mut fwer_hits = 0usize;
    let mk_zi = |rng: &mut Rng, id: u64| -> Profile {
        let mut stacks = vec![(vec![main, steady], poisson(rng, 600.0).max(1.0))];
        for &lf in &burst_leaves {
            let w = if rng.unit() < 0.60 {
                0.0
            } else {
                poisson(rng, 80.0)
            };
            stacks.push((vec![main, lf], w));
        }
        Profile::from_stacks(&format!("zi-{id}"), Format::Collapsed, "samples", &stacks).unwrap()
    };

    for _ in 0..trials {
        let mut base = Vec::with_capacity(n);
        let mut cand = Vec::with_capacity(n);
        for _ in 0..n {
            id += 1;
            base.push(mk_zi(&mut rng, id));
            id += 1;
            cand.push(mk_zi(&mut rng, id));
        }
        let cmp = compare(&base, &cand, &opts).unwrap();
        assert!(cmp.stats.iter().all(|s| s.exact));
        if cmp.regressions() + cmp.improvements() > 0 {
            fwer_hits += 1;
        }
    }
    let fwer = fwer_hits as f64 / trials as f64;
    assert!(fwer <= 0.04, "zero-inflated null FWER {fwer:.4} > 0.04");
}

#[test]
fn regime_4_bca_and_percentile_ci_coverage_on_right_skewed_lognormal() {
    let mut table = FrameTable::new(NormalizeOptions::none());
    let tree = Tree24::new(&mut table);
    let leaf = 2usize; // ~9% baseline share
    let target_path = tree.leaves[leaf].0.clone();
    let sigma_run = 0.20;
    let sigma_path = 0.05;
    let shift = 0.15;

    // Ground-truth population HL from 5,000 x 5,000 draws (fixed seed), exact via two-pointer bisection.
    let mut truth_rng = Rng::new(0xca11_4004);
    let lam = tree.leaves[leaf].1;
    let draw_leaf = |rng: &mut Rng, mult: f64| -> f64 {
        let s = (sigma_run * normal(rng)).exp();
        let j = (sigma_path * normal(rng)).exp();
        poisson(rng, lam * s * j * mult)
    };
    let pop_b: Vec<f64> = (0..5_000).map(|_| draw_leaf(&mut truth_rng, 1.0)).collect();
    let pop_c: Vec<f64> = (0..5_000)
        .map(|_| draw_leaf(&mut truth_rng, 1.0 + shift))
        .collect();
    let truth_hl = fast_hodges_lehmann(&pop_b, &pop_c);

    let trials = 200usize;
    let n = 12usize;
    let mut rng = Rng::new(0xca11_0004);
    let mut id = 0u64;
    let mut bca_covered = 0usize;
    let mut pct_covered = 0usize;
    let mut tested = 0usize;

    let opts_bca = CompareOptions {
        ci_method: CiMethod::Bca,
        ci_level: 0.95,
        bootstrap: 500,
        ..CompareOptions::default()
    };
    let opts_pct = CompareOptions {
        ci_method: CiMethod::Percentile,
        ..opts_bca.clone()
    };

    for _ in 0..trials {
        let mut base = Vec::with_capacity(n);
        let mut cand = Vec::with_capacity(n);
        for _ in 0..n {
            id += 1;
            let mb = (sigma_run * normal(&mut rng)).exp();
            base.push(tree.make_run(&mut rng, id, mb, sigma_path, None));
            id += 1;
            let mc = (sigma_run * normal(&mut rng)).exp();
            cand.push(tree.make_run(&mut rng, id, mc, sigma_path, Some((leaf, shift))));
        }
        // Common random numbers: evaluate BOTH BCa and Percentile on the exact same profiles.
        let cmp_bca = compare(&base, &cand, &opts_bca).unwrap();
        let cmp_pct = compare(&base, &cand, &opts_pct).unwrap();

        let s_bca = cmp_bca
            .stats
            .iter()
            .find(|s| cmp_bca.tree.path(s.node) == target_path)
            .unwrap();
        let s_pct = cmp_pct
            .stats
            .iter()
            .find(|s| cmp_pct.tree.path(s.node) == target_path)
            .unwrap();

        assert!(s_bca.ci.0.is_finite() && s_bca.ci.1.is_finite() && s_bca.ci.0 <= s_bca.ci.1);
        assert!(s_pct.ci.0.is_finite() && s_pct.ci.1.is_finite() && s_pct.ci.0 <= s_pct.ci.1);

        if s_bca.verdict != Verdict::Untested {
            tested += 1;
            if s_bca.ci.0 <= truth_hl && truth_hl <= s_bca.ci.1 {
                bca_covered += 1;
            }
            if s_pct.ci.0 <= truth_hl && truth_hl <= s_pct.ci.1 {
                pct_covered += 1;
            }
        }
    }

    assert_eq!(tested, trials);
    let bca_cov = bca_covered as f64 / tested as f64;
    let pct_cov = pct_covered as f64 / tested as f64;
    assert!(
        (0.88..=0.99).contains(&bca_cov),
        "BCa 95% CI coverage {bca_cov:.3} outside [0.88, 0.99] (percentile={pct_cov:.3}, truth={truth_hl:.2})"
    );
    assert!(
        pct_cov.is_finite() && (0.80..=1.0).contains(&pct_cov),
        "Percentile coverage {pct_cov:.3} out of expected range"
    );
}

#[test]
fn regime_5_correlated_hierarchy_share_bh_vs_by_and_crn_power_monotonicity() {
    let mut table = FrameTable::new(NormalizeOptions::none());
    let main = table.intern_normalized("h", "main").unwrap();
    let mut paths: Vec<(Vec<FrameId>, f64)> = Vec::new();
    for b in 0..4 {
        let l1 = table.intern_normalized("h", &format!("b{b}_l1")).unwrap();
        let l2 = table.intern_normalized("h", &format!("b{b}_l2")).unwrap();
        let l3 = table.intern_normalized("h", &format!("b{b}_l3")).unwrap();
        let l4 = table.intern_normalized("h", &format!("b{b}_l4")).unwrap();
        let lf = table.intern_normalized("h", &format!("b{b}_leaf")).unwrap();
        paths.push((vec![main, l1, l2, l3, l4, lf], 250.0));
    }
    let target_path = paths[0].0.clone();

    // Part A: BH vs BY exact element-wise monotonicity on both Absolute and Share metrics.
    let mut rng_a = Rng::new(0xca11_5001);
    let mk_h = |rng: &mut Rng, tag: &str, n: usize, shift: f64| -> Vec<Profile> {
        (0..n)
            .map(|i| {
                let speed = (0.04 * normal(rng)).exp();
                let stacks: Vec<(Vec<FrameId>, f64)> = paths
                    .iter()
                    .enumerate()
                    .map(|(pi, (p, w))| {
                        let m = if pi == 0 { 1.0 + shift } else { 1.0 };
                        let jit = (0.03 * normal(rng)).exp();
                        (p.clone(), (w * m * speed * jit).round().max(1.0))
                    })
                    .collect();
                Profile::from_stacks(&format!("{tag}-{i}"), Format::Collapsed, "samples", &stacks)
                    .unwrap()
            })
            .collect()
    };
    let hb = mk_h(&mut rng_a, "hb", 12, 0.0);
    let hc = mk_h(&mut rng_a, "hc", 12, 0.20);
    for metric in [Metric::Absolute, Metric::Share] {
        let bh = compare(
            &hb,
            &hc,
            &CompareOptions {
                metric,
                fdr: Fdr::Bh,
                bootstrap: 200,
                ..CompareOptions::default()
            },
        )
        .unwrap();
        let by = compare(
            &hb,
            &hc,
            &CompareOptions {
                metric,
                fdr: Fdr::By,
                bootstrap: 200,
                ..CompareOptions::default()
            },
        )
        .unwrap();
        for (sb, sy) in bh.stats.iter().zip(&by.stats) {
            if sb.verdict != Verdict::Untested {
                assert!(
                    sy.q >= sb.q,
                    "{metric:?}: BY q ({}) < BH q ({})",
                    sy.q,
                    sb.q
                );
            }
        }
    }

    // Part B: CRN power monotonicity across effect sizes (0% <= 10% <= 25% at N=12)
    // and nested sample sizes (N=6 <= N=12 <= N=20 at +15% shift), CV=5%, 100 trials.
    let trials = 100usize;
    let mut rng_crn = Rng::new(0xca11_5002);
    let opts = CompareOptions {
        bootstrap: 250,
        ..CompareOptions::default()
    };

    // Pre-sample common random numbers: 20 base + 20 cand runs per trial, each with 4 branch multipliers.
    let mut crn_base: Vec<Vec<[f64; 4]>> = Vec::with_capacity(trials);
    let mut crn_cand: Vec<Vec<[f64; 4]>> = Vec::with_capacity(trials);
    for _ in 0..trials {
        let mut tb = Vec::with_capacity(20);
        let mut tc = Vec::with_capacity(20);
        for _ in 0..20 {
            let sb = (0.04 * normal(&mut rng_crn)).exp();
            let sc = (0.04 * normal(&mut rng_crn)).exp();
            let mut mb = [0.0; 4];
            let mut mc = [0.0; 4];
            for k in 0..4 {
                mb[k] = sb * (0.03 * normal(&mut rng_crn)).exp();
                mc[k] = sc * (0.03 * normal(&mut rng_crn)).exp();
            }
            tb.push(mb);
            tc.push(mc);
        }
        crn_base.push(tb);
        crn_cand.push(tc);
    }

    let power_for = |n: usize, shift: f64| -> f64 {
        let mut hits = 0usize;
        for t in 0..trials {
            let b: Vec<Profile> = (0..n)
                .map(|i| {
                    let stacks: Vec<(Vec<FrameId>, f64)> = paths
                        .iter()
                        .enumerate()
                        .map(|(k, (p, w))| (p.clone(), (w * crn_base[t][i][k]).round().max(1.0)))
                        .collect();
                    Profile::from_stacks(
                        &format!("pb-{t}-{i}"),
                        Format::Collapsed,
                        "samples",
                        &stacks,
                    )
                    .unwrap()
                })
                .collect();
            let c: Vec<Profile> = (0..n)
                .map(|i| {
                    let stacks: Vec<(Vec<FrameId>, f64)> = paths
                        .iter()
                        .enumerate()
                        .map(|(k, (p, w))| {
                            let m = if k == 0 { 1.0 + shift } else { 1.0 };
                            (p.clone(), (w * m * crn_cand[t][i][k]).round().max(1.0))
                        })
                        .collect();
                    Profile::from_stacks(
                        &format!("pc-{t}-{i}"),
                        Format::Collapsed,
                        "samples",
                        &stacks,
                    )
                    .unwrap()
                })
                .collect();
            let cmp = compare(&b, &c, &opts).unwrap();
            let hit = cmp
                .stats
                .iter()
                .any(|s| s.verdict == Verdict::Regression && cmp.tree.path(s.node) == target_path);
            if hit {
                hits += 1;
            }
        }
        hits as f64 / trials as f64
    };

    let p_e0 = power_for(12, 0.0);
    let p_e10 = power_for(12, 0.10);
    let p_e25 = power_for(12, 0.25);
    assert!(
        p_e0 <= p_e10 && p_e10 <= p_e25,
        "effect-size power not monotone: 0%={p_e0:.3}, 10%={p_e10:.3}, 25%={p_e25:.3}"
    );
    assert!(p_e25 >= 0.80, "power(25%) = {p_e25:.3} < 0.80");

    let p_n6 = power_for(6, 0.15);
    let p_n12 = power_for(12, 0.15);
    let p_n20 = power_for(20, 0.15);
    assert!(
        p_n6 <= p_n12 && p_n12 <= p_n20,
        "sample-size power not monotone: n6={p_n6:.3}, n12={p_n12:.3}, n20={p_n20:.3}"
    );
    assert!(p_n20 >= 0.80, "power(n=20) = {p_n20:.3} < 0.80");
}

#[test]
fn regime_6_multi_metric_global_fdr_and_tradeoff_recall() {
    let mut table = FrameTable::new(NormalizeOptions::none());
    let main = table.intern_normalized("m", "main").unwrap();
    let leaves: Vec<FrameId> = (0..5)
        .map(|i| table.intern_normalized("m", &format!("fn{i}")).unwrap())
        .collect();
    let target_path = vec![main, leaves[0]];

    let mk_chan =
        |rng: &mut Rng, name: &str, kind: MetricKind, trial: usize, shift: f64| -> MetricChannel {
            let mk_side = |rng: &mut Rng, side: &str, mult: f64| -> Vec<Profile> {
                (0..12)
                    .map(|r| {
                        let speed = (0.03 * normal(rng)).exp();
                        let stacks: Vec<(Vec<FrameId>, f64)> = leaves
                            .iter()
                            .enumerate()
                            .map(|(li, &lf)| {
                                let m = if li == 0 { mult } else { 1.0 };
                                let w = (200.0 * m * speed * (0.025 * normal(rng)).exp())
                                    .round()
                                    .max(1.0);
                                (vec![main, lf], w)
                            })
                            .collect();
                        Profile::from_stacks(
                            &format!("{name}-{side}-{trial}-{r}"),
                            Format::Collapsed,
                            "samples",
                            &stacks,
                        )
                        .unwrap()
                    })
                    .collect()
            };
            MetricChannel {
                name: name.into(),
                kind,
                baseline: mk_side(rng, "b", 1.0),
                candidate: mk_side(rng, "c", 1.0 + shift),
            }
        };

    let trials = 100usize;
    let mut rng_null = Rng::new(0xca11_6001);
    let mut bh_null_hits = 0usize;
    let mut by_null_hits = 0usize;
    let opts_bh = MultiCompareOptions {
        compare: CompareOptions {
            alpha: 0.01,
            fdr: Fdr::Bh,
            bootstrap: 250,
            ..CompareOptions::default()
        },
        global_fdr: true,
    };
    let opts_by = MultiCompareOptions {
        compare: CompareOptions {
            fdr: Fdr::By,
            ..opts_bh.compare.clone()
        },
        global_fdr: true,
    };

    for t in 0..trials {
        let channels = vec![
            mk_chan(&mut rng_null, "cpu", MetricKind::Cpu, t, 0.0),
            mk_chan(&mut rng_null, "alloc", MetricKind::Allocations, t, 0.0),
            mk_chan(&mut rng_null, "offcpu", MetricKind::OffCpu, t, 0.0),
        ];
        let r_bh = compare_multi(&channels, &opts_bh).unwrap();
        let r_by = compare_multi(&channels, &opts_by).unwrap();
        if r_bh.total_regressions() + r_bh.total_improvements() > 0 {
            bh_null_hits += 1;
        }
        if r_by.total_regressions() + r_by.total_improvements() > 0 {
            by_null_hits += 1;
        }
    }
    let bh_fwer = bh_null_hits as f64 / trials as f64;
    let by_fwer = by_null_hits as f64 / trials as f64;
    assert!(
        bh_fwer <= 0.05,
        "multi-metric BH null FWER {bh_fwer:.4} > 0.05"
    );
    assert!(
        by_fwer <= 0.05,
        "multi-metric BY null FWER {by_fwer:.4} > 0.05"
    );

    // Injected CPU -15% + Allocations +25%, untouched offcpu.
    let mut rng_tr = Rng::new(0xca11_6002);
    let mut tradeoff_hits = 0usize;
    let mut offcpu_false_regs = 0usize;
    for t in 0..trials {
        let channels = vec![
            mk_chan(&mut rng_tr, "cpu", MetricKind::Cpu, t, -0.15),
            mk_chan(&mut rng_tr, "alloc", MetricKind::Allocations, t, 0.25),
            mk_chan(&mut rng_tr, "offcpu", MetricKind::OffCpu, t, 0.0),
        ];
        let r = compare_multi(&channels, &opts_bh).unwrap();
        if r.cross_metric
            .iter()
            .any(|cm| cm.path == target_path && cm.tradeoff == TradeoffKind::CpuAllocTradeoff)
        {
            tradeoff_hits += 1;
        }
        let off = r.channels.iter().find(|c| c.name == "offcpu").unwrap();
        if off.comparison.regressions() > 0 {
            offcpu_false_regs += 1;
        }
    }
    let recall = tradeoff_hits as f64 / trials as f64;
    let offcpu_fp = offcpu_false_regs as f64 / trials as f64;
    assert!(recall >= 0.85, "CpuAllocTradeoff recall {recall:.3} < 0.85");
    assert!(
        offcpu_fp <= 0.03,
        "untouched offcpu false regression rate {offcpu_fp:.3} > 0.03"
    );
}
