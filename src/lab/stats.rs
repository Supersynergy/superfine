//! Distribution-free median intervals. Independent observations are assumed;
//! the interval is not a remedy for drift or for correlated external services.
use serde::{Deserialize, Serialize};

#[derive(Debug, Serialize, Deserialize)]
pub struct Distribution {
    pub count: usize,
    pub median: f64,
    pub p90: f64,
    pub p95: f64,
    pub p99: f64,
    pub median_ci: Option<[f64; 2]>,
    pub sparse_tail: bool,
}

pub fn median(sorted: &[f64]) -> f64 {
    let n = sorted.len();
    sorted[(n - 1) / 2] * 0.5 + sorted[n / 2] * 0.5
}

pub fn percentile(sorted: &[f64], p: usize) -> f64 {
    sorted[(p * sorted.len()).div_ceil(100) - 1]
}

// P(Bin(n, 1/2) < k) <= alpha/2. Limits are order statistics k and n+1-k.
// The exact recurrence starts at 2^-n; CLI samples are capped at 1000.
pub fn interval(sorted: &[f64], alpha: f64) -> Option<[f64; 2]> {
    let (i, _) = rank(sorted.len(), alpha)?;
    Some([sorted[i], sorted[sorted.len() - 1 - i]])
}

/// Error that `interval` really spends for n samples. The count is discrete,
/// so part of alpha usually stays unused.
pub fn spent(n: usize, alpha: f64) -> Option<f64> {
    rank(n, alpha).map(|(_, error)| error)
}

/// Index of the lower limit and twice the binomial tail below it.
fn rank(n: usize, alpha: f64) -> Option<(usize, f64)> {
    if !(1..=1000).contains(&n) {
        return None;
    }
    let mut mass = 0.5f64.powi(n as i32);
    let mut tail = 0.;
    let mut bound = None;
    for i in 0..n.div_ceil(2) {
        tail += mass;
        if tail > alpha * 0.5 {
            break;
        }
        bound = Some((i, 2. * tail));
        mass *= (n - i) as f64 / (i + 1) as f64;
    }
    bound
}

pub fn describe(mut data: Vec<f64>, alpha: f64) -> Distribution {
    data.sort_unstable_by(f64::total_cmp);
    Distribution {
        count: data.len(),
        median: median(&data),
        p90: percentile(&data, 90),
        p95: percentile(&data, 95),
        p99: percentile(&data, 99),
        median_ci: interval(&data, alpha),
        sparse_tail: data.len() < 100,
    }
}

pub fn verdict(bounds: Option<[f64; 2]>, noise: f64) -> &'static str {
    match bounds {
        Some([_, hi]) if hi < -noise => "faster",
        Some([lo, _]) if lo > noise => "slower",
        Some([lo, hi]) if lo >= -noise && hi <= noise => "within_noise",
        _ => "inconclusive",
    }
}

/// Exact log(C(n, k) * 2^-n) using a direct factorial sum (exact for n <= 1001).
fn log_binom_fair(n: usize, k: usize) -> f64 {
    let ln_fact = |m: usize| (1..=m).map(|i| (i as f64).ln()).sum::<f64>();
    ln_fact(n) - ln_fact(k) - ln_fact(n - k) - (n as f64) * std::f64::consts::LN_2
}

fn log_sum_exp(values: impl Iterator<Item = f64>) -> f64 {
    let vals: Vec<f64> = values.collect();
    let max = vals.iter().copied().fold(f64::NEG_INFINITY, f64::max);
    if !max.is_finite() {
        return f64::NEG_INFINITY;
    }
    max + vals.iter().map(|v| (v - max).exp()).sum::<f64>().ln()
}

/// Exact mixture-binomial e-value for H0: p <= 1/2 against H1: p ~ Uniform(1/2, 1):
/// E_n(s) = 2 * P(Bin(n + 1, 1/2) <= s) / ((n + 1) * P(Bin(n, 1/2) == s)).
/// Valid under arbitrary optional stopping by Ville's inequality.
pub fn sequential_e_value(n: usize, s: usize) -> f64 {
    if n == 0 || s > n {
        return 1.0;
    }
    let log_pmf = log_binom_fair(n, s);
    let log_cdf = log_sum_exp((0..=s).map(|k| log_binom_fair(n + 1, k)));
    let log_e = std::f64::consts::LN_2 + log_cdf - ((n + 1) as f64).ln() - log_pmf;
    log_e.exp()
}

