//! Multi-variable agent configuration tuner with Pareto dominance and strict
//! disjoint train/holdout gating.
//!
//! Input JSONL rows carry per-task observations across quality (accepted),
//! latency (ms), token usage (total/cache_write/cache_read/output), cost (USD),
//! and tool calls. Repeated runs are averaged per task, so every task weighs the
//! same. An unknown cost stays unknown; other missing or non-finite values fail
//! validation instead of silently distorting rankings.
use super::{
    agent_compare::{
        compare_with, known, Amortization, CompareOpts, Comparison, Figure, Point, QualityTest,
    },
    emit, number, read_input, required_number,
    stats::median,
    text,
};
use anyhow::{bail, ensure, Context, Result};
use clap::ArgMatches;
use serde::{Deserialize, Serialize};
use serde_json::json;
use std::collections::{BTreeMap, BTreeSet, HashSet};
use std::fmt::Write;

#[derive(Debug, Clone, PartialEq, Deserialize, Serialize)]
#[serde(untagged)]
pub(super) enum RunId {
    Number(u64),
    Name(String),
}

#[derive(Debug, Clone, Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
pub(super) struct Observation {
    pub config: String,
    pub task_id: String,
    #[serde(default)]
    pub split: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub run: Option<RunId>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub model: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub prompt_hash: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub task_hash: Option<String>,
    pub accepted: bool,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub score: Option<f64>,
    pub ms: f64,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub total_tokens: Option<u64>,
    #[serde(default)]
    pub cache_write: u64,
    #[serde(default)]
    pub cache_read: u64,
    #[serde(default)]
    pub output_tokens: u64,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub cost_usd: Option<f64>,
    #[serde(default)]
    pub tool_calls: u64,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub requests: Option<u64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub rss_bytes: Option<u64>,
}

#[derive(Debug, Clone, Serialize)]
pub(super) struct ConfigSummary {
    pub config: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    model: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    prompt_hash: Option<String>,
    tasks: usize,
    runs: usize,
    accepted: usize,
    flaky_tasks: usize,
    pub pass_rate: f64,
    #[serde(skip_serializing_if = "Option::is_none")]
    pass_k: Option<usize>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pass_at_k: Option<f64>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pass_pow_k: Option<f64>,
    #[serde(skip_serializing_if = "Option::is_none")]
    mean_score: Option<f64>,
    p50_ms: f64,
    p95_ms: f64,
    #[serde(skip_serializing_if = "Option::is_none")]
    total_tokens: Option<u64>,
    #[serde(skip_serializing_if = "Option::is_none")]
    mean_tokens: Option<f64>,
    cache_write: u64,
    cache_read: u64,
    output_tokens: u64,
    #[serde(skip_serializing_if = "Option::is_none")]
    total_cost_usd: Option<f64>,
    #[serde(skip_serializing_if = "Option::is_none")]
    mean_cost_usd: Option<f64>,
    tool_calls: u64,
    mean_tool_calls: f64,
    #[serde(skip_serializing_if = "Option::is_none")]
    requests: Option<u64>,
    #[serde(skip_serializing_if = "Option::is_none")]
    peak_rss_bytes: Option<u64>,
    pub eligible: bool,
    pareto_optimal: bool,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub score: Option<f64>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) enum Objective {
    Balanced,
    Cost,
    Tokens,
    Latency,
    Quality,
}

impl Objective {
    pub fn parse(raw: &str) -> Result<Self> {
        match raw {
            "balanced" => Ok(Self::Balanced),
            "cost" => Ok(Self::Cost),
            "tokens" => Ok(Self::Tokens),
            "latency" => Ok(Self::Latency),
            "quality" => Ok(Self::Quality),
            _ => {
                bail!("invalid --objective '{raw}'; expected balanced|cost|tokens|latency|quality")
            }
        }
    }

