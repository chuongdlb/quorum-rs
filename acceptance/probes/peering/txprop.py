#!/usr/bin/env python3
"""Transaction propagation between a Go node and a candidate node, both ways (audit 4, B).

Chain: genesis-clique1-w4 with privacyPrecompileBlock 0 (period 1, signer node0). Node A seals
live blocks for a few seconds (miner_start ... miner_stop; starting the miner also marks A's
handler as accepting transactions). B then starts fresh, with A as its only static peer, and
full-syncs. Go's doSync marks B as accepting transactions only if the synced head is less than
a month old, which is why the blocks are sealed live. After that neither node seals, so a
transaction sent to one node can only reach the other through the eth protocol. Each node has
its own mock PTM and the sender node0 unlocked. Each transaction must have a hash not seen
before in the run, so that a send that reuses a nonce cannot count as an arrival.

Phase "stale": A imports the 30 blocks of forkgen chain a (old timestamps) and runs
miner_start then miner_stop at once; B syncs that chain. Go's B does not accept transactions
then (the head is older than a month), so a public transfer sent to A must NOT arrive at B.
This phase is recorded as observed and compared with the Go+Go control; it does not decide
the pass.

Phase "plain" (no --privacymarker.enable), sent alternately to A and to B, each one sent only
after the previous one has arrived on the other node:
  - a public value transfer;
  - a private deploy (privateFor KEY_C, so the public tx carries the PTM hash, v=37/38).
Phase "pmt": fresh nodes, both with --privacymarker.enable:
  - a private deploy, so the public tx is a privacy marker transaction to the precompile.
For every transaction, the other node must return it from eth_getTransactionByHash within 30 s,
with the same raw fields (from, to, nonce, input, v, r, s). A transaction that arrives nowhere
fails the row.

The roles are run twice per phase: A=Go, B=candidate and A=candidate, B=Go.
Control: --cand go=GOBIN.

Usage: txprop.py --cand LABEL=GETH --out DIR
"""
import argparse
import json
import os
import shutil
import subprocess
import sys
import time

HERE = os.path.dirname(os.path.abspath(__file__))
ACC = os.path.dirname(os.path.dirname(HERE))
sys.path.insert(0, HERE)
from peering import GO, IN, FORK, N, rpc, free_port  # noqa: E402

KEYS_A = "BULeR8JyUWhiuuCMU/HLA0Q5pzkYT+cHII3ZKBey3Bo="
KEY_C = "1iTZde/ndBHvzhcl7V68x44Vx7pl8nwx9LqnM/AfJUg="
CODE = "0x602a60005560078060106000396000f360003560005500"
FIELDS = ("from", "to", "nonce", "input", "v", "r", "s", "value", "gas", "gasPrice")


class Ptm:
    def __init__(self, work, name):
        self.port = free_port()
        log = os.path.join(work, name + "-ptm.log")
        self.p = subprocess.Popen([sys.executable, os.path.join(ACC, "compat", "mock_ptm.py"), "--port", str(self.port),
                                   "--store", os.path.join(work, name + "-ptm.json"), "--log", log, "--keys", KEYS_A],
                                  stdout=subprocess.DEVNULL, stderr=open(log + ".err", "a"), start_new_session=True)
        time.sleep(1.0)
        self.url = f"http://127.0.0.1:{self.port}"

    def stop(self):
        os.killpg(self.p.pid, 15)
        self.p.wait()


def genesis(work):
    g = json.load(open(os.path.join(IN, "genesis-clique1-w4.json")))
    g["config"]["privacyPrecompileBlock"] = 0
    p = os.path.join(work, "genesis.json")
    json.dump(g, open(p, "w"))
    return p


def wait_tx(n, h, t=30):
    end = time.time() + t
    while time.time() < end:
        r = rpc(n.http, "eth_getTransactionByHash", h).get("result")
        if r:
            return r
        time.sleep(0.5)
    return None


def wait_unlocked(n, addr, t=60):
    """the node unlocks --unlock accounts after its RPC is up; a miner started before that fails
    to seal (Go: "authentication needed") and does not retry"""
    end = time.time() + t
    while time.time() < end:
        r = rpc(n.http, "personal_listWallets")
        if "error" in r:
            time.sleep(10)
            return "no personal_listWallets; slept 10 s"
        if any(w.get("status") == "Unlocked" and any(a.get("address", "").lower() == addr.lower() for a in w.get("accounts", []))
               for w in r.get("result") or []):
            return "unlocked"
        time.sleep(0.5)
    return "timeout"


