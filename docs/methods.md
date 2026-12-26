# From measurements to a decision

![An optical instrument separating a tangled signal into parallel traces](assets/method.png)

## Two ways to time a command

Use `superfine 'your command'` for Hyperfine-style benchmarks, shell hooks, platform counters, CSV, JSON, or markup exports. The [classic guide](reference/commands.md) lists the available counters. Use `race` for direct, interleaved commands with uncertainty estimates. It takes quoted argument lists, not shell expressions. To time a program named like a subcommand, use `superfine -- 'race'`.

```sh
superfine race -r 24 --check 'printf hello' 'sh -c "printf hello"'
superfine race --min-runs 12 --max-runs 96 --precision 5 --budget-ms 5000 'git status --short'
```

- **Order.** In a two-command race, consecutive rounds use AB, BA, AB, BA. With more commands, each pair reverses, then rotates the starting position. Reports keep the input order. A nonzero exit aborts the comparison.
- **Preflight.** `--check` compares up to 8 MiB of stdout byte for byte in separate unmeasured executions. It does not check stderr, artifacts or side effects. An empty output match does not establish semantic equivalence. Benchmarks repeat commands: use safe, idempotent workloads.
- **First run.** One excluded warmup per command is the default. `first_warmup_ms` is the first such invocation, not a claim that the OS cache was cold. Set `-w 0` to skip warmup. Any preflight runs first.
- **Stopping.** `-r N` fixes the sample count (1–1,000). Otherwise, planned checks double from the minimum through the maximum: by default 12, 24, 48, 96. A precision stop requires both median interval endpoints to lie within the requested relative distance of the median for **every** command. This is not a precision guarantee on their difference. The time budget applies after the minimum, between full rounds. It doesn't kill commands. An unscheduled budget stop suppresses intervals and verdicts.
- **Spread.** `MAD` (`data.commands[].mad_ms`) is the median absolute distance from the wall-time median, in milliseconds, without rescaling. A small MAD means typical runs cluster together; check p95 and p99 for occasional stalls. It is not a confidence interval.
- **Tails.** Median is the midpoint of the two center observations for even samples. p90, p95 and p99 use nearest rank. Below 100 observations the report sets `sparse_tail`; even 100 is a thin basis for p99. Keep outliers visible.

### What the interval means

For sorted samples x₁…xₙ, use the largest k with P[Binomial(n, ½) < k] ≤ α/2. The interval is [xₖ, xₙ₊₁₋ₖ]. No qualifying k means no interval. In a race of C commands and L planned looks, α = 0.05 / ((2C − 1) × L). This allocates a 5% family error budget across individual medians, comparisons and planned looks by a union bound. Serial correlation, drift, shared caches and changing inputs can invalidate independent-sample assumptions. Use fixed samples for confirmatory work.

For each alternative B, pair each round with baseline A. Report the median of 100 × (B/A − 1) and its interval; negative is faster. A zero baseline makes a relative comparison unavailable. The entire interval must clear `--noise-pct` (default 1) to call a change. An interval wholly inside that band means `within_noise`; overlap means `inconclusive`. A point estimate alone never produces a win.

