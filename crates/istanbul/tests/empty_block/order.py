#!/usr/bin/env python3
"""Validator order (proposer rotation) of a QBFT node in every way a node can come up, Go against Rust.

GoQuorum sorts the validator set with ValidatorSortByByte after startQBFT (the config's ProposerPolicy) but builds a
set loaded from a stored snapshot with ValidatorSortByString (snapshot.go); the two orders differ when the checksummed hex
strings do not sort like the raw bytes (genesis-qbft4: 0xF1A3.. before 0xcBAd.. as strings, after as bytes).

  order.py build  [--target 2100]    Go-only network (P=1 s, 4 validators + node 4 that is voted in at block 150), runs to
                                     the target height, stops, exports blocks 0..N for the matrix
  order.py matrix                    writer (g|r) x height x restarter (g|r): a datadir written by the writer (init and
                                     import), started by the restarter; the order of the first `start new round`,
                                     then (once more) the second start; stored snapshot bytes written by each
  order.py sync                      a fresh node of kind g|r syncs the chain from a peer and seals
Results: $EB_WORK/order/*.json (one line per case)
"""
import argparse
import json
import os
import re
import shutil
import subprocess
import sys
import time

import eb
from eb import lib

ORD = os.path.join(eb.WORK, "order")
CHAIN = os.path.join(ORD, "chain")
RLP = os.path.join(ORD, "rlp")
os.makedirs(ORD, exist_ok=True)
MUTANT = os.environ.get("ORDER_MUTANT", "")   # letters for the private mutant build (Rust nodes only)
HEIGHTS = [0, 5, 400, 1023, 1024, 1025, 1500, 2047, 2048, 2049, 2100]


def build(target, vote_at):
    net = eb.Net("chain", list("ggggg"), 1, 0, 4, workroot=ORD)
    g = json.load(open(net.genesis))
    g["config"]["qbft"]["epochlength"] = 500
    json.dump(g, open(net.genesis, "w"), indent=1)
    net.nodes[4].s.validator = True      # node 4 mines too: it is voted in below
    net.start()
    net.observe()
    try:
        assert net.wait_head(vote_at, 600), "no block %d" % vote_at
        addr4 = net.nodes[4].s.address
        for i in range(3):
            net.nodes[i].rpc().call("istanbul_propose", addr4, True)
        net.note(f"voted {addr4} in at head {net.head()}")
        assert net.wait_head(target, 4 * target + 600), f"head {net.head()} < {target}"
        vals = net.nodes[0].rpc().call("istanbul_getValidators", "latest")
        net.note(f"validators at {net.head()}: {vals}")
        json.dump({"validators": vals, "head": net.head(), "addr4": addr4}, open(os.path.join(ORD, "chain.json"), "w"), indent=1)
    finally:
        net.stop_poll = True
        for n in net.nodes:
            n.stop(kill=False, grace=30)
    os.makedirs(RLP, exist_ok=True)
    n4 = net.nodes[4].s.datadir
    for h in HEIGHTS[1:]:
        out = os.path.join(RLP, f"chain-{h}.rlp")
        r = subprocess.run([eb.GO_BIN, "--datadir", n4, "--nousb", "export", out, "0", str(h)], capture_output=True, text=True)
        net.note(f"export 0..{h}: rc={r.returncode} size={os.path.getsize(out) if os.path.exists(out) else None}")
    shutil.copy(net.genesis, os.path.join(ORD, "genesis.json"))


KIND_NAME = {"g": "go", "r": "rust"}
ADDR_RE = re.compile(r"0x[0-9a-fA-F]{40}")


def impl(k):
    return lib.Impl(KIND_NAME[k], eb.GO_BIN if k == "g" else eb.RUST_BIN, eb.ADAPTER)


def mk(kind, name, workdir, idx=3, genesis=None, peers=None):
    os.makedirs(workdir, exist_ok=True)
    n = lib.Node(impl(kind), idx, workdir, genesis or os.path.join(ORD, "genesis.json"), "qbft", validator=True, name=name)
    n.s.static_peers = peers or []
    n.s.extra_env = {"QUORUM_MUTANT": MUTANT} if (MUTANT and kind == "r") else {}
    return n


def first_round(n, timeout=40, after=0):
    """(seq, validator order, proposer) of the first `start new round` the node logged after byte offset `after`"""
    end = time.time() + timeout
    while time.time() < end:
        with open(n.logfile, errors="replace") as f:
            f.seek(after)
            for line in f:
                m = eb.LOG_RE.match(line)
                if m and "QBFT: start new round" in m.group(8):
                    msg = m.group(8)
                    vs = re.search(r"next\.valSet=(\S.*?\]\"?) next\.size", msg)
                    seq = eb.kv(msg, "next.seq")
                    return {"seq": int(seq), "valSet": [a[:6] for a in ADDR_RE.findall(vs.group(1))] if vs else None,
                            "proposer": (eb.kv(msg, "next.proposer") or "")[:6]}
        time.sleep(0.2)
    return None


