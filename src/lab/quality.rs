//! Evaluate finite, judged rankings. Missing judgments are treated as zero;
//! repeated IDs retain rank positions but never receive credit twice.
use super::{
    capture_measured, emit, number, read_file, required_number,
    stats::{median, percentile},
    text,
};
use crate::quantity::{byte, millisecond};
use anyhow::{ensure, Context, Result};
use clap::ArgMatches;
use serde::{Deserialize, Serialize};
use serde_json::json;
use std::borrow::Cow;
use std::collections::{BTreeMap, BTreeSet};
use std::fmt::Write;

type Judgments = BTreeMap<String, u8>;

#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
struct Hit {
    id: String,
    source: Option<String>,
    at_ms: Option<f64>,
    age_days: Option<f64>,
}

#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
struct Row<'a> {
    config: Cow<'a, str>,
    query: Cow<'a, str>,
    #[serde(default)]
    split: String,
    relevance: Cow<'a, Judgments>,
    results: Vec<Hit>,
    ms: f64,
    cpu_ms: Option<f64>,
    rss_bytes: Option<u64>,
}

#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
struct Plan {
    configs: Vec<Candidate>,
    queries: Vec<Query>,
}
#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
struct Candidate {
    name: String,
    argv: Vec<String>,
}
#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
struct Query {
    query: String,
    split: String,
    relevance: Judgments,
}

fn valid_judgments(j: &Judgments) -> bool {
    j.values().any(|g| *g > 0) && j.iter().all(|(id, g)| !id.trim().is_empty() && *g <= 3)
}

fn execute<'a>(plan: &'a Plan, split: &str, winner: Option<&str>) -> Result<Vec<Row<'a>>> {
    let mut captured = 0usize;
    let count = plan.configs.len();
    let mut rows = vec![];
    for (index, q) in plan.queries.iter().filter(|q| q.split == split).enumerate() {
        for j in 0..count {
            let c = &plan.configs[(index + j) % count];
            if winner.is_some_and(|w| w != c.name) {
                continue;
            }
            // Check growth before replacing a repeated placeholder with a large query.
            const TOKEN: &str = "{query}";
            let expanded = c
                .argv
                .iter()
                .map(|arg| {
                    let n = arg.matches(TOKEN).count();
                    (arg.len() - n * TOKEN.len()) as u64 + n as u64 * q.query.len() as u64
                })
                .sum::<u64>();
            ensure!(expanded <= 65536, "adapter arguments exceed 64 KiB");
            let argv = c
                .argv
                .iter()
                .map(|s| s.replace(TOKEN, &q.query))
                .collect::<Vec<_>>();
            let (bytes, m) =
                capture_measured(&argv).with_context(|| format!("failed adapter: {}", c.name))?;
            captured += bytes.len();
            ensure!(
                captured <= 32 * 1024 * 1024,
                "adapter output for {split} exceeds 32 MiB"
            );
            let results: Vec<Hit> = serde_json::from_slice(&bytes)
                .context("adapter must print a JSON array of hits")?;
            rows.push(Row {
                config: Cow::Borrowed(&c.name),
                query: Cow::Borrowed(&q.query),
                split: split.into(),
                relevance: Cow::Borrowed(&q.relevance),
                results,
                ms: m.time_wall_clock.get::<millisecond>(),
                cpu_ms: Some(m.time_cpu.get::<millisecond>()),
                rss_bytes: m.memory_peak_resident.map(|v| v.get::<byte>() as u64),
            });
        }
    }
    Ok(rows)
}

fn validate_plan(plan: &Plan) -> Result<()> {
    ensure!(
        (1..=64).contains(&plan.configs.len()) && plan.configs.len() * plan.queries.len() <= 10000,
        "invalid plan size"
    );
    let mut configs = BTreeSet::new();
    for c in &plan.configs {
        ensure!(
            !c.name.trim().is_empty()
                && configs.insert(&c.name)
                && c.argv
                    .first()
                    .is_some_and(|s| !s.is_empty() && !s.contains("{query}"))
                && c.argv.iter().skip(1).any(|s| s.contains("{query}")),
            "each candidate needs a distinct name, fixed executable and a {{query}} argument"
        );
    }
    let mut queries = BTreeSet::new();
    for q in &plan.queries {
        ensure!(
            matches!(q.split.as_str(), "train" | "holdout")
                && !q.query.trim().is_empty()
                && queries.insert(&q.query)
                && valid_judgments(&q.relevance),
            "invalid or overlapping plan queries"
        );
    }
    ensure!(
        plan.queries.iter().any(|q| q.split == "holdout")
            && plan.queries.iter().any(|q| q.split == "train"),
        "both train and holdout required"
    );
    Ok(())
}

#[derive(Debug, Serialize)]
struct Summary {
    config: String,
    queries: usize,
    precision_at_10: f64,
    recall_at_100: f64,
    ndcg_at_10: f64,
    duplicate_rate: f64,
    sources: Option<usize>,
    mean_age_days: Option<f64>,
    success_rate: f64,
    first_relevant_ms: Option<f64>,
    ms_per_relevant: Option<f64>,
    cpu_ms_per_relevant: Option<f64>,
    median_ms: f64,
    p95_ms: f64,
    peak_rss_bytes: Option<u64>,
}

