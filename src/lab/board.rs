//! One pick and verdict per category, and one descriptive ranking over all of them.
use super::{
    agent_compare::{compare_with, known, CompareOpts, Figure, Point, QualityTest},
    agent_tune::{
        points, run_eval_with, ConfigSummary, Constraints, Objective, Observation, ScoreMethod,
    },
    emit,
    flow::rows,
    text,
};
use anyhow::{bail, ensure, Context, Result};
use clap::ArgMatches;
use serde::Deserialize;
use serde_json::{json, Value};
use std::collections::{BTreeMap, BTreeSet};
use std::fmt::Write;
use std::path::Path;

#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
struct Suite {
    categories: Vec<Category>,
    #[serde(default)]
    health: Option<String>,
}

#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
struct Category {
    name: String,
    runs: String,
    #[serde(default)]
    baseline: Option<String>,
    #[serde(default)]
    objective: Option<String>,
    #[serde(default)]
    min_pass_rate: f64,
    #[serde(default)]
    noise_pct: Option<f64>,
}

#[derive(Debug, Default, Deserialize)]
#[serde(deny_unknown_fields)]
struct Health {
    #[serde(default)]
    max_idle_days: Option<u64>,
    #[serde(default)]
    allowed_licenses: Option<Vec<String>>,
    configs: BTreeMap<String, Entry>,
}

#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
struct Entry {
    archived: bool,
    #[serde(default)]
    license: Option<String>,
    #[serde(default)]
    days_since_push: Option<u64>,
}

impl Health {
    /// Why a config may not be picked. A gate without data blocks.
    fn blocks(&self, config: &str) -> Vec<String> {
        let Some(e) = self.configs.get(config) else {
            return vec!["no health entry".into()];
        };
        let mut why = Vec::new();
        if e.archived {
            why.push("archived".into());
        }
        if let Some(allowed) = &self.allowed_licenses {
            match &e.license {
                Some(l) if allowed.contains(l) => {}
                Some(l) => why.push(format!("license {l} not allowed")),
                None => why.push("no license on record".into()),
            }
        }
        if let Some(max) = self.max_idle_days {
            match e.days_since_push {
                Some(d) if d <= max => {}
                Some(d) => why.push(format!("idle {d} days")),
                None => why.push("no push date on record".into()),
            }
        }
        why
    }
}

type Blocked<'a> = BTreeMap<&'a str, Vec<String>>;

/// The tasks of a split: all that allowed setups and the baseline ran. Rows that
/// would let one setup decide who counts as complete are refused, never dropped.
fn reference<'a>(
    rows: &[&'a Observation],
    blocked: &Blocked,
    baseline: Option<&str>,
    split: &str,
) -> Result<BTreeSet<&'a str>> {
    let mut ran: BTreeMap<&str, BTreeSet<&str>> = BTreeMap::new();
    for r in rows {
        // A blocked baseline is never picked, but it stays the reference.
        if Some(r.config.as_str()) == baseline || !blocked.contains_key(r.config.as_str()) {
            ran.entry(r.task_id.as_str())
                .or_default()
                .insert(r.config.as_str());
        }
    }
    let setups: BTreeSet<&str> = ran.values().flatten().copied().collect();
    if let Some(b) = baseline {
        // Without any holdout row of the baseline there is simply no verdict yet.
        if split == "train" || rows.iter().any(|r| r.config == b) {
            if let Some((task, _)) = ran.iter().find(|(_, who)| !who.contains(b)) {
                bail!(
                    "baseline '{b}' never ran {split} task '{task}'; run it or remove those rows"
                );
            }
        }
    }
    if setups.len() > 1 {
        if let Some((task, who)) = ran.iter().find(|(_, who)| who.len() < 2) {
            let only = who.iter().next().copied().unwrap_or_default();
            bail!("only '{only}' ran {split} task '{task}'; run it with another setup or remove the row");
        }
    }
    Ok(ran.into_keys().collect())
}

/// Configs that ran every reference task.
fn complete<'a>(rows: &[&'a Observation], tasks: &BTreeSet<&str>) -> BTreeSet<&'a str> {
    let mut covered: BTreeMap<&str, BTreeSet<&str>> = BTreeMap::new();
    for r in rows {
        if tasks.contains(r.task_id.as_str()) {
            covered
                .entry(r.config.as_str())
                .or_default()
                .insert(r.task_id.as_str());
        }
    }
    covered
        .into_iter()
        .filter(|(_, own)| own.len() == tasks.len())
        .map(|(config, _)| config)
        .collect()
}

fn mean(values: &[f64]) -> Option<f64> {
    (!values.is_empty()).then(|| values.iter().sum::<f64>() / values.len() as f64)
}

