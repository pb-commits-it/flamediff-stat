//! Statistics: Mann–Whitney U (exact with ties, or normal approximation), Hodges–Lehmann shift,
//! stratified bootstrap (percentile and BCa), Cliff's delta, leave-one-out stability diagnostics,
//! Benjamini–Hochberg / Benjamini–Yekutieli, and a portable PRNG.

pub mod mwu;
pub mod stability;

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

/// Bootstrap confidence interval endpoint method.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum CiMethod {
    /// Standard percentile bootstrap interval.
    #[default]
    Percentile,
    /// Bias-corrected and accelerated (BCa) bootstrap interval with pole guard.
    Bca,
}

impl CiMethod {
    /// Stable lowercase name.
    pub fn name(self) -> &'static str {
        match self {
            CiMethod::Percentile => "percentile",
            CiMethod::Bca => "bca",
        }
    }
}

/// Outcome of a BCa bootstrap interval computation.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct BcaResult {
    /// Confidence interval `(lo, hi)`.
    pub ci: (f64, f64),
    /// Effective method used (falls back to `CiMethod::Percentile` if the BCa pole guard triggers).
    pub method_effective: CiMethod,
    /// True when jackknife acceleration was skipped (`N > 120` or `< 2` runs/side) or the pole
    /// guard fell back to percentile.
    pub acceleration_fallback: bool,
}

/// Summary diagnostics for the multiple-testing family.
#[derive(Clone, Copy, Debug, Default, PartialEq)]
pub struct FdrDiagnostics {
    /// Number of tested hypotheses.
    pub tested: usize,
    /// Number of hypotheses with `q <= alpha`.
    pub fdr_significant: usize,
    /// Largest raw p-value among hypotheses with `q <= alpha` (`0.0` if none).
    pub alpha_eff: f64,
    /// Storey (`lambda = 0.5`) upper-bound heuristic for the null proportion `pi_0` in `[0, 1]`.
    /// Heuristic only because exact Mann–Whitney p-values are discrete.
    pub pi0_estimate: f64,
}

/// Shared sorted Hodges–Lehmann bootstrap replicates (reused identically by percentile and BCa).
fn bootstrap_hl_replicates(base: &[f64], cand: &[f64], resamples: u32, rng: &mut Rng) -> Vec<f64> {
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
    shifts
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
    let shifts = bootstrap_hl_replicates(base, cand, resamples, rng);
    let a = (1.0 - level) / 2.0;
    (
        quantile_sorted(&shifts, a),
        quantile_sorted(&shifts, 1.0 - a),
    )
}

/// Standard normal CDF `Phi(x) = 0.5 * erfc(-x / sqrt(2))`.
pub fn normal_cdf(x: f64) -> f64 {
    if x.is_nan() {
        return f64::NAN;
    }
    if x == f64::NEG_INFINITY {
        return 0.0;
    }
    if x == f64::INFINITY {
        return 1.0;
    }
    (0.5 * erfc(-x / std::f64::consts::SQRT_2)).clamp(0.0, 1.0)
}

/// Standard normal quantile function `Phi^-1(p)` via Acklam's rational minimax approximation
/// (max absolute error `< 1.15e-9` on `(0, 1)`).
pub fn normal_ppf(p: f64) -> f64 {
    if p.is_nan() {
        return f64::NAN;
    }
    if p <= 0.0 {
        return f64::NEG_INFINITY;
    }
    if p >= 1.0 {
        return f64::INFINITY;
    }
    const P_LOW: f64 = 0.02425;
    const P_HIGH: f64 = 1.0 - P_LOW;

    const A: [f64; 6] = [
        -39.696_830_286_653_76,
        220.946_098_424_520_5,
        -275.928_510_446_968_7,
        138.357_751_867_269,
        -30.664_798_066_147_16,
        2.506_628_277_459_239,
    ];
    const B: [f64; 5] = [
        -54.476_098_798_224_06,
        161.585_836_858_040_9,
        -155.698_979_859_886_6,
        66.801_311_887_719_72,
        -13.280_681_552_885_72,
    ];
    const C: [f64; 6] = [
        -7.784_894_002_430_293e-3,
        -0.322_396_458_041_136_5,
        -2.400_758_277_161_838,
        -2.549_732_539_343_734,
        4.374_664_141_464_968,
        2.938_163_982_698_783,
    ];
    const D: [f64; 4] = [
        7.784_695_709_041_462e-3,
        0.322_467_129_070_039_8,
        2.445_134_137_142_996,
        3.754_408_661_907_416,
    ];

    if p < P_LOW {
        let q = (-2.0 * p.ln()).sqrt();
        (((((C[0] * q + C[1]) * q + C[2]) * q + C[3]) * q + C[4]) * q + C[5])
            / ((((D[0] * q + D[1]) * q + D[2]) * q + D[3]) * q + 1.0)
    } else if p <= P_HIGH {
        let q = p - 0.5;
        let r = q * q;
        (((((A[0] * r + A[1]) * r + A[2]) * r + A[3]) * r + A[4]) * r + A[5]) * q
            / (((((B[0] * r + B[1]) * r + B[2]) * r + B[3]) * r + B[4]) * r + 1.0)
    } else {
        let q = (-2.0 * (1.0 - p).ln()).sqrt();
        -(((((C[0] * q + C[1]) * q + C[2]) * q + C[3]) * q + C[4]) * q + C[5])
            / ((((D[0] * q + D[1]) * q + D[2]) * q + D[3]) * q + 1.0)
    }
}

