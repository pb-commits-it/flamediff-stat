//! Multi-metric differential analysis (pprof + streaming perf), global FDR pooling,
//! cross-metric tradeoffs, channel seed independence, and call-path attribution conservation.

mod common;

use std::io::{BufReader, Cursor};
use std::path::PathBuf;
use std::process::Command;

use common::Pb;
use flamediff_stat::multi::{
    AttributionTree, MetricChannel, MetricKind, MultiCompareOptions, TradeoffKind, channel_seed,
    compare_multi, infer_metric_kind,
};
use flamediff_stat::normalize::NormalizeOptions;
use flamediff_stat::parse::perf;
use flamediff_stat::parse::pprof::{self, SampleTypeSelect};
use flamediff_stat::stats::{self, Fdr, Rng};
use flamediff_stat::{
    CompareOptions, Format, FrameTable, Limits, Metric, ParseOptions, Profile, Verdict, compare,
    report,
};

fn manifest_dir() -> PathBuf {
    PathBuf::from(std::env::var("CARGO_MANIFEST_DIR").expect("run through cargo"))
}

fn bin() -> Command {
    Command::new(env!("CARGO_BIN_EXE_flamediff-stat"))
}

fn make_cpu_alloc_pprof(cpu_hot: i64, alloc_hot: i64, run_id: i64) -> Vec<u8> {
    let mut pb = Pb::default();
    let (cpu, ns) = (pb.s("cpu"), pb.s("nanoseconds"));
    let (alloc, bytes) = (pb.s("alloc_space"), pb.s("bytes"));
    pb.sample_types = vec![(cpu, ns), (alloc, bytes)];
    let (m, w, h, s) = (
        pb.s("main.main"),
        pb.s("main.work"),
        pb.s("main.hot"),
        pb.s("main.steady"),
    );
    pb.functions = vec![(1, m), (2, w), (3, h), (4, s)];
    pb.filename = Some(pb.s("/src/main.go"));
    pb.locations = vec![(1, vec![1]), (2, vec![2]), (3, vec![3]), (4, vec![4])];
    pb.samples = vec![
        (vec![3, 2, 1], vec![cpu_hot + run_id, alloc_hot + run_id]),
        (
            vec![4, 2, 1],
            vec![500_000 + run_id * 7, 500_000 + run_id * 5],
        ),
    ];
    pb.encode()
}

