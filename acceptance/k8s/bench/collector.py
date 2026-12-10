#!/usr/bin/env python3
"""Collector of the AKS/compose footprint bench: applies the CRITERIA §3.5 rule to the run
records on the hub and writes the verdict table (stdout and results/<session>-verdicts.md/json).

Per workload, over the pairs of the session:
  - every run must be clean: no error, no OOM kill, no CPU throttling in the window, functional
    digest equal to Go's (a Rust digest that differs is a FAIL; Go runs that disagree among
    themselves make the workload INVALID);
  - fewer than MIN_PAIRS clean pairs: INVALID;
  - Go noise gate: Go max/min above 1.15 (CPU) or 1.10 (working set): INVALID;
  - PASS for a metric iff max(Rust) <= 0.50 * min(Go); the workload passes iff both CPU and
    memory pass. Memory = peak of cgroup memory.stat anon + kernel (no page cache). For K-NET
    the CPU is the sum over the 4 node containers and memory is judged both as the largest
    single node and as the sum over nodes.
  - information next to them: peak RSS of the geth process (VmHWM), the working set, the page
    cache (memory.stat file) and memory.current.

Environment: HUB_URL, SESSION (default: the latest session on the hub), MIN_PAIRS (default 5).
"""
import json
import os
import statistics
import sys
import urllib.request

HUB = os.environ.get("HUB_URL", "http://hub:9200")
MIN_PAIRS = int(os.environ.get("MIN_PAIRS", "5"))
RATIO = 0.50
GATE = {"cpu_s": 1.15, "mem": 1.10, "mem_sum": 1.10}


def get(path):
    with urllib.request.urlopen(f"{HUB}{path}", timeout=120) as r:
        return json.loads(r.read())


def put(name, data):
    req = urllib.request.Request(f"{HUB}/results/{name}", data=data, method="PUT")
    urllib.request.urlopen(req, timeout=120).read()


def metric(rec, m):
    win = rec.get("window") or {}
    if m == "cpu_s":
        return rec.get("cpu_s")
    if m == "mem":
        return rec.get("mem_peak_bytes")
    if m == "mem_sum":
        return rec.get("mem_peak_sum_bytes")
    if m == "file_cache":
        v = [x.get("file_cache_peak_bytes") or 0 for x in win.values()]
        return max(v) if v else None
    if m == "working_set":
        v = [x.get("working_set_peak_bytes") or 0 for x in win.values()]
        return max(v) if v else None
    if m == "vmhwm":
        v = [x.get("geth_vmhwm_bytes") or 0 for x in win.values()]
        return max(v) if v else None
    if m == "current":
        v = [x.get("memory_current_peak_bytes") or 0 for x in win.values()]
        return max(v) if v else None


def clean(rec):
    why = []
    if rec.get("error"):
        why.append("error")
    for h, x in (rec.get("window") or {}).items():
        if x.get("oom_kills"):
            why.append(f"oom {h}")
        if x.get("nr_throttled"):
            why.append(f"throttled {h} {x.get('throttled_s')}s")
    if not rec.get("window"):
        why.append("no window")
    return why


def evaluate_mix(w, runs):
    """deploy readiness of a mixed network (driver K-MIX-<engine>): not a footprint verdict"""
    out = {"workload": w, "rows": [], "invalid_runs": []}
    ok, digests = True, set()
    for r in sorted(runs, key=lambda r: (r["pair"], r["impl"])):
        f, rs = r.get("functional") or {}, r.get("restart") or {}
        good = (not r.get("error") and f.get("all_mined") and f.get("same_on_all_nodes") and f.get("height_hash_mismatches") == 0
                and rs.get("pass"))
        ok = ok and bool(good)
        digests.add(r.get("digest"))
        out["rows"].append({"arrangement": r["impl"], "pair": r["pair"], "pass": bool(good), "error": bool(r.get("error")),
                            "all_mined": f.get("all_mined"), "same_on_all_nodes": f.get("same_on_all_nodes"),
                            "height_hash_mismatches": f.get("height_hash_mismatches"), "restart": rs})
    arr = {r["impl"] for r in runs}
    out["verdict"] = "PASS" if ok and len(digests) == 1 and arr >= {"goA-rustB", "rustA-goB"} else "FAIL"
    return out