/// Anytime-valid two-sided sequential test for paired relative changes (%).
/// Splits alpha equally across faster (< -noise) and slower (> +noise) e-processes.
/// Ties inside [-noise, +noise] count as 0 (conservative).
pub fn sequential_verdict(pct_deltas: &[f64], noise: f64, alpha: f64) -> (&'static str, f64) {
    let n = pct_deltas.len();
    let s_fast = pct_deltas.iter().filter(|&&d| d < -noise).count();
    let s_slow = pct_deltas.iter().filter(|&&d| d > noise).count();
    let e_fast = sequential_e_value(n, s_fast);
    let e_slow = sequential_e_value(n, s_slow);
    let threshold = 2.0 / alpha;
    if e_fast >= threshold {
        ("faster", e_fast)
    } else if e_slow >= threshold {
        ("slower", e_slow)
    } else {
        ("inconclusive", e_fast.max(e_slow))
    }
}

/// Complementary error function (Abramowitz & Stegun 7.1.26, max error < 1.5e-7).
fn erfc_approx(x: f64) -> f64 {
    let z = x.abs();
    let t = 1.0 / (1.0 + 0.327_591_1 * z);
    let poly = t
        * (0.254_829_592
            + t * (-0.284_496_736
                + t * (1.421_413_741 + t * (-1.453_152_027 + t * 1.061_405_429))));
    let r = poly * (-z * z).exp();
    if x >= 0.0 {
        r
    } else {
        2.0 - r
    }
}

