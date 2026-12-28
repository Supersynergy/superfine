use assert_cmd::Command;
use predicates::{prelude::PredicateBooleanExt, str::contains};
use serde_json::{json, Value};
use std::fs;
use std::path::Path;
use tempfile::tempdir;

fn sf() -> Command {
    let mut c = Command::new(assert_cmd::cargo::cargo_bin!("superfine"));
    c.timeout(std::time::Duration::from_secs(10))
        .env_remove("CLICOLOR_FORCE");
    c
}

fn report(c: &mut Command) -> Value {
    let out = c.assert().success();
    let value: Value = serde_json::from_slice(&out.get_output().stdout).unwrap();
    assert_eq!(value["schema"], "superfine/3");
    value["data"].clone()
}

#[test]
fn rejects_aliases_before_touching_any_target() {
    let d = tempdir().unwrap();
    let p = d.path().join("results");
    fs::write(&p, "precious").unwrap();
    let link = d.path().join("alias");
    fs::hard_link(&p, &link).unwrap();
    for other in [p.as_path(), Path::new("./results"), link.as_path()] {
        sf().current_dir(d.path())
            .args(["--export-csv", "first", "--export-json"])
            .arg(&p)
            .arg("--export-json-lines")
            .arg(other)
            .arg("echo ok")
            .assert()
            .failure()
            .stderr(contains("different output files"));
        assert_eq!(fs::read_to_string(&p).unwrap(), "precious");
        assert!(!d.path().join("first").exists());
    }
}

#[test]
fn self_describing_help_and_validation() {
    sf().arg("--version")
        .assert()
        .success()
        .stdout(contains(concat!("superfine ", env!("CARGO_PKG_VERSION"))));
    sf().arg("--help")
        .assert()
        .success()
        .stdout(contains("race"))
        .stdout(contains("tune"));
    sf().args(["-r", "9", "race", "-r", "1", "not-a-command"])
        .assert()
        .failure()
        .stderr(contains("place 'race' first"));
    sf().args(["race", "--precision", "NaN", "not-a-command"])
        .assert()
        .failure()
        .stderr(contains("precision"));
    sf().args([
        "race",
        "--min-runs",
        "20",
        "--max-runs",
        "5",
        "not-a-command",
    ])
    .assert()
    .failure()
    .stderr(contains("min-runs"));
    sf().args(["race", "--runs", "1", "--budget-ms", "1", "not-a-command"])
        .assert()
        .failure();
    sf().args(["http", "file:///etc/hosts"]).assert().failure();
    sf().args(["http", "https://user:pass@localhost/"])
        .assert()
        .failure();
}

#[cfg(unix)]
#[test]
fn paired_rounds_preserve_reference_and_reject_wrong_answers() {
    let d = tempdir().unwrap();
    let a = "sh -c 'printf A >> trace'";
    let b = "sh -c 'printf B >> trace'";
    let data = report(
        sf().current_dir(d.path())
            .args(["race", "--json", "-w", "0", "-r", "4", a, b]),
    );
    assert_eq!(
        fs::read_to_string(d.path().join("trace")).unwrap(),
        "ABBAABBA"
    );
    assert_eq!(data["rounds"], 4);
    assert_eq!(data["commands"][0]["command"], a);
    assert_eq!(data["commands"][1]["vs_first"]["verdict"], "inconclusive");
    assert!(data["commands"][0]["samples"][0]["cpu_ms"].is_number());
    for row in data["commands"].as_array().unwrap() {
        let median = row["wall_ms"]["median"].as_f64().unwrap();
        let mut deviations: Vec<_> = row["samples"]
            .as_array()
            .unwrap()
            .iter()
            .map(|s| (s["ms"].as_f64().unwrap() - median).abs())
            .collect();
        deviations.sort_unstable_by(f64::total_cmp);
        let expected = (deviations[1] + deviations[2]) / 2.;
        assert!((row["mad_ms"].as_f64().unwrap() - expected).abs() < 1e-10);
    }
    sf().args(["race", "--check", "-r", "1", "echo a", "echo b"])
        .assert()
        .failure()
        .stderr(contains("stdout mismatch"));
    sf().args(["race", "-w", "0", "-r", "1", "false"])
        .assert()
        .failure()
        .stderr(contains("failed"));
    let data = report(sf().args([
        "race",
        "--json",
        "--check",
        "--min-runs",
        "2",
        "--max-runs",
        "3",
        "echo a",
        "printf 'a\\n'",
    ]));
    assert_eq!(data["checked_stdout"], true);
    assert_eq!(data["rounds"], 3);
    assert!(data["commands"][0]["first_warmup_ms"].is_number());
}

#[cfg(unix)]
#[test]
fn sweep_reuses_a_committed_prefix_and_rejects_mismatched_history() {
    let d = tempdir().unwrap();
    let f = d.path().join("data");
    let run = |key: &str, resume: bool| {
        let mut c = sf();
        c.current_dir(d.path()).args([
            "sweep",
            "-r",
            "1",
            "--out",
            "data",
            "--key",
            key,
            "--to",
            "4",
            "sh -c 'test {n} -ne 3 || test -f go || exit 1; printf {n} >> order'",
        ]);
        if resume {
            c.arg("--resume");
        }
        c
    };
    run("rev1", false)
        .assert()
        .failure()
        .stderr(contains("at 3"));
    let prefix = fs::read_to_string(&f).unwrap();
    assert_eq!(prefix.lines().count(), 3);
    assert_eq!(fs::read_to_string(d.path().join("order")).unwrap(), "12");
    run("rev2", true).assert().failure();
    run("rev1", false).assert().failure();
    assert_eq!(fs::read_to_string(&f).unwrap(), prefix);
    fs::write(&f, format!("{prefix}{{\"n\":3")).unwrap();
    fs::write(d.path().join("go"), "").unwrap();
    run("rev1", true)
        .assert()
        .success()
        .stdout(contains("2 reused"));
    run("rev1", true)
        .assert()
        .success()
        .stdout(contains("4 reused"));
    assert_eq!(fs::read_to_string(d.path().join("order")).unwrap(), "1234");
    let final_data = fs::read_to_string(&f).unwrap();
    assert!(final_data.starts_with(&prefix));
    assert_eq!(final_data.lines().count(), 5);
    let corrupt = final_data.replacen("\"n\":2", "\"n\":1", 1);
    fs::write(&f, &corrupt).unwrap();
    run("rev1", true).assert().failure();
    assert_eq!(fs::read_to_string(&f).unwrap(), corrupt);
}

#[cfg(unix)]
#[test]
fn session_catches_wrong_missing_and_extra_replies() {
    let d = tempdir().unwrap();
    let input = d.path().join("input");
    fs::write(&input, "red\nblue\n").unwrap();
    let session = |cmd: &str| {
        let mut c = sf();
        c.args(["session", "--json", "--timeout-ms", "500", "--input"])
            .arg(&input)
            .arg("--expect")
            .arg(&input)
            .arg(cmd);
        c
    };
    let data = report(&mut session("cat"));
    assert_eq!(data["checked"], true);
    assert_eq!(data["warm_ms"]["count"], 1);
    assert_eq!(data["latency_ms"]["count"], 2);
    session("echo wrong").assert().failure();
    session("sh -c 'cat; echo extra'")
        .assert()
        .failure()
        .stderr(contains("extra response"));
    session("sleep 5")
        .assert()
        .failure()
        .stderr(contains("timed out"));
}

fn row(config: &str, query: &str, split: &str, ms: f64, success: bool) -> Value {
    json!({"config":config,"query":query,"split":split,"ms":ms,"relevance":{"right":3},
        "results":[{"id":if success{"right"}else{"wrong"}}]})
}
#[test]
fn oversized_query_expansion_is_rejected_before_launch() {
    let dir = tempdir().unwrap();
    let plan = dir.path().join("large.json");
    let value = json!({
        "configs":[{"name":"test","argv":["not-a-command","{query}{query}"]}],
        "queries":[
            {"query":"x".repeat(33000),"split":"train","relevance":{"x":1}},
            {"query":"y","split":"holdout","relevance":{"y":1}}
        ]
    });
    fs::write(&plan, value.to_string()).unwrap();
    sf().args(["tune", "--run"])
        .arg(&plan)
        .assert()
        .failure()
        .stderr(contains("adapter arguments exceed 64 KiB"));
}

#[test]
fn quality_beats_fast_wrong_and_holdout_is_never_used_for_selection() {
    let d = tempdir().unwrap();
    let file = d.path().join("cases");
    let write = |rows: &[Value]| {
        fs::write(
            &file,
            rows.iter()
                .map(Value::to_string)
                .collect::<Vec<_>>()
                .join("\n"),
        )
        .unwrap()
    };
    let good = row("good", "q", "train", 10., true);
    let bad = row("bad", "q", "train", 1., false);
    write(&[good.clone(), bad.clone()]);
    let data = report(sf().args(["score", "--json"]).arg(&file));
    assert_eq!(data["scores"][0]["recall_at_100"], 0.);
    assert!(data["scores"][0]["first_relevant_ms"].is_null());
    let tune = || {
        let mut cmd = sf();
        cmd.args(["tune", "--json"]).arg(&file);
        cmd
    };
    write(&[
        good.clone(),
        bad.clone(),
        row("good", "other", "holdout", 11., true),
        row("bad", "other", "holdout", 1., true),
    ]);
    let data = report(&mut tune());
    assert_eq!(data["selected"], "good");
    assert_eq!(data["accepted"], true);
    tune().args(["--max-rss-mib", "30"]).assert().failure();
    write(&[
        good.clone(),
        bad.clone(),
        row("good", "other", "holdout", 10., false),
        row("bad", "other", "holdout", 1., true),
    ]);
    let out = tune().assert().failure();
    let v: Value = serde_json::from_slice(&out.get_output().stdout).unwrap();
    assert_eq!(v["data"]["accepted"], false);
    assert_eq!(v["data"]["selected"], "good");
    write(&[good.clone(), row("good", "q", "holdout", 1., true)]);
    tune().assert().failure().stderr(contains("overlaps"));
    write(&[good.clone(), row("other", "q2", "train", 1., true)]);
    tune().assert().failure().stderr(contains("coverage"));
    write(&[good, bad.clone(), bad]);
    tune().assert().failure().stderr(contains("duplicate"));
}

#[test]
fn agent_tune_replaces_a_baseline_only_on_paired_evidence() {
    let d = tempdir().unwrap();
    let file = d.path().join("runs.jsonl");
    let write = |holdout: usize, new_cost: f64| {
        let mut lines = String::new();
        for i in 0..=holdout {
            let split = if i == 0 { "train" } else { "holdout" };
            for (config, cost) in [("old", 0.20), ("new", new_cost)] {
                for run in 1..=2 {
                    let row = json!({"config":config,"task_id":format!("t{i}"),"split":split,"run":run,
                        "model":"m","prompt_hash":config,"accepted":true,"score":0.9,
                        "ms":1000,"total_tokens":5000,"cost_usd":cost});
                    lines.push_str(&format!("{row}\n"));
                }
            }
        }
        fs::write(&file, lines).unwrap();
    };
    let tune = |extra: &[&str]| {
        let mut c = sf();
        c.arg("agent-tune").arg(&file).args(["--objective", "cost"]);
        c.args(extra);
        c
    };
    let paid = ["--baseline", "old", "--tuning-cost-usd", "5"];

    write(10, 0.10);
    let data = report(tune(&paid).arg("--json"));
    assert_eq!(data["comparison"]["verdict"], "improved");
    assert_eq!(data["comparison"]["tasks"], 10);
    assert_eq!(data["amortization"]["break_even_tasks"], 50);
    assert_eq!(data["holdout"]["runs"], 20);
    assert_eq!(data["holdout"]["prompt_hash"], "new");
    tune(&paid)
        .assert()
        .success()
        .stdout(contains("recovered after about 50 tasks"));

    // Without a baseline a 0.5% gap still names a pick; against one it is noise.
    write(10, 0.199);
    tune(&[]).assert().success();
    tune(&paid)
        .assert()
        .failure()
        .stdout(contains("verdict: unclear").and(contains("is not recovered")))
        .stderr(contains("do not promote"));
    write(3, 0.10);
    tune(&paid)
        .assert()
        .failure()
        .stdout(contains("cannot support a verdict"));
    tune(&["--baseline", "typo"])
        .assert()
        .failure()
        .stderr(contains("has no train rows"));
    tune(&["--tuning-cost-usd", "5"])
        .assert()
        .failure()
        .stderr(contains("--baseline"));
}