The methods differ from [Criterion's bootstrap analysis](https://bheisler.github.io/criterion.rs/book/analysis.html) and [Google Benchmark's random interleaving](https://google.github.io/benchmark/random_interleaving.html). Superfine uses order statistics and deterministic balanced pairs.

### Compare revisions

Run the first command on each revision, changing the filename for the second run. Keep the executable path, machine, inputs, environment, warmup and command order identical. `--git` records HEAD, not uncommitted changes. Outside a checkout, use `--label`.

```sh
superfine race --git -r 32 --save before.json 'git rev-list --count HEAD'
# After switching to the revision under test:
superfine race --git -r 32 --save after.json 'git rev-list --count HEAD'
superfine compare before.json after.json --noise-pct 3 --fail-on-regression
```

Separate files are **not** paired. The comparison recomputes median intervals from the raw observations, divides the opposing endpoints, and accounts for both files, all commands and planned looks. Platform family, architecture, command order and warmup must match. These checks cannot establish identical hardware or input. The optional gate exits nonzero on either slower **or inconclusive** results.

For a history, pass up to 64 candidate reports in chronological order. Each is compared with the same baseline, never with its predecessor. Use a fixed workload and a distinct `--label` or `--git` for each run.

```sh
superfine compare base.json v1.json v2.json v3.json --fail-on-regression
```

`First regression: #2` identifies the second candidate (`v2.json`), not necessarily the commit that caused the slowdown. `--fail-on-regression` checks the **entire** history, even if a later build recovered. The baseline uses 2.5% error probability once. The candidates share the remaining 2.5% equally, so a history can be inconclusive where an isolated pair is decisive.

With multiple candidates, JSON `data.revisions` lists labels in argument order (null if absent). `commands[].history` follows that order. `first_regression` is the first 1-based candidate number with a supported slowdown, per command and overall, or null. `blocked` includes uncertain results as well. Two-file comparisons retain their original JSON format.

## Group inputs without a shell

A command that accepts many items in one call can avoid repeated startup. For **read-only, repeatable** jobs, validate the result first:

```sh
git rev-list --max-count=12 HEAD > commits.txt
superfine batch --verify --input commits.txt 'git show --no-patch --format=%H --no-walk=unsorted'
printf 'src/main.rs\nsrc/cli.rs\n' | superfine batch --verify --input - 'rg --no-config -j 1 -H -c ^ --'
printf 'docs/examples/rankings.jsonl\n' | superfine batch --input - 'jq -r .config'
```

- The quoted command is a fixed argument prefix. Each nonempty UTF-8 input line becomes **one** argument, including any spaces. Use `-0` for NUL separators. Inputs are limited to 8 MiB. Prefixes and argument groups must fit 64 KiB on Unix, 12 KiB on Windows. The OS may impose a tighter limit. `--size` caps items per process (default 128, range 1–4,096).
- Empty input launches nothing. A leading dash is rejected unless the prefix ends with `--` and your program supports that terminator. Use only inputs you trust: individual programs can interpret file names as special directives.
- `--verify` runs each item separately and again as a group. It withholds stdout unless the bytes match across all groups (8 MiB maximum). It does not check stderr or side effects. Without verification the child writes directly to stdout; a later failure can leave partial output.
- Not every workload benefits. Programs may add headers, reorder output or combine records when passed several files. Compare sizes on a representative sample and keep a regression check. See the [reproducible measurements](benchmarks/README.md).

## Resources

Race samples include wall and CPU milliseconds, peak resident bytes where supported, and Unix input/output block counts from process accounting (not bytes or physical SSD writes). `--energy-uj PATH` reads a cumulative microjoule counter before and after each run. Its scope is the device or domain behind that file. Unavailable measurements are null; a counter reset or wrap also gives null. This does not isolate a process's energy use.

The `signal` field is a triage hint. CPU/wall ≥ 0.85 gives `high_cpu_share`. Otherwise any block I/O gives `block_io_observed`, CPU/wall below 0.30 gives `mostly_waiting`, and the remainder is `mixed`. These signals are not diagnoses of causation. See [CPU and RSS caveats](reference/commands.md#choosing-metrics-and-units).

## Sessions and HTTP

```sh
printf 'alpha\nbeta\ngamma\n' > requests.txt
superfine session --input requests.txt --expect requests.txt 'cat'
superfine http --jobs 2 -r 6 --timeout-ms 3000 http://127.0.0.1:8080/health
superfine http -r 12 --warmup 1 --compressed https://a.example/ https://b.example/
```

A session starts one worker, writes one line, waits for one flushed line, then repeats. Input and expected output are UTF-8, up to 1,000 lines (<1 MiB per line, 8 MiB per file). Close stdout and exit on EOF. `--expect` enforces exact replies apart from line endings. Missing, extra or late replies fail. `session_ms` includes process startup and shutdown. `first_ms` starts with the first write. `warm_ms` excludes the first response. For custom instrumentation, see [latency inside a session](reference/sessions.md).

Use HTTP only on endpoints you own or are authorized to measure. Each GET launches a fresh `curl` from PATH, without config files, URL expansion or redirects. Only 2xx responses count as successes. `--jobs` accepts 1–8 for a single URL. Response latency and time to first byte come from curl; successful requests per second include process overhead. Downloaded bytes are response body bytes, not total traffic. Proxy environment variables still apply. The report excludes the URL. Any failed request produces a report and a nonzero exit.

Pass two to eight URLs to compare them in balanced rounds (A B, B A, rotating for larger sets). Each endpoint gets median, p95 and TTFB distributions plus a paired change against the first endpoint, with a family-wise median interval and a `--noise-pct` verdict. `--jobs` must be 1 in comparison mode. `--warmup N` runs N excluded requests per endpoint before measurement and records `first_warmup_ms`. `--compressed` passes `--compressed` to curl so gzip or brotli responses are negotiated and decoded like a browser; reported bytes are then the transferred compressed body, not the decoded size.

## Phases of a process

```sh
superfine phases -r 10 --tree 'git status --short'
superfine phases -r 10 --mark ready=listening --until ready 'node server.js'
superfine phases -r 10 --mark-file built=dist/app.js --prepare 'rm -f dist/app.js' 'node build.js'
```

- **Points.** `spawned` is when the operating system has created the process, `first_output` the first byte on stdout or stderr, `exit` its end. `--mark NAME=TEXT` adds the first occurrence of a literal text, `--mark-file NAME=PATH` the first change of a file. `--agent claude|codex` adds marks for the JSON events of these agents. A mark you declare must appear in every run; agent marks are optional.
- **Computing or waiting.** `CPU ms` is the CPU time of the process, its living descendants and reaped children up to that point. A step with CPU/wall ≥ 0.70 is `computing`, below 0.30 `waiting`. Faster code shortens computing. Waiting needs another cure: fewer round trips, a warm connection, less to load. Values above 100% mean several cores. Linux counts CPU in ticks of about 10 ms.
- **Interactive programs.** `--tty` runs the command in a 120×40 pseudo terminal, answers basic terminal queries and adds `first_text`, the first visible character. `--until NAME` stops the command once that point is reached; `--idle-ms N` stops it after N ms of silence and adds `settled`. Stopping sends SIGTERM to the process group, then SIGKILL after two seconds.
- **Helpers.** `--tree` lists new descendants and replaced executables of round 1, for example `env → bash → node`. It samples every millisecond, so very short processes can be missed. Names only; arguments are never recorded.
- **Comparison.** Several commands run in balanced rounds. Each point is compared with the same point of command #1. An interval needs at least ten rounds with the default settings; with fewer the verdict stays `inconclusive`.

A program that buffers its output reaches a mark later than its own log suggests. Agent runs are real: they use your quota and execute tools. `--tty`, `--tree` and CPU times are not available on Windows.

## Search for faster options

```sh
superfine search --check --param 'j=1,2,4' --param 'mmap=,--no-mmap' 'rg --sort path -j {j} {mmap} fn src'
superfine search --goal ready --mark ready=listening --until ready --param 'opt=,--jitless' 'node {opt} server.js'
```

The first value of each `--param` is the baseline. An empty value drops the argument. Every measurement is paired with a baseline run of the same round.

- `--engine halving` (default) measures all combinations, up to 256, drops the slower half and doubles the rounds. The last survivor wins; a dropped candidate never returns. `--engine rustuna` proposes `--trials` candidates and suits larger spaces. It can miss the best combination. `--engine optuna` is kept as a compatibility alias and uses the same Rustuna backend.
- `--check` rejects candidates whose stdout differs from the baseline. A candidate that fails is rejected too.
- The winner runs `--confirm` fresh rounds against the baseline. Only `faster` counts. Otherwise the exit status is nonzero and the baseline stays.
- By default, confirmation has an early look at half the rounds. The final interval is the one at α = 0.05; because the sample count is discrete it spends less than 5%, and the early look gets exactly the unused rest (union bound, 5% in total). A result that is already `faster` or `slower` at the early look ends the confirmation there, at half the cost. Otherwise all rounds run and the final interval is the same as without an early look. Where the unused rest is too small for an interval at half the rounds (for example 6 to 10, 12 and 17 rounds), there is only the final look. The report lists `planned_looks`, `alpha_per_look`, `planned_rounds`, the `rounds` actually run and `stopped` (`early` or `planned`).
- `--sequential` instead checks after every fresh pair, up to `--confirm`. The two directions share one 5% error budget over **all** looks, not 5% per round. Each counts strict wins beyond `--noise-pct`; ties count for neither. A direction stops the run when its uniform-mixture e-value reaches 40 (eight unanimous wins suffice). Without a crossing the verdict is `inconclusive`. As with fixed runs, drift and dependence can invalidate the result.
- In this mode `confirmation.interval_method` is `confidence-sequence`. For n pairs, let k be the smallest win count reaching 40. The 95% median bounds in `change_pct.median_ci` are the kth largest and kth smallest paired changes, or `null` if no k qualifies. These bounds invert the same two tests and remain valid at early stops. `alpha_per_look` repeats the common level for compatibility; it is not additional spending.
- `--metric cpu` minimizes CPU time, which is steadier than wall time on a busy host.

### Many inputs, your own quality check

```sh
superfine supertune --input train.txt --holdout unseen.txt \
  --check-cmd 'grep -q Price' --min-pass-rate 0.9 \
  --param 't=chrome131,firefox135' 'bunst {input} --engine bunst --impersonate {t} --fail'
```

- `{input}` is replaced by each line of `--input`, without a shell. One measurement runs every line, so times add up and cost grows with the number of lines.
- `--check-cmd` reads stdout; exit 0 accepts it, and `SUPERFINE_INPUT` holds the line. It runs once per candidate and input, not on every timed run. Every timed run must still exit 0.
- `--holdout` lines must differ from `--input`. The winner has to pass the check on them, and the fresh confirmation rounds use them.
- `--build 'CMD {x}'` runs once per candidate, baseline included, and is not timed. Write each variant to its own output path, because candidates are measured in alternation.
- `--metric memory` minimizes peak RSS (the largest over all inputs); `--max-rss-mib` rejects candidates above a cap.

## Optional engines

```sh
superfine init --check
superfine init --dry-run opik
superfine init
superfine with gepa python optimize.py
```

`init` (alias `initialize`) needs [uv](https://docs.astral.sh/uv/) and downloads packages only when you call it. Each engine gets its own environment with a pinned version; all other packages are limited to versions published before a fixed date. Without names it installs Rustuna and GEPA. `optuna` is accepted as a compatibility alias for Rustuna in `init`, `with` and `search`; the Rustuna environment also provides a small `import optuna` facade for core study/trial APIs. Rustuna is experimental, so Optuna-only features such as visualization are absent and engine-specific failures are reported instead of being hidden. Opik needs about 600 MB. `SUPERFINE_ENGINES` changes the directory; delete an engine's folder to remove it.

`with` runs a command in that environment and switches off the telemetry of Opik and Hugging Face. It does not keep data local: GEPA, DSPy and Opik send prompts to the model provider you configure.

## Resumable sweeps

```sh
superfine sweep --to 20 --key demo-v1 --out trials.jsonl -r 2 'echo {n}'
superfine sweep --to 20 --key demo-v1 --out trials.jsonl -r 2 --resume 'echo {n}'
```

The integer range is inclusive. Superfine substitutes `{n}` in each argument as it goes. Only one variant's observations are retained. The first JSONL line is the plan; each succeeding line holds one completed variant. The writer takes an exclusive file lock and syncs each committed record. Resume streams and checks the prefix, rejects changed plans or keys, and recovers an interrupted last line. An interrupted variant may execute again. Use idempotent commands.

**The key is your assertion of input identity.** Include the program revision, dataset fingerprint, relevant environment and configuration. No automatic inspection can detect all input changes. Do not reuse the key for changed inputs. For large one-shot exports without per-record sync, use classic `--export-json-lines` instead. It truncates the file at startup; never point it at a sweep checkpoint.

## Reports and agents

`--json` writes one JSON document. `--save PATH` creates a new file without overwriting existing reports. Classic exports still use schema 2; the analysis commands use `{"schema":"superfine/3","kind":"…","version":"…","data":{…}}`. The [ranking guide](ranking.md) describes the separate observation format.

```sh
superfine race -r 16 --save report.json 'git --version'
superfine mcp report.json
```

The last command waits for an [MCP stdio client](https://modelcontextprotocol.io/specification/2025-11-25/basic/transports). Configure the executable as `superfine` and arguments as `["mcp","/absolute/path/report.json"]`. Initialize, send `notifications/initialized`, then list or call `superfine_report` with `{}`. The server loads one local report at startup. No tool can run commands, fetch URLs or open a client-supplied path. Race and comparison commands are numbered; raw command strings and samples are omitted. Treat configuration names as untrusted text. Only share reports you have reviewed. Never place secrets in command arguments, keys or labels.
