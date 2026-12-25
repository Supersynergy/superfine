//! Turn result files of other harnesses into agent-tune rows.
use super::{
    agent_tune::{Observation, RunId},
    integer, read_bounded,
};
use anyhow::{ensure, Context, Result};
use clap::ArgMatches;
use serde_json::Value;
use std::collections::BTreeMap;
use std::io::Write;

/// FNV-1a. Detects accidental changes and spreads tasks evenly; not a security hash.
pub(super) fn fingerprint(parts: &[&[u8]]) -> u64 {
    let mut h = 0xcbf29ce484222325u64;
    for part in parts {
        for b in part.iter().chain(&(part.len() as u64).to_le_bytes()) {
            h = (h ^ u64::from(*b)).wrapping_mul(0x100000001b3);
        }
    }
    // FNV's high bits avalanche poorly on short keys.
    h ^ (h >> 29)
}

/// The same task lands in the same split on every machine and in every run.
pub(super) fn split_of(task: &str, holdout_pct: u64) -> &'static str {
    if fingerprint(&[b"split", task.as_bytes()]) % 100 < holdout_pct {
        "holdout"
    } else {
        "train"
    }
}

fn blank(config: String, task_id: String, accepted: bool, ms: f64) -> Observation {
    Observation {
        config,
        task_id,
        split: String::new(),
        run: None,
        model: None,
        prompt_hash: None,
        task_hash: None,
        accepted,
        score: None,
        ms,
        total_tokens: None,
        cache_write: 0,
        cache_read: 0,
        output_tokens: 0,
        cost_usd: None,
        tool_calls: 0,
        requests: None,
        rss_bytes: None,
    }
}

fn words_of(v: &Value) -> Option<String> {
    match v {
        Value::String(s) => Some(s.clone()),
        Value::Number(n) => Some(n.to_string()),
        _ => None,
    }
}

// promptfoo eval --output results.json, summary versions 2 and 3
fn promptfoo(v: &Value) -> Result<Vec<Observation>> {
    let results = v["results"]["results"]
        .as_array()
        .context("expected a promptfoo JSON export with results.results")?;
    let several = results
        .iter()
        .any(|r| r["promptIdx"] != results[0]["promptIdx"]);
    let cached = results
        .iter()
        .filter(|r| r["response"]["cached"] == true)
        .count();
    if cached > 0 {
        eprintln!(
            "{cached} of {} results came from promptfoo's cache; their time is not the model's. \
             Use promptfoo eval --no-cache to compare latency.",
            results.len()
        );
    }
    results
        .iter()
        .map(|r| {
            let id = words_of(&r["provider"]["id"]).context("result without provider.id")?;
            let mut config = words_of(&r["provider"]["label"])
                .filter(|l| !l.trim().is_empty())
                .unwrap_or_else(|| id.clone());
            if several {
                let n = r["promptIdx"]
                    .as_u64()
                    .context("result without promptIdx")?;
                config = format!("{config} #{}", n + 1);
            }
            let task = words_of(&r["repeatGroupId"])
                .or_else(|| words_of(&r["testIdx"]))
                .context("result without testIdx")?;
            let ms = r["latencyMs"]
                .as_f64()
                .context("result without latencyMs")?;
            let mut o = blank(config, task, r["success"] == true, ms);
            o.model = Some(id);
            o.score = r["score"].as_f64().filter(|s| (0.0..=1.0).contains(s));
            o.total_tokens = r["tokenUsage"]["total"].as_u64().filter(|t| *t > 0);
            o.output_tokens = r["tokenUsage"]["completion"].as_u64().unwrap_or(0);
            o.cost_usd = r["cost"].as_f64();
            Ok(o)
        })
        .collect()
}

