//! BCa bootstrap intervals, Cliff's delta, LOO stability demotion, Sarle bimodality,
//! FDR diagnostics, and work-budget accounting.

use std::path::PathBuf;
use std::process::Command;

use flamediff_stat::normalize::NormalizeOptions;
use flamediff_stat::stats::stability::{
    RunGroup, SARLE_BIMODALITY_THRESHOLD, analyze_stability, robust_spread_ratio, sarle_bimodality,
};
use flamediff_stat::stats::{
    CiMethod, Fdr, Rng, adjust, bca_adjusted_quantiles, bootstrap_hl_bca_ci, bootstrap_hl_ci,
    cliffs_delta, cliffs_magnitude, fdr_diagnostics, normal_cdf, normal_ppf,
    select_bca_or_percentile,
};
use flamediff_stat::{
    CompareOptions, Error, Format, FrameTable, Limits, Profile, Verdict, compare, report,
};

fn manifest_dir() -> PathBuf {
    PathBuf::from(std::env::var("CARGO_MANIFEST_DIR").expect("run through cargo"))
}

fn bin() -> Command {
    Command::new(env!("CARGO_BIN_EXE_flamediff-stat"))
}

#[test]
fn normal_ppf_reference_accuracy_and_cdf_roundtrip() {
    let refs = [
        (0.5, 0.0),
        (0.975, 1.959_963_984_540_054),
        (0.025, -1.959_963_984_540_054),
        (0.995, 2.575_829_303_548_900_4),
        (0.999, 3.090_232_306_167_813),
        (0.001, -3.090_232_306_167_813),
        (1e-6, -4.753_424_308_822_899),
        (1.0 - 1e-6, 4.753_424_308_822_899),
    ];
    for (p, want) in refs {
        let got = normal_ppf(p);
        assert!(
            (got - want).abs() < 1e-8,
            "normal_ppf({p}) = {got}, want {want}"
        );
    }

    // Round-trip tolerance 5e-7 (bounded by erfc's 1.2e-7 relative precision).
    for i in -45..=45 {
        let x = f64::from(i) * 0.1;
        let rt = normal_ppf(normal_cdf(x));
        assert!(
            (rt - x).abs() < 5e-7,
            "roundtrip failed at x={x}: got {rt} (diff {})",
            (rt - x).abs()
        );
    }
}

#[test]
fn bca_pole_guard_falls_back_to_percentile_and_never_inverts() {
    assert_eq!(bca_adjusted_quantiles(6.0, 1.0 / 6.0, 0.95), None);
    let shifts: Vec<f64> = (0..1000).map(|i| f64::from(i) * 0.01).collect();
    let res = select_bca_or_percentile(&shifts, 6.0, 1.0 / 6.0, 0.95);
    assert!(res.ci.0.is_finite() && res.ci.1.is_finite());
    assert!(res.ci.0 <= res.ci.1, "inverted CI: {:?}", res.ci);
    assert_eq!(res.method_effective, CiMethod::Percentile);
    assert!(res.acceleration_fallback);

    // Degenerate inputs (all-equal, zero, 2-run) must never emit NaN, inf, or lo > hi.
    for (b, c) in [
        (vec![0.0; 6], vec![0.0; 6]),
        (vec![42.0; 8], vec![42.0; 8]),
        (vec![1.0, 2.0], vec![3.0, 4.0]),
        (vec![1.0, 1.0, 1.0, 1.0], vec![1.0, 1.0, 1.0, 1000.0]),
    ] {
        let r = bootstrap_hl_bca_ci(&b, &c, 400, 0.95, &mut Rng::new(7));
        assert!(r.ci.0.is_finite() && r.ci.1.is_finite(), "{r:?}");
        assert!(r.ci.0 <= r.ci.1, "{r:?}");
    }
}

