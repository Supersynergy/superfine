//! Multi-variable agent configuration tuner with Pareto dominance and strict
//! disjoint train/holdout gating.
//!
//! Input JSONL rows carry per-task observations across quality (accepted),
//! latency (ms), token usage (total/cache_write/cache_read/output), cost (USD),
//! and tool calls. Missing or non-finite values fail validation instead of
//! silently distorting rankings.
use super::{
    emit, number, read_file, required_number,
    stats::{median, percentile},
    text,
};
use anyhow::{bail, ensure, Context, Result};
use clap::ArgMatches;
use serde::{Deserialize, Serialize};
use serde_json::json;
use std::collections::{BTreeMap, BTreeSet};
use std::fmt::Write;

#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
struct Observation {
    config: String,
    task_id: String,
    #[serde(default)]
    split: String,
    accepted: bool,
    ms: f64,
    total_tokens: u64,
    #[serde(default)]
    cache_write: u64,
    #[serde(default)]
    cache_read: u64,
    #[serde(default)]
    output_tokens: u64,
    cost_usd: f64,
    #[serde(default)]
    tool_calls: u64,
    #[serde(default)]
    requests: Option<u64>,
    #[serde(default)]
    rss_bytes: Option<u64>,
}

#[derive(Debug, Clone, Serialize)]
struct ConfigSummary {
    config: String,
    tasks: usize,
    accepted: usize,
    pass_rate: f64,
    p50_ms: f64,
    p95_ms: f64,
    total_tokens: u64,
    mean_tokens: f64,
    cache_write: u64,
    cache_read: u64,
    output_tokens: u64,
    total_cost_usd: f64,
    mean_cost_usd: f64,
    tool_calls: u64,
    mean_tool_calls: f64,
    #[serde(skip_serializing_if = "Option::is_none")]
    requests: Option<u64>,
    #[serde(skip_serializing_if = "Option::is_none")]
    peak_rss_bytes: Option<u64>,
    eligible: bool,
    pareto_optimal: bool,
    #[serde(skip_serializing_if = "Option::is_none")]
    score: Option<f64>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Objective {
    Balanced,
    Cost,
    Tokens,
    Latency,
}

impl Objective {
    fn parse(raw: &str) -> Result<Self> {
        match raw {
            "balanced" => Ok(Self::Balanced),
            "cost" => Ok(Self::Cost),
            "tokens" => Ok(Self::Tokens),
            "latency" => Ok(Self::Latency),
            _ => bail!("invalid --objective '{raw}'; expected balanced|cost|tokens|latency"),
        }
    }

    fn as_str(self) -> &'static str {
        match self {
            Self::Balanced => "balanced",
            Self::Cost => "cost",
            Self::Tokens => "tokens",
            Self::Latency => "latency",
        }
    }
}

#[derive(Debug)]
struct Constraints {
    min_pass_rate: f64,
    max_p50_ms: Option<f64>,
    max_p95_ms: Option<f64>,
    max_tokens: Option<u64>,
    max_cost_usd: Option<f64>,
    max_tool_calls: Option<u64>,
}

impl Constraints {
    fn allows(&self, s: &ConfigSummary) -> bool {
        s.pass_rate + 1e-12 >= self.min_pass_rate
            && self.max_p50_ms.is_none_or(|v| s.p50_ms <= v)
            && self.max_p95_ms.is_none_or(|v| s.p95_ms <= v)
            && self.max_tokens.is_none_or(|v| s.total_tokens <= v)
            && self.max_cost_usd.is_none_or(|v| s.total_cost_usd <= v)
            && self.max_tool_calls.is_none_or(|v| s.tool_calls <= v)
    }
}

fn validate_obs(o: &Observation) -> Result<()> {
    ensure!(!o.config.trim().is_empty(), "empty config name");
    ensure!(!o.task_id.trim().is_empty(), "empty task_id");
    ensure!(
        matches!(o.split.as_str(), "train" | "holdout"),
        "split must be 'train' or 'holdout', got '{}'",
        o.split
    );
    ensure!(o.ms.is_finite() && o.ms >= 0.0, "invalid ms value");
    ensure!(
        o.cost_usd.is_finite() && o.cost_usd >= 0.0,
        "invalid cost_usd value"
    );
    Ok(())
}

