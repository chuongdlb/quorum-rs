#!/usr/bin/env python3
"""F-FIX-1: compare a candidate's per-test fixture outcomes with the Go reference.

Usage:
  compare_fixture_outcomes.py --from-go-json GO_TEST.json > outcomes.tsv     (extract leaf outcomes)
  compare_fixture_outcomes.py CANDIDATE.tsv [--reference inventory/go-fixture-outcomes.tsv.gz]

TSV format (one leaf test per line): `<test id>\t<pass|skip|fail>\t<skip reason>`; lines starting
with '#' are ignored. Test ids follow Go's `go test` naming (see CRITERIA.md 1.1). Skip reasons
are compared by their text after the `file.go:line: ` prefix.
PASS iff the two maps are identical. Exit status 0 = PASS.
"""
import gzip
import json
import os
import re
import sys

HERE = os.path.dirname(os.path.abspath(__file__))
REF = os.path.join(os.path.dirname(HERE), "inventory", "go-fixture-outcomes.tsv.gz")


def read_tsv(path):
    op = gzip.open if path.endswith(".gz") else open
    m = {}
    with op(path, "rt") as f:
        for line in f:
            if line.startswith("#") or not line.strip():
                continue
            parts = line.rstrip("\n").split("\t")
            tid, outcome = parts[0], parts[1]
            reason = re.sub(r"^\S+\.go:\d+: ", "", parts[2]) if len(parts) > 2 else ""
            m[tid] = (outcome, reason if outcome == "skip" else "")
    return m


def from_go_json(path):
    res, reason = {}, {}
    for l in open(path):
        e = json.loads(l)
        t = e.get("Test")
        if not t:
            continue
        if e.get("Action") == "output" and "--- " not in e["Output"] and "=== " not in e["Output"] and "_test.go" in e["Output"]:
            reason.setdefault(t, e["Output"].strip())
        if e.get("Action") in ("pass", "fail", "skip"):
            res[t] = e["Action"]
    pref = set()
    for t in res:
        p = t.split("/")
        for i in range(1, len(p)):
            pref.add("/".join(p[:i]))
    for t in sorted(res):
        if t not in pref:
            print(f"{t}\t{res[t]}\t{reason.get(t, '')}")


def main():
    a = sys.argv[1:]
    if not a:
        print(__doc__)
        sys.exit(2)
    if a[0] == "--from-go-json":
        from_go_json(a[1])
        return
    ref = REF
    if "--reference" in a:
        ref = a[a.index("--reference") + 1]
    R, C = read_tsv(ref), read_tsv(a[0])
    missing = sorted(set(R) - set(C))
    extra = sorted(set(C) - set(R))
    differ = sorted(t for t in set(R) & set(C) if R[t] != C[t])
    print(json.dumps({"reference": len(R), "candidate": len(C), "missing": len(missing), "extra": len(extra),
                      "different_outcome": len(differ), "examples": {"missing": missing[:20], "extra": extra[:20],
                      "different": [(t, R[t], C[t]) for t in differ[:20]]}}, indent=1))
    sys.exit(0 if not (missing or extra or differ) else 1)


if __name__ == "__main__":
    main()
