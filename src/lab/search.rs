//! Find a faster set of options for one command. Candidates are proposed by
//! successive halving or by Rustuna; every value is a paired change against the
//! baseline, and the winner has to repeat its gain in fresh rounds.
use super::{
    direct, emit, engines,
    import::fingerprint,
    integer, number,
    phases::{load, load_note, observe, Probe},
    race::order,
    read_input, required_number,
    stats::{
        describe, describe_sequential, median, spent, verdict, Sequential, SEQUENTIAL_THRESHOLD,
    },
    text, watch, words, LIMIT,
};
use anyhow::{bail, ensure, Context, Result};
use clap::ArgMatches;
use serde::{Deserialize, Serialize};
use serde_json::{json, Map, Value};
use std::collections::{BTreeMap, BTreeSet};
use std::fmt::Write as _;
use std::fs::{File, OpenOptions};
use std::io::{BufRead, BufReader, Read, Seek, SeekFrom, Write};
use std::path::Path;
use std::process::{Child, ChildStdin, ChildStdout, Command, Stdio};

const MAX_GRID: usize = 256;

/// Planned looks of the confirmation as (rounds, alpha). The final interval is the one
/// at 5% and rarely spends all of it; an early look at half the rounds gets the unused
/// rest, so both together stay within 5% (union bound).
fn confirm_plan(rounds: usize) -> Vec<(usize, f64)> {
    let half = rounds.div_ceil(2);
    let unused = spent(rounds, 0.05).map_or(0., |used| 0.05 - used);
    if half < rounds && spent(half, unused).is_some() {
        vec![(half, unused), (rounds, 0.05)]
    } else {
        vec![(rounds, 0.05)]
    }
}

struct Param {
    name: String,
    values: Vec<String>,
    kind: &'static str,
}

fn infer_kind(values: &[String]) -> &'static str {
    if values.iter().any(|v| v.is_empty()) {
        return "categorical";
    }
    let ints: Option<Vec<i64>> = values.iter().map(|v| v.parse::<i64>().ok()).collect();
    if let Some(nums) = ints {
        let asc = nums.windows(2).all(|w| w[0] < w[1]);
        let desc = nums.windows(2).all(|w| w[0] > w[1]);
        if asc || desc {
            return "int";
        }
    }
    let floats: Option<Vec<f64>> = values
        .iter()
        .map(|v| v.parse::<f64>().ok().filter(|x| x.is_finite()))
        .collect();
    if let Some(nums) = floats {
        let asc = nums.windows(2).all(|w| w[0] < w[1]);
        let desc = nums.windows(2).all(|w| w[0] > w[1]);
        if asc || desc {
            return "ordinal";
        }
    }
    "categorical"
}

type Choice = Vec<usize>;

fn parse_params<'a>(
    raw: impl Iterator<Item = &'a String>,
    template: &[String],
) -> Result<Vec<Param>> {
    let mut params = Vec::<Param>::new();
    for item in raw {
        let (name, values) = item
            .split_once('=')
            .with_context(|| format!("expected NAME=V1,V2, got '{item}'"))?;
        let values: Vec<_> = values.split(',').map(str::to_owned).collect();
        ensure!(
            values.len() >= 2 && (1..values.len()).all(|i| !values[..i].contains(&values[i])),
            "--param {name} needs at least two different values"
        );
        ensure!(
            params.iter().all(|p| p.name != name),
            "--param {name} is given twice"
        );
        let slot = format!("{{{name}}}");
        ensure!(
            template.iter().any(|t| t.contains(&slot)),
            "the command does not use {slot}"
        );
        let kind = infer_kind(&values);
        params.push(Param {
            name: name.into(),
            values,
            kind,
        });
    }
    ensure!(!params.is_empty(), "expected at least one --param");
    Ok(params)
}

/// An empty value drops an argument that consists of nothing but its slot.
fn fill(template: &[String], params: &[Param], choice: &[usize]) -> Vec<String> {
    let slots: Vec<String> = params.iter().map(|p| format!("{{{}}}", p.name)).collect();
    template
        .iter()
        .filter_map(|token| {
            let mut out = String::with_capacity(token.len());
            let mut rest = token.as_str();
            // One pass, so a value that looks like a slot stays as it is.
            'scan: while !rest.is_empty() {
                for ((slot, p), i) in slots.iter().zip(params).zip(choice) {
                    if let Some(tail) = rest.strip_prefix(slot.as_str()) {
                        out.push_str(&p.values[*i]);
                        rest = tail;
                        continue 'scan;
                    }
                }
                let c = rest.chars().next().unwrap_or_default();
                out.push(c);
                rest = &rest[c.len_utf8()..];
            }
            (!out.is_empty() || token.is_empty()).then_some(out)
        })
        .collect()
}

