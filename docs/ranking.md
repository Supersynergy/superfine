# Which configuration is worth keeping?

A fast empty result should not win. Define relevance **before** running the candidates, set a minimum quality floor and reserve separate queries for validation.

```sh
superfine score docs/examples/rankings.jsonl
superfine tune docs/examples/rankings.jsonl --min-recall 1 --min-ndcg 0.9 --json
```

The example is intentionally small and synthetic. `quick` misses a judged document. `ranked` takes longer but retrieves both documents. No network or adapter is required.

## Observations

One JSON object per line, one per configuration and query. Grouping and IDs are case-sensitive. Use the same query set and judgments for every configuration within each split. A missing result list must be explicit (`[]`), not a dropped row. A query may appear in only one split.

```json
{
  "config": "ranked",
  "split": "train",
  "query": "compression",
  "relevance": {"zstd": 3, "brotli": 2},
  "ms": 14,
  "cpu_ms": 8,
  "rss_bytes": 9437184,
  "results": [
    {"id": "zstd", "at_ms": 4, "source": "B", "age_days": 3},
    {"id": "brotli", "source": "C"}
  ]
}
```

- `score` summarizes all supplied queries per configuration. `tune` requires `train` and `holdout`. Keep scores for future retesting separate from decisions already made.
- Grades range from 0 to 3, with at least one positive grade. Unknown items receive zero. Repeated IDs keep their rank positions but get no additional credit. Results must be in rank order.
- `ms` is end-to-end response latency. Optional `at_ms` is the item's elapsed arrival time, defaulting to `ms`. Optional `age_days` measures age at observation time. For `source`, choose a consistent identity such as publisher or repository.
- CPU and RSS are optional. Missing resource values are not counted as zero. A memory cap rejects candidates with incomplete memory data.

## How to read the scores

| Field | Computation |
| --- | --- |
| `precision_at_10` | Unique relevant hits in the first ten positions divided by ten, even for short lists. |
| `recall_at_100` | Fraction of known relevant documents recovered in the first hundred positions. |
| `ndcg_at_10` | Discounted gain (2^grade − 1) / log₂(rank + 1), normalized against the ideal top ten. |
| `success_rate` | Fraction of queries with at least one relevant hit at any rank. |
| `first_relevant_ms` | Mean earliest relevant arrival for successful queries only. Read it with success rate. |
| `duplicate_rate` | Repeated IDs within queries divided by all returned entries. |
| `sources`, `mean_age_days` | Count of distinct supplied sources and mean supplied age across first occurrences. |
| `ms_per_relevant`, `cpu_ms_per_relevant` | Total wall or CPU time divided by the number of unique relevant hits across queries. |