#[test]
fn pprof_multi_sample_type_cpu_alloc_tradeoff_and_prds_warning() {
    let sample_bytes = make_cpu_alloc_pprof(400_000, 200_000, 1);
    let names = pprof::sample_type_names("s.pb", &sample_bytes, &Limits::default()).unwrap();
    assert_eq!(
        names,
        vec![
            ("cpu".to_string(), "nanoseconds".to_string()),
            ("alloc_space".to_string(), "bytes".to_string()),
        ]
    );

    let mut table = FrameTable::new(NormalizeOptions::default());
    let opts = ParseOptions::default();
    let select = [
        SampleTypeSelect::Name("cpu".into()),
        SampleTypeSelect::Name("alloc_space".into()),
    ];
    let mut cpu_b = Vec::new();
    let mut alloc_b = Vec::new();
    let mut cpu_c = Vec::new();
    let mut alloc_c = Vec::new();
    for i in 0..10 {
        let b_bytes = make_cpu_alloc_pprof(400_000 + (i % 3) * 1000, 200_000 + (i % 4) * 500, i);
        let c_bytes = make_cpu_alloc_pprof(300_000 + (i % 3) * 1000, 320_000 + (i % 4) * 500, i);
        let bp =
            pprof::parse_multi(&format!("b-{i}.pb"), &b_bytes, &select, &opts, &mut table).unwrap();
        let cp =
            pprof::parse_multi(&format!("c-{i}.pb"), &c_bytes, &select, &opts, &mut table).unwrap();
        assert_eq!(bp.len(), 2);
        assert_eq!(bp[0].0, "cpu");
        assert_eq!(bp[1].0, "alloc_space");
        cpu_b.push(bp[0].1.clone());
        alloc_b.push(bp[1].1.clone());
        cpu_c.push(cp[0].1.clone());
        alloc_c.push(cp[1].1.clone());
    }

    let channels = vec![
        MetricChannel {
            name: "cpu".into(),
            kind: infer_metric_kind("cpu", &cpu_b[0].meta.unit),
            baseline: cpu_b,
            candidate: cpu_c,
        },
        MetricChannel {
            name: "alloc_space".into(),
            kind: infer_metric_kind("alloc_space", &alloc_b[0].meta.unit),
            baseline: alloc_b,
            candidate: alloc_c,
        },
    ];
    assert_eq!(channels[0].kind, MetricKind::Cpu);
    assert_eq!(channels[1].kind, MetricKind::Allocations);

    let mc_bh = compare_multi(&channels, &MultiCompareOptions::default()).unwrap();
    assert!(
        mc_bh.warnings.iter().any(|w| w.contains("PRDS")),
        "pooled BH on >= 2 channels must emit PRDS warning: {:?}",
        mc_bh.warnings
    );
    assert!(mc_bh.any_regression());
    let hot_tradeoff = mc_bh
        .cross_metric
        .iter()
        .find(|cm| {
            cm.path
                .iter()
                .map(|&f| table.name(f))
                .collect::<Vec<_>>()
                .ends_with(&["main.hot"])
        })
        .expect("main.hot cross-metric tradeoff");
    assert_eq!(hot_tradeoff.tradeoff, TradeoffKind::CpuAllocTradeoff);

    let mc_by = compare_multi(
        &channels,
        &MultiCompareOptions {
            compare: CompareOptions {
                fdr: Fdr::By,
                ..CompareOptions::default()
            },
            global_fdr: true,
        },
    )
    .unwrap();
    assert!(
        !mc_by.warnings.iter().any(|w| w.contains("PRDS")),
        "pooled BY must not emit PRDS warning"
    );
}

#[test]
fn perf_multi_event_streaming_cpu_and_offcpu_switch_events() {
    assert_eq!(
        infer_metric_kind("sched:sched_switch", "perf sched:sched_switch samples"),
        MetricKind::OffCpu
    );
    assert_eq!(MetricKind::OffCpu.label(), "off-CPU switch events");

    let mk_perf = |cpu_hot: usize, sw_hot: usize, salt: usize| -> String {
        let mut s = String::new();
        for k in 0..cpu_hot {
            s.push_str(&format!(
                "app 1 {}.{k:06}: 1000 cycles:u: \n\t 1001 hot (/bin/app)\n\t 1000 main (/bin/app)\n\n",
                10 + salt
            ));
        }
        for k in 0..100 {
            s.push_str(&format!(
                "app 1 {}.{k:06}: 1000 cycles:u: \n\t 1002 steady (/bin/app)\n\t 1000 main (/bin/app)\n\n",
                20 + salt
            ));
        }
        for k in 0..sw_hot {
            s.push_str(&format!(
                "app 1 {}.{k:06}: 1 sched:sched_switch: \n\t 1001 hot (/bin/app)\n\t 1000 main (/bin/app)\n\n",
                30 + salt
            ));
        }
        for k in 0..100 {
            s.push_str(&format!(
                "app 1 {}.{k:06}: 1 sched:sched_switch: \n\t 1002 steady (/bin/app)\n\t 1000 main (/bin/app)\n\n",
                40 + salt
            ));
        }
        s
    };

    let mut table = FrameTable::new(NormalizeOptions::default());
    let opts = ParseOptions::default();
    let mut cyc_b = Vec::new();
    let mut sw_b = Vec::new();
    let mut cyc_c = Vec::new();
    let mut sw_c = Vec::new();
    for i in 0..10 {
        let bt = mk_perf(100 + (i % 3), 40 + (i % 3), i);
        let ct = mk_perf(70 + (i % 3), 85 + (i % 3), i + 100);
        let bp = perf::parse_multi_reader(
            &format!("b-{i}.perf"),
            BufReader::with_capacity(64, Cursor::new(bt.as_bytes())),
            &[],
            &opts,
            &mut table,
        )
        .unwrap();
        let cp = perf::parse_multi_reader(
            &format!("c-{i}.perf"),
            BufReader::with_capacity(64, Cursor::new(ct.as_bytes())),
            &[],
            &opts,
            &mut table,
        )
        .unwrap();
        assert_eq!(bp.len(), 2);
        assert_eq!(bp[0].0, "cycles:u");
        assert_eq!(bp[1].0, "sched:sched_switch");
        cyc_b.push(bp[0].1.clone());
        sw_b.push(bp[1].1.clone());
        cyc_c.push(cp[0].1.clone());
        sw_c.push(cp[1].1.clone());
    }

    let channels = vec![
        MetricChannel {
            name: "cycles:u".into(),
            kind: infer_metric_kind("cycles:u", &cyc_b[0].meta.unit),
            baseline: cyc_b,
            candidate: cyc_c,
        },
        MetricChannel {
            name: "sched:sched_switch".into(),
            kind: infer_metric_kind("sched:sched_switch", &sw_b[0].meta.unit),
            baseline: sw_b,
            candidate: sw_c,
        },
    ];
    let mc = compare_multi(&channels, &MultiCompareOptions::default()).unwrap();
    let hot_cm = mc
        .cross_metric
        .iter()
        .find(|cm| cm.path.last().is_some_and(|&f| table.name(f) == "hot"))
        .expect("hot off-CPU tradeoff");
    assert_eq!(hot_cm.tradeoff, TradeoffKind::CpuOffCpuTradeoff);

    let txt = report::render_multi_table(&mc, &table, 10, false);
    assert!(txt.contains("off-CPU switch events"), "{txt}");
}

