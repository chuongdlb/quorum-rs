#!/usr/bin/env python3
"""Interop harness (CRITERIA §5): Go and candidate nodes in one network.

Usage:
  run.py --row ROW --a LABEL=BIN[:ADAPTER] --b LABEL=BIN[:ADAPTER] [--duration S] [--out FILE]
         [--workdir DIR] [--min-sealed N] [--control NAME]

  --a / --b   the two implementations ("sides"). For the criterion one is the Go oracle and
              the other the candidate; the row is run once and again with --a/--b swapped.
              ADAPTER defaults to adapters/go.py.
  ROW         I-CLIQUE I-IBFT I-QBFT I-QBFT-B1 I-QBFT-CONTRACT I-RAFT I-SYNC-FULL I-SYNC-FAST I-SYNC-SNAP I-PRIV I-MPS
              I-QLIGHT; I-GUARD (--a = the broken peer, --b = the implementation under test)
  --control   harness controls only: clique2-guard (only side A may seal: the sealed-blocks
              guard must fail), same-side-peer (sync row with a same-side peer: the peer-set
              guard must fail).

Verdict PASS iff every check of the row passes. The result JSON lists every check with its
evidence, the implementations (binary sha256, adapter), runtimes and the workdir. Every
process started is killed at the end (process groups by recorded PID), also on failure.
"""
import argparse
import base64
import json
import os
import random
import shutil
import subprocess
import sys
import threading
import time
import traceback

sys.path.insert(0, os.path.dirname(os.path.abspath(__file__)))
import lib  # noqa: E402
from lib import HarnessFail, Impl, Node, log  # noqa: E402

COUNTER_INIT = "0x6026600c60003960266000f3" + "3660201460195733546001018033556000523360206000a1005b6000355460005260206000f3"
PTM_KEYS = ["BULeR8JyUWhiuuCMU/HLA0Q5pzkYT+cHII3ZKBey3Bo=", "QfeDAys9MPDs2XHExtc84jKGHxZg/aj52DTh0vtA3Xc=",
            "1iTZde/ndBHvzhcl7V68x44Vx7pl8nwx9LqnM/AfJUg=", "R56gy4ds2R4xsY8jcDRK7vjrcLTxKZt8Up9n4wG2hm0=",
            "UfNSeSGySeKg11DVNEnqrUtxYRVor4+CvluI8tVv62Y="]
PASSWORD = "acceptance"


class Row:
    def __init__(self, args, impls):
        self.args, self.impls = args, impls
        self.checks = {}
        self.events = []
        self.t0 = time.time()
        self.workdir = args.workdir
        self.nodes = []

    def check(self, name, ok, detail=None):
        self.checks[name] = {"pass": bool(ok), "detail": detail}
        log(f"check {name}: {'PASS' if ok else 'FAIL'} {json.dumps(detail)[:300] if detail is not None else ''}")
        return ok

    def event(self, what, **kw):
        kw.update({"t": round(time.time() - self.t0, 1), "what": what})
        self.events.append(kw)
        log("event", kw)

    def node(self, side, index, genesis, engine, **kw):
        n = Node(self.impls[side], index, self.workdir, genesis, engine, **kw)
        self.nodes.append(n)
        return n


# ---------------------------------------------------------------- load

def send_load(row, nodes, txs, duration):
    """Presigned W5 txs, paced evenly over `duration`; sender s uses node s % len(nodes) and fails
    over to the next node on a transport error (nodes are stopped deliberately in some rows)."""
    rate = len(txs) / duration
    per_sender = {}
    for t in txs:
        per_sender.setdefault(t["sender"], []).append(t)
    stats = {"sent": 0, "errors": []}
    lock = threading.Lock()
    start = time.time()

    def run(s, mine):
        interval = len(per_sender) / rate
        nxt = start + random.Random(s).random() * interval
        k = s % len(nodes)
        for t in mine:
            now = time.time()
            if nxt > now:
                time.sleep(nxt - now)
            nxt += interval
            err = None
            for attempt in range(len(nodes) * 3):
                n = nodes[(k + attempt) % len(nodes)]
                if not n.alive():
                    continue
                try:
                    r = n.rpc(timeout=20).raw("eth_sendRawTransaction", [t["raw"]])
                    e = r.get("error")
                    if e and "already known" not in str(e).lower() and "known transaction" not in str(e).lower():
                        err = {"node": n.name, "error": e}
                    else:
                        err = None
                    break
                except Exception as ex:
                    err = {"node": n.name, "exception": str(ex)}
                    time.sleep(0.5)
            with lock:
                stats["sent"] += 1
                if err:
                    stats["errors"].append({"hash": t["hash"], **err})

    th = [threading.Thread(target=run, args=(s, m)) for s, m in per_sender.items()]
    for t in th:
        t.start()
    return th, stats


def wait_mined(row, nodes, txs, timeout=900):
    last = {}
    for t in txs:
        last[t["sender"]] = t
    deadline = time.time() + timeout
    seen, moved = None, time.time()
    for n in nodes:
        pend = list(last.values())
        while pend and time.time() < deadline:
            r = n.rpc().batch([("eth_getTransactionReceipt", [t["hash"]]) for t in pend])
            pend = [t for t, x in zip(pend, r) if not x or "error" in x]
            if pend:
                # a network that stopped producing blocks will not mine them: fail after 300 s
                try:
                    hs = tuple(m.head() if m.alive() else -1 for m in nodes)
                except Exception:
                    hs = seen
                if hs != seen:
                    seen, moved = hs, time.time()
                elif time.time() - moved > 300:
                    break
                time.sleep(1)
        if pend:
            heads = {}
            for m in nodes:
                try:
                    hb = m.rpc().call("eth_getBlockByNumber", "latest", False)
                    heads[m.name] = [int(hb["number"], 16), hb["hash"][:18]]
                except Exception as e:  # a node that died is part of the evidence
                    heads[m.name] = repr(e)[:80]
            raise HarnessFail(f"{n.name}: {len(pend)} senders' last txs not mined (timeout {timeout}s, or no head moved for 300s); heads {heads}")