def run(work, a_bin, b_bin, marker, stale=False):
    os.makedirs(work, exist_ok=True)
    gen = genesis(work)
    sender = json.load(open(os.path.join(IN, "keys.json")))["nodes"][0]["address"]
    pw = open(os.path.join(IN, "password.txt")).read().strip()
    ptms = [Ptm(work, "A"), Ptm(work, "B")]
    a = N("A", a_bin, work, 0, gen)
    b = N("B", b_bin, work, 1, gen)
    out = {"a": a_bin, "b": b_bin, "marker": marker, "txs": []}
    for n in (a, b):
        n.init()
    common = ["--allow-insecure-unlock", "--keystore", os.path.join(IN, "keystore"), "--unlock", sender,
              "--password", os.path.join(IN, "password.txt"), "--miner.etherbase", sender, "--ptm.timeout", "5",
              "--http.api", "eth,admin,debug,net,txpool,miner,personal"]
    if marker:
        common.append("--privacymarker.enable")
    env_old = os.environ.pop("PRIVATE_CONFIG", None)
    try:
        a.start(extra=common + ["--ptm.url", ptms[0].url])
        out["a_unlock"] = wait_unlocked(a, sender)
        if stale:
            out["import_a"] = rpc(a.http, "admin_importChain", os.path.join(FORK, "a.rlp")).get("result")
            out["a_miner_start"] = rpc(a.http, "miner_start", 1)
            out["a_miner_stop"] = rpc(a.http, "miner_stop")
        else:
            out["a_miner_start"] = rpc(a.http, "miner_start", 1)
            end = time.time() + 60
            while time.time() < end and a.head()[0] < 5:
                time.sleep(0.5)
            out["a_miner_stop"] = rpc(a.http, "miner_stop")
        time.sleep(3)
        b.start(static=[a.enode()], extra=common + ["--ptm.url", ptms[1].url])
        out["b_unlock"] = wait_unlocked(b, sender)
        end = time.time() + 120
        while time.time() < end and b.head() != a.head():
            time.sleep(1)
        out["b_synced"] = b.head() == a.head()
        out["head"] = a.head()
        time.sleep(3)
        kinds = [("private-pmt" if marker else "private", {"data": CODE, "privateFor": [KEY_C]})]
        if not marker:
            kinds.insert(0, ("public-transfer", {"to": "0x00000000000000000000000000000000000a0d17", "value": "0x1"}))
        if stale:
            kinds = kinds[:1]
        seen = set()
        for kind, args in kinds:
            for frm, to in (((a, b),) if stale else ((a, b), (b, a))):
                tx = {"from": sender, "gas": "0x40000", "gasPrice": "0x0", **args}
                r = rpc(frm.http, "personal_sendTransaction", tx, pw)
                rec = {"kind": kind, "sent_to": frm.name, "arrive_at": to.name}
                if "error" in r:
                    rec["send_error"] = r["error"]
                    out["txs"].append(rec)
                    continue
                h = r["result"]
                src = rpc(frm.http, "eth_getTransactionByHash", h).get("result") or {}
                if h in seen:
                    rec.update({"hash": h, "arrived": False, "reused_hash": True})
                    out["txs"].append(rec)
                    continue
                seen.add(h)
                got = wait_tx(to, h, 20 if stale else 30)
                rec.update({"hash": h, "arrived": got is not None, "to_field": src.get("to"), "v": src.get("v"),
                            "fields_equal": bool(got) and all(src.get(k) == got.get(k) for k in FIELDS)})
                out["txs"].append(rec)
        out["heads_after"] = [a.head()[0], b.head()[0]]
    finally:
        for n in (b, a):
            n.stop()
        for p in ptms:
            p.stop()
        if env_old is not None:
            os.environ["PRIVATE_CONFIG"] = env_old
    if stale:
        out["arrived_at_b"] = bool(out["txs"] and out["txs"][0].get("arrived"))
        out["pass"] = None
    else:
        out["pass"] = bool(out.get("b_synced")) and len(out["txs"]) == (2 if marker else 4) and \
            all(t.get("arrived") and t.get("fields_equal") for t in out["txs"])
    return out


def main():
    ap = argparse.ArgumentParser()
    ap.add_argument("--cand", required=True)
    ap.add_argument("--out", required=True)
    o = ap.parse_args()
    label, geth = o.cand.split("=", 1)
    shutil.rmtree(o.out, ignore_errors=True)
    os.makedirs(o.out)
    res = {"cand": label, "geth": geth, "runs": {}}
    for phase in ("plain", "pmt", "stale"):
        for (an, ab, bn, bb) in (("go", GO, label, geth), (label, geth, "go", GO)):
            k = f"{phase}:A={an},B={bn}"
            try:
                res["runs"][k] = run(os.path.join(o.out, k.replace(":", "_").replace(",", "_").replace("=", "-")), ab, bb,
                                     phase == "pmt", stale=phase == "stale")
            except Exception as e:
                res["runs"][k] = {"pass": False, "error": repr(e)}
            print(k, json.dumps(res["runs"][k])[:1600], flush=True)
    res["pass"] = all(r.get("pass") for k, r in res["runs"].items() if not k.startswith("stale"))
    res["stale_arrived_at_b"] = {k: r.get("arrived_at_b") for k, r in res["runs"].items() if k.startswith("stale")}
    json.dump(res, open(os.path.join(o.out, "result.json"), "w"), indent=1)
    print("PASS" if res["pass"] else "FAIL")


if __name__ == "__main__":
    main()
