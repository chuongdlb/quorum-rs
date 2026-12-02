#!/usr/bin/env python3
"""Replays acceptance/compat's RPC script against the Rust geth on a copy of a Go datadir and
compares every answer with acceptance/compat/expected/<id>.json (phases B and B' of check.py:
a static start, then a start with geth/triecache removed), then stops the node with SIGINT and
checks the exit code, that LOCK is released and that the database version key is unchanged
(the Go geth reads it with `db get`).

usage: compat_replay.py --id D2-qbft-full-snap --candidate DIR_WITH_geth [--oracle GOBIN]
Prints one JSON line {"id", "phases": {...}, "pass": bool, "diffs": [...]}; exit 0 iff pass.
Fails (exit 2) when the archive, the oracle binary or the expected file is missing.
"""
import argparse, json, os, shutil, sys, time

HERE = os.path.dirname(os.path.abspath(__file__))
COMPAT = os.path.join(os.path.dirname(os.path.dirname(os.path.dirname(HERE))), "quorum-rs", "acceptance", "compat")
COMPAT = os.path.normpath(os.path.join(HERE, "..", "..", "..", "acceptance", "compat"))
sys.path.insert(0, COMPAT)
import check  # noqa: E402
from lib import ARCHIVES, GO, PTM, GethProc, extract, run, sha256_file  # noqa: E402

# methods that belong to other crates of the port and are reported, not counted:
# debug_traceTransaction (tracers: evm agent), admin_nodeInfo "protocols" (the eth/snap/istanbul
# protocol handlers: networking agent)
OTHER_OWNERS = ()


def fail(msg):
    print(json.dumps({"error": msg}))
    sys.exit(2)


def normalize(req, ans):
    """admin_nodeInfo protocols are registered by the protocol handlers of the network layer."""
    if req[0] == "admin_nodeInfo" and isinstance(ans, dict) and "result" in ans:
        r = dict(ans["result"])
        r.pop("protocols", None)
        return {"result": r}
    return ans


def main():
    ap = argparse.ArgumentParser()
    ap.add_argument("--id", required=True)
    ap.add_argument("--candidate", required=True)
    ap.add_argument("--oracle", default=GO)
    ap.add_argument("--keep", action="store_true")
    a = ap.parse_args()
    spec = json.load(open(os.path.join(COMPAT, "specs", a.id + ".json")))
    arch = os.path.join(ARCHIVES, a.id + ".tar.gz")
    if not os.path.exists(arch):
        fail(f"archive missing: {arch}")
    ogeth = os.path.join(a.oracle, "geth")
    if not os.path.exists(ogeth):
        fail(f"oracle geth missing: {ogeth}")
    expf = os.path.join(COMPAT, "expected", a.id + ".json")
    if not os.path.exists(expf):
        fail(f"expected answers missing: {expf}")
    want = {l.split()[1]: l.split()[0] for l in open(os.path.join(COMPAT, "ARCHIVES.sha256")) if l.strip() and not l.startswith("#")}
    if sha256_file(arch) != want.get(a.id + ".tar.gz"):
        fail("archive sha256 differs from compat/ARCHIVES.sha256")
    exp = json.load(open(expf))["answers"]
    work = os.path.join(ARCHIVES, "check", "rust-" + a.id + "-" + str(int(time.time())))
    os.makedirs(work)
    res = {"id": a.id, "phases": {}, "pass": True, "diffs": []}

    def dbversion(data):
        rc, out = run([ogeth, "--datadir", data, "--ipcdisable", "db", "get", check.DBVERSION_KEY], spec)
        return [l for l in out.splitlines() if l.startswith("key ")]

    for phase, drop_triecache in (("B", False), ("B'", True)):
        root = extract(arch, os.path.join(work, phase.replace("'", "p")))
        data = os.path.join(root, "data")
        if drop_triecache:
            shutil.rmtree(os.path.join(data, "geth", "triecache"), ignore_errors=True)
        v0 = dbversion(data)
        ptm = None
        if spec.get("ptm"):
            ptm = PTM(os.path.join(root, "ptm.json"), os.path.join(work, f"ptm-{phase}.log"), mps=spec.get("mps", False))
        info = {}
        try:
            n = GethProc(os.path.join(a.candidate, "geth"), spec, data, os.path.join(work, "run" + phase.replace("'", "p")), "static", ptm=ptm, name="rust")
            if not n.ready(300):
                n.stop(kill=True)
                fail(f"node did not become ready, log {n.log}")
            try:
                H, out = check.rpc_script(n.http, spec)
            finally:
                rc = n.stop()
            info["stop_exit"] = rc
            # rule 10, the other direction: the Go geth opens the datadir the Rust node has just
            # run on and stopped, and answers exactly what it answered on the pristine archive
            # (no normalisation, no exemption)
            g = GethProc(ogeth, spec, data, os.path.join(work, "go" + phase.replace("'", "p")), "static", ptm=ptm, name="go-after-rust")
            if not g.ready(300):
                g.stop(kill=True)
                fail(f"Go oracle did not become ready on the datadir the Rust node ran on, log {g.log}")
            try:
                _, gout = check.rpc_script(g.http, spec)
            finally:
                grc = g.stop()
            gdiffs = [{"i": i, "request": x[0][:2], "expected": x[1], "got": y[1]} for i, (x, y) in enumerate(zip(exp, gout)) if x[0] != y[0] or x[1] != y[1]]
            if len(gout) != len(exp):
                gdiffs.append({"length": [len(exp), len(gout)]})
            info["go_after_rust_stop_exit"] = grc
            info["go_after_rust_diffs"] = len(gdiffs)
            res["diffs"] += [json.dumps(d)[:600] for d in gdiffs[:5]]
        finally:
            if ptm:
                ptm.stop()
        info["head"] = H
        info["answers"] = len(out)
        diffs = []
        if len(out) != len(exp):
            diffs.append({"length": [len(exp), len(out)]})
        for i, (x, y) in enumerate(zip(exp, out)):
            if x[0] != y[0]:
                diffs.append({"i": i, "request": x[0], "expected_request": y[0]})
                continue
            if normalize(x[0], x[1]) != normalize(y[0], y[1]):
                diffs.append({"i": i, "request": x[0][:2], "expected": x[1], "got": y[1]})
        other = [d for d in diffs if d.get("request") and d["request"][0] in OTHER_OWNERS]
        core = [d for d in diffs if d not in other]
        info["normalised_admin_nodeInfo_protocols"] = sum(1 for x in out if x[0][0] == "admin_nodeInfo")
        info["diffs_other_owner"] = len(other)
        info["diffs"] = len(core)
        v1 = dbversion(data)
        info["dbversion_unchanged"] = v0 == v1 and bool(v0)
        ok = not core and rc == 0 and info["dbversion_unchanged"] and info.get("go_after_rust_diffs") == 0 and info.get("go_after_rust_stop_exit") == 0
        info["pass"] = ok
        res["phases"][phase] = info
        res["pass"] = res["pass"] and ok
        res["diffs"] += [json.dumps(d)[:600] for d in core[:5]]
    if not a.keep:
        shutil.rmtree(work, ignore_errors=True)
    print(json.dumps(res))
    sys.exit(0 if res["pass"] else 1)


main()
