"""Adapter for the empty-block differentials: the interop Go adapter's command line plus the extra
flags a scenario puts on `n.extra_args` (for example `--istanbul.blockperiod 5`)."""
import os
import sys

INTEROP = os.path.abspath(os.path.join(os.path.dirname(os.path.abspath(__file__)), "..", "..", "..", "..", "acceptance", "interop", "adapters"))
sys.path.insert(0, INTEROP)
from go import import_cmd, init_cmd, prepare  # noqa: E402,F401
from go import start_cmd as _go_start  # noqa: E402


def start_cmd(n):
    argv, env = _go_start(n)
    env = dict(env or {})
    env.update(getattr(n, "extra_env", {}))
    return argv + list(getattr(n, "extra_args", [])), env
