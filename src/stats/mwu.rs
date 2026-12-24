//! Two-sided Mann–Whitney U test with mid-ranks.
//!
//! Exact mode: the permutation distribution of the candidate group's rank sum, conditional on the
//! observed tie pattern, by integer dynamic programming over doubled mid-ranks (so every quantity
//! is an integer). Two-sided p = P(|S − E S| ≥ |s − E S|). Results are cached by
//! `(n_base, n_cand, ordered tie-group sizes)`. Normal mode: tie-corrected variance with a
//! continuity correction.

use std::collections::HashMap;

/// Exact distribution is used when `N <= 60`, or when the smaller group has at most 10 runs and
/// `N <= 400`.
pub fn use_exact(n_base: usize, n_cand: usize) -> bool {
    let n = n_base + n_cand;
    n <= 60 || (n_base.min(n_cand) <= 10 && n <= 400)
}

/// Outcome of one test.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct MwuResult {
    /// U statistic of the candidate group (number of pairs with cand > base, ties counting 1/2).
    pub u: f64,
    /// Two-sided p-value.
    pub p: f64,
    /// Whether the exact permutation distribution was used.
    pub exact: bool,
}

/// Exact distributions keyed by group sizes and tie pattern.
#[derive(Debug)]
pub struct ExactCache {
    map: HashMap<(usize, usize, Vec<u32>), Vec<u128>>,
    capacity: usize,
}

impl Default for ExactCache {
    fn default() -> Self {
        Self::with_capacity(4096)
    }
}

impl ExactCache {
    /// Cache holding at most `capacity` distributions (cleared when full).
    pub fn with_capacity(capacity: usize) -> Self {
        ExactCache {
            map: HashMap::new(),
            capacity,
        }
    }
}

/// Doubled mid-ranks of the pooled sample and the ordered tie-group sizes.
fn doubled_ranks(base: &[f64], cand: &[f64]) -> (Vec<u64>, Vec<bool>, Vec<u32>) {
    let mut all: Vec<(f64, bool)> = base
        .iter()
        .map(|&v| (v, false))
        .chain(cand.iter().map(|&v| (v, true)))
        .collect();
    all.sort_by(|a, b| a.0.total_cmp(&b.0));
    let n = all.len();
    let mut ranks = vec![0u64; n];
    let mut ties = Vec::new();
    let mut i = 0;
    while i < n {
        let mut j = i + 1;
        while j < n && all[j].0 == all[i].0 {
            j += 1;
        }
        // positions i..j hold ranks i+1..=j; doubled mid-rank = (i+1) + j
        let r2 = (i + 1 + j) as u64;
        for r in ranks.iter_mut().take(j).skip(i) {
            *r = r2;
        }
        ties.push((j - i) as u32);
        i = j;
    }
    let is_cand = all.iter().map(|x| x.1).collect();
    (ranks, is_cand, ties)
}

/// Count subsets of size `k` of `ranks` by their sum: `out[s]` = number of subsets with sum `s`.
fn subset_sum_counts(ranks: &[u64], k: usize) -> Vec<u128> {
    let max_sum: u64 = {
        let mut r = ranks.to_vec();
        r.sort_unstable_by(|a, b| b.cmp(a));
        r.iter().take(k).sum()
    };
    let width = max_sum as usize + 1;
    // dp[j][s] = subsets of size j with sum s over the items seen so far
    let mut dp = vec![0u128; (k + 1) * width];
    dp[0] = 1;
    let mut seen = 0usize;
    let mut reach = 0usize; // largest sum reachable so far
    for &r in ranks {
        seen += 1;
        let r = r as usize;
        let top = k.min(seen);
        let new_reach = (reach + r).min(max_sum as usize);
        for j in (1..=top).rev() {
            let (lo, hi) = dp.split_at_mut(j * width);
            let prev = &lo[(j - 1) * width..j * width];
            let cur = &mut hi[..width];
            for s in (r..=new_reach).rev() {
                let add = prev[s - r];
                if add != 0 {
                    cur[s] = cur[s].wrapping_add(add);
                }
            }
        }
        reach = new_reach;
    }
    dp[k * width..(k + 1) * width].to_vec()
}

/// Two-sided Mann–Whitney U test of `cand` against `base`.
pub fn mann_whitney(base: &[f64], cand: &[f64], cache: &mut ExactCache) -> MwuResult {
    let nb = base.len();
    let nc = cand.len();
    if nb == 0 || nc == 0 {
        return MwuResult {
            u: 0.0,
            p: 1.0,
            exact: true,
        };
    }
    let n = nb + nc;
    let (ranks, is_cand, ties) = doubled_ranks(base, cand);
    let s_obs: u64 = ranks
        .iter()
        .zip(&is_cand)
        .filter(|(_, c)| **c)
        .map(|(r, _)| *r)
        .sum();
    // U = R_cand - nc (nc + 1) / 2, in doubled units: (S - nc (nc + 1)) / 2
    let u = (s_obs as f64 - (nc * (nc + 1)) as f64) / 2.0;
    if ties.len() == 1 {
        return MwuResult {
            u,
            p: 1.0,
            exact: true,
        };
    }
    if use_exact(nb, nc) {
        // Enumerate subsets of the smaller group (the distribution is symmetric in the choice).
        let k = nb.min(nc);
        let key = (nb, nc, ties.clone());
        if !cache.map.contains_key(&key) {
            if cache.map.len() >= cache.capacity {
                cache.map.clear();
            }
            let counts = subset_sum_counts(&ranks, k);
            cache.map.insert(key.clone(), counts);
        }
        let counts = &cache.map[&key];
        // Statistic for the smaller group.
        let s_small = if k == nc {
            s_obs
        } else {
            (n * (n + 1)) as u64 - s_obs
        };
        let e2 = (k * (n + 1)) as i128; // E[S] in doubled units
        let dev = (s_small as i128 - e2).abs();
        let mut extreme: u128 = 0;
        let mut total: u128 = 0;
        for (s, &c) in counts.iter().enumerate() {
            if c == 0 {
                continue;
            }
            total += c;
            if (s as i128 - e2).abs() >= dev {
                extreme += c;
            }
        }
        let p = if total == 0 {
            1.0
        } else {
            (extreme as f64 / total as f64).min(1.0)
        };
        return MwuResult { u, p, exact: true };
    }
    // Normal approximation with tie correction and continuity correction.
    let (nbf, ncf, nf) = (nb as f64, nc as f64, n as f64);
    let tie_term: f64 = ties
        .iter()
        .map(|&t| {
            let t = f64::from(t);
            t * t * t - t
        })
        .sum();
    let var = nbf * ncf / 12.0 * ((nf + 1.0) - tie_term / (nf * (nf - 1.0)));
    if var <= 0.0 {
        return MwuResult {
            u,
            p: 1.0,
            exact: false,
        };
    }
    let mu = nbf * ncf / 2.0;
    let z = ((u - mu).abs() - 0.5).max(0.0) / var.sqrt();
    let p = super::erfc(z / std::f64::consts::SQRT_2).min(1.0);
    MwuResult { u, p, exact: false }
}

/// Smallest two-sided p-value attainable with `n_base` vs `n_cand` runs and no ties.
pub fn min_attainable_p(n_base: usize, n_cand: usize) -> f64 {
    let k = n_base.min(n_cand) as u32;
    let n = (n_base + n_cand) as u32;
    // 2 / C(n, k), computed in floating point
    let mut c = 1.0f64;
    for i in 0..k {
        c = c * f64::from(n - i) / f64::from(i + 1);
    }
    (2.0 / c).min(1.0)
}
