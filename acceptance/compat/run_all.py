#!/usr/bin/env python3
"""Run compat/check.py on every datadir of the corpus and print a summary table.

Usage: run_all.py --candidate BINDIR [--raft-candidate BINDIR] --out DIR [--jobs 3] [--only D2,D5]

Raft datadirs use --raft-candidate (default: same as --candidate); for the Go control that is
scratch/auditor/gobin-raftlo (see BASELINE.md). Each datadir gets DIR/<id>.json; the summary
is DIR/summary.json. Exit 0 iff every datadir passes.
"""
import argparse
import concurrent.futures as cf
import json
import os
import subprocess
import sys

HERE = os.path.dirname(os.path.abspath(__file__))


def one(did, cand, out):
    path = os.path.join(out, did + ".json")
    p = subprocess.run([sys.executable, os.path.join(HERE, "check.py"), "--id", did, "--candidate", cand, "--out", path],
                       stdout=subprocess.DEVNULL, stderr=subprocess.DEVNULL)
    try:
        r = json.load(open(path))
    except (OSError, ValueError):
        return did, {"pass": False, "error": f"no result (exit {p.returncode})"}
    ph = r.get("phases", {})
    return did, {"pass": r.get("pass"), "error": (r.get("error") or "")[-300:],
                 "A_equals_committed": ph.get("A", {}).get("equals_committed_expected"),
                 "head": ph.get("A", {}).get("head"),
                 "B_answers_equal": ph.get("B", {}).get("answers_equal"),
                 "B2_answers_equal": ph.get("B2_no_triecache", {}).get("answers_equal"),
                 "C_extended": ph.get("C", {}).get("extended_10"),
                 "D_answers_equal": ph.get("D", {}).get("answers_equal_candidate"),
                 "D_reexec_same": ph.get("D", {}).get("reexec", {}).get("same_hash"),
                 "E_extended": ph.get("E", {}).get("extended_5")}


def main():
    ap = argparse.ArgumentParser()
    ap.add_argument("--candidate", required=True)
    ap.add_argument("--raft-candidate")
    ap.add_argument("--out", required=True)
    ap.add_argument("--jobs", type=int, default=3)
    ap.add_argument("--only", default="")
    a = ap.parse_args()
    os.makedirs(a.out, exist_ok=True)
    ids = sorted(f[:-5] for f in os.listdir(os.path.join(HERE, "specs")) if f.endswith(".json"))
    if a.only:
        ids = [i for i in ids if i in a.only.split(",")]
    jobs = []
    for did in ids:
        spec = json.load(open(os.path.join(HERE, "specs", did + ".json")))
        cand = (a.raft_candidate or a.candidate) if spec["engine"] == "raft" else a.candidate
        jobs.append((did, cand))
    res = {}
    with cf.ThreadPoolExecutor(a.jobs) as ex:
        for did, r in ex.map(lambda j: one(j[0], j[1], a.out), jobs):
            res[did] = r
            print(f"{did}: pass={r['pass']} {r.get('error', '')[-120:]}", flush=True)
    json.dump(res, open(os.path.join(a.out, "summary.json"), "w"), indent=1, sort_keys=True)
    cols = ["pass", "A_equals_committed", "head", "B_answers_equal", "B2_answers_equal", "C_extended", "D_answers_equal",
            "D_reexec_same", "E_extended"]
    print("| Datadir | " + " | ".join(cols) + " |")
    print("|---|" + "---|" * len(cols))
    for did in ids:
        print(f"| {did} | " + " | ".join(str(res[did].get(c)) for c in cols) + " |")
    sys.exit(0 if all(r["pass"] for r in res.values()) else 1)


if __name__ == "__main__":
    main()
