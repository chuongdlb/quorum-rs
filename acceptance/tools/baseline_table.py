#!/usr/bin/env python3
"""Merge run.py result files into baseline-go.json and print a Markdown table.

Usage: baseline_table.py OUT.json RESULT.json [RESULT.json ...]
"""
import json
import statistics
import sys


def mib(b):
    return b / (1 << 20)


def main():
    out, files = sys.argv[1], sys.argv[2:]
    merged = {"note": "Reference only (CRITERIA.md 3.3.1): pass/fail is decided from interleaved Go/Rust runs, never from these numbers.",
              "workloads": {}}
    rows = []
    for f in files:
        d = json.load(open(f))
        runs = d["runs"]
        ok = [r for r in runs if r.get("error") is None and r["summary"]["all_exit_zero"]]
        digests = sorted({r["digest"] for r in runs})
        cpu = [r["summary"]["cpu_s"] for r in ok]
        rss = [r["summary"]["rss_max_bytes"] for r in ok]
        rsum = [r["summary"]["rss_sum_bytes"] for r in ok]
        la = [r["loadavg_before"][0] for r in runs if r.get("loadavg_before")]
        w = {"label": runs[0]["label"] if runs else None, "binaries": d["binaries"], "runs": len(runs), "ok_runs": len(ok),
             "digests": digests, "cpu_s": cpu, "rss_max_bytes": rss, "rss_sum_bytes": rsum,
             "loadavg_1m_before": la, "params": d.get("params"),
             "per_run": [{"run": r["run"], "summary": r["summary"], "digest": r["digest"], "error": r["error"],
                          "loadavg_before": r["loadavg_before"], "functional": r["functional"],
                          "procs": [{k: p.get(k) for k in ("name", "file", "exit_code", "user_s", "sys_s", "wall_s",
                                                            "max_rss_bytes", "peak_footprint_bytes")} for p in r["procs"]]}
                         for r in runs]}
        merged["workloads"][d["workload"]] = w
        if ok:
            rows.append((d["workload"], w["label"], len(ok), len(runs), statistics.median(cpu), min(cpu), max(cpu),
                         mib(statistics.median(rss)), mib(min(rss)), mib(max(rss)),
                         mib(statistics.median(rsum)), len(digests), min(la) if la else None, max(la) if la else None))
        else:
            rows.append((d["workload"], w["label"], 0, len(runs)) + (None,) * 10)
    with open(out, "w") as f:
        json.dump(merged, f, indent=1, sort_keys=True)
    print("| Workload | Binary | ok/runs | CPU s median (min–max) | peak RSS MiB median (min–max) | RSS sum MiB median | distinct digests | load avg 1m before (min–max) |")
    print("|---|---|---|---|---|---|---|---|")
    for r in rows:
        if r[4] is None:
            print(f"| {r[0]} | {r[1]} | {r[2]}/{r[3]} | baseline not recorded | | | | |")
            continue
        print(f"| {r[0]} | {r[1]} | {r[2]}/{r[3]} | {r[4]:.2f} ({r[5]:.2f}–{r[6]:.2f}) | {r[7]:.0f} ({r[8]:.0f}–{r[9]:.0f}) | "
              f"{r[10]:.0f} | {r[11]} | {r[12]}–{r[13]} |")


if __name__ == "__main__":
    main()
