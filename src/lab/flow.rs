//! Replays a workflow of agent steps with measured runs. No model is called.
use super::{
    agent_tune::{check_provenance, validate_obs, Observation, RunId},
    emit, integer, number, read_input, text,
};
use anyhow::{ensure, Context, Result};
use clap::ArgMatches;
use serde::Deserialize;
use serde_json::{json, Value};
use std::collections::{BTreeMap, BTreeSet, HashSet};
use std::fmt::Write;

const ASSUMPTION: &str = "Modelled from recorded runs, not measured: a failed attempt is taken to leave no trace. Measure the winner for real.";

#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
struct Plan {
    flows: BTreeMap<String, Node>,
}

#[derive(Debug, Deserialize)]
#[serde(rename_all = "lowercase", deny_unknown_fields)]
enum Node {
    Step(String),
    Seq(Vec<Node>),
    Escalate(Vec<Node>),
    Par { need: Need, of: Vec<Node> },
    Retry { times: u32, node: Box<Node> },
}

#[derive(Debug, Deserialize, Clone, Copy)]
#[serde(rename_all = "lowercase")]
enum Need {
    All,
    Any,
}

enum Flow {
    /// Index into the stage list, which holds one config name per written step.
    Step(usize),
    Seq(Vec<Flow>),
    Escalate(Vec<Flow>),
    Par(Need, Vec<Flow>),
    Retry(u32, Box<Flow>),
}

fn compile(node: &Node, stages: &mut Vec<String>) -> Result<Flow> {
    let mut all = |nodes: &[Node]| -> Result<Vec<Flow>> {
        ensure!(
            !nodes.is_empty(),
            "seq, escalate and par need at least one step"
        );
        nodes.iter().map(|n| compile(n, stages)).collect()
    };
    Ok(match node {
        Node::Step(config) => {
            stages.push(config.clone());
            Flow::Step(stages.len() - 1)
        }
        Node::Seq(nodes) => Flow::Seq(all(nodes)?),
        Node::Escalate(nodes) => Flow::Escalate(all(nodes)?),
        Node::Par { need, of } => Flow::Par(*need, all(of)?),
        Node::Retry { times, node } => {
            ensure!((2..=100).contains(times), "retry times must be in 2..=100");
            Flow::Retry(*times, Box::new(compile(node, stages)?))
        }
    })
}

/// How often one task can run each config, counting retries.
fn demand<'a>(flow: &Flow, stages: &'a [String], times: u32, out: &mut BTreeMap<&'a str, u32>) {
    match flow {
        Flow::Step(i) => {
            let n = out.entry(stages[*i].as_str()).or_default();
            *n = n.saturating_add(times);
        }
        Flow::Seq(f) | Flow::Escalate(f) | Flow::Par(_, f) => {
            f.iter().for_each(|f| demand(f, stages, times, out));
        }
        Flow::Retry(n, f) => demand(f, stages, times.saturating_mul(*n), out),
    }
}

#[derive(Debug, Clone, Copy)]
struct Outcome {
    ok: bool,
    ms: f64,
    tokens: Option<f64>,
    cost: Option<f64>,
}

impl Outcome {
    const NOTHING: Self = Self {
        ok: true,
        ms: 0.,
        tokens: Some(0.),
        cost: Some(0.),
    };

    fn spend(&mut self, other: &Self) {
        self.tokens = self.tokens.zip(other.tokens).map(|(a, b)| a + b);
        self.cost = self.cost.zip(other.cost).map(|(a, b)| a + b);
    }
}

// SplitMix64: each draw depends only on its position, so a stressed replay
// sees the same runs as the plain one.
fn mix(a: u64, b: u64) -> u64 {
    let mut z = a
        .wrapping_mul(0x9E37_79B9_7F4A_7C15)
        .wrapping_add(b)
        .wrapping_add(0x9E37_79B9_7F4A_7C15);
    z = (z ^ (z >> 30)).wrapping_mul(0xBF58_476D_1CE4_E5B9);
    z = (z ^ (z >> 27)).wrapping_mul(0x94D0_49BB_1331_11EB);
    z ^ (z >> 31)
}

