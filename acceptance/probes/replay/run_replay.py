#!/usr/bin/env python3
"""Audit 2 driver: re-execute each Go datadir's chain through the Rust BlockChain and compare
with Go doing the same thing.

For datadir ID (a fresh extract of scratch/auditor/datadirs/ID.tar.gz under OUT/ID):
  1. Go exports its own chain:          geth --datadir go/data export chain.rlp
  2. Rust re-executes it:               audit-replay GENESIS chain.rlp rust/chaindata ENGINE SNAP [PTM]
     (fresh database, real engine, archive mode; the first rejected block is the divergence)
  3. Go re-executes it as reference:    geth init + geth --gcmode archive import chain.rlp -> goref
  4. Both databases are swept with the Rust sweep (probes/rawdb-sweep) and compared line by line:
     C lines (every canonical block: header, body, td, receipts, tx lookups) must be equal;
     K lines (every key/value) are compared per class.
  5. Go reads the Rust-written database: the Go sweep on rust/ must equal the Rust sweep on rust/,
     and Go `geth export` of rust/ must equal chain.rlp byte for byte.
Private datadirs (D5, D6) get the mock PTM serving the datadir's own ptm.json store.

Usage: run_replay.py --ids D2-qbft-full-snap,... --out DIR --replay BIN --sweep-rs BIN --sweep-go BIN
"""
import argparse
import hashlib
import json
import os
import shutil
import subprocess
import sys
import tarfile
import time

ACC = os.path.dirname(os.path.dirname(os.path.dirname(os.path.abspath(__file__))))
sys.path.insert(0, os.path.join(ACC, "compat"))
sys.path.insert(0, os.path.join(ACC, "bench", "lib"))
SCRATCH = "/Users/henry/source/quorum-rs-toolchain/scratch/auditor"
GETH = "/Users/henry/source/quorum-rs-toolchain/gobin/geth"
GEN = os.path.join(SCRATCH, "inputs", "gen1")
ENGINE = {"clique": "clique", "qbft": "istanbul", "ibft": "istanbul", "raft": "raft"}


def sh(argv, log, env=None, timeout=7200):
    with open(log, "ab") as f:
        f.write(f"\n### {argv}\n".encode())
        f.flush()
        t = time.time()
        p = subprocess.run(argv, stdout=f, stderr=subprocess.STDOUT, env=env, timeout=timeout)
    return p.returncode, round(time.time() - t, 1)


def sha(path):
    h = hashlib.sha256()
    with open(path, "rb") as f:
        for c in iter(lambda: f.read(1 << 20), b""):
            h.update(c)
    return h.hexdigest()


def sweep_diff(a, b):
    """Compare two sweep files. Returns per-class key/value differences and C-line differences."""
    def load(p):
        K, C, M = {}, [], []
        for line in open(p):
            f = line.rstrip("\n").split("\t")
            if f[0] == "K":
                K[f[2]] = (f[1], f[3], f[4] if len(f) > 4 else "")
            elif f[0] == "C":
                C.append(line)
            else:
                M.append(line)
        return K, C, M
    Ka, Ca, Ma = load(a)
    Kb, Cb, Mb = load(b)
    cls = {}
    for k in set(Ka) | set(Kb):
        x, y = Ka.get(k), Kb.get(k)
        c = (x or y)[0]
        d = cls.setdefault(c, {"only_a": 0, "only_b": 0, "value_differs": 0, "same": 0, "ex": []})
        if x is None:
            d["only_b"] += 1
        elif y is None:
            d["only_a"] += 1
        elif x[1] != y[1]:
            d["value_differs"] += 1
        else:
            d["same"] += 1
            continue
        if len(d["ex"]) < 3:
            d["ex"].append(k)
    first_c = next((i for i, (p, q) in enumerate(zip(Ca, Cb)) if p != q), None)
    return {"classes": cls, "c_lines": [len(Ca), len(Cb)], "c_equal": Ca == Cb,
            "first_c_diff": (Ca[first_c][:300], Cb[first_c][:300]) if first_c is not None else None,
            "m": [Ma, Mb]}