/// The figure a category is judged by, averaged per task. Unknown stays unknown.
fn spend(points: &[Point], objective: Objective) -> Option<f64> {
    let figure: fn(&Point) -> Figure = match objective {
        Objective::Cost => |p| p.cost,
        Objective::Latency => |p| Figure::Known(p.ms),
        _ => |p| p.tokens,
    };
    known(points.iter().map(figure)).and_then(|v| mean(&v))
}

struct Judged {
    report: Value,
    line: String,
    /// Training rows on the reference tasks, of setups that ran all of them.
    ranked_rows: Vec<Observation>,
    configs: BTreeSet<String>,
    setups: BTreeMap<String, (Option<String>, Option<String>)>,
    tasks: usize,
    objective: Objective,
}

fn judge(category: &Category, file: &str, health: Option<&Health>) -> Result<Judged> {
    let all = rows(&[file.to_owned()])?;
    let objective = Objective::parse(category.objective.as_deref().unwrap_or("tokens"))?;
    ensure!(
        (0.0..=1.0).contains(&category.min_pass_rate),
        "min_pass_rate must be in 0..=1"
    );
    let noise = category.noise_pct.unwrap_or(1.0);
    ensure!(
        (0.0..=100.0).contains(&noise),
        "noise_pct must be in 0..=100"
    );
    let baseline = category.baseline.as_deref();
    if let Some(b) = baseline {
        ensure!(
            all.iter().any(|r| r.config == b),
            "category '{}': baseline '{b}' has no rows",
            category.name
        );
    }
    let blocked: Blocked = all
        .iter()
        .map(|r| r.config.as_str())
        .collect::<BTreeSet<_>>()
        .into_iter()
        .filter_map(|c| {
            let why = health.map(|h| h.blocks(c)).unwrap_or_default();
            (!why.is_empty()).then_some((c, why))
        })
        .collect();
    let split =
        |name: &str| -> Vec<&Observation> { all.iter().filter(|r| r.split == name).collect() };
    let (train, holdout) = (split("train"), split("holdout"));
    let in_category = || format!("category '{}'", category.name);
    let train_tasks = reference(&train, &blocked, baseline, "train").with_context(in_category)?;
    let holdout_tasks =
        reference(&holdout, &blocked, baseline, "holdout").with_context(in_category)?;
    let ran_all = complete(&train, &train_tasks);
    let ranked: BTreeSet<&str> = ran_all
        .iter()
        .copied()
        .filter(|c| !blocked.contains_key(c))
        .collect();
    let incomplete: BTreeSet<&str> = train
        .iter()
        .map(|r| r.config.as_str())
        .filter(|c| !ran_all.contains(c) && !blocked.contains_key(c))
        .collect();
    let finished = complete(&holdout, &holdout_tasks);
    let ranked_rows: Vec<Observation> = train
        .iter()
        .copied()
        .filter(|r| ranked.contains(r.config.as_str()) && train_tasks.contains(r.task_id.as_str()))
        .cloned()
        .collect();
    let judged_holdout: Vec<&Observation> = holdout
        .iter()
        .copied()
        .filter(|r| {
            finished.contains(r.config.as_str()) && holdout_tasks.contains(r.task_id.as_str())
        })
        .collect();
    let eval: Vec<Observation> = ranked_rows
        .iter()
        .cloned()
        .chain(
            judged_holdout
                .iter()
                .copied()
                .filter(|r| ranked.contains(r.config.as_str()))
                .cloned(),
        )
        .collect();

    let mut pick: Option<String> = None;
    let mut summary: Option<ConfigSummary> = None;
    let mut evidence = "none";
    if !ranked_rows.is_empty() {
        let constraints = Constraints {
            min_pass_rate: category.min_pass_rate,
            min_score: None,
            max_p50_ms: None,
            max_p95_ms: None,
            max_tokens: None,
            max_cost_usd: None,
            max_tool_calls: None,
        };
        let decide = |rows: &[Observation]| {
            run_eval_with(rows, &constraints, objective, None, ScoreMethod::Minmax)
                .with_context(in_category)
        };
        // A blocked baseline is still compared, so its rows must pass the same checks.
        if baseline.is_some_and(|b| blocked.contains_key(b)) {
            let reference_rows = train
                .iter()
                .chain(&judged_holdout)
                .filter(|r| Some(r.config.as_str()) == baseline)
                .map(|r| (*r).clone());
            let checked: Vec<Observation> = eval.iter().cloned().chain(reference_rows).collect();
            decide(&checked)?;
        }
        let decision = decide(&eval)?;
        pick = decision.selected;
        if let Some(s) = decision.holdout {
            (summary, evidence) = (Some(s), "holdout");
        } else if let Some(s) = decision
            .train
            .into_iter()
            .find(|s| Some(&s.config) == pick.as_ref())
        {
            (summary, evidence) = (Some(s), "train");
        }
    }

    // A pick that stopped early must not read like one that never ran the holdout.
    let tried: Vec<bool> = holdout
        .iter()
        .filter(|r| Some(&r.config) == pick.as_ref())
        .map(|r| r.accepted)
        .collect();
    let mut comparison = Value::Null;
    let verdict = match pick.as_deref() {
        None => "no pick",
        Some(_) if evidence != "holdout" && !tried.is_empty() => "holdout incomplete",
        Some(_) if evidence != "holdout" => "no holdout runs",
        Some(_) if summary.as_ref().is_some_and(|s| !s.eligible) => "fails holdout",
        Some(p) => match baseline {
            None => "no baseline",
            Some(b) if p == b => "baseline kept",
            Some(b) if !finished.contains(b) => "no holdout runs",
            Some(_) if holdout_tasks.len() > 1000 => "over 1000 tasks",
            Some(b) => {
                let result = compare_with(
                    (b, &points(&judged_holdout, b)),
                    (p, &points(&judged_holdout, p)),
                    objective.as_str(),
                    CompareOpts {
                        noise,
                        family_alpha: 0.05,
                        test: QualityTest::Sign,
                        max_pass_drop: 0.0,
                    },
                );
                comparison = serde_json::to_value(&result)?;
                result.verdict
            }
        },
    };
    let figures = serde_json::to_value(&summary)?;
    let number = |key: &str, digits: usize| {
        figures[key]
            .as_f64()
            .map_or_else(|| "-".into(), |v| format!("{v:.digits$}"))
    };
    let mut line = format!(
        "{:<12} {:<20} {:<15} {:>5}% {:>11} {:>9}  {evidence}",
        category.name,
        pick.as_deref().unwrap_or("none"),
        verdict,
        figures["pass_rate"]
            .as_f64()
            .map_or_else(|| "-".into(), |v| format!("{:.0}", v * 100.)),
        number("mean_tokens", 0),
        number("p50_ms", 0),
    );
    if verdict == "holdout incomplete" {
        write!(
            line,
            "\n             holdout: {} of {} runs passed before it stopped",
            tried.iter().filter(|ok| **ok).count(),
            tried.len()
        )?;
    }
    if !incomplete.is_empty() {
        let names: Vec<&str> = incomplete.iter().copied().collect();
        write!(
            line,
            "\n             not ranked, training incomplete: {}",
            names.join(", ")
        )?;
    }
    let report = json!({
        "name": category.name,
        "objective": objective.as_str(),
        "baseline": category.baseline,
        "pick": pick,
        "verdict": verdict,
        "evidence": evidence,
        "holdout_runs": {"ran": tried.len(), "passed": tried.iter().filter(|ok| **ok).count()},
        "figures": figures,
        "comparison": comparison,
        "blocked": blocked,
        "incomplete": incomplete,
    });
    Ok(Judged {
        report,
        line,
        configs: ranked.iter().map(|c| (*c).to_owned()).collect(),
        setups: all
            .iter()
            .map(|r| {
                let setup = (r.model.clone(), r.prompt_hash.clone());
                (r.config.clone(), setup)
            })
            .collect(),
        tasks: train_tasks.len(),
        ranked_rows,
        objective,
    })
}