#[test]
fn bca_reuses_exact_percentile_rng_stream() {
    let b = [100.0, 102.0, 99.0, 101.0, 104.0, 98.0, 103.0, 100.5];
    let c = [110.0, 113.0, 108.0, 115.0, 112.0, 111.0, 119.0, 114.0];
    let mut rng_pct = Rng::new(12345);
    let mut rng_bca = Rng::new(12345);
    let _ = bootstrap_hl_ci(&b, &c, 500, 0.95, &mut rng_pct);
    let _ = bootstrap_hl_bca_ci(&b, &c, 500, 0.95, &mut rng_bca);
    assert_eq!(rng_pct.next_u64(), rng_bca.next_u64());
    assert_eq!(rng_pct.next_u64(), rng_bca.next_u64());
}

#[test]
fn bca_large_n_fallback_sets_flag_and_emits_single_warning() {
    let mut table = FrameTable::new(NormalizeOptions::none());
    let f = table.intern_normalized("t", "work").unwrap();
    let mk = |tag: &str, n: usize, offset: f64| -> Vec<Profile> {
        (0..n)
            .map(|i| {
                let w = 100.0 + offset + (i % 7) as f64 * 0.3 + i as f64 * 1e-4;
                Profile::from_stacks(
                    &format!("{tag}-{i}"),
                    Format::Collapsed,
                    "samples",
                    &[(vec![f], w)],
                )
                .unwrap()
            })
            .collect()
    };
    let base = mk("b", 65, 0.0);
    let cand = mk("c", 65, 15.0);
    let opts = CompareOptions {
        ci_method: CiMethod::Bca,
        bootstrap: 200,
        ..CompareOptions::default()
    };
    let cmp = compare(&base, &cand, &opts).unwrap();
    let work_stat = cmp
        .stats
        .iter()
        .find(|s| s.node != 0 && s.verdict != Verdict::Untested)
        .unwrap();
    assert!(work_stat.bca_acceleration_fallback);
    assert!(work_stat.ci.0 <= work_stat.ci.1);
    assert!(work_stat.stability.loo_bounded);
    let fallback_warnings = cmp
        .warnings
        .iter()
        .filter(|w| w.contains("BCa acceleration fallback"))
        .count();
    assert_eq!(fallback_warnings, 1, "{:?}", cmp.warnings);
}

#[test]
fn cliffs_delta_matches_pair_counting_and_magnitude_thresholds() {
    let b = [1.0, 2.0, 3.0, 4.0];
    let c = [2.0, 3.0, 5.0, 6.0];
    // Pairs (c > b): 11, (c == b): 2, (c < b): 3 => (11 - 3) / 16 = 0.5
    assert!((cliffs_delta(&b, &c) - 0.5).abs() < 1e-12);
    assert!((cliffs_delta(&c, &b) + 0.5).abs() < 1e-12);
    assert_eq!(cliffs_delta(&[1.0, 2.0], &[3.0, 4.0]), 1.0);
    assert_eq!(cliffs_delta(&[3.0, 4.0], &[1.0, 2.0]), -1.0);
    assert_eq!(cliffs_delta(&[], &[1.0]), 0.0);

    assert_eq!(cliffs_magnitude(0.0), "negligible");
    assert_eq!(cliffs_magnitude(0.146), "negligible");
    assert_eq!(cliffs_magnitude(0.147), "small");
    assert_eq!(cliffs_magnitude(-0.329), "small");
    assert_eq!(cliffs_magnitude(0.33), "medium");
    assert_eq!(cliffs_magnitude(-0.473), "medium");
    assert_eq!(cliffs_magnitude(0.474), "large");
    assert_eq!(cliffs_magnitude(-1.0), "large");
}