fn grid(params: &[Param]) -> Vec<Choice> {
    params.iter().fold(vec![vec![]], |all, p| {
        all.iter()
            .flat_map(|c| {
                (0..p.values.len()).map(move |i| {
                    let mut c = c.clone();
                    c.push(i);
                    c
                })
            })
            .collect()
    })
}

fn label(params: &[Param], choice: &[usize]) -> Map<String, Value> {
    params
        .iter()
        .zip(choice)
        .map(|(p, i)| (p.name.clone(), json!(p.values[*i])))
        .collect()
}

fn readable(params: &[Param], choice: &[usize]) -> String {
    params
        .iter()
        .zip(choice)
        .map(|(p, i)| format!("{}={}", p.name, p.values[*i]))
        .collect::<Vec<_>>()
        .join(" ")
}

fn percent(log_ratio: f64) -> f64 {
    100. * (log_ratio.exp() - 1.)
}

#[derive(Serialize, Deserialize)]
struct StateHeader {
    schema: String,
    key: String,
}

#[derive(Serialize, Deserialize)]
struct StateRow {
    choice: Choice,
    ratios: Option<Vec<f64>>,
}

struct StateLog {
    file: File,
}

type StateEntries = BTreeMap<Choice, Option<Vec<f64>>>;

impl StateLog {
    fn open(path: &str, key: &str) -> Result<(Self, StateEntries)> {
        let mut file = OpenOptions::new()
            .create(true)
            .truncate(false)
            .read(true)
            .write(true)
            .open(path)
            .with_context(|| format!("cannot open state file {path}"))?;
        ensure!(file.metadata()?.is_file(), "--state must be a regular file");
        file.try_lock()
            .context("another search holds this state file")?;
        let mut cached = BTreeMap::new();
        let len = file.metadata()?.len();
        if len == 0 {
            let header = StateHeader {
                schema: "superfine/search-state/1".into(),
                key: key.into(),
            };
            let mut line = serde_json::to_vec(&header)?;
            line.push(b'\n');
            file.write_all(&line)?;
            file.sync_data()?;
            return Ok((Self { file }, cached));
        }
        let mut reader = BufReader::new(&mut file);
        let mut buf = Vec::new();
        let n = reader.read_until(b'\n', &mut buf)?;
        ensure!(n > 0 && buf.ends_with(b"\n"), "invalid search state header");
        let header: StateHeader =
            serde_json::from_slice(&buf).context("corrupt search state header")?;
        ensure!(
            header.schema == "superfine/search-state/1" && header.key == key,
            "search state key changed; choose another --state file"
        );
        let mut offset = n as u64;
        loop {
            buf.clear();
            let read = reader.read_until(b'\n', &mut buf)?;
            if read == 0 {
                break;
            }
            if !buf.ends_with(b"\n") {
                reader.get_mut().set_len(offset)?;
                break;
            }
            let row: StateRow =
                serde_json::from_slice(&buf).context("corrupt search state record")?;
            cached.insert(row.choice, row.ratios);
            offset += read as u64;
        }
        drop(reader);
        file.seek(SeekFrom::Start(offset))?;
        Ok((Self { file }, cached))
    }

    fn record(&mut self, choice: &Choice, ratios: &Option<Vec<f64>>) -> Result<()> {
        let mut line = serde_json::to_vec(&StateRow {
            choice: choice.clone(),
            ratios: ratios.clone(),
        })?;
        line.push(b'\n');
        self.file.write_all(&line)?;
        self.file.sync_data()?;
        Ok(())
    }
}

#[derive(Clone, Copy, PartialEq)]
enum Metric {
    Wall,
    Cpu,
    Memory,
}

impl Metric {
    fn name(self) -> &'static str {
        match self {
            Self::Wall => "wall",
            Self::Cpu => "cpu",
            Self::Memory => "memory",
        }
    }
}

struct Check {
    same_output: bool,
    command: Option<Vec<String>>,
    min_pass_rate: f64,
}

impl Check {
    fn on(&self) -> bool {
        self.same_output || self.command.is_some()
    }
}

/// Stdout of one successful run, for the quality check.
fn output(argv: &[String], dir: Option<&Path>) -> Result<Vec<u8>> {
    let mut cmd = direct(argv);
    if let Some(dir) = dir {
        cmd.current_dir(dir);
    }
    let mut child = cmd.stdout(Stdio::piped()).spawn()?;
    let mut out = Vec::new();
    child
        .stdout
        .take()
        .context("missing stdout")?
        .take(LIMIT + 1)
        .read_to_end(&mut out)?;
    if out.len() as u64 > LIMIT {
        let _ = child.kill();
        let _ = child.wait();
        bail!("output exceeds {LIMIT} bytes");
    }
    let status = child.wait()?;
    ensure!(status.success(), "command failed: {status}");
    Ok(out)
}

