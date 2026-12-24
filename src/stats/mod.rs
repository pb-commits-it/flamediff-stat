//! Statistics: Mann–Whitney U (exact with ties, or normal approximation), Hodges–Lehmann shift,
//! stratified bootstrap, Benjamini–Hochberg / Benjamini–Yekutieli, and a portable PRNG.

pub mod mwu;

/// SplitMix64 step; also used to derive per-path seeds.
pub fn splitmix64(state: &mut u64) -> u64 {
    *state = state.wrapping_add(0x9e37_79b9_7f4a_7c15);
    let mut z = *state;
    z = (z ^ (z >> 30)).wrapping_mul(0xbf58_476d_1ce4_e5b9);
    z = (z ^ (z >> 27)).wrapping_mul(0x94d0_49bb_1331_11eb);
    z ^ (z >> 31)
}

/// xoshiro256** seeded through SplitMix64. Portable and stable across platforms and releases.
#[derive(Clone, Debug)]
pub struct Rng {
    s: [u64; 4],
}

impl Rng {
    /// Seed deterministically.
    pub fn new(seed: u64) -> Self {
        let mut st = seed;
        let s = [
            splitmix64(&mut st),
            splitmix64(&mut st),
            splitmix64(&mut st),
            splitmix64(&mut st),
        ];
        Rng { s }
    }

    /// Next 64 random bits.
    pub fn next_u64(&mut self) -> u64 {
        let result = self.s[1].wrapping_mul(5).rotate_left(7).wrapping_mul(9);
        let t = self.s[1] << 17;
        self.s[2] ^= self.s[0];
        self.s[3] ^= self.s[1];
        self.s[1] ^= self.s[2];
        self.s[0] ^= self.s[3];
        self.s[2] ^= t;
        self.s[3] = self.s[3].rotate_left(45);
        result
    }

    /// Uniform integer in `0..n` (Lemire's nearly divisionless method, unbiased).
    pub fn below(&mut self, n: u64) -> u64 {
        assert!(n > 0, "below(0)");
        let mut m = u128::from(self.next_u64()) * u128::from(n);
        let mut lo = m as u64;
        if lo < n {
            let t = n.wrapping_neg() % n;
            while lo < t {
                m = u128::from(self.next_u64()) * u128::from(n);
                lo = m as u64;
            }
        }
        (m >> 64) as u64
    }

    /// Uniform float in `[0, 1)`.
    pub fn unit(&mut self) -> f64 {
        (self.next_u64() >> 11) as f64 * (1.0 / (1u64 << 53) as f64)
    }
}

/// Arithmetic mean (0 for an empty slice).
pub fn mean(v: &[f64]) -> f64 {
    if v.is_empty() {
        0.0
    } else {
        v.iter().sum::<f64>() / v.len() as f64
    }
}

/// Median (0 for an empty slice).
pub fn median(v: &[f64]) -> f64 {
    if v.is_empty() {
        return 0.0;
    }
    let mut s = v.to_vec();
    s.sort_by(f64::total_cmp);
    let n = s.len();
    if n % 2 == 1 {
        s[n / 2]
    } else {
        (s[n / 2 - 1] + s[n / 2]) / 2.0
    }
}

/// Hodges–Lehmann shift: median of all pairwise differences `cand[j] - base[i]`.
pub fn hodges_lehmann(base: &[f64], cand: &[f64]) -> f64 {
    let mut d = Vec::with_capacity(base.len() * cand.len());
    for &c in cand {
        for &b in base {
            d.push(c - b);
        }
    }
    median_in_place(&mut d)
}

/// Percentile bootstrap CI of `mean(cand) - mean(base)`, resampling whole runs within each group.
/// Returns `(lo, hi)` at confidence `level`.
pub fn bootstrap_mean_diff_ci(
    base: &[f64],
    cand: &[f64],
    resamples: u32,
    level: f64,
    rng: &mut Rng,
) -> (f64, f64) {
    let nb = base.len() as u64;
    let nc = cand.len() as u64;
    let mut diffs = Vec::with_capacity(resamples as usize);
    for _ in 0..resamples {
        let mut sb = 0.0;
        for _ in 0..nb {
            sb += base[rng.below(nb) as usize];
        }
        let mut sc = 0.0;
        for _ in 0..nc {
            sc += cand[rng.below(nc) as usize];
        }
        diffs.push(sc / nc as f64 - sb / nb as f64);
    }
    diffs.sort_by(f64::total_cmp);
    let a = (1.0 - level) / 2.0;
    (quantile_sorted(&diffs, a), quantile_sorted(&diffs, 1.0 - a))
}

/// Percentile bootstrap CI of the Hodges–Lehmann shift, resampling whole runs within each group.
/// Robust to single outlier runs, and the natural interval for the rank test.
pub fn bootstrap_hl_ci(
    base: &[f64],
    cand: &[f64],
    resamples: u32,
    level: f64,
    rng: &mut Rng,
) -> (f64, f64) {
    let nb = base.len() as u64;
    let nc = cand.len() as u64;
    let mut rb = vec![0.0; base.len()];
    let mut rc = vec![0.0; cand.len()];
    let mut pairs = Vec::with_capacity(base.len() * cand.len());
    let mut shifts = Vec::with_capacity(resamples as usize);
    for _ in 0..resamples {
        for x in rb.iter_mut() {
            *x = base[rng.below(nb) as usize];
        }
        for x in rc.iter_mut() {
            *x = cand[rng.below(nc) as usize];
        }
        pairs.clear();
        for &c in &rc {
            for &b in &rb {
                pairs.push(c - b);
            }
        }
        shifts.push(median_in_place(&mut pairs));
    }
    shifts.sort_by(f64::total_cmp);
    let a = (1.0 - level) / 2.0;
    (
        quantile_sorted(&shifts, a),
        quantile_sorted(&shifts, 1.0 - a),
    )
}