/// config -> task index -> measured runs
type Pool = BTreeMap<String, Vec<Vec<Outcome>>>;

struct Replay<'a> {
    stages: Vec<&'a [Vec<Outcome>]>,
    /// Stage made worse, and by which share.
    stress: Option<(usize, f64)>,
}

impl<'a> Replay<'a> {
    fn new(pool: &'a Pool, stages: &[String]) -> Self {
        Self {
            stages: stages.iter().map(|name| pool[name].as_slice()).collect(),
            stress: None,
        }
    }

    fn run(&self, flow: &Flow, task: usize, at: u64) -> Outcome {
        match flow {
            Flow::Step(i) => {
                let runs = &self.stages[*i][task];
                let mut out = runs[(mix(at, 1) % runs.len() as u64) as usize];
                if let Some((_, worse)) = self.stress.filter(|s| s.0 == *i) {
                    let chance = (mix(at, 2) >> 11) as f64 / (1u64 << 53) as f64;
                    out.ok &= chance >= worse;
                    out.ms *= 1. + worse;
                    out.tokens = out.tokens.map(|v| v * (1. + worse));
                    out.cost = out.cost.map(|v| v * (1. + worse));
                }
                out
            }
            Flow::Seq(steps) => {
                let mut total = Outcome::NOTHING;
                for (n, step) in steps.iter().enumerate() {
                    let one = self.run(step, task, mix(at, n as u64 + 3));
                    total.spend(&one);
                    total.ms += one.ms;
                    total.ok = one.ok;
                    if !one.ok {
                        break;
                    }
                }
                total
            }
            Flow::Escalate(steps) => {
                let mut total = Outcome::NOTHING;
                for (n, step) in steps.iter().enumerate() {
                    let one = self.run(step, task, mix(at, n as u64 + 3));
                    total.spend(&one);
                    total.ms += one.ms;
                    total.ok = one.ok;
                    if one.ok {
                        break;
                    }
                }
                total
            }
            Flow::Retry(times, step) => {
                let mut total = Outcome::NOTHING;
                for n in 0..*times {
                    let one = self.run(step, task, mix(at, u64::from(n) + 3));
                    total.spend(&one);
                    total.ms += one.ms;
                    total.ok = one.ok;
                    if one.ok {
                        break;
                    }
                }
                total
            }
            Flow::Par(need, steps) => {
                let mut total = Outcome::NOTHING;
                let mut first_success: Option<f64> = None;
                // Every branch is charged, even after the first success.
                for (n, step) in steps.iter().enumerate() {
                    let one = self.run(step, task, mix(at, n as u64 + 3));
                    total.spend(&one);
                    total.ms = total.ms.max(one.ms);
                    total.ok &= one.ok;
                    if one.ok && matches!(need, Need::Any) {
                        first_success = Some(first_success.map_or(one.ms, |ms| ms.min(one.ms)));
                    }
                }
                if let Some(ms) = first_success {
                    total.ok = true;
                    total.ms = ms;
                }
                total
            }
        }
    }
}

#[derive(Debug, Clone, Copy)]
struct Totals {
    pass_rate: f64,
    mean_ms: f64,
    p50_ms: f64,
    p95_ms: f64,
    mean_tokens: Option<f64>,
    mean_cost: Option<f64>,
}

impl Totals {
    fn per_success(&self, mean: Option<f64>) -> Option<f64> {
        mean.filter(|_| self.pass_rate > 0.)
            .map(|v| v / self.pass_rate)
    }

    fn json(&self) -> Value {
        json!({
            "pass_rate": self.pass_rate,
            "mean_tokens": self.mean_tokens,
            "tokens_per_success": self.per_success(self.mean_tokens),
            "mean_cost_usd": self.mean_cost,
            "cost_per_success_usd": self.per_success(self.mean_cost),
            "mean_ms": self.mean_ms,
            "p50_ms": self.p50_ms,
            "p95_ms": self.p95_ms,
        })
    }
}