    pub fn as_str(self) -> &'static str {
        match self {
            Self::Balanced => "balanced",
            Self::Cost => "cost",
            Self::Tokens => "tokens",
            Self::Latency => "latency",
            Self::Quality => "quality",
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub(super) enum ScoreMethod {
    #[default]
    Minmax,
    Rank,
}

impl ScoreMethod {
    pub fn parse(raw: &str) -> Result<Self> {
        match raw {
            "minmax" => Ok(Self::Minmax),
            "rank" => Ok(Self::Rank),
            _ => bail!("invalid --score-method '{raw}'; expected minmax|rank"),
        }
    }
}

/// Unbiased C(c, k) / C(n, k) for pass^k, and 1 - C(n - c, k) / C(n, k) for pass@k.
fn comb_ratio(num: usize, den: usize, k: usize) -> f64 {
    if num < k {
        return 0.0;
    }
    (0..k).fold(1.0, |acc, i| acc * (num - i) as f64 / (den - i) as f64)
}

#[derive(Debug, Clone)]
pub(super) struct Constraints {
    pub min_pass_rate: f64,
    pub min_score: Option<f64>,
    pub max_p50_ms: Option<f64>,
    pub max_p95_ms: Option<f64>,
    pub max_tokens: Option<u64>,
    pub max_cost_usd: Option<f64>,
    pub max_tool_calls: Option<u64>,
}

impl Constraints {
    pub fn from_args(args: &ArgMatches, min_pass_rate: f64) -> Result<Self> {
        Ok(Self {
            min_pass_rate,
            min_score: number(args, "min-score", 1.0)?,
            max_p50_ms: number(args, "max-p50-ms", f64::MAX)?,
            max_p95_ms: number(args, "max-p95-ms", f64::MAX)?,
            max_tokens: opt_u64(args, "max-tokens")?,
            max_cost_usd: number(args, "max-cost-usd", f64::MAX)?,
            max_tool_calls: opt_u64(args, "max-tool-calls")?,
        })
    }

    fn allows(&self, s: &ConfigSummary) -> bool {
        s.pass_rate + 1e-12 >= self.min_pass_rate
            // A missing measurement fails its gate.
            && self
                .min_score
                .is_none_or(|v| s.mean_score.is_some_and(|q| q + 1e-12 >= v))
            && self.max_p50_ms.is_none_or(|v| s.p50_ms <= v)
            && self.max_p95_ms.is_none_or(|v| s.p95_ms <= v)
            && self.max_tokens.is_none_or(|v| s.total_tokens.is_some_and(|t| t <= v))
            && self.max_cost_usd.is_none_or(|v| s.total_cost_usd.is_some_and(|c| c <= v))
            && self.max_tool_calls.is_none_or(|v| s.tool_calls <= v)
    }
}

pub(super) fn validate_obs(o: &Observation) -> Result<()> {
    ensure!(!o.config.trim().is_empty(), "empty config name");
    ensure!(!o.task_id.trim().is_empty(), "empty task_id");
    ensure!(
        matches!(o.split.as_str(), "train" | "holdout"),
        "split must be 'train' or 'holdout', got '{}'",
        o.split
    );
    ensure!(o.ms.is_finite() && o.ms >= 0.0, "invalid ms value");
    ensure!(
        o.cost_usd.is_none_or(|v| v.is_finite() && v >= 0.0),
        "invalid cost_usd value"
    );
    ensure!(
        o.score.is_none_or(|v| (0.0..=1.0).contains(&v)),
        "score must be in 0..=1"
    );
    for (name, value) in [("model", &o.model), ("prompt_hash", &o.prompt_hash)] {
        ensure!(
            value.as_ref().is_none_or(|v| !v.trim().is_empty()),
            "empty {name}"
        );
    }
    Ok(())
}

/// One name must mean one setup, in training and holdout alike.
pub(super) fn check_provenance(observations: &[Observation]) -> Result<()> {
    let mut setups = BTreeMap::new();
    for o in observations {
        let setup = (&o.model, &o.prompt_hash);
        let first = *setups.entry(o.config.as_str()).or_insert(setup);
        ensure!(
            first == setup,
            "config '{}' mixes model or prompt_hash; give each setup its own name",
            o.config
        );
    }
    let mut tasks = BTreeMap::new();
    for o in observations {
        ensure!(
            *tasks.entry(&o.task_id).or_insert(&o.task_hash) == &o.task_hash,
            "task '{}' changed between runs; give the new version its own task_id",
            o.task_id
        );
    }
    let scored = observations.iter().filter(|o| o.score.is_some()).count();
    ensure!(
        scored == 0 || scored == observations.len(),
        "score must be on every row or on none"
    );
    Ok(())
}

#[derive(Debug)]
struct Task<'a> {
    id: &'a str,
    rows: Vec<&'a Observation>,
}

impl Task<'_> {
    fn mean(&self, f: impl Fn(&Observation) -> f64) -> f64 {
        self.rows.iter().map(|r| f(r)).sum::<f64>() / self.rows.len() as f64
    }

    fn mean_known(&self, f: impl Fn(&Observation) -> Option<f64>) -> Option<f64> {
        let known: Option<Vec<f64>> = self.rows.iter().map(|r| f(r)).collect();
        known.map(|v| v.iter().sum::<f64>() / v.len() as f64)
    }

    fn figure(&self, f: impl Fn(&Observation) -> Option<f64>) -> Figure {
        if self.rows.iter().any(|r| r.accepted && f(r).is_none()) {
            return Figure::Unknown;
        }
        let known: Vec<f64> = self.rows.iter().filter_map(|r| f(r)).collect();
        if known.is_empty() {
            return Figure::Excused;
        }
        Figure::Known(known.iter().sum::<f64>() / known.len() as f64)
    }

    fn median_ms(&self) -> f64 {
        let mut times: Vec<f64> = self.rows.iter().map(|r| r.ms).collect();
        times.sort_by(f64::total_cmp);
        median(&times)
    }

    fn passed(&self) -> usize {
        self.rows.iter().filter(|r| r.accepted).count()
    }

    fn point(&self) -> Point {
        Point {
            pass: self.passed() as f64 / self.rows.len() as f64,
            score: self.mean_known(|r| r.score),
            cost: self.figure(|r| r.cost_usd),
            tokens: self.figure(|r| r.total_tokens.map(|v| v as f64)),
            ms: self.median_ms(),
        }
    }
}

// Tasks keep their order of appearance, so sums of single runs do not change.
fn by_task<'a>(rows: &[&'a Observation]) -> Vec<Task<'a>> {
    let mut index = BTreeMap::new();
    let mut tasks: Vec<Task> = Vec::new();
    for &row in rows {
        let i = *index.entry(row.task_id.as_str()).or_insert(tasks.len());
        if i == tasks.len() {
            tasks.push(Task {
                id: &row.task_id,
                rows: Vec::new(),
            });
        }
        tasks[i].rows.push(row);
    }
    tasks
}

/// Nearest-rank percentile over all runs, each task weighing the same.
fn tail_ms(tasks: &[Task], p: usize) -> f64 {
    let mut runs: Vec<(f64, f64)> = tasks
        .iter()
        .flat_map(|t| t.rows.iter().map(move |r| (r.ms, 1. / t.rows.len() as f64)))
        .collect();
    runs.sort_by(|a, b| a.0.total_cmp(&b.0));
    let target = (p * tasks.len()) as f64 / 100. - 1e-9;
    let mut weight = 0.;
    for (ms, w) in &runs {
        weight += w;
        if weight >= target {
            return *ms;
        }
    }
    runs[runs.len() - 1].0
}