/// The check command reads the candidate's stdout; exit status 0 accepts it.
fn judge(check: &[String], out: &[u8], input: &str, dir: Option<&Path>) -> Result<bool> {
    let mut cmd = direct(check);
    if let Some(dir) = dir {
        cmd.current_dir(dir);
    }
    let mut child = cmd
        .stdin(Stdio::piped())
        .env("SUPERFINE_INPUT", input)
        .spawn()
        .with_context(|| format!("could not run --check-cmd {}", check[0]))?;
    // A check may stop reading early; only its exit status counts.
    let _ = child
        .stdin
        .take()
        .context("missing check stdin")?
        .write_all(out);
    Ok(child.wait()?.success())
}

struct Bench<'a> {
    template: Vec<String>,
    params: &'a [Param],
    probe: Probe,
    goal: &'a str,
    metric: Metric,
    /// Lines substituted for {input}; one empty line when no input file is given.
    inputs: Vec<String>,
    check: Check,
    build: Option<Vec<String>>,
    built: BTreeSet<Choice>,
    max_rss_mib: Option<f64>,
    /// Baseline stdout per input, for --check.
    expected: Vec<Vec<u8>>,
    /// Log ratios to the baseline of the same round; None marks a rejected choice.
    ratios: BTreeMap<Choice, Option<Vec<f64>>>,
    executions: usize,
    reused: usize,
    state: Option<StateLog>,
}

impl Bench<'_> {
    fn argv(&self, choice: &[usize]) -> Vec<String> {
        fill(&self.template, self.params, choice)
    }

    fn argv_for(&self, choice: &[usize], input: &str) -> Vec<String> {
        let mut argv = self.argv(choice);
        if !input.is_empty() {
            for token in &mut argv {
                *token = token.replace("{input}", input);
            }
        }
        argv
    }

    fn ensure_built(&mut self, choice: &[usize]) -> Result<()> {
        let Some(build) = &self.build else {
            return Ok(());
        };
        if self.built.contains(choice) {
            return Ok(());
        }
        let argv = fill(build, self.params, choice);
        let mut cmd = direct(&argv);
        if let Some(dir) = &self.probe.dir {
            cmd.current_dir(dir);
        }
        let status = cmd
            .status()
            .with_context(|| format!("could not run --build {}", argv[0]))?;
        ensure!(status.success(), "--build failed: {status}");
        self.built.insert(choice.to_vec());
        Ok(())
    }

    /// One measurement covers every input: times add up, memory takes the peak.
    fn once(&mut self, choice: &[usize]) -> Result<f64> {
        self.ensure_built(choice)?;
        let mut total = 0f64;
        for input in self.inputs.clone() {
            self.executions += 1;
            let trace = observe(&self.argv_for(choice, &input), &self.probe)?;
            let rss = trace.rss_bytes.map(|b| b as f64 / 1_048_576.);
            if let Some(cap) = self.max_rss_mib {
                let used = rss.context("peak memory is unavailable")?;
                ensure!(
                    used <= cap,
                    "peak memory {used:.1} MiB exceeds --max-rss-mib"
                );
            }
            let point = trace
                .at(self.goal)
                .with_context(|| format!("'{}' was not reached", self.goal))?;
            match self.metric {
                Metric::Wall => total += point.ms,
                Metric::Cpu => total += point.cpu_ms.context("CPU time is unavailable")?,
                Metric::Memory => total = total.max(rss.context("peak memory is unavailable")?),
            }
        }
        ensure!(total > 0., "measured value is not positive");
        Ok(total)
    }

    /// Runs the baseline once per input and remembers what --check compares against.
    fn reference(&mut self, base: &Choice) -> Result<()> {
        if !self.check.on() {
            return Ok(());
        }
        self.ensure_built(base)?;
        self.expected.clear();
        if self.check.same_output {
            for input in self.inputs.clone() {
                self.executions += 1;
                let out = output(&self.argv_for(base, &input), self.probe.dir.as_deref())
                    .context("the baseline failed")?;
                self.expected.push(out);
            }
        } else {
            ensure!(self.passes(base)?, "the baseline fails --check-cmd");
        }
        Ok(())
    }

    /// Does the choice reach the required share of accepted inputs?
    fn passes(&mut self, choice: &Choice) -> Result<bool> {
        if !self.check.on() {
            return Ok(true);
        }
        if self.ensure_built(choice).is_err() {
            return Ok(false);
        }
        let mut good = 0usize;
        for (i, input) in self.inputs.clone().iter().enumerate() {
            self.executions += 1;
            let dir = self.probe.dir.as_deref();
            let Ok(out) = output(&self.argv_for(choice, input), dir) else {
                continue;
            };
            let accepted = match &self.check.command {
                Some(check) => judge(check, &out, input, dir)?,
                None => self.expected.get(i) == Some(&out),
            };
            good += usize::from(accepted);
        }
        Ok(good as f64 >= self.check.min_pass_rate * self.inputs.len() as f64)
    }

    fn admit(&mut self, choice: &Choice) -> bool {
        if let Some(known) = self.ratios.get(choice) {
            return known.is_some();
        }
        // A check command that cannot start was already reported for the baseline.
        let fits = self.ensure_built(choice).is_ok() && self.passes(choice).unwrap_or(false);
        self.ratios.insert(choice.clone(), fits.then(Vec::new));
        if !fits {
            if let Some(log) = &mut self.state {
                let _ = log.record(choice, &None);
            }
        }
        fits
    }

    /// Rounds of baseline and candidates in balanced order. A failing candidate is
    /// rejected; a failing baseline ends the search.
    fn rounds(&mut self, base: &Choice, choices: &[Choice], rounds: usize) -> Result<()> {
        let mut pending = Vec::new();
        for c in choices {
            let have = self
                .ratios
                .get(c)
                .and_then(|v| v.as_ref())
                .map_or(0, Vec::len);
            if have < rounds && self.ratios.get(c).is_some_and(Option::is_some) {
                pending.push(c.clone());
            } else if have >= rounds {
                self.reused += 1;
            }
        }
        if pending.is_empty() {
            return Ok(());
        }
        let need = pending
            .iter()
            .map(|c| {
                let have = self
                    .ratios
                    .get(c)
                    .and_then(|v| v.as_ref())
                    .map_or(0, Vec::len);
                rounds.saturating_sub(have)
            })
            .max()
            .unwrap_or(0);
        for round in 0..need {
            let mut values = vec![None; pending.len() + 1];
            for slot in order(pending.len() + 1, round) {
                if slot == 0 {
                    values[0] = Some(self.once(base).context("the baseline failed")?);
                } else {
                    let c = &pending[slot - 1];
                    let have = self
                        .ratios
                        .get(c)
                        .and_then(|v| v.as_ref())
                        .map_or(0, Vec::len);
                    if self.ratios[c].is_some() && have < rounds {
                        values[slot] = self.once(c).ok();
                    }
                }
            }
            let reference = values[0].context("missing baseline")?;
            for (choice, value) in pending.iter().zip(&values[1..]) {
                let entry = self.ratios.get_mut(choice).context("unknown candidate")?;
                let have = entry.as_ref().map_or(rounds, Vec::len);
                if have >= rounds {
                    continue;
                }
                match (entry.as_mut(), value) {
                    (Some(list), Some(v)) => list.push((v / reference).ln()),
                    _ => *entry = None,
                }
            }
        }
        if let Some(log) = &mut self.state {
            for choice in &pending {
                if let Some(val) = self.ratios.get(choice) {
                    log.record(choice, val)?;
                }
            }
        }
        Ok(())
    }

    fn value(&self, choice: &Choice) -> Option<f64> {
        let mut v = self.ratios.get(choice)?.clone()?;
        v.sort_unstable_by(f64::total_cmp);
        (!v.is_empty()).then(|| median(&v))
    }

    fn best(&self) -> Option<Choice> {
        self.ratios
            .keys()
            .filter_map(|c| Some((c, self.value(c)?)))
            .min_by(|a, b| a.1.total_cmp(&b.1))
            .map(|(c, _)| c.clone())
    }

    fn rejected(&self) -> usize {
        self.ratios.values().filter(|v| v.is_none()).count()
    }
}

