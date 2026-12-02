#!/usr/bin/env python3
"""F-RPC-1: probe the JSON-RPC method surface of a running node without executing anything.

Usage: rpc_surface.py --port PORT [--namespaces eth,net,...] --out FILE.json
       rpc_surface.py --compare A.json B.json

Every non-subscription method of `inventory/rpc-methods.tsv` in the selected namespaces is
called with 25 `null` parameters. The Go server rejects the arity before running the method
("too many arguments, want at most N", -32602), so nothing changes state; a method that is not
registered answers -32601. The (code, message) pair per method is recorded. Two records are
compared with --compare; PASS iff identical.
"""
import argparse
import json
import os
import sys

sys.path.insert(0, os.path.join(os.path.dirname(os.path.abspath(__file__)), "lib"))
from common import RPC  # noqa: E402

INV = os.path.join(os.path.dirname(os.path.dirname(os.path.abspath(__file__))), "inventory", "rpc-methods.tsv")


def methods(namespaces):
    out = set()
    for line in open(INV):
        if line.startswith("#"):
            continue
        ns, m, kind, _ = line.rstrip("\n").split("\t")
        base = ns.split("(")[0]
        if kind == "subscription" or (namespaces and base not in namespaces):
            continue
        out.add(f"{base}_{m}")
    return sorted(out)


def main():
    ap = argparse.ArgumentParser()
    ap.add_argument("--port", type=int)
    ap.add_argument("--namespaces", default="")
    ap.add_argument("--out")
    ap.add_argument("--compare", nargs=2)
    a = ap.parse_args()
    if a.compare:
        A, B = (json.load(open(x)) for x in a.compare)
        diff = {m: (A[m], B.get(m)) for m in A if A[m] != B.get(m)}
        print(json.dumps({"methods": len(A), "differences": diff}, indent=1))
        sys.exit(0 if not diff and set(A) == set(B) else 1)
    rpc = RPC(a.port)
    ns = set(x for x in a.namespaces.split(",") if x)
    res = {}
    for m in methods(ns):
        r = rpc.call_raw(m, [None] * 25)
        e = r.get("error")
        res[m] = [e.get("code"), e.get("message")] if e else ["result", r.get("result")]
    with open(a.out, "w") as f:
        json.dump(res, f, indent=1, sort_keys=True)
    print(f"{len(res)} methods, not found: {sum(1 for v in res.values() if v[0] == -32601)}")


if __name__ == "__main__":
    main()
