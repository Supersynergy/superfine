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
        report(
            cmd(
                "agent-tune",
                "Select a Pareto-optimal agent configuration across pass rate, tokens, cost and latency",
            )
            .arg(arg(
                "file",
                "JSONL observations with config, task_id, split, accepted, ms, total_tokens and cost_usd",
            ))
            .arg(opt("min-pass-rate", "Minimum pass rate in 0..=1").default_value("1.0"))
            .arg(opt("max-p50-ms", "Median latency ceiling in milliseconds"))
            .arg(opt("max-p95-ms", "p95 latency ceiling in milliseconds"))
            .arg(opt("max-tokens", "Token ceiling per config, summed over a split"))
            .arg(opt("max-cost-usd", "Cost ceiling in USD per config, summed over a split"))
            .arg(opt("max-tool-calls", "Tool-call ceiling per config, summed over a split"))
            .arg(opt("objective", "Selection objective: balanced|cost|tokens|latency").default_value("balanced")),
        ),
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
                "Compare the same commands across two saved race reports",
            )
            .arg(arg("before", "Baseline JSON report"))
            .arg(arg("after", "Candidate JSON report"))
            .arg(opt("noise-pct", "Ignore changes inside this percent").default_value("1"))
            .arg(flag(
                "fail-on-regression",
                "Exit nonzero on supported regressions or inconclusive evidence",
            )),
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
