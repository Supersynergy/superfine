# Tool bench

`tools/tool-bench.ts` runs a JSON manifest of benchmark groups through Superfine. A `race` group compares commands in any language, an `http` group compares two to eight endpoints. Each command must first exit successfully and print the expected text. This check is not timed, and a tool that fails it stops the run.

## Run it

From the repository root, with [Bun](https://bun.sh) installed:

```sh
cargo build --locked --release

# in a second shell
python3 -m http.server 8800 --bind 127.0.0.1 --directory docs/benchmarks/tool-bench/fixture

bun tools/tool-bench.ts
```

The runner uses `target/release/superfine` if present, otherwise `superfine` from PATH. Set `SUPERFINE` to pick another binary. It writes `report.json` next to the manifest and prints Markdown tables.

Your own suite: `bun tools/tool-bench.ts --manifest path/to/manifest.json`. A manifest runs shell commands, so only run one you trust. Use `http` groups only on endpoints you own or are authorized to measure.

## Example results

24 December 2026, one Apple Silicon Mac (macOS 15.8.2) with normal background load. Node 26.15.1, Python 3.15.0, system curl 8.7.1. Each command fetches the same small page from this host.

| Command | Median | p95 | Peak RSS | Against curl |
| --- | ---: | ---: | ---: | --- |
| `curl -s` | 17.5 ms | 20.4 ms | 6.1 MiB | reference |
| Node `fetch` | 119.9 ms | 210.2 ms | 54.5 MiB | slower |
| Python `urllib` | 345.9 ms | 515.9 ms | 30.4 MiB | slower |

Times include process startup. They say nothing about the throughput of these HTTP clients inside a running program.

The `http` group requests `/` and `/index.html`, which serve the same file: 0.71 ms against 0.69 ms, verdict `inconclusive`.

[Manifest](manifest.json) · [Raw report](report.json) · [Fixture](fixture/index.html)
