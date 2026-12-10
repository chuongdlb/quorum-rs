#!/usr/bin/env python3
"""Re-execute a private chain made by an interop run (I-PRIV, Go nodes) with the Rust replay
and with Go, once as each node, and compare the databases (audit 2, PMT and privacy
enhancements, which the datadir corpus lacks).

The interop run must have been made with --keep: its workdir holds the nodes' datadirs and
ptm-store.json, the multi-node mock PTM store that ptm_multi.py --dump writes. For node i, the
store is cut to the txs that node i is a party to, with managedParties computed against node i's
key; Tessera answers 404 to a non-party, and the compat mock answers 404 for a missing key.
That store is served by compat/mock_ptm.py with node i's key. Two copies are used, one for Rust
and one for Go.

Usage: replay_priv_chain.py --run WORKDIR --genesis GENESIS --out DIR --replay BIN --sweep-rs BIN --sweep-go BIN
Prints per node: Rust RESULT line, Go import rc, C-line equality, differing K classes, and
whether the Go sweep of the Rust database equals the Rust sweep.
"""
import argparse
import json
import os
import socket
import subprocess
import sys
import time

HERE = os.path.dirname(os.path.abspath(__file__))
ACC = os.path.dirname(os.path.dirname(HERE))
sys.path.insert(0, os.path.join(ACC, "interop"))
sys.path.insert(0, HERE)
import run as interop  # noqa: E402  (PTM_KEYS)
import run_replay  # noqa: E402  (sweep_diff)

GETH = "/Users/henry/source/quorum-rs-toolchain/gobin/geth"
NODES = {0: "n0A", 1: "n1B", 2: "n2A-nonparty"}


def free_port():
    s = socket.socket()
    s.bind(("127.0.0.1", 0))
    p = s.getsockname()[1]
    s.close()
    return p


def sh(argv, log, env):
    with open(log, "ab") as f:
        f.write(f"\n### {argv}\n".encode())
        f.flush()
        return subprocess.run(argv, stdout=f, stderr=subprocess.STDOUT, env=env).returncode


def main():
    ap = argparse.ArgumentParser()
    for k in ("run", "genesis", "out", "replay", "sweep-rs", "sweep-go"):
        ap.add_argument("--" + k, required=True)
    a = ap.parse_args()
    env = {k: v for k, v in os.environ.items() if k != "PRIVATE_CONFIG"}
    os.makedirs(a.out, exist_ok=True)
    store = json.load(open(os.path.join(a.run, "ptm-store.json")))
    chain = os.path.join(a.out, "chain.rlp")
    if not os.path.exists(chain):
        sh([GETH, "--datadir", os.path.join(a.run, "n0A-data"), "--nousb", "export", chain], os.path.join(a.out, "log.txt"), env)
    results = {}
    for i, name in NODES.items():
        d = os.path.join(a.out, "as-" + name)
        os.makedirs(d, exist_ok=True)
        key = interop.PTM_KEYS[i]
        st = {"counter": store["counter"], "tx": {}}
        for k, t in store["tx"].items():
            if key in t["participants"]:
                st["tx"][k] = dict(t, managedParties=[key])
        procs, urls = [], {}
        for side in ("rust", "goref"):
            sp = os.path.join(d, f"store-{side}.json")
            json.dump(st, open(sp, "w"))
            port = free_port()
            procs.append(subprocess.Popen([sys.executable, os.path.join(ACC, "compat", "mock_ptm.py"), "--port", str(port),
                                           "--store", sp, "--log", os.path.join(d, f"ptm-{side}.log"), "--keys", key],
                                          start_new_session=True, stderr=open(os.path.join(d, f"ptm-{side}.err"), "w")))
            urls[side] = f"http://127.0.0.1:{port}"
        time.sleep(1)
        r = {"txs_in_store": len(st["tx"])}
        try:
            log = os.path.join(d, "log.txt")
            rdir = os.path.join(d, "rust", "geth", "chaindata")
            out = subprocess.run([a.replay, a.genesis, chain, rdir, "istanbul", "1", urls["rust"]], capture_output=True, text=True, env=env)
            r["rust"] = [l for l in out.stdout.splitlines() if l.startswith(("RESULT", "FIRST"))]
            gref = os.path.join(d, "goref")
            sh([GETH, "--datadir", gref, "--nousb", "init", a.genesis], log, env)
            r["go_import_rc"] = sh([GETH, "--datadir", gref, "--nousb", "--gcmode", "archive", "--ptm.url", urls["goref"],
                                    "--ptm.timeout", "5", "import", chain], log, env)
        finally:
            for p in procs:
                os.killpg(p.pid, 15)
                p.wait()
        sw = {}
        for nm, cd, tool in (("goref", os.path.join(gref, "geth", "chaindata"), a.sweep_rs), ("rust", rdir, a.sweep_rs), ("rust.go", rdir, a.sweep_go)):
            o = os.path.join(d, f"sweep-{nm}.tsv")
            subprocess.run([tool, cd, os.path.join(cd, "ancient"), o], stdout=subprocess.DEVNULL, stderr=subprocess.DEVNULL)
            sw[nm] = o
        diff = run_replay.sweep_diff(sw["goref"], sw["rust"])
        r["c_equal"] = diff["c_equal"]
        r["c_lines"] = diff["c_lines"]
        r["k_diff"] = {c: {k: v[k] for k in ("same", "only_a", "only_b", "value_differs", "ex")}
                       for c, v in diff["classes"].items() if v["only_a"] or v["only_b"] or v["value_differs"]}
        r["k_same"] = {c: v["same"] for c, v in diff["classes"].items() if c in ("proot", "pbloom", "trienode", "receipts", "extraroot")}
        r["go_reads_rust_db_same_as_rust"] = open(sw["rust"], "rb").read() == open(sw["rust.go"], "rb").read()
        results[name] = r
        print(name, json.dumps(r, default=str)[:1500], flush=True)
    json.dump(results, open(os.path.join(a.out, "results.json"), "w"), indent=1, default=str)


if __name__ == "__main__":
    main()