def tx_checks(row, view, txs):
    """Every load tx has a status-1 receipt; within the load window >= 50% of blocks hold txs."""
    want = {t["hash"].lower() for t in txs}
    status, where = {}, {}
    for h, v in view.items():
        for rc in v.get("receipts", []):
            if isinstance(rc, dict) and rc.get("transactionHash"):
                status[rc["transactionHash"].lower()] = rc.get("status")
                where[rc["transactionHash"].lower()] = h
    missing = [x for x in want if x not in status]
    bad = [x for x in want if status.get(x) not in (None, "0x1")]
    row.check("all-load-txs-mined-status-1", not missing and not bad,
              {"txs": len(want), "missing": len(missing), "status_not_1": len(bad), "examples": (missing + bad)[:5]})
    hs = [where[x] for x in want if x in where]
    if hs:
        lo, hi = min(hs), max(hs)
        with_tx = sum(1 for h in range(lo, hi + 1) if view.get(h, {}).get("txs"))
        frac = with_tx / (hi - lo + 1)
        row.check("blocks-with-txs>=50%-in-load-window", frac >= 0.5, {"window": [lo, hi], "fraction": round(frac, 3)})


# ---------------------------------------------------------------- shared tail of consensus rows

def compare_and_attribute(row, nodes, engine, upto, min_sealed, with_receipts=True, receipt_nodes=None, raft_ids=None):
    views, raw = {}, None
    drop = ("extraData",) if engine in ("ibft", "qbft") else ()
    for n in nodes:
        rn = with_receipts and (receipt_nodes is None or n in receipt_nodes)
        tc = time.time()
        v, r = lib.collect(n, upto, with_receipts=rn)
        log(f"collected {n.name} 0..{upto} in {time.time() - tc:.1f}s")
        if not rn:
            for h in v:
                if "receipts" in v[h]:
                    v[h]["receipts"] = None
        for h in v:
            for k in drop:
                if "block" in v[h]:
                    v[h]["block"].pop(k, None)
        views[n.name] = v
        raw = raw or r
    if receipt_nodes is not None:
        # parties' receipts are compared among themselves, blocks across everyone
        blocks_only = {k: {h: {"block": x.get("block"), "txs": x.get("txs")} for h, x in v.items()} for k, v in views.items()}
        h1, d1 = lib.compare_heights(blocks_only)
        row.check("same-blocks-at-every-height", h1 is None, d1)
        if receipt_nodes:
            h2, d2 = lib.compare_heights({n.name: views[n.name] for n in receipt_nodes})
            row.check("same-receipts-at-every-height(parties)", h2 is None, d2)
    else:
        h, d = lib.compare_heights(views)
        row.check("same-hash-root-receipts-at-every-height", h is None, d)
    rows = lib.headertool(engine, raw, row.workdir)
    bad_hash = [x for x in rows if not x[1]]
    unknown = [x for x in rows if x[0] > 0 and x[2].startswith("error")]
    row.check("header-hash-rebuilt-from-json(go-oracle-code)", not bad_hash and not unknown and len(rows) == upto + 1,
              {"headers": len(rows), "hash_mismatch": bad_hash[:3], "seal_errors": unknown[:3]})
    counts, unk = lib.sealed_per_side(rows, nodes, raft_ids)
    sides = sorted({n.side for n in nodes})
    row.check(f"sealed-blocks-per-side>={min_sealed}", all(counts.get(s, 0) >= min_sealed for s in sides) and unk == 0,
              {"per_side": counts, "unattributed": unk})
    return views[nodes[0].name], rows


def consensus_row(row, spec):
    a = row.args
    eng = spec["engine"]
    vals = [row.node(side, i, spec["genesis"], eng) for i, side in enumerate(spec["sides"])]
    extra = [row.node(side, i, spec["genesis"], eng, validator=spec.get("extra_validator", False))
             for side, i in spec.get("extra", [])]
    members = vals + extra
    for n in members:
        n.s.static_peers = [m.enode() for m in members if m is not n]
        n.init()
    for n in members:
        n.start()
    genesis = lib.check_genesis(members)
    row.check("genesis-hash-equal", True, genesis)
    peers = lib.wait_peers(members)
    row.check("every-node-has-other-side-peer", True, peers)
    txs = [json.loads(l) for l in open(os.path.join(lib.INPUTS, "txs-w5.jsonl"))]
    threads, stats = send_load(row, members, txs, a.duration)
    if spec.get("during"):
        spec["during"](row, members, vals, extra)
    for t in threads:
        t.join()
    row.event("load-sent", sent=stats["sent"], errors=len(stats["errors"]))
    row.check("load-sent-without-errors", not stats["errors"], stats["errors"][:5])
    try:
        wait_mined(row, [n for n in members if n.alive()], txs)
    except HarnessFail as e:
        # record where the nodes part ways (a broken peer forks or stalls the network)
        row.check("load-txs-mined", False, str(e)[:1500])
        target = min(n.head() for n in members if n.alive())
        compare_and_attribute(row, [n for n in members if n.alive()], eng, target, a.min_sealed)
        return
    # late joiners: a fresh node of each side that syncs only from the other side's nodes
    joiners = []
    if not a.no_joiners:
        for side in sorted(row.impls):
            j = row.node(side, 4 if side == "A" else 3, spec["genesis"], eng, validator=False, name=f"join{side}")
            j.s.nodekey_file = os.path.join(row.workdir, f"join{side}.key")
            with open(j.s.nodekey_file, "w") as f:
                f.write(os.urandom(32).hex())
            j.s.static_peers = [m.enode() for m in members if m.side != side]
            j.init()
            j.start()
            joiners.append(j)
    target = min(n.head() for n in members if n.alive())
    lib.wait_heads([n for n in members if n.alive()] + joiners, target, timeout=900)
    for j in joiners:
        ids = {m.s.pubkey: m for m in members}
        ps = [lib.peer_pubkey(p) for p in j.rpc().call("admin_peers")]
        same = [ids[p].name for p in ps if p in ids and ids[p].side == j.side]
        row.check(f"joiner-{j.side}-peers-only-other-side", not same and ps, {"peers": [ids[p].name if p in ids else p for p in ps]})
    if spec.get("after"):
        spec["after"](row, members, vals, extra, target)
    ref, rows = compare_and_attribute(row, [n for n in members if n.alive()] + joiners, eng, target, a.min_sealed)
    tx_checks(row, ref, txs)
    row.result_extra = {"heights": target + 1, "genesis": genesis}


