#!/usr/bin/env python3
"""Writes controls/README.md from the control result JSONs in this directory.

Usage: summarize.py [FROZEN_HARNESS_SHA_PREFIX]
"""
import glob
import json
import os
import sys

HERE = os.path.dirname(os.path.abspath(__file__))
frozen = sys.argv[1] if len(sys.argv) > 1 else ""
EXPECT = {
    "ctl": "PASS",
    "ctl2": "PASS",
    "neg": "FAIL",
    "neg2": "FAIL",
}
rows = []
for f in sorted(glob.glob(os.path.join(HERE, "*.json"))):
    d = json.load(open(f))
    name = os.path.basename(f)[:-5]
    kind = name.split("-")[0]
    want = EXPECT.get(kind, "?")
    fails = [k for k, v in d["checks"].items() if not v["pass"]]
    h = (d.get("harness_sha256") or "")[:12]
    impls = ", ".join(f"{s}={v.get('name')}" for s, v in sorted(d["impls"].items()))
    rows.append((name, d["row"], d.get("control") or "", impls, d["duration_param"], d["verdict"], want,
                 d["runtime_s"], ", ".join(fails) or "-", h or "earlier", len(d["checks"])))
out = ["# Interop harness controls (Go oracle only)", "",
       "Produced by `summarize.py` from the result JSONs here. Runtimes are wall-clock seconds on",
       "a shared machine. `expected`: positive controls (`ctl*`) must PASS; negative controls (`neg*`)",
       "must FAIL, on the check named in `failing checks`. `harness` is the sha256 prefix over",
       f"`run.py`+`lib.py`+`ptm_multi.py`; frozen harness: `{frozen}` (commit e31a0f4). `earlier`",
       "means a run that predates the sha field: an earlier harness version, re-run as `ctl2-*`",
       "where it is a positive control.", "",
       "| result | row | control | sides | duration | verdict | expected | runtime s | failing checks | harness | checks |",
       "|---|---|---|---|---|---|---|---|---|---|---|"]
bad = 0
for r in rows:
    ok = r[5] == r[6]
    bad += not ok
    out.append("| " + " | ".join(str(x) for x in r[:6]) + f" | {r[6]}{'' if ok else ' (MISMATCH)'} | " +
               " | ".join(str(x) for x in r[7:]) + " |")
out += ["", f"{len(rows)} results, {bad} not as expected."]
open(os.path.join(HERE, "README.md"), "w").write("\n".join(out) + "\n")
print("\n".join(out))