/// What a search found: the choice to confirm and what mattered along the way.
type Found = (Option<Choice>, Option<Value>);

/// The last survivor wins. A dropped candidate can look better on its few runs, by luck.
fn halve(bench: &mut Bench, base: &Choice, runs: usize, log: &mut String) -> Result<Found> {
    let size: usize = bench.params.iter().map(|p| p.values.len()).product();
    ensure!(
        size <= MAX_GRID,
        "{size} combinations exceed {MAX_GRID}; use --engine rustuna"
    );
    let mut field: Vec<_> = grid(bench.params)
        .into_iter()
        .filter(|c| c != base)
        .collect();
    field.retain(|c| bench.admit(c));
    let mut rounds = runs;
    let mut effects = None;
    loop {
        bench.rounds(base, &field, rounds)?;
        field.retain(|c| bench.value(c).is_some());
        if effects.is_none() {
            effects = Some(effect_of_each_value(bench, base, &field));
        }
        field.sort_by(|a, b| {
            let of = |c| bench.value(c).unwrap_or(f64::INFINITY);
            of(a).total_cmp(&of(b))
        });
        let Some(first) = field.first() else {
            return Ok((None, effects));
        };
        writeln!(
            log,
            "  {:>3} left  ·  {rounds:>3} rounds  ·  {:+6.1}%  {}",
            field.len(),
            percent(bench.value(first).unwrap_or(0.)),
            readable(bench.params, first)
        )?;
        field.truncate(field.len().div_ceil(2));
        if field.len() == 1 {
            return Ok((field.pop(), effects));
        }
        rounds *= 2;
    }
}