#[test]
fn agent_tune_reads_the_documented_example_and_mcp_shows_the_report() {
    let example = concat!(
        env!("CARGO_MANIFEST_DIR"),
        "/docs/examples/agent-runs.jsonl"
    );
    let d = tempdir().unwrap();
    let saved = d.path().join("report.json");
    // The cheapest setup fails a task, the next cheapest one passes them all.
    for objective in ["balanced", "cost", "tokens", "latency"] {
        let data = report(sf().args(["agent-tune", "--json", "--objective", objective, example]));
        assert_eq!(data["selected"], "small-checked", "{objective}");
        assert_eq!(data["accepted"], true);
    }
    sf().args(["agent-tune", "--max-cost-usd", "0.03", example])
        .assert()
        .failure()
        .stderr(contains("do not promote"));
    sf().args(["agent-tune", "--objective", "fast", example])
        .assert()
        .failure()
        .stderr(contains("balanced, cost, tokens, latency"));
    sf().args(["agent-tune", example, "--save"])
        .arg(&saved)
        .assert()
        .success();
    let input = [
        json!({"jsonrpc":"2.0","id":1,"method":"initialize","params":{"protocolVersion":"2025-11-25"}}),
        json!({"jsonrpc":"2.0","method":"notifications/initialized"}),
        json!({"jsonrpc":"2.0","id":2,"method":"tools/call","params":{"name":"superfine_report","arguments":{}}}),
    ]
    .map(|v| v.to_string())
    .join("\n");
    let out = sf()
        .arg("mcp")
        .arg(&saved)
        .write_stdin(input + "\n")
        .assert()
        .success();
    let raw = std::str::from_utf8(&out.get_output().stdout).unwrap();
    let last: Value = serde_json::from_str(raw.lines().last().unwrap()).unwrap();
    let data = &last["result"]["structuredContent"]["data"];
    assert_eq!(data["selected"], "small-checked");
    assert_eq!(data["objective"], "balanced");
}

#[cfg(unix)]
#[test]
fn explicit_plan_executes_only_the_winner_on_holdout() {
    let d = tempdir().unwrap();
    let plan = json!({"configs":[
        {"name":"accurate","argv":["sh","-c","echo \"$1\" >> log; echo '[{\"id\":\"hit\"}]'","test","{query}"]},
        {"name":"empty","argv":["sh","-c","echo \"$1\" >> log; echo '[]'","test","{query}"]}],
        "queries":[{"query":"one two","split":"train","relevance":{"hit":1}},{"query":"held","split":"holdout","relevance":{"hit":1}}]});
    fs::write(d.path().join("plan"), plan.to_string()).unwrap();
    let data = report(
        sf().current_dir(d.path())
            .args(["tune", "--json", "--run", "plan"]),
    );
    assert_eq!(data["selected"], "accurate");
    assert_eq!(data["holdout"]["success_rate"], 1.);
    assert_eq!(
        fs::read_to_string(d.path().join("log")).unwrap(),
        "one two\none two\nheld\n"
    );
}

#[test]
fn history_rejects_mismatched_cases_and_gates_regressions() {
    let d = tempdir().unwrap();
    let data = |cmd: &str, ms: f64| {
        json!({"schema":"superfine/3","kind":"race","data":{
        "rounds":10,"planned_looks":[10],"platform":["os","arch"],"warmup":1,
        "commands":[{"command":cmd,"samples":vec![json!({"ms":ms,"cpu_ms":0.1});10]}]}})
    };
    let old = d.path().join("old");
    let new = d.path().join("new");
    fs::write(&old, data("same", 5.).to_string()).unwrap();
    fs::write(&new, data("same", 6.).to_string()).unwrap();
    let compare = || {
        let mut c = sf();
        c.args(["compare", "--json"]).arg(&old).arg(&new);
        c
    };
    let out = report(&mut compare());
    assert_eq!(out["commands"][0]["verdict"], "slower");
    compare().arg("--fail-on-regression").assert().failure();
    fs::write(&new, data("unrelated", 4.).to_string()).unwrap();
    compare().assert().failure().stderr(contains("must match"));
}

#[test]
fn mcp_enforces_handshake_and_only_reads_one_summary() {
    let d = tempdir().unwrap();
    let file = d.path().join("report");
    fs::write(&file,r#"{"schema":"superfine/3","kind":"race","data":{"commands":[{"command":"sensitive","samples":[1],"signal":"mixed"}]}}"#).unwrap();
    let input=[
        json!({"jsonrpc":"2.0","id":0,"method":"tools/list"}),
        json!({"jsonrpc":"2.0","id":1,"method":"initialize","params":{"protocolVersion":"2025-11-25"}}),
        json!({"jsonrpc":"2.0","method":"notifications/initialized"}),
        json!({"jsonrpc":"2.0","id":2,"method":"tools/list"}),
        json!({"jsonrpc":"2.0","id":3,"method":"tools/call","params":{"name":"superfine_report","arguments":{}}}),
        json!({"jsonrpc":"2.0","id":4,"method":"tools/call","params":{"name":"superfine_report","arguments":{"path":"/tmp"}}}),
        json!({"jsonrpc":"2.0","id":5,"method":"tools/call","params":{"name":"exec"}})
    ].iter().map(Value::to_string).collect::<Vec<_>>().join("\n");
    let out = sf()
        .arg("mcp")
        .arg(file)
        .write_stdin(input + "\n")
        .assert()
        .success();
    let raw = std::str::from_utf8(&out.get_output().stdout).unwrap();
    assert!(!raw.contains("sensitive"));
    let v: Vec<Value> = raw
        .lines()
        .map(|l| serde_json::from_str(l).unwrap())
        .collect();
    assert_eq!(v.len(), 6);
    assert!(v[0]["error"].is_object());
    assert_eq!(v[2]["result"]["tools"].as_array().unwrap().len(), 1);
    assert_eq!(
        v[3]["result"]["structuredContent"]["data"]["commands"][0]["signal"],
        "mixed"
    );
    assert!(v[4]["error"].is_object() && v[5]["error"].is_object());
}

#[test]
fn http_counts_errors_and_bytes_without_recording_the_url() {
    use std::{
        io::{BufRead, BufReader, Write},
        net::TcpListener,
    };
    let socket = TcpListener::bind("127.0.0.1:0").unwrap();
    let url = format!("http://{}/?secret=hidden", socket.local_addr().unwrap());
    let _server = std::thread::spawn(move || {
        for code in ["200 OK", "503 Busy"] {
            let (mut client, _) = socket.accept().unwrap();
            let mut reader = BufReader::new(&client);
            let mut s = String::new();
            while reader.read_line(&mut s).unwrap() > 0 && !s.ends_with("\r\n\r\n") {}
            write!(
                client,
                "HTTP/1.1 {code}\r\nContent-Length: 2\r\nConnection: close\r\n\r\nok"
            )
            .unwrap();
        }
    });
    let out = sf()
        .env("NO_PROXY", "127.0.0.1")
        .env("no_proxy", "127.0.0.1")
        .args(["http", "-r", "2", "--jobs", "2", "--json", &url])
        .assert()
        .failure();
    let v: Value = serde_json::from_slice(&out.get_output().stdout).unwrap();
    assert_eq!(v["data"]["error_rate"], 0.5);
    assert_eq!(v["data"]["latency_ms"]["count"], 1);
    assert_eq!(v["data"]["samples"][0]["bytes"], 2);
    assert!(!v.to_string().contains("hidden"));
}

#[cfg(unix)]
#[test]
fn http_warmup_and_compressed_request_realistic_transfer() {
    use std::{
        io::{BufRead, BufReader, Write},
        net::TcpListener,
        sync::{Arc, Mutex},
    };
    let socket = TcpListener::bind("127.0.0.1:0").unwrap();
    let url = format!("http://{}/?secret=hidden", socket.local_addr().unwrap());
    let seen = Arc::new(Mutex::new(Vec::<String>::new()));
    let seen_srv = seen.clone();
    let _server = std::thread::spawn(move || {
        for _ in 0..3 {
            let (mut client, _) = socket.accept().unwrap();
            let mut reader = BufReader::new(&client);
            let mut headers = String::new();
            while reader.read_line(&mut headers).unwrap() > 0 && !headers.ends_with("\r\n\r\n") {}
            seen_srv.lock().unwrap().push(headers.to_lowercase());
            write!(
                client,
                "HTTP/1.1 200 OK\r\nContent-Length: 2\r\nConnection: close\r\n\r\nok"
            )
            .unwrap();
        }
    });
    let out = sf()
        .env("NO_PROXY", "127.0.0.1")
        .env("no_proxy", "127.0.0.1")
        .args([
            "http",
            "-r",
            "2",
            "--warmup",
            "1",
            "--compressed",
            "--json",
            &url,
        ])
        .assert()
        .success();
    let v: Value = serde_json::from_slice(&out.get_output().stdout).unwrap();
    assert_eq!(v["data"]["warmup"], 1);
    assert_eq!(v["data"]["compressed"], true);
    assert_eq!(v["data"]["requests"], 2);
    assert_eq!(v["data"]["successful"], 2);
    assert!(v["data"]["first_warmup_ms"].is_number());
    assert_eq!(v["data"]["samples"].as_array().unwrap().len(), 2);
    let headers = seen.lock().unwrap();
    assert_eq!(headers.len(), 3);
    assert!(headers.iter().all(|h| h.contains("accept-encoding")));
    assert!(!v.to_string().contains("hidden"));
}

#[cfg(unix)]
#[test]
fn http_compares_multiple_endpoints_in_balanced_rounds() {
    use std::{
        io::{BufRead, BufReader, Write},
        net::TcpListener,
        thread,
        time::Duration,
    };
    let socket = TcpListener::bind("127.0.0.1:0").unwrap();
    let addr = socket.local_addr().unwrap();
    let fast = format!("http://{addr}/fast?secret=hidden");
    let slow = format!("http://{addr}/slow?secret=hidden");
    let _server = thread::spawn(move || {
        for _ in 0..16 {
            let (mut client, _) = socket.accept().unwrap();
            let mut reader = BufReader::new(&client);
            let mut line = String::new();
            reader.read_line(&mut line).unwrap();
            let mut headers = String::new();
            while reader.read_line(&mut headers).unwrap() > 0 && !headers.ends_with("\r\n\r\n") {}
            if line.contains("/slow") {
                thread::sleep(Duration::from_millis(20));
            }
            write!(
                client,
                "HTTP/1.1 200 OK\r\nContent-Length: 2\r\nConnection: close\r\n\r\nok"
            )
            .unwrap();
        }
    });
    let out = sf()
        .env("NO_PROXY", "127.0.0.1")
        .env("no_proxy", "127.0.0.1")
        .args(["http", "-r", "8", "--json", &fast, &slow])
        .assert()
        .success();
    let v: Value = serde_json::from_slice(&out.get_output().stdout).unwrap();
    let results = v["data"]["results"].as_array().unwrap();
    assert_eq!(results.len(), 2);
    assert_eq!(v["data"]["rounds"], 8);
    assert_eq!(results[0]["successful"], 8);
    assert_eq!(results[1]["successful"], 8);
    assert_eq!(results[0]["bytes_median"].as_f64(), Some(2.0));
    assert_eq!(results[1]["vs_first"]["verdict"], "slower");
    assert!(
        results[1]["vs_first"]["change_pct"]["median"]
            .as_f64()
            .unwrap()
            > 0.
    );
    assert!(!v.to_string().contains("hidden"));

    // The MCP summary of a comparison keeps the per-endpoint results.
    let d = tempdir().unwrap();
    let saved = d.path().join("http.json");
    std::fs::write(&saved, &out.get_output().stdout).unwrap();
    let input = [
        json!({"jsonrpc":"2.0","id":1,"method":"initialize","params":{"protocolVersion":"2025-11-25"}}),
        json!({"jsonrpc":"2.0","method":"notifications/initialized"}),
        json!({"jsonrpc":"2.0","id":2,"method":"tools/call","params":{"name":"superfine_report","arguments":{}}}),
    ]
    .map(|v| v.to_string())
    .join("\n");
    let reply = sf()
        .arg("mcp")
        .arg(&saved)
        .write_stdin(input + "\n")
        .assert()
        .success();
    let raw = std::str::from_utf8(&reply.get_output().stdout).unwrap();
    let last: Value = serde_json::from_str(raw.lines().last().unwrap()).unwrap();
    let data = &last["result"]["structuredContent"]["data"];
    assert_eq!(data["rounds"], 8);
    assert_eq!(data["results"][1]["vs_first"]["verdict"], "slower");
    assert!(data["results"][0].get("samples").is_none());
}

#[test]
fn http_rejects_jobs_for_comparisons_before_any_request() {
    let socket = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
    socket.set_nonblocking(true).unwrap();
    let url = format!("http://{}/", socket.local_addr().unwrap());
    sf().env("NO_PROXY", "127.0.0.1")
        .env("no_proxy", "127.0.0.1")
        .args([
            "http",
            "--jobs",
            "2",
            "--warmup",
            "1",
            "--timeout-ms",
            "500",
        ])
        .args([&url, &url])
        .assert()
        .failure()
        .stderr(contains("only supported with a single URL"));
    assert_eq!(
        socket.accept().unwrap_err().kind(),
        std::io::ErrorKind::WouldBlock
    );
}

#[cfg(unix)]
#[test]
fn batch_keeps_item_boundaries_order_and_exact_bytes() {
    let d = tempdir().unwrap();
    let path = d.path().join("items");
    fs::write(&path, "a b\0c\nd\0$(false)\0last\0").unwrap();
    sf().args(["batch", "--null", "--verify", "--size", "3", "--input"])
        .arg(path)
        .arg("printf '%s\\n'")
        .assert()
        .success()
        .stdout("a b\nc\nd\n$(false)\nlast\n");
    sf().args(["batch", "--input", "-", "--size", "2", "--verify", "echo"])
        .write_stdin("first\nsecond\n")
        .assert()
        .failure()
        .stdout("")
        .stderr(contains("differs"));
    sf().args(["batch", "--input", "-", "--size", "1", "echo"])
        .write_stdin("ok\n--flag\n")
        .assert()
        .failure()
        .stdout("")
        .stderr(contains("option-like"));
    sf().args(["batch", "--input", "-", "false"])
        .write_stdin("")
        .assert()
        .success()
        .stdout("");
    sf().args(["batch", "--input", "-", "false"])
        .write_stdin("x\n")
        .assert()
        .failure()
        .stderr(contains("batch failed"));
}

#[test]
fn streaming_json_preserves_every_variant_and_summary() {
    let d = tempdir().unwrap();
    let file = d.path().join("snapshot.json");
    let lines = d.path().join("records.jsonl");
    let out = sf()
        .args([
            "--style=none",
            "--debug-mode",
            "-r",
            "3",
            "-P",
            "n",
            "1",
            "36",
            "--export-json",
        ])
        .arg(&file)
        .arg("--export-json-lines")
        .arg(&lines)
        .arg("sleep {n}")
        .assert()
        .success();
    assert!(out.get_output().stdout.is_empty());
    let json: Value = serde_json::from_slice(&fs::read(file).unwrap()).unwrap();
    let records = fs::read_to_string(lines).unwrap();
    let independent = records
        .lines()
        .map(|s| serde_json::from_str::<Value>(s).unwrap()["results"][0].clone())
        .collect::<Vec<_>>();
    assert_eq!(json["schema_version"], 2);
    assert_eq!(json["results"].as_array().unwrap().len(), 36);
    assert_eq!(json["results"], Value::Array(independent));
    assert_eq!(
        json["results"][35]["summary"]["time_wall_clock"]["median"],
        36.
    );
}

#[cfg(unix)]
fn phase<'a>(command: &'a Value, name: &str) -> &'a Value {
    command["phases"]
        .as_array()
        .unwrap()
        .iter()
        .find(|p| p["phase"] == name)
        .unwrap_or_else(|| panic!("missing phase {} in {}", name, command))
}

