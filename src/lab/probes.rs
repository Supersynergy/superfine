use super::{
    direct, emit, integer,
    race::order,
    read_file, required_number,
    stats::{describe, verdict},
    text, words,
};
use anyhow::{bail, ensure, Context, Result};
use clap::ArgMatches;
use serde_json::{json, Value};
use std::fmt::Write as _;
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

fn validate_url(url: &str) -> Result<()> {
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
    Ok(())
}

fn get(url: &str, timeout: f64, compressed: bool) -> Result<Value> {
    let devnull = if cfg!(windows) { "NUL" } else { "/dev/null" };
    let mut cmd = Command::new("curl");
    cmd.args([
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
    ]);
    if compressed {
        cmd.arg("--compressed");
    }
    let output = cmd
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

fn get_batch(url: &str, count: usize, timeout: f64, compressed: bool) -> Result<Vec<Value>> {
    let devnull = if cfg!(windows) { "NUL" } else { "/dev/null" };
    let mut cmd = Command::new("curl");
    let timeout_str = timeout.to_string();
    for i in 0..count {
        if i > 0 {
            cmd.arg("--next");
        }
        cmd.args([
            "--disable",
            "--globoff",
            "--silent",
            "--proto",
            "=http,https",
            "--max-time",
            &timeout_str,
            "--output",
            devnull,
            "--write-out",
            "%{http_code} %{time_starttransfer} %{time_total} %{size_download}\n",
            "--url",
            url,
        ]);
        if compressed {
            cmd.arg("--compressed");
        }
    }
    let output = cmd
        .stdin(Stdio::null())
        .output()
        .context("http requires curl in PATH")?;
    let stdout = String::from_utf8(output.stdout)?;
    let mut out = Vec::with_capacity(count);
    for line in stdout.lines().filter(|l| !l.trim().is_empty()) {
        let fields = line.split_whitespace().collect::<Vec<_>>();
        ensure!(fields.len() == 4, "unexpected curl timing output");
        let code = fields[0].parse::<u16>()?;
        let first = fields[1].parse::<f64>()? * 1000.;
        let time = fields[2].parse::<f64>()? * 1000.;
        let bytes = fields[3].parse::<u64>()?;
        let success = (200..300).contains(&code);
        out.push(json!({"ok":success,"status":code,"curl_exit":output.status.code(),"ttfb_ms":first,"ms":time,"bytes":bytes}));
    }
    ensure!(out.len() == count, "unexpected curl batch response count");
    Ok(out)
}

fn metric(samples: &[Value], key: &str) -> Vec<f64> {
    samples
        .iter()
        .filter(|s| s["ok"] == true)
        .filter_map(|s| s[key].as_f64())
        .collect()
}

pub(super) fn http(args: &ArgMatches) -> Result<()> {
    let urls = args
        .get_many::<String>("url")
        .context("expected at least one URL")?
        .map(String::as_str)
        .collect::<Vec<_>>();
    ensure!((1..=8).contains(&urls.len()), "expected 1 to 8 URLs");
    for url in &urls {
        validate_url(url)?;
    }
    let runs = integer(args, "runs");
    let jobs = integer(args, "jobs").min(runs);
    let timeout = integer(args, "timeout-ms") as f64 / 1000.;
    ensure!(
        urls.len() == 1 || integer(args, "jobs") == 1,
        "--jobs is only supported with a single URL"
    );
    let noise = required_number(args, "noise-pct", 100.)?;
    let warmup = integer(args, "warmup");
    let compressed = args.get_flag("compressed");
    let keep_alive = args.get_flag("keep-alive");
    ensure!(!keep_alive || jobs == 1, "--keep-alive requires --jobs 1");
    let mut first_warmup = None;
    for round in 0..warmup {
        for (i, url) in urls.iter().enumerate() {
            let s = get(url, timeout, compressed)?;
            if round == 0 && i == 0 && s["ok"] == true {
                first_warmup = s["ms"].as_f64();
            }
        }
    }
    if urls.len() == 1 {
        let url = urls[0];
        let start = Instant::now();
        let samples = if keep_alive {
            get_batch(url, runs, timeout, compressed)?
        } else {
            thread::scope(|scope| -> Result<Vec<Value>> {
                let workers = (0..jobs)
                    .map(|k| {
                        scope.spawn(move || {
                            (k..runs)
                                .step_by(jobs)
                                .map(|_| get(url, timeout, compressed))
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
            })?
        };
        let wall = start.elapsed().as_secs_f64();
        let times = metric(&samples, "ms");
        let ok = times.len();
        let stats = (!times.is_empty()).then(|| describe(times, 0.05));
        let rps = ok as f64 / wall;
        let message = format!(
            "{ok}/{runs} successful  ·  {rps:.2} accepted/s  ·  p95 {} ms{}",
            stats
                .as_ref()
                .map_or_else(|| "n/a".into(), |s| format!("{:.3}", s.p95)),
            if keep_alive { "  ·  keep-alive" } else { "" }
        );
        emit(
            args,
            "http",
            json!({"requests":runs,"jobs":jobs,"successful":ok,"success_per_second":rps,
            "error_rate":(runs-ok) as f64/runs as f64,"latency_ms":stats,"samples":samples,
            "wall_ms":wall*1000.,"warmup":warmup,"first_warmup_ms":first_warmup,"compressed":compressed,"keep_alive":keep_alive}),
            &message,
        )?;
        if ok != runs {
            bail!("{} requests failed", runs - ok)
        }
        return Ok(());
    }
    let n = urls.len();
    let alpha = 0.05 / (2 * n - 1) as f64;
    let start = Instant::now();
    let mut series: Vec<Vec<Value>> = (0..n).map(|_| Vec::with_capacity(runs)).collect();
    for round in 0..runs {
        for i in order(n, round) {
            let s = get(urls[i], timeout, compressed)
                .with_context(|| format!("endpoint #{}, round {}", i + 1, round + 1))?;
            series[i].push(s);
        }
    }
    let wall = start.elapsed().as_secs_f64();
    let mut rows = Vec::new();
    let mut message = format!(
        "{runs} rounds × {n} endpoints  ·  balanced order  ·  {warmup} warmup  ·  {}\n\n   median       p95   ok   vs #1\n",
        if compressed { "compressed" } else { "plain" }
    );
    let mut failed = 0usize;
    for (i, samples) in series.iter().enumerate() {
        let times = metric(samples, "ms");
        let ok = times.len();
        failed += runs - ok;
        let stats = (!times.is_empty()).then(|| describe(times, alpha));
        let ttfb = metric(samples, "ttfb_ms");
        let ttfb_stats = (!ttfb.is_empty()).then(|| describe(ttfb, alpha));
        let mut bytes = metric(samples, "bytes");
        bytes.sort_unstable_by(f64::total_cmp);
        let bytes_median = if bytes.is_empty() {
            None
        } else {
            Some(bytes[(bytes.len() - 1) / 2] * 0.5 + bytes[bytes.len() / 2] * 0.5)
        };
        let rps = ok as f64 / wall;
        let vs = if i == 0 {
            None
        } else {
            let deltas: Vec<f64> = samples
                .iter()
                .zip(&series[0])
                .filter(|(b, a)| b["ok"] == true && a["ok"] == true)
                .filter_map(|(b, a)| {
                    let (bm, am) = (b["ms"].as_f64()?, a["ms"].as_f64()?);
                    (am > 0.).then_some(100. * (bm / am - 1.))
                })
                .collect();
            (!deltas.is_empty()).then(|| {
                let d = describe(deltas, alpha);
                let decision = verdict(d.median_ci, noise);
                json!({"change_pct": d, "verdict": decision})
            })
        };
        let med = stats.as_ref().map_or(f64::NAN, |s| s.median);
        let p95 = stats.as_ref().map_or(f64::NAN, |s| s.p95);
        write!(
            message,
            "#{:<2} {:>9.3} {:>9.3}  {ok}/{runs}",
            i + 1,
            med,
            p95
        )?;
        if let Some(v) = &vs {
            let change = v["change_pct"]["median"].as_f64().unwrap_or(f64::NAN);
            write!(
                message,
                "   {:+6.2}%  {}",
                change,
                v["verdict"].as_str().unwrap_or("inconclusive")
            )?;
        }
        writeln!(message)?;
        rows.push(json!({"index":i+1,"requests":runs,"successful":ok,
            "error_rate":(runs-ok) as f64/runs as f64,"success_per_second":rps,
            "latency_ms":stats,"ttfb_ms":ttfb_stats,"bytes_median":bytes_median,
            "vs_first":vs,"samples":samples}));
    }
    emit(
        args,
        "http",
        json!({"urls":n,"rounds":runs,"requests":runs*n,"jobs":1,"warmup":warmup,
        "first_warmup_ms":first_warmup,"compressed":compressed,"noise_pct":noise,
        "alpha_per_interval":alpha,"results":rows,"wall_ms":wall*1000.}),
        &message,
    )?;
    if failed != 0 {
        bail!("{failed} requests failed")
    }
    Ok(())
}
