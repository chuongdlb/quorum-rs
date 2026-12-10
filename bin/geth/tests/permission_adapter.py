"""acceptance/interop/adapters/go.py plus --permissioned for nodes with s.permissioned set."""
import os, sys
sys.path.insert(0, os.path.join(os.path.dirname(os.path.abspath(__file__)), "../../../acceptance/interop/adapters"))
from go import import_cmd, init_cmd, prepare, start_cmd as _start  # noqa


def start_cmd(n):
    a, env = _start(n)
    if getattr(n, "permissioned", False):
        a += ["--permissioned"]
    return a, env
