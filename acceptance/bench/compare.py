#!/usr/bin/env python3
"""Apply the CRITERIA.md 3.3 decision rule to one or more run.py result files.

Usage: compare.py --oracle-label go --candidate-label rust RESULT.json [RESULT.json ...]

For each workload: the candidate PASSES a metric iff max(candidate) <= 0.50 * min(oracle);
INCONCLUSIVE if only median(candidate) <= 0.50 * median(oracle); FAIL otherwise. Any candidate
run whose digest differs from the oracle digest, or that errored / exited non-zero, makes the
workload FAIL. The oracle's own digests must all be equal and its spread within the noise gate
(CPU max/min <= 1.15, RSS max/min <= 1.10) or the session is INVALID. Runs started with
1-min load average > 2.0 or with another process above 50 % CPU are discarded (listed).
"""
import argparse
import json
import statistics
import sys

LOAD_MAX = 2.0
OTHER_PCPU_MAX = 50.0
RATIO = 0.50
GATE = {"cpu_s": 1.15, "rss_max_bytes": 1.10, "rss_sum_bytes": 1.10}


def quiet(run):
    la = run.get("loadavg_before") or [99]
    if la[0] > LOAD_MAX:
        return False, f"loadavg {la[0]}"
    for p in run.get("top_before", []):
        if p["pcpu"] > OTHER_PCPU_MAX and "python" not in p["comm"]:
            return False, f"busy {p['comm']} {p['pcpu']}%"
    return True, ""


def ok_run(run):
    return run.get("error") is None and run["summary"].get("all_exit_zero") and run["procs"]


def evaluate(doc, olab, clab, allow_noisy):
    runs = doc["runs"]
    out = {"workload": doc["workload"], "discarded": []}
    keep = []
    for r in runs:
        q, why = quiet(r)
        if not q and not allow_noisy:
            out["discarded"].append({"label": r["label"], "run": r["run"], "why": why})
        else:
            keep.append(r)
    # Function gates footprint (CRITERIA 0.4): a wrong functional digest is a FAIL even in a run
    # that is discarded as noisy, so it is checked over all runs before the noise rules.
    allO = [r for r in runs if r["label"] == olab and ok_run(r)]
    allC = [r for r in runs if r["label"] == clab]
    if allO and len({r["digest"] for r in allO}) == 1:
        bad_all = [r["run"] for r in allC if not ok_run(r) or r["digest"] != allO[0]["digest"]]
        if bad_all:
            out["verdict"] = f"FAIL: candidate runs {bad_all} errored or produced a different functional digest"
            return out
    O = [r for r in keep if r["label"] == olab]
    C = [r for r in keep if r["label"] == clab]
    if len(O) < 5 or len(C) < 5:
        out["verdict"] = "INVALID: fewer than 5 usable runs per side"
        return out
    if not all(ok_run(r) for r in O) or len({r["digest"] for r in O}) != 1:
        out["verdict"] = "INVALID: oracle runs disagree or failed"
        return out
    ref = O[0]["digest"]
    bad = [r["run"] for r in C if not ok_run(r) or r["digest"] != ref]
    if bad:
        out["verdict"] = f"FAIL: candidate runs {bad} errored or produced a different functional digest"
        return out
    metrics = ["cpu_s", "rss_max_bytes"] + (["rss_sum_bytes"] if len(O[0]["procs"]) > 1 and doc["workload"].startswith("W6") else [])
    verdicts = {}
    for m in metrics:
        o = [r["summary"][m] for r in O]
        c = [r["summary"][m] for r in C]
        spread = max(o) / min(o) if min(o) > 0 else float("inf")
        if spread > GATE[m]:
            verdicts[m] = f"INVALID (oracle spread {spread:.3f} > {GATE[m]})"
            continue
        strict = max(c) <= RATIO * min(o)
        med = statistics.median(c) <= RATIO * statistics.median(o)
        v = "PASS" if strict else ("INCONCLUSIVE" if med else "FAIL")
        verdicts[m] = f"{v} (cand max {max(c)} / oracle min {min(o)} = {max(c)/min(o):.3f}; medians {statistics.median(c)}/{statistics.median(o)})"
    out["metrics"] = verdicts
    vs = [v.split()[0] for v in verdicts.values()]
    out["verdict"] = "PASS" if all(v == "PASS" for v in vs) else ("FAIL" if "FAIL" in vs else vs[0] if len(set(vs)) == 1 else "INCONCLUSIVE/INVALID")
    return out


def main():
    ap = argparse.ArgumentParser()
    ap.add_argument("--oracle-label", default="go")
    ap.add_argument("--candidate-label", default="rust")
    ap.add_argument("--allow-noisy", action="store_true", help="do not discard noisy runs (never for a decision)")
    ap.add_argument("files", nargs="+")
    a = ap.parse_args()
    res = [evaluate(json.load(open(f)), a.oracle_label, a.candidate_label, a.allow_noisy) for f in a.files]
    print(json.dumps(res, indent=1))
    sys.exit(0 if all(r["verdict"] == "PASS" for r in res) else 1)


if __name__ == "__main__":
    main()