#[cfg(unix)]
#[test]
fn phases_time_marks_files_and_exit_in_order() {
    let d = tempdir().unwrap();
    let data = report(
        sf().args(["phases", "-r", "2", "--json", "--dir"])
            .arg(d.path())
            .args(["--prepare", "rm -f made"])
            .args(["--mark", "half=mid", "--mark-file", "made=made"])
            .arg(
                "sh -c 'echo start; sleep 0.1; echo mid >&2; sleep 0.1; echo x > made; sleep 0.1'",
            ),
    );
    let command = &data["commands"][0];
    let at = |name: &str| {
        assert_eq!(phase(command, name)["seen"], 2, "{}", name);
        phase(command, name)["at_ms"]["median"].as_f64().unwrap()
    };
    assert!(at("spawned") <= at("first_output"));
    assert!(at("half") - at("first_output") > 80.);
    assert!(at("made") - at("half") > 80.);
    assert!(at("exit") - at("made") > 80.);
    assert_eq!(phase(command, "half")["kind"], "waiting");
}

#[cfg(unix)]
#[test]
fn phases_stop_the_whole_group_and_report_failures() {
    let d = tempdir().unwrap();
    let late = d.path().join("late");
    // The helper would write the file after two seconds if it survived the stop.
    let command = "sh -c '(sleep 2; echo x > late) & echo ready; sleep 20'";
    let start = std::time::Instant::now();
    let data = report(
        sf().args([
            "phases", "-r", "1", "--json", "--until", "ok", "--mark", "ok=ready",
        ])
        .arg("--dir")
        .arg(d.path())
        .arg(command),
    );
    assert!(start.elapsed().as_secs() < 8);
    assert!(data["commands"][0]["phases"]
        .as_array()
        .unwrap()
        .iter()
        .all(|p| p["phase"] != "exit"));
    std::thread::sleep(std::time::Duration::from_millis(2300));
    assert!(!late.exists());

    for (args, message) in [
        (&["--timeout-ms", "200", "sleep 20"][..], "timed out"),
        (&["sh -c 'echo a; exit 3'"], "exit status: 3"),
        (&["--mark", "never=xyz", "echo a"], "never 0/1"),
        (&["--mark", "exit=a", "echo a"], "already taken"),
        (&["--until", "nope", "echo a"], "nope"),
    ] {
        sf().args(["phases", "-r", "1"])
            .args(args)
            .assert()
            .failure()
            .stderr(contains(message));
    }
}

#[cfg(unix)]
#[test]
fn phases_give_interactive_programs_a_terminal_that_answers() {
    // Asks for the cursor position and prints only after a terminal replied.
    let script = "test -t 0 && test -t 1 || exit 9; stty raw -echo; printf \"\\033[6n\"; \
                  head -c 6 >/dev/null; printf seen; sleep 20";
    let data = report(sf().args([
        "phases",
        "-r",
        "1",
        "--json",
        "--tty",
        "--timeout-ms",
        "8000",
        "--until",
        "first_text",
        &format!("sh -c '{script}'"),
    ]));
    let command = &data["commands"][0];
    assert!(phase(command, "first_text")["at_ms"]["median"]
        .as_f64()
        .is_some());
}

#[cfg(any(target_os = "macos", target_os = "linux"))]
#[test]
fn phases_tree_names_helpers_and_replaced_executables() {
    let d = tempdir().unwrap();
    let save = d.path().join("phases.json");
    let data = report(
        sf().args(["phases", "-r", "1", "--tree", "--json", "--save"])
            .arg(&save)
            .arg("sh -c 'sleep 0.2; secret=hunter2; exec sleep 0.2'"),
    );
    let tree = data["commands"][0]["samples"][0]["tree"]
        .as_array()
        .unwrap();
    assert!(tree
        .iter()
        .any(|e| e["name"] == "sleep" && e["depth"] == 0 && e["replaced"].is_string()));
    assert!(tree.iter().any(|e| e["depth"] == 1));
    assert!(!json!(tree).to_string().contains("hunter2"));

    let input = [
        json!({"jsonrpc":"2.0","id":1,"method":"initialize","params":{"protocolVersion":"2025-11-25"}}),
        json!({"jsonrpc":"2.0","method":"notifications/initialized"}),
        json!({"jsonrpc":"2.0","id":2,"method":"tools/call","params":{"name":"superfine_report","arguments":{}}}),
    ]
    .iter()
    .map(|v| format!("{v}\n"))
    .collect::<String>();
    let out = sf().arg("mcp").arg(&save).write_stdin(input).assert();
    let out = String::from_utf8(out.success().get_output().stdout.clone()).unwrap();
    assert!(out.contains("longest_step"));
    assert!(!out.contains("hunter2") && !out.contains("samples"));
}

#[cfg(unix)]
#[test]
fn search_confirms_a_real_gain_and_rejects_wrong_or_broken_candidates() {
    let base = ["search", "-r", "2", "--confirm", "10", "--json"];
    let data = report(
        sf().args(base)
            .args(["--check", "--param", "pause=0.2,0.02,0", "--param"])
            .arg("mode=ok,wrong,broken")
            .arg("sh -c 'sleep {pause}; case {mode} in ok) echo x;; wrong) echo y;; *) exit 1;; esac'"),
    );
    // Only pause=0.02 and pause=0 with mode=ok are both faster and correct.
    assert_eq!(data["rejected"], 6);
    assert_eq!(data["winner"]["mode"], "ok");
    assert_ne!(data["winner"]["pause"], "0.2");
    assert_eq!(data["confirmation"]["verdict"], "faster");
    assert_eq!(data["accepted"], true);

    sf().args(base)
        .args(["--param", "pause=0,0.1", "sleep {pause}"])
        .assert()
        .failure()
        .stderr(contains("keep the baseline"));
    sf().args(base)
        .args(["--param", "code=1,0", "sh -c 'exit {code}'"])
        .assert()
        .failure()
        .stderr(contains("the baseline failed"));
}

#[test]
fn engines_are_listed_and_never_installed_implicitly() {
    let d = tempdir().unwrap();
    let engines = d.path().join("engines");
    let mut check = sf();
    let data =
        report(
            check
                .env("SUPERFINE_ENGINES", &engines)
                .args(["initialize", "--check", "--json"]),
        );
    let list = data["engines"].as_array().unwrap();
    assert!(list.iter().any(|e| e["name"] == "opik"));
    assert!(list.iter().all(|e| e["state"] == "missing"));
    for args in [
        &["with", "optuna", "python", "-c", "pass"][..],
        &[
            "search", "--engine", "optuna", "--param", "x=1,2", "echo {x}",
        ],
        &[
            "search", "--engine", "rustuna", "--param", "x=1,2", "echo {x}",
        ],
    ] {
        sf().env("SUPERFINE_ENGINES", &engines)
            .args(args)
            .assert()
            .failure()
            .stderr(contains("superfine init rustuna"));
    }
    // A receipt from another version, or an interrupted install, is not "ready".
    fs::create_dir_all(engines.join("gepa")).unwrap();
    fs::create_dir_all(engines.join("rustuna")).unwrap();
    fs::write(engines.join("rustuna/superfine.json"), "{}").unwrap();
    let mut again = sf();
    let data = report(
        again
            .env("SUPERFINE_ENGINES", &engines)
            .args(["init", "--check", "--json"]),
    );
    let state = |name: &str| {
        let list = data["engines"].as_array().unwrap();
        list.iter().find(|e| e["name"] == name).unwrap()["state"].clone()
    };
    assert_eq!(state("gepa"), "incomplete");
    assert_eq!(state("rustuna"), "outdated");
}

