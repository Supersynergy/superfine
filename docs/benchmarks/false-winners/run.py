"""How often does a tournament crown a setup that is not better, and how often does it find one that is?

Every simulated tournament has eight setups and 40 tasks. Tasks differ in difficulty and
tokens vary by run. `superfine tournament` only sees a pretend agent that replays the numbers.
The leaderboard rule gets the same table, runs everything and takes the lowest average.

    python3 docs/benchmarks/false-winners/run.py $(command -v superfine) 200
"""

import json
import math
import random
import subprocess
import sys
import tempfile
from concurrent.futures import ThreadPoolExecutor
from pathlib import Path

SETUPS, TASKS = 8, 40
AGENT = """. "$1/rec/$2-$3"
[ "$P" = 1 ] && : > solved
echo "{\\"superfine\\":{\\"total_tokens\\":$T}}"
"""


def table(seed, saving):
    """Setup 0 is the baseline. Setup 1 uses `saving` fewer tokens; all solve equally often."""
    rnd = random.Random(seed)
    rows = {}
    for task in range(TASKS):
        chance = rnd.choice([1, 1, 0.9, 0.7, 0.4])
        difficulty = rnd.gauss(0, 0.6)
        for setup in range(SETUPS):
            tokens = 20000 * math.exp(difficulty + rnd.gauss(0, 0.35))
            tokens *= 1 - saving if setup == 1 else 1
            rows[setup, task] = rnd.random() < chance, int(tokens)
    return rows


def leaderboard(rows):
    solved = [sum(rows[s, t][0] for t in range(TASKS)) for s in range(SETUPS)]
    tokens = [sum(rows[s, t][1] for t in range(TASKS)) for s in range(SETUPS)]
    return min((s for s in range(SETUPS) if solved[s] >= solved[0]), key=lambda s: tokens[s])


def tournament(binary, rows, seed):
    with tempfile.TemporaryDirectory() as name:
        root = Path(name)
        (root / "rec").mkdir()
        for (setup, task), (solved, tokens) in rows.items():
            (root / "rec" / f"{setup}-s{seed}t{task}").write_text(f"P={int(solved)}\nT={tokens}\n")
        (root / "agent.sh").write_text(AGENT)
        plan = {
            "baseline": "s0",
            "configs": [
                {"name": f"s{s}", "argv": ["sh", "{plan}/agent.sh", "{plan}", str(s), "{task}"]}
                for s in range(SETUPS)
            ],
            "tasks": [{"id": f"s{seed}t{t}", "check": ["test", "-f", "solved"]} for t in range(TASKS)],
        }
        (root / "plan.json").write_text(json.dumps(plan))
        done = subprocess.run(
            [binary, "tournament", root / "plan.json", "-o", root / "runs.jsonl", "--objective", "tokens", "--json"],
            capture_output=True,
            text=True,
        )
        if not done.stdout:
            raise SystemExit(done.stderr)
        report = json.loads(done.stdout)["data"]
        return int(report["champion"][1:]), report["runs"]["executed"]


def main():
    binary, trials = sys.argv[1], int(sys.argv[2])
    result = {"trials": trials, "setups": SETUPS, "tasks": TASKS, "full_grid": SETUPS * TASKS}
    result["version"] = subprocess.run([binary, "--version"], capture_output=True, text=True).stdout.strip()
    for name, saving, base in [("all_equal", 0.0, 10**6), ("one_saves_40_pct", 0.4, 2 * 10**6)]:
        def trial(i, saving=saving, base=base):
            rows = table(base + i, saving)
            return leaderboard(rows), *tournament(binary, rows, i)

        with ThreadPoolExecutor(8) as pool:
            runs = list(pool.map(trial, range(trials)))
        good = {1} if saving else set()
        result[name] = {
            who: {
                "wrong_switch": sum(r[i] != 0 and r[i] not in good for r in runs),
                "right_switch": sum(r[i] in good for r in runs),
            }
            for i, who in enumerate(["leaderboard", "tournament"])
        }
        result[name]["tournament"]["mean_runs"] = round(sum(r[2] for r in runs) / trials, 1)
    print(json.dumps(result, indent=2))


if __name__ == "__main__":
    main()
