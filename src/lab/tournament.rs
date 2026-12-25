//! Knockout search for a better agent setup. Weak setups leave after few tasks,
//! the survivor meets the baseline on tasks nobody was selected on, and only a
//! supported gain makes it the new champion.
use super::{
    agent_compare::{compare_with, known, CompareOpts, Figure, Point, QualityTest},
    agent_tune::{
        format_table, grouped_with, points, run_eval_with, Baseline, ConfigSummary, Constraints,
        Objective, Observation, RunId, ScoreMethod,
    },
    arena::{self, Config, Job, Plan, Setup, Task, MAX_CONFIGS},
    emit,
    import::fingerprint,
    integer, number, required_number, text,
};
use anyhow::{bail, ensure, Context, Result};
use clap::ArgMatches;
use serde::{Deserialize, Serialize};
use serde_json::{json, Value};
use std::collections::{BTreeMap, BTreeSet};
use std::fmt::Write as _;
use std::fs::{File, OpenOptions};
use std::io::{BufRead, BufReader, Seek, SeekFrom, Write};
use std::path::{Path, PathBuf};
use std::sync::Mutex;
use std::time::Duration;

/// Stop when this many runs in a row broke: more likely an outage than a bad setup.
const OUTAGE: usize = 3;

#[derive(Debug, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
struct Champion {
    schema: String,
    champion: Config,
    prompt_hash: String,
    history: Vec<Value>,
}

type Key = (String, String, u64);

struct Ledger {
    file: File,
    path: String,
    rows: BTreeMap<Key, Observation>,
    checks: BTreeMap<Key, String>,
    /// Rows found in the file that this run has not needed yet.
    old: BTreeSet<Key>,
    reused: usize,
    executed: usize,
    broken: usize,
    pending: Vec<Observation>,
    spent: f64,
    unpriced: bool,
}

impl Ledger {
    /// An existing file is continued. A line cut off by a crash is dropped.
    fn open(path: &str) -> Result<Self> {
        let mut file = OpenOptions::new()
            .create(true)
            .truncate(false)
            .read(true)
            .write(true)
            .open(path)
            .with_context(|| format!("cannot open {path}"))?;
        ensure!(file.metadata()?.is_file(), "--out must be a regular file");
        file.try_lock()
            .context("another tournament writes to this file")?;
        let mut rows = BTreeMap::new();
        let mut reader = BufReader::new(&mut file);
        let (mut line, mut offset, mut n) = (Vec::new(), 0u64, 0);
        loop {
            line.clear();
            let read = reader.read_until(b'\n', &mut line)?;
            if read == 0 {
                break;
            }
            n += 1;
            if !line.ends_with(b"\n") {
                break;
            }
            let row: Observation = serde_json::from_slice(&line)
                .with_context(|| format!("{path} line {n} is not a tournament row"))?;
            let Some(RunId::Number(run)) = row.run else {
                bail!("{path} line {n} has no run number; use a new file for --out");
            };
            rows.insert((row.config.clone(), row.task_id.clone(), run), row);
            offset += read as u64;
        }
        drop(reader);
        file.set_len(offset)?;
        file.seek(SeekFrom::Start(offset))?;
        Ok(Self {
            file,
            path: path.into(),
            old: rows.keys().cloned().collect(),
            rows,
            checks: BTreeMap::new(),
            reused: 0,
            executed: 0,
            broken: 0,
            pending: Vec::new(),
            spent: 0.,
            unpriced: false,
        })
    }

    fn append(&mut self, row: Observation) -> Result<()> {
        let mut line = serde_json::to_vec(&row)?;
        line.push(b'\n');
        self.file.write_all(&line)?;
        self.file.sync_data()?;
        if let Some(RunId::Number(run)) = row.run {
            self.rows
                .insert((row.config.clone(), row.task_id.clone(), run), row);
        }
        Ok(())
    }

