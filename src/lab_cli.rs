// Shared by the binary and the completion generator.
fn lab_commands() -> Vec<Command> {
    fn cmd(name: &'static str, about: &'static str) -> Command {
        Command::new(name)
            .styles(STYLES)
            .about(about)
            .max_term_width(94)
    }
    fn flag(name: &'static str, help: &'static str) -> Arg {
        Arg::new(name)
            .long(name)
            .action(ArgAction::SetTrue)
            .help(help)
    }
    fn opt(name: &'static str, help: &'static str) -> Arg {
        Arg::new(name)
            .long(name)
            .value_parser(NonEmptyStringValueParser::new())
            .help(help)
    }
    fn num(
        name: &'static str,
        default: &'static str,
        low: u64,
        high: u64,
        help: &'static str,
    ) -> Arg {
        Arg::new(name)
            .long(name)
            .value_parser(clap::value_parser!(u64).range(low..=high))
            .default_value(default)
            .help(help)
    }
    fn arg(name: &'static str, help: &'static str) -> Arg {
        Arg::new(name)
            .required(true)
            .value_parser(NonEmptyStringValueParser::new())
            .help(help)
    }
    fn report(c: Command) -> Command {
        c.arg(flag(
            "json",
            "Write only the machine-readable report to stdout",
        ))
        .arg(
            opt("save", "Save a new JSON report; never overwrite a file")
                .value_hint(ValueHint::FilePath),
        )
    }
    fn timeout() -> Arg {
        num(
            "timeout-ms",
            "10000",
            1,
            300000,
            "Timeout per request in milliseconds",
        )
    }
    fn many(name: &'static str, help: &'static str) -> Arg {
        Arg::new(name)
            .long(name)
            .action(ArgAction::Append)
            .value_parser(NonEmptyStringValueParser::new())
            .help(help)
    }
    fn probe(c: Command) -> Command {
        c.arg(many(
            "mark",
            "NAME=TEXT: time when TEXT first appears on stdout or stderr (repeatable)",
        ))
        .arg(many(
            "mark-file",
            "NAME=PATH: time when PATH is created or changed (repeatable)",
        ))
        .arg(
            opt("agent", "Add marks for an agent's JSON event stream")
                .value_parser(["claude", "codex"]),
        )
        .arg(opt(
            "until",
            "Stop the command and its process group once this mark or first_output is reached",
        ))
        .arg(flag(
            "tty",
            "Run in a pseudo terminal, as interactive programs expect; adds first_text",
        ))
        .arg(
            Arg::new("idle-ms")
                .long("idle-ms")
                .value_parser(clap::value_parser!(u64).range(1..=60000))
                .conflicts_with("until")
                .help("Stop after this many milliseconds without output; adds settled"),
        )
        .arg(num(
            "timeout-ms",
            "60000",
            1,
            3600000,
            "Limit for one execution in milliseconds",
        ))
        .arg(opt("dir", "Working directory of the command").value_hint(ValueHint::DirPath))
        .arg(opt(
            "prepare",
            "Quoted command to run before every execution, not timed",
        ))
        .arg(opt("noise-pct", "Minimum meaningful relative change in percent").default_value("1"))
    }
    fn rules(c: Command) -> Command {
        c.arg(
            opt("objective", "What to improve")
                .value_parser(["balanced", "cost", "tokens", "latency", "quality"])
                .default_value("balanced"),
        )
        .arg(
            opt("score-method", "Normalization for the balanced objective")
                .value_parser(["minmax", "rank"])
                .default_value("minmax"),
        )
        .arg(
            opt("test", "Paired quality test against the baseline")
                .value_parser(["sign", "wilcoxon"])
                .default_value("sign"),
        )
        .arg(
            opt(
                "max-pass-drop",
                "Allowed observed quality drop in 0..=1 against the baseline",
            )
            .default_value("0"),
        )
        .arg(opt("min-score", "Minimum mean score in 0..=1"))
        .arg(opt("max-p50-ms", "Median latency ceiling in milliseconds"))
        .arg(opt("max-p95-ms", "p95 latency ceiling in milliseconds"))
        .arg(opt(
            "max-tokens",
            "Token ceiling per config, summed over a split",
        ))
        .arg(opt(
            "max-cost-usd",
            "Cost ceiling in USD per config, summed over a split",
        ))
        .arg(opt(
            "max-tool-calls",
            "Tool-call ceiling per config, summed over a split",
        ))
        .arg(
            opt(
                "noise-pct",
                "Ignore changes against the baseline inside this percent",
            )
            .default_value("1"),
        )
    }
    fn runs(n: &'static str) -> Arg {
        num("runs", n, 1, 1000, "Exact repetitions").short('r')
    }
    vec![
        cmd(
            "batch",
            "Run one direct command on groups of arguments in input order",
        )
        .arg(arg(
            "prefix",
            "Quoted executable and fixed arguments; items are appended without a shell",
        ))
        .arg(opt("input", "UTF-8 item file or - for stdin (8 MiB max)").required(true))
        .arg(num(
            "size",
            "128",
            1,
            4096,
            "Maximum number of items per invocation",
        ))
        .arg(flag("null", "Split items on NUL instead of newlines").short('0'))
        .arg(flag(
            "verify",
            "Also run each item separately; emit only byte-identical stdout (8 MiB max)",
        )),
        report(
            cmd(
                "race",
                "Alternate direct commands in balanced rounds; estimate paired changes",
            )
            .arg(
                arg(
                    "commands",
                    "One or more quoted commands. No shell expansion.",
                )
                .num_args(1..=64),
            )
            .arg(
                Arg::new("runs")
                    .long("runs")
                    .short('r')
                    .value_parser(clap::value_parser!(u64).range(1..=1000))
                    .conflicts_with_all(["min-runs", "max-runs", "budget-ms", "precision"])
                    .help("Exact rounds; disable adaptive stopping"),
            )
            .arg(num("min-runs", "12", 2, 1000, "First adaptive checkpoint"))
            .arg(num("max-runs", "96", 2, 1000, "Maximum adaptive rounds"))
            .arg(num(
                "budget-ms",
                "5000",
                1,
                86400000,
                "Soft total time limit, after minimum rounds; does not kill a running command",
            ))
            .arg(
                opt(
                    "precision",
                    "Stop at planned looks when median bounds fit this percentage",
                )
                .default_value("3"),
            )
            .arg(
                opt("noise-pct", "Minimum meaningful relative change in percent")
                    .default_value("1"),
            )
            .arg(
                num(
                    "warmup",
                    "1",
                    0,
                    1000,
                    "Excluded rounds per command; report first start separately",
                )
                .short('w'),
            )
            .arg(flag(
                "check",
                "Compare stdout bytes (up to 8 MiB) in a separate preflight; reject mismatches",
            ))
            .arg(opt(
                "energy-uj",
                "Read a cumulative device microjoule counter before/after each run",
            ))
            .arg(
                flag(
                    "git",
                    "Record the current Git commit as a label (not dirty changes)",
                )
                .conflicts_with("label"),
            )
            .arg(opt(
                "label",
                "Source revision or other label stored in this report",
            )),
        ),
        cmd(
            "sweep",
            "Stream an integer range to a locked, resumable JSONL file",
        )
        .arg(arg("template", "Quoted command with {n} placeholders"))
        .arg(num(
            "from",
            "1",
            0,
            u32::MAX as u64,
            "First integer, inclusive",
        ))
        .arg(
            Arg::new("to")
                .long("to")
                .required(true)
                .value_parser(clap::value_parser!(u64).range(0..=u32::MAX as u64))
                .help("Last integer, inclusive"),
        )
        .arg(num("step", "1", 1, u32::MAX as u64, "Integer increment"))
        .arg(runs("3"))
        .arg(opt("out", "New JSONL path or existing sweep to resume").required(true))
        .arg(
            opt(
                "key",
                "Revision + dataset identity, required for safe resume",
            )
            .required(true),
        )
        .arg(flag(
            "resume",
            "Verify existing prefix and continue; use only for idempotent jobs",
        )),
        report(
            cmd("http", "Measure bounded HTTP(S) GET requests with curl")
                .arg(
                    arg(
                        "url",
                        "One to eight endpoints; two or more are compared in balanced rounds. No redirects, no embedded credentials.",
                    )
                    .num_args(1..=8),
                )
                .arg(runs("5"))
                .arg(timeout())
                .arg(num(
                    "jobs",
                    "1",
                    1,
                    8,
                    "Maximum concurrent GETs (single URL)",
                ))
                .arg(num(
                    "warmup",
                    "0",
                    0,
                    1000,
                    "Excluded warmup requests per endpoint",
                ))
                .arg(flag(
                    "compressed",
                    "Ask curl to request and decode compressed responses like a browser",
                ))
                .arg(flag(
                    "keep-alive",
                    "Reuse one curl invocation across requests for keep-alive/HTTP2 timing (single URL, --jobs 1)",
                ))
                .arg(opt("noise-pct", "Minimum meaningful relative change in percent").default_value("1")),
        ),
        report(
            cmd(
                "session",
                "Time request → response lines in one persistent process",
            )
            .arg(arg(
                "worker",
                "Direct command; the worker reads and flushes one line per request",
            ))
            .arg(opt("input", "UTF-8 request lines").required(true))
            .arg(opt(
                "expect",
                "Match exact response lines against this UTF-8 file",
            ))
            .arg(timeout()),
        ),
        report(
            cmd(
                "score",
                "Score ranked results, latency and resource use by configuration",
            )
            .arg(arg(
                "file",
                "JSONL observations with query, judgments and ranked results",
            )),
        ),
        report(rules(
            cmd(
                "agent-tune",
                "Select a Pareto-optimal agent configuration across pass rate, tokens, cost and latency",
            )
            .arg(arg(
                "file",
                "JSONL rows with config, task_id, split, accepted and ms, or - for stdin; optional: total_tokens, cost_usd, score, run, model, prompt_hash",
            ))
            .arg(opt("min-pass-rate", "Minimum pass rate in 0..=1").default_value("1.0"))
            .arg(many("goal-check", "Require a named boolean check on every run (repeatable); requires 100% pass rate"))
            .arg(flag("will-hierarchy", "Require metawill, priority, outcome and boundaries checks"))
            .arg(flag("manifest", "Require will hierarchy plus action and proof of the outcome"))
            .arg(opt("baseline", "Current config; accept the pick only if it beats this one on the holdout"))
            .arg(flag("auto-select", "Choose by cost with 8+ paired holdouts and no quality loss; report effective_config even when keeping the baseline").requires("baseline"))
            .arg(
                opt("tuning-cost-usd", "What finding the pick cost; reports after how many tasks it pays off")
                    .requires("baseline"),
            ),
        )),
        report(rules(
            cmd(
                "tournament",
                "Run agent setups against each other on your tasks; knock out weak ones, confirm the winner",
            )
            .arg(arg(
                "plan",
                "JSON plan with baseline, configs, tasks and checks (runs its commands; only for trusted files)",
            ).value_hint(ValueHint::FilePath))
            .arg(
                opt("out", "Append finished runs to this JSONL file; an existing one is continued")
                    .short('o')
                    .required_unless_present("dry-run")
                    .value_hint(ValueHint::FilePath),
            )
            .arg(flag("dry-run", "Show rounds and the maximum number of runs, start nothing").short('n'))
            .arg(num("runs", "1", 1, 100, "Runs per setup and task").short('r'))
            .arg(num("jobs", "1", 1, 16, "Runs at the same time; more than 1 inflates latency").short('j'))
            .arg(
                opt("learn", "Remember the champion in this file and defend it next time")
                    .value_hint(ValueHint::FilePath),
            )
            .arg(num(
                "generations",
                "1",
                1,
                20,
                "Rounds of propose and compete; they share one error budget",
            ).short('g'))
            .arg(num(
                "patience",
                "0",
                0,
                1000,
                "Stop generations after N without a new champion (0 = off)",
            ))
            .arg(
                Arg::new("max-runs")
                    .long("max-runs")
                    .value_parser(clap::value_parser!(u64).range(1..=1000000))
                    .help("Stop before starting more runs than this"),
            )
            .arg(opt("budget-usd", "Stop starting runs once reported costs reach this"))
            .arg(opt(
                "min-pass-rate",
                "Minimum training pass rate in 0..=1 [default: that of the baseline]",
            ))
            .arg(num("holdout-pct", "60", 1, 99, "Share of tasks kept for the final if the plan sets no split"))
            .arg(num(
                "timeout-ms",
                "900000",
                1,
                86400000,
                "Limit for one agent run and for one check",
            )),
        )),
        report(
            cmd(
                "simulate",
                "Replay agent workflows with measured runs and compare them; no model is called",
            )
            .arg(arg("flow", "JSON with named flows made of step, seq, escalate, par and retry").value_hint(ValueHint::FilePath))
            .arg(many("runs", "Measurement rows as JSONL, as tournament writes them (repeatable)").required(true).value_hint(ValueHint::FilePath))
            .arg(num("samples", "2000", 1, 100000, "Draws per task"))
            .arg(opt("jobs", "Maximum simultaneous replays: auto or 1..16 (1 is serial)").short('j').default_value("auto"))
            .arg(opt("checkpoints", "Up to eight increasing sample counts below --samples, e.g. 50,200,500"))
            .arg(num("seed", "1", 0, u64::MAX, "Same seed, same report"))
            .arg(opt("split", "Rows to draw from").value_parser(["all", "train", "holdout"]).default_value("all"))
            .arg(opt("volume", "Project tokens, cost, failures and hours for this many tasks"))
            .arg(opt("stress-pct", "Make one step at a time this many percent worse")),
        ),
        report(
            cmd(
                "board",
                "Pick a setup per task category with a verdict, then rank setups over all categories",
            )
            .arg(arg("suite", "JSON with categories (name, runs, baseline, objective) and optional health file").value_hint(ValueHint::FilePath)),
        ),
        cmd(
            "import",
            "Turn results of promptfoo, Inspect, Harbor or SynergyCoder into rows for agent-tune",
        )
        .arg(arg("files", "Result files; the format is detected").num_args(1..=64).value_hint(ValueHint::FilePath))
        .arg(flag("list", "Only list configs with their tasks and runs").short('l').conflicts_with("shared"))
        .arg(many("only", "Keep only this config (repeatable)"))
        .arg(flag("shared", "Keep only tasks that every remaining config has run"))
        .arg(num("holdout-pct", "60", 1, 99, "Share of tasks marked as holdout")),
        report(
            cmd(
                "tune",
                "Select a fast eligible configuration; validate it on disjoint queries",
            )
            .arg(arg(
                "file",
                "JSONL observations, or a trusted plan with --run",
            ))
            .arg(flag(
                "run",
                "Execute the local plan's command arrays (only for trusted files)",
            ))
            .arg(opt("min-recall", "Minimum mean recall@100").default_value("0.9"))
            .arg(opt("min-ndcg", "Minimum mean nDCG@10").default_value("0.8"))
            .arg(opt("max-p95-ms", "Latency ceiling in milliseconds"))
            .arg(opt(
                "max-rss-mib",
                "Peak resident memory ceiling in MiB; missing measurements fail the gate",
            )),
        ),
        report(
            cmd(
                "compare",
                "Compare one baseline against up to 64 saved race reports in order",
            )
            .arg(arg("before", "Baseline JSON report"))
            .arg(arg("after", "Candidate JSON reports, oldest first").num_args(1..=64))
            .arg(opt("noise-pct", "Ignore changes inside this percent").default_value("1"))
            .arg(flag(
                "fail-on-regression",
                "Exit nonzero on supported regressions or inconclusive evidence",
            )),
        ),
        report(
            probe(
                cmd(
                    "phases",
                    "Time spawn, first output, named marks and exit; show where a process computes or waits",
                )
                .arg(
                    arg("commands", "One or more quoted commands. No shell expansion.")
                        .num_args(1..=16),
                )
                .arg(runs("10"))
                .arg(num("warmup", "0", 0, 1000, "Excluded rounds per command").short('w'))
                .arg(flag(
                    "tree",
                    "Also list helper processes and replaced executables (sampled every millisecond)",
                )),
            ),
        ),
        report(
            probe(
                cmd(
                    "search",
                    "Find faster options for a command; confirm the winner in fresh rounds",
                )
                .visible_alias("supertune")
                .arg(arg("template", "Quoted command with {NAME} slots"))
                .arg(
                    many(
                        "param",
                        "NAME=V1,V2: values to try, baseline first; an empty value drops the argument (repeatable)",
                    )
                    .required(true),
                )
                .arg(
                    opt(
                        "engine",
                        "halving tests every combination; rustuna samples large spaces; optuna is a compatibility alias",
                    )
                    .value_parser(["halving", "optuna", "rustuna"])
                    .default_value("halving"),
                )
                .arg(
                    opt("sampler", "Sampler for rustuna search")
                        .value_parser(["tpe", "cmaes", "random"])
                        .default_value("tpe"),
                )
                .arg(opt("state", "Locked JSONL checkpoint file to resume search runs").value_hint(ValueHint::FilePath))
                .arg(flag(
                    "sequential",
                    "Use exact anytime-valid e-values during confirmation (stops continuously at alpha=0.05)",
                ))
                .arg(opt("goal", "Phase to reach sooner").default_value("exit"))
                .arg(
                    opt("metric", "What to minimize; cpu is steadier on a busy host, memory is peak RSS")
                        .value_parser(["wall", "cpu", "memory"])
                        .default_value("wall"),
                )
                .arg(runs("3").help("Paired rounds per candidate; halving doubles them per rung"))
                .arg(num("trials", "30", 1, 10000, "Candidates proposed by rustuna"))
                .arg(num("seed", "0", 0, u32::MAX as u64, "Random seed for rustuna"))
                .arg(num("confirm", "20", 6, 1000, "Fresh rounds for the winner"))
                .arg(flag(
                    "check",
                    "Reject candidates whose stdout differs from the baseline (8 MiB max)",
                ).conflicts_with("check-cmd"))
                .arg(opt("check-cmd", "Quoted command that reads a candidate's stdout; exit 0 accepts it. SUPERFINE_INPUT holds the input line"))
                .arg(opt("min-pass-rate", "Share of inputs that must pass the check, 0..=1").default_value("1"))
                .arg(opt("input", "Lines substituted for {input}; one measurement runs all of them").value_hint(ValueHint::FilePath))
                .arg(opt("holdout", "Unseen lines that check and confirm the winner").value_hint(ValueHint::FilePath))
                .arg(opt("build", "Quoted command with {NAME} slots, run once per candidate before measuring, not timed"))
                .arg(opt("max-rss-mib", "Reject candidates whose peak memory exceeds this many MiB")),
            ),
        ),
        cmd(
            "init",
            "Install optional optimizers into their own environments; list what is available",
        )
        .visible_alias("initialize")
        .arg(
            Arg::new("engines")
                .num_args(0..)
                .value_parser(["all", "rustuna", "optuna", "gepa", "dspy", "opik"])
                .help("Engines to install [default: rustuna gepa; optuna is a rustuna alias]"),
        )
        .arg(flag("check", "Only show the current state; download nothing"))
        .arg(
            flag("dry-run", "Print the commands without running them").conflicts_with("check"),
        )
        .arg(flag("json", "Write the state as JSON")),
        cmd(
            "with",
            "Run a command inside an installed engine's environment with telemetry switched off",
        )
        .arg(
            arg("engine", "Installed engine").value_parser([
                "rustuna", "optuna", "gepa", "dspy", "opik",
            ]),
        )
        .arg(
            Arg::new("command")
                .required(true)
                .num_args(1..)
                .trailing_var_arg(true)
                .allow_hyphen_values(true)
                .value_parser(clap::value_parser!(std::ffi::OsString))
                .help("Command and its arguments, for example: python optimize.py"),
        ),
        cmd(
            "mcp",
            "Serve a fixed report over stdio (no command execution or path tools)",
        )
        .arg(arg(
            "file",
            "Saved Superfine report to expose to the client",
        )),
    ]
}