fn replay(replay: &Replay, flow: &Flow, tasks: usize, samples: usize, seed: u64) -> Totals {
    let mut passed = 0usize;
    let mut times = Vec::with_capacity(tasks * samples);
    let mut spent = Outcome::NOTHING;
    for task in 0..tasks {
        for sample in 0..samples {
            let one = replay.run(flow, task, mix(mix(seed, task as u64), sample as u64));
            passed += usize::from(one.ok);
            times.push(one.ms);
            spent.spend(&one);
        }
    }
    let draws = times.len() as f64;
    let mean_ms = times.iter().sum::<f64>() / draws;
    // Select both nearest ranks in place. Small samples can share one rank.
    let hi = (95 * times.len()).div_ceil(100) - 1;
    let mid = times.len().div_ceil(2) - 1;
    let (lower, &mut p95_ms, _) = times.select_nth_unstable_by(hi, f64::total_cmp);
    let p50_ms = if mid == hi {
        p95_ms
    } else {
        *lower.select_nth_unstable_by(mid, f64::total_cmp).1
    };
    Totals {
        pass_rate: passed as f64 / draws,
        mean_ms,
        p50_ms,
        p95_ms,
        mean_tokens: spent.tokens.map(|v| v / draws),
        mean_cost: spent.cost.map(|v| v / draws),
    }
}

/// Measurement rows of one or more JSONL files.
pub(super) fn rows(files: &[String]) -> Result<Vec<Observation>> {
    let mut out = Vec::new();
    let mut seen = HashSet::new();
    for file in files {
        for (i, line) in read_input(file)?.lines().enumerate() {
            if line.trim().is_empty() {
                continue;
            }
            let row: Observation =
                serde_json::from_str(line).with_context(|| format!("{file} line {}", i + 1))?;
            validate_obs(&row)?;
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
            out.push(row);
        }
    }
    ensure!(!out.is_empty(), "no measurement rows");
    check_provenance(&out)?;
    Ok(out)
}

/// Runs of the named configs per task. A failed run without a figure is charged
/// the average of that config; an accepted one keeps it unknown.
fn pool(rows: &[Observation], configs: &BTreeSet<&str>) -> Result<(usize, Pool, usize)> {
    let mut by_config: BTreeMap<&str, Vec<&Observation>> = BTreeMap::new();
    let mut tasks = BTreeMap::new();
    for r in rows.iter().filter(|r| configs.contains(r.config.as_str())) {
        by_config.entry(&r.config).or_default().push(r);
        tasks.insert(r.task_id.as_str(), 0);
    }
    // Seeds depend on sorted task IDs, but draws within a task follow input order.
    for (i, index) in tasks.values_mut().enumerate() {
        *index = i;
    }
    let mut imputed = 0;
    let mut pool = BTreeMap::new();
    for &config in configs {
        let own = by_config
            .get(config)
            .with_context(|| format!("no runs for config '{config}'"))?;
        let average = |figure: fn(&Observation) -> Option<f64>| {
            let known: Vec<f64> = own.iter().filter_map(|r| figure(r)).collect();
            (!known.is_empty()).then(|| known.iter().sum::<f64>() / known.len() as f64)
        };
        let tokens: fn(&Observation) -> Option<f64> = |r| r.total_tokens.map(|v| v as f64);
        let cost: fn(&Observation) -> Option<f64> = |r| r.cost_usd;
        let (mean_tokens, mean_cost) = (average(tokens), average(cost));
        let mut per_task = vec![Vec::new(); tasks.len()];
        for r in own {
            let mut fill = |value: Option<f64>, mean: Option<f64>| {
                value.or_else(|| {
                    let guess = mean.filter(|_| !r.accepted);
                    imputed += usize::from(guess.is_some());
                    guess
                })
            };
            per_task[tasks[r.task_id.as_str()]].push(Outcome {
                ok: r.accepted,
                ms: r.ms,
                tokens: fill(tokens(r), mean_tokens),
                cost: fill(cost(r), mean_cost),
            });
        }
        for (task, &i) in &tasks {
            ensure!(
                !per_task[i].is_empty(),
                "config '{config}' has no run for task '{task}'; every step needs every task"
            );
        }
        pool.insert(config.to_owned(), per_task);
    }
    Ok((tasks.len(), pool, imputed))
}