    fn record(&mut self, outcome: arena::Outcome) -> Result<()> {
        self.executed += 1;
        self.spent += outcome.row.cost_usd.unwrap_or(0.);
        self.unpriced |= outcome.row.cost_usd.is_none();
        let row = outcome.row;
        if let Some(RunId::Number(run)) = row.run {
            let key = (row.config.clone(), row.task_id.clone(), run);
            self.checks.insert(key, outcome.check_tail);
        }
        let Some(why) = outcome.broken else {
            self.broken = 0;
            for held in std::mem::take(&mut self.pending) {
                self.append(held)?;
            }
            return self.append(row);
        };
        self.broken += 1;
        // Written once another run works again. An outage must not count as failure.
        self.pending.push(row);
        ensure!(
            self.broken < OUTAGE,
            "{OUTAGE} runs in a row broke; they were not recorded. Last one: {why}"
        );
        Ok(())
    }

    /// Rows of these setups on these tasks, in the split of the current plan.
    fn select(&self, configs: &[&str], tasks: &[&Task], repeats: u64) -> Vec<Observation> {
        let mut out = Vec::new();
        for c in configs {
            for t in tasks {
                for run in 1..=repeats {
                    if let Some(row) = self.rows.get(&((*c).into(), t.id.clone(), run)) {
                        let mut row = row.clone();
                        row.split = t.split.clone();
                        out.push(row);
                    }
                }
            }
        }
        out
    }
}

struct Limits {
    jobs: usize,
    repeats: u64,
    timeout: Duration,
    max_runs: Option<usize>,
    budget_usd: Option<f64>,
}

struct Arena<'a> {
    home: &'a Path,
    limits: Limits,
    task_hashes: BTreeMap<String, String>,
    ledger: Ledger,
}

impl Arena<'_> {
    /// Run what the ledger does not have yet. Setups alternate on each task.
    fn play(&mut self, setups: &[&Setup], tasks: &[&Task]) -> Result<()> {
        let mut jobs = Vec::new();
        for (i, task) in tasks.iter().enumerate() {
            for run in 1..=self.limits.repeats {
                for setup in super::race::order(setups.len(), i + run as usize).map(|s| setups[s]) {
                    let key = (setup.config.name.clone(), task.id.clone(), run);
                    if self.ledger.rows.contains_key(&key) {
                        self.ledger.reused += usize::from(self.ledger.old.remove(&key));
                        continue;
                    }
                    jobs.push(Job {
                        setup,
                        task,
                        task_hash: &self.task_hashes[&task.id],
                        run,
                    });
                }
            }
        }
        let next = Mutex::new((jobs.iter(), None::<anyhow::Error>));
        let ledger = Mutex::new(&mut self.ledger);
        let (home, limits) = (self.home, &self.limits);
        std::thread::scope(|scope| {
            for _ in 0..limits.jobs.min(jobs.len()) {
                scope.spawn(|| loop {
                    let job = {
                        let mut state = lock(&next);
                        if state.1.is_some() {
                            return;
                        }
                        let Some(job) = state.0.next() else { return };
                        if let Err(e) = affordable(&lock(&ledger), limits) {
                            state.1 = Some(e);
                            return;
                        }
                        job
                    };
                    let result = arena::run(job, home, limits.timeout).and_then(|outcome| {
                        let mut ledger = lock(&ledger);
                        progress(&ledger, &outcome.row);
                        ledger.record(outcome)
                    });
                    if let Err(e) = result {
                        lock(&next).1.get_or_insert(e.context(format!(
                            "setup '{}', task '{}'",
                            job.setup.config.name, job.task.id
                        )));
                    }
                });
            }
        });
        let error = next.into_inner().unwrap_or_else(|e| e.into_inner()).1;
        if let Some(e) = error {
            let path = &self.ledger.path;
            return Err(e.context(format!(
                "stopped after {} runs; finished runs are in {path}, the same command continues",
                self.ledger.executed
            )));
        }
        // Nothing worked afterwards to flush them, but the outage limit was not reached.
        for held in std::mem::take(&mut self.ledger.pending) {
            self.ledger.append(held)?;
        }
        Ok(())
    }
}

fn lock<T>(m: &Mutex<T>) -> std::sync::MutexGuard<'_, T> {
    m.lock().unwrap_or_else(|e| e.into_inner())
}

fn affordable(ledger: &Ledger, limits: &Limits) -> Result<()> {
    ensure!(
        limits.max_runs.is_none_or(|n| ledger.executed < n),
        "--max-runs is reached"
    );
    if let Some(budget) = limits.budget_usd {
        ensure!(
            !ledger.unpriced,
            "--budget-usd needs agents that report their cost"
        );
        ensure!(
            ledger.spent < budget,
            "--budget-usd is reached (${:.2} spent)",
            ledger.spent
        );
    }
    Ok(())
}