# ---------------------------------------------------------------- row definitions

def clique_during(row, members, vals, extra):
    time.sleep(row.args.duration / 3)
    n4 = extra[0]
    voters = [vals[0], vals[2], vals[3]]   # sides A, B, B
    for v in voters:
        v.rpc().call("clique_propose", n4.s.address, True)
    row.event("clique_propose node4", voters=[v.name for v in voters])


def clique_after(row, members, vals, extra, target):
    n4 = extra[0].s.address.lower()
    got = {n.name: [x.lower() for x in n.rpc().call("clique_getSigners", hex(target))] for n in members}
    row.check("clique-vote-took-effect-on-all-nodes", all(n4 in v for v in got.values()) and len({tuple(sorted(v)) for v in got.values()}) == 1,
              got)


def ibft_during(row, members, vals, extra):
    time.sleep(row.args.duration / 2)
    victim = vals[0]
    others = [n for n in members if n is not victim]
    h0 = max(n.head() for n in others)
    victim.stop()
    row.event("stopped", node=victim.name, head=h0)
    time.sleep(30)
    h1 = max(n.head() for n in others)
    # round-robin over 4 validators: any 4 consecutive heights include one whose round-0
    # proposer is the stopped node, so >= 4 new blocks prove a completed round change
    row.check("round-change-completes-with-proposer-stopped(>=4 blocks in 30s)", h1 - h0 >= 4, {"before": h0, "after": h1})
    victim.start()
    row.event("restarted", node=victim.name)


def qbft_after(row, members, vals, extra, target):
    r = vals[0].rpc()
    ts = [int(b["timestamp"], 16) for b in r.batch([("eth_getBlockByNumber", [hex(h), False]) for h in range(55, 70)])]
    deltas = [ts[i + 1] - ts[i] for i in range(len(ts) - 1)]
    # blocks 56..60 at >= 1 s, blocks after 60 at >= 2 s (the transition)
    row.check("blockperiod-transition-at-60", all(d >= 2 for d in deltas[6:]) and min(deltas[:5]) >= 1, {"deltas_55_70": deltas})


def contract_after(row, members, vals, extra, target):
    got = {}
    for n in members:
        r = n.rpc()
        got[n.name] = {"h10": sorted(x.lower() for x in r.call("istanbul_getValidators", "0xa")),
                       "head": sorted(x.lower() for x in r.call("istanbul_getValidators", hex(target)))}
    want = sorted(lib.keys()["nodes"][i]["address"].lower() for i in range(3))
    ok = all(v["head"] == want and len(v["h10"]) == 4 for v in got.values())
    row.check("validator-contract-selects-nodes-0-2-after-block-20", ok, got)


ROWS = {
    "I-CLIQUE": dict(engine="clique", genesis="genesis-clique4.json", sides="AABB", extra=[("A", 4)],
                     extra_validator=True, during=clique_during, after=clique_after),
    "I-IBFT": dict(engine="ibft", genesis="genesis-ibft4.json", sides="AABB", during=ibft_during),
    "I-QBFT": dict(engine="qbft", genesis="genesis-ibft2qbft4.json", sides="AABB", after=qbft_after),
    "I-QBFT-CONTRACT": dict(engine="qbft", genesis="genesis-qbft4contract.json", sides="AABB", after=contract_after),
    # audit 5: QBFT from block 0 with the load started as soon as the peers are up (within the
    # first 10 s round timer). The class of W-4: in QBFT a non-proposer restarts its round timer on
    # every new proposal request (Go qbft/core/request.go:52), so a first PRE-PREPARE lost at
    # start-up stalls the network for as long as the load lasts. I-QBFT starts in IBFT, which
    # does not do that, so it does not cover the class
    "I-QBFT-B1": dict(engine="qbft", genesis="genesis-qbft4.json", sides="AABB"),
}
CONTROL_SPECS = {
    # only nodes 0, 1 (side A) are signers; side B runs --mine but is never authorised
    "clique2-guard": dict(engine="clique", genesis="genesis-clique2.json", sides="AABB"),
}


# ---------------------------------------------------------------- raft

def raft_row(row):
    a = row.args
    sides = "AAB"
    cl = [row.node(s, i, "genesis-raft.json", "raft") for i, s in enumerate(sides)]
    learner = row.node("B", 3, "genesis-raft.json", "raft")
    for n in cl:
        n.s.static_peers = [m.enode() for m in cl]
        n.init()
    for n in cl:
        n.start()
    row.check("genesis-hash-equal", True, lib.check_genesis(cl))
    row.check("every-node-has-other-side-peer", True, lib.wait_peers(cl))
    txs = [json.loads(l) for l in open(os.path.join(lib.INPUTS, "txs-w5.jsonl"))]
    members = list(cl)
    threads, stats = send_load(row, members, txs, a.duration)

    def leader():
        for n in members:
            if n.alive():
                try:
                    if n.rpc().call("raft_role") == "minter":
                        return n
                except Exception:
                    pass
        return None

    # membership: learner joins, then is promoted
    time.sleep(a.duration * 0.2)
    ld = leader()
    rid = ld.rpc().call("raft_addLearner", learner.enode())
    row.event("raft_addLearner", leader=ld.name, raft_id=rid)
    learner.s.static_peers = [m.enode() for m in cl] + [learner.enode()]
    learner.s.raft_join_id = rid
    learner.init()
    learner.start()
    members.append(learner)
    time.sleep(10)
    ok = ld.rpc().call("raft_promoteToPeer", rid)
    row.event("raft_promoteToPeer", raft_id=rid, result=ok)
    roles = {}
    time.sleep(5)
    for n in members:
        roles[n.name] = n.rpc().call("raft_role")
    row.check("learner-promoted-to-verifier", roles.get(learner.name) == "verifier", roles)
    # leader kills until both sides have held leadership (bounded); each killed node restarts
    led = set()
    for attempt in range(8):
        time.sleep(a.duration * 0.08)
        ld = leader()
        if ld is None:
            continue
        led.add(ld.side)
        if led == {"A", "B"}:
            break
        h0 = max(n.head() for n in members if n.alive())
        ld.stop(kill=True)
        row.event("killed-leader", node=ld.name, side=ld.side, head=h0)
        t = time.time()
        while time.time() - t < 60 and leader() is None:
            time.sleep(1)
        nl = leader()
        row.event("new-leader", node=nl.name if nl else None, after_s=round(time.time() - t, 1))
        ld.start()
        row.event("restarted", node=ld.name)
    for t in threads:
        t.join()
    row.check("load-sent-without-errors", not stats["errors"], stats["errors"][:5])
    wait_mined(row, members, txs)
    target = min(n.head() for n in members)
    lib.wait_heads(members, target, 600)
    ids = {f"raftid:{i + 1:x}": n.side for i, n in enumerate(cl)}
    ids[f"raftid:{int(rid):x}"] = learner.side
    ref, rows = compare_and_attribute(row, members, "raft", target, a.min_sealed_raft, raft_ids=ids)
    tx_checks_raft(row, ref, txs)
    row.result_extra = {"heights": target + 1, "leaders_seen": sorted(led)}