Rank scores are macro-averaged over queries. Latency uses the median and nearest-rank p95. The metrics follow the [TREC-style definitions in IR Measures](https://ir-measur.es/en/latest/measures.html); scores reflect your judgments, not every relevant item on the internet.

## Selection

`tune` filters training candidates by recall, nDCG and optional `--max-p95-ms` and `--max-rss-mib` caps. Among eligible candidates it minimizes median latency, then p95, then peak RSS, then name. Only the training winner can pass the holdout. A failed gate returns a nonzero exit; there is no fallback to another candidate after looking at validation results.

For a **trusted local plan**, use `superfine tune --run plan.json`. This explicitly executes programs. Superfine passes arguments directly, substitutes `{query}` in arguments (never the executable), rotates candidate order on training queries and executes only the selected candidate on the holdout. Each adapter must print a JSON array of hits on stdout and exit successfully. Timing includes adapter startup and output collection. Keep credentials, private queries and sensitive data out of shared plans.

```json
{
  "configs": [
    {"name":"narrow", "argv":["./my-search","--top","5","--json","{query}"]},
    {"name":"broad", "argv":["./my-search","--top","20","--json","{query}"]}
  ],
  "queries": [
    {"query":"compression","split":"train","relevance":{"zstd":3,"brotli":2}},
    {"query":"storage","split":"holdout","relevance":{"sqlite":3,"duckdb":2}}
  ]
}
```

Plans and observation files are limited to 8 MiB. A plan allows up to 64 candidates and 10,000 candidate/query pairs. Keep expanded argument lists within 64 KiB. Adapter stdout is limited to 8 MiB per invocation and 32 MiB per split.

Replace `./my-search` with your own adapter. This is a bounded grid over explicit candidates, not an unrestricted parameter search. Each query is evaluated once per candidate. Use enough different queries to represent the workload, and remeasure latency with [race](methods.md) before attributing a speedup.

## Agent configurations

### Automatic cost selection (3.8+)

```sh
superfine agent-tune runs.jsonl --baseline current --auto-select --json
```

Record each complete strategy as a configuration, including checks, failed attempts and fallback costs. Use the same tasks and independent outcome checks for each setup. Reserve at least eight new task IDs for `holdout` before tuning on `train`. Repeats count once. Superfine can check IDs, not independence or the truth of measurements. Never substitute simulated draws for tasks.

This mode uses the cost objective and requires every cost, 100% candidate pass rate and zero allowed quality drop. Only the training pick is tested. To switch, it must meet all limits, lose no holdout task in pass rate or mean score, and show both a statistically supported paired cost reduction and lower mean cost per task. Add `--max-p95-ms` to bound tail latency. A perfect sample does not guarantee future reliability.

Read `data.effective_config`, not the training pick `data.selected` or the comparison alone. Exit zero means a valid decision, including keeping the baseline (`data.accepted=false`); `data.selection_reason` explains why. Invalid input exits nonzero: keep your existing setting. `--save FILE` writes a new report, never a provider setting. Map the result only to trusted configurations. Without `--auto-select`, the usual exit codes apply.

Which model, prompt or tool setup should an agent use? `agent-tune` answers from runs you already have. It starts no agent and calls no model.

```sh
superfine agent-tune docs/examples/agent-runs.jsonl
superfine agent-tune docs/examples/agent-runs.jsonl --objective cost --max-p95-ms 60000 --json
```

If a fast answer can still miss the goal, require explicit boolean checks:

```sh
superfine agent-tune docs/examples/outcomes.jsonl --manifest --goal-check reflection --json
```

`--goal-check NAME` is repeatable. `--will-hierarchy` requires `metawill`, `priority`, `outcome` and `boundaries`; `--manifest` also requires `action` and `proof`. Supply a `checks` object on every row in these modes. A missing required key or duplicate check name is an input error; a false value vetoes the run, and a true value never overrides `accepted: false`. The pass rate must be 1. `constraints.failed_checks` counts false checks by split, configuration and name, including nonselected configurations. Check labels are supplied by the caller, not inferred from the response.

One JSON object per line, one per finished run:

```json
{"config":"small-checked","task_id":"fix-parser","split":"train","accepted":true,"ms":34000,"total_tokens":21000,"cost_usd":0.031,"tool_calls":9}
```

- Required: `config`, `task_id`, `split` (`train` or `holdout`), `accepted`, `ms`. Optional: `total_tokens`, `cost_usd`, `score`, `run`, `model`, `prompt_hash`, `task_hash`, `cache_write`, `cache_read`, `output_tokens`, `tool_calls`, `requests`, `rss_bytes`. Unknown fields are an error, so a misspelled name cannot pass as a missing one.
- `accepted` is your verdict, for example from a test suite. Let something other than the agent decide it.
- Within a split every configuration needs the same tasks. A task may appear in only one split.
- Run a task as often as you like. Runs are averaged per task first, so a task measured five times weighs as much as one measured once, and totals describe one pass over the split. Number the runs with `run`; two identical rows without it count as a copied line and stop the command.
- Leave out `cost_usd` or `total_tokens` if you do not know them, and never write 0 instead. If a rival lacks one, it is left out of the ranking. `--objective cost` then refuses to run, and `--max-cost-usd` rejects that configuration. Failed rows may lack both: a crashed agent reports nothing.
- `score` grades a result from 0 to 1 in addition to `accepted`. Put it on every row or on none.
- `model` and `prompt_hash` record what ran. A configuration name that covers two models or prompts is an error.

A configuration is eligible if it reaches `--min-pass-rate` (default 1) and `--min-score`, and stays within `--max-p50-ms`, `--max-p95-ms`, `--max-tokens`, `--max-cost-usd` and `--max-tool-calls`. The last three are sums over a split, so a ceiling set for twenty training tasks is loose for five holdout tasks.

A configuration is off the Pareto front if another eligible one is at least as good on pass rate, mean score, mean cost, mean tokens and median time, and better on one of them. The pick always comes from the front. `--objective cost`, `tokens` or `latency` takes the lowest value, `quality` the highest mean score, or pass rate without scores. The default `balanced` averages the three after scaling each to the range of the eligible configurations. That score depends on which candidates you compare, so do not carry it over to another run.

As with `tune`, only the training pick can pass the holdout. Without holdout rows, or if the pick fails there, the exit status is nonzero. Two or three tasks show how the command works, not which setup is better: agents vary between runs, so use enough tasks and repeat the evaluation before you switch.

### Compare with what you use today

Without a baseline, `agent-tune` names a pick even if two setups differ by one percent. Name your current setup to ask whether switching is justified:

```sh
superfine agent-tune runs.jsonl --objective cost --baseline current --tuning-cost-usd 5
```

The pick is compared with the baseline task by task, on the holdout only. Cost, tokens and time get a median change with the same kind of interval as `race`; changes inside `--noise-pct` (default 1) do not count. Quality gets an exact sign test over tasks, using `score` if present and the pass rate otherwise. All verdicts share one 5% error budget.

| Verdict | Meaning | Exit status |
| --- | --- | --- |
| `improved` | Quality or the objective is better, neither is worse | 0 |
| `trade_off` | One is better, but quality dropped or the objective rose | nonzero |
| `worse` | Quality or the objective is worse | nonzero |
| `unclear` | The runs do not settle it | nonzero |

A lower observed pass rate or score blocks `improved` even when the drop is not significant. The reverse does not hold: `tied` means no difference was seen, not that both are equally good. If the baseline itself wins the training split, it stays and the exit status is nonzero.

Plan at least eight holdout tasks; with fewer, some verdicts are impossible whatever the numbers say. Repeats make each task steadier but do not replace tasks. Choosing a new candidate after every look at the same holdout uses it up, so add fresh tasks for the next round.

`--tuning-cost-usd` is what the search for the pick cost you. The report divides it by the mean saving per holdout task, and only if the lower cost is supported.

## Tournaments

`agent-tune` judges finished runs. `tournament` also produces them, and it skips most of the runs a full grid would need.

```sh
superfine tournament docs/examples/tournament/plan.json --dry-run
superfine tournament docs/examples/tournament/plan.json -o runs.jsonl --objective tokens
```

This [example](examples/tournament/) uses a pretend agent, so it needs no model and no account. [`claude.plan.json`](examples/tournament/claude.plan.json) shows the same plan with a real one.

A plan names a `baseline`, the `configs` to try and the `tasks`:

| Field | Meaning |
| --- | --- |
| `configs[].argv` | Command as an array, no shell. `{prompt}` and `{task}` come from the task, `{plan}` is the folder of the plan |
| `configs[].env`, `model` | Extra environment variables, model name for the report |
| `configs[].files` | Prompt or settings files the setup depends on. If one changes, old runs no longer count for it |
| `grid.argv`, `grid.vary` | One setup for every combination of the listed values |
| `tasks[].dir` | Folder copied fresh for each run; the agent works in the copy |
| `tasks[].check` | Command that runs after the agent in the same copy. Exit status 0 means solved; a line `SCORE: 0.7` adds partial credit |
| `tasks[].split` | `train` or `holdout`. Without it, `--holdout-pct` (default 60) divides tasks by a stable hash of their id |

Keep checks outside `dir`, or the agent can read and edit them. The plan runs commands with your rights, and a copied folder is not a sandbox. Only start plans you trust.

1. All challengers and the baseline run the same few training tasks. The weaker half leaves, the number of tasks doubles, and so on until one challenger has run them all.
2. A challenger must be at least as reliable in training as the baseline, unless you set `--min-pass-rate`, and better on `--objective`.
3. Only then do the two finalists run the holdout, compared as described [above](#compare-with-what-you-use-today). The final stops early once the challenger could no longer win even with perfect results on every remaining task.

The exit status is 0 only for a new champion.

Superfine reads time itself. Tokens and cost come from `claude -p --output-format json` (or `stream-json --verbose`), from `codex exec --json`, from `syc --json` (tokens only), or from any program that prints `{"superfine":{"total_tokens":1200,"cost_usd":0.01}}`. Codex reports no price.

Every finished run is appended to `--out`. After Ctrl-C, a crash, `--max-runs` or `--budget-usd`, the same command continues where it stopped. The budget is checked before each run, so the runs already started can exceed it. Three broken runs in a row, for example during an outage or at a rate limit, stop the tournament without being recorded. `--jobs` runs several at once but inflates their time.

### A loop that learns

```sh
superfine tournament docs/examples/autolearn/plan.json -o runs.jsonl \
  --objective tokens --generations 2 --learn champion.json
```

`propose` in the plan is a command that suggests the next setups. `{request}` is the path of a JSON file with the champion and all training results, including the end of each check's output. It prints `{"configs":[...]}`. Superfine itself still calls no model; the command can, for example with GEPA through `superfine with gepa`. It never receives holdout results, but it runs with your rights and could read the plan, so do not tell a model where the plan is.

`--learn` stores the champion. The next tournament defends it, whatever baseline the plan names. All generations of one call share a 5% error budget, so more generations need more holdout tasks. Separate calls do not know of each other: once you have tested many ideas on one holdout, add fresh tasks.

The proposal request also carries `archive`, the summaries of earlier generations (baseline, finalist, accepted, changes), so a proposer can build on more than the last champion. `--patience N` stops generations after N without a new champion and reports `stopped: "plateau"`. The report adds `generations_run`, `archive` and a yield ledger: `tokens_spent`, `accepted_changes` and `tokens_per_accepted` (tokens per accepted, holdout-backed improvement). For an archive with softmax parent selection, a slower strategy timescale and a rotating holdout, use the Loop-RSI loop in the autolearn skill with the tournament as evaluator.

## Simulate workflows before paying for them

`simulate` replays workflows with runs you have already measured. No model is called, so comparing ten escalation orders costs nothing.

```sh
superfine simulate flow.json --runs runs.jsonl --split train --volume 500 --stress-pct 10
```

```json
{"flows": {
  "lean-then-strong": {"escalate": [{"step": "lean"}, {"step": "strong"}]},
  "two-tries": {"retry": {"times": 2, "node": {"step": "lean"}}},
  "both": {"par": {"need": "any", "of": [{"step": "lean"}, {"step": "strong"}]}}
}}
```

A `step` names a `config` in the rows. `seq` stops at the first failure, `escalate` at the first success, `par` pays every branch in full. Draws are made per task, so a hard task stays hard in every step, and `--seed` makes the report repeatable.

Each flow gets its pass rate, tokens and cost per success, median and p95 time and a Pareto mark. `--volume` projects totals for that many tasks. `--stress-pct` makes one step at a time less reliable, slower and more expensive, and lists the one that matters most first: by lost pass rate, then by cost (or tokens) per success, then time.

To inspect how results change with the sample count, use the [example plan](examples/replay.json) and its [synthetic measurements](examples/replay.jsonl):

```sh
superfine simulate docs/examples/replay.json --runs docs/examples/replay.jsonl --checkpoints 50,500 --samples 2000 --stress-pct 10
```

`--checkpoints` accepts up to eight strictly increasing positive counts below `--samples`. Each `flows[].checkpoints` entry uses the first N draws **of each task**, not the first N draws overall. It matches the baseline statistics of a standalone `--samples N` run with the same seed. No extra draws are made. These are nested estimates, not independent evidence. Stress, volume and Pareto comparisons apply at the final count only. Nothing is cached on disk.

`--jobs auto` (default) schedules independent flows and stress cases as workers finish. Small jobs stay serial. Automatic concurrency is capped at eight workers and available CPUs. `-j N` requests a maximum of 1–16 workers. Timing buffers use a 64 MiB concurrency budget; a single larger replay runs alone. One flow without stress has only one job. Scheduling does not change the report or the simulated cost of a parallel workflow.

To measure a machine-specific limit, put one workload stem per line in `train.txt` and different stems in `holdout.txt`. For example, `build` refers to `build.json` and `build.jsonl`. Run this on representative workloads, not the tiny example above:

```sh
superfine supertune --param jobs=auto,1,2,4,8 --input train.txt --holdout holdout.txt --check --confirm 20 'superfine simulate {input}.json --runs {input}.jsonl --jobs {jobs} --stress-pct 10 --json'
```

Keep `auto` unless fresh measurements confirm a gain. SuperTune does not change your settings.

It stops with an error when a step has no run for a task, or when a flow runs a config twice per task and there is only one measured run. It cannot know what a failed attempt left in the directory. Treat the winner as a suggestion and measure it for real.

## Compare across task categories

`board` answers which setup to use for which kind of task.

```sh
superfine board suite.json
```

```json
{
  "health": "health.json",
  "categories": [
    {"name": "bugfix", "runs": "bugfix.jsonl", "baseline": "current"},
    {"name": "refactor", "runs": "refactor.jsonl", "baseline": "current", "objective": "cost"}
  ]
}
```

Each category picks on its training tasks and judges the pick against the baseline on the holdout, as `agent-tune` does. `objective` defaults to `tokens`. A category is judged on every task its setups ran. The baseline must have run them all, and no task may come from a single setup, otherwise `board` stops instead of guessing. A blocked setup is never picked and its rows never count. A blocked baseline is the exception: it stays the reference and meets the same rules and checks as any other. Setups that ran only some training tasks, for example after a tournament knocked them out, are listed as incomplete. A pick that misses `min_pass_rate` on the holdout `fails holdout`. A pick that ran only part of the holdout reads `holdout incomplete`, with the runs it passed. The overall table ranks setups that ran every training task in every category under one setup, first by their worst pass rate, then by how many times the best figure they need. It is descriptive, not a verdict.

The optional health file keeps tools you should not adopt from being picked:

```json
{"max_idle_days": 90, "allowed_licenses": ["MIT", "Apache-2.0"],
 "configs": {"lean": {"license": "MIT", "days_since_push": 2, "archived": false}}}
```

Every entry states `archived`. A setup without an entry, or without a figure a gate needs, is blocked.

## Results of other harnesses

```sh
superfine import results.json --list
superfine import results.json | superfine agent-tune - --baseline my-provider --objective cost
```

`import` recognises a promptfoo JSON export, an Inspect log (`.json`, or `inspect log dump run.eval > run.json`) and a SynergyCoder bench ledger. Several files can be combined. `--only NAME` picks configs and `--shared` keeps the tasks all of them ran, because a comparison needs the same tasks. Unknown costs stay unknown. Cached promptfoo results have no real latency; the command tells you if it finds any.