fn summarize(
    config: &str,
    rows: &[&Observation],
    constraints: &Constraints,
) -> Result<ConfigSummary> {
    ensure!(!rows.is_empty(), "empty group for {config}");
    let mut times: Vec<f64> = rows.iter().map(|r| r.ms).collect();
    times.sort_by(f64::total_cmp);
    let tasks = rows.len();
    let accepted = rows.iter().filter(|r| r.accepted).count();
    let total_tokens: u64 = rows.iter().map(|r| r.total_tokens).sum();
    let cache_write: u64 = rows.iter().map(|r| r.cache_write).sum();
    let cache_read: u64 = rows.iter().map(|r| r.cache_read).sum();
    let output_tokens: u64 = rows.iter().map(|r| r.output_tokens).sum();
    let total_cost_usd: f64 = rows.iter().map(|r| r.cost_usd).sum();
    let tool_calls: u64 = rows.iter().map(|r| r.tool_calls).sum();
    let requests = if rows.iter().all(|r| r.requests.is_some()) {
        Some(rows.iter().map(|r| r.requests.unwrap_or(0)).sum())
    } else {
        None
    };
    let peak_rss_bytes = rows.iter().filter_map(|r| r.rss_bytes).max();

    let mut summary = ConfigSummary {
        config: config.to_string(),
        tasks,
        accepted,
        pass_rate: accepted as f64 / tasks as f64,
        p50_ms: median(&times),
        p95_ms: percentile(&times, 95),
        total_tokens,
        mean_tokens: total_tokens as f64 / tasks as f64,
        cache_write,
        cache_read,
        output_tokens,
        total_cost_usd,
        mean_cost_usd: total_cost_usd / tasks as f64,
        tool_calls,
        mean_tool_calls: tool_calls as f64 / tasks as f64,
        requests,
        peak_rss_bytes,
        eligible: false,
        pareto_optimal: false,
        score: None,
    };
    summary.eligible = constraints.allows(&summary);
    Ok(summary)
}

fn grouped(
    rows: &[&Observation],
    constraints: &Constraints,
    objective: Objective,
) -> Result<Vec<ConfigSummary>> {
    let mut by_cfg: BTreeMap<&str, Vec<&Observation>> = BTreeMap::new();
    let mut seen = BTreeSet::new();
    // Every config must have run the same tasks, not merely as many of them.
    let tasks: BTreeSet<&str> = rows.iter().map(|r| r.task_id.as_str()).collect();
    for &row in rows {
        ensure!(
            seen.insert((row.config.as_str(), row.task_id.as_str())),
            "duplicate observation for config='{}' task='{}'",
            row.config,
            row.task_id
        );
        by_cfg.entry(row.config.as_str()).or_default().push(row);
    }
    let mut out = Vec::with_capacity(by_cfg.len());
    for (cfg, group) in by_cfg {
        ensure!(
            group.len() == tasks.len(),
            "unequal task coverage for {cfg}"
        );
        out.push(summarize(cfg, &group, constraints)?);
    }
    mark_pareto_and_score(&mut out, objective);
    Ok(out)
}

fn dominates(a: &ConfigSummary, b: &ConfigSummary) -> bool {
    let no_worse = a.mean_cost_usd <= b.mean_cost_usd
        && a.mean_tokens <= b.mean_tokens
        && a.p50_ms <= b.p50_ms
        && a.pass_rate >= b.pass_rate;
    let strictly_better = a.mean_cost_usd < b.mean_cost_usd
        || a.mean_tokens < b.mean_tokens
        || a.p50_ms < b.p50_ms
        || a.pass_rate > b.pass_rate;
    no_worse && strictly_better
}

fn norm(val: f64, lo: f64, hi: f64) -> f64 {
    if (hi - lo).abs() <= 1e-12 {
        0.0
    } else {
        (val - lo) / (hi - lo)
    }
}