fn gain(grade: u8, index: usize) -> f64 {
    ((1u32 << grade) - 1) as f64 / ((index + 2) as f64).log2()
}

fn average(values: &[f64]) -> Option<f64> {
    (!values.is_empty()).then(|| values.iter().sum::<f64>() / values.len() as f64)
}

fn summarize(name: &str, rows: &[&Row]) -> Result<Summary> {
    let mut top_ten_hits = 0usize;
    let mut recall = 0.;
    let mut ndcg = 0.;
    let mut duplicates = 0;
    let mut total = 0;
    let mut first = vec![];
    let mut ages = vec![];
    let mut sources = BTreeSet::new();
    let mut relevant_count = 0;
    let mut cpu = Some(0.);
    let mut rss = Some(0);
    let mut times = vec![];
    for r in rows {
        ensure!(
            valid_judgments(&r.relevance)
                && r.ms.is_finite()
                && r.ms >= 0.
                && r.cpu_ms.is_none_or(|x| x >= 0.),
            "expected nonnegative measurements, grades 0–3 and a positive judgment for {}",
            r.query
        );
        times.push(r.ms);
        cpu = cpu.zip(r.cpu_ms).map(|(x, y)| x + y);
        rss = rss.zip(r.rss_bytes).map(|(x, y)| std::cmp::max(x, y));
        let mut grades = r
            .relevance
            .values()
            .copied()
            .filter(|&g| g > 0)
            .collect::<Vec<_>>();
        grades.sort_unstable_by(|a, b| b.cmp(a));
        let ideal = grades
            .iter()
            .take(10)
            .enumerate()
            .map(|(i, &g)| gain(g, i))
            .sum::<f64>();
        let mut dcg = 0.;
        let mut hits = 0;
        let mut seen = BTreeSet::new();
        let mut first_ms: Option<f64> = None;
        for (i, h) in r.results.iter().enumerate() {
            ensure!(
                !h.id.trim().is_empty()
                    && h.at_ms.is_none_or(|at| (0.0..=r.ms).contains(&at))
                    && h.age_days.is_none_or(|v| v >= 0.),
                "invalid hit in {}",
                r.query
            );
            total += 1;
            if !seen.insert(&h.id) {
                duplicates += 1;
                continue;
            }
            if let Some(s) = &h.source {
                if !s.trim().is_empty() {
                    sources.insert(s);
                }
            }
            if let Some(a) = h.age_days {
                ages.push(a);
            }
            let grade = r.relevance.get(&h.id).copied().unwrap_or(0);
            if grade == 0 {
                continue;
            }
            let at = h.at_ms.unwrap_or(r.ms);
            first_ms = Some(first_ms.map_or(at, |v| v.min(at)));
            relevant_count += 1;
            if i < 100 {
                hits += 1;
            }
            if i < 10 {
                top_ten_hits += 1;
                dcg += gain(grade, i);
            }
        }
        if let Some(ms) = first_ms {
            first.push(ms);
        }
        recall += hits as f64 / grades.len() as f64;
        ndcg += dcg / ideal;
    }
    times.sort_unstable_by(f64::total_cmp);
    let n = rows.len() as f64;
    let per_hit = |ms: f64| (relevant_count > 0).then_some(ms / relevant_count as f64);
    Ok(Summary {
        config: name.into(),
        queries: rows.len(),
        precision_at_10: top_ten_hits as f64 / (10. * n),
        recall_at_100: recall / n,
        ndcg_at_10: ndcg / n,
        duplicate_rate: duplicates as f64 / total.max(1) as f64,
        sources: (!sources.is_empty()).then_some(sources.len()),
        mean_age_days: average(&ages),
        success_rate: first.len() as f64 / n,
        first_relevant_ms: average(&first),
        ms_per_relevant: per_hit(times.iter().sum()),
        cpu_ms_per_relevant: cpu.and_then(per_hit),
        median_ms: median(&times),
        p95_ms: percentile(&times, 95),
        peak_rss_bytes: rss,
    })
}

fn grouped(rows: &[Row]) -> Result<Vec<Summary>> {
    ensure!(!rows.is_empty(), "no observations to score");
    let mut by_config: BTreeMap<&str, Vec<&Row>> = BTreeMap::new();
    let mut judgments = BTreeMap::new();
    let mut pairs = BTreeSet::new();
    for r in rows {
        ensure!(
            !r.config.trim().is_empty()
                && !r.query.trim().is_empty()
                && pairs.insert((&r.config, &r.query)),
            "empty or duplicate configuration/query"
        );
        ensure!(
            judgments
                .insert(&r.query, &r.relevance)
                .is_none_or(|j| j == &r.relevance),
            "conflicting judgments for {}",
            r.query
        );
        by_config.entry(&r.config).or_default().push(r);
    }
    by_config
        .into_iter()
        .map(|(name, group)| {
            ensure!(
                group.len() == judgments.len(),
                "unequal query coverage for {name}"
            );
            summarize(name, &group)
        })
        .collect()
}

