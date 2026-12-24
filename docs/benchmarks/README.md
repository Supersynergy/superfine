# Release measurements · 3.0.0

**21 December 2026 · macOS arm64 · one host.** We measured the whole workflow, including process startup. No benchmark here modifies Git, ripgrep or jq. The [method](../methods.md) explains how paired intervals and noise thresholds work.

## Twelve inputs

![Measured wall time per job for Git, ripgrep and jq](../assets/batching.svg)

Each job ran with one item per invocation, then up to twelve items per invocation. Both sides used the same `superfine batch` wrapper. We checked stdout byte for byte before timing, excluded one warmup, and alternated the order for 12 paired rounds. The workloads were local and read-only.

| Workload | 12 starts | 1 start | Median paired change | 95% interval |
| --- | ---: | ---: | ---: | ---: |
| Git 2.56.1 · print 12 commit IDs | 404.96 ms | 41.55 ms | −89.0% | −92.5% to −85.1% |
| ripgrep 16.0.0 · count lines in 12 Rust files | 168.38 ms | 26.74 ms | −84.6% | −90.7% to −76.3% |
| jq 1.8.2 · read commands from 12 reports | 138.67 ms | 16.92 ms | −88.2% | −91.6% to −80.5% |

The chart divides the two medians. The table instead pairs observations within each round before taking the median percentage. Intervals account for all reported median comparisons within each race, not across unrelated workloads. These runs favor startup-sensitive jobs. Grouping inputs can change ordering or semantics; verify your own data first.

[Samples and versions](data/workflows.json) · [Reproduction script](../../tools/benchmark.ts)

## Writing JSON snapshots

Baseline: Hyperfine 2.0.0 fork [0f7ed6b](https://github.com/Supersynergy/superfine/commit/0f7ed6b). Candidate: Superfine 3.0.0. Both used a regular `--export-json` file, not JSON Lines. The baseline serialized the completed prefix again for every variant. Superfine now formats one additional result and replaces the trailing delimiters. For 512 commands that reduces the number of serialized result entries from 131,328 to 512.

| Case · median of six trials per version | Before | After | Interpretation |
| --- | ---: | ---: | --- |
| 512 variants × 2 deterministic samples | 1,191 ms | 33 ms | Isolates exporter and scheduler work; no real commands. |
| 512 variants × 2 real `/usr/bin/true` launches | 6.88 s | 4.75 s | 31% less elapsed time on this host. |
| 128 Git revisions × 1 real lookup | 3.45 s | 3.71 s | **7.5% longer** in this run. No speedup for this workload. |

Six alternating pairs per case after a warmup. The figures include setup and final file output. The deterministic case checks every result against the baseline. For live commands, timings vary: the scripts check record counts, command order, sample counts, summaries and successful exits. The Rust suite also compares each intermediate snapshot byte for byte with a full serialization. These small samples are descriptive. No measurements were discarded.

[512-variant samples](data/snapshot.json) · [128-revision samples](data/workflows.json) · [Snapshot script](../../tools/snapshot.ts)

## Repeat on the same host

A second series used the same workloads and sample counts after a JSON library patch and CLI validation changes. Absolute times moved substantially. The direction of each comparison stayed the same.

| Workload | Before | After | Change |
| --- | ---: | ---: | ---: |
| Git, 12 starts → 1 | 478.64 ms | 43.53 ms | −90.5% paired |
| ripgrep, 12 starts → 1 | 260.69 ms | 31.90 ms | −87.8% paired |
| jq, 12 starts → 1 | 272.97 ms | 21.14 ms | −92.9% paired |
| 512 variants, deterministic | 1,123 ms | 29 ms | No child processes |
| 512 variants, real | 11.81 s | 7.51 s | −36.4% elapsed |
| 128 Git revisions | 4.85 s | 5.22 s | **+7.4% elapsed** |

The file export saves work as the number of records grows. It cannot remove the cost of spawning Git 128 times. The six-pair Git trials do not establish the cause of the slowdown. For a lookup that accepts many revisions in one call, use the batch example instead.

[Repeat: grouped jobs and Git export](data/repeat-workflows.json) · [Repeat: 512-variant exports](data/repeat-snapshot.json)

These are local measurements of two 3.0 development builds, not of the downloadable binaries. The first used `serde_json` 1.0.151 and the repeat used 1.0.157. The release also updates the locked `serde` and `rustix` patch versions. We did not pool the series.

## Reproduce

Run from the root of a full checkout on macOS or Linux. Use Bun and the CLI versions listed above. The scripts use temporary directories and no network services. They start thousands of short-lived local processes. Run one script at a time.

`BASELINE` defaults to `hyperfine` on PATH. If that is not the 2.0.0 build above, build the baseline in a separate directory first:

```sh
base=$(mktemp -d)
git archive 0f7ed6b | tar -x -C "$base"
cargo build --locked --release --manifest-path "$base/Cargo.toml" --target-dir "$base/target"
export BASELINE="$base/target/release/hyperfine"
```

Build the candidate and run both experiments. Set `SUPERFINE` if you use a custom target directory.

```sh
cargo build --locked --release
bun tools/benchmark.ts > workflows.json
bun tools/snapshot.ts > snapshot.json
```

The example below needs only the repository, Git and Superfine on PATH. It compares two batch sizes, not two versions of Git.

```sh
git rev-list --max-count=12 HEAD > commits.txt
superfine race -r 12 --check \
  "superfine batch --input commits.txt --size 1 'git show --no-patch --format=%H --no-walk=unsorted'" \
  "superfine batch --input commits.txt --size 12 'git show --no-patch --format=%H --no-walk=unsorted'"
```

## Tools in other languages

[Tool bench](tool-bench/README.md) runs a manifest of commands or endpoints through `race` and `http`, and checks each command's output before timing it.
