//! Opt-in measurement and decision tools. Classic command arguments remain separate.
mod agent_compare;
mod agent_tune;
mod arena;
mod batch;
mod board;
mod engines;
mod flow;
mod import;
mod mcp;
mod phases;
mod probes;
mod quality;
mod race;
mod search;
mod stats;
mod sweep;
mod tournament;
mod usage;
mod watch;

use anyhow::{bail, ensure, Context, Result};
use clap::ArgMatches;
use serde_json::{json, Value};
use std::fs::File;
use std::io::{self, Read, Write};
use std::process::{Command, Stdio};

const LIMIT: u64 = 8 * 1024 * 1024;

fn text<'a>(args: &'a ArgMatches, key: &str) -> &'a str {
    args.get_one::<String>(key).expect("required clap argument")
}

fn integer(args: &ArgMatches, key: &str) -> usize {
    *args.get_one::<u64>(key).expect("required clap argument") as usize
}

fn number(args: &ArgMatches, key: &str, max: f64) -> Result<Option<f64>> {
    args.get_one::<String>(key)
        .map(|s| {
            let v = s
                .parse::<f64>()
                .with_context(|| format!("invalid --{key}"))?;
            ensure!(
                (0.0..=max).contains(&v),
                "--{key} must be finite and in 0..={max}"
            );
            Ok(v)
        })
        .transpose()
}

fn required_number(args: &ArgMatches, key: &str, max: f64) -> Result<f64> {
    number(args, key, max)?.with_context(|| format!("missing --{key}"))
}

fn words(command: &str) -> Result<Vec<String>> {
    let v = shell_words::split(command)?;
    ensure!(!v.is_empty() && !v[0].is_empty(), "expected an executable");
    Ok(v)
}

fn direct(argv: &[String]) -> Command {
    let mut cmd = Command::new(&argv[0]);
    cmd.args(&argv[1..])
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::null());
    cmd
}

fn read_file(path: &str) -> Result<String> {
    read_bounded(path, LIMIT)
}

/// A file, or stdin for `-`.
fn read_input(path: &str) -> Result<String> {
    if path != "-" {
        return read_file(path);
    }
    let mut buf = String::new();
    io::stdin()
        .lock()
        .take(LIMIT + 1)
        .read_to_string(&mut buf)?;
    ensure!(buf.len() as u64 <= LIMIT, "input exceeds {LIMIT} bytes");
    Ok(buf)
}

fn read_report(path: &str) -> Result<String> {
    read_bounded(path, 32 * 1024 * 1024)
}

fn read_bounded(path: &str, limit: u64) -> Result<String> {
    let mut buf = String::new();
    File::open(path)
        .with_context(|| format!("cannot open {path}"))?
        .take(limit + 1)
        .read_to_string(&mut buf)?;
    ensure!(buf.len() as u64 <= limit, "input exceeds {limit} bytes");
    Ok(buf)
}

fn capture(argv: &[String]) -> Result<Vec<u8>> {
    let (bytes, _) = capture_measured(argv)?;
    Ok(bytes)
}
fn capture_measured(
    argv: &[String],
) -> Result<(Vec<u8>, crate::benchmark::measurement::Measurement)> {
    let mut bytes = Vec::new();
    let mut cmd = direct(argv);
    cmd.stdout(Stdio::piped());
    let m = crate::timer::measure_with_io(cmd, false, &mut None, Some((&mut bytes, LIMIT)))?;
    ensure!(m.exit_status.success(), "command failed: {}", m.exit_status);
    Ok((bytes, m))
}

fn envelope(kind: &str, data: Value) -> Value {
    json!({"schema":"superfine/3","kind":kind,"version":env!("CARGO_PKG_VERSION"),"data":data})
}

fn emit(args: &ArgMatches, kind: &str, data: Value, summary: &str) -> Result<()> {
    let report = envelope(kind, data);
    if let Some(path) = args.get_one::<String>("save") {
        let mut f = File::create_new(path).with_context(|| format!("cannot create {path}"))?;
        let mut writer = io::BufWriter::new(&mut f);
        serde_json::to_writer(&mut writer, &report)?;
        writer.flush()?;
        drop(writer);
        writeln!(f)?;
        f.sync_all()?;
    }
    let mut out = io::stdout().lock();
    if args.get_flag("json") {
        serde_json::to_writer(&mut out, &report)?;
        writeln!(out)?;
    } else {
        use colored::Colorize;
        writeln!(
            out,
            "{}  {}  /  {kind}\n{summary}",
            "Superfine".cyan().bold(),
            env!("CARGO_PKG_VERSION")
        )?;
    }
    Ok(())
}

pub(super) fn dispatch(kind: &str, args: &ArgMatches) -> Result<()> {
    if !matches!(kind, "sweep" | "mcp" | "batch" | "init" | "with" | "import") {
        if let Some(path) = args.get_one::<String>("save") {
            ensure!(
                !std::path::Path::new(path).try_exists()?,
                "report already exists: {path}"
            );
        }
    }
    match kind {
        "batch" => batch::run(args),
        "race" => race::run(args),
        "compare" => race::compare(args),
        "sweep" => sweep::run(args),
        "http" => probes::http(args),
        "session" => probes::session(args),
        "phases" => phases::run(args),
        "search" => search::run(args),
        "init" => engines::init(args),
        "with" => engines::with(args),
        "agent-tune" => agent_tune::run(args),
        "tournament" => tournament::run(args),
        "simulate" => flow::run(args),
        "board" => board::run(args),
        "import" => import::run(args),
        "score" | "tune" => quality::run(args, kind),
        "mcp" => mcp::serve(text(args, "file")),
        _ => bail!("unknown analysis command"),
    }
}