#[test]
fn global_fdr_matches_stats_adjust_bit_for_bit_and_by_dominates_bh() {
    let mut table = FrameTable::new(NormalizeOptions::none());
    let mut rng = Rng::new(77);
    let mk_chan = |table: &mut FrameTable, rng: &mut Rng, tag: &str, shift: f64| {
        let main = table.intern_normalized("t", "main").unwrap();
        let leaves: Vec<u32> = (0..6)
            .map(|i| table.intern_normalized("t", &format!("leaf{i}")).unwrap())
            .collect();
        let mk_runs = |side: &str, mult: f64, rng: &mut Rng| -> Vec<Profile> {
            (0..10)
                .map(|r| {
                    let stacks: Vec<(Vec<u32>, f64)> = leaves
                        .iter()
                        .enumerate()
                        .map(|(li, &lf)| {
                            let m = if li == 0 { mult } else { 1.0 };
                            let w = (100.0 * m * (1.0 + 0.04 * (rng.unit() * 2.0 - 1.0))).round();
                            (vec![main, lf], w)
                        })
                        .collect();
                    Profile::from_stacks(
                        &format!("{tag}-{side}-{r}"),
                        Format::Collapsed,
                        "samples",
                        &stacks,
                    )
                    .unwrap()
                })
                .collect()
        };
        MetricChannel {
            name: tag.into(),
            kind: MetricKind::Custom,
            baseline: mk_runs("b", 1.0, rng),
            candidate: mk_runs("c", shift, rng),
        }
    };

    // Pass unsorted names to confirm deterministic channel sorting.
    let channels = vec![
        mk_chan(&mut table, &mut rng, "zeta", 1.15),
        mk_chan(&mut table, &mut rng, "alpha", 1.02),
    ];

    let bh = compare_multi(
        &channels,
        &MultiCompareOptions {
            compare: CompareOptions {
                fdr: Fdr::Bh,
                bootstrap: 200,
                ..CompareOptions::default()
            },
            global_fdr: true,
        },
    )
    .unwrap();
    let by = compare_multi(
        &channels,
        &MultiCompareOptions {
            compare: CompareOptions {
                fdr: Fdr::By,
                bootstrap: 200,
                ..CompareOptions::default()
            },
            global_fdr: true,
        },
    )
    .unwrap();

    assert_eq!(bh.channels[0].name, "alpha");
    assert_eq!(bh.channels[1].name, "zeta");

    let mut pooled_p = Vec::new();
    let mut pooled_bh_q = Vec::new();
    let mut pooled_by_q = Vec::new();
    for (cbh, cby) in bh.channels.iter().zip(&by.channels) {
        for node in cbh.comparison.tree.preorder() {
            let sbh = &cbh.comparison.stats[node as usize];
            let sby = &cby.comparison.stats[node as usize];
            if sbh.verdict != Verdict::Untested {
                pooled_p.push(sbh.p);
                pooled_bh_q.push(sbh.q);
                pooled_by_q.push(sby.q);
            }
        }
    }
    let expected_bh = stats::adjust(&pooled_p, Fdr::Bh);
    let expected_by = stats::adjust(&pooled_p, Fdr::By);
    assert_eq!(pooled_bh_q.len(), expected_bh.len());
    for i in 0..pooled_p.len() {
        assert_eq!(
            pooled_bh_q[i].to_bits(),
            expected_bh[i].to_bits(),
            "BH bit-for-bit mismatch at {i}"
        );
        assert_eq!(
            pooled_by_q[i].to_bits(),
            expected_by[i].to_bits(),
            "BY bit-for-bit mismatch at {i}"
        );
        assert!(
            pooled_by_q[i] >= pooled_bh_q[i],
            "BY must dominate BH element-wise at {i}: {} < {}",
            pooled_by_q[i],
            pooled_bh_q[i]
        );
    }
}