def tx_checks_raft(row, view, txs):
    # raft makes no empty blocks, so only the status check applies
    want = {t["hash"].lower() for t in txs}
    status = {}
    for v in view.values():
        for rc in v.get("receipts", []):
            if isinstance(rc, dict) and rc.get("transactionHash"):
                status[rc["transactionHash"].lower()] = rc.get("status")
    missing = [x for x in want if x not in status]
    bad = [x for x in want if status.get(x) not in (None, "0x1")]
    row.check("all-load-txs-mined-status-1", not missing and not bad, {"txs": len(want), "missing": len(missing), "bad": len(bad)})


# ---------------------------------------------------------------- sync

def sync_row(row, mode):
    a = row.args
    # snap: a Go node serves snap/1 only for roots its snapshot tree still holds, so the source
    # keeps sealing (it is the chain's clique signer) and the pivot stays servable
    # fast (audit 5) needs the same: `geth import` persists only the head states, and fast sync
    # pivots at head-64, so a static source cannot serve the pivot state (Go+Go control: "trie node
    # ... failed with all peers")
    src = row.node("A", 0, "genesis-clique1-w4.json", "clique", validator=(mode in ("snap", "fast")), name="sourceA")
    syncer = row.node("B", 1, "genesis-clique1-w4.json", "clique", validator=False, name="syncB", syncmode=mode)
    src.init()
    t = time.time()
    src.import_chain(os.path.join(lib.INPUTS, "chain-w4.gen.rlp"))
    row.event("source-imported", seconds=round(time.time() - t, 1))
    helpers = []
    if a.control == "same-side-peer":
        hp = row.node("B", 2, "genesis-clique1-w4.json", "clique", validator=False, name="helperB")
        hp.init()
        hp.import_chain(os.path.join(lib.INPUTS, "chain-w4.gen.rlp"))
        helpers.append(hp)
    syncer.s.static_peers = [src.enode()] + [h.enode() for h in helpers]
    src.s.static_peers = []
    for h in helpers:
        h.s.static_peers = []
    syncer.init()
    for n in [src] + helpers:
        n.start()
    head = src.head()
    row.check("source-head>=3000", head >= 3000, head)
    t = time.time()
    syncer.start()
    lib.wait_heads([syncer], head, timeout=3600, stall=300 if mode == "full" else None)
    row.event("synced", seconds=round(time.time() - t, 1))
    ids = {n.s.pubkey: n for n in [src] + helpers}
    ps = [lib.peer_pubkey(p) for p in syncer.rpc().call("admin_peers")]
    names = [ids[p].name if p in ids else p for p in ps]
    row.check("syncer-peers-only-other-side", ps and all(p in ids and ids[p].side != syncer.side for p in ps), names)
    views = {}
    for n in (src, syncer):
        views[n.name], raw = lib.collect(n, head)
    h, d = lib.compare_heights(views)
    row.check("same-hash-root-receipts-at-every-height", h is None, d)
    rows = lib.headertool("clique", raw, row.workdir)
    row.check("header-hash-rebuilt-from-json(go-oracle-code)", all(x[1] for x in rows) and len(rows) == head + 1, {"headers": len(rows)})
    if mode in ("snap", "fast"):
        head_now = min(src.head(), syncer.head())
        lib.wait_heads([syncer], head_now, 300)
    k = lib.keys()
    reads = {}
    for n in (src, syncer):
        r = n.rpc()
        at = hex(head_now) if mode in ("snap", "fast") else "latest"
        calls = [("eth_getProof", [k["counter"], [], at]), ("eth_getProof", [k["heavy"], [], at])]
        calls += [("eth_getBalance", [s["address"], at]) for s in k["senders"]]
        calls += [("eth_call", [{"to": k["counter"], "data": "0x" + s["address"][2:].lower().rjust(64, "0")}, at]) for s in k["senders"]]
        reads[n.name] = r.batch(calls)
    same = reads[src.name] == reads[syncer.name] and not any(isinstance(x, dict) and "error" in x and len(x) == 1 for x in reads[syncer.name])
    row.check("head-state-readable-and-equal(proofs,balances,calls)", same, {"n_reads": len(reads[src.name])})
    # audit 5, anti-vacuity of the sync mode: the syncer runs with --gcmode archive, so a node
    # that full-syncs holds the state of every block (I-SYNC-FULL checks that: the discriminator
    # is not vacuous), while a fast or snap synced node has no state below its pivot (head-64).
    # (The source does not hold it either: `geth import` persists only the head states.) A
    # fast/snap syncer that silently full-syncs therefore fails here.
    probe = [("eth_getBalance", [s["address"], hex(1000)]) for s in k["senders"][:3]]
    rn = syncer.rpc().batch(probe)
    has = [not (isinstance(x, dict) and "error" in x) for x in rn]
    if mode in ("fast", "snap"):
        row.check(f"syncer-used-{mode}-sync(no-state-at-1000-on-archive-syncer)", not any(has), {"syncer": rn[:1]})
    else:
        row.check("full-syncer-has-state-at-1000(archive)", all(has), {"syncer": rn[:1]})
    # CRITERIA §5.2: when the syncing node is the Go oracle, Go's `snapshot verify-state` on its
    # synced datadir (a copy, after a clean stop) must succeed
    if os.path.realpath(syncer.s.bin) == os.path.realpath(lib.GO_GETH):
        syncer.stop()
        vdir = syncer.s.datadir + "-verify"
        shutil.copytree(syncer.s.datadir, vdir)
        t = time.time()
        p = subprocess.run([lib.GO_GETH, "--datadir", vdir, "--nousb", "snapshot", "verify-state"],
                           stdout=subprocess.PIPE, stderr=subprocess.STDOUT, timeout=1800)
        out = p.stdout.decode(errors="replace")
        with open(os.path.join(row.workdir, "verify-state.log"), "w") as f:
            f.write(out)
        row.check("go-syncer-snapshot-verify-state", p.returncode == 0 and "Verified the state" in out,
                  {"rc": p.returncode, "seconds": round(time.time() - t, 1), "tail": out.strip().splitlines()[-2:]})
        shutil.rmtree(vdir, ignore_errors=True)
    row.result_extra = {"heights": head + 1}


