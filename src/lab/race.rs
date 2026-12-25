use super::stats::{describe, verdict, Distribution};
use super::{capture, direct, emit, integer, read_file, required_number, text, words};
use crate::quantity::{byte, millisecond};
use anyhow::{ensure, Context, Result};
use clap::ArgMatches;
use serde::{Deserialize, Serialize};
use serde_json::{json, Value};
use std::fmt::Write;
use std::time::{Duration, Instant};

#[derive(Serialize, Deserialize, Debug)]
pub(super) struct Sample {
    pub ms: f64,
    pub cpu_ms: f64,
    pub rss_bytes: Option<u64>,
    io_blocks: Option<(u64, u64)>,
    energy_uj: Option<u64>,
}

pub(super) fn measure(argv: &[String], energy: Option<&str>) -> Result<Sample> {
    let read = || -> Result<Option<u64>> {
        energy
            .map(|path| {
                read_file(path)?
                    .trim()
                    .parse()
                    .context("expected a cumulative microjoule count")
            })
            .transpose()
    };
    let before = read()?;
    let mut io = None;
    let m = crate::timer::measure_with_io(direct(argv), false, &mut io, None)
        .with_context(|| format!("could not run {}", argv[0]))?;
    let after = read()?;
    ensure!(
        m.exit_status.success(),
        "{} failed: {}",
        argv[0],
        m.exit_status
    );
    Ok(Sample {
        ms: m.time_wall_clock.get::<millisecond>(),
        cpu_ms: m.time_cpu.get::<millisecond>(),
        rss_bytes: m.memory_peak_resident.map(|v| v.get::<byte>() as u64),
        io_blocks: io,
        energy_uj: before.zip(after).and_then(|(a, b)| b.checked_sub(a)),
    })
}

pub(super) fn order(n: usize, round: usize) -> impl Iterator<Item = usize> {
    // A B, B A for two. Rotate the first item after a reversed pair
    // for larger sets so every command eventually visits every position.
    let rotation = if n > 2 { round / 2 } else { 0 };
    (0..n).map(move |i| {
        (rotation
            + if round.is_multiple_of(2) {
                i
            } else {
                n - 1 - i
            })
            % n
    })
}

fn precise(series: &[Vec<Sample>], precision: f64, alpha: f64) -> bool {
    series.iter().all(|v| {
        let d = describe(v.iter().map(|s| s.ms).collect(), alpha);
        d.median_ci.is_some_and(|[lo, hi]| {
            d.median > 0. && (hi - d.median).max(d.median - lo) <= precision * d.median / 100.
        })
    })
}

fn diagnosis(samples: &[Sample]) -> &'static str {
    let wall: f64 = samples.iter().map(|s| s.ms).sum();
    let cpu: f64 = samples.iter().map(|s| s.cpu_ms).sum();
    let io = samples
        .iter()
        .any(|s| s.io_blocks.is_some_and(|(r, w)| r > 0 || w > 0));
    if wall <= 0. {
        "unknown"
    } else if cpu / wall >= 0.85 {
        "high_cpu_share"
    } else if io {
        "block_io_observed"
    } else if cpu / wall < 0.3 {
        "mostly_waiting"
    } else {
        "mixed"
    }
}

fn checkpoints(min: usize, max: usize) -> Vec<usize> {
    let mut looks = vec![min];
    let mut n = min;
    while n < max {
        n = (n * 2).min(max);
        looks.push(n);
    }
    looks
}