fn percent_change(before: Option<f64>, after: Option<f64>) -> Option<f64> {
    before
        .zip(after)
        .filter(|(b, _)| *b > 0.)
        .map(|(b, a)| (a - b) / b * 100.)
}

pub(super) fn run(args: &ArgMatches) -> Result<()> {
    let plan: Plan = serde_json::from_str(&super::read_file(text(args, "flow"))?)
        .context("invalid flow file")?;
    ensure!(!plan.flows.is_empty(), "the flow file names no flows");
    let files: Vec<String> = args
        .get_many::<String>("runs")
        .expect("required clap argument")
        .cloned()
        .collect();
    let samples = integer(args, "samples");
    let seed = *args.get_one::<u64>("seed").expect("required clap argument");
    let split = text(args, "split");
    let volume = args
        .get_one::<String>("volume")
        .map(|v| v.parse::<u64>().context("invalid --volume"))
        .transpose()?;
    let stress = number(args, "stress-pct", 100.0)?.map(|v| v / 100.);

    let mut observations = rows(&files)?;
    if split != "all" {
        observations.retain(|r| r.split == split);
        ensure!(!observations.is_empty(), "no rows in split '{split}'");
    }

    let mut flows = Vec::new();
    for (name, node) in &plan.flows {
        let mut stages = Vec::new();
        let flow = compile(node, &mut stages).with_context(|| format!("flow '{name}'"))?;
        flows.push((name, flow, stages));
    }
    let configs: BTreeSet<&str> = flows
        .iter()
        .flat_map(|(_, _, stages)| stages.iter().map(String::as_str))
        .collect();
    let (task_count, pool, imputed) = pool(&observations, &configs)?;
    drop(observations);
    ensure!(
        flows.len() * task_count * samples <= 20_000_000,
        "flows x tasks x --samples exceeds 20 million draws"
    );
    for (name, flow, stages) in &flows {
        let mut needed = BTreeMap::new();
        demand(flow, stages, 1, &mut needed);
        for (config, _) in needed.into_iter().filter(|(_, n)| *n > 1) {
            ensure!(
                pool[config].iter().all(|runs| runs.len() > 1),
                "flow '{name}' runs '{config}' more than once per task; that needs at least two measured runs per task"
            );
        }
    }

    let measured: Vec<Totals> = flows
        .iter()
        .map(|(_, flow, stages)| {
            let engine = Replay::new(&pool, stages);
            replay(&engine, flow, task_count, samples, seed)
        })
        .collect();
    let with_cost = measured.iter().all(|t| t.mean_cost.is_some());
    let with_tokens = measured.iter().all(|t| t.mean_tokens.is_some());
    let axes = |t: &Totals| {
        [
            -t.pass_rate,
            t.mean_cost.filter(|_| with_cost).unwrap_or(0.),
            t.mean_tokens.filter(|_| with_tokens).unwrap_or(0.),
            t.p50_ms,
        ]
    };
    let dominated = |i: usize| {
        let own = axes(&measured[i]);
        measured.iter().enumerate().any(|(j, other)| {
            let other = axes(other);
            j != i
                && other.iter().zip(own).all(|(o, m)| *o <= m)
                && other.iter().zip(own).any(|(o, m)| *o < m)
        })
    };

    let mut message =
        String::from("  pass  tokens/ok    cost/ok    p50_ms    p95_ms  pareto  flow\n");
    let mut report = Vec::new();
    for (i, ((name, flow, stages), totals)) in flows.iter().zip(&measured).enumerate() {
        let shown = |v: Option<f64>, digits: usize| {
            v.map_or_else(|| "-".into(), |v| format!("{v:.digits$}"))
        };
        let pareto = !dominated(i);
        writeln!(
            message,
            "{:>5.1}% {:>10} {:>10} {:>9.1} {:>9.1}  {:>6}  {name}",
            totals.pass_rate * 100.,
            shown(totals.per_success(totals.mean_tokens), 0),
            shown(totals.per_success(totals.mean_cost), 4),
            totals.p50_ms,
            totals.p95_ms,
            if pareto { "yes" } else { "no" },
        )?;
        let mut entry = totals.json();
        entry["name"] = json!(name);
        entry["pareto_optimal"] = json!(pareto);
        if let Some(n) = volume {
            let n = n as f64;
            let projection = json!({
                "tasks": n,
                "expected_failures": n * (1. - totals.pass_rate),
                "total_tokens": totals.mean_tokens.map(|v| v * n),
                "total_cost_usd": totals.mean_cost.map(|v| v * n),
                "hours_one_at_a_time": totals.mean_ms * n / 3_600_000.,
            });
            writeln!(
                message,
                "       at {n:.0} tasks: {:.0} failures, {} tokens, {} USD, {:.2} h one at a time",
                n * (1. - totals.pass_rate),
                shown(totals.mean_tokens.map(|v| v * n), 0),
                shown(totals.mean_cost.map(|v| v * n), 2),
                totals.mean_ms * n / 3_600_000.,
            )?;
            entry["volume"] = projection;
        }
        if let Some(worse) = stress {
            // Money if the plain replay knows it, else tokens. Time is listed on its own.
            let known = |mean| totals.per_success(mean).is_some_and(|v| v > 0.);
            let metric = if known(totals.mean_cost) {
                Some("cost")
            } else if known(totals.mean_tokens) {
                Some("tokens")
            } else {
                None
            };
            let spent = |t: &Totals| match metric {
                Some("cost") => t.per_success(t.mean_cost),
                Some("tokens") => t.per_success(t.mean_tokens),
                _ => None,
            };
            let mut effects: Vec<(f64, f64, f64, Value)> = Vec::new();
            let mut engine = Replay::new(&pool, stages);
            for (stage, config) in stages.iter().enumerate() {
                engine.stress = Some((stage, worse));
                let after = if worse == 0. {
                    *totals
                } else {
                    replay(&engine, flow, task_count, samples, seed)
                };
                let drop = totals.pass_rate - after.pass_rate;
                let spend = percent_change(spent(totals), spent(&after));
                let time = percent_change(Some(totals.mean_ms), Some(after.mean_ms));
                let mut effect = after.json();
                effect["stage"] = json!(stage + 1);
                effect["config"] = json!(config);
                effect["pass_rate_drop"] = json!(drop);
                effect["spend_metric"] = json!(metric);
                effect["spend_per_success_change_pct"] = json!(spend);
                effect["mean_ms_change_pct"] = json!(time);
                effects.push((drop, spend.unwrap_or(0.), time.unwrap_or(0.), effect));
            }
            effects.sort_by(|a, b| {
                (b.0.total_cmp(&a.0))
                    .then(b.1.total_cmp(&a.1))
                    .then(b.2.total_cmp(&a.2))
            });
            for (drop, _, _, effect) in &effects {
                let percent = |key: &str| {
                    effect[key]
                        .as_f64()
                        .map_or_else(|| "unknown".into(), |v| format!("{v:+.1}%"))
                };
                let spend = metric.map_or_else(String::new, |m| {
                    format!(
                        ", {m} per success {}",
                        percent("spend_per_success_change_pct")
                    )
                });
                writeln!(
                    message,
                    "       stress #{} {}: pass -{:.1} points{spend}, time {}",
                    effect["stage"],
                    effect["config"].as_str().unwrap_or_default(),
                    drop * 100.,
                    percent("mean_ms_change_pct"),
                )?;
            }
            entry["stress"] = Value::Array(effects.into_iter().map(|e| e.3).collect());
        }
        report.push(entry);
    }
    if imputed > 0 {
        writeln!(
            message,
            "{imputed} missing figures of failed runs were filled with that config's average."
        )?;
    }
    message.push_str(ASSUMPTION);
    emit(
        args,
        "simulate",
        json!({
            "modelled": true,
            "assumption": ASSUMPTION,
            "split": split,
            "tasks": task_count,
            "samples_per_task": samples,
            "seed": seed,
            "stress_pct": stress.map(|v| v * 100.),
            "imputed_figures": imputed,
            "flows": report,
        }),
        &message,
    )
}
