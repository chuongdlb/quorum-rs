#!/usr/bin/env python3
"""After a stage-1 run: round>0 blocks by proposer kind, and round changes one node entered alone.

usage: lone_rounds.py WORK RPC_URL
  WORK     the run's directory (stage1.json, <node>-<n>-<impl>.log per container start)
  RPC_URL  a node serving the finished chain (e.g. a Go node started offline on a copy of a kept volume)

Windows (from stage1.json): `control` = from the production-state Go->Go swap of validator-1 to the
Go->Rust swap; `mixed` = from the Go->Rust swap to the first kill.
A round entered by a validator = a `start new round` log line with next.round=r>0 next.seq=s (Go and
Rust log the same fields). It is `lone` when no other validator entered (s, r), `followed` when at
least two others did (with itself a quorum of 3 of 4). Node 2 is not a validator; its lines are left out.
"""
import json
import os
import re
import sys
import urllib.request

sys.path.insert(0, os.path.dirname(os.path.abspath(__file__)))
WORK, RPC = sys.argv[1], sys.argv[2]
res = json.load(open(os.path.join(WORK, "stage1.json")))
VALIDATOR_NODES = {"goquorum-node-validator-1", "goquorum-node-validator-3", "goquorum-node-validator-4", "goquorum-node-validator-5"}
RE = re.compile(r"start new round.*?next\.round=(\d+).*?next\.seq=(\d+)")


def rpc(method, *params):
    body = json.dumps({"jsonrpc": "2.0", "id": 1, "method": method, "params": list(params)}).encode()
    req = urllib.request.Request(RPC, data=body, headers={"Content-Type": "application/json"})
    with urllib.request.urlopen(req, timeout=30) as r:
        return json.loads(r.read())["result"]


def qbft_round(extra_hex):
    import rehearse  # noqa: E402  (rlp_dec; importing needs WORK/KEYS in the environment)
    return rehearse.qbft_round(extra_hex)


def windows():
    ev = {e["label"]: e for e in res["events"]}
    ctl = ev.get("validator-1 go->go (control)")
    gr = ev.get("validator-1 go->rust")
    kills = res["measure"].get("kills") or []
    first_kill = min((k["trigger"] for k in kills if "trigger" in k), default=None)
    w = {}
    if ctl and gr:
        w["control"] = (ctl["head_before"] + 1, gr["head_before"])
    if gr:
        w["mixed"] = (gr["head_before"] + 1, first_kill or gr["agree_upto"])
    return w


def production_start():
    """mtime floor: the control networks' logs are written when those networks stop, before the
    production-state network comes up (sequence numbers restart in every network)"""
    import time as _t
    for line in open(os.path.join(WORK, "events.log")):
        if "check production-state/go-network-rpc-up" in line:
            hh, mm, ss = map(int, line[:8].split(":"))
            st = os.stat(os.path.join(WORK, "events.log"))
            base = _t.localtime(st.st_mtime)
            t = _t.mktime((base.tm_year, base.tm_mon, base.tm_mday, hh, mm, ss, 0, 0, -1))
            return t if t <= st.st_mtime else t - 86400
    return 0


def entered():
    """{(seq, round): {node: impl}} from every saved container log of the production-state network"""
    out = {}
    floor = production_start()
    for f in sorted(os.listdir(WORK)):
        m = re.match(r"(goquorum-node-validator-\d)-\d+-(go|rust)\.log$", f)
        if not m or m.group(1) not in VALIDATOR_NODES or os.stat(os.path.join(WORK, f)).st_mtime < floor:
            continue
        for line in open(os.path.join(WORK, f), errors="replace"):
            if "start new round" not in line:
                continue
            g = RE.search(line)
            if g and int(g.group(1)) > 0:
                out.setdefault((int(g.group(2)), int(g.group(1))), {})[m.group(1)] = m.group(2)
    return out


def main():
    ent = entered()
    w = windows()
    report = {"windows": w}
    for name, (a, b) in w.items():
        blocks = []
        for x in range(a, b + 1):
            blk = rpc("eth_getBlockByNumber", hex(x), False)
            blocks.append((x, qbft_round(blk["extraData"]), blk["miner"].lower()))
        impl_at = {}   # proposer address -> impl in this window (validator-1 is Rust in `mixed`)
        rust_addr = res["validator_orders"]["checksummed"][0].lower() if name == "mixed" else None
        by_kind = {}
        for x, r, m in blocks:
            if r:
                k = "rust" if m == rust_addr else "go"
                by_kind.setdefault(k, []).append((x, r))
        lone, followed, partial = {}, {}, {}
        for (seq, r), who in ent.items():
            if not a <= seq <= b:
                continue
            for node, impl in who.items():
                others = len(who) - 1
                bucket = lone if others == 0 else followed if others >= 2 else partial
                bucket.setdefault(f"{node} ({impl})", []).append((seq, r))
        report[name] = {"blocks": len(blocks), "round_gt0_blocks_by_proposer_kind": by_kind,
                        "rounds_entered_alone": lone, "rounds_followed_by_a_quorum": {k: len(v) for k, v in followed.items()},
                        "rounds_with_one_other": partial}
        print(f"== {name}: blocks {a}..{b} ({len(blocks)})")
        print("   round>0 blocks by proposer kind:", {k: len(v) for k, v in by_kind.items()}, by_kind)
        print("   rounds entered alone (node, impl):", {k: len(v) for k, v in lone.items()}, lone)
        print("   rounds with exactly one other node:", {k: len(v) for k, v in partial.items()})
        print("   rounds followed by a quorum:", report[name]["rounds_followed_by_a_quorum"])
    json.dump(report, open(os.path.join(WORK, "lone_rounds.json"), "w"), indent=1)


if __name__ == "__main__":
    main()