fn progress(ledger: &Ledger, row: &Observation) {
    eprintln!(
        "  run {:>3}  {}  {:>8.1}s  {}  ·  {}",
        ledger.executed + 1,
        if row.accepted { "pass" } else { "fail" },
        row.ms / 1000.,
        row.config,
        row.task_id
    );
}

#[derive(Debug, Serialize)]
struct Rung {
    tasks: usize,
    setups: Vec<ConfigSummary>,
    dropped: Vec<String>,
}

fn count(n: usize) -> String {
    format!("{n} challenger{}", if n == 1 { "" } else { "s" })
}

/// How many training tasks each round uses and how many challengers enter it.
fn schedule(challengers: usize, tasks: usize) -> Vec<(usize, usize)> {
    let mut left = challengers;
    let halvings = usize::BITS - challengers.saturating_sub(1).leading_zeros();
    let mut n = tasks.div_ceil(1 << halvings.min(16)).max(tasks.min(2));
    let mut rounds = Vec::new();
    loop {
        if left <= 1 {
            rounds.push((left, tasks));
            return rounds;
        }
        rounds.push((left, n));
        left = left.div_ceil(2);
        n = (2 * n).min(tasks);
    }
}

/// Best first. Setups that miss a gate follow, the most reliable ones ahead.
fn rank(rows: &mut [ConfigSummary]) {
    rows.sort_by(|a, b| {
        b.eligible
            .cmp(&a.eligible)
            .then(if a.eligible {
                a.score
                    .unwrap_or(f64::INFINITY)
                    .total_cmp(&b.score.unwrap_or(f64::INFINITY))
            } else {
                b.pass_rate.total_cmp(&a.pass_rate)
            })
            .then(a.config.cmp(&b.config))
    });
}

struct Rules {
    objective: Objective,
    score_method: ScoreMethod,
    test: QualityTest,
    max_pass_drop: f64,
    constraints: Constraints,
    /// None: at least as reliable as the baseline on the same training tasks.
    min_pass_rate: Option<f64>,
    noise_pct: f64,
    alpha: f64,
}

impl Rules {
    fn gate(&self, baseline: &str, rows: &[&Observation]) -> Constraints {
        let own = points(rows, baseline);
        let pass = own.iter().map(|p| p.pass).sum::<f64>() / own.len().max(1) as f64;
        Constraints {
            min_pass_rate: self.min_pass_rate.unwrap_or(pass),
            ..self.constraints.clone()
        }
    }

    /// Could the challenger still win if every open task went perfectly for it?
    fn hopeless(&self, base: &[Point], cand: &[Point], open: usize) -> bool {
        let all = || base.iter().chain(cand);
        let scored = all().all(|p| p.score.is_some());
        let cost = known(all().map(|p| p.cost)).is_some();
        let tokens = known(all().map(|p| p.tokens)).is_some();
        let point = |good: bool| {
            let low = if good { 0. } else { 1. };
            let figure = |known: bool| {
                if known {
                    Figure::Known(low)
                } else {
                    Figure::Unknown
                }
            };
            Point {
                pass: 1. - low,
                score: scored.then_some(1. - low),
                cost: figure(cost),
                tokens: figure(tokens),
                ms: low,
            }
        };
        let extend = |known: &[Point], add: Point| {
            let mut v = known.to_vec();
            v.resize(known.len() + open, add);
            v
        };
        let best = compare_with(
            ("", &extend(base, point(false))),
            ("", &extend(cand, point(true))),
            self.objective.as_str(),
            CompareOpts {
                noise: self.noise_pct,
                family_alpha: self.alpha,
                test: self.test,
                max_pass_drop: self.max_pass_drop,
            },
        );
        best.verdict != "improved"
    }
}

struct Match {
    report: Value,
    log: String,
    winner: Option<Config>,
    /// Training rows, for the next proposal.
    train: Vec<Observation>,
}