// A .json log of Inspect AI, or the output of `inspect log dump`
fn inspect(v: &Value) -> Result<Vec<Observation>> {
    let model = words_of(&v["eval"]["model"]).context("expected an Inspect log with eval.model")?;
    let samples = v["samples"]
        .as_array()
        .context("the Inspect log has no samples; use `inspect log dump LOG.eval`")?;
    samples
        .iter()
        .map(|s| {
            let id = words_of(&s["id"]).context("sample without id")?;
            let value = s["scores"]
                .as_object()
                .and_then(|m| m.values().next())
                .map_or(&Value::Null, |score| &score["value"]);
            // Inspect's letter grades: correct, partial, incorrect, no answer.
            let score = match value {
                Value::Bool(b) => Some(f64::from(u8::from(*b))),
                Value::Number(n) => n.as_f64().filter(|v| (0.0..=1.0).contains(v)),
                Value::String(g) => match g.as_str() {
                    "C" => Some(1.),
                    "P" => Some(0.5),
                    "I" | "N" => Some(0.),
                    _ => None,
                },
                Value::Null if !s["error"].is_null() => Some(0.),
                _ => None,
            }
            .with_context(|| format!("sample '{id}' has no score between 0 and 1"))?;
            let seconds = s["total_time"]
                .as_f64()
                .with_context(|| format!("sample '{id}' has no total_time"))?;
            let mut o = blank(model.clone(), id, score >= 1., 1000. * seconds);
            o.run = s["epoch"].as_u64().map(RunId::Number);
            o.model = Some(model.clone());
            o.score = Some(score);
            let usage: Vec<&Value> = s["model_usage"]
                .as_object()
                .into_iter()
                .flat_map(|m| m.values())
                .collect();
            let sum = |key: &str| usage.iter().filter_map(|u| u[key].as_u64()).sum::<u64>();
            if !usage.is_empty() {
                o.total_tokens = Some(sum("total_tokens"));
                o.cost_usd = usage.iter().map(|u| u["total_cost"].as_f64()).sum();
            }
            o.output_tokens = sum("output_tokens");
            o.cache_read = sum("input_tokens_cache_read");
            o.cache_write = sum("input_tokens_cache_write");
            Ok(o)
        })
        .collect()
}

// One bench-ledger line of SynergyCoder
fn sgg(v: &Value) -> Result<Option<Observation>> {
    let (Some(model), Some(task), Some(pass), Some(ms)) = (
        words_of(&v["model"]),
        words_of(&v["taskId"]),
        v["pass"].as_bool(),
        v["durationMs"].as_f64(),
    ) else {
        return Ok(None);
    };
    let n = |key: &str| v[key].as_u64().unwrap_or(0);
    let config = words_of(&v["label"]).map_or_else(|| model.clone(), |l| format!("{model} {l}"));
    let mut o = blank(config, task, pass, ms);
    o.model = Some(model);
    o.output_tokens = n("outputTokens");
    o.cache_read = n("cacheRead");
    o.cache_write = n("cacheWrite");
    let input = v["promptTokens"]
        .as_u64()
        .unwrap_or_else(|| n("inputTokens") + o.cache_read + o.cache_write);
    o.total_tokens = Some(input + o.output_tokens).filter(|t| *t > 0);
    o.cost_usd = v["costUsd"].as_f64();
    Ok(Some(o))
}

fn duration_ms(timing: &Value) -> Option<f64> {
    let start = humantime::parse_rfc3339(timing["started_at"].as_str()?).ok()?;
    let end = humantime::parse_rfc3339(timing["finished_at"].as_str()?).ok()?;
    end.duration_since(start)
        .ok()
        .map(|d| d.as_secs_f64() * 1000.0)
}

// A Harbor TrialResult JSON object (schema_version 1).
fn harbor_one(v: &Value) -> Result<Observation> {
    let task = words_of(&v["task_name"]).context("Harbor trial without task_name")?;
    let agent_name =
        words_of(&v["agent_info"]["name"]).context("Harbor trial without agent_info.name")?;
    let model = words_of(&v["agent_info"]["model_info"]["name"]);
    let config = match &model {
        Some(m) if !m.trim().is_empty() => format!("{agent_name}/{m}"),
        _ => agent_name,
    };
    let reward = v["verifier_result"]["rewards"]
        .as_object()
        .and_then(|m| m.get("reward").or_else(|| m.values().next()))
        .and_then(Value::as_f64);
    let score = reward
        .filter(|r| (0.0..=1.0).contains(r))
        .or_else(|| (!v["exception_info"].is_null()).then_some(0.0));
    let accepted = v["exception_info"].is_null() && reward.is_some_and(|r| r >= 1.0 - 1e-12);
    let ms = duration_ms(&v["agent_execution"])
        .or_else(|| {
            let start = v["started_at"].as_str()?;
            let end = v["finished_at"].as_str()?;
            duration_ms(&serde_json::json!({"started_at": start, "finished_at": end}))
        })
        .with_context(|| format!("Harbor trial '{task}' has no execution timing"))?;
    let mut o = blank(config, task, accepted, ms);
    o.model = model;
    o.score = score;
    let contexts: Vec<&Value> = if v["agent_result"].is_object() {
        vec![&v["agent_result"]]
    } else {
        v["step_results"]
            .as_array()
            .into_iter()
            .flatten()
            .filter_map(|s| s["agent_result"].is_object().then_some(&s["agent_result"]))
            .collect()
    };
    if !contexts.is_empty() {
        let sum_opt = |key: &str| -> Option<u64> {
            let vals: Vec<u64> = contexts.iter().filter_map(|c| c[key].as_u64()).collect();
            (!vals.is_empty()).then(|| vals.iter().sum())
        };
        let input = sum_opt("n_input_tokens");
        let output = sum_opt("n_output_tokens");
        o.cache_read = sum_opt("n_cache_tokens").unwrap_or(0);
        o.output_tokens = output.unwrap_or(0);
        o.total_tokens = match (input, output) {
            (Some(i), Some(out)) => Some(i + out),
            (Some(i), None) => Some(i),
            (None, Some(out)) => Some(out),
            _ => None,
        }
        .filter(|t| *t > 0);
        let costs: Vec<f64> = contexts
            .iter()
            .filter_map(|c| c["cost_usd"].as_f64())
            .collect();
        o.cost_usd = (!costs.is_empty()).then(|| costs.iter().sum());
    }
    Ok(o)
}