def evaluate(w, runs):
    out = {"workload": w, "invalid_runs": [], "rows": []}
    go = [r for r in runs if r["impl"] == "go"]
    ru = [r for r in runs if r["impl"] == "rust"]
    for r in runs:
        why = clean(r)
        if why:
            out["invalid_runs"].append({"impl": r["impl"], "pair": r["pair"], "why": why})
    gd = {r["digest"] for r in go if not clean(r)}
    if len(gd) > 1:
        out["verdict"] = "INVALID: Go runs disagree on the functional digest"
        return out
    ref = next(iter(gd), None)
    bad = [r["pair"] for r in ru if not r.get("error") and r["digest"] != ref]
    if ref and bad:
        out["verdict"] = f"FAIL: Rust functional digest differs from Go in pairs {bad}"
        return out
    if any(r.get("error") for r in ru):
        out["verdict"] = "FAIL: Rust runs errored: " + ", ".join(str(r["pair"]) for r in ru if r.get("error"))
        return out
    pairs = sorted({r["pair"] for r in go if not clean(r)} & {r["pair"] for r in ru if not clean(r)})
    G = [r for r in go if r["pair"] in pairs]
    R = [r for r in ru if r["pair"] in pairs]
    ms = ["cpu_s", "mem"] + (["mem_sum"] if w.startswith("K-NET") else [])
    verdicts = {}
    for m in ms + ["vmhwm", "working_set", "file_cache", "current"]:
        o = [metric(r, m) for r in G]
        c = [metric(r, m) for r in R]
        if not o or not c or not all(o) or not all(c):
            out["rows"].append({"metric": m, "verdict": "-"})
            continue
        spread = max(o) / min(o)
        ratio = max(c) / min(o)
        if m not in ms:
            v = "info"
        elif len(pairs) < MIN_PAIRS:
            v = f"INVALID ({len(pairs)} clean pairs < {MIN_PAIRS})"
        elif spread > GATE[m]:
            v = f"INVALID (Go spread {spread:.3f} > {GATE[m]})"
        else:
            v = "PASS" if ratio <= RATIO else "FAIL"
        if m in ms:
            verdicts[m] = v
        out["rows"].append({"metric": m, "go_min": min(o), "go_median": statistics.median(o), "rust_max": max(c),
                            "rust_median": statistics.median(c), "ratio_max_min": round(ratio, 4),
                            "median_ratio": round(statistics.median(c) / statistics.median(o), 4), "go_spread": round(spread, 4),
                            "verdict": v})
    vs = [v.split()[0] for v in verdicts.values()]
    out["pairs_clean"] = len(pairs)
    out["verdict"] = "PASS" if vs and all(v == "PASS" for v in vs) else ("FAIL" if "FAIL" in vs else "INVALID")
    return out


def fmt(m, x):
    if x is None:
        return "-"
    return f"{x:.3f}" if m == "cpu_s" else f"{x / 2**20:.1f} MiB"


def main():
    names = get("/results/")
    sessions = sorted({n.split("-run-")[0] for n in names if "-run-" in n})
    if not sessions:
        raise SystemExit("no run records on the hub")
    session = os.environ.get("SESSION") or sessions[-1]
    runs = [get(f"/results/{n}") for n in names if n.startswith(session + "-run-")]
    by = {}
    for r in runs:
        by.setdefault(r["workload"], []).append(r)
    res = [(evaluate_mix if w.startswith("K-MIX-") else evaluate)(w, rs) for w, rs in sorted(by.items())]
    lines = [f"# Footprint verdicts, session {session} (CRITERIA §3.5, container mode)", "",
             "| workload | metric | Go min | Go median | Rust max | Rust median | max(Rust)/min(Go) | median ratio | Go spread | verdict |",
             "|---|---|---|---|---|---|---|---|---|---|"]
    for v in [x for x in res if x["workload"].startswith("K-MIX-")]:
        for row in v["rows"]:
            lines.append(f"| {v['workload']} | {row['arrangement']} pair {row['pair']} | mined {row['all_mined']} | same on all nodes "
                         f"{row['same_on_all_nodes']} | hash mismatches {row['height_hash_mismatches']} | restart "
                         f"{'PASS' if (row['restart'] or {}).get('pass') else 'FAIL'} | | | | {'PASS' if row['pass'] else 'FAIL'} |")
        lines.append(f"| {v['workload']} | **mixed network** | | | | | | | | **{v['verdict']}** |")
    res_f = [x for x in res if not x["workload"].startswith("K-MIX-")]
    for v in res_f:
        for row in v["rows"]:
            if row["verdict"] == "-":
                lines.append(f"| {v['workload']} | {row['metric']} | - | - | - | - | - | - | - | - |")
                continue
            m = row["metric"]
            lines.append(f"| {v['workload']} | {m} | {fmt(m, row['go_min'])} | {fmt(m, row['go_median'])} | {fmt(m, row['rust_max'])} | "
                         f"{fmt(m, row['rust_median'])} | {row['ratio_max_min']:.3f} | {row['median_ratio']:.3f} | {row['go_spread']:.3f} | {row['verdict']} |")
        lines.append(f"| {v['workload']} | **workload** | | | | | | | | **{v['verdict']}** |")
        for x in v["invalid_runs"]:
            lines.append(f"| {v['workload']} | invalid run | {x['impl']} pair {x['pair']}: {'; '.join(x['why'])} | | | | | | | |")
    md = "\n".join(lines) + "\n"
    print(md)
    put(f"{session}-verdicts.md", md.encode())
    put(f"{session}-verdicts.json", json.dumps(res, indent=1).encode())
    return 0


if __name__ == "__main__":
    sys.exit(main())
