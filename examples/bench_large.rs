//! Opt-in large-profile streaming, multi-metric, SARIF, and SVG benchmark harness.
//!
//! ```text
//! cargo run --locked --offline --release --example bench_large -- <work-dir> [--runs N] [--stacks S]
//! ```
//!
//! Generates deterministic synthetic folded and multi-sample-type pprof profiles into `<work-dir>`,
//! exercises streaming bounded-memory parsing, single-metric and multi-metric comparison, SARIF
//! 2.1.0 rendering, and icicle/flamegraph SVG rendering, and prints bytes, stacks, nodes, and
//! elapsed milliseconds (no flaky wall-clock pass/fail thresholds).

use std::fs::File;
use std::io::{BufReader, Write};
use std::path::PathBuf;
use std::time::Instant;

use flamediff_stat::multi::{MetricChannel, MultiCompareOptions, compare_multi, infer_metric_kind};
use flamediff_stat::normalize::NormalizeOptions;
use flamediff_stat::parse::pprof;
use flamediff_stat::report::{GatePolicy, render_json_v2};
use flamediff_stat::sarif::{SarifOptions, render_multi_sarif, render_sarif};
use flamediff_stat::stats::{CiMethod, Rng};
use flamediff_stat::svg::{SvgLayout, SvgOptions, Theme, render_svg_with_options};
use flamediff_stat::{CompareOptions, FrameTable, ParseOptions, compare, parse_profile_reader};

fn varint(out: &mut Vec<u8>, mut v: u64) {
    loop {
        let b = (v & 0x7f) as u8;
        v >>= 7;
        if v == 0 {
            out.push(b);
            return;
        }
        out.push(b | 0x80);
    }
}

fn pb_key(out: &mut Vec<u8>, field: u64, wt: u8) {
    varint(out, (field << 3) | u64::from(wt));
}

fn pb_int(out: &mut Vec<u8>, field: u64, v: u64) {
    pb_key(out, field, 0);
    varint(out, v);
}

fn pb_bytes(out: &mut Vec<u8>, field: u64, data: &[u8]) {
    pb_key(out, field, 2);
    varint(out, data.len() as u64);
    out.extend_from_slice(data);
}

fn encode_synthetic_pprof(n_leaves: usize, seed: u64, cpu_shift: f64, alloc_shift: f64) -> Vec<u8> {
    let mut rng = Rng::new(seed);
    let mut strings = vec![
        String::new(),
        "cpu".into(),
        "nanoseconds".into(),
        "alloc_space".into(),
        "bytes".into(),
        "/src/service.go".into(),
        "main.main".into(),
    ];
    for stage in 0..8 {
        strings.push(format!("svc.stage_{stage}"));
    }
    let leaf_str_start = strings.len();
    for lf in 0..n_leaves {
        strings.push(format!("svc.worker_{lf}"));
    }

    let mut out = Vec::with_capacity(n_leaves * 48);
    // sample_types: cpu/nanoseconds (1,2), alloc_space/bytes (3,4)
    for (t, u) in [(1u64, 2u64), (3u64, 4u64)] {
        let mut m = Vec::new();
        pb_int(&mut m, 1, t);
        pb_int(&mut m, 2, u);
        pb_bytes(&mut out, 1, &m);
    }
    // functions: 1=main, 2..9=stages, 10..=leaves
    let fn_count = 1 + 8 + n_leaves;
    for fid in 1..=fn_count {
        let s_idx = if fid == 1 {
            6
        } else if fid <= 9 {
            7 + (fid - 2)
        } else {
            leaf_str_start + (fid - 10)
        };
        let mut m = Vec::new();
        pb_int(&mut m, 1, fid as u64);
        pb_int(&mut m, 2, s_idx as u64);
        pb_int(&mut m, 3, s_idx as u64);
        pb_int(&mut m, 4, 5);
        pb_bytes(&mut out, 5, &m);
        // 1-to-1 location
        let mut loc = Vec::new();
        pb_int(&mut loc, 1, fid as u64);
        let mut line = Vec::new();
        pb_int(&mut line, 1, fid as u64);
        pb_int(&mut line, 2, 10);
        pb_bytes(&mut loc, 4, &line);
        pb_bytes(&mut out, 4, &loc);
    }
    // samples
    for lf in 0..n_leaves {
        let stage_id = 2 + (lf % 8) as u64;
        let leaf_id = 10 + lf as u64;
        let base_cpu = if lf == 0 { 2_000_000.0 } else { 15_000.0 };
        let base_alloc = if lf == 0 { 1_500_000.0 } else { 10_000.0 };
        let jit = 1.0 + 0.04 * (rng.unit() * 2.0 - 1.0);
        let cpu_m = if lf == 0 { 1.0 + cpu_shift } else { 1.0 };
        let alloc_m = if lf == 0 { 1.0 + alloc_shift } else { 1.0 };
        let cv = (base_cpu * cpu_m * jit).round() as u64;
        let av = (base_alloc * alloc_m * jit).round() as u64;
        let mut s = Vec::new();
        pb_int(&mut s, 1, leaf_id);
        pb_int(&mut s, 1, stage_id);
        pb_int(&mut s, 1, 1);
        pb_int(&mut s, 2, cv);
        pb_int(&mut s, 2, av);
        pb_bytes(&mut out, 2, &s);
    }
    for s in &strings {
        pb_bytes(&mut out, 6, s.as_bytes());
    }
    out
}