/// Compute BCa adjusted quantile levels `(alpha_lo, alpha_hi)` for bias correction `z0`,
/// acceleration `a`, and nominal confidence `level`. Returns `None` when the BCa denominator
/// hits or crosses the pole (`1 - a * (z0 + z) <= 1e-6`) or produces inverted/non-finite levels.
pub fn bca_adjusted_quantiles(z0: f64, a: f64, level: f64) -> Option<(f64, f64)> {
    let z_lo = normal_ppf((1.0 - level) / 2.0);
    let z_hi = -z_lo;
    let denom_lo = 1.0 - a * (z0 + z_lo);
    let denom_hi = 1.0 - a * (z0 + z_hi);
    if !denom_lo.is_finite() || !denom_hi.is_finite() || denom_lo <= 1e-6 || denom_hi <= 1e-6 {
        return None;
    }
    let alpha_lo = normal_cdf(z0 + (z0 + z_lo) / denom_lo);
    let alpha_hi = normal_cdf(z0 + (z0 + z_hi) / denom_hi);
    if !alpha_lo.is_finite() || !alpha_hi.is_finite() || alpha_lo > alpha_hi {
        return None;
    }
    Some((alpha_lo, alpha_hi))
}

/// Select BCa endpoints from `sorted_shifts` or fall back to the percentile interval if the pole
/// guard triggers.
pub fn select_bca_or_percentile(sorted_shifts: &[f64], z0: f64, a: f64, level: f64) -> BcaResult {
    if let Some((alpha_lo, alpha_hi)) = bca_adjusted_quantiles(z0, a, level) {
        let lo = quantile_sorted(sorted_shifts, alpha_lo);
        let hi = quantile_sorted(sorted_shifts, alpha_hi);
        if lo.is_finite() && hi.is_finite() && lo <= hi {
            return BcaResult {
                ci: (lo, hi),
                method_effective: CiMethod::Bca,
                acceleration_fallback: false,
            };
        }
    }
    let q = (1.0 - level) / 2.0;
    BcaResult {
        ci: (
            quantile_sorted(sorted_shifts, q),
            quantile_sorted(sorted_shifts, 1.0 - q),
        ),
        method_effective: CiMethod::Percentile,
        acceleration_fallback: true,
    }
}

/// Two-sample centred jackknife acceleration `a` for the Hodges–Lehmann shift (influence-function
/// k-sample form, bounded by `|a| <= 1/6`). Returns `(a, fallback)` where `fallback` is true when
/// `nb + nc > 120` or either group has `< 2` runs.
fn two_sample_jackknife_acceleration(base: &[f64], cand: &[f64]) -> (f64, bool) {
    let nb = base.len();
    let nc = cand.len();
    if nb < 2 || nc < 2 || nb + nc > 120 {
        return (0.0, true);
    }
    let mut tb = Vec::with_capacity(nb);
    let mut scratch_b = Vec::with_capacity(nb - 1);
    for i in 0..nb {
        scratch_b.clear();
        scratch_b.extend_from_slice(&base[..i]);
        scratch_b.extend_from_slice(&base[i + 1..]);
        tb.push(hodges_lehmann(&scratch_b, cand));
    }
    let mut tc = Vec::with_capacity(nc);
    let mut scratch_c = Vec::with_capacity(nc - 1);
    for j in 0..nc {
        scratch_c.clear();
        scratch_c.extend_from_slice(&cand[..j]);
        scratch_c.extend_from_slice(&cand[j + 1..]);
        tc.push(hodges_lehmann(base, &scratch_c));
    }
    let mb = mean(&tb);
    let mc = mean(&tc);
    let nbf = nb as f64;
    let ncf = nc as f64;
    let wb = (nb - 1) as f64 / nbf;
    let wc = (nc - 1) as f64 / ncf;
    let mut sum2 = 0.0;
    let mut sum3 = 0.0;
    for &t in &tb {
        let u = wb * (mb - t);
        sum2 += u * u;
        sum3 += u * u * u;
    }
    for &t in &tc {
        let u = wc * (mc - t);
        sum2 += u * u;
        sum3 += u * u * u;
    }
    if !sum2.is_finite() || sum2 <= 0.0 {
        return (0.0, false);
    }
    let a = sum3 / (6.0 * sum2.powf(1.5));
    if a.is_finite() {
        (a, false)
    } else {
        (0.0, false)
    }
}

