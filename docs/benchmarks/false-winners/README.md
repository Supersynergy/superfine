# How often does the wrong setup win?

Agents do not solve every task every time, and token use varies between runs. If you run eight setups once and take the lowest average, you will often switch for no reason. This simulation counts how often.

Each trial has eight setups and 40 tasks. A pretend agent replays random results, so nothing calls a model. We ran 200 trials per case and judged the same numbers in two ways:

- **Lowest average:** run every setup on every task, drop those that solve fewer tasks than the baseline, take the one with the fewest tokens.
- **`superfine tournament`:** default settings with `--objective tokens`.

| 200 trials each · Superfine 3.3.1 | Lowest average | Tournament |
| --- | ---: | ---: |
| All eight setups equal: switched for no reason | 142 | **0** |
| One setup needs 40% fewer tokens: found it | **105** | 50 |
| One setup needs 40% fewer tokens: picked a different one | 49 | **1** |
| Mean runs per trial | 320 | **77** and **86** |

**What you pay for this:** the tournament misses a real improvement more often. It tests about a quarter as much, and it keeps your setup when the evidence is thin. More tasks help. If you can afford the full grid, record every run and let [`agent-tune --baseline`](../../ranking.md#agent-configurations) judge it.

Zero in 200 does not mean never. The target for false switches is at most 5%; an observed 0 of 200 is compatible with a true rate of up to about 1.5%. The result also depends on the simulated noise: tokens vary by a factor of about 1.4 between runs of one task, and some tasks are solved only 40% of the time.

```sh
python3 docs/benchmarks/false-winners/run.py "$(command -v superfine)" 200
```

This takes about six minutes on an M-series Mac and starts no network connection. [Script](run.py) · [Result](report.json)