/// Median change per value while all combinations were still in the field.
fn effect_of_each_value(bench: &Bench, base: &Choice, field: &[Choice]) -> Value {
    let mut out = Map::new();
    for (k, p) in bench.params.iter().enumerate() {
        let mut values = Map::new();
        for (i, name) in p.values.iter().enumerate() {
            let mut v: Vec<f64> = field
                .iter()
                .filter(|c| c[k] == i)
                .filter_map(|c| bench.value(c))
                .chain((base[k] == i).then_some(0.))
                .collect();
            v.sort_unstable_by(f64::total_cmp);
            if !v.is_empty() {
                values.insert(name.clone(), json!(percent(median(&v))));
            }
        }
        out.insert(p.name.clone(), Value::Object(values));
    }
    Value::Object(out)
}

struct Rustuna {
    child: Child,
    input: ChildStdin,
    output: BufReader<ChildStdout>,
}

impl Rustuna {
    fn start(params: &[Param], seed: u64, sampler: &str) -> Result<Self> {
        let python = engines::ready_python("rustuna")?;
        let mut child = Command::new(python)
            .args(["-I", "-c", include_str!("rustuna_worker.py")])
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .spawn()
            .context("could not start Rustuna")?;
        let input = child.stdin.take().context("missing engine stdin")?;
        let output = BufReader::new(child.stdout.take().context("missing engine stdout")?);
        let mut engine = Self {
            child,
            input,
            output,
        };
        let sizes: Vec<_> = params
            .iter()
            .map(|p| (&p.name, p.values.len(), p.kind))
            .collect();
        writeln!(
            engine.input,
            "{}",
            json!({"seed":seed,"sampler":sampler,"params":sizes})
        )?;
        Ok(engine)
    }

    fn send(&mut self, message: Value) -> Result<Value> {
        writeln!(self.input, "{message}").context("Rustuna stopped")?;
        self.input.flush()?;
        let mut line = String::new();
        self.output.read_line(&mut line)?;
        serde_json::from_str(&line).context("Rustuna sent no valid answer")
    }
}

impl Drop for Rustuna {
    fn drop(&mut self) {
        let _ = self.child.kill();
        let _ = self.child.wait();
    }
}

fn ask_rustuna(
    bench: &mut Bench,
    base: &Choice,
    runs: usize,
    trials: usize,
    seed: u64,
    sampler: &str,
    log: &mut String,
) -> Result<(Option<Choice>, Option<Value>, Option<String>)> {
    let mut engine = Rustuna::start(bench.params, seed, sampler)?;
    // Replay previously checkpointed evaluations in one roundtrip so resumed studies keep history.
    let replayed: Vec<Value> = bench
        .ratios
        .keys()
        .map(|c| {
            let v = bench.value(c);
            json!({"choice":c,"value":v})
        })
        .collect();
    if !replayed.is_empty() {
        engine.send(json!({"op":"replay_batch","items":replayed}))?;
    }
    let mut best = bench
        .best()
        .and_then(|c| bench.value(&c))
        .unwrap_or(f64::INFINITY);
    let max_dups = (bench.params.len() * 8).max(16);
    let mut dups = 0usize;
    let mut new_trials = 0usize;
    while new_trials < trials {
        let answer = engine.send(json!({"op":"ask"}))?;
        let choice = bench
            .params
            .iter()
            .map(|p| {
                let i = answer[&p.name].as_u64().context("missing parameter")? as usize;
                ensure!(i < p.values.len(), "Rustuna proposed an unknown value");
                Ok(i)
            })
            .collect::<Result<Choice>>()?;
        let already = choice == *base || bench.ratios.contains_key(&choice);
        let value = if choice == *base {
            Some(0.)
        } else {
            if bench.admit(&choice) {
                bench.rounds(base, std::slice::from_ref(&choice), runs)?;
            }
            bench.value(&choice)
        };
        if already {
            dups += 1;
            engine.send(json!({"op":"tell","value":value}))?;
            if dups >= max_dups {
                break;
            }
            continue;
        }
        dups = 0;
        new_trials += 1;
        if let Some(v) = value.filter(|v| *v < best) {
            best = v;
            writeln!(
                log,
                "  trial {new_trials:>3}  ·  {:+6.1}%  {}",
                percent(v),
                readable(bench.params, &choice)
            )?;
        }
        engine.send(json!({"op":"tell","value":value}))?;
    }
    let raw_importance = engine.send(json!({"op":"importance"}))?;
    let imp_error = raw_importance["error"].as_str().map(str::to_owned);
    let importance = if raw_importance.get("values").is_some() {
        raw_importance["values"].clone()
    } else {
        raw_importance
    };
    Ok((bench.best(), Some(importance), imp_error))
}