#[cfg(unix)]
fn optuna_shim_hash() -> String {
    let mut hash = 0xcbf29ce484222325u64;
    for byte in include_bytes!("../src/lab/optuna_shim.py") {
        hash ^= u64::from(*byte);
        hash = hash.wrapping_mul(0x100000001b3);
    }
    format!("{hash:016x}")
}

#[cfg(unix)]
#[test]
fn rustuna_backend_is_used_directly_and_for_the_optuna_alias() {
    let d = tempdir().unwrap();
    let engines = d.path().join("engines");
    let bin = engines.join("rustuna/bin");
    fs::create_dir_all(&bin).unwrap();
    fs::write(
        engines.join("rustuna/superfine.json"),
        format!(
            r#"{{"packages":["rustuna==0.3.1"],"not_newer_than":"2026-12-20T00:00:00Z","python":"3.13","optuna_shim":"{}"}}"#,
            optuna_shim_hash()
        ),
    )
    .unwrap();
    let worker = bin.join("python");
    fs::write(
        &worker,
        r#"#!/bin/sh
if [ "${1:-}" != "-I" ]; then
  printf 'python=%s\n' "$0"
  exit 0
fi
while IFS= read -r line; do
  case "$line" in
    *\"op\":\"ask\"*) printf '{"x":1}\n';;
    *\"op\":\"tell\"*) printf '{}\n';;
    *\"op\":\"importance\"*) printf '{"x":1.0}\n';;
  esac
done
"#,
    )
    .unwrap();
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        fs::set_permissions(&worker, fs::Permissions::from_mode(0o755)).unwrap();
    }

    for selected in ["rustuna", "optuna"] {
        let data = report(sf().env("SUPERFINE_ENGINES", &engines).args([
            "search",
            "--engine",
            selected,
            "-r",
            "1",
            "--trials",
            "2",
            "--confirm",
            "6",
            "--json",
            "--check",
            "--param",
            "x=0.2,0.01",
            "sh -c 'sleep {x}; echo ok'",
        ]));
        assert_eq!(data["engine"], "rustuna");
        assert_eq!(data["winner"]["x"], "0.01");
        assert_eq!(data["importance"]["x"], 1.0);
        assert_eq!(data["accepted"], true);
    }

    let out = sf()
        .env("SUPERFINE_ENGINES", &engines)
        .args(["with", "optuna", "python", "-c", "pass"])
        .output()
        .unwrap();
    assert!(out.status.success());
    let stdout = String::from_utf8(out.stdout).unwrap();
    assert!(stdout.contains(
        engines
            .join("rustuna/bin/python")
            .to_string_lossy()
            .as_ref()
    ));
}

#[cfg(unix)]
#[test]
fn search_stops_the_confirmation_early_when_every_round_is_clear() {
    // A loaded host can exceed the default limit of sf().
    const LOADED: std::time::Duration = std::time::Duration::from_secs(60);
    let data = report(sf().timeout(LOADED).args([
        "search",
        "-r",
        "2",
        "--confirm",
        "20",
        "--json",
        "--param",
        "pause=0.3,0",
        "sleep {pause}",
    ]));
    let c = &data["confirmation"];
    assert_eq!(c["verdict"], "faster");
    assert_eq!(c["planned_looks"], json!([10, 20]));
    assert_eq!(
        (c["rounds"].as_u64(), c["stopped"].as_str()),
        (Some(10), Some("early"))
    );
    assert_eq!(c["planned_rounds"], 20);
    assert_eq!(c["change_pct"]["count"], 10);
    // 2 rounds of baseline and candidate, then 10 confirmation pairs instead of 20.
    assert_eq!(data["executions"], 24);

    // Twelve rounds leave too little for an early look: all rounds run, as before.
    let data = report(sf().timeout(LOADED).args([
        "search",
        "-r",
        "2",
        "--confirm",
        "12",
        "--json",
        "--param",
        "pause=0.3,0",
        "sleep {pause}",
    ]));
    let c = &data["confirmation"];
    assert_eq!(c["planned_looks"], json!([12]));
    assert_eq!(
        (c["rounds"].as_u64(), c["stopped"].as_str()),
        (Some(12), Some("planned"))
    );
    assert_eq!(data["executions"], 28);
}

#[cfg(unix)]
#[test]
fn a_candidate_dropped_by_halving_never_wins() {
    let d = tempdir().unwrap();
    // a and b lead the first two rounds and slow down later; c is dropped before that.
    let script = "echo >> n-{x}; n=$(wc -l < n-{x}); case {x}-$((n > 2)) in \
                  base-*) sleep 0.2;; c-*) sleep 0.05;; *-1) sleep 0.1;; esac";
    // The exit status depends on the confirmation, which a busy host can spoil.
    let out = sf()
        .args(["search", "-r", "2", "--confirm", "6", "--json", "--dir"])
        .arg(d.path())
        .args(["--param", "x=base,a,b,c"])
        .arg(format!("sh -c '{script}'"))
        .output()
        .unwrap();
    let data: Value = serde_json::from_slice(&out.stdout).unwrap();
    let winner = data["data"]["winner"]["x"].as_str().unwrap();
    assert!(winner == "a" || winner == "b", "{}", winner);
}

#[cfg(unix)]
mod tournament {
    use super::*;

    /// NAME TOKENS FAIL_EVERY PROMPT: solves the task unless its number divides FAIL_EVERY.
    const AGENT: &str = r#"n=$(printf %s "$4" | tr -dc 0-9)
echo x >> "$COUNT"
case $1 in
  outage) echo "rate limit" >&2; exit 1;;
  hang) sleep 30;;
esac
[ $((n % $3)) -eq 0 ] || echo ok > result.txt
echo "{\"superfine\":{\"total_tokens\":$2,\"cost_usd\":0.0$2}}"
"#;

    struct Lab(tempfile::TempDir);

    impl Lab {
        fn new() -> Self {
            let d = tempdir().unwrap();
            fs::write(d.path().join("agent.sh"), AGENT).unwrap();
            fs::create_dir(d.path().join("fixture")).unwrap();
            fs::write(d.path().join("fixture/seed.txt"), "seed").unwrap();
            Self(d)
        }

        fn setup(name: &str, tokens: u32, fail_every: u32) -> Value {
            json!({"name":name,"argv":["sh","{plan}/agent.sh",name,tokens.to_string(),fail_every.to_string(),"{prompt}"]})
        }

        fn plan(&self, configs: &[Value], extra: Value) {
            let tasks: Vec<Value> = (1..=20)
                .map(|i| {
                    json!({"id":format!("t{i}"),"prompt":format!("task {i}"),"dir":"fixture",
                        "split":if i % 2 == 0 {"holdout"} else {"train"},
                        "check":["sh","-c","test -s result.txt && test -s seed.txt"]})
                })
                .collect();
            let mut plan = json!({"baseline":"now","configs":configs,"tasks":tasks});
            for (k, v) in extra.as_object().unwrap() {
                plan[k] = v.clone();
            }
            fs::write(self.0.path().join("plan.json"), plan.to_string()).unwrap();
        }

        fn run(&self, extra: &[&str]) -> Command {
            let mut c = sf();
            c.current_dir(self.0.path())
                .env("COUNT", self.0.path().join("count"))
                .timeout(std::time::Duration::from_secs(60))
                .args(["tournament", "plan.json", "-o", "rows.jsonl", "--objective"])
                .arg("tokens")
                .args(extra);
            c
        }

        fn starts(&self) -> usize {
            fs::read_to_string(self.0.path().join("count")).map_or(0, |s| s.lines().count())
        }
    }

    #[test]
    fn finds_the_better_setup_with_fewer_runs_and_continues_files() {
        let lab = Lab::new();
        let s = Lab::setup;
        lab.plan(
            &[
                s("now", 500, 99),
                s("lean", 250, 99),
                s("broken", 50, 1),
                s("slow", 900, 99),
                s("half", 60, 3),
            ],
            json!({}),
        );
        lab.run(&["--dry-run"])
            .assert()
            .success()
            .stdout(contains("would take 100"));
        assert_eq!(lab.starts(), 0);
        // Interrupted by a limit, then continued without repeating a run.
        lab.run(&["--max-runs", "7"])
            .assert()
            .failure()
            .stderr(contains("the same command continues").and(contains("--max-runs is reached")));
        assert_eq!(lab.starts(), 7);
        let mut torn = fs::read_to_string(lab.0.path().join("rows.jsonl")).unwrap();
        torn.push_str("{\"config\":\"now\",\"ta");
        fs::write(lab.0.path().join("rows.jsonl"), torn).unwrap();
        let data = report(&mut lab.run(&["--json", "--jobs", "2"]));
        assert_eq!(data["champion"], "lean");
        assert_eq!(data["accepted"], true);
        let executed = data["runs"]["executed"].as_u64().unwrap() as usize;
        assert_eq!(executed + 7, lab.starts());
        assert!(lab.starts() < 60, "{}", lab.starts());
        // Holdout runs only for the two finalists.
        let rows = fs::read_to_string(lab.0.path().join("rows.jsonl")).unwrap();
        let rows: Vec<Value> = rows
            .lines()
            .map(|l| serde_json::from_str(l).unwrap())
            .collect();
        assert_eq!(rows.len(), lab.starts());
        assert!(rows
            .iter()
            .filter(|r| r["split"] == "holdout")
            .all(|r| r["config"] == "now" || r["config"] == "lean"));
        // Same name, other command: old rows must not speak for it.
        lab.plan(&[s("now", 500, 99), s("lean", 240, 99)], json!({}));
        lab.run(&[])
            .assert()
            .failure()
            .stderr(contains("'lean' changed"));
    }

    #[test]
    fn an_outage_is_not_a_verdict() {
        let lab = Lab::new();
        lab.plan(
            &[Lab::setup("now", 5, 99), Lab::setup("outage", 1, 99)],
            json!({}),
        );
        // One worker alternates the setups, so breaks are never consecutive: they count.
        lab.run(&[])
            .assert()
            .failure()
            .stderr(contains("baseline stays"));
        let lab = Lab::new();
        lab.plan(
            &[Lab::setup("now", 5, 99), Lab::setup("x", 1, 99)],
            json!({}),
        );
        let gone = json!({"name":"now","argv":["sh","-c","echo limit >&2; exit 1"]});
        let same = json!({"name":"x","argv":["sh","-c","echo limit >&2; exit 1 #"]});
        lab.plan(&[gone, same], json!({}));
        lab.run(&[])
            .assert()
            .failure()
            .stderr(contains("3 runs in a row broke").and(contains("limit")));
        assert_eq!(
            fs::read_to_string(lab.0.path().join("rows.jsonl")).unwrap(),
            ""
        );
    }

    #[test]
    fn a_hopeless_final_stops_early_and_timeouts_fail() {
        let lab = Lab::new();
        // Better on odd training tasks, but it fails every second holdout task.
        lab.plan(
            &[Lab::setup("now", 500, 99), Lab::setup("overfit", 100, 2)],
            json!({}),
        );
        let out = lab.run(&["--json"]).output().unwrap();
        assert!(!out.status.success());
        let v: Value = serde_json::from_slice(&out.stdout).unwrap();
        assert_eq!(v["data"]["champion"], "now");
        assert_eq!(v["data"]["generations"][0]["stopped_early"], true);
        assert!(lab.starts() < 40, "{}", lab.starts());

        let lab = Lab::new();
        lab.plan(
            &[Lab::setup("now", 5, 99), Lab::setup("hang", 1, 99)],
            json!({}),
        );
        lab.run(&["--timeout-ms", "300"])
            .assert()
            .failure()
            .stdout(contains("now stays"));
    }

    #[test]
    fn learning_keeps_a_champion_and_proposals_see_only_training() {
        let lab = Lab::new();
        let script = r#"cp "$1" "seen-$(ls | grep -c seen-).json"
t=$(ls | grep -c seen-); t=$((400 - 100 * t))
echo "{\"configs\":[{\"name\":\"try-$t\",\"argv\":[\"sh\",\"{plan}/agent.sh\",\"try\",\"$t\",\"99\",\"{prompt}\"]}]}""#;
        fs::write(lab.0.path().join("propose.sh"), script).unwrap();
        lab.plan(
            &[Lab::setup("now", 500, 99)],
            json!({"propose":["sh","propose.sh","{request}"]}),
        );
        let data = report(&mut lab.run(&["--json", "-g", "2", "--learn", "champion.json"]));
        assert_eq!(data["champion"], "try-200");
        assert_eq!(data["alpha"], 0.025);
        let seen = fs::read_to_string(lab.0.path().join("seen-1.json")).unwrap();
        let seen: Value = serde_json::from_str(&seen).unwrap();
        assert_eq!(seen["champion"]["name"], "try-300");
        assert_eq!(seen["archive"].as_array().unwrap().len(), 1);
        assert_eq!(data["yield"]["accepted_changes"], 2);
        assert!(data["yield"]["tokens_per_accepted"].as_f64().unwrap() > 0.0);
        assert_eq!(data["generations_run"], 2);
        assert_eq!(data["stopped"], "generations");
        let training = seen["training"].as_array().unwrap();
        assert!(!training.is_empty());
        assert!(training.iter().all(|r| {
            let id = r["task_id"].as_str().unwrap()[1..].parse::<u32>().unwrap();
            id % 2 == 1
        }));
        let saved = fs::read_to_string(lab.0.path().join("champion.json")).unwrap();
        let saved: Value = serde_json::from_str(&saved).unwrap();
        assert_eq!(saved["champion"]["name"], "try-200");
        assert_eq!(saved["history"].as_array().unwrap().len(), 2);
        // The champion defends its place although the plan names an older baseline.
        lab.plan(&[Lab::setup("now", 500, 99)], json!({}));
        lab.run(&["--learn", "champion.json"])
            .assert()
            .failure()
            .stdout(contains("try-200 stays"));
    }

    #[test]
    fn plateau_patience_stops_generations_and_reports_yield() {
        let lab = Lab::new();
        // Every proposal is slower than the baseline, so no generation gains.
        let script = r#"n=$(ls | grep -c seen- || true)
echo "{\"configs\":[{\"name\":\"slow-$n\",\"argv\":[\"sh\",\"{plan}/agent.sh\",\"try\",\"900\",\"99\",\"{prompt}\"]}]}""#;
        fs::write(lab.0.path().join("propose.sh"), script).unwrap();
        lab.plan(
            &[Lab::setup("now", 500, 99)],
            json!({"propose":["sh","propose.sh","{request}"]}),
        );
        let out = lab
            .run(&["--json", "-g", "5", "--patience", "2"])
            .assert()
            .failure()
            .get_output()
            .stdout
            .clone();
        let value: Value = serde_json::from_slice(&out).unwrap();
        let data = &value["data"];
        assert_eq!(data["generations_run"], 2);
        assert_eq!(data["stopped"], "plateau");
        assert_eq!(data["archive"].as_array().unwrap().len(), 2);
        assert_eq!(data["yield"]["accepted_changes"], 0);
        assert!(data["yield"]["tokens_per_accepted"].is_null());
        assert!(data["yield"]["tokens_spent"].as_u64().unwrap() > 0);
    }
}

