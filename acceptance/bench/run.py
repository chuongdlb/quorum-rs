#!/usr/bin/env python3
"""Footprint workloads W1..W6 for the GoQuorum Rust port (python3 3.9 stdlib only).

Usage:
  run.py --workload ID --bin LABEL=BINDIR [--bin LABEL=BINDIR ...] [--runs N] --out FILE.json
         [--oracle BINDIR] [--gen DIR] [--duration S] [--tx-limit N]

ID is one of W1 W2a W2b W3-clique W3-ibft W3-qbft W3-raft W4 W5 W6-qbft W6-raft.
BINDIR holds the binaries under their Go names (`geth`, `evm`). When several --bin are given
the runs are interleaved (run 1 of every label, then run 2, ...), which is the only valid way
to take a pass/fail decision (CRITERIA.md 3.3). The oracle BINDIR (default: Go oracle) is used
for post-run cross checks (Go imports the candidate's chain, Go dumps the candidate's state).

Each run record has: per-process max RSS bytes, user s, sys s, wall s, exit code, the load
average and top CPU consumers before the run, and the functional digest of the run.
"""
import argparse
import glob
import json
import os
import platform
import shutil
import subprocess
import sys
import time

sys.path.insert(0, os.path.join(os.path.dirname(os.path.abspath(__file__)), "lib"))
from common import (ROOT, SCRATCH, FIXTURES, Timed, clean_env, digest, input_dir, loadavg, top_procs,  # noqa: E402
                    sha256_file, RPC)
from nodes import Node  # noqa: E402
import load as loadlib  # noqa: E402

INPUTS = os.path.join(ROOT, "inputs")
GO_ORACLE = "/Users/henry/source/quorum-rs-toolchain/gobin"
DEFAULT_GEN = input_dir("inputs/gen1", "BENCH_GEN")
W2_GAS = {"W2a": "100000000000", "W2b": "200000000000"}


def check_manifest(gen):
    """Refuse to run on inputs whose sha256 differs from the committed manifest."""
    bad = []
    for line in open(os.path.join(INPUTS, "MANIFEST.sha256")):
        if not line.strip() or line.startswith("#"):
            continue
        h, rel = line.split(None, 1)
        rel = rel.strip()
        path = os.path.join(INPUTS, rel[len("inputs/"):]) if rel.startswith("inputs/") else os.path.join(gen, rel)
        if rel.endswith("/"):
            got = subprocess.run([sys.executable, os.path.join(ROOT, "gen_w1_mutated.py"), "--hash-only", path],
                                 stdout=subprocess.PIPE).stdout.decode().strip()
            if got != h:
                bad.append(rel)
        elif not os.path.exists(path) or sha256_file(path) != h:
            bad.append(rel)
    if bad:
        raise SystemExit(f"input manifest mismatch: {bad} (regenerate with gen_inputs.sh)")


def proc_summary(results):
    cpu = sum(r.get("user_s", 0) + r.get("sys_s", 0) for r in results)
    rss = [r.get("max_rss_bytes", 0) for r in results]
    return {"cpu_s": round(cpu, 3), "rss_max_bytes": max(rss) if rss else 0, "rss_sum_bytes": sum(rss),
            "wall_s": round(sum(r.get("wall_s", 0) for r in results), 3),
            "all_exit_zero": all(r.get("exit_code") == 0 for r in results),
            # retired instructions (`/usr/bin/time -l`): reported next to CPU time because they are
            # stable under load; the verdict stays on cpu_s and rss_max_bytes (CRITERIA 3.3)
            "instructions": sum(r.get("instructions", 0) or 0 for r in results)}