#[test]
fn global_fdr_rederives_outlier_driven_for_paths_flagged_only_by_pooled_q() {
    // Channel A ("aaa_strong") has 20 strong completely-separated signals (p = 7.4e-7).
    // Channel B ("bbb_spike") has 1 spike-lifted leaf with slight overlap (p ~ 0.002-0.005)
    // plus 8 unchanged leaves so:
    //   - locally (m = 11), local_q > alpha -> NOT flagged locally;
    //   - pooled with A (m ~ 33, rank ~ 22), pooled_q <= alpha -> FLAGGED by pooled q!
    // Under global_fdr + require_stable, outlier_driven MUST be derived from stored LOO extremes
    // using the final pooled verdict so the spike-lifted leaf is demoted rather than skipped.
    let mut table = FrameTable::new(NormalizeOptions::none());
    let main = table.intern_normalized("t", "main").unwrap();

    // Channel A: 20 strong leaves + filler
    let a_leaves: Vec<u32> = (0..20)
        .map(|i| table.intern_normalized("t", &format!("strong{i}")).unwrap())
        .collect();
    let a_base: Vec<Profile> = (0..12)
        .map(|i| {
            let stacks: Vec<(Vec<u32>, f64)> = a_leaves
                .iter()
                .map(|&lf| (vec![main, lf], 50.0 + 0.05 * f64::from(i)))
                .collect();
            Profile::from_stacks(&format!("ab-{i}"), Format::Collapsed, "samples", &stacks).unwrap()
        })
        .collect();
    let a_cand: Vec<Profile> = (0..12)
        .map(|i| {
            let stacks: Vec<(Vec<u32>, f64)> = a_leaves
                .iter()
                .map(|&lf| (vec![main, lf], 70.0 + 0.05 * f64::from(i)))
                .collect();
            Profile::from_stacks(&format!("ac-{i}"), Format::Collapsed, "samples", &stacks).unwrap()
        })
        .collect();

    // Channel B: 1 spike-lifted leaf with mild overlap (base[11]=407.0 overlaps cand[0..3])
    // so p is around 0.003-0.006, plus 8 unchanged leaves of weight ~75 each (total ~1000).
    let spike_lf = table.intern_normalized("t", "spike_leaf").unwrap();
    let quiet_leaves: Vec<u32> = (0..8)
        .map(|i| table.intern_normalized("t", &format!("quiet{i}")).unwrap())
        .collect();
    // Base spike_leaf: [396.0, 397.0, 398.0, 399.0, 400.0, 400.5, 401.0, 401.5, 402.0, 403.0, 406.0, 408.0]
    // Cand spike_leaf: [404.0, 404.5, 405.0, 405.2, 405.4, 405.6, 405.8, 406.1, 406.3, 406.5, 406.7, 1000.0]
    // Let's check: base median=400.75, cand without spike median=405.6 -> HL_no_spike ~ 4.85 < 5.0;
    // with cand[11]=1000.0 -> HL_with_spike ~ 5.05 >= 5.0; overlap gives p in (0.001, 0.01)!
    let b_vals = [
        398.0, 398.5, 399.0, 399.5, 400.0, 400.4, 400.8, 401.2, 401.6, 402.0, 406.0, 407.5,
    ];
    let c_vals = [
        404.5, 404.7, 404.9, 405.1, 405.3, 405.5, 405.7, 405.9, 406.2, 406.4, 406.6, 1000.0,
    ];
    let b_base: Vec<Profile> = (0..12)
        .map(|i| {
            let mut stacks = vec![(vec![main, spike_lf], b_vals[i])];
            let rem = 1000.0 - b_vals[i];
            for (qi, &qlf) in quiet_leaves.iter().enumerate() {
                let jitter = if (i + qi) % 2 == 0 { 0.1 } else { -0.1 };
                stacks.push((vec![main, qlf], rem / 8.0 + jitter));
            }
            Profile::from_stacks(&format!("bb-{i}"), Format::Collapsed, "samples", &stacks).unwrap()
        })
        .collect();
    let b_cand: Vec<Profile> = (0..12)
        .map(|i| {
            let mut stacks = vec![(vec![main, spike_lf], c_vals[i])];
            let rem = 599.0;
            for (qi, &qlf) in quiet_leaves.iter().enumerate() {
                let jitter = if (i + qi) % 2 == 0 { -0.1 } else { 0.1 };
                stacks.push((vec![main, qlf], rem / 8.0 + jitter));
            }
            Profile::from_stacks(&format!("bc-{i}"), Format::Collapsed, "samples", &stacks).unwrap()
        })
        .collect();

    // First verify Channel B alone does NOT flag spike_leaf at alpha = 0.003 (local_q > 0.003).
    let local_opts = CompareOptions {
        alpha: 0.003,
        min_delta: 0.005,
        bootstrap: 500,
        require_stable: false,
        ..CompareOptions::default()
    };
    let local_b = compare(&b_base, &b_cand, &local_opts).unwrap();
    let local_spike = local_b
        .stats
        .iter()
        .find(|s| local_b.path_names(s.node, &table) == ["main", "spike_leaf"])
        .unwrap();
    assert!(
        local_spike.q > 0.003,
        "test setup: local q must exceed alpha (got p={}, q={})",
        local_spike.p,
        local_spike.q
    );
    assert_eq!(local_spike.verdict, Verdict::Unchanged);
    assert!(
        !local_spike.stability.outlier_driven,
        "locally unflagged path starts with outlier_driven=false"
    );

    let channels = vec![
        MetricChannel {
            name: "aaa_strong".into(),
            kind: MetricKind::Cpu,
            baseline: a_base,
            candidate: a_cand,
        },
        MetricChannel {
            name: "bbb_spike".into(),
            kind: MetricKind::Allocations,
            baseline: b_base,
            candidate: b_cand,
        },
    ];

    // Pooled with A, require_stable=false: spike_leaf becomes flagged AND outlier_driven=true!
    let mc_raw = compare_multi(
        &channels,
        &MultiCompareOptions {
            compare: local_opts.clone(),
            global_fdr: true,
        },
    )
    .unwrap();
    let b_raw = &mc_raw.channels[1].comparison;
    let spike_raw = b_raw
        .stats
        .iter()
        .find(|s| b_raw.path_names(s.node, &table) == ["main", "spike_leaf"])
        .unwrap();
    assert!(
        spike_raw.q <= 0.003,
        "pooled q must drop <= alpha (got q={})",
        spike_raw.q
    );
    assert_eq!(spike_raw.verdict, Verdict::Regression);
    assert!(
        spike_raw.stability.outlier_driven,
        "pooled verdict must re-derive outlier_driven=true (hl={}, loo_min={})",
        spike_raw.hl, spike_raw.stability.loo_hl_min
    );

    // Pooled with A, require_stable=true: spike_leaf MUST be demoted!
    let mc_stable = compare_multi(
        &channels,
        &MultiCompareOptions {
            compare: CompareOptions {
                require_stable: true,
                ..local_opts
            },
            global_fdr: true,
        },
    )
    .unwrap();
    let b_stable = &mc_stable.channels[1].comparison;
    let spike_stable = b_stable
        .stats
        .iter()
        .find(|s| b_stable.path_names(s.node, &table) == ["main", "spike_leaf"])
        .unwrap();
    assert_eq!(spike_stable.verdict, Verdict::Unchanged);
    assert!(spike_stable.demoted_unstable);
    assert!(!spike_stable.origin);
    assert!(b_stable.demoted_unstable >= 1);
}

