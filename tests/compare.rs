//! Comparison semantics on constructed profiles.

use flamediff_stat::normalize::NormalizeOptions;
use flamediff_stat::stats::Rng;
use flamediff_stat::{
    CompareOptions, Error, Format, FrameTable, Limits, Metric, Profile, Verdict, compare,
};

struct World {
    table: FrameTable,
    rng: Rng,
    id: u64,
}

impl World {
    fn new() -> World {
        World {
            table: FrameTable::new(NormalizeOptions::default()),
            rng: Rng::new(42),
            id: 0,
        }
    }

    fn path(&mut self, s: &str) -> Vec<u32> {
        s.split(';')
            .map(|f| self.table.intern_raw("t", f).unwrap())
            .collect()
    }

    /// One run: `main;a;hot` (400), `main;a;warm` (200), `main;b` (300), `main;tiny` (2),
    /// each with ~3% noise, the whole run scaled by `speed`; `hot` multiplied by `hot_factor`.
    fn run(&mut self, hot_factor: f64, speed: f64) -> Profile {
        self.id += 1;
        let mut stacks = Vec::new();
        for (p, w) in [
            ("main;a;hot", 400.0 * hot_factor),
            ("main;a;warm", 200.0),
            ("main;b", 300.0),
            ("main;tiny", 2.0),
        ] {
            let noise = 1.0 + 0.03 * (self.rng.unit() * 2.0 - 1.0);
            let path = self.path(p);
            stacks.push((path, (w * noise * speed).round()));
        }
        Profile::from_stacks(
            &format!("run-{}", self.id),
            Format::Collapsed,
            "samples",
            &stacks,
        )
        .unwrap()
    }

    fn runs(&mut self, n: usize, hot_factor: f64) -> Vec<Profile> {
        (0..n).map(|_| self.run(hot_factor, 1.0)).collect()
    }

    fn verdict(&self, cmp: &flamediff_stat::Comparison, path: &str) -> (Verdict, bool) {
        for s in &cmp.stats {
            if cmp.path_names(s.node, &self.table).join(";") == path {
                return (s.verdict, s.origin);
            }
        }
        panic!("no path {path}");
    }
}

#[test]
fn injected_regression_is_flagged_at_its_origin_with_ancestors() {
    let mut w = World::new();
    let base = w.runs(10, 1.0);
    let cand = w.runs(10, 1.15);
    let cmp = compare(&base, &cand, &CompareOptions::default()).unwrap();
    assert_eq!(w.verdict(&cmp, "main;a;hot"), (Verdict::Regression, true));
    assert_eq!(w.verdict(&cmp, "main;a"), (Verdict::Regression, false));
    assert_eq!(w.verdict(&cmp, "main"), (Verdict::Regression, false));
    assert_eq!(w.verdict(&cmp, "main;a;warm").0, Verdict::Unchanged);
    assert_eq!(w.verdict(&cmp, "main;b").0, Verdict::Unchanged);
    assert_eq!(w.verdict(&cmp, "main;tiny").0, Verdict::Untested);
    let hot = cmp
        .flagged(Verdict::Regression)
        .into_iter()
        .find(|s| s.origin)
        .unwrap();
    assert!(hot.ci.0 > 0.0 && hot.ci.0 < hot.hl && hot.hl < hot.ci.1);
    assert!((hot.delta_mean - 60.0).abs() < 15.0, "{}", hot.delta_mean);
    assert!(
        cmp.stats[0].verdict == Verdict::Regression,
        "root: overall slowdown"
    );
}

#[test]
fn same_distribution_flags_nothing() {
    let mut w = World::new();
    let base = w.runs(12, 1.0);
    let cand = w.runs(12, 1.0);
    let cmp = compare(&base, &cand, &CompareOptions::default()).unwrap();
    assert_eq!(cmp.regressions() + cmp.improvements(), 0);
    assert!(cmp.tested >= 5);
}

#[test]
fn share_metric_reports_fractions_of_the_run_total() {
    let mut w = World::new();
    let base = w.runs(10, 1.0);
    let cand = w.runs(10, 1.15);
    let share = compare(
        &base,
        &cand,
        &CompareOptions {
            metric: Metric::Share,
            ..CompareOptions::default()
        },
    )
    .unwrap();
    assert_eq!(w.verdict(&share, "main;a;hot"), (Verdict::Regression, true));
    // compositional effect: the root is always 100%, so it never changes
    assert_eq!(share.stats[0].verdict, Verdict::Unchanged);
    assert!((share.stats[0].base_mean - 1.0).abs() < 1e-12);
}