def stored_snapshots(n, hashes):
    """istanbul-snapshot<hash> entries of the stopped node's chaindata, read with the Go binary's `db get`"""
    out = {}
    for num, h in hashes.items():
        key = "0x" + b"istanbul-snapshot".hex() + h[2:]
        r = subprocess.run([eb.GO_BIN, "--datadir", n.s.datadir, "--nousb", "db", "get", key], capture_output=True, text=True)
        m = re.search(r"key 0x[0-9a-fA-F]+: 0x([0-9a-fA-F]+)", r.stdout)
        out[num] = bytes.fromhex(m.group(1)).decode("utf8", "replace") if m else "none: " + (r.stdout + r.stderr).strip()[-80:]
    return out


def case(writer, h, restarter, workdir, rlp_dir=RLP):
    """init + import (blocks 0..h) with `writer`, then two starts by `restarter` on a copy; the order seen at each"""
    name = f"w{writer}h{h}r{restarter}"
    w = mk(writer, f"w{writer}{h}", workdir)
    w.init()
    if h > 0:
        w.import_chain(os.path.join(rlp_dir, f"chain-{h}.rlp"))
    n = mk(restarter, name, workdir)
    if os.path.exists(n.s.datadir):
        shutil.rmtree(n.s.datadir)
    shutil.copytree(w.s.datadir, n.s.datadir)
    shutil.rmtree(w.s.datadir)
    rec = {"writer": writer, "h": h, "restarter": restarter}
    hashes = {}
    for round_no in (1, 2):
        off = os.path.getsize(n.logfile) if os.path.exists(n.logfile) else 0
        n.start()
        rec[f"start{round_no}"] = first_round(n, after=off)
        rpc = n.rpc()
        if round_no == 1:
            head = int(rpc.call("eth_blockNumber"), 16)
            rec["head"] = head
            for num in (0, 1024, 2048):
                if num <= head:
                    hashes[num] = rpc.call("eth_getBlockByNumber", hex(num), False)["hash"]
        n.stop(kill=False, grace=30)
        if round_no == 1:
            rec["stored_after_start1"] = stored_snapshots(n, hashes)
    rec["stored_after_start2"] = stored_snapshots(n, hashes)
    shutil.rmtree(n.s.datadir, ignore_errors=True)
    return rec


def matrix(heights, writers, restarters, out):
    os.makedirs(os.path.dirname(out), exist_ok=True)
    work = os.path.join(ORD, "m")
    for h in heights:
        for wk in writers:
            for rk in restarters:
                try:
                    rec = case(wk, h, rk, work)
                except Exception as e:  # noqa: BLE001
                    rec = {"writer": wk, "h": h, "restarter": rk, "error": repr(e)}
                with open(out, "a") as f:
                    f.write(json.dumps(rec) + "\n")
                eb.log("order case", json.dumps({k: rec.get(k) for k in ("writer", "h", "restarter", "start1", "start2", "error")}))


def kind_of(vs):
    """'byte' / 'string' / 'both' / 'other' for a list of 6 character address prefixes"""
    if not vs:
        return "?"
    byte = sorted(vs, key=lambda a: bytes.fromhex(a[2:]))
    string = sorted(vs)
    return "both" if byte == string == list(vs) else "byte" if list(vs) == byte else "string" if list(vs) == string else "other"


def report(path):
    rows = [json.loads(l) for l in open(path)]
    by_h = {}
    for r in rows:
        by_h.setdefault(r["h"], []).append(r)
    for h, rs in sorted(by_h.items()):
        print(f"== height {h}")
        pics = {}
        for r in rs:
            if "error" in r:
                print(f"   {r['writer']}->{r['restarter']}: ERROR {r['error'][:100]}")
                continue
            s1, s2 = r.get("start1") or {}, r.get("start2") or {}
            sn = {k: (json.loads(v)["validators"] and [a[:6] for a in json.loads(v)["validators"]]) if v.startswith("{") else v for k, v in (r["stored_after_start2"] or {}).items()}
            pic = (tuple(s1.get("valSet") or ()), tuple(s2.get("valSet") or ()), json.dumps(r["stored_after_start1"], sort_keys=True), json.dumps(r["stored_after_start2"], sort_keys=True))
            pics.setdefault(pic, []).append(f"{r['writer']}->{r['restarter']}")
            print(f"   {r['writer']}->{r['restarter']}: head {r.get('head')} start1 {kind_of(s1.get('valSet'))} {s1.get('valSet')} (seq {s1.get('seq')}, proposer {s1.get('proposer')}) "
                  f"start2 {kind_of(s2.get('valSet'))} {s2.get('valSet')} stored {sn}")
        print("   ALL ALIKE" if len(pics) == 1 else f"   DIFFERENT: groups {[v for v in pics.values()]}")