# ---------------------------------------------------------------- W1
def w1(bindir, workdir, args):
    evm = os.path.join(bindir, "evm")
    files = [l.split(None, 1)[1].strip() for l in open(os.path.join(INPUTS, "w1-files.txt")) if l.strip() and not l.startswith("#")]
    if args.file_limit:
        files = files[:args.file_limit]
    procs, per_file = [], {}
    for i, rel in enumerate(files):
        # mutated copies (expected root = ff..ff) so the output carries every computed root; see gen_w1_mutated.py
        path = os.path.join(args.gen, "w1-mutated", rel)
        t = Timed(f"f{i:03d}", [evm, "statetest", path], workdir)
        r = t.wait(timeout=1800)
        try:
            out = json.load(open(t.stdout_path))
            res = sorted((x.get("name"), x.get("fork"), x.get("pass"), x.get("error", "")) for x in out)
        except Exception as e:
            res = {"unparsable_stdout": str(e)[:200]}
        per_file[rel] = res
        procs.append({"file": rel, "exit_code": r.get("exit_code"), "user_s": r.get("user_s"), "sys_s": r.get("sys_s"),
                      "wall_s": r.get("wall_s"), "max_rss_bytes": r.get("max_rss_bytes"),
                      "peak_footprint_bytes": r.get("peak_footprint_bytes")})
        os.remove(t.stdout_path)
    n_sub = sum(len(v) for v in per_file.values() if isinstance(v, list))
    n_pass = sum(1 for v in per_file.values() if isinstance(v, list) for x in v if x[2] is True)
    detail = {"files": len(files), "subtests": n_sub, "subtests_pass": n_pass, "per_file_digest": digest(per_file)}
    return procs, detail


# ---------------------------------------------------------------- W2
def w2(bindir, workdir, args, which):
    evm = os.path.join(bindir, "evm")
    code = os.path.join(INPUTS, "w2a-cpu.hex" if which == "W2a" else "w2b-mem.hex")
    t = Timed(which, [evm, "--codefile", code, "--gas", W2_GAS[which], "--statdump", "run"], workdir)
    r = t.wait(timeout=1800)
    out = open(t.stdout_path).read() + open(t.stderr_path).read()
    ret = [l.strip() for l in out.splitlines() if l.strip().startswith("0x")]
    gas = [l.split(":", 1)[1].strip() for l in out.splitlines() if l.startswith("EVM gas used")]
    return [r], {"return": ret, "gas_used": gas}


# ---------------------------------------------------------------- W3
def go_import_check(oracle, inputs, engine, export_file, expect_head_hash, workdir):
    """Fresh Go datadir, same genesis, import the candidate's export; report head hash."""
    node = Node(os.path.join(oracle, "geth"), inputs, workdir, engine, name="goimport")
    node.init()
    p = subprocess.run([node.geth, "--datadir", node.datadir, "--ipcdisable", "--nodiscover", "--nat", "none",
                        "import", export_file], stdout=subprocess.PIPE, stderr=subprocess.STDOUT, env=clean_env(), timeout=1800)
    ok = p.returncode == 0
    head = None
    # head block hash = value of the rawdb "LastBlock" key, read by the Go oracle (no node started)
    p2 = subprocess.run([node.geth, "--datadir", node.datadir, "--ipcdisable", "db", "get", "0x4c617374426c6f636b"],
                        stdout=subprocess.PIPE, stderr=subprocess.STDOUT, env=clean_env(), timeout=300)
    for line in p2.stdout.decode(errors="replace").splitlines():
        if line.startswith("key 0x4c617374426c6f636b:"):
            head = line.split(":", 1)[1].strip()
    shutil.rmtree(node.datadir, ignore_errors=True)
    return {"go_import_exit": p.returncode, "go_import_ok": ok and head == expect_head_hash,
            "go_head": head, "go_import_tail": p.stdout.decode(errors="replace")[-400:] if not ok else ""}