#[test]
fn improvements_mirror_regressions() {
    let mut w = World::new();
    let base = w.runs(10, 1.0);
    let cand = w.runs(10, 0.8);
    let cmp = compare(&base, &cand, &CompareOptions::default()).unwrap();
    assert_eq!(w.verdict(&cmp, "main;a;hot"), (Verdict::Improvement, true));
    assert_eq!(cmp.regressions(), 0);
}

#[test]
fn min_delta_and_ci_width_gates() {
    let mut w = World::new();
    let base = w.runs(10, 1.0);
    let cand = w.runs(10, 1.15);
    let strict = CompareOptions {
        min_delta: 0.2,
        ..CompareOptions::default()
    };
    assert_eq!(compare(&base, &cand, &strict).unwrap().regressions(), 0);
    let narrow = CompareOptions {
        max_ci_width: Some(0.0001),
        ..CompareOptions::default()
    };
    assert_eq!(compare(&base, &cand, &narrow).unwrap().regressions(), 0);
}

#[test]
fn input_validation() {
    let mut w = World::new();
    let base = w.runs(4, 1.0);
    let cand = w.runs(4, 1.0);
    let opts = CompareOptions::default();
    assert!(matches!(
        compare(&base[..1], &cand, &opts),
        Err(Error::Input(_))
    ));
    let mut dup = cand.clone();
    dup[1] = base[0].clone();
    assert!(matches!(compare(&base, &dup, &opts), Err(Error::Input(_))));
    let mut other_unit = cand.clone();
    other_unit[0].meta.unit = "cpu/nanoseconds".into();
    assert!(matches!(
        compare(&base, &other_unit, &opts),
        Err(Error::Input(_))
    ));
    let empty = Profile::from_stacks("empty", Format::Collapsed, "samples", &[]).unwrap();
    let mut with_empty = cand.clone();
    with_empty[0] = empty;
    assert!(matches!(
        compare(&base, &with_empty, &opts),
        Err(Error::Input(_))
    ));
    let limited = CompareOptions {
        limits: Limits {
            max_bootstrap_work: 10,
            ..Limits::default()
        },
        ..CompareOptions::default()
    };
    assert!(matches!(
        compare(&base, &cand, &limited),
        Err(Error::Limit { .. })
    ));
    let tree_limited = CompareOptions {
        limits: Limits {
            max_tree_nodes: 3,
            ..Limits::default()
        },
        ..CompareOptions::default()
    };
    assert!(matches!(
        compare(&base, &cand, &tree_limited),
        Err(Error::Limit { .. })
    ));
}

#[test]
fn low_power_and_share_warnings() {
    let mut w = World::new();
    let base = w.runs(3, 1.0);
    let cand = w.runs(3, 1.5);
    let cmp = compare(&base, &cand, &CompareOptions::default()).unwrap();
    assert!(
        cmp.warnings.iter().any(|m| m.contains("low power")),
        "{:?}",
        cmp.warnings
    );
    assert_eq!(
        cmp.regressions(),
        0,
        "3 vs 3 cannot reach q <= 0.05 over several paths"
    );
    let share = compare(
        &w.runs(10, 1.0),
        &w.runs(10, 1.0),
        &CompareOptions {
            metric: Metric::Share,
            ..CompareOptions::default()
        },
    )
    .unwrap();
    assert!(share.warnings.iter().any(|m| m.contains("share metric")));
}

#[test]
fn results_are_deterministic_for_a_seed() {
    let mut w = World::new();
    let base = w.runs(8, 1.0);
    let cand = w.runs(8, 1.1);
    let a = compare(&base, &cand, &CompareOptions::default()).unwrap();
    let b = compare(&base, &cand, &CompareOptions::default()).unwrap();
    for (x, y) in a.stats.iter().zip(&b.stats) {
        assert_eq!(x.ci.0.to_bits(), y.ci.0.to_bits());
        assert_eq!(x.q.to_bits(), y.q.to_bits());
    }
}