#[test]
fn import_feeds_agent_tune() {
    let d = tempdir().unwrap();
    let file = d.path().join("results.json");
    let results: Vec<Value> = (0..40)
        .flat_map(|i| {
            [("old", 900), ("new", 300)].map(|(name, tokens)| {
                json!({"promptIdx":0,"testIdx":i,"provider":{"id":"echo","label":name},"success":true,
                    "score":1,"latencyMs":100 + i,"tokenUsage":{"total":tokens}})
            })
        })
        .collect();
    fs::write(
        &file,
        json!({"results":{"version":3,"results":results}}).to_string(),
    )
    .unwrap();
    sf().arg("import")
        .arg(&file)
        .arg("--list")
        .assert()
        .success()
        .stdout(contains("40      40  new"));
    let rows = sf().arg("import").arg(&file).output().unwrap().stdout;
    let data = report(
        sf().args([
            "agent-tune",
            "-",
            "--baseline",
            "old",
            "--objective",
            "tokens",
            "--json",
        ])
        .write_stdin(rows),
    );
    assert_eq!(data["selected"], "new");
    assert_eq!(data["comparison"]["verdict"], "improved");
}

#[test]
fn mcp_supports_2026_07_28_stateless_and_tournament_yield_fields() {
    let d = tempdir().unwrap();
    let file = d.path().join("tour.json");
    fs::write(
        &file,
        json!({
            "schema": "superfine/3",
            "kind": "tournament",
            "version": "3.4.0",
            "data": {
                "objective": "tokens",
                "champion": "lean",
                "accepted": true,
                "generations": [],
                "generations_run": 2,
                "stopped": "plateau",
                "archive": [{"generation": 1, "accepted": true}],
                "yield": {"tokens_spent": 4200, "tokens_unknown": 0, "accepted_changes": 1, "tokens_per_accepted": 4200.0},
                "alpha": 0.05,
                "noise_pct": 1.0,
                "runs": {"executed": 10, "reused": 0, "full_grid": 20},
                "spent_usd": 0.1
            }
        })
        .to_string(),
    )
    .unwrap();
    let input = [
        json!({"jsonrpc":"2.0","id":1,"method":"server/discover"}),
        json!({"jsonrpc":"2.0","id":2,"method":"tools/list","params":{"_meta":{"io.modelcontextprotocol/protocolVersion":"2026-07-28"}}}),
        json!({"jsonrpc":"2.0","id":3,"method":"tools/call","params":{"name":"superfine_report","arguments":{},"_meta":{"io.modelcontextprotocol/protocolVersion":"2026-07-28"}}}),
        json!({"jsonrpc":"2.0","id":4,"method":"tools/list","params":{"_meta":{"io.modelcontextprotocol/protocolVersion":"1999-01-01"}}}),
    ]
    .iter()
    .map(Value::to_string)
    .collect::<Vec<_>>()
    .join("\n");
    let out = sf()
        .arg("mcp")
        .arg(&file)
        .write_stdin(input + "\n")
        .assert()
        .success();
    let v: Vec<Value> = std::str::from_utf8(&out.get_output().stdout)
        .unwrap()
        .lines()
        .map(|l| serde_json::from_str(l).unwrap())
        .collect();
    assert_eq!(v.len(), 4);
    assert_eq!(v[0]["result"]["supportedVersions"][0], "2026-07-28");
    assert_eq!(v[1]["result"]["cacheScope"], "private");
    assert_eq!(v[1]["result"]["ttlMs"], 300000);
    let data = &v[2]["result"]["structuredContent"]["data"];
    assert_eq!(data["generations_run"], 2);
    assert_eq!(data["stopped"], "plateau");
    assert_eq!(data["archive"].as_array().unwrap().len(), 1);
    assert_eq!(data["yield"]["tokens_per_accepted"], 4200.0);
    assert_eq!(v[3]["error"]["code"], -32022);
    assert_eq!(v[3]["error"]["data"]["supported"][0], "2026-07-28");
}

#[cfg(unix)]
#[test]
fn sequential_search_does_not_claim_a_fixed_interval_at_six_rounds() {
    // Six unanimous pairs suffice for the fixed CI, but not the e-process.
    let out = sf()
        .args([
            "search",
            "--param",
            "d=0.08,0",
            "-r",
            "2",
            "--confirm",
            "6",
            "--sequential",
            "--json",
            "sleep {d}",
        ])
        .assert()
        .failure();
    let report: Value = serde_json::from_slice(&out.get_output().stdout).unwrap();
    let c = &report["data"]["confirmation"];
    assert_eq!(c["rounds"], 6);
    assert_eq!(c["verdict"], "inconclusive");
    assert_eq!(c["change_pct"]["median_ci"], Value::Null);
}

#[test]
fn search_sequential_stops_early_and_state_resumes() {
    let d = tempdir().unwrap();
    let state = d.path().join("search.jsonl");
    // Make the timing gap larger than process-start jitter on a busy host.
    let run = || {
        report(sf().args([
            "search",
            "--param",
            "d=0.25,0.005",
            "--runs",
            "2",
            "--confirm",
            "20",
            "--sequential",
            "--state",
            state.to_str().unwrap(),
            "--json",
            "sh -c 'sleep {d}'",
        ]))
    };
    let first = run();
    assert_eq!(first["accepted"], true);
    assert_eq!(first["confirmation"]["method"], "e-value");
    assert_eq!(
        first["confirmation"]["interval_method"],
        "confidence-sequence"
    );
    assert!(
        first["confirmation"]["change_pct"]["median_ci"][1]
            .as_f64()
            .unwrap()
            < -1.0
    );
    assert!(first["confirmation"]["rounds"].as_u64().unwrap() < 20);
    assert!(first["confirmation"]["e_value"].as_f64().unwrap() >= 40.0);

    // Re-running with the same --state reuses search-phase evaluations.
    let second = run();
    assert_eq!(second["accepted"], true);
    assert!(second["reused"].as_u64().unwrap() >= 1);
    // Fresh confirmation can take a different number of pairs after resuming.
    let search_runs = |data: &Value| {
        data["executions"].as_u64().unwrap() - 2 * data["confirmation"]["rounds"].as_u64().unwrap()
    };
    assert_eq!(search_runs(&first), 4);
    assert_eq!(search_runs(&second), 0);
}

#[test]
fn agent_tune_supports_pass_k_rank_score_wilcoxon_and_margin() {
    let d = tempdir().unwrap();
    let file = d.path().join("runs.jsonl");
    let mut rows = Vec::new();
    for i in 0..10 {
        let split = if i < 2 { "train" } else { "holdout" };
        let cand_score = if split == "holdout" {
            0.85 + (i as f64 - 2.0) * 0.02
        } else {
            0.85
        };
        for r in 1..=2 {
            rows.push(json!({"config":"base","task_id":format!("t{i}"),"split":split,"run":r,"accepted":true,"score":0.8,"ms":200,"total_tokens":1000,"cost_usd":0.10}));
            // Candidate cheaper, strictly higher continuous scores on 8/8 holdout tasks, one flaky repeat on t0.
            let ok = !(i == 0 && r == 2);
            rows.push(json!({"config":"cand","task_id":format!("t{i}"),"split":split,"run":r,"accepted":ok,"score":cand_score,"ms":100,"total_tokens":500,"cost_usd":0.05}));
        }
    }
    fs::write(
        &file,
        rows.iter()
            .map(Value::to_string)
            .collect::<Vec<_>>()
            .join("\n"),
    )
    .unwrap();
    let data = report(sf().args([
        "agent-tune",
        file.to_str().unwrap(),
        "--baseline",
        "base",
        "--min-pass-rate",
        "0.5",
        "--objective",
        "balanced",
        "--score-method",
        "rank",
        "--test",
        "wilcoxon",
        "--json",
    ]));
    assert_eq!(data["comparison"]["quality"]["test"], "wilcoxon");
    let cand_train = data["train"]
        .as_array()
        .unwrap()
        .iter()
        .find(|s| s["config"] == "cand")
        .unwrap();
    assert_eq!(cand_train["pass_k"], 2);
    assert!(cand_train["pass_pow_k"].as_f64().unwrap() < cand_train["pass_at_k"].as_f64().unwrap());
    assert_eq!(data["comparison"]["verdict"], "improved");
}

#[test]
fn http_keep_alive_batches_requests_on_one_connection() {
    use std::{
        io::{BufRead, BufReader, Write},
        net::TcpListener,
    };
    let socket = TcpListener::bind("127.0.0.1:0").unwrap();
    let url = format!("http://{}/ok", socket.local_addr().unwrap());
    let server = std::thread::spawn(move || {
        let (mut client, _) = socket.accept().unwrap();
        let mut reader = BufReader::new(client.try_clone().unwrap());
        for i in 0..3 {
            let mut s = String::new();
            while reader.read_line(&mut s).unwrap() > 0 && !s.ends_with("\r\n\r\n") {}
            let conn = if i == 2 { "close" } else { "keep-alive" };
            write!(
                client,
                "HTTP/1.1 200 OK\r\nContent-Length: 2\r\nConnection: {conn}\r\n\r\nok"
            )
            .unwrap();
            client.flush().unwrap();
        }
    });
    let data = report(sf().args(["http", "--keep-alive", "-r", "3", "--json", &url]));
    server.join().unwrap();
    assert_eq!(data["keep_alive"], true);
    assert_eq!(data["successful"], 3);
    assert_eq!(data["requests"], 3);
}