def w3(bindir, workdir, args, engine):
    geth = os.path.join(bindir, "geth")
    node = Node(geth, args.gen, workdir, engine)
    static = [node.enode()] if engine == "raft" else None
    init_r = node.init(static_enodes=static)
    duration = args.duration or 120
    proc = node.start()
    detail = {}
    try:
        ready = node.wait_ready(90)
        detail["rpc_ready"] = ready
        t_ready = time.time()
        time.sleep(max(0, duration - (t_ready - proc.t0)))
        if ready:
            rpc = node.rpc()
            g = rpc.call("eth_getBlockByNumber", "0x0", False)
            h = rpc.call("eth_getBlockByNumber", "latest", False)
            detail.update(genesis_hash=g["hash"], head_number=int(h["number"], 16), head_hash=h["hash"])
    finally:
        r = node.stop()
    head = detail.get("head_number", -1)
    period = 1
    if engine == "raft":
        blocks_ok = head == 0
    else:
        blocks_ok = 0.8 * duration / period - 5 <= head <= 1.05 * duration / period + 2
    detail["blocks_in_expected_range"] = blocks_ok
    # candidate exports its own chain, Go must import it and reach the same head hash
    if head > 0:
        exp = os.path.join(workdir, "export.rlp")
        p = subprocess.run([geth, "--datadir", node.datadir, "--ipcdisable", "export", exp, "1", str(head)],
                           stdout=subprocess.PIPE, stderr=subprocess.STDOUT, env=clean_env(), timeout=600)
        detail["candidate_export_exit"] = p.returncode
        detail.update(go_import_check(args.oracle, args.gen, engine, exp, detail["head_hash"], workdir))
    else:
        detail["go_import_ok"] = None
    funcd = {"genesis_hash": detail.get("genesis_hash"), "blocks_in_expected_range": blocks_ok,
             "go_import_ok": detail.get("go_import_ok"), "rpc_ready": detail.get("rpc_ready")}
    detail["init"] = {k: init_r.get(k) for k in ("exit_code", "user_s", "sys_s", "max_rss_bytes", "wall_s")}
    shutil.rmtree(node.datadir, ignore_errors=True)
    return [r], detail, funcd


# ---------------------------------------------------------------- W4
def w4(bindir, workdir, args):
    geth = os.path.join(bindir, "geth")
    chain = os.path.join(args.gen, "chain-w4.gen.rlp")
    node = Node(geth, args.gen, workdir, "clique")
    init_r = node.init()
    t = Timed("import", [geth, "--datadir", node.datadir, "--ipcdisable", "--nodiscover", "--nat", "none", "import", chain], workdir)
    r = t.wait(timeout=3600)
    exp = os.path.join(workdir, "export.rlp")
    p = subprocess.run([geth, "--datadir", node.datadir, "--ipcdisable", "export", exp, "1", "3000"],
                       stdout=subprocess.PIPE, stderr=subprocess.STDOUT, env=clean_env(), timeout=600)
    detail = {"candidate_export_exit": p.returncode,
              "export_sha256": sha256_file(exp) if os.path.exists(exp) else None,
              "input_sha256": sha256_file(chain)}
    # Go oracle reads the candidate's datadir (datadir interchange) and dumps the head state
    d = subprocess.run([os.path.join(args.oracle, "geth"), "--datadir", node.datadir, "--ipcdisable", "dump", "3000"],
                       stdout=subprocess.PIPE, stderr=subprocess.DEVNULL, env=clean_env(), timeout=900)
    import hashlib
    detail["go_dump_exit"] = d.returncode
    detail["go_dump_sha256"] = hashlib.sha256(d.stdout).hexdigest()
    detail["init"] = {k: init_r.get(k) for k in ("exit_code", "user_s", "sys_s", "max_rss_bytes", "wall_s")}
    funcd = {"export_equals_input": detail["export_sha256"] == detail["input_sha256"],
             "go_dump_sha256": detail["go_dump_sha256"], "go_dump_exit": d.returncode}
    shutil.rmtree(node.datadir, ignore_errors=True)
    os.remove(exp) if os.path.exists(exp) else None
    return [r], detail, funcd


# ---------------------------------------------------------------- W5 / W6
def keys(gen):
    return json.load(open(os.path.join(gen, "keys.json")))