def main():
    ap = argparse.ArgumentParser()
    ap.add_argument("--ids", required=True)
    ap.add_argument("--out", required=True)
    ap.add_argument("--replay", required=True)
    ap.add_argument("--sweep-rs", required=True)
    ap.add_argument("--sweep-go", required=True)
    a = ap.parse_args()
    import lib as compat  # compat/lib.py: mock PTM launcher and environment
    results = {}
    for did in a.ids.split(","):
        spec = json.load(open(os.path.join(ACC, "compat", "specs", did + ".json")))
        w = os.path.join(a.out, did)
        if os.path.exists(w):
            shutil.rmtree(w)
        os.makedirs(w)
        log = os.path.join(w, "log.txt")
        r = {"id": did, "engine": spec["engine"]}
        with tarfile.open(os.path.join(SCRATCH, "datadirs", did + ".tar.gz")) as t:
            t.extractall(w)
        src = os.path.join(w, did)
        gd = os.path.join(src, "data")
        genesis = os.path.join(GEN, spec["genesis"])
        flags = [f for f in spec.get("flags", []) if f.startswith("--snapshot")]
        snap = "0" if "--snapshot=false" in flags else "1"
        ptm = None
        env = compat.env_for(spec)
        try:
            if spec.get("ptm"):
                store = os.path.join(w, "ptm-store.json")
                shutil.copy(os.path.join(src, "ptm.json"), store)
                ptm = compat.PTM(store, os.path.join(w, "ptm.log"), mps=bool(spec.get("mps")))
            ptmflags = ["--ptm.url", ptm.url(), "--ptm.timeout", "5"] if ptm else []
            raftflags = ["--raft"] if spec["engine"] == "raft" else []
            chain = os.path.join(w, "chain.rlp")
            rc, s = sh([GETH, "--datadir", gd, "--nousb"] + raftflags + ptmflags + ["export", chain], log, env)
            r["go_export"] = {"rc": rc, "s": s, "sha256": sha(chain) if rc == 0 else None}
            rdir = os.path.join(w, "rust", "geth", "chaindata")
            argv = [a.replay, genesis, chain, rdir, ENGINE[spec["engine"]], snap] + ([ptm.url()] if ptm else [])
            rc, s = sh(argv, log, env)
            out = open(log).read().split(f"### {argv}")[-1]
            r["rust_replay"] = {"rc": rc, "s": s, "lines": [l for l in out.splitlines() if l.startswith(("RESULT", "FIRST-DIVERGENCE", "GENESIS"))]}
            gref = os.path.join(w, "goref")
            sh([GETH, "--datadir", gref, "--nousb", "init", genesis], log, env)
            rc, s = sh([GETH, "--datadir", gref, "--nousb", "--gcmode", "archive"] + flags + raftflags + ptmflags + ["import", chain], log, env)
            r["go_import"] = {"rc": rc, "s": s}
            sw = {}
            for name, d, tool in (("goref.rs", os.path.join(gref, "geth", "chaindata"), a.sweep_rs),
                                  ("rust.rs", rdir, a.sweep_rs), ("rust.go", rdir, a.sweep_go)):
                o = os.path.join(w, f"sweep-{name}.tsv")
                rc, s = sh([tool, d, os.path.join(d, "ancient"), o], log, env)
                sw[name] = {"rc": rc, "s": s, "file": o}
            r["sweeps"] = {k: {"rc": v["rc"], "s": v["s"]} for k, v in sw.items()}
            if all(v["rc"] == 0 for v in sw.values()):
                r["rust_vs_goref"] = sweep_diff(sw["goref.rs"]["file"], sw["rust.rs"]["file"])
                same = open(sw["rust.rs"]["file"], "rb").read() == open(sw["rust.go"]["file"], "rb").read()
                r["go_reads_rust_db_same_as_rust"] = same
            if snap == "1":
                vdir = os.path.join(w, "rust-verify")
                shutil.copytree(os.path.join(w, "rust"), vdir)
                rc, s = sh([GETH, "--datadir", vdir, "--nousb", "snapshot", "verify-state"], log, env)
                r["go_snapshot_verify_state_on_rust_db"] = {"rc": rc, "s": s}
                shutil.rmtree(vdir)
            exp2 = os.path.join(w, "chain-from-rust-db.rlp")
            rc, s = sh([GETH, "--datadir", os.path.join(w, "rust"), "--nousb"] + raftflags + ptmflags + ["export", exp2], log, env)
            r["go_export_of_rust_db"] = {"rc": rc, "equal_to_chain_rlp": rc == 0 and sha(exp2) == r["go_export"]["sha256"]}
        except Exception as e:
            r["error"] = repr(e)
        finally:
            if ptm:
                ptm.stop()
        results[did] = r
        print(json.dumps({did: {k: v for k, v in r.items() if k != "rust_vs_goref"}}, default=str)[:1500], flush=True)
        if "rust_vs_goref" in r:
            d = r["rust_vs_goref"]
            print(did, "C equal:", d["c_equal"], d["c_lines"], "first:", d["first_c_diff"], flush=True)
            for c, v in sorted(d["classes"].items()):
                if v["only_a"] or v["only_b"] or v["value_differs"]:
                    print("   K", c, {k: v[k] for k in ("same", "only_a", "only_b", "value_differs", "ex")}, flush=True)
        with open(os.path.join(a.out, "results.json"), "w") as f:
            json.dump(results, f, indent=1, default=str)


if __name__ == "__main__":
    main()