/// Two-sided Wilcoxon signed-rank p-value for paired differences.
/// Exact DP for n <= 20 without ties; tie-corrected normal approximation otherwise.
pub fn wilcoxon_signed_rank_p(diffs: &[f64]) -> f64 {
    let mut pairs: Vec<(f64, bool)> = diffs
        .iter()
        .filter(|d| d.is_finite() && d.abs() > 1e-12)
        .map(|&d| (d.abs(), d > 0.0))
        .collect();
    let n = pairs.len();
    if n == 0 {
        return 1.0;
    }
    pairs.sort_by(|a, b| a.0.total_cmp(&b.0));
    let mut w_pos = 0.0;
    let mut tie_sum = 0.0;
    let mut has_ties = false;
    let mut i = 0;
    while i < n {
        let mut j = i + 1;
        while j < n && (pairs[j].0 - pairs[i].0).abs() <= 1e-12 {
            j += 1;
        }
        let m = j - i;
        if m > 1 {
            has_ties = true;
            tie_sum += (m * m * m - m) as f64;
        }
        let avg_rank = (i + 1 + j) as f64 * 0.5;
        for &(_, pos) in &pairs[i..j] {
            if pos {
                w_pos += avg_rank;
            }
        }
        i = j;
    }
    let total = (n * (n + 1)) as f64 * 0.5;
    let w_min = w_pos.min(total - w_pos);
    if !has_ties && n <= 20 {
        let max_sum = n * (n + 1) / 2;
        let target = w_min.round() as usize;
        let mut dp = vec![0u64; max_sum + 1];
        dp[0] = 1;
        for r in 1..=n {
            for s in (r..=max_sum).rev() {
                dp[s] += dp[s - r];
            }
        }
        let tail: u64 = dp[..=target].iter().sum();
        let p = 2.0 * tail as f64 / (1u64 << n) as f64;
        return p.min(1.0);
    }
    let mean = total * 0.5;
    let var = (n * (n + 1) * (2 * n + 1)) as f64 / 24.0 - tie_sum / 48.0;
    if var <= 0.0 {
        return 1.0;
    }
    let z = ((w_pos - mean).abs() - 0.5).max(0.0) / var.sqrt();
    erfc_approx(z / std::f64::consts::SQRT_2).min(1.0)
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn exact_intervals_and_nearest_rank() {
        let v = (1..=100).map(f64::from).collect::<Vec<_>>();
        let d = describe(v.clone(), 0.05);
        assert_eq!((d.median, d.p90, d.p95, d.p99), (50.5, 90., 95., 99.));
        assert_eq!(d.median_ci, Some([40., 61.]));
        assert!(!d.sparse_tail);
        assert_eq!(interval(&v[..5], 0.05), None);
        assert_eq!(interval(&v[..6], 0.05), Some([1., 6.]));
        assert_eq!(interval(&v[..6], 0.01), None);
        assert_eq!(interval(&[4.; 1000], 0.05), Some([4., 4.]));
        // Six samples: the interval is min..max and spends 2 * 2^-6 of the 5%.
        assert_eq!(spent(6, 0.05), Some(0.03125));
        assert_eq!(spent(5, 0.05), None);
    }
    #[test]
    fn do_not_turn_uncertainty_into_a_win() {
        assert_eq!(verdict(Some([-4., 2.]), 1.), "inconclusive");
        assert_eq!(verdict(None, 1.), "inconclusive");
        assert_eq!(verdict(Some([-4., -2.]), 1.), "faster");
        assert_eq!(verdict(Some([0.1, 0.5]), 1.), "within_noise");
        assert_eq!(verdict(Some([1.1, 2.1]), 1.), "slower");
    }
    #[test]
    fn sequential_e_value_is_exact_martingale_and_controls_null_peeking() {
        assert!((sequential_e_value(0, 0) - 1.0).abs() < 1e-12);
        assert!((sequential_e_value(1, 1) - 1.5).abs() < 1e-12);
        assert!((sequential_e_value(1, 0) - 0.5).abs() < 1e-12);
        assert!(sequential_e_value(7, 7) < 40.0);
        assert!(sequential_e_value(8, 8) >= 40.0);
        // E_{p=0.5}[E_n(S)] = 1 exactly for every n.
        for n in 1..=16 {
            let exp: f64 = (0..=n)
                .map(|s| log_binom_fair(n, s).exp() * sequential_e_value(n, s))
                .sum();
            assert!((exp - 1.0).abs() < 1e-10, "n={}: exp={}", n, exp);
            // Under p = 0.4 < 0.5, it is a strict supermartingale.
            let sub: f64 = (0..=n)
                .map(|s| {
                    let choose = (log_binom_fair(n, s) + (n as f64) * std::f64::consts::LN_2).exp();
                    choose
                        * 0.4f64.powi(s as i32)
                        * 0.6f64.powi((n - s) as i32)
                        * sequential_e_value(n, s)
                })
                .sum();
            assert!(sub <= 1.0 + 1e-10, "n={}: sub={}", n, sub);
        }
        // Arbitrary continuous peeking at every round over 4000 null series (alpha = 0.05).
        let mut state: u64 = 0x9e37_79b9_7f4a_7c15;
        let mut next = || {
            state ^= state << 13;
            state ^= state >> 7;
            state ^= state << 17;
            (state & 1) == 1
        };
        let mut false_hits = 0;
        let trials = 4000;
        for _ in 0..trials {
            let mut s = 0usize;
            for n in 1..=40 {
                if next() {
                    s += 1;
                }
                if sequential_e_value(n, s) >= 40.0 || sequential_e_value(n, n - s) >= 40.0 {
                    false_hits += 1;
                    break;
                }
            }
        }
        assert!(
            (false_hits as f64 / trials as f64) <= 0.05,
            "FWER violated: {}/{}",
            false_hits,
            trials
        );
        // Alternative: 8/8 clear wins stop at round 8.
        let (v, e) = sequential_verdict(&[-10.0; 8], 1.0, 0.05);
        assert_eq!(v, "faster");
        assert!(e >= 40.0);
    }
    #[test]
    fn wilcoxon_handles_exact_ties_and_large_n() {
        assert_eq!(wilcoxon_signed_rank_p(&[]), 1.0);
        // n=6 all positive: exact two-sided p = 2 / 2^6 = 0.03125
        assert!((wilcoxon_signed_rank_p(&[1.0, 2.0, 3.0, 4.0, 5.0, 6.0]) - 0.03125).abs() < 1e-12);
        // Tied identical positive values (with normal approximation)
        let tied = vec![1.0; 10];
        assert!(wilcoxon_signed_rank_p(&tied) < 0.01);
        // Symmetric around 0
        assert!(wilcoxon_signed_rank_p(&[-2.0, -1.0, 1.0, 2.0]) > 0.5);
    }
}