#[test]
fn require_stable_demotes_outlier_driven_regression_and_recomputes_origins() {
    let mut table = FrameTable::new(NormalizeOptions::none());
    let main = table.intern_normalized("t", "main").unwrap();
    let hot = table.intern_normalized("t", "hot").unwrap();
    let other = table.intern_normalized("t", "other").unwrap();

    // Deterministic paired dataset:
    // base: 12 runs, total = 1000.0 exactly, hot = 400.0 + 0.2*i.
    // cand: 11 runs with hot = 405.05 + 0.2*j (+5.05 shift, step 0.2 => HL without spike = 4.95 < 5.0),
    //       plus 1 spike run cand[11] with hot = 1000.0 lifting HL to 5.05 >= 5.0.
    let base: Vec<Profile> = (0..12)
        .map(|i| {
            let h = 400.0 + 0.2 * f64::from(i);
            let o = 1000.0 - h;
            Profile::from_stacks(
                &format!("b-{i}"),
                Format::Collapsed,
                "samples",
                &[(vec![main, hot], h), (vec![main, other], o)],
            )
            .unwrap()
        })
        .collect();
    let cand: Vec<Profile> = (0..12)
        .map(|j| {
            let h = if j < 11 {
                405.05 + 0.2 * f64::from(j)
            } else {
                1000.0
            };
            let o = 598.9;
            Profile::from_stacks(
                &format!("c-{j}"),
                Format::Collapsed,
                "samples",
                &[(vec![main, hot], h), (vec![main, other], o)],
            )
            .unwrap()
        })
        .collect();

    let unstable_opts = CompareOptions {
        require_stable: false,
        ..CompareOptions::default()
    };
    let cmp_raw = compare(&base, &cand, &unstable_opts).unwrap();
    assert!(
        cmp_raw.regressions() >= 1,
        "require_stable=false must flag the spike-lifted regression"
    );
    let hot_raw = cmp_raw
        .stats
        .iter()
        .find(|s| cmp_raw.path_names(s.node, &table) == ["main", "hot"])
        .unwrap();
    assert_eq!(hot_raw.verdict, Verdict::Regression);
    assert!(hot_raw.origin);
    assert!(hot_raw.hl >= 5.0);
    assert!(hot_raw.stability.loo_hl_min < 5.0);
    assert!(hot_raw.stability.outlier_driven);
    assert!(hot_raw.stability.most_influential_run.is_some());

    // Direct tie-break & influential-run check on analyze_stability:
    // cand[3] is the unique huge outlier in a 4 vs 4 sample where base is constant 10.0.
    let d_spike = analyze_stability(
        &[10.0, 10.0, 10.0, 10.0],
        &[11.0, 11.0, 11.0, 50.0],
        1.0,
        0.5,
        Verdict::Regression,
    );
    assert_eq!(d_spike.most_influential_run, Some((RunGroup::Baseline, 0)));
    let d_spike2 = analyze_stability(
        &[10.0, 10.0, 10.0, 10.0],
        &[11.0, 11.0, 50.0, 50.0],
        20.5,
        1.0,
        Verdict::Regression,
    );
    assert_eq!(
        d_spike2.most_influential_run,
        Some((RunGroup::Candidate, 0))
    );

    let stable_opts = CompareOptions {
        require_stable: true,
        ..CompareOptions::default()
    };
    let cmp_stable = compare(&base, &cand, &stable_opts).unwrap();
    assert_eq!(cmp_stable.regressions(), 0);
    assert!(cmp_stable.demoted_unstable >= 1);
    let hot_stable = cmp_stable
        .stats
        .iter()
        .find(|s| cmp_stable.path_names(s.node, &table) == ["main", "hot"])
        .unwrap();
    assert_eq!(hot_stable.verdict, Verdict::Unchanged);
    assert!(!hot_stable.origin, "demoted node must not retain origin");
    assert!(hot_stable.demoted_unstable);

    // Also verify origin recomputation when a child is demoted while its parent stays flagged
    // due to its own self-weight increase.
    let parent = table.intern_normalized("t", "parent").unwrap();
    let child = table.intern_normalized("t", "child").unwrap();
    let filler = table.intern_normalized("t", "filler").unwrap();
    let base2: Vec<Profile> = (0..12)
        .map(|i| {
            let ch = 400.0 + 0.2 * f64::from(i);
            let self_p = 100.0 + 0.05 * f64::from(i);
            let fil = 1000.0 - ch - self_p;
            Profile::from_stacks(
                &format!("b2-{i}"),
                Format::Collapsed,
                "samples",
                &[
                    (vec![parent, child], ch),
                    (vec![parent], self_p),
                    (vec![filler], fil),
                ],
            )
            .unwrap()
        })
        .collect();
    let cand2: Vec<Profile> = (0..12)
        .map(|j| {
            // child is spike-lifted: +5.05 with spike, +4.95 without; delta_mean ~ +55 due to spike!
            // parent self is stably +8.0 across all 12 runs (not outlier-driven!).
            // Before demotion: parent delta_mean ~ +63, child delta_mean ~ +55 (> 50% of 63) -> parent NOT origin.
            // After child demotion: parent has 0 flagged children -> parent BECOMES origin!
            let ch = if j < 11 {
                405.05 + 0.2 * f64::from(j)
            } else {
                1000.0
            };
            let self_p = 108.0 + 0.05 * f64::from(j);
            let fil = 499.0;
            Profile::from_stacks(
                &format!("c2-{j}"),
                Format::Collapsed,
                "samples",
                &[
                    (vec![parent, child], ch),
                    (vec![parent], self_p),
                    (vec![filler], fil),
                ],
            )
            .unwrap()
        })
        .collect();

    let c2_raw = compare(&base2, &cand2, &unstable_opts).unwrap();
    let p_raw = c2_raw
        .stats
        .iter()
        .find(|s| c2_raw.path_names(s.node, &table) == ["parent"])
        .unwrap();
    assert_eq!(p_raw.verdict, Verdict::Regression);
    assert!(!p_raw.origin, "before demotion, child explains >50%");

    let c2_stable = compare(&base2, &cand2, &stable_opts).unwrap();
    let p_stable = c2_stable
        .stats
        .iter()
        .find(|s| c2_stable.path_names(s.node, &table) == ["parent"])
        .unwrap();
    let ch_stable = c2_stable
        .stats
        .iter()
        .find(|s| c2_stable.path_names(s.node, &table) == ["parent", "child"])
        .unwrap();
    assert_eq!(ch_stable.verdict, Verdict::Unchanged);
    assert!(ch_stable.demoted_unstable);
    assert_eq!(p_stable.verdict, Verdict::Regression);
    assert!(
        p_stable.origin,
        "after child demotion, recompute_origins must promote parent to origin"
    );
}

