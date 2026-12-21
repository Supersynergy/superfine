use super::{direct, emit, integer, read_file, stats::describe, text, words};
use anyhow::{bail, ensure, Context, Result};
use clap::ArgMatches;
use serde_json::{json, Value};
use std::io::{BufRead, BufReader, Read, Write};
use std::process::{Command, Stdio};
use std::sync::mpsc;
use std::thread;
use std::time::{Duration, Instant};

fn checked_lines(path: &str) -> Result<Vec<String>> {
    let v: Vec<_> = read_file(path)?.lines().map(str::to_owned).collect();
    ensure!(
        (1..=1000).contains(&v.len()) && v.iter().all(|l| l.len() < 1048576),
        "expected 1–1000 UTF-8 lines each shorter than 1 MiB"
    );
    Ok(v)
}

pub(super) fn session(args: &ArgMatches) -> Result<()> {
    let requests = checked_lines(text(args, "input"))?;
    let expected = args
        .get_one::<String>("expect")
        .map(|p| checked_lines(p))
        .transpose()?;
    let checked = expected.is_some();
    let count = requests.len();
    ensure!(
        expected.as_ref().is_none_or(|v| v.len() == count),
        "response count must match request count"
    );
    let argv = words(text(args, "worker"))?;
    let timeout = Duration::from_millis(integer(args, "timeout-ms") as u64);
    let mut cmd = direct(&argv);
    cmd.stdin(Stdio::piped()).stdout(Stdio::piped());
    #[cfg(unix)]
    {
        use std::os::unix::process::CommandExt;
        cmd.process_group(0);
    }
    let start = Instant::now();
    let mut child = cmd.spawn().context("could not start session worker")?;
    let mut input = child.stdin.take().context("missing worker stdin")?;
    let mut output = BufReader::new(child.stdout.take().context("missing worker stdout")?);
    // One bounded channel; cover a blocked stdin write and a missing flush.
    let (tx, rx) = mpsc::sync_channel(1);
    let handle = thread::spawn(move || {
        let exchange = || -> Result<()> {
            let mut line = String::new();
            for (i, request) in requests.iter().enumerate() {
                let sent = Instant::now();
                writeln!(input, "{request}")?;
                input.flush()?;
                line.clear();
                (&mut output).take(1048576).read_line(&mut line)?;
                let s = line
                    .strip_suffix('\n')
                    .with_context(|| format!("missing or oversized response at line {}", i + 1))?;
                let elapsed = sent.elapsed().as_secs_f64() * 1000.;
                if let Some(lines) = &expected {
                    ensure!(
                        s.strip_suffix('\r').unwrap_or(s) == lines[i],
                        "response mismatch at line {}",
                        i + 1
                    );
                }
                tx.send(Ok(Some(elapsed)))?;
            }
            drop(input);
            ensure!(output.read(&mut [0u8])? == 0, "unexpected extra response");
            Ok(())
        };
        let _ = tx.send(exchange().map(|_| None));
    });
    let outcome = (|| -> Result<Vec<f64>> {
        let mut times = vec![];
        while let Some(ms) = rx
            .recv_timeout(timeout)
            .context("session request or shutdown timed out")??
        {
            times.push(ms);
        }
        let deadline = Instant::now() + timeout;
        loop {
            if let Some(status) = child.try_wait()? {
                ensure!(status.success(), "worker failed: {status}");
                break;
            }
            ensure!(Instant::now() < deadline, "worker did not exit after EOF");
            thread::sleep(Duration::from_millis(2));
        }
        Ok(times)
    })();
    if outcome.is_err() {
        #[cfg(unix)]
        if child.try_wait()?.is_none() {
            // SAFETY: this new child is the leader of our isolated process group.
            unsafe {
                libc::kill(-(child.id() as i32), libc::SIGKILL);
            }
        }
        let _ = child.kill();
        let _ = child.wait();
    }
    let times = outcome?;
    handle
        .join()
        .map_err(|_| anyhow::anyhow!("session worker thread failed"))?;
    ensure!(times.len() == count, "incomplete session");
    let wall = start.elapsed().as_secs_f64() * 1000.;
    let warm = (count > 1).then(|| describe(times[1..].to_vec(), 0.05));
    let all = describe(times.clone(), 0.05);
    let message = format!(
        "{count} replies  ·  first {:.3} ms  ·  p95 {:.3} ms  ·  session {wall:.3} ms",
        times[0], all.p95
    );
    emit(
        args,
        "session",
        json!({"first_ms":times[0],"session_ms":wall,"latency_ms":all,"warm_ms":warm,
        "requests_per_second":count as f64*1000./wall,"samples_ms":times,"checked":checked}),
        &message,
    )
}

