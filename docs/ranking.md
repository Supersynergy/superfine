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

Which model, prompt or tool setup should an agent use? `agent-tune` answers from runs you already have. It starts no agent and calls no model.

```sh
superfine agent-tune docs/examples/agent-runs.jsonl
superfine agent-tune docs/examples/agent-runs.jsonl --objective cost --max-p95-ms 60000 --json
```

One JSON object per line, one per configuration and task:

```json
{"config":"small-checked","task_id":"fix-parser","split":"train","accepted":true,"ms":34000,"total_tokens":21000,"cost_usd":0.031,"tool_calls":9}
```

- Required: `config`, `task_id`, `split` (`train` or `holdout`), `accepted`, `ms`, `total_tokens`, `cost_usd`. Optional: `cache_write`, `cache_read`, `output_tokens`, `tool_calls`, `requests`, `rss_bytes`. Unknown fields are an error, so a misspelled name cannot pass as a missing one.
- `accepted` is your verdict, for example from a test suite. Let something other than the agent decide it.
- Within a split every configuration needs the same tasks. A task may appear in only one split.

A configuration is eligible if it reaches `--min-pass-rate` (default 1) and stays within `--max-p50-ms`, `--max-p95-ms`, `--max-tokens`, `--max-cost-usd` and `--max-tool-calls`. The last three are sums over a split, so a ceiling set for twenty training tasks is loose for five holdout tasks.

A configuration is off the Pareto front if another eligible one is at least as good on pass rate, mean cost, mean tokens and median time, and better on one of them. The pick always comes from the front. `--objective cost`, `tokens` or `latency` takes the lowest value. The default `balanced` averages the three after scaling each to the range of the eligible configurations. That score depends on which candidates you compare, so do not carry it over to another run.

As with `tune`, only the training pick can pass the holdout. Without holdout rows, or if the pick fails there, the exit status is nonzero. Two or three tasks show how the command works, not which setup is better: agents vary between runs, so use enough tasks and repeat the evaluation before you switch.
