//! Statistics: the exact Mann–Whitney distribution against exhaustive enumeration, the normal
//! approximation, BH/BY, Hodges–Lehmann and the bootstrap.

use flamediff_stat::stats::mwu::{ExactCache, mann_whitney, min_attainable_p, use_exact};
use flamediff_stat::stats::{Fdr, Rng, adjust, bootstrap_hl_ci, hodges_lehmann};

/// U of `cand` by pair counting (independent of the rank code): pairs with c > b, ties count 1/2.
fn u_pairs(base: &[f64], cand: &[f64]) -> f64 {
    let mut u = 0.0;
    for &c in cand {
        for &b in base {
            if c > b {
                u += 1.0;
            } else if c == b {
                u += 0.5;
            }
        }
    }
    u
}

/// Exhaustive permutation p-value over all labelings with `cand.len()` candidates.
fn exhaustive_p(base: &[f64], cand: &[f64]) -> f64 {
    let pooled: Vec<f64> = base.iter().chain(cand).copied().collect();
    let n = pooled.len();
    let k = cand.len();
    let mean = (base.len() * cand.len()) as f64 / 2.0;
    let obs = (u_pairs(base, cand) - mean).abs();
    let (mut extreme, mut total) = (0u64, 0u64);
    for mask in 0u32..(1 << n) {
        if mask.count_ones() as usize != k {
            continue;
        }
        let (mut b, mut c) = (Vec::new(), Vec::new());
        for (i, &v) in pooled.iter().enumerate() {
            if mask & (1 << i) != 0 {
                c.push(v);
            } else {
                b.push(v);
            }
        }
        total += 1;
        if (u_pairs(&b, &c) - mean).abs() >= obs - 1e-9 {
            extreme += 1;
        }
    }
    extreme as f64 / total as f64
}

#[test]
fn exact_p_matches_exhaustive_enumeration_with_and_without_ties() {
    let fixtures: Vec<(Vec<f64>, Vec<f64>)> = vec![
        (
            vec![1.0, 2.0, 3.0, 4.0, 5.0],
            vec![6.0, 7.0, 8.0, 9.0, 10.0],
        ),
        (vec![1.0, 3.0, 5.0, 7.0], vec![2.0, 4.0, 6.0, 8.0]),
        (vec![1.0, 1.0, 2.0, 2.0, 3.0], vec![2.0, 3.0, 3.0, 4.0, 4.0]),
        (vec![0.0, 0.0, 0.0, 1.0], vec![0.0, 1.0, 1.0, 1.0, 2.0, 2.0]),
        (vec![5.0, 5.0, 5.0], vec![5.0, 5.0, 6.0]),
        (
            vec![10.0, 12.0, 9.0, 11.0, 10.0, 13.0],
            vec![14.0, 10.0, 15.0, 12.0, 16.0, 13.0],
        ),
        (vec![3.5, 2.0], vec![1.0, 4.0, 3.5, 3.5, 0.5, 9.0, 2.0]),
    ];
    let mut cache = ExactCache::default();
    for (b, c) in &fixtures {
        let r = mann_whitney(b, c, &mut cache);
        assert!(r.exact);
        let want = exhaustive_p(b, c);
        assert!(
            (r.p - want).abs() < 1e-12,
            "{b:?} vs {c:?}: dp {} enumeration {want}",
            r.p
        );
        assert_eq!(r.u, u_pairs(b, c));
        // symmetric in the group order
        let r2 = mann_whitney(c, b, &mut cache);
        assert!((r2.p - r.p).abs() < 1e-12);
    }
}

#[test]
fn closed_form_values() {
    let mut cache = ExactCache::default();
    let b: Vec<f64> = (1..=5).map(f64::from).collect();
    let c: Vec<f64> = (6..=10).map(f64::from).collect();
    assert!((mann_whitney(&b, &c, &mut cache).p - 2.0 / 252.0).abs() < 1e-15);
    let b: Vec<f64> = (1..=10).map(f64::from).collect();
    let c: Vec<f64> = (11..=20).map(f64::from).collect();
    assert!((mann_whitney(&b, &c, &mut cache).p - 2.0 / 184_756.0).abs() < 1e-15);
    assert!((min_attainable_p(5, 5) - 2.0 / 252.0).abs() < 1e-15);
    assert!((min_attainable_p(10, 10) - 2.0 / 184_756.0).abs() < 1e-15);
    // identical values: no evidence at all
    assert_eq!(mann_whitney(&[3.0; 6], &[3.0; 6], &mut cache).p, 1.0);
    assert_eq!(mann_whitney(&[], &[1.0], &mut cache).p, 1.0);
}

fn normal_approx_reference(b: &[f64], c: &[f64]) -> f64 {
    // independent re-statement of the textbook approximation (no tie term needed: no ties)
    let (nb, nc) = (b.len() as f64, c.len() as f64);
    let u = u_pairs(b, c);
    let mu = nb * nc / 2.0;
    let sd = (nb * nc * (nb + nc + 1.0) / 12.0).sqrt();
    let z = ((u - mu).abs() - 0.5) / sd;
    flamediff_stat::stats::erfc(z / std::f64::consts::SQRT_2)
}

