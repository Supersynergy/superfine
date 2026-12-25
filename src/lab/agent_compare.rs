//! Paired comparison of an agent-tune pick with the current baseline. Tasks are
//! the independent unit; repeated runs of a task are averaged before this step.
use super::stats::{describe, verdict, wilcoxon_signed_rank_p};
use serde::Serialize;
use std::fmt::Write;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) enum QualityTest {
    Sign,
    Wilcoxon,
}

impl QualityTest {
    pub fn parse(raw: &str) -> Result<Self, anyhow::Error> {
        match raw {
            "sign" => Ok(Self::Sign),
            "wilcoxon" => Ok(Self::Wilcoxon),
            _ => anyhow::bail!("invalid --test '{raw}'; expected sign|wilcoxon"),
        }
    }

    pub fn as_str(self) -> &'static str {
        match self {
            Self::Sign => "sign",
            Self::Wilcoxon => "wilcoxon",
        }
    }
}

#[derive(Debug, Clone, Copy)]
pub(super) struct CompareOpts {
    pub noise: f64,
    pub family_alpha: f64,
    pub test: QualityTest,
    pub max_pass_drop: f64,
}

/// A figure the agent reports about itself. A run that broke cannot report one;
/// that is excused, because it already counts as a failure. Anything else missing
/// makes the metric unknown for the whole configuration.
#[derive(Debug, Clone, Copy, PartialEq)]
pub(super) enum Figure {
    Known(f64),
    Excused,
    Unknown,
}

/// None if the metric is unknown or was never reported.
pub(super) fn known(figures: impl Iterator<Item = Figure>) -> Option<Vec<f64>> {
    let mut out = Vec::new();
    for f in figures {
        match f {
            Figure::Known(v) => out.push(v),
            Figure::Excused => {}
            Figure::Unknown => return None,
        }
    }
    (!out.is_empty()).then_some(out)
}

/// Per-task means of one configuration, in the same task order for both sides.
#[derive(Debug, Clone, Copy)]
pub(super) struct Point {
    pub pass: f64,
    pub score: Option<f64>,
    pub cost: Figure,
    pub tokens: Figure,
    pub ms: f64,
}

#[derive(Debug, Serialize)]
pub(super) struct Quality {
    measure: &'static str,
    test: &'static str,
    baseline: f64,
    candidate: f64,
    better_tasks: usize,
    worse_tasks: usize,
    p_value: f64,
    pub verdict: &'static str,
}

#[derive(Debug, Serialize)]
pub(super) struct Change {
    pub metric: &'static str,
    median_pct: Option<f64>,
    ci_pct: Option<[f64; 2]>,
    pub verdict: &'static str,
}

#[derive(Debug, Serialize)]
pub(super) struct Comparison {
    baseline: String,
    candidate: String,
    tasks: usize,
    family_alpha: f64,
    alpha_per_test: f64,
    noise_pct: f64,
    quality: Quality,
    changes: Vec<Change>,
    pub verdict: &'static str,
}

#[derive(Debug, Serialize)]
pub(super) struct Amortization {
    pub tuning_cost_usd: f64,
    pub saving_per_task_usd: f64,
    pub break_even_tasks: Option<u64>,
}

fn mean(values: impl Iterator<Item = f64>) -> f64 {
    let (sum, n) = values.fold((0., 0usize), |(s, n), v| (s + v, n + 1));
    sum / n as f64
}

/// Two-sided exact sign test. Ties carry no direction and are left out. With one
/// run per task and pass/fail verdicts this is McNemar's exact test.
fn sign_test(better: usize, worse: usize) -> f64 {
    let n = better + worse;
    let mut mass = 0.5f64.powi(n as i32);
    let mut tail = 0.;
    for i in 0..=better.min(worse) {
        tail += mass;
        mass *= (n - i) as f64 / (i + 1) as f64;
    }
    (2. * tail).min(1.)
}

// None: a zero baseline has no percentage change unless both sides are zero.
fn pct(base: f64, candidate: f64) -> Option<f64> {
    if base > 0. {
        Some(100. * (candidate / base - 1.))
    } else {
        (candidate == 0.).then_some(0.)
    }
}