#[test]
fn import_parses_harbor_trial_json() {
    let d = tempdir().unwrap();
    let file = d.path().join("harbor.json");
    let trials = [
        json!({"schema_version":1,"task_name":"t1","agent_info":{"name":"a","version":"1","model_info":{"name":"m1"}},"agent_result":{"n_input_tokens":100,"n_cache_tokens":10,"n_output_tokens":20,"cost_usd":0.02},"verifier_result":{"rewards":{"reward":1.0}},"agent_execution":{"started_at":"2026-12-01T10:00:00Z","finished_at":"2026-12-01T10:00:01Z"}}),
        json!({"schema_version":1,"task_name":"t2","agent_info":{"name":"a","version":"1","model_info":{"name":"m1"}},"agent_result":{"n_input_tokens":120,"n_cache_tokens":0,"n_output_tokens":10,"cost_usd":0.03},"verifier_result":{"rewards":{"reward":0.5}},"agent_execution":{"started_at":"2026-12-01T10:00:00Z","finished_at":"2026-12-01T10:00:02Z"}}),
    ];
    fs::write(&file, json!(trials).to_string()).unwrap();
    sf().arg("import")
        .arg(&file)
        .arg("--list")
        .assert()
        .success()
        .stdout(contains("2       2  a/m1"));
}

#[test]
fn output_file_is_preserved_and_shell_calibration_still_fails_with_ignore_failure() {
    let d = tempdir().unwrap();
    let out_file = d.path().join("out.txt");
    sf().args([
        "-r",
        "1",
        "-S",
        "--prepare",
        "echo prepare-noise",
        "--conclude",
        "echo conclude-noise",
        "--output",
        out_file.to_str().unwrap(),
        "echo real-output",
    ])
    .assert()
    .success();
    let content = fs::read_to_string(&out_file).unwrap();
    assert_eq!(content.trim(), "real-output");

    sf().args(["--ignore-failure", "--shell", "false", "true"])
        .assert()
        .failure()
        .stderr(contains("Could not measure shell execution time"));
}

#[cfg(unix)]
#[test]
fn search_tunes_across_inputs_with_a_check_command_and_holdout() {
    let d = tempdir().unwrap();
    fs::write(d.path().join("train"), "a\nb\n").unwrap();
    fs::write(d.path().join("unseen"), "c\n").unwrap();
    let base = ["supertune", "-r", "2", "--confirm", "10", "--json", "--dir"];
    let run = |command: &str| {
        let mut c = sf();
        c.args(base)
            .arg(d.path())
            .args(["--input"])
            .arg(d.path().join("train"))
            .arg("--holdout")
            .arg(d.path().join("unseen"))
            .args([
                "--check-cmd",
                "grep -q ok",
                "--param",
                "pause=0.1,0",
                command,
            ]);
        c
    };
    let data = report(&mut run("sh -c 'sleep {pause}; echo ok-{input}'"));
    assert_eq!(data["winner"]["pause"], "0");
    assert_eq!(data["holdout_passed"], true);
    assert_eq!(data["accepted"], true);
    // Fast and right on the training lines, wrong on the unseen one.
    run("sh -c 'sleep {pause}; [ {pause} = 0 ] && [ {input} = c ] || echo ok'")
        .assert()
        .failure()
        .stdout(contains("\"holdout_passed\":false"));
}

#[cfg(unix)]
#[test]
fn search_builds_each_candidate_once_and_enforces_the_memory_cap() {
    let d = tempdir().unwrap();
    let args = ["search", "-r", "2", "--confirm", "10", "--json", "--dir"];
    let data = report(sf().args(args).arg(d.path()).args([
        "--build",
        "sh -c 'echo {pause} >> built; echo sleep {pause} > run-{pause}'",
        "--param",
        "pause=0.1,0",
        "sh run-{pause}",
    ]));
    assert_eq!(data["winner"]["pause"], "0");
    let built = fs::read_to_string(d.path().join("built")).unwrap();
    assert_eq!(built.lines().count(), 2);
    sf().args(args)
        .arg(d.path())
        .args(["--max-rss-mib", "0.001", "--param", "x=1,2", "echo {x}"])
        .assert()
        .failure()
        .stderr(contains("exceeds --max-rss-mib"));
}

fn measured(config: &str, task: &str, split: &str, ok: bool, cost: f64, ms: f64) -> Value {
    json!({"config":config,"task_id":task,"split":split,"run":1,"accepted":ok,"cost_usd":cost,"ms":ms})
}

fn lines(path: &Path, rows: &[Value]) {
    let text: String = rows.iter().map(|r| format!("{r}\n")).collect();
    fs::write(path, text).unwrap();
}

#[test]
fn simulate_replays_measured_runs_per_task() {
    let d = tempdir().unwrap();
    let (runs, flow, saved) = (
        d.path().join("runs.jsonl"),
        d.path().join("flow.json"),
        d.path().join("report.json"),
    );
    lines(
        &runs,
        &[
            measured("cheap", "A", "train", true, 1.0, 10.0),
            measured("cheap", "B", "train", false, 1.0, 10.0),
            measured("big", "A", "train", true, 10.0, 100.0),
            measured("big", "B", "train", true, 10.0, 100.0),
        ],
    );
    fs::write(
        &flow,
        json!({"flows":{
            "ladder":{"escalate":[{"step":"cheap"},{"step":"big"}]},
            "big":{"step":"big"},
            "cheap":{"step":"cheap"}
        }})
        .to_string(),
    )
    .unwrap();
    let simulate = |extra: &[&str]| {
        let mut c = sf();
        c.arg("simulate")
            .arg(&flow)
            .arg("--runs")
            .arg(&runs)
            .arg("--json")
            .args(extra);
        c
    };
    let data = report(
        simulate(&["--volume", "100", "--stress-pct", "10"])
            .arg("--save")
            .arg(&saved),
    );
    assert_eq!(data["modelled"], true);
    let by_name = |name: &str| {
        data["flows"]
            .as_array()
            .unwrap()
            .iter()
            .find(|f| f["name"] == name)
            .unwrap()
            .clone()
    };
    let ladder = by_name("ladder");
    assert_eq!(ladder["pass_rate"], 1.0);
    assert_eq!(ladder["mean_cost_usd"], 6.0);
    assert_eq!(ladder["mean_ms"], 60.0);
    assert_eq!(ladder["mean_tokens"], Value::Null);
    assert_eq!(ladder["volume"]["expected_failures"], 0.0);
    assert_eq!(ladder["volume"]["total_cost_usd"], 600.0);
    assert_eq!(by_name("cheap")["pass_rate"], 0.5);
    assert_eq!(ladder["pareto_optimal"], true);
    assert_eq!(by_name("big")["pareto_optimal"], false);
    // Only the step that others cannot cover lowers the pass rate.
    assert_eq!(ladder["stress"][0]["config"], "big");
    assert!(ladder["stress"][0]["pass_rate_drop"].as_f64().unwrap() > 0.02);
    assert_eq!(ladder["stress"][1]["pass_rate_drop"], 0.0);
    let again = simulate(&["--volume", "100", "--stress-pct", "10"])
        .assert()
        .success();
    let again: Value = serde_json::from_slice(&again.get_output().stdout).unwrap();
    assert_eq!(again["data"], data);

    let call = [
        json!({"jsonrpc":"2.0","id":1,"method":"initialize","params":{"protocolVersion":"2025-11-25"}}),
        json!({"jsonrpc":"2.0","method":"notifications/initialized"}),
        json!({"jsonrpc":"2.0","id":2,"method":"tools/call","params":{"name":"superfine_report","arguments":{}}}),
    ]
    .iter()
    .map(Value::to_string)
    .collect::<Vec<_>>()
    .join("\n");
    let out = sf()
        .arg("mcp")
        .arg(&saved)
        .write_stdin(call + "\n")
        .assert()
        .success();
    let answer = std::str::from_utf8(&out.get_output().stdout).unwrap();
    assert!(
        answer.contains("ladder") && answer.contains("assumption"),
        "{}",
        answer
    );
}

#[test]
fn simulate_refuses_to_guess_missing_runs() {
    let d = tempdir().unwrap();
    let (runs, flow) = (d.path().join("runs.jsonl"), d.path().join("flow.json"));
    lines(
        &runs,
        &[
            measured("cheap", "A", "train", true, 1.0, 10.0),
            measured("big", "A", "train", true, 10.0, 100.0),
            measured("big", "B", "holdout", true, 10.0, 100.0),
        ],
    );
    let check = |body: Value, extra: &[&str], needle: &str| {
        fs::write(&flow, body.to_string()).unwrap();
        sf().arg("simulate")
            .arg(&flow)
            .arg("--runs")
            .arg(&runs)
            .args(extra)
            .assert()
            .failure()
            .stderr(contains(needle));
    };
    let ladder = json!({"flows":{"l":{"escalate":[{"step":"cheap"},{"step":"big"}]}}});
    check(ladder, &[], "has no run for task 'B'");
    let twice = json!({"flows":{"r":{"retry":{"times":2,"node":{"step":"cheap"}}}}});
    check(twice, &["--split", "train"], "at least two measured runs");
    let same =
        json!({"flows":{"p":{"par":{"need":"any","of":[{"step":"cheap"},{"step":"cheap"}]}}}});
    check(same, &["--split", "train"], "at least two measured runs");
    check(
        json!({"flows":{"g":{"step":"ghost"}}}),
        &[],
        "no runs for config 'ghost'",
    );
    check(json!({"flows":{"e":{"seq":[]}}}), &[], "at least one step");
}

#[test]
fn board_never_picks_a_blocked_setup() {
    let d = tempdir().unwrap();
    for (file, tasks) in [("parallel.jsonl", "p"), ("umbau.jsonl", "u")] {
        let mut rows = Vec::new();
        for (split, n) in [("train", 2), ("holdout", 8)] {
            for i in 0..n {
                let task = format!("{tasks}-{split}-{i}");
                for (config, cost, tokens) in
                    [("base", 4.0, 400), ("lean", 2.0, 200), ("shady", 1.0, 100)]
                {
                    let mut row = measured(config, &task, split, true, cost, cost * 10.0);
                    row["total_tokens"] = json!(tokens);
                    rows.push(row);
                }
            }
        }
        lines(&d.path().join(file), &rows);
    }
    fs::write(
        d.path().join("health.json"),
        json!({"max_idle_days":90,"allowed_licenses":["MIT"],"configs":{
            "base":{"archived":false,"license":"MIT","days_since_push":1},
            "lean":{"archived":false,"license":"MIT","days_since_push":1},
            "shady":{"license":"MIT","days_since_push":1,"archived":true}
        }})
        .to_string(),
    )
    .unwrap();
    let suite = d.path().join("suite.json");
    let write = |health: bool| {
        let mut body = json!({"categories":[
            {"name":"parallel","runs":"parallel.jsonl","baseline":"base"},
            {"name":"umbau","runs":"umbau.jsonl","baseline":"base"}
        ]});
        if health {
            body["health"] = json!("health.json");
        }
        fs::write(&suite, body.to_string()).unwrap();
    };
    write(false);
    let open = report(sf().arg("board").arg(&suite).arg("--json"));
    assert_eq!(open["categories"][0]["pick"], "shady");
    assert_eq!(open["overall"][0]["config"], "shady");

    write(true);
    let data = report(sf().arg("board").arg(&suite).arg("--json"));
    for category in data["categories"].as_array().unwrap() {
        assert_eq!(category["pick"], "lean");
        assert_eq!(category["verdict"], "improved");
        assert_eq!(category["evidence"], "holdout");
    }
    assert_eq!(data["blocked"]["shady"], json!(["archived"]));
    assert_eq!(data["overall"][0]["config"], "lean");
    assert_eq!(data["overall"][0]["times_the_best"], 1.0);
    assert!(data["overall"]
        .as_array()
        .unwrap()
        .iter()
        .all(|s| s["config"] != "shady"));
}

