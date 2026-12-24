<p align="center">
  <img src="docs/assets/superfine.png" width="100%" alt="Superfine 3.2 — a stream of light passing through a timing plane">
</p>

<p align="center"><strong>Benchmark commands, sessions and HTTP requests. Check the answers before calling a winner.</strong></p>
<p align="center">
  <a href="https://github.com/Supersynergy/superfine/releases/tag/v3.2.0">Download</a> &nbsp;·&nbsp;
  <a href="docs/methods.md">How it works</a> &nbsp;·&nbsp;
  <a href="docs/benchmarks/README.md">Measurements</a> &nbsp;·&nbsp;
  <a href="docs/ranking.md">Search quality</a> &nbsp;·&nbsp;
  <a href="docs/README.de.md">Deutsch</a>
</p>

## Start with two commands

Download a [release archive](https://github.com/Supersynergy/superfine/releases/tag/v3.2.0) or build with Rust 1.97+:

```sh
cargo install --locked --git https://github.com/Supersynergy/superfine --tag v3.2.0 superfine
```

Compare a direct executable with the same operation through a shell on macOS or Linux:

```sh
superfine race -r 24 --check 'printf hello' 'sh -c "printf hello"'
```

Superfine checks stdout once, then alternates the order of the two commands. Each round yields a paired difference. If the interval overlaps the noise band, the verdict is **inconclusive**. For a single command, try `superfine 'git --version'`.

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
| Is the new build slower? | [`superfine compare before.json after.json --fail-on-regression`](docs/methods.md#compare-revisions) |
| How long does a user wait inside a session? | [`superfine session --input requests.txt 'cat'`](docs/methods.md#sessions-and-http) |
| Are the responses successful? | [`superfine http --jobs 2 -r 6 http://localhost:8080/health`](docs/methods.md#sessions-and-http) |
| Which endpoint is faster? | [`superfine http -r 12 --warmup 1 --compressed https://a.example/ https://b.example/`](docs/methods.md#sessions-and-http) |
| Can a long run resume after a failure? | [`superfine sweep --to 20 --key demo-v1 --out trials.jsonl 'echo {n}'`](docs/methods.md#resumable-sweeps) |
| Can my agent inspect a report? | [`superfine mcp run.json`](docs/methods.md#reports-and-agents) |

## Compare endpoints and tools

Pass two to eight URLs and Superfine requests them in balanced rounds. Each endpoint gets median, p95 and time to first byte, plus a paired verdict against the first one:

```sh
superfine http -r 12 --warmup 1 --compressed http://localhost:8080/old http://localhost:8080/new
```

To compare tools written in different languages, list them in a manifest. [Tool bench](docs/benchmarks/tool-bench/README.md) checks each command's output before timing it.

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

![agent-tune on a synthetic example: large is beaten on cost, tokens and time, small fails a task, small-checked is picked and passes the holdout](docs/assets/agent-tune.svg)

[Fields, limits and objectives →](docs/ranking.md#agent-configurations)

Supply your own judgments and rankings, or [run a trusted adapter](docs/ranking.md#selection). The optimizer chooses among explicit configurations. A holdout failure blocks the choice instead of silently substituting another candidate.

## Large sweeps

```sh
superfine -r 2 -P n 1 32 --export-json timings.json 'echo {n}'
```

A regular JSON file stays readable after each completed command. Superfine appends the new result and replaces the closing delimiters instead of reformatting every prior result. For interruption and recovery, use [a keyed sweep](docs/methods.md#resumable-sweeps).

---

Superfine is a Rust fork of [Hyperfine](https://github.com/sharkdp/hyperfine) by David Peter and contributors. Classic exports retain schema 2. New reports use `superfine/3`. [Changelog](docs/CHANGELOG.md) · [MIT or Apache 2.0](LICENSE) · [Upstream citation](docs/reference/upstream.cff)
