# Ask/tell bridge between superfine and Rustuna. One JSON object per line.
import json
import sys

import rustuna

spec = json.loads(sys.stdin.readline())
study = rustuna.create_study(
    direction="minimize",
    sampler=rustuna.samplers.TPESampler(seed=spec["seed"], multivariate=True),
)
trial = None
for line in sys.stdin:
    message = json.loads(line)
    reply = {}
    if message["op"] == "ask":
        trial = study.ask()
        # Indices, so that Rustuna never interprets a value.
        reply = {
            name: trial.suggest_categorical(name, list(range(count)))
            for name, count in spec["params"]
        }
    elif message["op"] == "tell":
        if message["value"] is None:
            study.tell(trial.number, state=rustuna.trial.TrialState.FAIL)
        else:
            study.tell(trial.number, message["value"])
    elif message["op"] == "importance":
        try:
            reply = rustuna.importance.get_param_importances(study)
        except Exception:
            reply = {}
    print(json.dumps(reply), flush=True)
