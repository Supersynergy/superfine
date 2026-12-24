use assert_cmd::Command;
use predicates::str::contains;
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
        .stdout(contains("superfine 3.2.0"));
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
        .stderr(contains("balanced|cost|tokens|latency"));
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