fn summarize(
    config: &str,
    rows: &[&Observation],
    constraints: &Constraints,
    objective: Objective,
) -> Result<ConfigSummary> {
    ensure!(!rows.is_empty(), "empty group for {config}");
    let by_task = by_task(rows);
    let tasks = by_task.len();
    let points: Vec<Point> = by_task.iter().map(Task::point).collect();
    let mut times: Vec<f64> = points.iter().map(|p| p.ms).collect();
    times.sort_by(f64::total_cmp);
    // Totals describe one pass over the split, however often a task was repeated.
    let pass_sum = |f: fn(&Observation) -> f64| by_task.iter().map(|t| t.mean(f)).sum::<f64>();
    let known_sum = |f: fn(&Point) -> Option<f64>| -> Option<f64> {
        let known: Option<Vec<f64>> = points.iter().map(f).collect();
        known.map(|v| v.iter().sum())
    };
    // Tasks without a figure broke; they are charged the average of the others.
    let figure_sum = |f: fn(&Point) -> Figure| {
        known(points.iter().map(f)).map(|v| match v.iter().sum::<f64>() {
            sum if v.len() == tasks => sum,
            sum => sum / v.len() as f64 * tasks as f64,
        })
    };
    let tokens = figure_sum(|p| p.tokens);
    let tool_calls = pass_sum(|r| r.tool_calls as f64);
    let total_cost_usd = figure_sum(|p| p.cost);
    let requests = rows
        .iter()
        .all(|r| r.requests.is_some())
        .then(|| pass_sum(|r| r.requests.unwrap_or(0) as f64).round() as u64);

    let min_repeats = by_task.iter().map(|t| t.rows.len()).min().unwrap_or(0);
    let pass_k = (min_repeats >= 2).then_some(min_repeats);
    let pass_pow_k = pass_k.map(|k| {
        by_task
            .iter()
            .map(|t| comb_ratio(t.passed(), t.rows.len(), k))
            .sum::<f64>()
            / tasks as f64
    });
    let pass_at_k = pass_k.map(|k| {
        by_task
            .iter()
            .map(|t| 1.0 - comb_ratio(t.rows.len() - t.passed(), t.rows.len(), k))
            .sum::<f64>()
            / tasks as f64
    });

    let mut summary = ConfigSummary {
        config: config.to_string(),
        model: rows[0].model.clone(),
        prompt_hash: rows[0].prompt_hash.clone(),
        tasks,
        runs: rows.len(),
        accepted: rows.iter().filter(|r| r.accepted).count(),
        flaky_tasks: by_task
            .iter()
            .filter(|t| (1..t.rows.len()).contains(&t.passed()))
            .count(),
        pass_rate: points.iter().map(|p| p.pass).sum::<f64>() / tasks as f64,
        pass_k,
        pass_at_k,
        pass_pow_k,
        mean_score: known_sum(|p| p.score).map(|v| v / tasks as f64),
        p50_ms: median(&times),
        p95_ms: tail_ms(&by_task, 95),
        total_tokens: tokens.map(|v| v.round() as u64),
        mean_tokens: tokens.map(|v| v / tasks as f64),
        cache_write: pass_sum(|r| r.cache_write as f64).round() as u64,
        cache_read: pass_sum(|r| r.cache_read as f64).round() as u64,
        output_tokens: pass_sum(|r| r.output_tokens as f64).round() as u64,
        total_cost_usd,
        mean_cost_usd: total_cost_usd.map(|v| v / tasks as f64),
        tool_calls: tool_calls.round() as u64,
        mean_tool_calls: tool_calls / tasks as f64,
        requests,
        peak_rss_bytes: rows.iter().filter_map(|r| r.rss_bytes).max(),
        eligible: false,
        pareto_optimal: false,
        score: None,
    };
    let measured = match objective {
        Objective::Cost => summary.mean_cost_usd.is_some(),
        Objective::Tokens => summary.mean_tokens.is_some(),
        _ => true,
    };
    summary.eligible = measured && constraints.allows(&summary);
    Ok(summary)
}

pub(super) fn grouped_with(
    rows: &[&Observation],
    constraints: &Constraints,
    objective: Objective,
    score_method: ScoreMethod,
) -> Result<Vec<ConfigSummary>> {
    let mut by_cfg: BTreeMap<&str, Vec<&Observation>> = BTreeMap::new();
    let mut seen = HashSet::new();
    // Every config must have run the same tasks, not merely as many of them.
    let tasks: BTreeSet<&str> = rows.iter().map(|r| r.task_id.as_str()).collect();
    for &row in rows {
        // Repeats differ in some measurement. Identical rows are a copied line
        // unless `run` tells them apart.
        let identity = match &row.run {
            Some(RunId::Number(n)) => format!("{:?}", (&row.config, &row.task_id, n)),
            Some(RunId::Name(n)) => format!("{:?}", (&row.config, &row.task_id, n)),
            None => format!("{row:?}"),
        };
        ensure!(
            seen.insert(identity),
            "duplicate observation for config='{}' task='{}'; number repeated runs with \"run\"",
            row.config,
            row.task_id
        );
        by_cfg.entry(row.config.as_str()).or_default().push(row);
    }
    let mut out = Vec::with_capacity(by_cfg.len());
    for (cfg, group) in by_cfg {
        let covered: BTreeSet<&str> = group.iter().map(|r| r.task_id.as_str()).collect();
        ensure!(
            covered.len() == tasks.len(),
            "unequal task coverage for {cfg}"
        );
        out.push(summarize(cfg, &group, constraints, objective)?);
    }
    mark_pareto_and_score(&mut out, objective, score_method);
    Ok(out)
}

// Lower is better on every axis. Cost and tokens only count when all rivals
// report them, otherwise "unknown" would beat or lose to a real number.
fn axes(s: &ConfigSummary, with_cost: bool, with_tokens: bool) -> [f64; 5] {
    [
        s.mean_cost_usd.filter(|_| with_cost).unwrap_or(0.),
        s.mean_tokens.filter(|_| with_tokens).unwrap_or(0.),
        s.p50_ms,
        -s.pass_rate,
        -s.mean_score.unwrap_or(0.),
    ]
}

fn dominates(a: [f64; 5], b: [f64; 5]) -> bool {
    a.iter().zip(&b).all(|(a, b)| a <= b) && a.iter().zip(&b).any(|(a, b)| a < b)
}

fn norm(val: f64, lo: f64, hi: f64) -> f64 {
    if (hi - lo).abs() <= 1e-12 {
        0.0
    } else {
        (val - lo) / (hi - lo)
    }
}

fn fractional_ranks(values: &[f64]) -> Vec<f64> {
    let mut order: Vec<usize> = (0..values.len()).collect();
    order.sort_by(|&a, &b| values[a].total_cmp(&values[b]));
    let mut ranks = vec![0.0; values.len()];
    let mut i = 0;
    while i < order.len() {
        let mut j = i + 1;
        while j < order.len() && (values[order[j]] - values[order[i]]).abs() <= 1e-12 {
            j += 1;
        }
        let avg = (i + j - 1) as f64 * 0.5 / (values.len().saturating_sub(1)).max(1) as f64;
        for &idx in &order[i..j] {
            ranks[idx] = avg;
        }
        i = j;
    }
    ranks
}