fn main() {
    let mut it = std::env::args().skip(1);
    let work_dir = PathBuf::from(
        it.next()
            .expect("usage: bench_large <work-dir> [--runs N] [--stacks S]"),
    );
    let mut runs_per_side = 10usize;
    let mut stacks_per_run = 4_000usize;
    while let Some(flag) = it.next() {
        let val = it.next().expect("flag value");
        match flag.as_str() {
            "--runs" => runs_per_side = val.parse().unwrap(),
            "--stacks" => stacks_per_run = val.parse().unwrap(),
            _ => panic!("unknown flag {flag}"),
        }
    }
    std::fs::create_dir_all(&work_dir).unwrap();

    // 1. Large folded profile streaming parse + compare + JSON v2 + SARIF + SVG (icicle + flamegraph).
    let mut folded_bytes = 0u64;
    let mut base_paths = Vec::with_capacity(runs_per_side);
    let mut cand_paths = Vec::with_capacity(runs_per_side);
    let mut rng = Rng::new(0xbe4c_0001);
    for side in ["base", "cand"] {
        for r in 0..runs_per_side {
            let p = work_dir.join(format!("{side}-{r:02}.folded"));
            let mut f = File::create(&p).unwrap();
            let mut buf = String::with_capacity(stacks_per_run * 40);
            for s in 0..stacks_per_run {
                let stage = s % 16;
                let sub = (s / 16) % 16;
                let base_w = if s == 0 {
                    12_000.0
                } else {
                    20.0 + (s % 17) as f64
                };
                let shift = if side == "cand" && s == 0 { 1.18 } else { 1.0 };
                let jit = 1.0 + 0.03 * (rng.unit() * 2.0 - 1.0);
                let w = (base_w * shift * jit).round() as u64;
                buf.push_str(&format!("app;stage_{stage};sub_{sub};leaf_{s} {w}\n"));
            }
            f.write_all(buf.as_bytes()).unwrap();
            folded_bytes += buf.len() as u64;
            if side == "base" {
                base_paths.push(p);
            } else {
                cand_paths.push(p);
            }
        }
    }

    let t0 = Instant::now();
    let mut table = FrameTable::new(NormalizeOptions::default());
    let parse_opts = ParseOptions::default();
    let mut base = Vec::with_capacity(runs_per_side);
    let mut cand = Vec::with_capacity(runs_per_side);
    for p in &base_paths {
        let r = BufReader::with_capacity(64 * 1024, File::open(p).unwrap());
        base.push(
            parse_profile_reader(&p.display().to_string(), r, None, &parse_opts, &mut table)
                .unwrap(),
        );
    }
    for p in &cand_paths {
        let r = BufReader::with_capacity(64 * 1024, File::open(p).unwrap());
        cand.push(
            parse_profile_reader(&p.display().to_string(), r, None, &parse_opts, &mut table)
                .unwrap(),
        );
    }
    let parse_ms = t0.elapsed().as_secs_f64() * 1e3;

    let t1 = Instant::now();
    let cmp_opts = CompareOptions {
        ci_method: CiMethod::Bca,
        bootstrap: 500,
        ..CompareOptions::default()
    };
    let cmp = compare(&base, &cand, &cmp_opts).unwrap();
    let cmp_ms = t1.elapsed().as_secs_f64() * 1e3;

    let t2 = Instant::now();
    let json_v2 = render_json_v2(&cmp, &table, &GatePolicy::default()).unwrap();
    let sarif = render_sarif(&cmp, &table, &SarifOptions::default()).unwrap();
    let svg_icicle = render_svg_with_options(
        &cmp,
        &table,
        &SvgOptions {
            theme: Theme::Light,
            layout: SvgLayout::Icicle,
        },
    )
    .unwrap();
    let svg_flame = render_svg_with_options(
        &cmp,
        &table,
        &SvgOptions {
            theme: Theme::Dark,
            layout: SvgLayout::Flamegraph,
        },
    )
    .unwrap();
    let render_ms = t2.elapsed().as_secs_f64() * 1e3;

    println!(
        "folded_large: runs={}v{} stacks_per_run={} total_bytes={} tree_nodes={} tested={} regressions={} parse_ms={:.1} compare_bca_ms={:.1} render_ms={:.1} json_v2_bytes={} sarif_bytes={} svg_icicle_bytes={} svg_flamegraph_bytes={}",
        runs_per_side,
        runs_per_side,
        stacks_per_run,
        folded_bytes,
        cmp.tree.len(),
        cmp.tested,
        cmp.regressions(),
        parse_ms,
        cmp_ms,
        render_ms,
        json_v2.len(),
        sarif.len(),
        svg_icicle.len(),
        svg_flame.len()
    );

    // 2. Multi-metric pprof single-pass benchmark (CPU -15%, alloc +25%).
    let t3 = Instant::now();
    let mut mtable = FrameTable::new(NormalizeOptions::default());
    let mut cpu_b = Vec::with_capacity(runs_per_side);
    let mut alloc_b = Vec::with_capacity(runs_per_side);
    let mut cpu_c = Vec::with_capacity(runs_per_side);
    let mut alloc_c = Vec::with_capacity(runs_per_side);
    let mut pprof_bytes = 0u64;
    let leaves = (stacks_per_run / 4).max(256);
    for r in 0..runs_per_side {
        let bb = encode_synthetic_pprof(leaves, 0x5000 + r as u64, 0.0, 0.0);
        let cb = encode_synthetic_pprof(leaves, 0x6000 + r as u64, -0.15, 0.25);
        pprof_bytes += (bb.len() + cb.len()) as u64;
        let bp =
            pprof::parse_multi(&format!("mb-{r}.pb"), &bb, &[], &parse_opts, &mut mtable).unwrap();
        let cp =
            pprof::parse_multi(&format!("mc-{r}.pb"), &cb, &[], &parse_opts, &mut mtable).unwrap();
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
    let mc = compare_multi(
        &channels,
        &MultiCompareOptions {
            compare: CompareOptions {
                bootstrap: 400,
                ..CompareOptions::default()
            },
            global_fdr: true,
        },
    )
    .unwrap();
    let multi_sarif = render_multi_sarif(&mc, &mtable, &SarifOptions::default()).unwrap();
    let multi_ms = t3.elapsed().as_secs_f64() * 1e3;
    println!(
        "pprof_multi: runs={}v{} leaves={} total_bytes={} channels={} cross_metric={} multi_sarif_bytes={} elapsed_ms={:.1}",
        runs_per_side,
        runs_per_side,
        leaves,
        pprof_bytes,
        mc.channels.len(),
        mc.cross_metric.len(),
        multi_sarif.len(),
        multi_ms
    );
}