def all_rounds(n):
    """every `start new round` of the node's log: (seq, validator order, proposer)"""
    out = []
    for line in open(n.logfile, errors="replace"):
        m = eb.LOG_RE.match(line)
        if m and "QBFT: start new round" in m.group(8):
            msg = m.group(8)
            vs = re.search(r"next\.valSet=(\S.*?\]\"?) next\.size", msg)
            if vs:
                out.append((int(eb.kv(msg, "next.seq")), [a[:6] for a in ADDR_RE.findall(vs.group(1))], (eb.kv(msg, "next.proposer") or "")[:6]))
    return out


def sync_case(newcomer, peer, rec_dir):
    """a fresh node `newcomer` (g|r, validator key 3, --mine) fully syncs the chain from a stopped copy of node 4's datadir
    started as `peer` (g|r); the order it uses while syncing, once it has the head, and after one restart"""
    work = os.path.join(ORD, "s")
    shutil.rmtree(work, ignore_errors=True)
    os.makedirs(work)
    gen = os.path.join(ORD, "genesis.json")
    p = lib.Node(impl(peer), 4, work, gen, "qbft", validator=False, name=f"peer{peer}")
    nn = mk(newcomer, f"new{newcomer}", work, genesis=gen)
    p.init()
    p.import_chain(os.path.join(RLP, f"chain-{HEIGHTS[-1]}.rlp"))
    p.s.static_peers = [nn.enode()]
    nn.s.static_peers = [p.enode()]
    nn.init()
    p.start()
    nn.start()
    rec = {"newcomer": newcomer, "peer": peer}
    target = HEIGHTS[-1]
    end = time.time() + 600
    while time.time() < end:
        try:
            if int(nn.rpc().call("eth_blockNumber"), 16) >= target:
                break
        except Exception:  # noqa: BLE001
            pass
        time.sleep(1)
    time.sleep(8)
    rec["head"] = int(nn.rpc().call("eth_blockNumber"), 16)
    rr = all_rounds(nn)
    rec["first"] = rr[0] if rr else None
    rec["last_before_restart"] = rr[-1] if rr else None
    rec["distinct_orders"] = sorted({tuple(x[1]) for x in rr})
    nn.stop(kill=False, grace=30)
    off = os.path.getsize(nn.logfile)
    nn.start()
    time.sleep(8)
    rr2 = [x for x in all_rounds(nn)][len(rr):]
    rec["after_restart"] = rr2[0] if rr2 else None
    p.stop(kill=False, grace=30)
    nn.stop(kill=False, grace=30)
    shutil.rmtree(work, ignore_errors=True)
    return rec


def diff(a_path, b_path):
    """records of B against the same (writer, height, restarter) in A (the clean matrix): start orders, proposers and
    stored snapshot bytes; exit status 1 when anything differs"""
    key = lambda r: (r["writer"], r["h"], r["restarter"])
    a = {key(r): r for r in map(json.loads, open(a_path))}
    bad = 0
    for r in map(json.loads, open(b_path)):
        o = a.get(key(r))
        if o is None:
            continue
        for f in ("start1", "start2", "stored_after_start1", "stored_after_start2"):
            if r.get(f) != o.get(f):
                bad += 1
                print(f"DIFFERENT {key(r)} {f}: clean {json.dumps(o.get(f))[:160]} vs {json.dumps(r.get(f))[:160]}")
    print("identical to the clean matrix" if not bad else f"{bad} differences")
    return 1 if bad else 0


def main():
    ap = argparse.ArgumentParser()
    sub = ap.add_subparsers(dest="cmd", required=True)
    b = sub.add_parser("build")
    b.add_argument("--target", type=int, default=2100)
    b.add_argument("--vote-at", type=int, default=150, dest="vote_at")
    m = sub.add_parser("matrix")
    m.add_argument("--heights", default=",".join(str(h) for h in HEIGHTS))
    m.add_argument("--writers", default="gr")
    m.add_argument("--restarters", default="gr")
    m.add_argument("--out", default=os.path.join(ORD, "matrix.jsonl"))
    sy = sub.add_parser("sync")
    sy.add_argument("--out", default=os.path.join(ORD, "sync.jsonl"))
    df = sub.add_parser("diff")
    df.add_argument("clean")
    df.add_argument("other")
    rp = sub.add_parser("report")
    rp.add_argument("path")
    a = ap.parse_args()
    if a.cmd == "matrix":
        matrix([int(x) for x in a.heights.split(",")], a.writers, a.restarters, a.out)
    elif a.cmd == "sync":
        for nk in "gr":
            for pk in "gr":
                try:
                    rec = sync_case(nk, pk, ORD)
                except Exception as e:  # noqa: BLE001
                    rec = {"newcomer": nk, "peer": pk, "error": repr(e)}
                open(a.out, "a").write(json.dumps(rec) + "\n")
                eb.log("sync case", json.dumps(rec)[:600])
    elif a.cmd == "diff":
        sys.exit(diff(a.clean, a.other))
    elif a.cmd == "report":
        report(a.path)
    elif a.cmd == "build":
        build(a.target, a.vote_at)


if __name__ == "__main__":
    main()