fn change(metric: &'static str, pct: Option<Vec<f64>>, alpha: f64, noise: f64) -> Change {
    let d = pct.map(|v| describe(v, alpha));
    let ci_pct = d.as_ref().and_then(|d| d.median_ci);
    Change {
        metric,
        median_pct: d.map(|d| d.median),
        ci_pct,
        // 0.99 / 1.00 is a hair more than 1% in floating point.
        verdict: match verdict(ci_pct, noise + 1e-9) {
            "faster" => "lower",
            "slower" => "higher",
            "inconclusive" => "unclear",
            other => other,
        },
    }
}

#[cfg(test)]
pub(super) fn compare(
    (baseline, base): (&str, &[Point]),
    (candidate, cand): (&str, &[Point]),
    objective: &str,
    noise: f64,
    family_alpha: f64,
) -> Comparison {
    compare_with(
        (baseline, base),
        (candidate, cand),
        objective,
        CompareOpts {
            noise,
            family_alpha,
            test: QualityTest::Sign,
            max_pass_drop: 0.0,
        },
    )
}

pub(super) fn compare_with(
    (baseline, base): (&str, &[Point]),
    (candidate, cand): (&str, &[Point]),
    objective: &str,
    opts: CompareOpts,
) -> Comparison {
    let CompareOpts {
        noise,
        family_alpha,
        test,
        max_pass_drop,
    } = opts;
    let pairs = || base.iter().zip(cand);
    let reported = |f: fn(&Point) -> Figure| {
        known(base.iter().map(f)).is_some() && known(cand.iter().map(f)).is_some()
    };
    // Outer None: no percentage exists. Inner None: the task has no figure to compare.
    let relative = |f: fn(&Point) -> Figure| -> Option<Vec<Option<f64>>> {
        pairs()
            .map(|(b, c)| match (f(b), f(c)) {
                (Figure::Known(b), Figure::Known(c)) => pct(b, c).map(Some),
                _ => Some(None),
            })
            .collect()
    };
    let mut series = Vec::new();
    if reported(|p| p.cost) {
        series.push(("cost", relative(|p| p.cost)));
    }
    if reported(|p| p.tokens) {
        series.push(("tokens", relative(|p| p.tokens)));
    }
    series.push(("latency", relative(|p| Figure::Known(p.ms))));
    if objective == "balanced" {
        let all: Option<Vec<&Vec<Option<f64>>>> = series.iter().map(|(_, v)| v.as_ref()).collect();
        let averaged = all.map(|all| {
            (0..base.len())
                .map(|i| Some(mean(all.iter().filter_map(|v| v[i]))))
                .collect()
        });
        series.push(("balanced", averaged));
    }
    // Every verdict shown shares one error budget, quality included.
    let alpha = family_alpha / (series.len() + 1) as f64;
    let changes: Vec<Change> = series
        .into_iter()
        .map(|(metric, v)| {
            let v: Option<Vec<f64>> = v.map(|v| v.into_iter().flatten().collect());
            change(metric, v.filter(|v| !v.is_empty()), alpha, noise)
        })
        .collect();

    let scored = pairs().all(|(b, c)| b.score.is_some() && c.score.is_some());
    let value = |p: &Point| p.score.filter(|_| scored).unwrap_or(p.pass);
    let better = pairs().filter(|(b, c)| value(c) > value(b) + 1e-12).count();
    let worse = pairs().filter(|(b, c)| value(c) < value(b) - 1e-12).count();
    let p_value = match test {
        QualityTest::Sign => sign_test(better, worse),
        QualityTest::Wilcoxon => {
            let diffs: Vec<f64> = pairs().map(|(b, c)| value(c) - value(b)).collect();
            wilcoxon_signed_rank_p(&diffs)
        }
    };
    let quality = Quality {
        measure: if scored { "score" } else { "pass_rate" },
        test: test.as_str(),
        baseline: mean(base.iter().map(value)),
        candidate: mean(cand.iter().map(value)),
        better_tasks: better,
        worse_tasks: worse,
        p_value,
        verdict: match () {
            _ if better + worse == 0 => "tied",
            _ if p_value > alpha => "unclear",
            _ if better > worse
                || (matches!(test, QualityTest::Wilcoxon)
                    && mean(cand.iter().map(value)) > mean(base.iter().map(value))) =>
            {
                "better"
            }
            _ => "worse",
        },
    };

    // A lower observed quality blocks the switch unless within the explicit
    // non-inferiority margin (--max-pass-drop, default 0).
    let pass_dropped = mean(cand.iter().map(|p| p.pass))
        < mean(base.iter().map(|p| p.pass)) - max_pass_drop - 1e-12;
    let quality_dropped =
        pass_dropped || quality.candidate < quality.baseline - max_pass_drop - 1e-12;
    let goal = changes
        .iter()
        .find(|c| c.metric == objective)
        .map_or("", |c| c.verdict);
    let gain = quality.verdict == "better" || goal == "lower";
    let verdict = match (gain, quality_dropped || goal == "higher") {
        (true, false) => "improved",
        (true, true) => "trade_off",
        _ if quality.verdict == "worse" || goal == "higher" => "worse",
        _ => "unclear",
    };
    Comparison {
        baseline: baseline.into(),
        candidate: candidate.into(),
        tasks: base.len(),
        family_alpha,
        alpha_per_test: alpha,
        noise_pct: noise,
        quality,
        changes,
        verdict,
    }
}