fn table(rows: &[Summary]) -> Result<String> {
    let mut s = String::from("      p50       p95    P@10   R@100  nDCG@10   config\n");
    for r in rows {
        writeln!(
            s,
            "{:>8.2} {:>9.2}   {:>5.2}   {:>5.2}    {:>5.2}   {}",
            r.median_ms, r.p95_ms, r.precision_at_10, r.recall_at_100, r.ndcg_at_10, r.config
        )?;
    }
    Ok(s)
}

pub(super) fn run(args: &ArgMatches, kind: &str) -> Result<()> {
    let data = read_file(text(args, "file"))?;
    let tune = kind == "tune";
    let recall = if tune {
        required_number(args, "min-recall", 1.)?
    } else {
        0.
    };
    let ndcg = if tune {
        required_number(args, "min-ndcg", 1.)?
    } else {
        0.
    };
    let p95 = if tune {
        number(args, "max-p95-ms", f64::MAX)?
    } else {
        None
    };
    let rss = if tune {
        number(args, "max-rss-mib", f64::MAX)?
    } else {
        None
    };
    let qualifies = |s: &Summary| {
        s.recall_at_100 >= recall
            && s.ndcg_at_10 >= ndcg
            && p95.is_none_or(|v| s.p95_ms <= v)
            && rss.is_none_or(|v| s.peak_rss_bytes.is_some_and(|m| m as f64 / 1048576. <= v))
    };
    let plan = if tune && args.get_flag("run") {
        let p: Plan = serde_json::from_str(&data)?;
        validate_plan(&p)?;
        Some(p)
    } else {
        None
    };
    let rows = if let Some(p) = &plan {
        execute(p, "train", None)?
    } else {
        data.lines()
            .enumerate()
            .map(|(i, line)| {
                serde_json::from_str::<Row>(line).with_context(|| format!("line {}", i + 1))
            })
            .collect::<Result<Vec<_>>>()?
    };
    if !tune {
        let scores = grouped(&rows)?;
        return emit(args, "score", json!({"scores":scores}), &table(&scores)?);
    }
    ensure!(
        rows.iter()
            .all(|r| matches!(r.split.as_str(), "train" | "holdout")),
        "tune requires train and holdout splits"
    );
    let (training, mut held): (Vec<_>, Vec<_>) = rows.into_iter().partition(|r| r.split == "train");
    let train = grouped(&training)?;
    let train_queries = training.iter().map(|r| &r.query).collect::<BTreeSet<_>>();
    ensure!(
        held.iter().all(|r| !train_queries.contains(&r.query)),
        "holdout overlaps training"
    );
    let winner = train.iter().filter(|r| qualifies(r)).min_by(|a, b| {
        a.median_ms
            .total_cmp(&b.median_ms)
            .then(a.p95_ms.total_cmp(&b.p95_ms))
            .then(
                a.peak_rss_bytes
                    .unwrap_or(u64::MAX)
                    .cmp(&b.peak_rss_bytes.unwrap_or(u64::MAX)),
            )
            .then(a.config.cmp(&b.config))
    });
    let mut message = table(&train)?;
    let mut validation = None;
    if let Some(w) = winner {
        if let Some(p) = &plan {
            held = execute(p, "holdout", Some(&w.config))?;
        }
        let candidates = grouped(&held)?;
        validation = Some(
            candidates
                .into_iter()
                .find(|r| r.config == w.config)
                .context("selected candidate missing on holdout")?,
        );
    }
    let passed = validation.as_ref().is_some_and(qualifies);
    let selected = winner.map(|s| s.config.as_str());
    writeln!(
        message,
        "train pick: {}   holdout: {}",
        selected.unwrap_or("none"),
        if passed { "pass" } else { "not accepted" }
    )?;
    emit(
        args,
        "tune",
        json!({"train":train,"selected":selected,"holdout":validation,"accepted":passed,
        "constraints":{"min_recall":recall,"min_ndcg":ndcg,"max_p95_ms":p95,"max_rss_mib":rss}}),
        &message,
    )?;
    ensure!(passed, "no validated configuration; do not promote");
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn duplicates_consume_rank_but_add_no_credit() {
        let row:Row=serde_json::from_value(json!({"query":"q","config":"A","ms":80,
            "relevance":{"x":3,"y":1,"z":0},"results":[{"id":"x","at_ms":5},{"id":"x"},{"id":"y"}]})).unwrap();
        let s = summarize("A", &[&row]).unwrap();
        assert_eq!(
            (s.precision_at_10, s.recall_at_100, s.duplicate_rate),
            (0.2, 1., 1. / 3.)
        );
        assert!((s.ndcg_at_10 - 7.5 / (7. + 1. / 3f64.log2())).abs() < 1e-8);
        assert_eq!(
            (s.first_relevant_ms, s.ms_per_relevant, s.peak_rss_bytes),
            (Some(5.), Some(40.), None)
        );
    }
}