# ---------------------------------------------------------------- private transactions

def wait_receipt(rpc, h, timeout=120):
    t = time.time()
    while time.time() - t < timeout:
        r = rpc.call("eth_getTransactionReceipt", h)
        if r:
            return r
        time.sleep(0.5)
    raise HarnessFail(f"no receipt for {h}")


def norm_ptm_log(path, mine, peer, extra_keys=()):
    out = []
    if not os.path.exists(path):
        return out
    for line in open(path):
        r = json.loads(line)
        p = r["path"]
        b = r["body"]
        for k, rep in [(mine, "SELF"), (peer, "PEER")] + [(x, f"K{i}") for i, x in enumerate(extra_keys)]:
            p = p.replace(k, rep).replace(k.replace("/", "%2F").replace("+", "%2B").replace("=", "%3D"), rep)
            b = b.replace(k, rep)
        if p.startswith("/transaction/"):
            p = "/transaction/TXKEY" + ("/" + p.split("/")[-1] if p.count("/") > 2 else "")
        try:
            bj = json.loads(b) if b else None
            if isinstance(bj, dict):
                for f in ("hash", "affectedContractTransactions", "execHash"):
                    if f in bj:
                        bj[f] = "X" if bj[f] else bj[f]
                # privacy marker flow: the payload is the signed inner tx as JSON; fields that
                # depend on the sender's key, the PTM key or the contract address are masked
                try:
                    inner = json.loads(base64.b64decode(bj.get("payload") or ""))
                    if isinstance(inner, dict) and "hash" in inner:
                        for f in ("input", "r", "s", "v", "hash"):
                            inner[f] = "X"
                        if inner.get("to"):
                            inner["to"] = "ADDR"
                        bj["payload"] = inner
                except (ValueError, TypeError):
                    pass
            b = json.dumps(bj, sort_keys=True)
        except ValueError:
            pass
        out.append(f"{r['method']} {p} {b}")
    return sorted(out)