pub(super) fn run(args: &ArgMatches) -> Result<()> {
    let template = words(text(args, "template"))?;
    let build = args
        .get_one::<String>("build")
        .map(|c| words(c))
        .transpose()?;
    let used: Vec<String> = template
        .iter()
        .chain(build.iter().flatten())
        .cloned()
        .collect();
    let params = parse_params(
        args.get_many::<String>("param").into_iter().flatten(),
        &used,
    )?;
    let lines = |key: &str| -> Result<Vec<String>> {
        let Some(path) = args.get_one::<String>(key) else {
            return Ok(Vec::new());
        };
        let found: Vec<String> = read_input(path)?
            .lines()
            .filter(|l| !l.is_empty())
            .map(str::to_owned)
            .collect();
        ensure!(!found.is_empty(), "--{key} has no lines");
        Ok(found)
    };
    let train = lines("input")?;
    let holdout = lines("holdout")?;
    let uses_input = template.iter().any(|t| t.contains("{input}"));
    if train.is_empty() {
        ensure!(holdout.is_empty(), "--holdout needs --input");
    } else {
        ensure!(uses_input, "the command does not use {{input}}");
        ensure!(
            params.iter().all(|p| p.name != "input"),
            "--param input is reserved by --input"
        );
        ensure!(
            holdout.iter().all(|l| !train.contains(l)),
            "--holdout lines must not appear in --input"
        );
    }
    let check = Check {
        same_output: args.get_flag("check"),
        command: args
            .get_one::<String>("check-cmd")
            .map(|c| words(c))
            .transpose()?,
        min_pass_rate: required_number(args, "min-pass-rate", 1.)?,
    };
    ensure!(
        check.on() || check.min_pass_rate == 1.,
        "--min-pass-rate needs --check or --check-cmd"
    );
    let max_rss_mib = number(args, "max-rss-mib", 1e9)?;
    let probe = Probe::from_args(args)?;
    let goal = text(args, "goal");
    ensure!(
        probe.knows(goal),
        "--goal '{goal}' is not measured; declare it with --mark"
    );
    let metric = match text(args, "metric") {
        "cpu" => Metric::Cpu,
        "memory" => Metric::Memory,
        _ => Metric::Wall,
    };
    let cpu = metric == Metric::Cpu;
    ensure!(
        !cpu || (cfg!(unix) && goal != "settled" && goal != "spawned"),
        "CPU time is unavailable for this goal"
    );
    let requested_engine = text(args, "engine");
    let engine = if requested_engine == "optuna" {
        "rustuna"
    } else {
        requested_engine
    };
    let sampler = text(args, "sampler");
    let sequential = args.get_flag("sequential");
    let seed = *args.get_one::<u64>("seed").unwrap_or(&0);
    let runs = integer(args, "runs");
    let confirm = integer(args, "confirm");
    let noise = required_number(args, "noise-pct", 100.)?;
    let base: Choice = vec![0; params.len()];
    let host = load();
    let (state, cached) = match args.get_one::<String>("state") {
        Some(path) => {
            let mut identity = json!({
                "template": template,
                "params": params.iter().map(|p| (&p.name, &p.values)).collect::<Vec<_>>(),
                "goal": goal,
                "cpu": cpu,
                "check": check.same_output,
                "engine": engine,
                "sampler": sampler,
                "seed": seed,
            });
            // Added only when used, so earlier state files stay valid.
            if !train.is_empty() {
                identity["inputs"] = json!(train);
            }
            if check.command.is_some() || check.min_pass_rate != 1. {
                identity["check_cmd"] = json!([check.command, check.min_pass_rate]);
            }
            if build.is_some() || max_rss_mib.is_some() || metric == Metric::Memory {
                identity["limits"] = json!([build, max_rss_mib, metric.name()]);
            }
            let key_bytes = serde_json::to_vec(&identity)?;
            let key = format!("{:016x}", fingerprint(&[&key_bytes]));
            let (log, cached) = StateLog::open(path, &key)?;
            (Some(log), cached)
        }
        None => (None, BTreeMap::new()),
    };
    let mut bench = Bench {
        template,
        params: &params,
        probe,
        goal,
        metric,
        inputs: if train.is_empty() {
            vec![String::new()]
        } else {
            train.clone()
        },
        check,
        build,
        built: BTreeSet::new(),
        max_rss_mib,
        expected: Vec::new(),
        ratios: cached,
        executions: 0,
        reused: 0,
        state,
    };
    bench.reference(&base)?;
    let mut message = format!(
        "baseline: {}\ngoal: {goal}, {}  ·  engine: {engine}{}\n{}\n",
        readable(&params, &base),
        match metric {
            Metric::Wall => "wall time",
            Metric::Cpu => "CPU time",
            Metric::Memory => "peak memory",
        },
        if engine == "rustuna" {
            format!(" ({sampler})")
        } else {
            String::new()
        },
        load_note(host)
    );
    let mut importance_error = None;
    let (found, insight) = match engine {
        "halving" => halve(&mut bench, &base, runs, &mut message)?,
        "rustuna" => {
            let (f, imp, err) = ask_rustuna(
                &mut bench,
                &base,
                runs,
                integer(args, "trials"),
                seed,
                sampler,
                &mut message,
            )?;
            importance_error = err;
            (f, imp)
        }
        _ => bail!("unknown engine"),
    };
    let winner = found.filter(|c| bench.value(c).is_some_and(|v| v < 0.));
    let mut proof = None;
    let mut seq_e_value: Option<f64> = None;
    let plan = confirm_plan(confirm);
    // Inputs the search never saw decide whether the winner holds.
    let mut holdout_passed = None;
    if let (Some(choice), false) = (&winner, holdout.is_empty()) {
        bench.inputs = holdout.clone();
        bench.reference(&base)?;
        holdout_passed = Some(bench.passes(choice)?);
    }
    if let Some(choice) = winner.as_ref().filter(|_| holdout_passed != Some(false)) {
        // Fresh rounds: the search picked this value because it looked good.
        let mut values = Vec::with_capacity(confirm);
        let change_pct = |[a, b]: [f64; 2]| 100. * (b / a - 1.);
        let mut test = Sequential::default();
        let mut result = None;
        for round in 0..confirm {
            let mut pair = [0f64; 2];
            for slot in order(2, round) {
                pair[slot] = bench
                    .once(if slot == 0 { &base } else { choice })
                    .context("confirmation failed")?;
            }
            values.push(pair);
            // Only materialize the full distribution at a reporting look.
            let deltas = || values.iter().copied().map(change_pct).collect();
            if sequential {
                let (decision, e_val) = test.observe(change_pct(pair), noise);
                if values.len() == confirm || matches!(decision, "faster" | "slower") {
                    seq_e_value = Some(e_val);
                    let change = describe_sequential(deltas());
                    result = Some((change, decision));
                    break;
                }
                continue;
            }
            let Some(&(_, alpha)) = plan.iter().find(|(at, _)| *at == values.len()) else {
                continue;
            };
            let change = describe(deltas(), alpha);
            let decision = verdict(change.median_ci, noise);
            // A clear result at the early look needs no further rounds.
            if values.len() == confirm || matches!(decision, "faster" | "slower") {
                result = Some((change, decision));
                break;
            }
        }
        let (change, decision) = result.context("confirmation did not reach a planned look")?;
        let of = |i: usize| describe(values.iter().map(|v| v[i]).collect(), 0.05).median;
        proof = Some((of(0), of(1), change, decision));
    }
    let confirmed = proof.as_ref().map_or(0, |p| p.2.count);
    let accepted = proof.as_ref().is_some_and(|p| p.3 == "faster");
    if let Some(Value::Object(map)) = &insight {
        writeln!(
            message,
            "\n{}",
            if engine == "rustuna" {
                "importance of each option"
            } else {
                "median change by value, first rung"
            }
        )?;
        for (name, v) in map {
            let line = match v {
                Value::Object(values) => values
                    .iter()
                    .map(|(k, v)| {
                        let shown = if k.is_empty() { "(empty)" } else { k };
                        format!("{shown} {:+.1}%", v.as_f64().unwrap_or(0.))
                    })
                    .collect::<Vec<_>>()
                    .join("   "),
                v => format!("{:.0}%", 100. * v.as_f64().unwrap_or(0.)),
            };
            writeln!(message, "  {name}: {line}")?;
        }
    }
    let unit = if metric == Metric::Memory {
        "MiB"
    } else {
        "ms"
    };
    match (&winner, &proof) {
        (Some(choice), Some((old, new, change, decision))) => {
            let interval = change.median_ci.map_or_else(
                || "interval unavailable".into(),
                |[l, h]| {
                    let kind = if sequential {
                        "confidence sequence"
                    } else if plan.len() > 1 {
                        "family CI"
                    } else {
                        "CI"
                    };
                    format!("95% {kind} {l:+.1}..{h:+.1}%")
                },
            );
            let rounds = if let Some(e) = seq_e_value {
                format!("{confirmed} of {confirm} fresh rounds (sequential, e={e:.3e}, threshold {SEQUENTIAL_THRESHOLD})")
            } else if confirmed < confirm {
                format!("{confirmed} of {confirm} fresh rounds (clear at the early look)")
            } else {
                format!("{confirm} fresh rounds")
            };
            write!(
                message,
                "\nwinner: {}\nconfirmed on {rounds}: {old:.1} → {new:.1} {unit}  ·  {:+.1}%  ·  {interval}  ·  {decision}",
                readable(&params, choice), change.median
            )?;
            if accepted {
                write!(
                    message,
                    "\n  {}",
                    shell_words::join(bench.argv(choice).iter().map(String::as_str))
                )?;
            }
        }
        (Some(choice), None) => write!(
            message,
            "\nwinner: {}\nrejected: it fails the check on the holdout inputs",
            readable(&params, choice)
        )?,
        _ => message.push_str("\nno candidate beat the baseline"),
    }
    let (tried, rejected) = (bench.ratios.len(), bench.rejected());
    write!(
        message,
        "\n{tried} candidates  ·  {rejected} rejected  ·  {} executions",
        bench.executions
    )?;
    emit(
        args,
        "search",
        json!({"engine":engine,"sampler":if engine == "rustuna" { Some(sampler) } else { None },
        "goal":goal,"metric":metric.name(),"unit":unit,
        "inputs":train.len(),"holdout":holdout.len(),"holdout_passed":holdout_passed,
        "baseline":label(&params, &base),"candidates":tried,"rejected":rejected,
        "executions":bench.executions,"reused":bench.reused,"noise_pct":noise,
        "load":host.map(|(l, cpus)| json!({"one_minute":l,"cpus":cpus})),
        "host":json!({
            "cpu_model": watch::cpu_model(),
            "cpus": host.map(|(_, c)| c),
            "one_minute": host.map(|(l, _)| l),
        }),
        "effects":insight.as_ref().filter(|_| engine == "halving"),
        "importance":insight.as_ref().filter(|_| engine == "rustuna"),
        "importance_error":importance_error,
        "winner":winner.as_ref().map(|c| label(&params, c)),
        "winner_command":winner.as_ref().filter(|_| accepted).map(|c| bench.argv(c)),
        "confirmation":proof.map(|(old, new, change, decision)| json!({"rounds":confirmed,
            "method":if sequential { "e-value" } else { "fixed-early-look" },
            "e_value":seq_e_value,
            "e_threshold":sequential.then_some(SEQUENTIAL_THRESHOLD),
            "interval_method":if sequential { "confidence-sequence" } else { "planned-looks" },
            "planned_rounds":confirm,
            "planned_looks":if sequential { (1..=confirm).collect::<Vec<_>>() } else { plan.iter().map(|(at, _)| *at).collect::<Vec<_>>() },
            "alpha_per_look":if sequential { vec![0.05; confirm] } else { plan.iter().map(|(_, alpha)| *alpha).collect::<Vec<_>>() },
            "stopped":if confirmed < confirm { "early" } else { "planned" },
            "baseline_ms":(unit == "ms").then_some(old),"winner_ms":(unit == "ms").then_some(new),
            "baseline_mib":(unit == "MiB").then_some(old),"winner_mib":(unit == "MiB").then_some(new),"change_pct":change,"verdict":decision})),
        "accepted":accepted}),
        &message,
    )?;
    ensure!(accepted, "no confirmed improvement; keep the baseline");
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_early_look_only_spends_what_the_final_interval_leaves_unused() {
        // Too little is left for an interval at half the rounds: one look, as before.
        for rounds in [6, 10, 12, 17] {
            assert_eq!(confirm_plan(rounds), vec![(rounds, 0.05)]);
        }
        // 20 rounds spend 4.14% at the end; ten rounds can decide with the rest.
        let plan = confirm_plan(20);
        assert_eq!(plan.len(), 2);
        assert_eq!((plan[0].0, plan[1]), (10, (20, 0.05)));
        assert!((plan[0].1 - 0.008611).abs() < 1e-6);
        let mut early = 0;
        for rounds in 6..=1000 {
            let plan = confirm_plan(rounds);
            assert_eq!(plan.last(), Some(&(rounds, 0.05)));
            if let [(half, alpha), _] = plan[..] {
                early += 1;
                assert_eq!(half, rounds.div_ceil(2));
                let total = spent(half, alpha).unwrap() + spent(rounds, 0.05).unwrap();
                assert!(total <= 0.05 + 1e-12, "{}: {}", rounds, total);
            }
        }
        assert_eq!(early, 988);
    }

    fn strings(v: &[&str]) -> Vec<String> {
        v.iter().map(|s| s.to_string()).collect()
    }

    #[test]
    fn slots_are_filled_once_and_empty_values_drop_the_argument() {
        let template = strings(&["env", "A={a}", "tool", "{b}", "{other}"]);
        let raw = strings(&["a={b},x", "b=,--fast"]);
        let params = parse_params(raw.iter(), &template).unwrap();
        assert_eq!(
            fill(&template, &params, &[0, 0]),
            strings(&["env", "A={b}", "tool", "{other}"])
        );
        assert_eq!(
            fill(&template, &params, &[1, 1]),
            strings(&["env", "A=x", "tool", "--fast", "{other}"])
        );
        assert_eq!(grid(&params).len(), 4);
        assert_eq!(infer_kind(&strings(&["1", "2", "4", "8"])), "int");
        assert_eq!(infer_kind(&strings(&["0.1", "0.5", "1.0"])), "ordinal");
        assert_eq!(infer_kind(&strings(&["4", "1", "8"])), "categorical");
        assert_eq!(infer_kind(&strings(&["", "--no-mmap"])), "categorical");
        for bad in [&["a=1"][..], &["a=1,1"], &["zz=1,2"], &["a=1,2", "a=3,4"]] {
            assert!(parse_params(strings(bad).iter(), &template).is_err());
        }
    }
}