impl Comparison {
    pub(super) fn amortize(
        &self,
        tuning_cost_usd: f64,
        base: &[Point],
        cand: &[Point],
    ) -> Option<Amortization> {
        let paired: Vec<(f64, f64)> = base
            .iter()
            .zip(cand)
            .filter_map(|(b, c)| match (b.cost, c.cost) {
                (Figure::Known(b), Figure::Known(c)) => Some((b, c)),
                _ => None,
            })
            .collect();
        if known(base.iter().chain(cand).map(|p| p.cost)).is_none() || paired.is_empty() {
            return None;
        }
        let saving = mean(paired.iter().map(|(b, _)| *b)) - mean(paired.iter().map(|(_, c)| *c));
        let supported = self
            .changes
            .iter()
            .any(|c| c.metric == "cost" && c.verdict == "lower");
        Some(Amortization {
            tuning_cost_usd,
            saving_per_task_usd: saving,
            break_even_tasks: (supported && saving > 0.)
                // The slack keeps 5.00 / 0.10 at 50 tasks despite binary fractions.
                .then(|| (tuning_cost_usd / saving - 1e-6).ceil() as u64),
        })
    }

    pub(super) fn describe(&self) -> Result<String, std::fmt::Error> {
        let q = &self.quality;
        let mut s = format!(
            "\n{} vs baseline {}  ·  {} holdout tasks  ·  {:.2}% error budget\n",
            self.candidate,
            self.baseline,
            self.tasks,
            100. * self.family_alpha
        );
        writeln!(
            s,
            "  {:<9} {:.3} -> {:.3}  ·  {} tasks better, {} worse  ·  p={:.3}  ·  {}",
            q.measure, q.baseline, q.candidate, q.better_tasks, q.worse_tasks, q.p_value, q.verdict
        )?;
        for c in &self.changes {
            let median = c
                .median_pct
                .map_or_else(|| "n/a".into(), |v| format!("{v:+.1}%"));
            let band = c.ci_pct.map_or_else(
                || "interval unavailable".into(),
                |[l, h]| format!("CI {l:+.1}..{h:+.1}%"),
            );
            writeln!(s, "  {:<9} {median}  ·  {band}  ·  {}", c.metric, c.verdict)?;
        }
        writeln!(s, "verdict: {}", self.verdict)?;
        // Smallest n with 2 * 0.5^n <= alpha: below it no sign-test result can be conclusive.
        let needed = (2. / self.alpha_per_test).log2().ceil() as usize;
        if self.quality.test == "sign" && self.tasks < needed {
            writeln!(
                s,
                "{} holdout tasks cannot support a verdict; use at least {needed}. Repeats do not replace tasks.",
                self.tasks
            )?;
        }
        Ok(s)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn point(pass: f64, cost: f64) -> Point {
        Point {
            pass,
            score: None,
            cost: Figure::Known(cost),
            tokens: Figure::Known(1000. * cost),
            ms: 100. * cost,
        }
    }

    fn run(base: &[Point], cand: &[Point], objective: &str) -> Comparison {
        compare(("old", base), ("new", cand), objective, 1., 0.05)
    }

    #[test]
    fn sign_test_matches_exact_binomial_values() {
        assert_eq!(sign_test(0, 0), 1.);
        assert_eq!(sign_test(6, 0), 0.03125);
        assert_eq!(sign_test(0, 6), 0.03125);
        assert_eq!(sign_test(3, 3), 1.);
        // 2 * (1 + 10) / 1024
        assert!((sign_test(1, 9) - 0.021484375).abs() < 1e-12);
        assert!(sign_test(500, 500) <= 1. && sign_test(1000, 0) >= 0.);
    }

    #[test]
    fn a_consistent_saving_improves_and_noise_stays_unclear() {
        let base = [point(1., 2.); 10];
        let c = run(&base, &[point(1., 1.); 10], "cost");
        assert_eq!((c.verdict, c.quality.verdict), ("improved", "tied"));
        let mixed: Vec<Point> = (0..10)
            .map(|i| point(1., if i % 2 == 0 { 1.9 } else { 2.08 }))
            .collect();
        assert_eq!(run(&base, &mixed, "cost").verdict, "unclear");
        assert_eq!(
            run(&base, &[point(1., 1.99); 10], "cost").verdict,
            "unclear"
        );
        assert_eq!(run(&base, &[point(1., 3.); 10], "cost").verdict, "worse");
    }

    #[test]
    fn too_few_tasks_never_improve() {
        let c = run(&[point(1., 2.); 5], &[point(1., 1.); 5], "balanced");
        assert_eq!(c.verdict, "unclear");
        assert!(c.describe().unwrap().contains("use at least 8"));
        let c = run(&[point(1., 2.); 8], &[point(1., 1.); 8], "balanced");
        assert_eq!(c.verdict, "improved");
        assert!(!c.describe().unwrap().contains("cannot support"));
    }

    #[test]
    fn a_saving_does_not_buy_a_lower_pass_rate() {
        let mut cand = [point(1., 1.); 10];
        cand[0].pass = 0.;
        assert_eq!(
            run(&[point(1., 2.); 10], &cand, "cost").verdict,
            "trade_off"
        );
    }

    #[test]
    fn quality_gain_counts_even_without_a_resource_goal() {
        let c = run(&[point(0., 1.); 10], &[point(1., 1.); 10], "quality");
        assert_eq!((c.verdict, c.quality.verdict), ("improved", "better"));
        let mut few = [point(0., 1.); 10];
        few[0].pass = 1.;
        assert_eq!(
            run(&[point(0., 1.); 10], &few, "quality").verdict,
            "unclear"
        );
    }

    #[test]
    fn zero_and_unknown_costs_are_not_a_saving() {
        let free = [point(1., 0.); 10];
        let c = run(&free, &free, "cost");
        assert_eq!(c.changes[0].verdict, "within_noise");
        // From free to paid has no percentage, so nothing can be concluded.
        let c = run(&free, &[point(1., 1.); 10], "cost");
        assert_eq!((c.changes[0].median_pct, c.verdict), (None, "unclear"));
        let mut unknown = [point(1., 1.); 10];
        unknown[3].cost = Figure::Unknown;
        let base = [point(1., 2.); 10];
        let c = run(&base, &unknown, "balanced");
        assert!(c.changes.iter().all(|c| c.metric != "cost"));
        assert!(c.amortize(5., &base, &unknown).is_none());
    }

    #[test]
    fn a_broken_run_costs_quality_but_does_not_hide_the_metric() {
        let base = [point(1., 2.); 12];
        let mut cand = [point(1., 1.); 12];
        cand[4].pass = 0.;
        cand[4].tokens = Figure::Excused;
        let c = run(&base, &cand, "tokens");
        let tokens = c.changes.iter().find(|c| c.metric == "tokens").unwrap();
        assert_eq!((tokens.verdict, c.verdict), ("lower", "trade_off"));
        // Broken in the baseline: that task has no pair, the others still count.
        assert_eq!(run(&cand, &base, "tokens").verdict, "worse");
        let gone = [Point {
            tokens: Figure::Excused,
            ..point(0., 1.)
        }; 12];
        let c = run(&base, &gone, "tokens");
        assert!(c.changes.iter().all(|c| c.metric != "tokens"));
    }

    #[test]
    fn break_even_needs_a_supported_saving() {
        let base = [point(1., 2.); 10];
        let cand = [point(1., 1.5); 10];
        let paid = |b: &[Point], c: &[Point]| {
            run(b, c, "cost")
                .amortize(5.2, b, c)
                .unwrap()
                .break_even_tasks
        };
        assert_eq!(paid(&base, &cand), Some(11));
        assert_eq!(paid(&cand, &base), None);
        assert_eq!(paid(&base[..3], &cand[..3]), None);
    }
}