fn compete(
    arena: &mut Arena,
    rules: &Rules,
    baseline: &Setup,
    challengers: &[Setup],
    train: &[&Task],
    holdout: &[&Task],
) -> Result<Match> {
    let base = baseline.config.name.as_str();
    let mut log = String::new();
    let mut rungs = Vec::new();
    let mut field: Vec<&Setup> = challengers.iter().collect();
    let repeats = arena.limits.repeats;
    for (_, n) in schedule(challengers.len(), train.len()) {
        eprintln!(
            "{} and the baseline on {n} training tasks",
            count(field.len())
        );
        let mut setups = vec![baseline];
        setups.extend(&field);
        arena.play(&setups, &train[..n])?;
        let names: Vec<&str> = setups.iter().map(|s| s.config.name.as_str()).collect();
        let rows = arena.ledger.select(&names, &train[..n], repeats);
        let refs: Vec<&Observation> = rows.iter().collect();
        let mut table = grouped_with(
            &refs,
            &rules.gate(base, &refs),
            rules.objective,
            rules.score_method,
        )?;
        rank(&mut table);
        let keep = if field.len() > 1 {
            field.len().div_ceil(2)
        } else {
            1
        };
        let order: Vec<&str> = table
            .iter()
            .map(|s| s.config.as_str())
            .filter(|c| *c != base)
            .collect();
        let dropped: Vec<String> = order.iter().skip(keep).map(|s| (*s).to_owned()).collect();
        writeln!(log, "Round {}  ·  {n} training tasks", rungs.len() + 1)?;
        log.push_str(&format_table(&table)?);
        if !dropped.is_empty() {
            writeln!(log, "out: {}", dropped.join(", "))?;
        }
        log.push('\n');
        field.retain(|s| order[..keep.min(order.len())].contains(&s.config.name.as_str()));
        rungs.push(Rung {
            tasks: n,
            setups: table,
            dropped,
        });
    }
    let finalist = field.first().context("no challenger left")?;
    let name = finalist.config.name.as_str();
    let rows = arena.ledger.select(&[base, name], train, repeats);
    let refs: Vec<&Observation> = rows.iter().collect();
    let gate = rules.gate(base, &refs);
    let picked = run_eval_with(&rows, &gate, rules.objective, None, rules.score_method)?.selected;
    let mut all = Vec::new();
    for s in challengers.iter().chain([baseline]) {
        all.extend(arena.ledger.select(&[&s.config.name], train, repeats));
    }
    if picked.as_deref() != Some(name) {
        writeln!(
            log,
            "{base} stays: no challenger beat it in training. Holdout untouched."
        )?;
        return Ok(Match {
            report: json!({"baseline":base,"rounds":rungs,"finalist":name,"holdout":null,
                "comparison":null,"stopped_early":false,"accepted":false}),
            log,
            winner: None,
            train: all,
        });
    }
    eprintln!(
        "final: {name} against {base} on {} holdout tasks",
        holdout.len()
    );
    let mut played = 0;
    let mut hopeless = false;
    let step = arena.limits.jobs.div_ceil(2).max(1);
    while played < holdout.len() && !hopeless {
        let end = (played + step).min(holdout.len());
        arena.play(&[baseline, finalist], &holdout[played..end])?;
        played = end;
        let rows = arena
            .ledger
            .select(&[base, name], &holdout[..played], repeats);
        let refs: Vec<&Observation> = rows.iter().collect();
        hopeless = played < holdout.len()
            && rules.hopeless(
                &points(&refs, base),
                &points(&refs, name),
                holdout.len() - played,
            );
    }
    let mut rows = rows;
    rows.extend(
        arena
            .ledger
            .select(&[base, name], &holdout[..played], repeats),
    );
    // The training gate decided who may enter. Here the paired comparison decides.
    let gate = Constraints {
        min_pass_rate: rules.min_pass_rate.unwrap_or(0.),
        ..gate
    };
    let rule = Baseline {
        config: base,
        noise_pct: rules.noise_pct,
        tuning_cost_usd: None,
        alpha: rules.alpha,
        test: rules.test,
        max_pass_drop: rules.max_pass_drop,
    };
    // Selection is repeated on training rows only; it must name the finalist again.
    let eval = run_eval_with(
        &rows,
        &gate,
        rules.objective,
        Some(rule),
        rules.score_method,
    )?;
    let accepted = eval.accepted && !hopeless && eval.selected.as_deref() == Some(name);
    if let Some(c) = &eval.comparison {
        write!(log, "Final{}", c.describe()?)?;
    }
    if hopeless {
        writeln!(
            log,
            "stopped after {played} of {} holdout tasks: {name} could no longer win",
            holdout.len()
        )?;
    }
    writeln!(
        log,
        "{}",
        if accepted {
            format!("new champion: {name}")
        } else {
            format!("{base} stays")
        }
    )?;
    Ok(Match {
        report: json!({"baseline":base,"rounds":rungs,"finalist":name,"holdout":eval.holdout,
            "comparison":eval.comparison,"stopped_early":hopeless,"accepted":accepted}),
        log,
        winner: accepted.then(|| finalist.config.clone()),
        train: all,
    })
}

