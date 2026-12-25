"""Small Optuna-compatible facade backed by Rustuna.

It covers the core create_study/optimize/ask/tell API used by Superfine's
compatibility path. Optuna-only modules such as visualization are deliberately
not provided; Rustuna is experimental and not a complete Optuna replacement.
"""

import sys as _sys
import types as _types

import rustuna as _rustuna
from rustuna import distributions, exceptions, storages, trial, trial_queue
from rustuna import Trial, TrialPruned, create_trial


def _unwrap_study(value):
    return getattr(value, "_rustuna_study", value)


class Study:
    """Thin study proxy that accepts Optuna's tell(trial, ...) form."""

    def __init__(self, rustuna_study):
        self._rustuna_study = rustuna_study

    def __getattr__(self, name):
        return getattr(self._rustuna_study, name)

    def ask(self):
        return self._rustuna_study.ask()

    def tell(self, trial_or_number, values=None, state=None):
        number = getattr(trial_or_number, "number", trial_or_number)
        return self._rustuna_study.tell(number, values, state)

    @property
    def best_value(self):
        return self._rustuna_study.best_trial.value

    @property
    def best_params(self):
        return self._rustuna_study.best_trial.params

    def optimize(
        self,
        objective,
        n_trials,
        catch=None,
        *,
        callbacks=None,
        gc_after_trial=False,
        n_jobs=1,
        show_progress_bar=False,
        timeout=None,
    ):
        unsupported = []
        if callbacks:
            unsupported.append("callbacks")
        if gc_after_trial:
            unsupported.append("gc_after_trial")
        if n_jobs != 1:
            unsupported.append("n_jobs")
        if show_progress_bar:
            unsupported.append("show_progress_bar")
        if timeout is not None:
            unsupported.append("timeout")
        if unsupported:
            raise TypeError(
                "Rustuna does not support Optuna optimize option(s): "
                + ", ".join(unsupported)
            )
        return self._rustuna_study.optimize(objective, n_trials, catch)


def create_study(*args, **kwargs):
    return Study(_rustuna.create_study(*args, **kwargs))


def load_study(*args, **kwargs):
    return Study(_rustuna.load_study(*args, **kwargs))


def copy_study(*args, **kwargs):
    return Study(_rustuna.copy_study(*args, **kwargs))


samplers = _rustuna.samplers

importance = _types.ModuleType("optuna.importance")
for _name in dir(_rustuna.importance):
    if not _name.startswith("_"):
        setattr(importance, _name, getattr(_rustuna.importance, _name))


def _get_param_importances(study, *args, **kwargs):
    return _rustuna.importance.get_param_importances(
        _unwrap_study(study), *args, **kwargs
    )


importance.get_param_importances = _get_param_importances

study = _types.ModuleType("optuna.study")
study.Study = Study
study.create_study = create_study
study.load_study = load_study
study.copy_study = copy_study

logging = _types.ModuleType("optuna.logging")
logging.DEBUG = 10
logging.INFO = 20
logging.WARNING = 30
logging.ERROR = 40
logging.CRITICAL = 50
logging.set_verbosity = lambda level: None

for _name, _module in {
    "distributions": distributions,
    "exceptions": exceptions,
    "importance": importance,
    "logging": logging,
    "samplers": samplers,
    "storages": storages,
    "study": study,
    "trial": trial,
    "trial_queue": trial_queue,
}.items():
    _sys.modules[f"{__name__}.{_name}"] = _module

def __getattr__(name):
    if name == "__version__":
        from importlib.metadata import PackageNotFoundError, version

        try:
            value = version("rustuna")
        except PackageNotFoundError:
            value = "unknown"
        globals()["__version__"] = value
        return value
    raise AttributeError(f"module {__name__!r} has no attribute {name!r}")


__all__ = [
    "Trial",
    "TrialPruned",
    "Study",
    "copy_study",
    "create_study",
    "create_trial",
    "distributions",
    "exceptions",
    "importance",
    "load_study",
    "logging",
    "samplers",
    "storages",
    "study",
    "trial",
    "trial_queue",
]
