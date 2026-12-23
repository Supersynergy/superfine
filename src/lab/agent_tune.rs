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

fn summarize(config: &str, rows: &[&Observation], constraints: &Constraints) -> Result<ConfigSummary> {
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

fn grouped(rows: &[&Observation], constraints: &Constraints) -> Result<Vec<ConfigSummary>> {
    let mut by_cfg: BTreeMap<&str, Vec<&Observation>> = BTreeMap::new();
    let mut seen = BTreeSet::new();
    for &row in rows {
        ensure!(
            seen.insert((row.config.as_str(), row.task_id.as_str())),
            "duplicate observation for config='{}' task='{}'",
            row.config,
            row.task_id
        );
        by_cfg.entry(row.config.as_str()).or_default().push(row);
    }
    let expected_tasks = by_cfg.values().next().map(Vec::len).unwrap_or(0);
    let mut out = Vec::with_capacity(by_cfg.len());
    for (cfg, group) in by_cfg {
        ensure!(
            group.len() == expected_tasks,
            "unequal task coverage for {cfg}"
        );
        out.push(summarize(cfg, &group, constraints)?);
    }
    mark_pareto_and_score(&mut out, Objective::Balanced);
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
    let mut s = String::from(
        "  pass      p50_ms    tokens    cost_usd  tools  pareto  score    config\n",
    );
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

fn run_eval(
    observations: &[Observation],
    constraints: &Constraints,
    objective: Objective,
) -> Result<(Vec<ConfigSummary>, Option<String>, Option<ConfigSummary>, bool)> {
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

    let mut train = grouped(&train_rows, constraints)?;
    mark_pareto_and_score(&mut train, objective);
    let winner = train
        .iter()
        .filter(|s| s.eligible && s.score.is_some())
        .min_by(|a, b| {
            a.score
                .unwrap_or(f64::INFINITY)
                .total_cmp(&b.score.unwrap_or(f64::INFINITY))
                .then(a.mean_cost_usd.total_cmp(&b.mean_cost_usd))
                .then(a.p50_ms.total_cmp(&b.p50_ms))
                .then(a.config.cmp(&b.config))
        })
        .cloned();

    let holdout = if !holdout_rows.is_empty() {
        let mut h = grouped(&holdout_rows, constraints)?;
        mark_pareto_and_score(&mut h, objective);
        if let Some(w) = &winner {
            h.into_iter().find(|s| s.config == w.config)
        } else {
            None
        }
    } else {
        None
    };

    let selected = winner.as_ref().map(|w| w.config.clone());
    let accepted = if holdout_rows.is_empty() {
        false
    } else {
        holdout.as_ref().is_some_and(|s| s.eligible)
    };
    Ok((train, selected, holdout, accepted))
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

    let (train, selected, holdout, accepted) = run_eval(&observations, &constraints, objective)?;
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

    fn obs(cfg: &str, task: &str, split: &str, accepted: bool, ms: f64, tok: u64, usd: f64, tools: u64) -> Observation {
        Observation {
            config: cfg.into(),
            task_id: task.into(),
            split: split.into(),
            accepted,
            ms,
            total_tokens: tok,
            cache_write: tok / 3,
            cache_read: tok / 2,
            output_tokens: tok / 6,
            cost_usd: usd,
            tool_calls: tools,
            requests: Some(1),
            rss_bytes: None,
        }
    }

    #[test]
    fn rejects_train_holdout_overlap() {
        let data = vec![
            obs("A", "t1", "train", true, 100.0, 1000, 0.05, 1),
            obs("A", "t1", "holdout", true, 100.0, 1000, 0.05, 1),
        ];
        let c = Constraints { min_pass_rate: 1.0, max_p50_ms: None, max_p95_ms: None, max_tokens: None, max_cost_usd: None, max_tool_calls: None };
        assert!(run_eval(&data, &c, Objective::Balanced).is_err());
    }

    #[test]
    fn selects_pareto_winner_across_objectives_and_validates_holdout() {
        let data = vec![
            obs("base", "t1", "train", true, 2000.0, 10000, 0.20, 4),
            obs("base", "t2", "train", true, 2200.0, 12000, 0.22, 4),
            obs("fast_cheap", "t1", "train", true, 800.0, 4000, 0.08, 1),
            obs("fast_cheap", "t2", "train", true, 900.0, 4500, 0.09, 1),
            obs("flaky", "t1", "train", true, 500.0, 1000, 0.01, 1),
            obs("flaky", "t2", "train", false, 500.0, 1000, 0.01, 1),
            obs("fast_cheap", "h1", "holdout", true, 850.0, 4200, 0.08, 1),
        ];
        let c = Constraints { min_pass_rate: 1.0, max_p50_ms: None, max_p95_ms: None, max_tokens: None, max_cost_usd: None, max_tool_calls: None };
        for obj in [Objective::Balanced, Objective::Cost, Objective::Tokens, Objective::Latency] {
            let (train, pick, holdout, accepted) = run_eval(&data, &c, obj).unwrap();
            assert_eq!(pick.as_deref(), Some("fast_cheap"));
            assert!(accepted);
            assert!(holdout.unwrap().eligible);
            let fc = train.iter().find(|s| s.config == "fast_cheap").unwrap();
            assert!(fc.pareto_optimal);
            let bs = train.iter().find(|s| s.config == "base").unwrap();
            assert!(!bs.pareto_optimal);
            let fl = train.iter().find(|s| s.config == "flaky").unwrap();
            assert!(!fl.eligible);
        }
    }

    #[test]
    fn enforces_budget_constraints() {
        let data = vec![
            obs("expensive", "t1", "train", true, 500.0, 50000, 0.50, 5),
            obs("expensive", "h1", "holdout", true, 500.0, 50000, 0.50, 5),
        ];
        let c = Constraints { min_pass_rate: 1.0, max_p50_ms: None, max_p95_ms: None, max_tokens: Some(10000), max_cost_usd: None, max_tool_calls: None };
        let (_, pick, _, accepted) = run_eval(&data, &c, Objective::Balanced).unwrap();
        assert_eq!(pick, None);
        assert!(!accepted);
    }
}