fn load_champion(path: &str) -> Result<Option<Champion>> {
    if !Path::new(path).try_exists()? {
        return Ok(None);
    }
    let c: Champion = serde_json::from_str(&super::read_file(path)?)
        .with_context(|| format!("{path} is not a champion file"))?;
    ensure!(
        c.schema == "superfine/champion/1",
        "unknown champion file version in {path}"
    );
    Ok(Some(c))
}

fn save_champion(path: &str, champion: &Champion) -> Result<()> {
    let target = PathBuf::from(path);
    let mut temp = target.clone().into_os_string();
    temp.push(format!(".{}.tmp", std::process::id()));
    let mut f = File::create_new(&temp)?;
    serde_json::to_writer_pretty(&mut f, champion)?;
    writeln!(f)?;
    f.sync_all()?;
    std::fs::rename(&temp, &target).with_context(|| format!("cannot replace {path}"))
}

fn proposal_input(
    arena: &Arena,
    champion: &Config,
    m: &Match,
    generation: u64,
    archive: &[Value],
) -> Value {
    let results: Vec<Value> = m
        .train
        .iter()
        .map(|o| {
            let run = match o.run {
                Some(RunId::Number(n)) => n,
                _ => 0,
            };
            let key = (o.config.clone(), o.task_id.clone(), run);
            json!({"config":o.config,"task_id":o.task_id,"accepted":o.accepted,"score":o.score,
                "ms":o.ms,"total_tokens":o.total_tokens,"cost_usd":o.cost_usd,
                "check":arena.ledger.checks.get(&key)})
        })
        .collect();
    json!({"generation":generation,"champion":champion,"training":results,"archive":archive})
}