#[test]
fn exact_and_normal_agree_where_both_apply() {
    assert!(use_exact(30, 30));
    assert!(use_exact(10, 300));
    assert!(!use_exact(31, 31));
    let mut rng = Rng::new(7);
    let mut cache = ExactCache::default();
    for shift in [0.0, 0.3, 0.6] {
        let b: Vec<f64> = (0..30).map(|_| rng.unit()).collect();
        let c: Vec<f64> = (0..30).map(|_| rng.unit() + shift).collect();
        let exact = mann_whitney(&b, &c, &mut cache).p;
        let approx = normal_approx_reference(&b, &c);
        assert!(
            (exact - approx).abs() < 0.01 + 0.05 * exact,
            "shift {shift}: exact {exact} approx {approx}"
        );
    }
    // above the exact range the normal approximation is used and agrees with the reference
    let b: Vec<f64> = (0..40).map(|_| rng.unit()).collect();
    let c: Vec<f64> = (0..40).map(|_| rng.unit() + 0.2).collect();
    let r = mann_whitney(&b, &c, &mut cache);
    assert!(!r.exact);
    assert!((r.p - normal_approx_reference(&b, &c)).abs() < 1e-12);
}

#[test]
fn exact_distribution_is_valid_under_the_null() {
    // Under exchangeability P(p <= a) <= a for every a (discrete, so conservative).
    let mut rng = Rng::new(11);
    let mut cache = ExactCache::default();
    let trials = 4000;
    let mut below = [0u32; 3];
    let levels = [0.01, 0.05, 0.2];
    for _ in 0..trials {
        // integer-valued data to force ties
        let b: Vec<f64> = (0..6).map(|_| rng.below(5) as f64).collect();
        let c: Vec<f64> = (0..6).map(|_| rng.below(5) as f64).collect();
        let p = mann_whitney(&b, &c, &mut cache).p;
        for (i, a) in levels.iter().enumerate() {
            if p <= *a {
                below[i] += 1;
            }
        }
    }
    for (i, a) in levels.iter().enumerate() {
        let rate = f64::from(below[i]) / f64::from(trials);
        // 3.5 binomial standard errors of slack
        let slack = 3.5 * (a * (1.0 - a) / f64::from(trials)).sqrt();
        assert!(rate <= a + slack, "level {a}: rate {rate}");
    }
}

#[test]
fn bh_and_by_adjustment() {
    let p = [0.01, 0.04, 0.03, 0.2];
    let q = adjust(&p, Fdr::Bh);
    // sorted p: 0.01, 0.03, 0.04, 0.2 -> raw 0.04, 0.06, 0.0533, 0.2 -> step-up 0.04, 0.0533, 0.0533, 0.2
    let want = [0.04, 0.04 * 4.0 / 3.0, 0.04 * 4.0 / 3.0, 0.2];
    for (a, b) in q.iter().zip(want) {
        assert!((a - b).abs() < 1e-12, "{q:?}");
    }
    let c = 1.0 + 0.5 + 1.0 / 3.0 + 0.25;
    let qy = adjust(&p, Fdr::By);
    for (a, b) in qy.iter().zip(want) {
        assert!((a - (b * c).min(1.0)).abs() < 1e-12, "{qy:?}");
    }
    assert!(adjust(&[], Fdr::Bh).is_empty());
    assert_eq!(adjust(&[0.9, 1.0], Fdr::By), vec![1.0, 1.0]);
}

#[test]
fn hodges_lehmann_and_bootstrap_ci() {
    assert_eq!(hodges_lehmann(&[1.0, 2.0, 3.0], &[11.0, 12.0, 13.0]), 10.0);
    let mut rng = Rng::new(3);
    let b: Vec<f64> = (0..12).map(|_| 100.0 + rng.unit() * 4.0).collect();
    let c: Vec<f64> = (0..12).map(|_| 110.0 + rng.unit() * 4.0).collect();
    let (lo, hi) = bootstrap_hl_ci(&b, &c, 2000, 0.95, &mut Rng::new(1));
    assert!(
        lo > 6.0 && hi < 14.0 && lo < 10.0 && hi > 10.0,
        "[{lo}, {hi}]"
    );
    // one wild outlier run barely moves the robust interval
    let mut c2 = c.clone();
    c2[0] = -1000.0;
    let (lo2, _) = bootstrap_hl_ci(&b, &c2, 2000, 0.95, &mut Rng::new(1));
    assert!(lo2 > 5.0, "{lo2}");
    // deterministic for a seed
    assert_eq!(
        bootstrap_hl_ci(&b, &c, 500, 0.95, &mut Rng::new(9)),
        bootstrap_hl_ci(&b, &c, 500, 0.95, &mut Rng::new(9))
    );
}