fn mark_pareto_and_score(
    items: &mut [ConfigSummary],
    objective: Objective,
    score_method: ScoreMethod,
) {
    let eligible_indices: Vec<usize> = items
        .iter()
        .enumerate()
        .filter_map(|(i, s)| s.eligible.then_some(i))
        .collect();
    if eligible_indices.is_empty() {
        for s in items.iter_mut() {
            s.pareto_optimal = false;
            s.score = None;
        }
        return;
    }

    let with_cost = eligible_indices
        .iter()
        .all(|&i| items[i].mean_cost_usd.is_some());
    let with_tokens = eligible_indices
        .iter()
        .all(|&i| items[i].mean_tokens.is_some());
    for &i in &eligible_indices {
        let own = axes(&items[i], with_cost, with_tokens);
        let is_dominated = eligible_indices
            .iter()
            .any(|&j| i != j && dominates(axes(&items[j], with_cost, with_tokens), own));
        items[i].pareto_optimal = !is_dominated;
    }

    let min_max = |f: fn(&ConfigSummary) -> f64| {
        let mut lo = f64::INFINITY;
        let mut hi = f64::NEG_INFINITY;
        for &i in &eligible_indices {
            let v = f(&items[i]);
            lo = lo.min(v);
            hi = hi.max(v);
        }
        (lo, hi)
    };
    let (c_lo, c_hi) = min_max(|s| s.mean_cost_usd.unwrap_or(0.));
    let (t_lo, t_hi) = min_max(|s| s.mean_tokens.unwrap_or(0.));
    let (l_lo, l_hi) = min_max(|s| s.p50_ms);
    let c_ranks = with_cost.then(|| {
        fractional_ranks(
            &eligible_indices
                .iter()
                .map(|&i| items[i].mean_cost_usd.unwrap_or(0.))
                .collect::<Vec<_>>(),
        )
    });
    let t_ranks = with_tokens.then(|| {
        fractional_ranks(
            &eligible_indices
                .iter()
                .map(|&i| items[i].mean_tokens.unwrap_or(0.))
                .collect::<Vec<_>>(),
        )
    });
    let l_ranks = fractional_ranks(
        &eligible_indices
            .iter()
            .map(|&i| items[i].p50_ms)
            .collect::<Vec<_>>(),
    );

    for (pos, &i) in eligible_indices.iter().enumerate() {
        let s = &mut items[i];
        let val = match objective {
            Objective::Balanced => match score_method {
                ScoreMethod::Minmax => {
                    let cost = s.mean_cost_usd.filter(|_| with_cost);
                    let tokens = s.mean_tokens.filter(|_| with_tokens);
                    let known = [
                        cost.map(|v| norm(v, c_lo, c_hi)),
                        tokens.map(|v| norm(v, t_lo, t_hi)),
                        Some(norm(s.p50_ms, l_lo, l_hi)),
                    ];
                    known.iter().flatten().sum::<f64>() / known.iter().flatten().count() as f64
                }
                ScoreMethod::Rank => {
                    let known = [
                        c_ranks.as_ref().map(|r| r[pos]),
                        t_ranks.as_ref().map(|r| r[pos]),
                        Some(l_ranks[pos]),
                    ];
                    known.iter().flatten().sum::<f64>() / known.iter().flatten().count() as f64
                }
            },
            Objective::Cost => s.mean_cost_usd.unwrap_or(f64::INFINITY),
            Objective::Tokens => s.mean_tokens.unwrap_or(f64::INFINITY),
            Objective::Latency => s.p50_ms,
            Objective::Quality => 1.0 - s.mean_score.unwrap_or(s.pass_rate),
        };
        s.score = Some(val);
    }
}

pub(super) fn opt_u64(args: &ArgMatches, key: &str) -> Result<Option<u64>> {
    args.get_one::<String>(key)
        .map(|s| s.parse::<u64>().with_context(|| format!("invalid --{key}")))
        .transpose()
}

pub(super) fn format_table(rows: &[ConfigSummary]) -> Result<String> {
    let scored = rows.iter().any(|r| r.mean_score.is_some());
    let quality = |cell: String| if scored { cell } else { String::new() };
    let mut s = format!(
        "  pass  {}    p50_ms    tokens    cost_usd  tools  pareto  score    config\n",
        quality(" quality".into())
    );
    for r in rows {
        let score = r
            .score
            .map(|v| format!("{v:>6.3}"))
            .unwrap_or_else(|| "     -".into());
        let cost = r
            .total_cost_usd
            .map_or_else(|| "-".into(), |v| format!("{v:.4}"));
        let tokens = r.total_tokens.map_or_else(|| "-".into(), |v| v.to_string());
        writeln!(
            s,
            "{:>3}/{:<3}{} {:>9.1} {:>9} {:>11} {:>6}  {:>6}  {}  {}",
            r.accepted,
            r.runs,
            quality(format!(" {:>7.3}", r.mean_score.unwrap_or(0.))),
            r.p50_ms,
            tokens,
            cost,
            r.tool_calls,
            if r.pareto_optimal { "yes" } else { "no" },
            score,
            r.config
        )?;
    }
    if rows.iter().any(|r| r.runs > r.tasks) {
        s.push_str("Repeated runs are averaged per task; totals describe one pass.\n");
    }
    for r in rows.iter().filter(|r| r.flaky_tasks > 0) {
        let consistency = match (r.pass_k, r.pass_pow_k, r.pass_at_k) {
            (Some(k), Some(pow), Some(at)) => format!(" (pass^{k}={pow:.2}, pass@{k}={at:.2})"),
            _ => String::new(),
        };
        writeln!(
            s,
            "{}: {} of {} tasks passed only sometimes{consistency}",
            r.config, r.flaky_tasks, r.tasks
        )?;
    }
    if rows.iter().any(|r| r.total_cost_usd.is_none()) {
        s.push_str("Cost is unknown for some runs and is not compared.\n");
    }
    if rows.iter().any(|r| r.total_tokens.is_none()) {
        s.push_str("Tokens are unknown for some runs and are not compared.\n");
    }
    Ok(s)
}

#[derive(Debug)]
pub(super) struct Decision {
    pub train: Vec<ConfigSummary>,
    pub selected: Option<String>,
    pub holdout: Option<ConfigSummary>,
    pub comparison: Option<Comparison>,
    pub amortization: Option<Amortization>,
    pub accepted: bool,
}