def w5(bindir, workdir, args):
    geth = os.path.join(bindir, "geth")
    txs = loadlib.load_txs(os.path.join(args.gen, "txs-w5.jsonl"), args.tx_limit)
    k = keys(args.gen)
    node = Node(geth, args.gen, workdir, "qbft")
    node.init()
    node.start()
    detail = {}
    try:
        if not node.wait_ready(90):
            raise RuntimeError("node not ready")
        detail["load"] = loadlib.run_load([node.http_port], txs, 50.0, 20.0, 5.0, k)
        detail["all_mined"] = loadlib.wait_mined(node.http_port, txs, timeout=600)
        fd, info = loadlib.functional_digest(node.http_port, txs, k)
        detail.update(info)
        detail["functional"] = fd
    finally:
        r = node.stop()
    shutil.rmtree(node.datadir, ignore_errors=True)
    errs = {e: detail.get("load", {}).get(e + "_count") for e in ("send_errors", "call_errors", "logs_errors")}
    funcd = {"all_mined": detail.get("all_mined"), "errors": errs, "functional": detail.get("functional")}
    return [r], detail, funcd


def w6(bindir, workdir, args, engine):
    geth = os.path.join(bindir, "geth")
    txs = loadlib.load_txs(os.path.join(args.gen, "txs-w5.jsonl"), args.tx_limit)
    k = keys(args.gen)
    eng = "qbft4" if engine == "qbft" else "raft4"
    nodes = [Node(geth, args.gen, workdir, eng, index=i) for i in range(4)]
    enodes = [n.enode() for n in nodes]
    for n in nodes:
        n.init(static_enodes=enodes)
    detail = {}
    results = []
    try:
        for n in nodes:
            n.start()
        ready = all(n.wait_ready(120) for n in nodes)
        if not ready:
            raise RuntimeError("nodes not ready")
        # wait until the network makes progress (peers connected, first block)
        deadline = time.time() + 120
        while time.time() < deadline:
            try:
                peers = [len(n.rpc().call("admin_peers")) for n in nodes]
                if min(peers) >= 3:
                    break
            except Exception:
                pass
            time.sleep(0.5)
        detail["peers_at_start"] = peers
        ports = [n.http_port for n in nodes]
        detail["load"] = loadlib.run_load(ports, txs, 50.0, 20.0, 5.0, k)
        detail["all_mined"] = all(loadlib.wait_mined(p, txs, timeout=600) for p in ports)
        per_node = []
        for n in nodes:
            fd, info = loadlib.functional_digest(n.http_port, txs, k, root_deterministic=(engine != "raft"))
            info["state_root"] = n.rpc().call("eth_getBlockByNumber", "latest", False)["stateRoot"]
            per_node.append((fd, info))
        detail["functional"] = per_node[0][0]
        detail["functional_same_on_all_nodes"] = all(digest(x[0]) == digest(per_node[0][0]) for x in per_node)
        # every node reports the same hash at every height up to the lowest head
        heads = [x[1]["head_number"] for x in per_node]
        lo = min(heads)
        mismatch = 0
        rpcs = [n.rpc() for n in nodes]
        for hgt in range(0, lo + 1):
            hs = {r.call("eth_getBlockByNumber", hex(hgt), False)["hash"] for r in rpcs}
            if len(hs) != 1:
                mismatch += 1
        detail["heads"] = heads
        detail["height_hash_mismatches"] = mismatch
    finally:
        for n in nodes:
            results.append(n.stop())
    for n in nodes:
        shutil.rmtree(n.datadir, ignore_errors=True)
    errs = {e: detail.get("load", {}).get(e + "_count") for e in ("send_errors", "call_errors", "logs_errors")}
    funcd = {"all_mined": detail.get("all_mined"), "errors": errs, "functional": detail.get("functional"),
             "same_on_all_nodes": detail.get("functional_same_on_all_nodes"),
             "height_hash_mismatches": detail.get("height_hash_mismatches")}
    return results, detail, funcd