#[test]
fn deep_stacks_do_not_overflow() {
    let mut table = FrameTable::new(NormalizeOptions::none());
    let deep: Vec<u32> = (0..20_000)
        .map(|i| table.intern_raw("t", &format!("f{}", i % 7)).unwrap())
        .collect();
    let mk = |id: u32, w: f64| {
        Profile::from_stacks(
            &format!("deep-{id}"),
            Format::Collapsed,
            "samples",
            &[(deep.clone(), w)],
        )
        .unwrap()
    };
    let base: Vec<Profile> = (0..4).map(|i| mk(i, 100.0 + f64::from(i))).collect();
    let cand: Vec<Profile> = (4..8).map(|i| mk(i, 100.0 + f64::from(i))).collect();
    let opts = CompareOptions {
        bootstrap: 100,
        ..CompareOptions::default()
    };
    let cmp = compare(&base, &cand, &opts).unwrap();
    assert_eq!(cmp.tree.len(), 20_001);
    // Full paths of a 20,000-deep chain are quadratic in size: the output budget stops it.
    assert!(matches!(
        flamediff_stat::report::render_json(&cmp, &table),
        Err(flamediff_stat::Error::Limit { .. })
    ));
    // The SVG draws at most 256 rows and short tooltips, so it stays small.
    let svg =
        flamediff_stat::svg::render_svg(&cmp, &table, flamediff_stat::svg::Theme::Light).unwrap();
    assert!(svg.len() < 2_000_000, "{}", svg.len());
}

#[test]
fn origin_counts_offsetting_flagged_callees() {
    // parent +90 = self +80 + child x +70 + child y -60: callees explain only +10, so the parent
    // is an origin even though a same-direction child is flagged.
    let mut table = FrameTable::new(NormalizeOptions::none());
    let mut rng = Rng::new(5);
    let mut mk = |tag: &str, i: u32, p: f64, x: f64, y: f64, other: f64| {
        let mut path = |s: &str| -> Vec<u32> {
            s.split(';')
                .map(|f| table.intern_raw("t", f).unwrap())
                .collect()
        };
        let n = |v: f64, rng: &mut Rng| (v * (1.0 + 0.01 * (rng.unit() - 0.5))).round();
        let stacks = vec![
            (path("main;p"), n(p, &mut rng)),
            (path("main;p;x"), n(x, &mut rng)),
            (path("main;p;y"), n(y, &mut rng)),
            (path("main;q"), n(other, &mut rng)),
        ];
        Profile::from_stacks(&format!("{tag}-{i}"), Format::Collapsed, "samples", &stacks).unwrap()
    };
    let base: Vec<Profile> = (0..10)
        .map(|i| mk("b", i, 200.0, 300.0, 300.0, 1000.0))
        .collect();
    let cand: Vec<Profile> = (0..10)
        .map(|i| mk("c", i, 280.0, 370.0, 240.0, 1000.0))
        .collect();
    let cmp = compare(&base, &cand, &CompareOptions::default()).unwrap();
    let find = |name: &str| {
        cmp.stats
            .iter()
            .find(|s| cmp.path_names(s.node, &table).join(";") == name)
            .unwrap()
    };
    assert_eq!(find("main;p;x").verdict, Verdict::Regression);
    assert_eq!(find("main;p;y").verdict, Verdict::Improvement);
    let p = find("main;p");
    assert_eq!(p.verdict, Verdict::Regression);
    assert!(p.origin, "net callee change +10 of +90");
}

#[test]
fn matrix_and_output_budgets() {
    let mut w = World::new();
    let base = w.runs(4, 1.0);
    let cand = w.runs(4, 1.0);
    let cells = CompareOptions {
        limits: Limits {
            max_matrix_cells: 16,
            ..Limits::default()
        },
        ..CompareOptions::default()
    };
    assert!(matches!(
        compare(&base, &cand, &cells),
        Err(Error::Limit { .. })
    ));
    let out = CompareOptions {
        limits: Limits {
            max_output_bytes: 2_000,
            ..Limits::default()
        },
        ..CompareOptions::default()
    };
    let cmp = compare(&base, &cand, &out).unwrap();
    assert!(matches!(
        flamediff_stat::report::render_json(&cmp, &w.table),
        Err(Error::Limit { .. })
    ));
    assert!(matches!(
        flamediff_stat::svg::render_svg(&cmp, &w.table, flamediff_stat::svg::Theme::Light),
        Err(Error::Limit { .. })
    ));
}

#[test]
fn confidence_level_labels_follow_the_setting() {
    let mut w = World::new();
    let base = w.runs(10, 1.0);
    let cand = w.runs(10, 1.15);
    let cmp = compare(
        &base,
        &cand,
        &CompareOptions {
            ci_level: 0.9,
            ..CompareOptions::default()
        },
    )
    .unwrap();
    let t = flamediff_stat::report::render_table(&cmp, &w.table, 10, false);
    assert!(t.contains("90% CI") && !t.contains("95%"), "{t}");
    let svg =
        flamediff_stat::svg::render_svg(&cmp, &w.table, flamediff_stat::svg::Theme::Light).unwrap();
    assert!(svg.contains("90% CI") && !svg.contains("95%"));
}
