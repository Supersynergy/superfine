//! Find a faster set of options for one command. Candidates are proposed by
//! successive halving or by Rustuna; every value is a paired change against the
//! baseline, and the winner has to repeat its gain in fresh rounds.
use super::{
    capture, emit, engines, integer,
    phases::{load, load_note, observe, Probe},
    race::order,
    required_number,
    stats::{describe, median, spent, verdict},
    text, words,
};
use anyhow::{bail, ensure, Context, Result};
use clap::ArgMatches;
use serde_json::{json, Map, Value};
use std::collections::BTreeMap;
use std::fmt::Write as _;
use std::io::{BufRead, BufReader, Write};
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
        params.push(Param {
            name: name.into(),
            values,
        });
    }
    ensure!(!params.is_empty(), "expected at least one --param");
    Ok(params)
}

/// An empty value drops an argument that consists of nothing but its slot.
fn fill(template: &[String], params: &[Param], choice: &[usize]) -> Vec<String> {
    template
        .iter()
        .filter_map(|token| {
            let mut out = String::new();
            let mut rest = token.as_str();
            // One pass, so a value that looks like a slot stays as it is.
            'scan: while !rest.is_empty() {
                for (p, i) in params.iter().zip(choice) {
                    let slot = format!("{{{}}}", p.name);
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

struct Bench<'a> {
    template: Vec<String>,
    params: &'a [Param],
    probe: Probe,
    goal: &'a str,
    cpu: bool,
    expected: Option<Vec<u8>>,
    /// Log ratios to the baseline of the same round; None marks a rejected choice.
    ratios: BTreeMap<Choice, Option<Vec<f64>>>,
    executions: usize,
}

impl Bench<'_> {
    fn argv(&self, choice: &[usize]) -> Vec<String> {
        fill(&self.template, self.params, choice)
    }

    fn once(&mut self, choice: &[usize]) -> Result<f64> {
        self.executions += 1;
        let trace = observe(&self.argv(choice), &self.probe)?;
        let point = trace
            .at(self.goal)
            .with_context(|| format!("'{}' was not reached", self.goal))?;
        let value = if self.cpu {
            point.cpu_ms.context("CPU time is unavailable")?
        } else {
            point.ms
        };
        ensure!(value > 0., "measured value is not positive");
        Ok(value)
    }

    fn admit(&mut self, choice: &Choice) -> bool {
        if let Some(known) = self.ratios.get(choice) {
            return known.is_some();
        }
        let fits = match &self.expected {
            Some(expected) => {
                self.executions += 1;
                capture(&self.argv(choice)).is_ok_and(|out| out == *expected)
            }
            None => true,
        };
        self.ratios.insert(choice.clone(), fits.then(Vec::new));
        fits
    }

    /// Rounds of baseline and candidates in balanced order. A failing candidate is
    /// rejected; a failing baseline ends the search.
    fn rounds(&mut self, base: &Choice, choices: &[Choice], rounds: usize) -> Result<()> {
        for round in 0..rounds {
            let mut values = vec![None; choices.len() + 1];
            for slot in order(choices.len() + 1, round) {
                if slot == 0 {
                    values[0] = Some(self.once(base).context("the baseline failed")?);
                } else if self.ratios[&choices[slot - 1]].is_some() {
                    values[slot] = self.once(&choices[slot - 1]).ok();
                }
            }
            let reference = values[0].context("missing baseline")?;
            for (choice, value) in choices.iter().zip(&values[1..]) {
                let entry = self.ratios.get_mut(choice).context("unknown candidate")?;
                match (entry.as_mut(), value) {
                    (Some(list), Some(v)) => list.push((v / reference).ln()),
                    _ => *entry = None,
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
    fn start(params: &[Param], seed: u64) -> Result<Self> {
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
        let sizes: Vec<_> = params.iter().map(|p| (&p.name, p.values.len())).collect();
        writeln!(engine.input, "{}", json!({"seed":seed,"params":sizes}))?;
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
    log: &mut String,
) -> Result<Found> {
    let mut engine = Rustuna::start(bench.params, seed)?;
    let mut best = f64::INFINITY;
    for trial in 1..=trials {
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
        let value = if choice == *base {
            Some(0.)
        } else {
            if bench.admit(&choice) {
                bench.rounds(base, std::slice::from_ref(&choice), runs)?;
            }
            bench.value(&choice)
        };
        if let Some(v) = value.filter(|v| *v < best) {
            best = v;
            writeln!(
                log,
                "  trial {trial:>3}  ·  {:+6.1}%  {}",
                percent(v),
                readable(bench.params, &choice)
            )?;
        }
        engine.send(json!({"op":"tell","value":value}))?;
    }
    let importance = engine.send(json!({"op":"importance"}))?;
    Ok((bench.best(), Some(importance)))
}

pub(super) fn run(args: &ArgMatches) -> Result<()> {
    let template = words(text(args, "template"))?;
    let params = parse_params(
        args.get_many::<String>("param").into_iter().flatten(),
        &template,
    )?;
    let probe = Probe::from_args(args)?;
    let goal = text(args, "goal");
    ensure!(
        probe.knows(goal),
        "--goal '{goal}' is not measured; declare it with --mark"
    );
    let cpu = text(args, "metric") == "cpu";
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
    let runs = integer(args, "runs");
    let confirm = integer(args, "confirm");
    let noise = required_number(args, "noise-pct", 100.)?;
    let base: Choice = vec![0; params.len()];
    let host = load();
    let mut bench = Bench {
        template,
        params: &params,
        probe,
        goal,
        cpu,
        expected: None,
        ratios: BTreeMap::new(),
        executions: 0,
    };
    if args.get_flag("check") {
        bench.executions += 1;
        bench.expected = Some(capture(&bench.argv(&base)).context("the baseline failed")?);
    }
    let mut message = format!(
        "baseline: {}\ngoal: {goal}, {} time  ·  engine: {engine}\n{}\n",
        readable(&params, &base),
        if cpu { "CPU" } else { "wall" },
        load_note(host)
    );
    let (found, insight) = match engine {
        "halving" => halve(&mut bench, &base, runs, &mut message)?,
        "rustuna" => ask_rustuna(
            &mut bench,
            &base,
            runs,
            integer(args, "trials"),
            *args.get_one::<u64>("seed").unwrap_or(&0),
            &mut message,
        )?,
        _ => bail!("unknown engine"),
    };
    let winner = found.filter(|c| bench.value(c).is_some_and(|v| v < 0.));
    let mut proof = None;
    let plan = confirm_plan(confirm);
    if let Some(choice) = &winner {
        // Fresh rounds: the search picked this value because it looked good.
        let mut values = Vec::with_capacity(confirm);
        let mut result = None;
        for round in 0..confirm {
            let mut pair = [0f64; 2];
            for slot in order(2, round) {
                pair[slot] = bench
                    .once(if slot == 0 { &base } else { choice })
                    .context("confirmation failed")?;
            }
            values.push(pair);
            let Some(&(_, alpha)) = plan.iter().find(|(at, _)| *at == values.len()) else {
                continue;
            };
            let change = describe(
                values.iter().map(|[a, b]| 100. * (b / a - 1.)).collect(),
                alpha,
            );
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
    match (&winner, &proof) {
        (Some(choice), Some((old, new, change, decision))) => {
            let interval = change.median_ci.map_or_else(
                || "interval unavailable".into(),
                |[l, h]| {
                    let family = if plan.len() > 1 { "family " } else { "" };
                    format!("95% {family}CI {l:+.1}..{h:+.1}%")
                },
            );
            let rounds = if confirmed < confirm {
                format!("{confirmed} of {confirm} fresh rounds (clear at the early look)")
            } else {
                format!("{confirm} fresh rounds")
            };
            write!(
                message,
                "\nwinner: {}\nconfirmed on {rounds}: {old:.1} → {new:.1} ms  ·  {:+.1}%  ·  {interval}  ·  {decision}",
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
        json!({"engine":engine,"goal":goal,"metric":if cpu {"cpu"} else {"wall"},
        "baseline":label(&params, &base),"candidates":tried,"rejected":rejected,
        "executions":bench.executions,"noise_pct":noise,
        "load":host.map(|(l, cpus)| json!({"one_minute":l,"cpus":cpus})),
        "effects":insight.as_ref().filter(|_| engine == "halving"),
        "importance":insight.as_ref().filter(|_| engine == "rustuna"),
        "winner":winner.as_ref().map(|c| label(&params, c)),
        "winner_command":winner.as_ref().filter(|_| accepted).map(|c| bench.argv(c)),
        "confirmation":proof.map(|(old, new, change, decision)| json!({"rounds":confirmed,
            "planned_rounds":confirm,
            "planned_looks":plan.iter().map(|(at, _)| *at).collect::<Vec<_>>(),
            "alpha_per_look":plan.iter().map(|(_, alpha)| *alpha).collect::<Vec<_>>(),
            "stopped":if confirmed < confirm { "early" } else { "planned" },
            "baseline_ms":old,"winner_ms":new,"change_pct":change,"verdict":decision})),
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
        for bad in [&["a=1"][..], &["a=1,1"], &["zz=1,2"], &["a=1,2", "a=3,4"]] {
            assert!(parse_params(strings(bad).iter(), &template).is_err());
        }
    }
}