# ---------------------------------------------------------------- driver
def one_run(workload, label, bindir, args, runno):
    workdir = os.path.join(SCRATCH, "runs", f"{workload}-{label}-{int(time.time())}-{runno}")
    os.makedirs(workdir, exist_ok=True)
    rec = {"workload": workload, "label": label, "bindir": bindir, "run": runno,
           "started": time.strftime("%Y-%m-%dT%H:%M:%S%z"), "loadavg_before": loadavg(), "top_before": top_procs()}
    t0 = time.time()
    try:
        if workload == "W1":
            procs, detail = w1(bindir, workdir, args)
            funcd = detail
        elif workload in ("W2a", "W2b"):
            procs, detail = w2(bindir, workdir, args, workload)
            funcd = detail
        elif workload.startswith("W3-"):
            procs, detail, funcd = w3(bindir, workdir, args, workload[3:])
        elif workload == "W4":
            procs, detail, funcd = w4(bindir, workdir, args)
        elif workload == "W5":
            procs, detail, funcd = w5(bindir, workdir, args)
        elif workload.startswith("W6-"):
            procs, detail, funcd = w6(bindir, workdir, args, workload[3:])
        else:
            raise SystemExit("unknown workload " + workload)
        rec["error"] = None
    except Exception as e:  # recorded, never hidden
        import traceback
        procs, detail, funcd = [], {}, {"error": repr(e)}
        rec["error"] = traceback.format_exc()[-2000:]
    rec["elapsed_s"] = round(time.time() - t0, 3)
    rec["procs"] = procs
    rec["summary"] = proc_summary([p for p in procs if p])
    rec["detail"] = detail
    rec["functional"] = funcd
    rec["digest"] = digest(funcd)
    rec["loadavg_after"] = loadavg()
    if not args.keep:
        shutil.rmtree(workdir, ignore_errors=True)
    else:
        rec["workdir"] = workdir
    return rec


def main():
    ap = argparse.ArgumentParser()
    ap.add_argument("--workload", required=True)
    ap.add_argument("--bin", action="append", required=True, help="LABEL=BINDIR")
    ap.add_argument("--runs", type=int, default=5)
    ap.add_argument("--out", required=True)
    ap.add_argument("--oracle", default=GO_ORACLE)
    ap.add_argument("--gen", default=DEFAULT_GEN)
    ap.add_argument("--duration", type=int, default=0, help="W3 idle seconds (default 120)")
    ap.add_argument("--tx-limit", type=int, default=0, help="W5/W6: use only the first N txs (smoke tests)")
    ap.add_argument("--file-limit", type=int, default=0, help="W1: use only the first N files (smoke tests)")
    ap.add_argument("--keep", action="store_true")
    ap.add_argument("--no-manifest-check", action="store_true")
    args = ap.parse_args()
    if not args.no_manifest_check:
        check_manifest(args.gen)
    bins = [b.split("=", 1) for b in args.bin]
    doc = {"workload": args.workload, "host": {"machine": platform.machine(), "platform": platform.platform(),
                                               "ncpu": os.cpu_count()},
           "binaries": {lab: {name: sha256_file(os.path.join(d, name)) for name in ("geth", "evm") if os.path.exists(os.path.join(d, name))}
                        for lab, d in bins},
           "oracle": args.oracle, "params": {"duration": args.duration or None, "tx_limit": args.tx_limit or None,
                                            "file_limit": args.file_limit or None},
           "runs": []}
    for i in range(args.runs):
        for lab, d in bins:
            rec = one_run(args.workload, lab, d, args, i)
            doc["runs"].append(rec)
            with open(args.out, "w") as f:   # incremental: a crash keeps finished runs
                json.dump(doc, f, indent=1, sort_keys=True)
            s = rec["summary"]
            print(f"{args.workload} {lab} run{i}: cpu={s['cpu_s']}s rss_max={s['rss_max_bytes']} digest={rec['digest'][:16]} "
                  f"err={'yes' if rec['error'] else 'no'} load={rec['loadavg_before']}", flush=True)


if __name__ == "__main__":
    main()
