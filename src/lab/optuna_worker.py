# Ask/tell bridge between superfine and Optuna. One JSON object per line.
import json
import sys

import optuna

optuna.logging.set_verbosity(optuna.logging.ERROR)
spec = json.loads(sys.stdin.readline())
study = optuna.create_study(
    direction="minimize",
    sampler=optuna.samplers.TPESampler(seed=spec["seed"], multivariate=True),
)
trial = None
for line in sys.stdin:
    message = json.loads(line)
    reply = {}
    if message["op"] == "ask":
        trial = study.ask()
        # Indices, so that Optuna never interprets a value.
        reply = {
            name: trial.suggest_categorical(name, list(range(count)))
            for name, count in spec["params"]
        }
    elif message["op"] == "tell":
        if message["value"] is None:
            study.tell(trial, state=optuna.trial.TrialState.FAIL)
        else:
            study.tell(trial, message["value"])
    elif message["op"] == "importance":
        try:
            reply = optuna.importance.get_param_importances(study)
        except Exception:
            reply = {}
    print(json.dumps(reply), flush=True)