#[test]
fn sarle_bimodality_and_spread_ratio_separate_regimes() {
    let bimodal = [
        10.0, 10.1, 9.9, 10.0, 10.2, 9.8, 20.0, 20.1, 19.9, 20.0, 20.2, 19.8,
    ];
    let unimodal = [
        9.7, 9.85, 9.92, 9.96, 9.99, 10.0, 10.01, 10.04, 10.08, 10.15, 10.3, 10.0,
    ];
    assert!(
        sarle_bimodality(&bimodal) > SARLE_BIMODALITY_THRESHOLD,
        "bimodal b={}",
        sarle_bimodality(&bimodal)
    );
    assert!(
        sarle_bimodality(&unimodal) < SARLE_BIMODALITY_THRESHOLD,
        "unimodal b={}",
        sarle_bimodality(&unimodal)
    );
    assert!(sarle_bimodality(&[1.0, 2.0, 3.0]).is_nan());
    assert!(sarle_bimodality(&[5.0; 6]).is_nan());

    let tight = [100.0, 101.0, 99.0, 100.5, 99.5, 100.0];
    let wide = [100.0, 110.0, 90.0, 105.0, 95.0, 100.0];
    assert!((robust_spread_ratio(&tight, &wide) - 10.0).abs() < 1e-9);

    let diag = analyze_stability(&tight, &wide, 0.0, 0.0, Verdict::Unchanged);
    assert!(diag.loo_max_influence.is_finite());
    assert!(!diag.outlier_driven);
}

#[test]
fn fdr_diagnostics_invariants() {
    let p = [0.0001, 0.002, 0.2, 0.6, 0.8, 0.9];
    let q = adjust(&p, Fdr::Bh);
    let d = fdr_diagnostics(&p, &q, 0.01);
    assert_eq!(d.tested, 6);
    assert_eq!(d.fdr_significant, 2);
    assert!((d.alpha_eff - 0.002).abs() < 1e-12);
    // 3 of 6 p-values > 0.5 => 3 / (6 * 0.5) = 1.0
    assert!((d.pi0_estimate - 1.0).abs() < 1e-12);

    let empty = fdr_diagnostics(&[], &[], 0.01);
    assert_eq!(empty.tested, 0);
    assert_eq!(empty.fdr_significant, 0);
    assert_eq!(empty.alpha_eff, 0.0);
    assert_eq!(empty.pi0_estimate, 1.0);
}