struct Standing {
    config: String,
    worst_pass: f64,
    distance: Option<f64>,
}

/// Names that stand for different setups in different categories.
fn mixed(judged: &[Judged]) -> BTreeSet<&str> {
    let mut first = BTreeMap::new();
    judged
        .iter()
        .flat_map(|j| &j.setups)
        .filter(|(config, setup)| *first.entry(config.as_str()).or_insert(*setup) != *setup)
        .map(|(config, _)| config.as_str())
        .collect()
}

/// Setups that ran every training task of every category.
fn overall(judged: &[Judged]) -> (Vec<Standing>, Vec<usize>) {
    let mut candidates: Option<BTreeSet<&str>> = None;
    for j in judged {
        let here: BTreeSet<&str> = j.configs.iter().map(String::as_str).collect();
        candidates = Some(match candidates {
            Some(old) => old.intersection(&here).copied().collect(),
            None => here,
        });
    }
    let other = mixed(judged);
    let mut candidates = candidates.unwrap_or_default();
    candidates.retain(|c| !other.contains(c));
    let shared_counts = judged.iter().map(|j| j.tasks).collect();
    if candidates.is_empty() {
        return (Vec::new(), shared_counts);
    }
    let tables: Vec<BTreeMap<&str, (f64, Option<f64>)>> = judged
        .iter()
        .map(|j| {
            let rows: Vec<&Observation> = j.ranked_rows.iter().collect();
            candidates
                .iter()
                .map(|&c| {
                    let own = points(&rows, c);
                    let pass: Vec<f64> = own.iter().map(|p| p.pass).collect();
                    (c, (mean(&pass).unwrap_or(0.), spend(&own, j.objective)))
                })
                .collect()
        })
        .collect();
    let mut standings: Vec<Standing> = candidates
        .iter()
        .map(|&c| {
            let worst_pass = tables.iter().map(|t| t[c].0).fold(1., f64::min);
            // Geometric mean of "times the best" over the categories.
            let distance = tables
                .iter()
                .map(|t| {
                    let best = t.values().filter_map(|v| v.1).reduce(f64::min)?;
                    let own = t[c].1?;
                    if own == best {
                        Some(0.)
                    } else {
                        (best > 0.).then(|| (own / best).ln())
                    }
                })
                .collect::<Option<Vec<f64>>>()
                .and_then(|logs| mean(&logs))
                .map(f64::exp);
            Standing {
                config: c.to_owned(),
                worst_pass,
                distance,
            }
        })
        .collect();
    standings.sort_by(|a, b| {
        b.worst_pass
            .total_cmp(&a.worst_pass)
            .then(
                a.distance
                    .unwrap_or(f64::INFINITY)
                    .total_cmp(&b.distance.unwrap_or(f64::INFINITY)),
            )
            .then(a.config.cmp(&b.config))
    });
    (standings, shared_counts)
}