/// Bias-corrected and accelerated (BCa) bootstrap CI of the Hodges–Lehmann shift, reusing the
/// exact bootstrap replicate stream of [`bootstrap_hl_ci`].
pub fn bootstrap_hl_bca_ci(
    base: &[f64],
    cand: &[f64],
    resamples: u32,
    level: f64,
    rng: &mut Rng,
) -> BcaResult {
    let shifts = bootstrap_hl_replicates(base, cand, resamples, rng);
    if shifts.is_empty() {
        return BcaResult {
            ci: (0.0, 0.0),
            method_effective: CiMethod::Percentile,
            acceleration_fallback: true,
        };
    }
    let hl = hodges_lehmann(base, cand);
    let lt = shifts.iter().filter(|&&s| s < hl).count() as f64;
    let eq = shifts.iter().filter(|&&s| s == hl).count() as f64;
    let p0 = (lt + 0.5 * eq) / shifts.len() as f64;
    let z0 = if p0 <= 0.0 {
        -6.0
    } else if p0 >= 1.0 {
        6.0
    } else {
        normal_ppf(p0).clamp(-6.0, 6.0)
    };
    let (a, acc_fallback) = two_sample_jackknife_acceleration(base, cand);
    let mut res = select_bca_or_percentile(&shifts, z0, a, level);
    res.acceleration_fallback |= acc_fallback;
    res
}

/// Cliff's delta rank effect size derived from the Mann–Whitney U statistic (`2*U/(nb*nc) - 1`).
pub fn cliffs_delta_from_u(u: f64, n_base: usize, n_cand: usize) -> f64 {
    if n_base == 0 || n_cand == 0 {
        return 0.0;
    }
    ((2.0 * u / (n_base * n_cand) as f64) - 1.0).clamp(-1.0, 1.0)
}

/// Cliff's delta rank effect size in `[-1, 1]`: `( #(c > b) - #(c < b) ) / (nb * nc)`.
pub fn cliffs_delta(base: &[f64], cand: &[f64]) -> f64 {
    if base.is_empty() || cand.is_empty() {
        return 0.0;
    }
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
    cliffs_delta_from_u(u, base.len(), cand.len())
}

/// Qualitative magnitude band for Cliff's delta (Romano et al., 2006).
pub fn cliffs_magnitude(d: f64) -> &'static str {
    let a = d.abs();
    if a < 0.147 {
        "negligible"
    } else if a < 0.33 {
        "small"
    } else if a < 0.474 {
        "medium"
    } else {
        "large"
    }
}

/// Compute summary FDR diagnostics (`tested`, `fdr_significant`, `alpha_eff`, Storey `pi0_estimate`).
pub fn fdr_diagnostics(pvals: &[f64], qvals: &[f64], alpha: f64) -> FdrDiagnostics {
    let m = pvals.len().min(qvals.len());
    if m == 0 {
        return FdrDiagnostics {
            tested: 0,
            fdr_significant: 0,
            alpha_eff: 0.0,
            pi0_estimate: 1.0,
        };
    }
    let mut fdr_significant = 0usize;
    let mut alpha_eff = 0.0f64;
    let mut above_half = 0usize;
    for i in 0..m {
        if qvals[i] <= alpha {
            fdr_significant += 1;
            if pvals[i] > alpha_eff {
                alpha_eff = pvals[i];
            }
        }
        if pvals[i] > 0.5 {
            above_half += 1;
        }
    }
    let pi0_estimate = ((above_half as f64) / (m as f64 * 0.5)).clamp(0.0, 1.0);
    FdrDiagnostics {
        tested: m,
        fdr_significant,
        alpha_eff,
        pi0_estimate,
    }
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