fn is_harbor(v: &Value) -> bool {
    v["task_name"].is_string() && v["agent_info"].is_object()
}

fn convert(raw: &str) -> Result<Vec<Observation>> {
    if let Ok(v) = serde_json::from_str::<Value>(raw) {
        if v["results"]["results"].is_array() {
            return promptfoo(&v);
        }
        if v["eval"].is_object() {
            return inspect(&v);
        }
        if is_harbor(&v) {
            return Ok(vec![harbor_one(&v)?]);
        }
        if let Some(arr) = v.as_array() {
            if !arr.is_empty() && arr.iter().all(is_harbor) {
                return arr.iter().map(harbor_one).collect();
            }
        }
    }
    let mut rows = Vec::new();
    for (i, line) in raw
        .lines()
        .enumerate()
        .filter(|(_, l)| !l.trim().is_empty())
    {
        let v: Value = serde_json::from_str(line)
            .with_context(|| format!("line {} is neither a known export nor JSONL", i + 1))?;
        rows.extend(sgg(&v)?);
    }
    ensure!(
        !rows.is_empty(),
        "unknown format; expected promptfoo, Inspect, Harbor or a SynergyCoder bench ledger"
    );
    Ok(rows)
}

pub(super) fn run(args: &ArgMatches) -> Result<()> {
    let holdout = integer(args, "holdout-pct") as u64;
    let only: Vec<&String> = args.get_many("only").into_iter().flatten().collect();
    let mut rows = Vec::new();
    for path in args.get_many::<String>("files").into_iter().flatten() {
        let raw = read_bounded(path, 512 * 1024 * 1024)?;
        rows.extend(convert(&raw).with_context(|| format!("cannot import {path}"))?);
    }
    rows.retain(|o| only.is_empty() || only.iter().any(|c| **c == o.config));
    ensure!(!rows.is_empty(), "no rows left");
    if args.get_flag("list") {
        let mut configs: BTreeMap<&str, (BTreeMap<&str, u32>, usize)> = BTreeMap::new();
        for o in &rows {
            let c = configs.entry(&o.config).or_default();
            *c.0.entry(&o.task_id).or_default() += 1;
            c.1 += 1;
        }
        let mut out = std::io::stdout().lock();
        writeln!(out, " tasks    runs  config")?;
        for (name, (tasks, runs)) in configs {
            writeln!(out, "{:>6}  {runs:>6}  {name}", tasks.len())?;
        }
        return Ok(());
    }
    if args.get_flag("shared") {
        let mut seen: BTreeMap<String, Vec<String>> = BTreeMap::new();
        for o in &rows {
            let c = seen.entry(o.task_id.clone()).or_default();
            if !c.contains(&o.config) {
                c.push(o.config.clone());
            }
        }
        let all = rows
            .iter()
            .map(|o| &o.config)
            .collect::<std::collections::BTreeSet<_>>()
            .len();
        let before = seen.len();
        rows.retain(|o| seen[&o.task_id].len() == all);
        ensure!(!rows.is_empty(), "the configs share no task; see --list");
        seen.retain(|_, c| c.len() == all);
        eprintln!(
            "{} of {before} tasks were run by all {all} configs",
            seen.len()
        );
    }
    let mut counts: BTreeMap<(String, String), u64> = BTreeMap::new();
    let mut out = std::io::BufWriter::new(std::io::stdout().lock());
    // A score on some rows only would be rejected later.
    let scored = rows.iter().all(|o| o.score.is_some());
    for mut o in rows {
        o.split = split_of(&o.task_id, holdout).into();
        o.score = o.score.filter(|_| scored);
        let n = counts
            .entry((o.config.clone(), o.task_id.clone()))
            .or_default();
        *n += 1;
        o.run = Some(RunId::Number(*n));
        serde_json::to_writer(&mut out, &o)?;
        writeln!(out)?;
    }
    out.flush()?;
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn promptfoo_rows_keep_unknown_cost_unknown() {
        let raw = r#"{"evalId":"e","results":{"version":3,"results":[
            {"promptIdx":0,"testIdx":0,"provider":{"id":"openai:x","label":"fast"},"success":true,"score":1,"latencyMs":120,"cost":0.01,"tokenUsage":{"total":50,"completion":9}},
            {"promptIdx":1,"testIdx":0,"provider":{"id":"openai:x"},"success":false,"score":0.4,"latencyMs":90,"tokenUsage":{"total":0}}
        ]}}"#;
        let rows = convert(raw).unwrap();
        assert_eq!(
            (rows[0].config.as_str(), rows[0].cost_usd),
            ("fast #1", Some(0.01))
        );
        assert_eq!(rows[0].total_tokens, Some(50));
        assert_eq!(rows[1].config, "openai:x #2");
        assert_eq!((rows[1].cost_usd, rows[1].total_tokens), (None, None));
        assert_eq!((rows[1].accepted, rows[1].score), (false, Some(0.4)));
    }

    #[test]
    fn inspect_grades_and_usage_are_mapped() {
        let raw = r#"{"version":2,"eval":{"model":"a/b","task":"t"},"samples":[
            {"id":1,"epoch":2,"scores":{"match":{"value":"C"}},"total_time":1.5,"model_usage":{"a/b":{"total_tokens":40,"output_tokens":4},"judge":{"total_tokens":2,"output_tokens":1}}},
            {"id":"x","epoch":1,"scores":{"match":{"value":"P"}},"total_time":2,"model_usage":{}},
            {"id":"y","epoch":1,"scores":null,"error":{"message":"m"},"total_time":2}
        ]}"#;
        let rows = convert(raw).unwrap();
        assert_eq!(
            (rows[0].accepted, rows[0].ms, rows[0].total_tokens),
            (true, 1500., Some(42))
        );
        assert_eq!(rows[0].cost_usd, None);
        assert_eq!((rows[1].accepted, rows[1].score), (false, Some(0.5)));
        assert_eq!((rows[2].accepted, rows[2].score), (false, Some(0.)));
        assert!(convert(r#"{"eval":{"model":"m"}}"#).is_err());
    }

    #[test]
    fn harbor_trials_map_rewards_usage_and_duration() {
        let raw = r#"{"schema_version":1,"task_name":"fix-bug","agent_info":{"name":"claude-code","version":"1.0","model_info":{"name":"claude-sonnet","provider":"anthropic"}},"agent_result":{"n_input_tokens":100,"n_cache_tokens":20,"n_output_tokens":10,"cost_usd":0.05},"verifier_result":{"rewards":{"reward":1.0}},"agent_execution":{"started_at":"2026-12-01T10:00:00Z","finished_at":"2026-12-01T10:00:02.5Z"},"exception_info":null}"#;
        let rows = convert(raw).unwrap();
        assert_eq!(rows.len(), 1);
        assert_eq!(rows[0].config, "claude-code/claude-sonnet");
        assert_eq!(rows[0].task_id, "fix-bug");
        assert!(rows[0].accepted);
        assert_eq!(rows[0].score, Some(1.0));
        assert!((rows[0].ms - 2500.0).abs() < 1e-6);
        assert_eq!(rows[0].total_tokens, Some(110));
        assert_eq!(rows[0].cache_read, 20);
        assert_eq!(rows[0].output_tokens, 10);
        assert_eq!(rows[0].cost_usd, Some(0.05));
    }

    #[test]
    fn splits_are_stable_and_balanced() {
        let n = (0..1000)
            .filter(|i| split_of(&format!("task-{i}"), 60) == "holdout")
            .count();
        assert!((560..=640).contains(&n), "{}", n);
        assert_eq!(split_of("a", 100), "holdout");
        assert_eq!(split_of("a", 0), "train");
    }
}
