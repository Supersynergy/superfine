use assert_cmd::Command;
use serde_json::{json, Value};

fn choose(n: usize, edit: impl Fn(&mut Value, usize)) -> Value {
    let mut input = String::new();
    for i in 0..=n {
        for (name, cost) in [("old", 2.), ("new", 1.)] {
            let mut row = json!({"config":name,"task_id":i.to_string(),"split":if i==0 {"train"} else {"holdout"},"ms":100,"accepted":true,"score":0.8,"cost_usd":cost});
            if name == "new" {
                edit(&mut row, i);
            }
            input.push_str(&format!("{row}\n"));
        }
    }
    let out = Command::new(assert_cmd::cargo::cargo_bin!("superfine"))
        .args([
            "agent-tune",
            "-",
            "--baseline",
            "old",
            "--auto-select",
            "--json",
        ])
        .write_stdin(input)
        .assert()
        .success();
    let report: Value = serde_json::from_slice(&out.get_output().stdout).unwrap();
    report["data"].clone()
}

#[test]
fn only_switch_on_confirmed_savings() {
    let d = choose(12, |_, _| {});
    assert_eq!(d["effective_config"], "new");
    assert_eq!(d["accepted"], true);
    for d in [
        choose(7, |_, _| {}),
        choose(12, |r, i| {
            if i == 1 {
                r["accepted"] = json!(false)
            }
        }),
        choose(12, |r, i| {
            if i > 0 {
                r["score"] = json!(if i == 1 { 0.7 } else { 0.9 })
            }
        }),
        choose(12, |r, i| {
            if i == 1 {
                r["cost_usd"] = json!(100)
            }
        }),
        choose(12, |r, i| {
            if i > 0 {
                r["cost_usd"] = json!(2);
                r["score"] = json!(1)
            }
        }),
    ] {
        assert_eq!(d["effective_config"], "old", "{d}");
        assert_eq!(d["accepted"], false);
    }
}

#[test]
fn reject_unsafe_options_and_incomplete_costs() {
    for options in [
        vec![],
        vec!["--baseline", "old", "--max-pass-drop", "0.1"],
        vec!["--baseline", "old", "--min-pass-rate", "0.9"],
        vec!["--baseline", "old", "--objective", "quality"],
        vec!["--baseline", "old"],
    ] {
        Command::new(assert_cmd::cargo::cargo_bin!("superfine"))
            .args(["agent-tune", "-", "--auto-select", "--json"])
            .args(options)
            .write_stdin(
                r#"{"config":"old","task_id":"one","split":"train","ms":1,"accepted":false}"#,
            )
            .assert()
            .failure()
            .stdout("");
    }
}