pub(super) fn run(args: &ArgMatches) -> Result<()> {
    let commands = args
        .get_many::<String>("commands")
        .context("expected at least one command")?
        .collect::<Vec<_>>();
    let argv = commands
        .iter()
        .map(|c| words(c))
        .collect::<Result<Vec<_>>>()?;
    let n = argv.len();
    let fixed = args.get_one::<u64>("runs").copied().map(|v| v as usize);
    let min = fixed.unwrap_or_else(|| integer(args, "min-runs"));
    let max = fixed.unwrap_or_else(|| integer(args, "max-runs"));
    ensure!(min <= max, "min-runs exceeds max-runs");
    let warmup = integer(args, "warmup");
    let energy = args.get_one::<String>("energy-uj").map(String::as_str);
    let precision = required_number(args, "precision", 100.)?;
    let noise = required_number(args, "noise-pct", 100.)?;
    let budget = Duration::from_millis(integer(args, "budget-ms") as u64);
    let plan = checkpoints(min, max);
    let alpha = 0.05 / ((2 * n - 1) * plan.len()) as f64;
    let checked = args.get_flag("check");
    if checked {
        ensure!(n >= 2, "--check requires at least two commands");
        let baseline = capture(&argv[0])?;
        for (i, cmd) in argv.iter().enumerate().skip(1) {
            ensure!(
                capture(cmd)? == baseline,
                "stdout mismatch in command {} (separate preflight)",
                i + 1
            );
        }
    }
    let label = if args.get_flag("git") {
        let out = std::process::Command::new("git")
            .args(["rev-parse", "--verify", "HEAD"])
            .output()?;
        ensure!(
            out.status.success(),
            "not a Git checkout; use --label instead"
        );
        Some(String::from_utf8(out.stdout)?.trim().to_owned())
    } else {
        args.get_one::<String>("label").cloned()
    };
    let mut first: Vec<Option<f64>> = vec![None; n];
    for round in 0..warmup {
        for i in order(n, round) {
            let s = measure(&argv[i], None)?;
            if round == 0 {
                first[i] = Some(s.ms);
            }
        }
    }
    let mut series: Vec<Vec<Sample>> = (0..n).map(|_| Vec::with_capacity(min)).collect();
    let start = Instant::now();
    let mut stopped = if fixed.is_some() { "fixed" } else { "max_runs" };
    for round in 0..max {
        for i in order(n, round) {
            let s = measure(&argv[i], energy)
                .with_context(|| format!("command {}, round {}", i + 1, round + 1))?;
            series[i].push(s);
        }
        let count = round + 1;
        if fixed.is_none() && count >= min {
            if plan.contains(&count) && precise(&series, precision, alpha) {
                stopped = "precision";
                break;
            }
            if start.elapsed() >= budget {
                stopped = "budget";
                break;
            }
        }
    }
    let rounds = series[0].len();
    let planned = plan.contains(&rounds);
    let mut message = format!("{rounds} rounds  ·  {stopped}  ·  balanced order  ·  {warmup} warmup\n\n   median       p90       p95       p99   command\n");
    let mut rows = vec![];
    for (i, samples) in series.iter().enumerate() {
        let mut d = describe(samples.iter().map(|s| s.ms).collect(), alpha);
        if !planned {
            d.median_ci = None;
        }
        writeln!(
            message,
            "{:>9.3} {:>9.3} {:>9.3} {:>9.3}   {}  [ms]",
            d.median, d.p90, d.p95, d.p99, commands[i]
        )?;
        let peak = samples.iter().filter_map(|s| s.rss_bytes).max();
        let cpu = describe(samples.iter().map(|s| s.cpu_ms).collect(), alpha).median;
        if let Some([l, h]) = d.median_ci {
            write!(message, "          median CI {l:.3} .. {h:.3} ms  ·  ")?;
        } else {
            message.push_str("          ");
        }
        write!(message, "CPU {cpu:.3} ms")?;
        if let Some(b) = peak {
            write!(message, "  ·  peak {:.2} MiB", b as f64 / 1048576.)?;
        }
        if let Some(t) = first[i] {
            write!(message, "  ·  first {t:.3} ms")?;
        }
        writeln!(message)?;
        let paired = if i == 0 || series[0].iter().any(|s| s.ms <= 0.) {
            None
        } else {
            let mut deltas = describe(
                samples
                    .iter()
                    .zip(&series[0])
                    .map(|(b, a)| 100. * (b.ms / a.ms - 1.))
                    .collect(),
                alpha,
            );
            if !planned {
                deltas.median_ci = None;
            }
            let decision = verdict(deltas.median_ci, noise);
            let band = deltas.median_ci.map_or_else(
                || "interval unavailable".into(),
                |[l, h]| format!("95% family CI {l:+.2}..{h:+.2}%"),
            );
            writeln!(
                message,
                "          {:+.2}% vs #1  ·  {}  ·  {}",
                deltas.median, band, decision
            )?;
            Some(json!({"change_pct":deltas,"verdict":decision}))
        };
        rows.push(
            json!({"command":commands[i],"first_warmup_ms":first[i],"wall_ms":d,
            "cpu_ms":cpu, "peak_rss_bytes":peak,
            "signal":diagnosis(samples),"vs_first":paired,"samples":samples}),
        );
    }
    if checked {
        message.push_str("\nOutput preflight: exact byte match.");
    }
    if rounds < 100 {
        message
            .push_str("\nTail estimates are sparse below 100 samples; p99 can equal the maximum.");
    }
    emit(
        args,
        "race",
        json!({"label":label,"rounds":rounds,"stopped":stopped,
        "warmup":warmup,"checked_stdout":checked,"schedule":"balanced-pairs","planned_looks":plan,
        "alpha_per_interval":alpha,"noise_pct":noise,"commands":rows,
        "host":json!({
            "cpu_model": super::watch::cpu_model(),
            "cpus": super::phases::load().map(|(_, c)| c),
            "one_minute": super::phases::load().map(|(l, _)| l),
        }),
        "platform":[std::env::consts::OS,std::env::consts::ARCH]}),
        &message,
    )
}