pub(super) fn run(args: &ArgMatches) -> Result<()> {
    let objective = Objective::parse(text(args, "objective"))?;
    let holdout_pct = integer(args, "holdout-pct") as u64;
    let (mut plan, home) = Plan::load(text(args, "plan"), holdout_pct)?;
    let generations = integer(args, "generations") as u64;
    ensure!(
        generations == 1 || plan.propose.is_some(),
        "--generations needs a propose command in the plan"
    );
    let learn = args.get_one::<String>("learn");
    let patience = integer(args, "patience");
    let champion = learn.map(|p| load_champion(p)).transpose()?.flatten();
    let mut archive: Vec<Value> = champion
        .as_ref()
        .map_or_else(Vec::new, |c| c.history.clone());
    if let Some(c) = &champion {
        match plan.configs.iter().find(|p| p.name == c.champion.name) {
            Some(same) => ensure!(
                arena::config_hash(same, &home)? == c.prompt_hash,
                "'{}' differs from the saved champion of that name; rename it",
                same.name
            ),
            None => plan.configs.push(c.champion.clone()),
        }
        plan.baseline = c.champion.name.clone();
    }
    let mut baseline = plan
        .configs
        .iter()
        .find(|c| c.name == plan.baseline)
        .with_context(|| format!("baseline '{}' is not among the configs", plan.baseline))?
        .clone();
    let mut field: Vec<Config> = plan
        .configs
        .iter()
        .filter(|c| c.name != baseline.name)
        .cloned()
        .collect();
    ensure!(
        field.len() < MAX_CONFIGS,
        "at most {MAX_CONFIGS} setups per tournament"
    );
    ensure!(
        !field.is_empty() || plan.propose.is_some(),
        "nothing to compare: add configs, a grid or a propose command"
    );
    // A fixed shuffle: early rounds should not depend on how the plan is sorted.
    let side = |split: &str| {
        let mut v: Vec<&Task> = plan.tasks.iter().filter(|t| t.split == split).collect();
        v.sort_by_key(|t| fingerprint(&[b"order", t.id.as_bytes()]));
        v
    };
    let (train, holdout) = (side("train"), side("holdout"));
    let repeats = integer(args, "runs") as u64;
    // The baseline plays every round, too.
    let rounds = schedule(field.len(), train.len());
    let mut worst = 0;
    let mut before = 0;
    for (left, n) in &rounds {
        worst += (left + 1) * (n - before);
        before = *n;
    }
    worst = (worst + 2 * holdout.len()) * repeats as usize;
    let full = (field.len() + 1) * plan.tasks.len() * repeats as usize;
    if args.get_flag("dry-run") {
        let mut s = format!(
            "{} against {}  ·  {} training and {} holdout tasks\n",
            count(field.len()),
            baseline.name,
            train.len(),
            holdout.len()
        );
        for (i, (left, n)) in rounds.iter().enumerate() {
            writeln!(
                s,
                "  round {}: {} on {n} training tasks",
                i + 1,
                count(*left)
            )?;
        }
        writeln!(
            s,
            "at most {worst} runs per generation; every setup on every task would take {full}"
        )?;
        return emit(
            args,
            "tournament",
            json!({"dry_run":true,"max_runs":worst,"full_grid_runs":full,
                "rounds":rounds.iter().map(|(c, t)| json!({"challengers":c,"tasks":t})).collect::<Vec<_>>()}),
            &s,
        );
    }
    let mut task_hashes = BTreeMap::new();
    for t in &plan.tasks {
        task_hashes.insert(t.id.clone(), arena::task_hash(t, &home)?);
    }
    let ledger = Ledger::open(text(args, "out"))?;
    for row in ledger.rows.values() {
        ensure!(
            task_hashes
                .get(&row.task_id)
                .is_none_or(|h| row.task_hash.as_ref() == Some(h)),
            "task '{}' changed since {} was written; rename the task or start a new file",
            row.task_id,
            ledger.path
        );
    }
    let mut arena = Arena {
        home: &home,
        limits: Limits {
            jobs: integer(args, "jobs"),
            repeats,
            timeout: Duration::from_millis(integer(args, "timeout-ms") as u64),
            max_runs: args.get_one::<u64>("max-runs").map(|n| *n as usize),
            budget_usd: number(args, "budget-usd", f64::MAX)?,
        },
        task_hashes,
        ledger,
    };
    let rules = Rules {
        objective,
        score_method: ScoreMethod::parse(text(args, "score-method"))?,
        test: QualityTest::parse(text(args, "test"))?,
        max_pass_drop: required_number(args, "max-pass-drop", 1.0)?,
        constraints: Constraints::from_args(args, 0.)?,
        min_pass_rate: number(args, "min-pass-rate", 1.0)?,
        noise_pct: required_number(args, "noise-pct", 100.0)?,
        // Every generation looks at the same holdout, so they share the error budget.
        alpha: 0.05 / generations as f64,
    };
    let seat = |arena: &Arena, c: &Config| -> Result<String> {
        let hash = arena::config_hash(c, &home)?;
        let known = arena.ledger.rows.values().find(|r| r.config == c.name);
        ensure!(
            known.is_none_or(|r| r.prompt_hash.as_deref() == Some(hash.as_str())),
            "setup '{}' changed since {} was written; rename it or start a new file",
            c.name,
            arena.ledger.path
        );
        Ok(hash)
    };
    let mut message = String::new();
    let mut reports = Vec::new();
    let mut changed = false;
    let mut since_gain = 0usize;
    let mut stopped = "generations";
    for generation in 1..=generations {
        if generation > 1 || field.is_empty() {
            let command = plan.propose.as_ref().context("missing propose command")?;
            let input = match reports.last() {
                Some((_, m)) => proposal_input(&arena, &baseline, m, generation, &archive),
                None => {
                    json!({"generation":generation,"champion":baseline,"training":[],"archive":archive})
                }
            };
            field = arena::propose(command, &home, &input, arena.limits.timeout)?;
            ensure!(!field.is_empty(), "propose returned no setup");
            ensure!(
                field.len() < MAX_CONFIGS,
                "propose returned too many setups"
            );
            for (i, c) in field.iter().enumerate() {
                ensure!(
                    c.name != baseline.name && field[..i].iter().all(|o| o.name != c.name),
                    "propose must give every setup a new name, got '{}'",
                    c.name
                );
            }
        }
        let base = Setup {
            hash: seat(&arena, &baseline)?,
            config: &baseline,
        };
        let challengers = field
            .iter()
            .map(|config| {
                Ok(Setup {
                    hash: seat(&arena, config)?,
                    config,
                })
            })
            .collect::<Result<Vec<_>>>()?;
        if generations > 1 {
            writeln!(message, "Generation {generation}")?;
        }
        let result = compete(&mut arena, &rules, &base, &challengers, &train, &holdout)?;
        message.push_str(&result.log);
        message.push('\n');
        let winner = result.winner.clone();
        let r = &result.report;
        archive.push(
            json!({"at":humantime::format_rfc3339_seconds(std::time::SystemTime::now()).to_string(),
            "generation":generation,"baseline":r["baseline"],"finalist":r["finalist"],
            "accepted":r["accepted"],"objective":objective.as_str(),
            "changes":r["comparison"]["changes"]}),
        );
        if let Some(path) = learn {
            let new = winner.clone().unwrap_or_else(|| baseline.clone());
            let next = Champion {
                schema: "superfine/champion/1".into(),
                prompt_hash: arena::config_hash(&new, &home)?,
                champion: new,
                history: archive.clone(),
            };
            save_champion(path, &next)?;
        }
        let gained = winner.is_some();
        reports.push((generation, result));
        if let Some(w) = winner {
            baseline = w;
            changed = true;
        }
        since_gain = if gained { 0 } else { since_gain + 1 };
        if patience > 0 && since_gain >= patience && generation < generations {
            stopped = "plateau";
            break;
        }
    }
    let l = &arena.ledger;
    write!(message, "{} runs", l.executed)?;
    if l.reused > 0 {
        write!(message, ", {} reused", l.reused)?;
    }
    if l.spent > 0. {
        write!(message, ", ${:.4} spent", l.spent)?;
    }
    if generations == 1 {
        write!(message, "; every setup on every task would take {full}")?;
    }
    writeln!(message, "\nrows: {}  (also valid for agent-tune)", l.path)?;
    let generations: Vec<Value> = reports.into_iter().map(|(_, m)| m.report).collect();
    let accepted_changes = generations
        .iter()
        .filter(|g| g["accepted"].as_bool() == Some(true))
        .count();
    let tokens_spent: u64 = l.rows.values().filter_map(|r| r.total_tokens).sum();
    let tokens_unknown = l.rows.values().filter(|r| r.total_tokens.is_none()).count();
    let tokens_per_accepted =
        (accepted_changes > 0).then_some(tokens_spent as f64 / accepted_changes as f64);
    emit(
        args,
        "tournament",
        json!({"objective":objective.as_str(),"champion":baseline.name,"accepted":changed,
            "generations":generations,"generations_run":generations.len(),"stopped":stopped,
            "archive":archive,"alpha":rules.alpha,"noise_pct":rules.noise_pct,
            "runs":{"executed":l.executed,"reused":l.reused,"full_grid":full},
            "yield":{"tokens_spent":tokens_spent,"tokens_unknown":tokens_unknown,
                "accepted_changes":accepted_changes,"tokens_per_accepted":tokens_per_accepted},
            "spent_usd":(!l.unpriced).then_some(l.spent)}),
        &message,
    )?;
    ensure!(changed, "the baseline stays; do not promote");
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn schedules_end_with_one_finalist_on_all_tasks() {
        assert_eq!(schedule(1, 10), [(1, 10)]);
        assert_eq!(schedule(8, 16), [(8, 2), (4, 4), (2, 8), (1, 16)]);
        assert_eq!(schedule(5, 3), [(5, 2), (3, 3), (2, 3), (1, 3)]);
        for c in 1..=63 {
            for t in 1..=40 {
                let s = schedule(c, t);
                assert_eq!(s[s.len() - 1], (1, t));
                assert!(s.windows(2).all(|w| w[0].1 <= w[1].1 && w[0].0 > w[1].0));
            }
        }
    }
}
