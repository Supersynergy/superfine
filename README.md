<h1 align="center">Superfine 3.7</h1>

<p align="center"><strong>Benchmark commands and coding agents. Check the answers before calling a winner.</strong></p>
<p align="center">
  <a href="https://github.com/Supersynergy/superfine/releases/latest">Download</a> &nbsp;·&nbsp;
  <a href="docs/examples/README.md">Examples</a> &nbsp;·&nbsp;
  <a href="docs/methods.md">How it works</a> &nbsp;·&nbsp;
  <a href="docs/benchmarks/README.md">Measurements</a> &nbsp;·&nbsp;
  <a href="docs/ranking.md">Search quality</a> &nbsp;·&nbsp;
  <a href="docs/README.de.md">Deutsch</a>
</p>

## Start with two commands

Download a [release archive](https://github.com/Supersynergy/superfine/releases/latest) or build with Rust 1.101+:

```sh
cargo install --locked --git https://github.com/Supersynergy/superfine --tag v3.7.0 superfine
```

Compare a direct executable with the same operation through a shell on macOS or Linux:

```sh
superfine race -r 24 --check 'printf hello' 'sh -c "printf hello"'
```

Superfine checks stdout once, then alternates the order of the two commands. Each round yields a paired difference. If the interval overlaps the noise band, the verdict is **inconclusive**. For a single command, try `superfine 'git --version'`.

## Which agent setup is better?

Model, prompt, effort, tools: every combination costs time and money to test. `tournament` runs them on your own tasks and knocks out weak ones early. The survivor then has to beat your current setup on tasks it was not chosen on.

![Animated tournament: two setups drop out after two tasks, one after four, lean beats careful on 16 new tasks](docs/assets/tournament.gif)

Try it with a pretend agent, without a model or an account:

```sh
git clone https://github.com/Supersynergy/superfine && cd superfine
superfine tournament docs/examples/tournament/plan.json -o runs.jsonl --objective tokens
```

- **Fewer runs.** This example takes 56 runs instead of 120. Everything already measured is kept, so you can stop and continue.
- **Fewer lucky winners.** "Unclear" keeps your current setup. With eight equally good setups, taking the lowest average switched for no reason in 142 of 200 simulated trials; the tournament never did. In return it misses more real gains. [Numbers and script →](docs/benchmarks/false-winners/README.md)
- **It can learn.** A command of your choice proposes new setups from the failures, and `--learn` remembers the champion.
- **Works with results you have.** `superfine import` reads promptfoo exports and Inspect logs.

[Seven examples to copy →](docs/examples/README.md) · [Plans, budgets and the learning loop →](docs/ranking.md#tournaments) · [Example for Claude Code →](docs/examples/tournament/claude.plan.json)

## Twelve inputs, one process

`batch` passes input items as separate arguments, without a shell. Before you adopt a faster invocation, use `--verify` to check that its stdout matches twelve individual calls byte for byte.

```sh
lookup='git show --no-patch --format=%H --no-walk=unsorted'
git rev-list --max-count=12 HEAD | superfine batch --input - --verify "$lookup"
```

Verification runs both strategies. Once you trust this command and input format, omit `--verify` to run only the grouped lookup:

```sh
git rev-list --max-count=12 HEAD | superfine batch --input - "$lookup"
```

![Measured time for Git, ripgrep and jq: twelve separate invocations compared with one grouped invocation](docs/assets/batching.svg)

Twelve paired rounds per workload on one Apple Silicon host. The gains come from **starting fewer processes**, not changes to Git, ripgrep or jq. [See the intervals, export results and raw samples →](docs/benchmarks/README.md)

## Choose a measurement

| Question | Command |
| --- | --- |
| How long does a command take? | [`superfine 'git status --short'`](docs/reference/commands.md) |
| Which version is faster? | [`superfine race --git -r 24 --save run.json 'git --version'`](docs/methods.md#compare-revisions) |
| Which revision first got slower? | [`superfine compare base.json v1.json v2.json v3.json`](docs/methods.md#compare-revisions) |
| Is the new build slower? | [`superfine compare before.json after.json --fail-on-regression`](docs/methods.md#compare-revisions) |
| How long does a user wait inside a session? | [`superfine session --input requests.txt 'cat'`](docs/methods.md#sessions-and-http) |
| Are the responses successful? | [`superfine http --jobs 2 -r 6 http://localhost:8080/health`](docs/methods.md#sessions-and-http) |
| Where does a process or agent lose time before it acts? | [`superfine phases -r 5 --tree 'git status --short'`](docs/methods.md#phases-of-a-process) |
| Which options make it faster? | [`superfine search --param 'j=1,4' 'rg -j {j} fn src'`](docs/methods.md#search-for-faster-options) |
| Which agent setup is better on my tasks? | [`superfine tournament plan.json -o runs.jsonl`](docs/ranking.md#tournaments) |
| Which order of agents pays off, judged from runs I have? | [`superfine simulate flow.json --runs runs.jsonl --checkpoints 100,500`](docs/ranking.md#simulate-workflows-before-paying-for-them) |
| Which setup for which kind of task? | [`superfine board suite.json`](docs/ranking.md#compare-across-task-categories) |
| Which endpoint is faster? | [`superfine http -r 12 --warmup 1 --compressed https://a.example/ https://b.example/`](docs/methods.md#sessions-and-http) |
| Can a long run resume after a failure? | [`superfine sweep --to 20 --key demo-v1 --out trials.jsonl 'echo {n}'`](docs/methods.md#resumable-sweeps) |
| Can my agent inspect a report? | [`superfine mcp run.json`](docs/methods.md#reports-and-agents) |

## Compare endpoints and tools

Pass two to eight URLs and Superfine requests them in balanced rounds. Each endpoint gets median, p95 and time to first byte, plus a paired verdict against the first one:

```sh
superfine http -r 12 --warmup 1 --compressed http://localhost:8080/old http://localhost:8080/new
```

To compare tools written in different languages, list them in a manifest. [Tool bench](docs/benchmarks/tool-bench/README.md) checks each command's output before timing it.

## From launch to the first action

`phases` shows when a process is created, prints, reaches your marks and exits. Next to each step it reports CPU time, so you can tell computing from waiting. `search` then tries options and repeats the winner's gain in fresh rounds.

```sh
superfine phases -r 5 --tty --until first_text --tree 'claude'
superfine phases -r 3 --agent claude "claude -p 'Read note.txt' --allowedTools Read --output-format stream-json --verbose"
superfine search --check --param 'j=1,2,4' 'rg --sort path -j {j} fn src'
```

The second command runs a real agent three times and uses your quota. For large option spaces, `superfine init` installs Rustuna in its own environment; GEPA, DSPy and Opik are available the same way. The `optuna` name remains a compatibility alias backed by Rustuna, including a small `import optuna` facade for core study/trial APIs. [Details →](docs/methods.md#optional-engines)

## Speed with a quality floor

Run this example from the repository root. The fast candidate drops a relevant result. The slower one retrieves both and passes a separate holdout.

```sh
superfine score docs/examples/rankings.jsonl
superfine tune docs/examples/rankings.jsonl --min-recall 1 --min-ndcg 0.9
```

`agent-tune` does the same for coding agents. Give it one line per finished task with pass or fail, time, tokens and cost. In this synthetic example the cheapest setup fails one of two tasks. The next cheapest passes both and is then checked on a third:

```sh
superfine agent-tune docs/examples/agent-runs.jsonl
```

For hard outcome requirements, add a boolean `checks` object to each row. Use
`--goal-check NAME` repeatedly, or `--will-hierarchy` for `metawill` (user need),
`priority` (conflicting preferences resolved as agreed), `outcome` and `boundaries`.
`--manifest` includes these four plus `action` and `proof`: taking a step is not
proof of its effect. Use independent checks; Superfine evaluates supplied labels,
not the underlying evidence. Optional `--goal-check reflection` checks completion
of a requested reflection, never a person's state. Missing required keys are errors;
false vetoes the run even if accepted. These modes require a 100% pass rate.

```sh
superfine agent-tune docs/examples/outcomes.jsonl --manifest --goal-check reflection --json
```

![agent-tune on a synthetic example: large is beaten on cost, tokens and time, small fails a task, small-checked is picked and passes the holdout](docs/assets/agent-tune.svg)

Add `--baseline NAME` to accept a setup only if it measurably beats the one you use today.

[Fields, limits and objectives →](docs/ranking.md#agent-configurations)

Supply your own judgments and rankings, or [run a trusted adapter](docs/ranking.md#selection). The optimizer chooses among explicit configurations. A holdout failure blocks the choice instead of silently substituting another candidate.

## Large sweeps

```sh
superfine -r 2 -P n 1 32 --export-json timings.json 'echo {n}'
```

A regular JSON file stays readable after each completed command. Superfine appends the new result and replaces the closing delimiters instead of reformatting every prior result. For interruption and recovery, use [a keyed sweep](docs/methods.md#resumable-sweeps).

---

Superfine is a Rust fork of [Hyperfine](https://github.com/sharkdp/hyperfine) by David Peter and contributors. Classic exports retain schema 2. New reports use `superfine/3`. [Changelog](docs/CHANGELOG.md) · [MIT or Apache 2.0](LICENSE) · [Upstream citation](docs/reference/upstream.cff)