def priv_row(row, mps):
    a = row.args
    gen = "genesis-qbft2-mps.json" if mps else "genesis-qbft2-private.json"
    ports = [lib.free_port() for _ in range(3)]
    if mps:
        groups = lambda names, ks: json.dumps([{"type": "RESIDENT", "name": nm, "privacyGroupId": __import__("base64").b64encode(nm.encode()).decode(),
                                                "description": "", "from": "", "members": [k]} for nm, k in zip(names, ks)])
        specs = [f"n0:{ports[0]}:{PTM_KEYS[0]},{PTM_KEYS[3]}:" + groups(["A1", "A2"], [PTM_KEYS[0], PTM_KEYS[3]]),
                 f"n1:{ports[1]}:{PTM_KEYS[1]},{PTM_KEYS[4]}:" + groups(["B1", "B2"], [PTM_KEYS[1], PTM_KEYS[4]]),
                 f"n2:{ports[2]}:{PTM_KEYS[2]}:" + groups(["C1"], [PTM_KEYS[2]])]
    else:
        specs = [f"n{i}:{ports[i]}:{PTM_KEYS[i]}" for i in range(3)]
    ptmdir = os.path.join(row.workdir, "ptm")
    argv = [sys.executable, os.path.join(lib.HERE, "ptm_multi.py"), "--log-dir", ptmdir,
            "--dump", os.path.join(row.workdir, "ptm-store.json")]
    for s in specs:
        argv += ["--node", s]
    lib.start_aux(argv, "ptm", os.path.join(row.workdir, "ptm.log"))
    time.sleep(1)
    n0 = row.node("A", 0, gen, "qbft", ptm_url=f"http://127.0.0.1:{ports[0]}", unlock=True)
    n1 = row.node("B", 1, gen, "qbft", ptm_url=f"http://127.0.0.1:{ports[1]}", unlock=True)
    n2 = row.node("A", 2, gen, "qbft", validator=False, ptm_url=f"http://127.0.0.1:{ports[2]}", name="n2A-nonparty")
    nodes = [n0, n1, n2]
    for n in nodes:
        n.s.static_peers = [m.enode() for m in nodes if m is not n]
        n.init()
    for n in nodes:
        n.start()
    row.check("genesis-hash-equal", True, lib.check_genesis(nodes))
    row.check("every-node-has-other-side-peer", True, lib.wait_peers(nodes))
    sent = []

    def send(node, path, args):
        base = {"from": node.s.address, "gas": "0x40000", "gasPrice": "0x0"}
        base.update(args)
        r = node.rpc(path)
        h = r.call("personal_sendTransaction", base, PASSWORD)
        wait_receipt(r, h)
        sent.append({"node": node.name, "path": path, "hash": h, "args": {k: v for k, v in args.items() if k != "data"}})
        return h

    def contract_of(node, path, h):
        rc = node.rpc(path).call("eth_getTransactionReceipt", h)
        return rc and rc.get("contractAddress")

    contracts = []   # (address, [(node, psi-path)] that must see it, [(node, path)] that must not)
    if not mps:
        P = "/"
        for flag in (0, 1, 3):
            for (frm, to_key, tag) in ((n0, PTM_KEYS[1], "A"), (n1, PTM_KEYS[0], "B")):
                h = send(frm, P, {"data": COUNTER_INIT, "privateFor": [to_key], "privacyFlag": flag})
                c = contract_of(frm, P, h)
                contracts.append({"addr": c, "flag": flag, "deployer": frm, "peer_key": to_key, "see": [(n0, P), (n1, P)], "not": [(n2, P)]})
        for c in contracts:
            for frm, key in ((n0, PTM_KEYS[1]), (n1, PTM_KEYS[0])):
                send(frm, P, {"to": c["addr"], "data": "0x01", "privateFor": [key], "privacyFlag": c["flag"]})
        row.event("phase1-private-txs", n=len(sent))
        # phase 2: privacy marker transactions (restart with the marker flag)
        for n in nodes:
            n.stop()
            n.s.privacy_marker = True
            n.start()
        lib.wait_peers(nodes)
        pmt = []
        for (frm, key) in ((n0, PTM_KEYS[1]), (n1, PTM_KEYS[0])):
            h = send(frm, P, {"data": COUNTER_INIT, "privateFor": [key]})
            pmt.append((frm, h))
            inner = frm.rpc().call("eth_getPrivateTransactionByHash", h)
            if inner is None:
                raise HarnessFail(f"{frm.name}: no private tx behind marker {h}")
            rc = frm.rpc().call("eth_getPrivateTransactionReceipt", h)
            contracts.append({"addr": rc and rc.get("contractAddress"), "flag": 0, "deployer": frm, "peer_key": key,
                              "see": [(n0, P), (n1, P)], "not": [(n2, P)]})
            send(frm, P, {"to": contracts[-1]["addr"], "data": "0x01", "privateFor": [key]})
        got = {}
        for frm, h in pmt:
            got[h] = {}
            for n in nodes:
                vals = []
                for m in ("eth_getPrivateTransactionByHash", "eth_getPrivateTransactionReceipt"):
                    rr = n.rpc().raw(m, [h])
                    vals.append(rr.get("result") if "error" not in rr else None)
                got[h][n.name] = vals
        ok = all(v[n0.name] == v[n1.name] and v[n0.name][0] is not None and v[n2.name][0] is None for v in got.values())
        row.check("pmt-inner-tx-and-receipt-equal-on-parties,absent-on-nonparty", ok,
                  {h: {k: (x[0] or {}).get("hash") for k, x in v.items()} for h, v in got.items()})
        pairs = [((n0, P), (n1, P))]
    else:
        A1, A2, B1, B2 = "/?PSI=A1", "/?PSI=A2", "/?PSI=B1", "/?PSI=B2"
        K = {"A1": PTM_KEYS[0], "A2": PTM_KEYS[3], "B1": PTM_KEYS[1], "B2": PTM_KEYS[4]}
        ops = [(n0, A1, "A1", ["B1"]), (n1, B2, "B2", ["A2"]), (n0, A2, "A2", ["B2"]), (n0, A1, "A1", ["A2", "B1", "B2"])]
        where = {"A1": (n0, A1), "A2": (n0, A2), "B1": (n1, B1), "B2": (n1, B2)}
        for frm, path, fk, tos in ops:
            h = send(frm, path, {"data": COUNTER_INIT, "privateFrom": K[fk], "privateFor": [K[t] for t in tos]})
            c = contract_of(frm, path, h)
            vis = [fk] + tos
            contracts.append({"addr": c, "see": [where[x] for x in vis], "not": [where[x] for x in where if x not in vis] + [(n2, "/?PSI=C1")]})
            send(frm, path, {"to": c, "data": "0x01", "privateFrom": K[fk], "privateFor": [K[t] for t in tos]})
        pairs = [((n0, A1), (n1, B1)), ((n0, A2), (n1, B2))]
    # let the chain reach 60 blocks (the sealed-blocks guard needs both validators' blocks),
    # wait for every node to have the head, then compare
    lib.wait_heads(nodes, 60, 300)
    target = min(n.head() for n in nodes)
    lib.wait_heads(nodes, target, 300)
    compare_and_attribute(row, nodes, "qbft", target, a.min_sealed_priv, receipt_nodes=[] if mps else [n0, n1])
    # private state: code + counter reads, visible exactly where they must be, equal across nodes
    k0, k1 = n0.s.address, n1.s.address
    vis_ok, detail = True, []
    for c in contracts:
        seen = []
        for node, path in c["see"]:
            r = node.rpc(path)
            code = r.call("eth_getCode", c["addr"], "latest")
            vals = [r.call("eth_call", {"to": c["addr"], "data": "0x" + x[2:].lower().rjust(64, "0")}, "latest") for x in (k0, k1)]
            seen.append((code, vals))
        hidden = [node.rpc(path).call("eth_getCode", c["addr"], "latest") for node, path in c["not"]]
        ok = len({json.dumps(s) for s in seen}) == 1 and seen[0][0] not in ("0x", None) and all(h == "0x" for h in hidden)
        vis_ok &= ok
        detail.append({"addr": c["addr"], "ok": ok, "reads": seen[0][1] if seen else None})
    row.check("private-state-equal-on-parties,absent-elsewhere", vis_ok and contracts, detail)
    # per-height private state roots of mirrored party pairs
    diffs = []
    for (na, pa), (nb, pb) in pairs:
        ra = na.rpc(pa).batch([("debug_privateStateRoot", [hex(h)]) for h in range(target + 1)])
        rb = nb.rpc(pb).batch([("debug_privateStateRoot", [hex(h)]) for h in range(target + 1)])
        first = next((h for h in range(target + 1) if ra[h] != rb[h] or (isinstance(ra[h], dict))), None)
        if first is not None:
            diffs.append({"pair": [na.name + pa, nb.name + pb], "height": first, "a": ra[first], "b": rb[first]})
    row.check("private-state-root-equal-at-every-height(party pairs)", not diffs, diffs or {"heights": target + 1, "pairs": len(pairs)})
    # PTM requests: the two party nodes' request multisets after key normalisation
    if not mps:
        la = norm_ptm_log(os.path.join(ptmdir, "n0.jsonl"), PTM_KEYS[0], PTM_KEYS[1], PTM_KEYS[2:])
        lb = norm_ptm_log(os.path.join(ptmdir, "n1.jsonl"), PTM_KEYS[1], PTM_KEYS[0], PTM_KEYS[2:])
        only_a = sorted(set(la) - set(lb))[:5]
        only_b = sorted(set(lb) - set(la))[:5]
        row.check("ptm-request-multisets-equal(mirrored ops)", la == lb and la, {"n0": len(la), "n1": len(lb), "only_n0": only_a, "only_n1": only_b})
    row.result_extra = {"heights": target + 1, "private_txs": len(sent), "contracts": [c["addr"] for c in contracts]}