fn mark_pareto_and_score(items: &mut [ConfigSummary], objective: Objective) {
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

    for &i in &eligible_indices {
        let is_dominated = eligible_indices
            .iter()
            .any(|&j| i != j && dominates(&items[j], &items[i]));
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
    let (c_lo, c_hi) = min_max(|s| s.mean_cost_usd);
    let (t_lo, t_hi) = min_max(|s| s.mean_tokens);
    let (l_lo, l_hi) = min_max(|s| s.p50_ms);

    for &i in &eligible_indices {
        let s = &mut items[i];
        let val = match objective {
            Objective::Balanced => {
                (norm(s.mean_cost_usd, c_lo, c_hi)
                    + norm(s.mean_tokens, t_lo, t_hi)
                    + norm(s.p50_ms, l_lo, l_hi))
                    / 3.0
            }
            Objective::Cost => s.mean_cost_usd,
            Objective::Tokens => s.mean_tokens,
            Objective::Latency => s.p50_ms,
        };
        s.score = Some(val);
    }
}

fn opt_u64(args: &ArgMatches, key: &str) -> Result<Option<u64>> {
    args.get_one::<String>(key)
        .map(|s| s.parse::<u64>().with_context(|| format!("invalid --{key}")))
        .transpose()
}

fn format_table(rows: &[ConfigSummary]) -> Result<String> {
    let mut s =
        String::from("  pass      p50_ms    tokens    cost_usd  tools  pareto  score    config\n");
    for r in rows {
        let score = r
            .score
            .map(|v| format!("{v:>6.3}"))
            .unwrap_or_else(|| "     -".into());
        writeln!(
            s,
            "{:>3}/{:<3} {:>9.1} {:>9} {:>11.4} {:>6}  {:>6}  {}  {}",
            r.accepted,
            r.tasks,
            r.p50_ms,
            r.total_tokens,
            r.total_cost_usd,
            r.tool_calls,
            if r.pareto_optimal { "yes" } else { "no" },
            score,
            r.config
        )?;
    }
    Ok(s)
}

#[derive(Debug)]
struct Decision {
    train: Vec<ConfigSummary>,
    selected: Option<String>,
    holdout: Option<ConfigSummary>,
    accepted: bool,
}

fn run_eval(
    observations: &[Observation],
    constraints: &Constraints,
    objective: Objective,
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
    let train_tasks: BTreeSet<&str> = train_rows.iter().map(|r| r.task_id.as_str()).collect();
    ensure!(
        holdout_rows
            .iter()
            .all(|r| !train_tasks.contains(r.task_id.as_str())),
        "holdout overlaps training task_id"
    );

    let train = grouped(&train_rows, constraints, objective)?;
    // Equal scores are possible for a single objective. The front excludes a
    // config that another one beats on the remaining measurements.
    let selected = train
        .iter()
        .filter(|s| s.pareto_optimal)
        .min_by(|a, b| {
            a.score
                .unwrap_or(f64::INFINITY)
                .total_cmp(&b.score.unwrap_or(f64::INFINITY))
                .then(a.mean_cost_usd.total_cmp(&b.mean_cost_usd))
                .then(a.p50_ms.total_cmp(&b.p50_ms))
                .then(a.config.cmp(&b.config))
        })
        .map(|s| s.config.clone());

    // Only the training pick is looked up here, so a failed holdout cannot
    // promote the runner-up.
    let holdout = grouped(&holdout_rows, constraints, objective)?
        .into_iter()
        .find(|s| Some(&s.config) == selected.as_ref());
    Ok(Decision {
        accepted: holdout.as_ref().is_some_and(|s| s.eligible),
        train,
        selected,
        holdout,
    })
}

pub(super) fn run(args: &ArgMatches) -> Result<()> {
    let raw = read_file(text(args, "file"))?;
    let objective = Objective::parse(text(args, "objective"))?;
    let constraints = Constraints {
        min_pass_rate: required_number(args, "min-pass-rate", 1.0)?,
        max_p50_ms: number(args, "max-p50-ms", f64::MAX)?,
        max_p95_ms: number(args, "max-p95-ms", f64::MAX)?,
        max_tokens: opt_u64(args, "max-tokens")?,
        max_cost_usd: number(args, "max-cost-usd", f64::MAX)?,
        max_tool_calls: opt_u64(args, "max-tool-calls")?,
    };
    let observations: Vec<Observation> = raw
        .lines()
        .enumerate()
        .filter(|(_, line)| !line.trim().is_empty())
        .map(|(i, line)| {
            serde_json::from_str::<Observation>(line).with_context(|| format!("line {}", i + 1))
        })
        .collect::<Result<Vec<_>>>()?;
    ensure!(!observations.is_empty(), "empty observations file");

    let Decision {
        train,
        selected,
        holdout,
        accepted,
    } = run_eval(&observations, &constraints, objective)?;
    let mut message = format_table(&train)?;
    writeln!(
        message,
        "objective: {}   train pick: {}   holdout: {}",
        objective.as_str(),
        selected.as_deref().unwrap_or("none"),
        if accepted { "pass" } else { "not accepted" }
    )?;
    emit(
        args,
        "agent-tune",
        json!({
            "objective": objective.as_str(),
            "train": train,
            "selected": selected,
            "holdout": holdout,
            "accepted": accepted,
            "constraints": {
                "min_pass_rate": constraints.min_pass_rate,
                "max_p50_ms": constraints.max_p50_ms,
                "max_p95_ms": constraints.max_p95_ms,
                "max_tokens": constraints.max_tokens,
                "max_cost_usd": constraints.max_cost_usd,
                "max_tool_calls": constraints.max_tool_calls,
            }
        }),
        &message,
    )?;
    ensure!(accepted, "no validated agent configuration; do not promote");
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    const OPEN: Constraints = Constraints {
        min_pass_rate: 1.0,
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
            accepted,
            ms,
            total_tokens,
            cache_write: total_tokens / 3,
            cache_read: total_tokens / 2,
            output_tokens: total_tokens / 6,
            cost_usd,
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
        let e = run_eval(&data, &OPEN, Objective::Balanced).unwrap_err();
        assert!(e.to_string().contains("overlaps"), "{}", e);
    }

    #[test]
    fn rejects_configs_that_ran_different_tasks() {
        // As many tasks each, but not the same ones: nothing to compare.
        let data = [
            obs("A", ("t1", "train"), true, (100.0, 1000, 0.05)),
            obs("B", ("t2", "train"), true, (90.0, 900, 0.04)),
        ];
        let e = run_eval(&data, &OPEN, Objective::Balanced).unwrap_err();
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
            let d = run_eval(&data, &OPEN, objective).unwrap();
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
        let d = run_eval(&data, &OPEN, Objective::Cost).unwrap();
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
        let d = run_eval(&data, &OPEN, Objective::Balanced).unwrap();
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
        let d = run_eval(&data, &capped, Objective::Balanced).unwrap();
        assert_eq!(d.selected, None);
        assert!(!d.accepted);
    }
}
