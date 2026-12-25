# Examples

Seven things to try. None of them needs a model, an account or an API key. Run them from the repository root:

```sh
git clone https://github.com/Supersynergy/superfine && cd superfine
```

The outputs are recorded with Superfine 3.3.1 on an Apple Silicon Mac. Your times will differ.

## 1. Find the better agent setup

Five setups of a pretend agent, 24 tasks. The setups that fail or cost most leave early; the last one has to beat `careful`, the setup in use today.

```sh
superfine tournament docs/examples/tournament/plan.json -o runs.jsonl --objective tokens
```

![Animated tournament: two setups drop out after two tasks, one after four, lean beats careful on 16 new tasks](../assets/tournament.gif)

```text
Final
lean vs baseline careful  ·  16 holdout tasks  ·  5.00% error budget
  pass_rate 1.000 -> 1.000  ·  0 tasks better, 0 worse  ·  p=1.000  ·  tied
  tokens    -54.7%  ·  CI -55.4..-54.3%  ·  lower
verdict: improved
new champion: lean
```

Press Ctrl-C and start it again: finished runs are reused. For a real agent, start from [claude.plan.json](tournament/claude.plan.json) and add your own task folders and checks.

## 2. Let it learn

After each generation a script proposes new setups. It sees training failures, never the holdout. The champion is stored and defends its place next time.

```sh
superfine tournament docs/examples/autolearn/plan.json -o learn.jsonl \
  --objective tokens --generations 2 --learn champion.json
```

```text
Generation 1   careful stays: no challenger beat it in training. Holdout untouched.
Generation 2   lean vs baseline careful  ·  tokens -54.7%  ·  verdict: improved
new champion: lean
64 runs
```

That output is shortened. Replace [propose.sh](autolearn/propose.sh) with a call to your model or to GEPA. [How the loop works →](../ranking.md#a-loop-that-learns)

## 3. Judge results you already have

Did promptfoo or Inspect already run your evaluation? Import the export and ask whether the cheaper model is good enough. The file here is synthetic.

```sh
superfine import docs/examples/import/promptfoo.json \
  | superfine agent-tune - --baseline big-model --objective cost
```

```text
  pass   quality    p50_ms    tokens    cost_usd  tools  pareto  score    config
 12/12    1.000    9797.0     65610      0.6561      0      no   0.055  big-model
 12/12    1.000    4142.5     24047      0.0721      0     yes   0.006  small-model
  7/12    0.583    1678.5      8908      0.0089      0      no       -  tiny-model

small-model vs baseline big-model  ·  12 holdout tasks  ·  5.00% error budget
  cost      -89.2%  ·  CI -89.8..-88.1%  ·  lower
verdict: improved
```

`tiny-model` is cheapest and still loses: it fails five of twelve tasks.

## 4. Find faster options

```sh
superfine search --param 'level=9,6,1' 'git archive --format=tar.gz -{level} HEAD src docs/methods.md'
```

```text
winner: level=1
confirmed on 10 of 20 fresh rounds (clear at the early look): 63.1 → 18.6 ms  ·  -70.5%  ·  95% family CI -75.6..-69.6%  ·  faster
```

The gain is measured again in fresh rounds. A clear result ends after half of them. Level 1 writes a larger archive, and `search` only looks at time, so check the size if it matters. Add `--check` when every option must print the same output.

## 5. Compare two commands

```sh
superfine race -r 24 --check 'printf hello' 'sh -c "printf hello"'
```

```text
    1.928     2.519     2.706     2.758   printf hello  [ms]
    3.461     3.831     3.964     4.504   sh -c "printf hello"  [ms]
          +78.91% vs #1  ·  95% family CI +52.10..+100.71%  ·  slower
```

## 6. Stop a slow build in CI

Save a report before and after a change and compare them. The exit status is 1 if the command got slower, or if the noise is too large to tell.

```sh
printf '#!/bin/sh\nsleep 0.02\n' > build.sh
superfine race -r 12 --save before.json 'sh build.sh'
printf '#!/bin/sh\nsleep 0.04\n' > build.sh
superfine race -r 12 --save after.json 'sh build.sh'
superfine compare before.json after.json --fail-on-regression
```

```text
+61.67%  slower   sh build.sh

Error: regression or inconclusive evidence
```

Measure both on the same quiet machine. On our first try another job was running, and the answer was `inconclusive`.

## 7. See where the time goes

```sh
superfine phases -r 5 --tree 'git status --short'
```

```text
    at ms       p95   step ms    CPU ms  busy   phase
      0.8       0.9       0.8       0.0    –   spawned
     13.7      14.2      13.0      10.8  83%   exit
          longest step: until exit (94% of the run, computing)
```

`busy` separates computing from waiting. For an agent, add `--agent claude` or `--agent codex` to see the first tool call and the first text. [Phases →](../methods.md#phases-of-a-process)