#[derive(Deserialize)]
struct Report {
    schema: String,
    kind: String,
    data: Race,
}
#[derive(Deserialize)]
struct Race {
    commands: Vec<Row>,
    label: Option<String>,
    rounds: usize,
    planned_looks: Vec<usize>,
    platform: [String; 2],
    warmup: usize,
}
#[derive(Deserialize)]
struct Row {
    command: String,
    samples: Vec<Sample>,
}

fn load(path: &str) -> Result<Race> {
    let report: Report = serde_json::from_str(&super::read_report(path)?)?;
    ensure!(
        report.schema == "superfine/3" && report.kind == "race",
        "expected a Superfine race report"
    );
    let r = report.data;
    ensure!(
        (1..=64).contains(&r.commands.len())
            && (1..=1000).contains(&r.rounds)
            && !r.planned_looks.is_empty()
            && r.commands.iter().all(|row| row.samples.len() == r.rounds
                && row.samples.iter().all(|s| s.ms.is_finite() && s.ms > 0.)),
        "invalid sample count or non-positive timing"
    );
    Ok(r)
}

// No pairing across files. Intervals for both runs use a union bound over
// both sessions, all commands and all planned adaptive checkpoints.
pub(super) fn compare(args: &ArgMatches) -> Result<()> {
    let a = load(text(args, "before"))?;
    let b = load(text(args, "after"))?;
    ensure!(
        a.platform == b.platform
            && a.warmup == b.warmup
            && a.commands.len() == b.commands.len()
            && a.commands
                .iter()
                .zip(&b.commands)
                .all(|(x, y)| x.command == y.command),
        "platform, warmup and ordered commands must match"
    );
    let noise = required_number(args, "noise-pct", 100.)?;
    let mut rows = Vec::<Value>::new();
    let mut message = String::new();
    let mut blocked = false;
    for (x, y) in a.commands.iter().zip(&b.commands) {
        let dist = |r: &Race, row: &Row| -> Distribution {
            let mut d = describe(
                row.samples.iter().map(|s| s.ms).collect(),
                0.025 / (r.planned_looks.len() * r.commands.len()) as f64,
            );
            if !r.planned_looks.contains(&r.rounds) {
                d.median_ci = None;
            }
            d
        };
        let old = dist(&a, x);
        let new = dist(&b, y);
        let change = 100. * (new.median / old.median - 1.);
        let ci = old
            .median_ci
            .zip(new.median_ci)
            .map(|([l, h], [u, v])| [100. * (u / h - 1.), 100. * (v / l - 1.)]);
        let decision = verdict(ci, noise);
        blocked |= matches!(decision, "slower" | "inconclusive");
        writeln!(message, "{change:+.2}%  {decision}   {}", x.command)?;
        rows.push(json!({"command":x.command,"before_ms":old.median,"after_ms":new.median,"change_pct":change,"ci_pct":ci,"verdict":decision}));
    }
    emit(
        args,
        "compare",
        json!({"before":a.label,"after":b.label,"commands":rows,"noise_pct":noise}),
        &message,
    )?;
    ensure!(
        !args.get_flag("fail-on-regression") || !blocked,
        "regression or inconclusive evidence"
    );
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn stable_series_can_stop_but_wide_intervals_cannot() {
        let series = |range: bool| {
            vec![(0..24)
                .map(|i| Sample {
                    ms: if range && i > 11 { 4.0 } else { 1.0 },
                    cpu_ms: 0.,
                    rss_bytes: None,
                    io_blocks: None,
                    energy_uj: None,
                })
                .collect::<Vec<_>>()]
        };
        assert!(precise(&series(false), 1.0, 0.01));
        assert!(!precise(&series(true), 1.0, 0.01));
    }
    #[test]
    fn balanced_and_planned() {
        let all: Vec<_> = (0..4).flat_map(|i| order(2, i)).collect();
        assert_eq!(all, vec![0, 1, 1, 0, 0, 1, 1, 0]);
        for slot in 0..3 {
            for id in 0..3 {
                assert_eq!(
                    (0..6)
                        .filter(|r| order(3, *r).nth(slot) == Some(id))
                        .count(),
                    2
                );
            }
        }
        assert_eq!(checkpoints(11, 33), [11, 22, 33]);
    }
}