#[test]
fn max_bootstrap_work_counts_jackknife_and_loo() {
    let mut table = FrameTable::new(NormalizeOptions::none());
    let f = table.intern_normalized("t", "work").unwrap();
    let mk = |tag: &str| -> Vec<Profile> {
        (0..10)
            .map(|i| {
                Profile::from_stacks(
                    &format!("{tag}-{i}"),
                    Format::Collapsed,
                    "samples",
                    &[(vec![f], 100.0 + f64::from(i))],
                )
                .unwrap()
            })
            .collect()
    };
    let base = mk("b");
    let cand = mk("c");
    // 2 tested nodes (root + work), nb=10, nc=10, B=100:
    // boot_per_path = 100 * (100 + 20) = 12_000
    // loo_per_path  = 20 * 100 = 2_000
    // jack_per_path (BCa) = 20 * 100 = 2_000
    // Total for Percentile = 2 * 14_000 = 28_000; for BCa = 2 * 16_000 = 32_000.
    // Setting cap to 30_000 allows Percentile but rejects BCa because jackknife is budgeted.
    let pct_opts = CompareOptions {
        bootstrap: 100,
        ci_method: CiMethod::Percentile,
        limits: Limits {
            max_bootstrap_work: 30_000,
            ..Limits::default()
        },
        ..CompareOptions::default()
    };
    assert!(compare(&base, &cand, &pct_opts).is_ok());

    let bca_opts = CompareOptions {
        ci_method: CiMethod::Bca,
        ..pct_opts.clone()
    };
    assert!(matches!(
        compare(&base, &cand, &bca_opts),
        Err(Error::Limit { .. })
    ));

    // Setting cap to 25_000 (above bootstrap-only 24_000, below bootstrap+LOO 28_000) rejects Percentile too.
    let loo_capped = CompareOptions {
        limits: Limits {
            max_bootstrap_work: 25_000,
            ..Limits::default()
        },
        ..pct_opts
    };
    assert!(matches!(
        compare(&base, &cand, &loo_capped),
        Err(Error::Limit { .. })
    ));
}

#[test]
fn cli_bca_and_require_stable_flags_work_end_to_end() {
    let corpus = manifest_dir().join("bench/corpus/perf");
    let mut cmd = bin();
    cmd.args(["compare", "--ci-method", "bca", "--require-stable", "-b"]);
    for i in 1..=10 {
        cmd.arg(corpus.join(format!("base-{i:02}.folded")));
    }
    cmd.arg("-c");
    for i in 1..=10 {
        cmd.arg(corpus.join(format!("slow10-{i:02}.folded")));
    }
    let out = cmd.output().unwrap();
    let stdout = String::from_utf8(out.stdout).unwrap();
    assert!(
        matches!(out.status.code(), Some(0) | Some(1)),
        "stderr: {}",
        String::from_utf8_lossy(&out.stderr)
    );
    assert!(stdout.contains("BCa 95% CI"), "{stdout}");
    assert!(stdout.contains("LOO stable"), "{stdout}");

    // Verify render_table directly shows BCa header.
    let mut table = FrameTable::new(NormalizeOptions::none());
    let f = table.intern_normalized("t", "fn_a").unwrap();
    let mk = |tag: &str, off: f64| -> Vec<Profile> {
        (0..10)
            .map(|i| {
                Profile::from_stacks(
                    &format!("{tag}-{i}"),
                    Format::Collapsed,
                    "samples",
                    &[(vec![f], 100.0 + off + f64::from(i) * 0.1)],
                )
                .unwrap()
            })
            .collect()
    };
    let cmp = compare(
        &mk("b", 0.0),
        &mk("c", 20.0),
        &CompareOptions {
            ci_method: CiMethod::Bca,
            ..CompareOptions::default()
        },
    )
    .unwrap();
    let tbl = report::render_table(&cmp, &table, 10, false);
    assert!(tbl.contains("BCa 95% CI"), "{tbl}");
}