def qlight_row(row):
    """Side A: a QBFT validator that is a qlight server with a mock PTM. Side B: a qlight client of
    it (PSI "private"). Public load is sent to both (the client forwards to its server); private
    contracts are deployed on the server. The client must follow the server's chain and hold the
    same private state for its PSI."""
    a = row.args
    gen = "genesis-qbft1.json"
    port = lib.free_port()
    ptmdir = os.path.join(row.workdir, "ptm")
    lib.start_aux([sys.executable, os.path.join(lib.HERE, "ptm_multi.py"), "--log-dir", ptmdir,
                   "--node", f"srv:{port}:{PTM_KEYS[0]}"], "ptm", os.path.join(row.workdir, "ptm.log"))
    time.sleep(1)
    srv = row.node("A", 0, gen, "qbft", ptm_url=f"http://127.0.0.1:{port}", unlock=True, name="serverA",
                   api_extra=",qlight")
    srv.s.qlight_server_port = lib.free_port()
    cli = row.node("B", 1, gen, "qbft", validator=False, name="clientB", api_extra=",qlight")
    qenode = f"enode://{srv.s.pubkey}@127.0.0.1:{srv.s.qlight_server_port}?discport=0"
    cli.s.qlight_client = {"server_enode": qenode, "server_rpc": f"http://127.0.0.1:{srv.s.http_port}", "psi": "private"}
    nodes = [srv, cli]
    for n in nodes:
        n.init()
    for n in nodes:
        n.start()
    row.check("genesis-hash-equal", True, lib.check_genesis(nodes))
    deadline, peers = time.time() + 90, []
    while time.time() < deadline:
        peers = [lib.peer_pubkey(p) for p in cli.rpc().call("admin_peers")]
        if srv.s.pubkey in peers:
            break
        time.sleep(1)
    row.check("client-peers-only-server", peers == [srv.s.pubkey], peers)
    if peers != [srv.s.pubkey]:
        raise HarnessFail("qlight client never connected to its server")
    # private contracts from the server (its PSI is a party), plus one call each
    contracts = []
    # genesis-qbft1 has no privacy enhancements: standard private (flag 0) only
    for flag_args in ({"privateFor": [PTM_KEYS[1]]}, {"privateFor": [PTM_KEYS[2]]}):
        base = {"from": srv.s.address, "gas": "0x40000", "gasPrice": "0x0", "data": COUNTER_INIT}
        base.update(flag_args)
        h = srv.rpc().call("personal_sendTransaction", base, PASSWORD)
        rc = wait_receipt(srv.rpc(), h)
        c = rc.get("contractAddress")
        call = dict(base, to=c, data="0x01")
        wait_receipt(srv.rpc(), srv.rpc().call("personal_sendTransaction", call, PASSWORD))
        contracts.append(c)
    txs = [json.loads(l) for l in open(os.path.join(lib.INPUTS, "txs-w5.jsonl"))]
    threads, stats = send_load(row, nodes, txs, a.duration)
    for t in threads:
        t.join()
    row.check("load-sent-without-errors", not stats["errors"], stats["errors"][:5])
    wait_mined(row, nodes, txs)
    target = srv.head()
    lib.wait_heads([cli], target, 300)
    ref, rows = compare_and_attribute(row, nodes, "qbft", target, 0)
    sealers = {x[2].lower() for x in rows if x[0] > 0}
    row.check("every-block-sealed-by-the-server", sealers == {srv.s.address.lower()}, sorted(sealers)[:3])
    tx_checks(row, ref, txs)
    detail, ok = [], True
    for c in contracts:
        reads = []
        for n in nodes:
            r = n.rpc()
            reads.append((r.call("eth_getCode", c, "latest"),
                          r.call("eth_call", {"to": c, "data": "0x" + srv.s.address[2:].lower().rjust(64, "0")}, "latest")))
        good = reads[0] == reads[1] and reads[0][0] not in ("0x", None)
        ok &= good
        detail.append({"addr": c, "ok": good, "server": reads[0][1], "client": reads[1][1]})
    row.check("client-private-state-equal-to-server(psi private)", ok and bool(contracts), detail)
    ra = srv.rpc().batch([("debug_privateStateRoot", [hex(h)]) for h in range(target + 1)])
    rb = cli.rpc().batch([("debug_privateStateRoot", [hex(h)]) for h in range(target + 1)])
    first = next((h for h in range(target + 1) if ra[h] != rb[h] or isinstance(ra[h], dict)), None)
    row.check("private-state-root-equal-at-every-height(server,client)", first is None,
              {"heights": target + 1} if first is None else {"height": first, "server": ra[first], "client": rb[first]})