fn median_in_place(d: &mut [f64]) -> f64 {
    let n = d.len();
    if n == 0 {
        return 0.0;
    }
    if n % 2 == 1 {
        let (_, m, _) = d.select_nth_unstable_by(n / 2, f64::total_cmp);
        *m
    } else {
        let (lo, hi_first, _) = d.select_nth_unstable_by(n / 2, f64::total_cmp);
        let hi = *hi_first;
        let lo_max = lo.iter().copied().fold(f64::NEG_INFINITY, f64::max);
        (lo_max + hi) / 2.0
    }
}

/// Linear-interpolated quantile of sorted data (type 7).
pub fn quantile_sorted(s: &[f64], q: f64) -> f64 {
    if s.is_empty() {
        return 0.0;
    }
    let h = (s.len() - 1) as f64 * q.clamp(0.0, 1.0);
    let lo = h.floor() as usize;
    let hi = h.ceil() as usize;
    s[lo] + (h - lo as f64) * (s[hi] - s[lo])
}

/// Multiple-testing correction.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Fdr {
    /// Benjamini–Hochberg (valid under independence or positive regression dependence).
    Bh,
    /// Benjamini–Yekutieli (valid under arbitrary dependence; more conservative).
    By,
}

/// Adjusted q-values in the input order.
pub fn adjust(p: &[f64], method: Fdr) -> Vec<f64> {
    let m = p.len();
    if m == 0 {
        return Vec::new();
    }
    let c = match method {
        Fdr::Bh => 1.0,
        Fdr::By => (1..=m).map(|i| 1.0 / i as f64).sum(),
    };
    let mut idx: Vec<usize> = (0..m).collect();
    idx.sort_by(|&a, &b| p[a].total_cmp(&p[b]));
    let mut q = vec![0.0; m];
    let mut running = f64::INFINITY;
    for rank in (0..m).rev() {
        let i = idx[rank];
        let v = (p[i] * m as f64 * c / (rank + 1) as f64).min(1.0);
        running = running.min(v);
        q[i] = running;
    }
    q
}

/// Complementary error function, Chebyshev fit with fractional error below 1.2e-7 everywhere
/// (Press et al., *Numerical Recipes*, `erfcc`).
pub fn erfc(x: f64) -> f64 {
    let z = x.abs();
    let t = 1.0 / (1.0 + 0.5 * z);
    let ans = t
        * (-z * z - 1.265_512_23
            + t * (1.000_023_68
                + t * (0.374_091_96
                    + t * (0.096_784_18
                        + t * (-0.186_288_06
                            + t * (0.278_868_07
                                + t * (-1.135_203_98
                                    + t * (1.488_515_87
                                        + t * (-0.822_152_23 + t * 0.170_872_77)))))))))
            .exp();
    if x >= 0.0 { ans } else { 2.0 - ans }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn bh_matches_hand_computation() {
        let q = adjust(&[0.01, 0.04, 0.03, 0.2], Fdr::Bh);
        let want = [0.04, 0.04 * 4.0 / 3.0 * 0.75 / 0.75 * 1.0, 0.04, 0.2];
        // p sorted: 0.01(1) 0.03(2) 0.04(3) 0.2(4): raw 0.04, 0.06, 0.0533, 0.2 -> monotone 0.04, 0.0533, 0.0533, 0.2
        assert!((q[0] - 0.04).abs() < 1e-12);
        assert!((q[2] - 0.04 * 4.0 / 3.0).abs() < 1e-12);
        assert!((q[1] - 0.04 * 4.0 / 3.0).abs() < 1e-12);
        assert!((q[3] - 0.2).abs() < 1e-12);
        let _ = want;
    }

    #[test]
    fn erfc_reference_values() {
        // erfc(0) = 1, erfc(1) = 0.157299207050285, erfc(2) = 0.004677734981047, erfc(-1) = 1.842700792949715
        assert!((erfc(0.0) - 1.0).abs() < 1e-7);
        assert!((erfc(1.0) / 0.157_299_207_050_285 - 1.0).abs() < 2e-7);
        assert!((erfc(2.0) / 0.004_677_734_981_047 - 1.0).abs() < 2e-7);
        assert!((erfc(-1.0) - 1.842_700_792_949_715).abs() < 2e-7);
    }

    #[test]
    fn hl_and_median() {
        assert_eq!(median(&[3.0, 1.0, 2.0]), 2.0);
        assert_eq!(median(&[4.0, 1.0, 2.0, 3.0]), 2.5);
        assert_eq!(hodges_lehmann(&[1.0, 2.0], &[3.0, 5.0]), 2.5);
        assert_eq!(hodges_lehmann(&[0.0, 0.0, 0.0], &[1.0, 1.0, 10.0]), 1.0);
    }

    #[test]
    fn rng_is_portable_and_unbiased_enough() {
        let mut r = Rng::new(0);
        let first: Vec<u64> = (0..3).map(|_| r.next_u64()).collect();
        let mut r2 = Rng::new(0);
        assert_eq!(first, (0..3).map(|_| r2.next_u64()).collect::<Vec<_>>());
        let mut counts = [0u32; 7];
        for _ in 0..70_000 {
            counts[r.below(7) as usize] += 1;
        }
        for c in counts {
            assert!((9_500..10_500).contains(&c), "{counts:?}");
        }
    }
}