#[derive(Debug, Clone, Copy)]
pub(super) struct Baseline<'a> {
    pub config: &'a str,
    pub noise_pct: f64,
    pub tuning_cost_usd: Option<f64>,
    /// Chance of a false verdict, shared by everything the comparison reports.
    pub alpha: f64,
    pub test: QualityTest,
    pub max_pass_drop: f64,
}

pub(super) fn points(rows: &[&Observation], config: &str) -> Vec<Point> {
    let own: Vec<&Observation> = rows
        .iter()
        .copied()
        .filter(|r| r.config == config)
        .collect();
    let mut tasks = by_task(&own);
    tasks.sort_by_key(|t| t.id);
    tasks.iter().map(Task::point).collect()
}

#[cfg(test)]
pub(super) fn run_eval(
    observations: &[Observation],
    constraints: &Constraints,
    objective: Objective,
    baseline: Option<Baseline>,
) -> Result<Decision> {
    run_eval_with(
        observations,
        constraints,
        objective,
        baseline,
        ScoreMethod::Minmax,
    )
}

pub(super) fn run_eval_with(
    observations: &[Observation],
    constraints: &Constraints,
    objective: Objective,
    baseline: Option<Baseline>,
    score_method: ScoreMethod,
) -> Result<Decision> {
    let mut train_rows = Vec::new();
    let mut holdout_rows = Vec::new();
    for obs in observations {
        validate_obs(obs)?;
        if obs.split == "train" {
            train_rows.push(obs);
        } else {
            holdout_rows.push(obs);
        }
    }
    ensure!(!train_rows.is_empty(), "missing train split observations");
    check_provenance(observations)?;
    ensure!(
        objective != Objective::Cost
            || observations
                .iter()
                .all(|o| !o.accepted || o.cost_usd.is_some()),
        "--objective cost needs cost_usd on every row"
    );
    ensure!(
        objective != Objective::Tokens
            || observations
                .iter()
                .all(|o| !o.accepted || o.total_tokens.is_some()),
        "--objective tokens needs total_tokens on every row"
    );
    let train_tasks: BTreeSet<&str> = train_rows.iter().map(|r| r.task_id.as_str()).collect();
    ensure!(
        holdout_rows
            .iter()
            .all(|r| !train_tasks.contains(r.task_id.as_str())),
        "holdout overlaps training task_id"
    );

    let train = grouped_with(&train_rows, constraints, objective, score_method)?;
    // Equal scores are possible for a single objective. The front excludes a
    // config that another one beats on the remaining measurements.
    let selected = train
        .iter()
        .filter(|s| s.pareto_optimal)
        .min_by(|a, b| {
            a.score
                .unwrap_or(f64::INFINITY)
                .total_cmp(&b.score.unwrap_or(f64::INFINITY))
                .then(
                    a.mean_cost_usd
                        .unwrap_or(0.)
                        .total_cmp(&b.mean_cost_usd.unwrap_or(0.)),
                )
                .then(a.p50_ms.total_cmp(&b.p50_ms))
                .then(a.config.cmp(&b.config))
        })
        .map(|s| s.config.clone());

    // Only the training pick is looked up here, so a failed holdout cannot
    // promote the runner-up.
    let holdout = grouped_with(&holdout_rows, constraints, objective, score_method)?
        .into_iter()
        .find(|s| Some(&s.config) == selected.as_ref());
    let mut comparison = None;
    let mut amortization = None;
    if let Some(b) = baseline {
        for (split, rows) in [("train", &train_rows), ("holdout", &holdout_rows)] {
            ensure!(
                rows.iter().any(|r| r.config == b.config),
                "baseline '{}' has no {split} rows",
                b.config
            );
        }
        if let Some(pick) = holdout.as_ref().filter(|s| s.config != b.config) {
            ensure!(
                pick.tasks <= 1000,
                "--baseline compares at most 1000 holdout tasks"
            );
            let old = points(&holdout_rows, b.config);
            let new = points(&holdout_rows, &pick.config);
            let result = compare_with(
                (b.config, &old),
                (&pick.config, &new),
                objective.as_str(),
                CompareOpts {
                    noise: b.noise_pct,
                    family_alpha: b.alpha,
                    test: b.test,
                    max_pass_drop: b.max_pass_drop,
                },
            );
            if let Some(spent) = b.tuning_cost_usd {
                amortization = Some(
                    result
                        .amortize(spent, &old, &new)
                        .context("--tuning-cost-usd needs cost_usd on every holdout row")?,
                );
            }
            comparison = Some(result);
        }
    }
    // With a baseline, "good enough" is not a reason to switch.
    let improved =
        baseline.is_none() || comparison.as_ref().is_some_and(|c| c.verdict == "improved");
    Ok(Decision {
        accepted: improved && holdout.as_ref().is_some_and(|s| s.eligible),
        train,
        selected,
        holdout,
        comparison,
        amortization,
    })
}

fn unique_checks<'de, D: serde::Deserializer<'de>>(
    deserializer: D,
) -> Result<BTreeMap<String, bool>, D::Error> {
    struct Checks;
    impl<'de> serde::de::Visitor<'de> for Checks {
        type Value = BTreeMap<String, bool>;

        fn expecting(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
            f.write_str("an object of unique boolean checks")
        }

        fn visit_map<M: serde::de::MapAccess<'de>>(
            self,
            mut map: M,
        ) -> Result<Self::Value, M::Error> {
            let mut seen = BTreeMap::new();
            while let Some((name, value)) = map.next_entry::<String, bool>()? {
                if seen.insert(name, value).is_some() {
                    return Err(serde::de::Error::custom("duplicate check name"));
                }
            }
            Ok(seen)
        }
    }
    deserializer.deserialize_map(Checks)
}