fn get(url: &str, timeout: f64) -> Result<Value> {
    let devnull = if cfg!(windows) { "NUL" } else { "/dev/null" };
    let output = Command::new("curl")
        .args([
            "--disable",
            "--globoff",
            "--silent",
            "--proto",
            "=http,https",
            "--max-time",
            &timeout.to_string(),
            "--output",
            devnull,
            "--write-out",
            "%{http_code} %{time_starttransfer} %{time_total} %{size_download}",
            "--url",
            url,
        ])
        .stdin(Stdio::null())
        .output()
        .context("http requires curl in PATH")?;
    let stdout = String::from_utf8(output.stdout)?;
    let fields = stdout.split_whitespace().collect::<Vec<_>>();
    ensure!(fields.len() == 4, "unexpected curl timing output");
    let code = fields[0].parse::<u16>()?;
    let first = fields[1].parse::<f64>()? * 1000.;
    let time = fields[2].parse::<f64>()? * 1000.;
    let bytes = fields[3].parse::<u64>()?;
    let success = output.status.success() && (200..300).contains(&code);
    Ok(
        json!({"ok":success,"status":code,"curl_exit":output.status.code(),"ttfb_ms":first,"ms":time,"bytes":bytes}),
    )
}

pub(super) fn http(args: &ArgMatches) -> Result<()> {
    let url = text(args, "url");
    let rest = url
        .strip_prefix("https://")
        .or_else(|| url.strip_prefix("http://"))
        .context("expected HTTP(S) URL")?;
    let authority = rest.split(['/', '?', '#']).next().unwrap_or_default();
    ensure!(
        !authority.is_empty()
            && !authority.contains('@')
            && !url.chars().any(|c| c.is_control() || c.is_whitespace()),
        "invalid URL or embedded credentials"
    );
    let runs = integer(args, "runs");
    let jobs = integer(args, "jobs").min(runs);
    let timeout = integer(args, "timeout-ms") as f64 / 1000.;
    let start = Instant::now();
    let samples = thread::scope(|scope| -> Result<Vec<Value>> {
        let workers = (0..jobs)
            .map(|k| {
                scope.spawn(move || {
                    (k..runs)
                        .step_by(jobs)
                        .map(|_| get(url, timeout))
                        .collect::<Result<Vec<_>>>()
                })
            })
            .collect::<Vec<_>>();
        let mut v = vec![];
        for worker in workers {
            v.extend(
                worker
                    .join()
                    .map_err(|_| anyhow::anyhow!("HTTP worker failed"))??,
            );
        }
        Ok(v)
    })?;
    let wall = start.elapsed().as_secs_f64();
    let times: Vec<f64> = samples
        .iter()
        .filter(|v| v["ok"] == true)
        .filter_map(|v| v["ms"].as_f64())
        .collect();
    let ok = times.len();
    let stats = (!times.is_empty()).then(|| describe(times, 0.05));
    let rps = ok as f64 / wall;
    let message = format!(
        "{ok}/{runs} successful  ·  {rps:.2} accepted/s  ·  p95 {} ms",
        stats
            .as_ref()
            .map_or_else(|| "n/a".into(), |s| format!("{:.3}", s.p95))
    );
    emit(
        args,
        "http",
        json!({"requests":runs,"jobs":jobs,"successful":ok,"success_per_second":rps,
        "error_rate":(runs-ok) as f64/runs as f64,"latency_ms":stats,"samples":samples,"wall_ms":wall*1000.}),
        &message,
    )?;
    if ok != runs {
        bail!("{} requests failed", runs - ok)
    }
    Ok(())
}