fn simulated(rows: &[Value], flows: Value, extra: &[&str]) -> Value {
    let d = tempdir().unwrap();
    let (runs, flow) = (d.path().join("runs.jsonl"), d.path().join("flow.json"));
    lines(&runs, rows);
    fs::write(&flow, json!({ "flows": flows }).to_string()).unwrap();
    let data = report(
        sf().arg("simulate")
            .arg(&flow)
            .arg("--runs")
            .arg(&runs)
            .arg("--json")
            .args(extra),
    );
    data
}

fn flow_named<'a>(data: &'a Value, name: &str) -> &'a Value {
    data["flows"]
        .as_array()
        .unwrap()
        .iter()
        .find(|f| f["name"] == name)
        .unwrap()
}

#[test]
fn simulate_seeds_sorted_tasks_and_keeps_each_tasks_run_order() {
    let mut rows = Vec::new();
    for (task, run, ok, ms) in [
        ("z", 2, false, 10.),
        ("a", 2, true, 20.),
        ("z", 1, true, 30.),
        ("a", 1, false, 40.),
        ("m", 2, true, 50.),
        ("m", 1, false, 60.),
    ] {
        let mut row = measured("c", task, "train", ok, 1., ms);
        row["run"] = json!(run);
        rows.push(row);
    }
    rows.push(measured("unused", "extra", "train", false, 0., 0.));
    let data = simulated(
        &rows,
        json!({"pick": {"step": "c"}}),
        &["--samples", "1", "--seed", "6"],
    );
    // Seed 6 draws the second row for a and the first rows for m and z.
    let pick = flow_named(&data, "pick");
    assert_eq!(data["tasks"], 3);
    assert_eq!(pick["pass_rate"], 1. / 3.);
    assert_eq!(pick["mean_ms"], 100. / 3.);
    assert_eq!(pick["p50_ms"], 40.);
    assert_eq!(pick["p95_ms"], 50.);
}

#[test]
fn simulate_composes_seq_par_and_retry() {
    let mut rows = Vec::new();
    for run in [1, 2] {
        for (config, ok, cost, ms) in [("a", true, 2.0, 20.0), ("b", false, 3.0, 30.0)] {
            let mut row = measured(config, "T", "train", ok, cost, ms);
            row["run"] = json!(run);
            rows.push(row);
        }
    }
    let (a, b) = (json!({"step":"a"}), json!({"step":"b"}));
    let data = simulated(
        &rows,
        json!({
            "ab": {"seq":[a.clone(), b.clone()]},
            "ba": {"seq":[b.clone(), a.clone()]},
            "all": {"par":{"need":"all","of":[a.clone(), b.clone()]}},
            "any": {"par":{"need":"any","of":[a.clone(), b.clone()]}},
            "bbb": {"retry":{"times":3,"node":b}},
            "aaa": {"retry":{"times":3,"node":a}},
        }),
        &[],
    );
    for (name, pass, cost, ms) in [
        ("ab", 0.0, 5.0, 50.0),
        ("ba", 0.0, 3.0, 30.0),
        ("all", 0.0, 5.0, 30.0),
        ("any", 1.0, 5.0, 20.0),
        ("bbb", 0.0, 9.0, 90.0),
        ("aaa", 1.0, 2.0, 20.0),
    ] {
        let f = flow_named(&data, name);
        assert_eq!(f["pass_rate"], pass, "{}", name);
        assert_eq!(f["mean_cost_usd"], cost, "{}", name);
        assert_eq!(f["mean_ms"], ms, "{}", name);
    }
}

#[test]
fn simulate_keeps_unknown_figures_and_splits_apart() {
    let mut done = measured("c", "T", "train", true, 1.0, 10.0);
    done["total_tokens"] = json!(100);
    let mut broke = measured("c", "T", "train", false, 1.0, 10.0);
    broke["run"] = json!(2);
    let mut free = measured("free", "T", "train", true, 0.0, 1000.0);
    free.as_object_mut().unwrap().remove("cost_usd");
    let rows = [
        done,
        broke,
        free,
        measured("c", "U", "holdout", true, 5.0, 50.0),
    ];
    let data = simulated(&rows, json!({"c":{"step":"c"}}), &["--split", "train"]);
    assert_eq!(data["tasks"], 1);
    assert_eq!(data["imputed_figures"], 1);
    assert_eq!(flow_named(&data, "c")["mean_tokens"], 100.0);
    let held = simulated(&rows, json!({"c":{"step":"c"}}), &["--split", "holdout"]);
    assert_eq!(flow_named(&held, "c")["mean_cost_usd"], 5.0);
    // Time is never reported as spend.
    let timed = simulated(
        &rows,
        json!({"f":{"step":"free"}}),
        &["--stress-pct", "10", "--split", "train"],
    );
    let effect = &flow_named(&timed, "f")["stress"][0];
    assert_eq!(effect["spend_metric"], Value::Null);
    assert_eq!(effect["spend_per_success_change_pct"], Value::Null);
    assert!((effect["mean_ms_change_pct"].as_f64().unwrap() - 10.0).abs() < 1e-9);
}

fn scored(config: &str, task: &str, split: &str, ok: bool, tokens: u32) -> Value {
    let mut row = measured(config, task, split, ok, 1.0, 10.0);
    row["total_tokens"] = json!(tokens);
    row
}

/// `good` solves everything cheaply, `base` solves everything, on 3 training and 8 holdout tasks.
fn board_rows(holdout_ok: bool) -> Vec<Value> {
    let mut rows = Vec::new();
    for (split, n) in [("train", 3), ("holdout", 8)] {
        for i in 0..n {
            let task = format!("{split}-{i}");
            rows.push(scored("base", &task, split, true, 400));
            let ok = holdout_ok || split == "train";
            rows.push(scored("good", &task, split, ok, 100));
        }
    }
    rows
}

fn board_of(categories: &[(&str, Vec<Value>)], extra: Value) -> Value {
    let d = tempdir().unwrap();
    let mut list = Vec::new();
    for (name, rows) in categories {
        lines(&d.path().join(format!("{name}.jsonl")), rows);
        let mut entry = json!({"name":name,"runs":format!("{name}.jsonl"),"baseline":"base"});
        for (key, value) in extra.as_object().unwrap() {
            entry[key] = value.clone();
        }
        list.push(entry);
    }
    let suite = d.path().join("suite.json");
    fs::write(&suite, json!({ "categories": list }).to_string()).unwrap();
    let data = report(sf().arg("board").arg(&suite).arg("--json"));
    data
}

#[test]
fn board_reports_a_pick_that_fails_the_holdout() {
    let data = board_of(&[("c", board_rows(false))], json!({"min_pass_rate":0.9}));
    assert_eq!(data["categories"][0]["pick"], "good");
    assert_eq!(data["categories"][0]["verdict"], "fails holdout");

    // The pick stopped halfway and failed what it did run: say so, not "never ran".
    let mut rows = board_rows(true);
    for i in 0..3 {
        rows.push(scored("cheap", &format!("train-{i}"), "train", true, 50));
    }
    for i in 0..4 {
        rows.push(scored(
            "cheap",
            &format!("holdout-{i}"),
            "holdout",
            false,
            50,
        ));
    }
    let category = &board_of(&[("c", rows)], json!({}))["categories"][0];
    assert_eq!(category["pick"], "cheap");
    assert_eq!(category["verdict"], "holdout incomplete");
    assert_eq!(category["holdout_runs"], json!({"ran":4,"passed":0}));
}

fn board_error(rows: &[Value], health: Option<Value>, needle: &str) {
    let d = tempdir().unwrap();
    lines(&d.path().join("c.jsonl"), rows);
    let mut suite = json!({"categories":[{"name":"c","runs":"c.jsonl","baseline":"base"}]});
    if let Some(health) = health {
        fs::write(d.path().join("health.json"), health.to_string()).unwrap();
        suite["health"] = json!("health.json");
    }
    fs::write(d.path().join("suite.json"), suite.to_string()).unwrap();
    sf().arg("board")
        .arg(d.path().join("suite.json"))
        .assert()
        .failure()
        .stderr(contains(needle));
}

#[test]
fn board_ranks_around_partial_setups_and_keeps_names_apart() {
    let mut rows = board_rows(true);
    for i in 0..3 {
        rows.push(scored("weak", &format!("train-{i}"), "train", false, 9000));
    }
    // Stopped after a single task, as a tournament knockout leaves it.
    rows.push(scored("partial", "train-0", "train", true, 50));
    let data = board_of(&[("c", rows.clone())], json!({}));
    let category = &data["categories"][0];
    assert_eq!(category["pick"], "good");
    assert_eq!(category["verdict"], "improved");
    assert_eq!(category["incomplete"], json!(["partial"]));
    assert_eq!(data["shared_tasks"], json!([3]));
    let order: Vec<&str> = data["overall"]
        .as_array()
        .unwrap()
        .iter()
        .map(|s| s["config"].as_str().unwrap())
        .collect();
    assert_eq!(order, ["good", "base", "weak"]);

    // The same name with another model is another setup.
    let mut other = board_rows(true);
    for row in other.iter_mut().filter(|r| r["config"] == "good") {
        row["model"] = json!("bigger");
    }
    let data = board_of(&[("c", rows), ("d", other)], json!({}));
    assert_eq!(data["mixed_setups"], json!(["good"]));
    assert!(data["overall"]
        .as_array()
        .unwrap()
        .iter()
        .all(|s| s["config"] != "good"));
}

#[test]
fn board_refuses_rows_that_would_tilt_the_comparison() {
    let stray = |config: &str, split: &str| {
        let mut rows = board_rows(true);
        rows.push(scored(config, "extra", split, true, 100));
        rows
    };
    for split in ["train", "holdout"] {
        board_error(
            &stray("good", split),
            None,
            &format!("baseline 'base' never ran {split} task 'extra'"),
        );
        board_error(
            &stray("base", split),
            None,
            &format!("only 'base' ran {split} task 'extra'"),
        );
    }
    // A baseline that skipped the failures must not hide them.
    let mut short = board_rows(false);
    short.retain(|r| !(r["config"] == "base" && r["task_id"] == "holdout-7"));
    board_error(&short, None, "never ran holdout task 'holdout-7'");

    // Blocking the baseline must not switch any of these guards off.
    let health = json!({"configs":{"base":{"archived":true},"good":{"archived":false}}});
    board_error(
        &stray("base", "holdout"),
        Some(health.clone()),
        "only 'base' ran holdout task 'extra'",
    );
    let mut stopped = board_rows(true);
    stopped.retain(|r| !(r["config"] == "good" && r["task_id"] == "holdout-7"));
    board_error(
        &stopped,
        Some(health.clone()),
        "only 'base' ran holdout task 'holdout-7'",
    );
    let mut unpriced = board_rows(true);
    let row = unpriced
        .iter_mut()
        .find(|r| r["config"] == "base" && r["task_id"] == "holdout-0")
        .unwrap();
    row.as_object_mut().unwrap().remove("total_tokens");
    board_error(&unpriced, Some(health.clone()), "needs total_tokens");

    let d = tempdir().unwrap();
    lines(&d.path().join("c.jsonl"), &board_rows(true));
    fs::write(d.path().join("health.json"), health.to_string()).unwrap();
    let suite = d.path().join("suite.json");
    fs::write(
        &suite,
        json!({"health":"health.json","categories":[{"name":"c","runs":"c.jsonl","baseline":"base"}]})
            .to_string(),
    )
    .unwrap();
    let data = report(sf().arg("board").arg(&suite).arg("--json"));
    assert_eq!(data["categories"][0]["pick"], "good");
    assert_eq!(data["categories"][0]["verdict"], "improved");
}

