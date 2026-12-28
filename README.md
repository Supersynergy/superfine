# Superfine 3.8.0

**Which command is faster? Which agent solves the task for less?** Superfine is a Rust CLI built on Hyperfine. Compare commands that produce the same output, find where a process spends time, or test a cheaper agent against your current setup on fresh tasks.

[Download](#install) · [Hyperfine vs Superfine](#hyperfine-vs-superfine) · [Workflow simulation](#replay-a-workflow-without-calling-a-model) · [All 18 commands](#command-guide) · [Deutsch](docs/README.de.md)

**New in 3.8:** `agent-tune --auto-select` returns the configuration to use. It keeps the baseline unless a cheaper candidate passes every task and confirms savings on at least eight separate holdout tasks. [Try it](#automatic-selection)

## Install

[Mac · Apple Silicon](https://github.com/Supersynergy/superfine/releases/download/v3.8.0/superfine-v3.8.0-aarch64-apple-darwin.tar.gz) · [Mac · Intel](https://github.com/Supersynergy/superfine/releases/download/v3.8.0/superfine-v3.8.0-x86_64-apple-darwin.tar.gz) · [Linux x64 · glibc](https://github.com/Supersynergy/superfine/releases/download/v3.8.0/superfine-v3.8.0-x86_64-unknown-linux-gnu.tar.gz) · [Windows x64](https://github.com/Supersynergy/superfine/releases/download/v3.8.0/superfine-v3.8.0-x86_64-pc-windows-msvc.zip) · [SHA256SUMS](https://github.com/Supersynergy/superfine/releases/download/v3.8.0/SHA256SUMS)

Verify the archive against the checksums, unpack it and run `./superfine --version` (`.\superfine.exe --version` in PowerShell). Add the directory containing the executable to `PATH` for the examples below. Or build from source with Rust 1.101 or newer:

```sh
cargo install --locked --git https://github.com/Supersynergy/superfine --tag v3.8.0 superfine
```

## Compare two commands

On macOS or Linux, compare the `printf` executable with a shell running its own `printf`. Both print the same five bytes. You are timing the two complete commands, not shell startup in isolation.

```sh
superfine race -r 24 --check 'printf hello' 'sh -c "printf hello"'
```

`--check` compares stdout once before timing. A mismatch stops the race. It does **not** check files, stderr or side effects. Only benchmark commands you can safely repeat.

`race` alternates **AB, BA** so neither command always goes first. A negative change means B took less time. Superfine uses the full interval for the paired change to decide:

| Verdict | Meaning with the default 1% threshold |
| --- | --- |
| `faster` / `slower` | The whole interval is below −1% / above +1%. |
| `within_noise` | The whole interval fits inside the ±1% band. |
| `inconclusive` | The evidence does not settle the question. |

Use `-r` for a fixed number of rounds. Without it, Superfine checks precision at planned intervals. [Statistics, stopping rules and limits](docs/methods.md#what-the-interval-means)

## Hyperfine vs Superfine

[Hyperfine 2.0.0](https://github.com/sharkdp/hyperfine/releases/tag/v2.0.0) is a good fit when you want to time commands and export measurements. Superfine keeps that [classic mode](docs/reference/commands.md) and adds **18 subcommands** for comparisons, tuning and evaluation. The table compares built-in features, not what you could script around either tool.

| Built-in capability | Hyperfine 2.0.0 | Superfine 3.8.0 |
| --- | :---: | :---: |
| Repeated runs, warmups, setup and cleanup | ✓ | ✓ |
| Parameter scans, environment variables and shell mode | ✓ | ✓ |
| Wall time, CPU, peak memory and hardware counters where supported | ✓ | ✓ |
| JSON, CSV, Markdown, AsciiDoc and Org exports | ✓ | ✓ |
| JSON Lines streaming, one result at a time | — | `--export-json-lines` |
| Alternating AB/BA pairs and a stdout check before timing | — | `race --check` |
| Precision targets, time budgets and noise-aware verdicts | — | `race` |
| Compare up to 64 reports with one baseline and block CI regressions | — | `compare` |
| First output, custom milestones and process tree | — | `phases` |
| Time repeated replies in a persistent process | — | `session` |
| GET requests, first byte and total latency | — | `http` |
| Combine inputs and verify output against individual calls | — | `batch --verify` |
| Resume a parameter sweep using an explicit identity key | — | `sweep --resume` |
| Search parameters, eliminate candidates and confirm on fresh rounds | — | `search` / `supertune` |
| Precision, recall and nDCG for ranked results | — | `score` |
| Choose a retrieval configuration under quality constraints | — | `tune` |
| Import promptfoo, Inspect, Harbor and SynergyCoder results | — | `import` |
| Compare agent quality, cost, tokens, tool calls and latency | — | `agent-tune` |
| Require named outcome checks on every run | — | `agent-tune --goal-check` |
| Estimate when tuning costs pay off | — | `agent-tune --tuning-cost-usd` |
| Keep the baseline unless paired tasks confirm savings without quality loss | — | `agent-tune --auto-select` |
| Run elimination rounds and validate the finalist on separate tasks | — | `tournament` |
| Replay retries, parallel steps and fallback chains without model calls | — | `simulate` |
| Check convergence, stress individual steps and project volume | — | `simulate --checkpoints` |
| Choose a setup per task category with health checks | — | `board` |
| Set up optional optimizers and run commands in their environments | — | `init` / `with` |
| Expose a saved report to MCP clients, read-only | — | `mcp` |

**Moving a script?** Try `superfine -w 2 -r 12 'git --version'`. Both tools run commands directly by default. Use `-S` for shell expressions in classic mode. If an executable shares a subcommand name, write `superfine -- 'race'`. Classic JSON keeps schema 2. Analysis reports such as `race --json` use `superfine/3`.

## Replay a workflow without calling a model

The example files are in the repository, not the binary archive. If you already have a checkout, start at its root. Otherwise:

```sh
git clone --branch v3.8.0 https://github.com/Supersynergy/superfine.git
cd superfine
```

Should a small model try first, should both models have to pass, or is one checked result enough? The [plan](docs/examples/replay.json) and [synthetic runs](docs/examples/replay.jsonl) let you try all three without an account or API key.

```sh
superfine simulate docs/examples/replay.json --runs docs/examples/replay.jsonl \
  --samples 2000 --checkpoints 50,500 --stress-pct 10 --seed 1
```

| Workflow | Simulated pass rate | USD per success | Median latency |
| --- | ---: | ---: | ---: |
| `escalate` · try small, then large on failure | 100.0% | $0.0237 | 620 ms |
| `verified` · use the checked setup alone | 76.0% | $0.0073 | 260 ms |
| `double-check` · run both and require both to pass | 25.0% | $0.1191 | 440 ms |

In this example, `verified` costs the least per success. If you require a 95% pass rate, only `escalate` qualifies. These are **estimates from two tasks**. Test the choice on fresh tasks before switching.

- **Check stability:** `verified` moves from 70.0% after 50 draws per task to 74.2% after 500 and 76.0% after 2,000. Each checkpoint reuses the first draws of the same run. They are not independent confirmations.
- **Check sensitivity:** `--stress-pct 10` makes one stage at a time less reliable, slower and more expensive. `--volume 500` projects totals for 500 tasks.
- **Control concurrency:** `--jobs auto` keeps small jobs serial and uses up to eight workers, subject to available CPUs and a 64 MiB budget for concurrent timing buffers. A larger replay runs alone. `-j 1` is serial; `-j N` sets a limit up to 16. The same seed gives the same report across worker counts.

### Replay performance on Apple Silicon

On one M4 Max, the median wall time for 1,327 synthetic tasks fell from **243.8 ms in 3.6.0 to 47.4 ms in 3.7.0** (16 paired rounds, 480 draws per task, 9% stress). Peak RSS rose from 45.8 to 51.7 MiB. On 1,139 fresh tasks under heavier load, the median paired time reduction was 62% over 24 rounds.

These figures measure **Superfine running the simulation**, not model latency or speed relative to Hyperfine. Neither comparison showed a clear gain with one worker. [Release measurements and reproducibility checks](https://github.com/Supersynergy/superfine/releases/tag/v3.7.0)

### Tune the worker limit on your machine

`supertune` is an alias for `search`. This example tests four limits against a one-worker baseline on a larger replay of the small fixture:

```sh
superfine supertune --check --param 'jobs=1,auto,4,8' --confirm 20 \
  'superfine simulate docs/examples/replay.json --runs docs/examples/replay.jsonl --samples 50000 --stress-pct 10 --seed 1 --jobs {jobs} --json'
```

The first value is the baseline. The candidate must match its stdout and win fresh timing rounds. No confirmed improvement means a nonzero exit. Superfine leaves your settings unchanged. Use [separate training and holdout inputs](docs/ranking.md#simulate-workflows-before-paying-for-them) before choosing a limit for real workloads.

## Evaluate agents and search results

### Automatic selection

```sh
superfine agent-tune docs/examples/agent-runs.jsonl --baseline large --auto-select --json
```

The example has just one holdout task. The training pick is `small-checked`, but `data.effective_config` stays `large`. Use that field for routing, **not** `selected`. Exit zero means a valid decision, not necessarily a switch. On errors keep your existing setting. Superfine does not edit your provider settings.

Use measured runs, including failed attempts and fallback costs. Repeats do not count as new tasks. The candidate must meet all limits, lose no task in pass rate or mean score, and reduce both paired and mean costs. [Decision rules](docs/ranking.md#agent-configurations)

### If you already have results

```sh
superfine agent-tune docs/examples/agent-runs.jsonl
superfine agent-tune docs/examples/outcomes.jsonl --manifest --goal-check reflection
```

The cheapest setup fails one of two training tasks. `small-checked` passes both and the separate holdout task. Add `--baseline NAME` to require evidence that switching beats your current setup.

![The small setup fails one task. The checked setup passes both at $0.059 versus $0.400 for the large setup.](docs/assets/agent-tune.svg)

The second example rejects `sent-only`: it sent a request but did not prove the outcome. `--manifest` requires six boolean checks. Repeat `--goal-check NAME` to require your own. A missing check is an input error; a false check fails the run. **You supply the checks.** Superfine does not verify the underlying evidence. [Input format and selection rules](docs/ranking.md#agent-configurations)

### If you need to run the experiment

```sh
superfine tournament docs/examples/tournament/plan.json -o runs.jsonl --objective tokens
```

The demo uses local shell scripts, not a model. Five setups compete on 24 tasks. Weak setups drop out early, so the demo takes **56 runs instead of 120**. On the 16 tasks kept for the final, `lean` matches `careful` on passes and uses 54.7% fewer tokens by median paired change.

![Two setups leave after two tasks, another after four. The finalist faces the baseline on 16 unseen tasks.](docs/assets/tournament.gif)

Use a new output file for a new experiment. Rerun the same command to resume. Real plans execute commands and can spend money. Inspect them first with `--dry-run`, then set `--max-runs` or `--budget-usd`. [Plan format](docs/ranking.md#tournaments) · [Remember the winner](docs/ranking.md#a-loop-that-learns) · [When tournaments miss improvements](docs/benchmarks/false-winners/README.md)

### If you are tuning a search engine

```sh
superfine score docs/examples/rankings.jsonl
superfine tune docs/examples/rankings.jsonl --min-recall 1 --min-ndcg 0.9
```

`quick` returns only half the relevant results in training. `ranked` takes longer but clears both quality thresholds and passes a separate query. [How to read precision, recall and nDCG](docs/ranking.md#how-to-read-the-scores)

## Catch regressions in CI

Save a baseline. This example measures the CLI's own startup. Replace the quoted command with your workload.

```sh
superfine race -r 32 --save before.json 'superfine --version'
```

After changing the build, repeat that command with `--save after.json`. Keep the machine, inputs, command and warmup unchanged. `--save` never overwrites a report.

```sh
superfine compare before.json after.json --fail-on-regression
```

The gate exits nonzero for both a slowdown and inconclusive evidence. Add up to 64 candidate reports in chronological order to find the first supported regression. Each is compared with the same baseline. [How saved reports differ from paired races](docs/methods.md#compare-revisions)

## Command guide

| I want to… | Command and guide |
| --- | --- |
| Compare equivalent commands or builds | [`race`](docs/methods.md#two-ways-to-time-a-command) · [`compare`](docs/methods.md#compare-revisions) |
| Locate startup delays, first output and custom milestones | [`phases`](docs/methods.md#phases-of-a-process) |
| Measure replies in one process or compare up to eight GET endpoints | [`session` · `http`](docs/methods.md#sessions-and-http) |
| Group arguments safely or resume an interrupted range | [`batch`](docs/methods.md#group-inputs-without-a-shell) · [`sweep`](docs/methods.md#resumable-sweeps) |
| Find faster flags and confirm the gain | [`search`](docs/methods.md#search-for-faster-options) (alias `supertune`) |
| Evaluate ranked results against relevance judgments | [`score`](docs/ranking.md#how-to-read-the-scores) · [`tune`](docs/ranking.md#selection) |
| Read promptfoo, Inspect, Harbor or SynergyCoder results | [`import`](docs/ranking.md#results-of-other-harnesses) |
| Analyze saved agent runs or run a competition | [`agent-tune`](docs/ranking.md#agent-configurations) · [`tournament`](docs/ranking.md#tournaments) |
| Replay strategies or choose a setup per task category | [`simulate`](docs/ranking.md#simulate-workflows-before-paying-for-them) · [`board`](docs/ranking.md#compare-across-task-categories) |
| Set up or use optional Rustuna, GEPA, DSPy and Opik environments | [`init` · `with`](docs/methods.md#optional-engines) |
| Give an MCP client read-only access to one saved report | [`mcp`](docs/methods.md#reports-and-agents) |

<details>
<summary>Example: replace twelve Git processes with one</summary>

```sh
git rev-list --max-count=12 HEAD | superfine batch --input - --verify 'git show --no-patch --format=%H --no-walk=unsorted'
```

`--verify` runs the separate calls and the grouped call, then checks stdout byte for byte. Omit it only after confirming that grouping preserves the result. [Measurements for Git, ripgrep and jq](docs/benchmarks/README.md)

</details>

Classic `--export-json-lines` writes one result at a time. **Reusing a path erases the previous contents at startup.** To resume, use `sweep --resume` with a key that identifies the same inputs and program version.

[More examples](docs/examples/README.md) · [Classic options](docs/reference/commands.md) · [Measurement methods](docs/methods.md) · [Changelog](docs/CHANGELOG.md)

Superfine is a fork of [Hyperfine](https://github.com/sharkdp/hyperfine) by David Peter and contributors. [MIT or Apache 2.0](LICENSE) · [Upstream citation](docs/reference/upstream.cff)
