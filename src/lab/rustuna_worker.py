# Ask/tell bridge between superfine and Rustuna. One JSON object per line.
import json
import sys

import rustuna

spec = json.loads(sys.stdin.readline())
sampler_name = spec.get("sampler", "tpe")
seed = spec["seed"]
if sampler_name == "cmaes":
    sampler = rustuna.samplers.CmaEsSampler(seed=seed)
elif sampler_name == "random":
    sampler = rustuna.samplers.RandomSampler(seed=seed)
else:
    sampler = rustuna.samplers.TPESampler(seed=seed, multivariate=True)

storage = None
storage_path = spec.get("storage")
if storage_path:
    storage = rustuna.storages.SQLite3Storage(storage_path)

study = rustuna.create_study(
    study_name=spec.get("study_name"),
    storage=storage,
    direction="minimize",
    sampler=sampler,
    load_if_exists=bool(storage),
)
distributions = {}
for item in spec["params"]:
    name, count, kind = item[0], item[1], item[2]
    if kind in ("int", "ordinal"):
        distributions[name] = rustuna.distributions.IntDistribution(0, count - 1)
    else:
        distributions[name] = rustuna.distributions.CategoricalDistribution(
            list(range(count))
        )


def _add_replayed(choice, value):
    params = {item[0]: chosen for item, chosen in zip(spec["params"], choice)}
    if value is None:
        rt = rustuna.create_trial(
            params=params,
            distributions=distributions,
            state=rustuna.trial.TrialState.FAIL,
        )
    else:
        rt = rustuna.create_trial(
            params=params,
            distributions=distributions,
            value=value,
        )
    study.add_trial(rt)


trial = None
for line in sys.stdin:
    message = json.loads(line)
    reply = {}
    op = message["op"]
    if op == "ask":
        trial = study.ask()
        # Preserve ordinality for numeric parameters; categorical stays unordered.
        reply = {}
        for item in spec["params"]:
            name, count, kind = item[0], item[1], item[2]
            if kind in ("int", "ordinal"):
                reply[name] = trial.suggest_int(name, 0, count - 1)
            else:
                reply[name] = trial.suggest_categorical(name, list(range(count)))
    elif op == "tell":
        if message["value"] is None:
            study.tell(trial.number, state=rustuna.trial.TrialState.FAIL)
        else:
            study.tell(trial.number, message["value"])
    elif op == "replay":
        # Replay completed observations directly without re-running or calling ask().
        _add_replayed(message["choice"], message["value"])
    elif op == "replay_batch":
        for entry in message["items"]:
            _add_replayed(entry["choice"], entry["value"])
    elif op == "importance":
        try:
            reply = {"values": rustuna.importance.get_param_importances(study)}
        except Exception as exc:
            reply = {"values": {}, "error": f"{type(exc).__name__}: {exc}"}
    print(json.dumps(reply), flush=True)