pub(super) fn run(args: &ArgMatches) -> Result<()> {
    let path = text(args, "suite");
    let suite: Suite =
        serde_json::from_str(&super::read_file(path)?).context("invalid suite file")?;
    ensure!(
        !suite.categories.is_empty(),
        "the suite names no categories"
    );
    let names: BTreeSet<&str> = suite.categories.iter().map(|c| c.name.as_str()).collect();
    ensure!(
        names.len() == suite.categories.len(),
        "category names must be unique"
    );
    // Paths in the suite are relative to the suite file.
    let home = Path::new(path).parent().unwrap_or(Path::new("."));
    let near = |p: &str| home.join(p).to_string_lossy().into_owned();
    let health: Option<Health> = suite
        .health
        .as_deref()
        .map(|p| serde_json::from_str(&super::read_file(&near(p))?).context("invalid health file"))
        .transpose()?;

    let judged: Vec<Judged> = suite
        .categories
        .iter()
        .map(|c| judge(c, &near(&c.runs), health.as_ref()))
        .collect::<Result<_>>()?;
    let (standings, shared) = overall(&judged);

    let mut message = format!(
        "{:<12} {:<20} {:<15} {:>6} {:>11} {:>9}  evidence\n",
        "category", "pick", "verdict", "pass", "tokens", "p50_ms"
    );
    for j in &judged {
        writeln!(message, "{}", j.line)?;
    }
    let other = mixed(&judged);
    if !other.is_empty() {
        let names: Vec<&str> = other.iter().copied().collect();
        writeln!(
            message,
            "not ranked, one name for different setups: {}",
            names.join(", ")
        )?;
    }
    if standings.is_empty() {
        message.push_str(
            "No overall ranking: no allowed setup ran every training task in every category.\n",
        );
    } else {
        writeln!(
            message,
            "Overall (descriptive, {} training tasks per category): worst pass rate, then times the best",
            shared
                .iter()
                .map(ToString::to_string)
                .collect::<Vec<_>>()
                .join("/")
        )?;
        for (i, s) in standings.iter().enumerate() {
            writeln!(
                message,
                "{:>3}. {:<20} {:>5.0}%  {}",
                i + 1,
                s.config,
                s.worst_pass * 100.,
                s.distance
                    .map_or_else(|| "-".into(), |d| format!("{d:.2}x")),
            )?;
        }
    }
    let mut blocked: BTreeMap<String, Value> = BTreeMap::new();
    for j in &judged {
        if let Some(map) = j.report["blocked"].as_object() {
            blocked.extend(map.clone());
        }
    }
    for (config, why) in &blocked {
        writeln!(message, "blocked: {config} ({why})")?;
    }
    emit(
        args,
        "board",
        json!({
            "categories": judged.iter().map(|j| &j.report).collect::<Vec<_>>(),
            "overall": standings.iter().map(|s| json!({
                "config": s.config,
                "worst_pass_rate": s.worst_pass,
                "times_the_best": s.distance,
            })).collect::<Vec<_>>(),
            "shared_tasks": shared,
            "blocked": blocked,
            "mixed_setups": other,
        }),
        &message,
    )
}
