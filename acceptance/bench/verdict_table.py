#!/usr/bin/env python3
"""Markdown table from compare.py output plus the run files (used by run_candidate.sh).

Usage: verdict_table.py VERDICTS.json RUN.json [RUN.json ...]

Per workload and metric (user+sys CPU s, peak RSS of the largest process, and retired
instructions as information only): Go min and median,
Rust max and median, ratio max(rust)/min(go) and the compare.py verdict. Ratios are computed
over all runs that exited cleanly, so they are shown even when compare.py discarded runs as
noisy; the verdict column is authoritative.
"""
import json
import statistics
import sys


def main():
    verdicts = {v["workload"]: v for v in json.load(open(sys.argv[1]))}
    print("| workload | metric | go min | go median | rust max | rust median | ratio max/min | verdict |")
    print("|---|---|---|---|---|---|---|---|")
    for f in sys.argv[2:]:
        doc = json.load(open(f))
        w = doc["workload"]
        v = verdicts.get(w, {})
        for m in ("cpu_s", "rss_max_bytes", "instructions"):
            val = lambda r: r["summary"].get(m, sum(p.get("instructions", 0) or 0 for p in r["procs"])) if m == "instructions" else r["summary"][m]
            o = [val(r) for r in doc["runs"] if r["label"] == "go" and r.get("error") is None]
            c = [val(r) for r in doc["runs"] if r["label"] == "rust" and r.get("error") is None]
            if not o or not c:
                print(f"| {w} | {m} | - | - | - | - | - | {v.get('verdict', '?')} |")
                continue
            ratio = max(c) / min(o) if min(o) else float("inf")
            mv = (v.get("metrics") or {}).get(m, v.get("verdict", "?")) if m != "instructions" else "info (no verdict)"
            print(f"| {w} | {m} | {min(o):.4g} | {statistics.median(o):.4g} | {max(c):.4g} | {statistics.median(c):.4g} | "
                  f"{ratio:.3f} | {mv.split(' (')[0]} |")
        if v.get("discarded"):
            print(f"| {w} | discarded | {len(v['discarded'])} runs (noise) | | | | | |")


if __name__ == "__main__":
    main()