def guard_row(row):
    """CRITERIA §5.3 broken-peer guard, with a referee. Side A must be the broken peer (e.g. the
    ADD-gas mutant), side B the implementation under test. A is the only clique signer of a
    fresh chain and seals W5 load, so its blocks that execute ADD carry state roots that a correct
    node does not compute. A fresh B node and a fresh Go referee then full-sync from A alone.
    A correct B stops where the referee stops (the parent of the first bad block); one that
    accepts blocks without validating runs on to A's head. PASS iff:
    - the referee stops below A's head (the guard is live), and
    - B's head hash equals the referee's head hash."""
    a = row.args
    gen = "genesis-clique1-w4.json"
    bad = row.node("A", 0, gen, "clique", validator=True, name="brokenA")
    bad.init()
    bad.start()
    txs = [json.loads(l) for l in open(os.path.join(lib.INPUTS, "txs-w5.jsonl"))][:1200]
    threads, stats = send_load(row, [bad], txs, min(a.duration, 60))
    for t in threads:
        t.join()
    wait_mined(row, [bad], txs)
    head_bad = bad.head()
    row.event("broken-peer-sealed", head=head_bad)
    ref_impl = lib.Impl("R", lib.GO_GETH, os.path.join(lib.HERE, "adapters", "go.py"))
    ref_impl.name = "go-referee"
    row.impls["R"] = ref_impl
    cand = row.node("B", 1, gen, "clique", validator=False, name="candB")
    ref = row.node("R", 2, gen, "clique", validator=False, name="refereeR")
    for n in (cand, ref):
        n.s.static_peers = [bad.enode()]
        n.init()
        n.start()
    # both followers stop moving: at the parent of the first bad block, or at A's head
    try:
        lib.wait_heads([cand, ref], head_bad, timeout=600, stall=60)
    except HarnessFail:
        pass
    hc, hr = cand.head(), ref.head()
    bc = cand.rpc().call("eth_getBlockByNumber", hex(hc), False)
    br = ref.rpc().call("eth_getBlockByNumber", hex(hr), False)
    row.check("referee-rejects-broken-peer(guard is live)", hr < head_bad, {"broken_head": head_bad, "referee_head": hr})
    row.check("candidate-stops-where-go-stops", hc == hr and bc["hash"] == br["hash"],
              {"candidate": [hc, bc["hash"]], "referee": [hr, br["hash"]], "broken_head": head_bad})


# ---------------------------------------------------------------- main

def _interrupt(signum, frame):
    raise KeyboardInterrupt(f"signal {signum}")


def loadavg():
    try:
        return [round(x, 2) for x in os.getloadavg()]
    except OSError:
        return None


def main():
    # background launches ignore SIGINT; make INT and TERM always end the run through cleanup()
    import signal
    signal.signal(signal.SIGINT, _interrupt)
    signal.signal(signal.SIGTERM, _interrupt)
    load_start = loadavg()
    ap = argparse.ArgumentParser()
    ap.add_argument("--row", required=True)
    ap.add_argument("--a", required=True)
    ap.add_argument("--b", required=True)
    ap.add_argument("--duration", type=float, default=600)
    ap.add_argument("--min-sealed", type=int, default=None)
    ap.add_argument("--control")
    ap.add_argument("--no-joiners", action="store_true")
    ap.add_argument("--workdir")
    ap.add_argument("--out")
    ap.add_argument("--keep", action="store_true", help="keep the workdir (default: removed on PASS)")
    a = ap.parse_args()
    # guard floors scale with the run length: 100 sealed blocks per side for the 600 s rows
    a.min_sealed = a.min_sealed if a.min_sealed is not None else max(10, int(100 * a.duration / 600))
    a.min_sealed_raft = 20
    a.min_sealed_priv = 20
    impls = {}
    for side, spec in (("A", a.a), ("B", a.b)):
        label, rest = spec.split("=", 1)
        binary, _, adapter = rest.partition(":")
        impls[side] = Impl(side, binary, adapter or os.path.join(lib.HERE, "adapters", "go.py"))
        impls[side].name = label
    a.workdir = a.workdir or os.path.join(lib.SCRATCH, "interop-runs", f"{a.row}-{a.control or 'run'}-{time.strftime('%Y%m%d-%H%M%S')}")
    os.makedirs(a.workdir, exist_ok=True)
    row = Row(a, impls)
    error = None
    try:
        if a.control == "clique2-guard":
            consensus_row(row, CONTROL_SPECS["clique2-guard"])
        elif a.row in ROWS:
            consensus_row(row, ROWS[a.row])
        elif a.row == "I-RAFT":
            raft_row(row)
        elif a.row == "I-SYNC-FULL":
            sync_row(row, "full")
        elif a.row == "I-SYNC-SNAP":
            sync_row(row, "snap")
        elif a.row == "I-SYNC-FAST":
            sync_row(row, "fast")
        elif a.row == "I-PRIV":
            priv_row(row, mps=False)
        elif a.row == "I-MPS":
            priv_row(row, mps=True)
        elif a.row == "I-QLIGHT":
            qlight_row(row)
        elif a.row == "I-GUARD":
            guard_row(row)
        else:
            raise SystemExit(f"unknown row {a.row}")
    except HarnessFail as e:
        error = str(e)
        row.check("harness-step", False, error)
    except (Exception, KeyboardInterrupt) as e:
        error = traceback.format_exc()
        row.check("harness-step", False, error[-2000:])
    finally:
        lib.cleanup()
    verdict = "PASS" if row.checks and all(c["pass"] for c in row.checks.values()) else "FAIL"
    import hashlib
    hsrc = hashlib.sha256()
    for f in ("run.py", "lib.py", "ptm_multi.py"):
        hsrc.update(open(os.path.join(lib.HERE, f), "rb").read())
    doc = {"row": a.row, "control": a.control, "verdict": verdict, "duration_param": a.duration,
           "harness_sha256": hsrc.hexdigest(),
           "min_sealed": a.min_sealed, "runtime_s": round(time.time() - row.t0, 1),
           "impls": {s: dict(i.describe(), name=i.name) for s, i in impls.items()},
           "checks": row.checks, "events": row.events, "workdir": a.workdir,
           "extra": getattr(row, "result_extra", None), "date": time.strftime("%Y-%m-%d %H:%M:%S"),
           # host 1/5/15-minute load averages when the row started and ended (timing rows are
           # only judged at a load the Go/Go control also passed at)
           "loadavg_start": load_start, "loadavg_end": loadavg()}
    out = a.out or a.workdir.rstrip("/") + ".json"
    with open(out, "w") as f:
        json.dump(doc, f, indent=1, sort_keys=True)
    log(f"{a.row} {a.control or ''}: {verdict} in {doc['runtime_s']}s load {load_start} -> {doc['loadavg_end']} -> {out}")
    if verdict == "PASS" and not a.keep:
        shutil.rmtree(a.workdir, ignore_errors=True)
    sys.exit(0 if verdict == "PASS" else 1)


if __name__ == "__main__":
    main()