#[test]
fn channel_seeds_are_independent_for_identical_data() {
    assert_ne!(channel_seed(0, "cpu"), channel_seed(0, "alloc"));

    let mut table = FrameTable::new(NormalizeOptions::none());
    let f = table.intern_normalized("t", "work").unwrap();
    let b_vals = [100.0, 105.0, 96.0, 112.0, 91.0, 108.0, 99.0, 103.0];
    let c_vals = [110.0, 125.0, 104.0, 130.0, 107.0, 118.0, 115.0, 121.0];
    let mk = |tag: &str, vals: &[f64]| -> Vec<Profile> {
        vals.iter()
            .enumerate()
            .map(|(i, &w)| {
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
    let channels = vec![
        MetricChannel {
            name: "chan_a".into(),
            kind: MetricKind::Cpu,
            baseline: mk("b", &b_vals),
            candidate: mk("c", &c_vals),
        },
        MetricChannel {
            name: "chan_b".into(),
            kind: MetricKind::Allocations,
            baseline: mk("b", &b_vals),
            candidate: mk("c", &c_vals),
        },
    ];
    let mc = compare_multi(
        &channels,
        &MultiCompareOptions {
            compare: CompareOptions {
                bootstrap: 300,
                ..CompareOptions::default()
            },
            global_fdr: false,
        },
    )
    .unwrap();
    let ci_a = mc.channels[0].comparison.stats[1].ci;
    let ci_b = mc.channels[1].comparison.stats[1].ci;
    assert!(
        ci_a.0.to_bits() != ci_b.0.to_bits() || ci_a.1.to_bits() != ci_b.1.to_bits(),
        "identical data in differently named channels should use independent RNG streams: {ci_a:?} vs {ci_b:?}"
    );
}

fn assert_attribution_conservation(cmp: &flamediff_stat::Comparison, attr: &AttributionTree) {
    assert_eq!(attr.nodes.len(), cmp.tree.len());
    for (n, a) in attr.nodes.iter().enumerate() {
        let s = &cmp.stats[n];
        let tol = 1e-12 * 1.0_f64.max(s.base_mean.abs() + s.cand_mean.abs());
        let resid = ((a.self_delta_mean + a.callee_delta_mean) - a.inclusive_delta_mean).abs();
        assert!(
            resid <= tol,
            "node {n}: |({} + {}) - {}| = {resid} > tol {tol}",
            a.self_delta_mean,
            a.callee_delta_mean,
            a.inclusive_delta_mean
        );
    }
}

#[test]
fn attribution_conservation_across_large_int_fractional_share_zero_and_deep_stacks() {
    let mut table = FrameTable::new(NormalizeOptions::none());
    let main = table.intern_normalized("t", "main").unwrap();
    let hot = table.intern_normalized("t", "hot").unwrap();
    let tiny = table.intern_normalized("t", "tiny_untested").unwrap();

    // (i) Large integer weights ~1e13 per run, including an untested tiny child!
    let mk_large = |tag: &str, hot_w: f64| -> Vec<Profile> {
        (0..8)
            .map(|i| {
                let d = f64::from(i) * 1.0e9;
                Profile::from_stacks(
                    &format!("{tag}-{i}"),
                    Format::Collapsed,
                    "perf cycles:u period",
                    &[
                        (vec![main], 2.0e12 + d),
                        (vec![main, hot], hot_w + d * 2.0),
                        (vec![main, tiny], 5.0e6 + f64::from(i) * 1.0e5),
                    ],
                )
                .unwrap()
            })
            .collect()
    };
    let cmp_large = compare(
        &mk_large("lb", 8.0e12),
        &mk_large("lc", 9.5e12),
        &CompareOptions {
            bootstrap: 200,
            ..CompareOptions::default()
        },
    )
    .unwrap();
    let attr_large = AttributionTree::from_comparison(&cmp_large);
    assert_attribution_conservation(&cmp_large, &attr_large);

    // (ii) Fractional folded weights + (iii) Metric::Share
    let mk_frac = |tag: &str, hot_w: f64| -> Vec<Profile> {
        (0..8)
            .map(|i| {
                let eps = f64::from(i) * 0.125;
                Profile::from_stacks(
                    &format!("{tag}-{i}"),
                    Format::Collapsed,
                    "samples",
                    &[
                        (vec![main], 13.375 + eps),
                        (vec![main, hot], hot_w + eps * 0.75),
                        (vec![main, tiny], 0.015 + f64::from(i) * 0.001),
                    ],
                )
                .unwrap()
            })
            .collect()
    };
    let frac_b = mk_frac("fb", 40.625);
    let frac_c = mk_frac("fc", 55.125);
    let cmp_frac = compare(
        &frac_b,
        &frac_c,
        &CompareOptions {
            bootstrap: 200,
            ..CompareOptions::default()
        },
    )
    .unwrap();
    assert_attribution_conservation(&cmp_frac, &AttributionTree::from_comparison(&cmp_frac));

    let cmp_share = compare(
        &frac_b,
        &frac_c,
        &CompareOptions {
            metric: Metric::Share,
            bootstrap: 200,
            ..CompareOptions::default()
        },
    )
    .unwrap();
    let attr_share = AttributionTree::from_comparison(&cmp_share);
    assert_attribution_conservation(&cmp_share, &attr_share);
    // Root node under Metric::Share has inclusive_delta_mean == 0 => self_share_of_change is None.
    assert!(attr_share.nodes[0].self_share_of_change.is_none());

    // (iv) Zero inclusive change yields self_share_of_change == None and JSON "null".
    let eq_b = mk_frac("eqb", 40.0);
    let eq_c = mk_frac("eqc", 40.0);
    let mc_eq = compare_multi(
        &[MetricChannel {
            name: "cpu".into(),
            kind: MetricKind::Cpu,
            baseline: eq_b,
            candidate: eq_c,
        }],
        &MultiCompareOptions {
            compare: CompareOptions {
                bootstrap: 200,
                ..CompareOptions::default()
            },
            global_fdr: true,
        },
    )
    .unwrap();
    assert!(
        mc_eq.channels[0].attribution.nodes[0]
            .self_share_of_change
            .is_none()
    );
    let json = report::render_multi_json(&mc_eq, &table).unwrap();
    assert!(json.contains("\"self_share_of_change\": null"), "{json}");

    // (v) 20,000-deep stack non-overflow.
    let mut deep_table = FrameTable::new(NormalizeOptions::none());
    let deep: Vec<u32> = (0..20_000)
        .map(|i| deep_table.intern_raw("t", &format!("f{}", i % 7)).unwrap())
        .collect();
    let mk_deep = |tag: &str, base: f64| -> Vec<Profile> {
        (0..4)
            .map(|i| {
                Profile::from_stacks(
                    &format!("{tag}-{i}"),
                    Format::Collapsed,
                    "samples",
                    &[(deep.clone(), base + f64::from(i))],
                )
                .unwrap()
            })
            .collect()
    };
    let cmp_deep = compare(
        &mk_deep("db", 100.0),
        &mk_deep("dc", 100.0),
        &CompareOptions {
            bootstrap: 100,
            ..CompareOptions::default()
        },
    )
    .unwrap();
    let attr_deep = AttributionTree::from_comparison(&cmp_deep);
    assert_eq!(attr_deep.nodes.len(), 20_001);
    assert_attribution_conservation(&cmp_deep, &attr_deep);
}

#[test]
fn cli_multi_and_compare_attribution_end_to_end() {
    let pprof_dir = manifest_dir().join("bench/corpus/pprof");
    let mut cmd = bin();
    cmd.args(["multi", "-b"]);
    for i in 1..=6 {
        cmd.arg(pprof_dir.join(format!("base-{i:02}.pb.gz")));
    }
    cmd.arg("-c");
    for i in 1..=6 {
        cmd.arg(pprof_dir.join(format!("slow10-{i:02}.pb.gz")));
    }
    cmd.args([
        "--all-metrics",
        "--fdr",
        "by",
        "--bootstrap",
        "300",
        "--json",
        "-",
    ]);
    let out = cmd.output().unwrap();
    let stdout = String::from_utf8(out.stdout).unwrap();
    assert!(
        matches!(out.status.code(), Some(0) | Some(1)),
        "stderr: {}",
        String::from_utf8_lossy(&out.stderr)
    );
    assert!(stdout.contains("\"schema\": 2,"), "{stdout}");
    assert!(stdout.contains("\"kind\": \"multi\","), "{stdout}");
    assert!(stdout.contains("\"channels\": ["), "{stdout}");
    assert!(stdout.contains("\"attribution\":"), "{stdout}");

    // Mode B: --baseline-channel / --candidate-channel
    let perf_dir = manifest_dir().join("bench/corpus/perf");
    let mut cmd2 = bin();
    cmd2.arg("multi");
    for i in 1..=4 {
        cmd2.args([
            "--baseline-channel",
            &format!(
                "cpu={}",
                perf_dir.join(format!("base-{i:02}.folded")).display()
            ),
            "--candidate-channel",
            &format!(
                "cpu={}",
                perf_dir.join(format!("slow10-{i:02}.folded")).display()
            ),
        ]);
    }
    cmd2.args(["--bootstrap", "200"]);
    let out2 = cmd2.output().unwrap();
    let stdout2 = String::from_utf8(out2.stdout).unwrap();
    assert!(
        matches!(out2.status.code(), Some(0) | Some(1)),
        "stderr: {}",
        String::from_utf8_lossy(&out2.stderr)
    );
    assert!(stdout2.contains("Channel: cpu"), "{stdout2}");

    // compare --attribution
    let mut cmd3 = bin();
    cmd3.args(["compare", "--attribution", "-b"]);
    for i in 1..=10 {
        cmd3.arg(perf_dir.join(format!("base-{i:02}.folded")));
    }
    cmd3.arg("-c");
    for i in 1..=10 {
        cmd3.arg(perf_dir.join(format!("slow10-{i:02}.folded")));
    }
    cmd3.args(["--bootstrap", "300"]);
    let out3 = cmd3.output().unwrap();
    let stdout3 = String::from_utf8(out3.stdout).unwrap();
    assert_eq!(out3.status.code(), Some(1), "{stdout3}");
    assert!(stdout3.contains("Attribution (self vs callee"), "{stdout3}");
}
