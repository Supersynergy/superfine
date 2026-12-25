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
}