#[test]
fn board_health_gate_blocks_missing_figures() {
    let d = tempdir().unwrap();
    lines(&d.path().join("c.jsonl"), &board_rows(true));
    let suite = d.path().join("suite.json");
    fs::write(
        &suite,
        json!({"health":"health.json","categories":[{"name":"c","runs":"c.jsonl","baseline":"base"}]})
            .to_string(),
    )
    .unwrap();
    let health = |good: Value| {
        fs::write(
            d.path().join("health.json"),
            json!({"max_idle_days":30,"allowed_licenses":["MIT"],"configs":{
                "base":{"archived":false,"license":"MIT","days_since_push":1},
                "good":good
            }})
            .to_string(),
        )
        .unwrap();
        let mut c = sf();
        c.arg("board").arg(&suite).arg("--json");
        c
    };
    let data = report(&mut health(
        json!({"archived":false,"license":"GPL-3.0","days_since_push":90}),
    ));
    assert_eq!(
        data["blocked"]["good"],
        json!(["license GPL-3.0 not allowed", "idle 90 days"])
    );
    assert_eq!(data["categories"][0]["pick"], "base");
    health(json!({"license":"MIT","days_since_push":1}))
        .assert()
        .failure()
        .stderr(contains("invalid health file"));
}

#[test]
fn compare_history_finds_a_temporary_regression_and_gates_the_whole_series() {
    let d = tempdir().unwrap();
    let save = |label: &str, ms: f64, n: usize, looks: &[usize]| {
        let path = d.path().join(label);
        let report = json!({"schema":"superfine/3","kind":"race","data":{
            "label":label,"rounds":n,"planned_looks":looks,"platform":["os","arch"],"warmup":1,
            "commands":[{"command":"steady","samples":vec![json!({"ms":1.,"cpu_ms":0.1});n]},
                        {"command":"work","samples":vec![json!({"ms":ms,"cpu_ms":0.1});n]}]}});
        fs::write(&path, report.to_string()).unwrap();
        path
    };
    let base = save("base", 10., 20, &[20]);
    let fast = save("fast", 8., 20, &[20]);
    let slow = save("slow", 12., 20, &[20]);
    let fixed = save("fixed", 9., 20, &[20]);
    let run = || {
        let mut c = sf();
        c.arg("compare").args([&base, &fast, &slow, &fixed]);
        c
    };
    let data = report(run().arg("--json"));
    assert_eq!(data["revisions"], json!(["fast", "slow", "fixed"]));
    assert_eq!(data["first_regression"], 2);
    assert_eq!(data["blocked"], true);
    assert_eq!(data["commands"][0]["first_regression"], Value::Null);
    let work = &data["commands"][1];
    assert_eq!(work["first_regression"], 2);
    assert_eq!(work["history"][1]["verdict"], "slower");
    assert_eq!(work["history"][2]["verdict"], "faster");
    assert_eq!(work["history"][2]["after_ms"], 9.);
    run()
        .arg("--fail-on-regression")
        .assert()
        .failure()
        .stdout(contains("First regression: #2 (slow)"));
    sf().arg("compare")
        .args([&base, &fast, &fixed])
        .arg("--fail-on-regression")
        .assert()
        .success();
    // Two commands: 2/256 fits the pair budget (0.0125), not the series (0.00625).
    let sparse = save("sparse", 12., 8, &[8]);
    let pair = report(sf().args(["compare", "--json"]).args([&base, &sparse]));
    assert_eq!(pair["commands"][1]["verdict"], "slower");
    let series = report(
        sf().args(["compare", "--json"])
            .args([&base, &sparse, &fixed]),
    );
    assert_eq!(
        series["commands"][1]["history"][0]["verdict"],
        "inconclusive"
    );
    assert_eq!(series["first_regression"], Value::Null);
    assert_eq!(series["blocked"], true);
    let budget = save("budget", 12., 20, &[12, 24]);
    sf().arg("compare")
        .args([&base, &fast, &budget])
        .arg("--fail-on-regression")
        .assert()
        .failure()
        .stderr(contains("inconclusive"));
    let wrong = save("wrong", 10., 20, &[20]);
    let mut invalid: Value = serde_json::from_slice(&fs::read(&wrong).unwrap()).unwrap();
    invalid["data"]["warmup"] = json!(2);
    fs::write(&wrong, invalid.to_string()).unwrap();
    let dest = d.path().join("output");
    sf().arg("compare")
        .args([&base, &fast, &wrong])
        .arg("--save")
        .arg(&dest)
        .assert()
        .failure()
        .stderr(contains("must match"));
    assert!(!dest.exists());
}

#[test]
fn agent_tune_goal_checks_block_proxy_wins_and_failed_holdouts() {
    let rows = |proof: bool| {
        let mut input = String::new();
        for split in ["train", "holdout"] {
            for (config, ms) in [("shortcut", 1), ("verified", 20)] {
                let row = json!({"task_id":split,"split":split,"config":config,"ms":ms,
                    "accepted":true,"checks":{"metawill":true,"priority":config=="verified",
                    "outcome":true,"boundaries":true,"action":true,"reflection":true,
                    "proof":split=="train" || proof}});
                input.push_str(&format!("{row}\n"));
            }
        }
        input
    };
    let tune = |proof| {
        let mut c = sf();
        c.args([
            "agent-tune",
            "-",
            "--manifest",
            "--goal-check",
            "reflection",
            "--json",
        ])
        .write_stdin(rows(proof));
        c
    };
    let data = report(&mut tune(true));
    assert_eq!(data["selected"], "verified");
    assert_eq!(
        data["constraints"]["failed_checks"],
        json!({
            "train":{"shortcut":{"priority":1}}, "holdout":{"shortcut":{"priority":1}}
        })
    );
    assert_eq!(data["accepted"], true);
    let rejected = tune(false)
        .assert()
        .failure()
        .stderr(contains("do not promote"));
    let failed: Value = serde_json::from_slice(&rejected.get_output().stdout).unwrap();
    assert_eq!(failed["data"]["accepted"], false);
    assert_eq!(
        failed["data"]["constraints"]["failed_checks"]["holdout"]["verified"]["proof"],
        1
    );
    tune(true)
        .args(["--goal-check", "missing"])
        .assert()
        .failure()
        .stderr(contains("missing"));
    tune(true)
        .args(["--min-pass-rate", "0.5"])
        .assert()
        .failure()
        .stderr(contains("min-pass-rate"));
    sf().args(["agent-tune", "-", "--will-hierarchy"])
        .write_stdin(rows(true))
        .assert()
        .success();
}

#[test]
fn simulate_parallel_any_charges_losers_and_handles_all_failures() {
    let rows = [
        measured("a", "one", "train", false, 1., 5.),
        measured("b", "one", "train", false, 2., 80.),
        measured("c", "one", "train", true, 3., 40.),
        measured("d", "one", "train", true, 4., 25.),
    ];
    let data = simulated(
        &rows,
        json!({
            "none":{"par":{"need":"any","of":[{"step":"b"},{"step":"a"}]}},
            "some":{"par":{"need":"any","of":[{"step":"a"},{"step":"c"},{"step":"d"},{"step":"b"}]}}
        }),
        &["--samples", "1", "--stress-pct", "0"],
    );
    for (name, pass, ms, cost) in [("none", 0., 80., 3.), ("some", 1., 25., 10.)] {
        let f = flow_named(&data, name);
        assert_eq!(f["pass_rate"], pass);
        assert_eq!(f["mean_cost_usd"], cost);
        for field in ["mean_ms", "p50_ms", "p95_ms"] {
            assert_eq!(f[field], ms);
            assert_eq!(f["stress"][0][field], ms);
        }
    }
}

#[test]
fn agent_tune_rejects_contradictory_evidence_instead_of_using_the_last_value() {
    let input = include_str!("../docs/examples/outcomes.jsonl");
    let (train, last) = input.trim_end().rsplit_once('\n').unwrap();
    for duplicate in [
        r#""proof":false,"proof":true"#,
        r#""proof":true,"pr\u006fof":false"#,
    ] {
        let holdout = last.replace(r#""proof":true"#, duplicate);
        sf().args(["agent-tune", "-", "--manifest", "--json"])
            .write_stdin(format!("{train}\n{holdout}\n"))
            .assert()
            .failure()
            .stdout("")
            .stderr(contains("line 3").and(contains("duplicate check")));
    }
}

#[test]
fn simulate_checkpoints_match_independent_replays_across_worker_counts() {
    let mut runs = Vec::new();
    for (i, task) in ["z", "m", "a"].iter().enumerate() {
        for (j, name) in ["x", "y"].iter().enumerate() {
            for k in 0..3 {
                let mut row = measured(
                    name,
                    task,
                    "train",
                    (i + j + k) % 3 != 0,
                    (i + j + k) as f64 / 7.,
                    (2 * i + j + k) as f64 * 2.1,
                );
                row["run"] = json!(k);
                if j == 0 {
                    row["total_tokens"] = json!(k * 5);
                }
                runs.push(row);
            }
        }
    }
    let plan = json!({
        "chain":{"escalate":[{"step":"x"},{"retry":{"times":2,"node":{"step":"y"}}}]},
        "parallel":{"par":{"need":"any","of":[{"step":"y"},{"step":"x"}]}},
        "single":{"step":"x"}
    });
    let run = |n: &str, jobs: &str, extra: &[&str]| {
        let mut args = vec![
            "--seed",
            "4481",
            "--samples",
            n,
            "--jobs",
            jobs,
            "--stress-pct",
            "13",
            "--volume",
            "250",
        ];
        args.extend_from_slice(extra);
        simulated(&runs, plan.clone(), &args)
    };
    let checkpoints = ["--checkpoints", "1,2,7,31"];
    let mut multi = run("4011", "4", &checkpoints);
    assert_eq!(multi, run("4011", "auto", &checkpoints));
    assert_eq!(multi, run("4011", "1", &checkpoints));
    for (index, n) in [1, 2, 7, 31].iter().enumerate() {
        let single = run(&n.to_string(), "1", &[]);
        for row in multi["flows"].as_array().unwrap() {
            let check = &row["checkpoints"][index];
            assert_eq!(check["samples_per_task"], *n);
            let expected = flow_named(&single, row["name"].as_str().unwrap());
            for key in [
                "mean_ms",
                "p50_ms",
                "p95_ms",
                "pass_rate",
                "mean_tokens",
                "mean_cost_usd",
                "tokens_per_success",
                "cost_per_success_usd",
            ] {
                assert_eq!(check[key], expected[key], "{} @ {}", key, n);
            }
        }
    }
    for row in multi["flows"].as_array_mut().unwrap() {
        row.as_object_mut().unwrap().remove("checkpoints");
    }
    assert_eq!(multi, run("4011", "1", &[]));
}

#[test]
fn simulate_rejects_bad_limits_and_preserves_saved_output() {
    let dir = tempdir().unwrap();
    let file = dir.path().join("output");
    let cmd = || {
        let mut c = sf();
        c.args([
            "simulate",
            "docs/examples/replay.json",
            "--runs",
            "docs/examples/replay.jsonl",
            "--samples",
            "20",
            "--save",
        ])
        .arg(&file);
        c
    };
    for bad in ["0", "17", "-1", "many"] {
        cmd()
            .arg(format!("--jobs={bad}"))
            .assert()
            .failure()
            .stderr(contains("jobs"));
    }
    for bad in [
        "0",
        "20",
        "21",
        "1,1",
        "2,1",
        "1,,3",
        "a",
        "1,2,3,4,5,6,7,8,9",
    ] {
        cmd()
            .args(["--checkpoints", bad])
            .assert()
            .failure()
            .stderr(contains("checkpoints"));
    }
    assert!(!file.exists());
    cmd()
        .args(["--checkpoints", "1,10", "--jobs", "2"])
        .assert()
        .success()
        .stdout(contains("10 draws/task"));
    let contents = fs::read(&file).unwrap();
    cmd().assert().failure().stderr(contains("already exists"));
    assert_eq!(fs::read(file).unwrap(), contents);
}