pub(super) fn run(args: &ArgMatches) -> Result<()> {
    let raw = read_input(text(args, "file"))?;
    let auto = args.get_flag("auto-select");
    let objective = if auto {
        ensure!(
            args.value_source("objective") == Some(clap::parser::ValueSource::DefaultValue)
                || text(args, "objective") == "cost",
            "--auto-select requires the cost objective"
        );
        Objective::Cost
    } else {
        Objective::parse(text(args, "objective"))?
    };
    let score_method = ScoreMethod::parse(text(args, "score-method"))?;
    let test = QualityTest::parse(text(args, "test"))?;
    let max_pass_drop = required_number(args, "max-pass-drop", 1.0)?;
    let constraints = Constraints::from_args(args, required_number(args, "min-pass-rate", 1.0)?)?;
    let baseline = match args.get_one::<String>("baseline") {
        Some(config) => Some(Baseline {
            config,
            noise_pct: required_number(args, "noise-pct", 100.0)?,
            tuning_cost_usd: number(args, "tuning-cost-usd", f64::MAX)?,
            alpha: 0.05,
            test,
            max_pass_drop,
        }),
        None => None,
    };
    let mut checks: BTreeSet<&str> = args
        .get_many::<String>("goal-check")
        .into_iter()
        .flatten()
        .map(String::as_str)
        .collect();
    if args.get_flag("will-hierarchy") || args.get_flag("manifest") {
        checks.extend(["metawill", "priority", "outcome", "boundaries"]);
    }
    if args.get_flag("manifest") {
        checks.extend(["action", "proof"]);
    }
    ensure!(
        checks.iter().all(|s| !s.trim().is_empty()),
        "empty --goal-check"
    );
    ensure!(
        checks.is_empty() || constraints.min_pass_rate == 1.0,
        "goal checks require --min-pass-rate 1"
    );
    #[derive(Deserialize)]
    struct CheckedRun {
        #[serde(deserialize_with = "unique_checks")]
        checks: BTreeMap<String, bool>,
        #[serde(flatten)]
        observation: Observation,
    }
    type Failures<'a> = BTreeMap<String, BTreeMap<String, BTreeMap<&'a str, usize>>>;
    let mut failures = Failures::new();
    let observations: Vec<Observation> = raw
        .lines()
        .enumerate()
        .filter(|(_, line)| !line.trim().is_empty())
        .map(|(i, line)| {
            if checks.is_empty() {
                return serde_json::from_str::<Observation>(line)
                    .with_context(|| format!("line {}", i + 1));
            }
            let mut row: CheckedRun = serde_json::from_str(line)
                .with_context(|| format!("line {}: expected boolean checks", i + 1))?;
            for key in &checks {
                let passed = row
                    .checks
                    .get(*key)
                    .with_context(|| format!("line {}: missing check {key}", i + 1))?;
                if !passed {
                    row.observation.accepted = false;
                    *failures
                        .entry(row.observation.split.clone())
                        .or_default()
                        .entry(row.observation.config.clone())
                        .or_default()
                        .entry(key)
                        .or_default() += 1;
                }
            }
            Ok(row.observation)
        })
        .collect::<Result<Vec<_>>>()?;
    ensure!(!observations.is_empty(), "empty observations file");
    if auto {
        ensure!(
            constraints.min_pass_rate == 1.0 && max_pass_drop == 0.,
            "--auto-select requires 100% pass and zero allowed drop"
        );
        ensure!(
            observations.iter().all(|r| r.cost_usd.is_some()),
            "--auto-select needs cost_usd even on failures"
        );
    }

    let Decision {
        train,
        selected,
        holdout,
        comparison,
        amortization,
        accepted,
    } = run_eval_with(
        &observations,
        &constraints,
        objective,
        baseline,
        score_method,
    )?;
    let mut message = format_table(&train)?;
    writeln!(
        message,
        "objective: {}   train pick: {}   holdout: {}",
        objective.as_str(),
        selected.as_deref().unwrap_or("none"),
        if holdout.as_ref().is_some_and(|s| s.eligible) {
            "pass"
        } else {
            "not accepted"
        }
    )?;
    for (split, configs) in &failures {
        for (config, counts) in configs {
            for (key, n) in counts {
                writeln!(
                    message,
                    "failed check: {split} / {config} / {key} ({n} runs)"
                )?;
            }
        }
    }
    if let Some(c) = &comparison {
        message.push_str(&c.describe()?);
    } else if let Some(b) = baseline.filter(|b| selected.as_deref() == Some(b.config)) {
        writeln!(
            message,
            "keep {}: no candidate beat the baseline in training",
            b.config
        )?;
    }
    if let Some(a) = &amortization {
        match a.break_even_tasks {
            Some(n) => writeln!(
                message,
                "tuning cost ${} is recovered after about {n} tasks (${:.4} saved per task)",
                a.tuning_cost_usd, a.saving_per_task_usd
            )?,
            None => writeln!(
                message,
                "tuning cost ${} is not recovered: no supported saving per task",
                a.tuning_cost_usd
            )?,
        }
    }
    let mut data = json!({
        "objective": objective.as_str(),
        "train": train,
        "selected": selected,
        "holdout": holdout,
        "accepted": accepted,
        "baseline": baseline.map(|b| b.config),
        "comparison": comparison,
        "amortization": amortization,
        "constraints": {
            "min_pass_rate": constraints.min_pass_rate,
            "goal_checks": checks,
            "failed_checks": failures,
            "min_score": constraints.min_score,
            "max_p50_ms": constraints.max_p50_ms,
            "max_p95_ms": constraints.max_p95_ms,
            "max_tokens": constraints.max_tokens,
            "max_cost_usd": constraints.max_cost_usd,
            "max_tool_calls": constraints.max_tool_calls,
        }
    });
    if auto {
        let base = baseline
            .context("--auto-select requires --baseline")?
            .config;
        let (effective, reason) = match (selected.as_deref(), comparison.as_ref()) {
            (Some(pick), Some(c)) => {
                let rows: Vec<_> = observations
                    .iter()
                    .filter(|r| r.split == "holdout")
                    .collect();
                // grouped_with checks equal coverage; points sorts by task ID.
                let old = points(&rows, base);
                let new = points(&rows, pick);
                if old.len() < 8 {
                    (base, "need at least 8 paired holdout tasks")
                } else if old
                    .iter()
                    .zip(&new)
                    .any(|(a, b)| b.pass < a.pass || b.score < a.score)
                {
                    (base, "holdout task lost quality")
                } else if !holdout.as_ref().is_some_and(|s| s.eligible) {
                    (base, "holdout constraints failed")
                } else if !accepted
                    || !c.amortize(0., &old, &new).is_some_and(|a| {
                        a.break_even_tasks.is_some() && a.saving_per_task_usd.is_finite()
                    })
                {
                    (
                        base,
                        "no confirmed cost reduction with positive mean savings",
                    )
                } else {
                    (pick, "confirmed savings")
                }
            }
            _ => (base, "no paired challenger"),
        };
        let switch = effective != base;
        data["accepted"] = json!(switch);
        data["effective_config"] = json!(effective);
        data["selection_reason"] = json!(reason);
        writeln!(message, "effective config: {effective} ({reason})")?;
    }
    emit(args, "agent-tune", data, &message)?;
    ensure!(
        auto || accepted,
        "no validated agent configuration; do not promote"
    );
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    const OPEN: Constraints = Constraints {
        min_pass_rate: 1.0,
        min_score: None,
        max_p50_ms: None,
        max_p95_ms: None,
        max_tokens: None,
        max_cost_usd: None,
        max_tool_calls: None,
    };

    fn obs(
        config: &str,
        (task_id, split): (&str, &str),
        accepted: bool,
        (ms, total_tokens, cost_usd): (f64, u64, f64),
    ) -> Observation {
        Observation {
            config: config.into(),
            task_id: task_id.into(),
            split: split.into(),
            run: None,
            model: None,
            prompt_hash: None,
            accepted,
            score: None,
            ms,
            task_hash: None,
            total_tokens: Some(total_tokens),
            cache_write: total_tokens / 3,
            cache_read: total_tokens / 2,
            output_tokens: total_tokens / 6,
            cost_usd: Some(cost_usd),
            tool_calls: 1,
            requests: Some(1),
            rss_bytes: None,
        }
    }

    #[test]
    fn rejects_train_holdout_overlap() {
        let data = [
            obs("A", ("t1", "train"), true, (100.0, 1000, 0.05)),
            obs("A", ("t1", "holdout"), true, (100.0, 1000, 0.05)),
        ];
        let e = run_eval(&data, &OPEN, Objective::Balanced, None).unwrap_err();
        assert!(e.to_string().contains("overlaps"), "{}", e);
    }

    #[test]
    fn rejects_configs_that_ran_different_tasks() {
        // As many tasks each, but not the same ones: nothing to compare.
        let data = [
            obs("A", ("t1", "train"), true, (100.0, 1000, 0.05)),
            obs("B", ("t2", "train"), true, (90.0, 900, 0.04)),
        ];
        let e = run_eval(&data, &OPEN, Objective::Balanced, None).unwrap_err();
        assert!(e.to_string().contains("coverage"), "{}", e);
    }

    #[test]
    fn selects_the_pareto_winner_for_every_objective_and_validates_it() {
        let data = [
            obs("base", ("t1", "train"), true, (2000.0, 10000, 0.20)),
            obs("base", ("t2", "train"), true, (2200.0, 12000, 0.22)),
            obs("lean", ("t1", "train"), true, (800.0, 4000, 0.08)),
            obs("lean", ("t2", "train"), true, (900.0, 4500, 0.09)),
            obs("flaky", ("t1", "train"), true, (500.0, 1000, 0.01)),
            obs("flaky", ("t2", "train"), false, (500.0, 1000, 0.01)),
            obs("lean", ("h1", "holdout"), true, (850.0, 4200, 0.08)),
        ];
        for objective in [
            Objective::Balanced,
            Objective::Cost,
            Objective::Tokens,
            Objective::Latency,
        ] {
            let d = run_eval(&data, &OPEN, objective, None).unwrap();
            assert_eq!(d.selected.as_deref(), Some("lean"));
            assert!(d.accepted && d.holdout.as_ref().unwrap().eligible);
            let by = |name: &str| d.train.iter().find(|s| s.config == name).unwrap();
            assert!(by("lean").pareto_optimal);
            assert!(!by("base").pareto_optimal);
            assert!(!by("flaky").eligible);
        }
    }

    #[test]
    fn an_equal_score_never_picks_a_dominated_config() {
        // Same cost and latency. "a" sorts first but needs twice the tokens.
        let data = [
            obs("a", ("t1", "train"), true, (100.0, 2000, 0.05)),
            obs("b", ("t1", "train"), true, (100.0, 1000, 0.05)),
        ];
        let d = run_eval(&data, &OPEN, Objective::Cost, None).unwrap();
        assert_eq!(d.selected.as_deref(), Some("b"));
        assert!(!d.accepted, "no holdout, nothing to promote");
    }

    #[test]
    fn a_failed_holdout_does_not_promote_the_runner_up() {
        let data = [
            obs("cheap", ("t1", "train"), true, (100.0, 1000, 0.01)),
            obs("solid", ("t1", "train"), true, (200.0, 2000, 0.02)),
            obs("cheap", ("h1", "holdout"), false, (100.0, 1000, 0.01)),
            obs("solid", ("h1", "holdout"), true, (200.0, 2000, 0.02)),
        ];
        let d = run_eval(&data, &OPEN, Objective::Balanced, None).unwrap();
        assert_eq!(d.selected.as_deref(), Some("cheap"));
        assert!(!d.accepted);
    }

    #[test]
    fn enforces_budget_constraints() {
        let data = [
            obs("costly", ("t1", "train"), true, (500.0, 50000, 0.50)),
            obs("costly", ("h1", "holdout"), true, (500.0, 50000, 0.50)),
        ];
        let capped = Constraints {
            max_tokens: Some(10000),
            ..OPEN
        };
        let d = run_eval(&data, &capped, Objective::Balanced, None).unwrap();
        assert_eq!(d.selected, None);
        assert!(!d.accepted);
    }

    const BASE: Option<Baseline> = Some(Baseline {
        config: "base",
        noise_pct: 1.0,
        tuning_cost_usd: None,
        alpha: 0.05,
        test: QualityTest::Sign,
        max_pass_drop: 0.0,
    });

    // `n` holdout tasks per config, one training task, cost relative to the baseline.
    fn versus(n: usize, cost: impl Fn(usize) -> f64) -> Vec<Observation> {
        let mut data = vec![
            obs("base", ("t", "train"), true, (100.0, 1000, 1.0)),
            obs("new", ("t", "train"), true, (90.0, 900, 0.5)),
        ];
        for i in 0..n {
            let id = format!("h{i}");
            let task = (id.as_str(), "holdout");
            data.push(obs("base", task, true, (100.0, 1000, 1.0)));
            data.push(obs("new", task, true, (100.0, 1000, cost(i))));
        }
        data
    }

    #[test]
    fn repeats_are_averaged_per_task_whatever_their_number() {
        let mut data = vec![obs("a", ("t1", "train"), true, (100.0, 1000, 0.10))];
        for i in 0..4 {
            data.push(obs(
                "a",
                ("t2", "train"),
                i > 0,
                (200.0 + i as f64, 3000, 0.30),
            ));
        }
        let half = Constraints {
            min_pass_rate: 0.5,
            ..OPEN
        };
        let d = run_eval(&data, &half, Objective::Cost, None).unwrap();
        let a = &d.train[0];
        assert_eq!((a.tasks, a.runs, a.accepted, a.flaky_tasks), (2, 5, 4, 1));
        assert_eq!((a.pass_rate, a.total_tokens), (0.875, Some(4000)));
        assert!((a.total_cost_usd.unwrap() - 0.40).abs() < 1e-12);
        assert_eq!((a.p50_ms, a.p95_ms), (150.75, 203.0));
    }

    #[test]
    fn copied_rows_and_reused_run_ids_are_duplicates() {
        let row = obs("a", ("t1", "train"), true, (100.0, 1000, 0.05));
        let run = |id| Observation {
            run: Some(RunId::Number(id)),
            ..row.clone()
        };
        let eval = |data: &[Observation]| run_eval(data, &OPEN, Objective::Balanced, None);
        for data in [[row.clone(), row.clone()], [run(1), run(1)]] {
            let e = eval(&data).unwrap_err();
            assert!(e.to_string().contains("duplicate"), "{}", e);
        }
        assert_eq!(eval(&[run(1), run(2)]).unwrap().train[0].runs, 2);
    }

    #[test]
    fn unknown_cost_is_never_treated_as_free() {
        let mut data = vec![
            obs("known", ("t1", "train"), true, (100.0, 1000, 0.05)),
            obs("unknown", ("t1", "train"), true, (200.0, 2000, 0.0)),
        ];
        data[1].cost_usd = None;
        let d = run_eval(&data, &OPEN, Objective::Balanced, None).unwrap();
        assert_eq!(d.selected.as_deref(), Some("known"));
        assert!(!d.train[1].pareto_optimal);
        let e = run_eval(&data, &OPEN, Objective::Cost, None).unwrap_err();
        assert!(e.to_string().contains("cost_usd on every row"), "{}", e);
        let capped = Constraints {
            max_cost_usd: Some(1.0),
            ..OPEN
        };
        let d = run_eval(&data, &capped, Objective::Balanced, None).unwrap();
        assert!(d.train[0].eligible && !d.train[1].eligible);
    }

    #[test]
    fn score_ranks_quality_and_gates() {
        let mut data = vec![
            obs("cheap", ("t1", "train"), true, (100.0, 1000, 0.01)),
            obs("good", ("t1", "train"), true, (200.0, 2000, 0.02)),
        ];
        data[0].score = Some(0.6);
        let e = run_eval(&data, &OPEN, Objective::Quality, None).unwrap_err();
        assert!(e.to_string().contains("every row"), "{}", e);
        data[1].score = Some(0.9);
        let pick = |c: &Constraints, o| run_eval(&data, c, o, None).unwrap().selected;
        assert_eq!(pick(&OPEN, Objective::Quality).as_deref(), Some("good"));
        assert_eq!(pick(&OPEN, Objective::Cost).as_deref(), Some("cheap"));
        let strict = Constraints {
            min_score: Some(0.8),
            ..OPEN
        };
        assert_eq!(pick(&strict, Objective::Cost).as_deref(), Some("good"));
        data[1].score = Some(1.5);
        assert!(run_eval(&data, &OPEN, Objective::Cost, None).is_err());
    }

    #[test]
    fn one_config_name_cannot_hide_two_setups() {
        let mut data = vec![
            obs("a", ("t1", "train"), true, (100.0, 1000, 0.01)),
            obs("a", ("h1", "holdout"), true, (100.0, 1000, 0.01)),
        ];
        data[0].prompt_hash = Some("abc".into());
        data[1].prompt_hash = Some("def".into());
        let e = run_eval(&data, &OPEN, Objective::Balanced, None).unwrap_err();
        assert!(e.to_string().contains("mixes"), "{}", e);
        data[1].prompt_hash = Some("abc".into());
        let d = run_eval(&data, &OPEN, Objective::Balanced, None).unwrap();
        assert_eq!(d.train[0].prompt_hash.as_deref(), Some("abc"));
    }

    #[test]
    fn a_baseline_is_replaced_only_by_a_supported_gain() {
        let eval = |data: &[Observation]| run_eval(data, &OPEN, Objective::Cost, BASE).unwrap();
        assert!(eval(&versus(10, |_| 0.5)).accepted);
        // One percent apart, or a gain on some tasks and a loss on others.
        assert!(!eval(&versus(10, |_| 0.99)).accepted);
        assert!(!eval(&versus(10, |i| if i % 2 == 0 { 0.5 } else { 1.4 })).accepted);
        assert!(!eval(&versus(4, |_| 0.5)).accepted);
        // Repeating four tasks does not turn them into eight.
        let mut data = versus(4, |_| 0.5);
        for (i, mut again) in versus(4, |_| 0.5).into_iter().enumerate() {
            again.run = Some(RunId::Number(i as u64));
            data.push(again);
        }
        assert!(!eval(&data).accepted);
    }

    #[test]
    fn the_baseline_can_win_and_must_have_been_measured() {
        let mut data = versus(10, |_| 0.5);
        data[1].cost_usd = Some(2.0);
        let d = run_eval(&data, &OPEN, Objective::Cost, BASE).unwrap();
        assert_eq!(d.selected.as_deref(), Some("base"));
        assert!(!d.accepted && d.comparison.is_none());
        data.retain(|r| r.config != "base" || r.split == "train");
        let e = run_eval(&data, &OPEN, Objective::Cost, BASE).unwrap_err();
        assert!(e.to_string().contains("no holdout rows"), "{}", e);
    }
}
