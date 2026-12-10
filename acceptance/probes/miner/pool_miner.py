#!/usr/bin/env python3
"""Tx pool admission and miner ordering probe (audit 3, B).

Two single-signer clique nodes (genesis-clique1-w4, signer node0), one per implementation, get
the same transaction battery (txgen, signed by Go code) over eth_sendRawTransaction in the same
order with the miner stopped. Compared per implementation:

  admission   per tx: accepted (hash) or rejected (error text)
  pool        txpool_status and txpool_content (pending / queued nonces per sender)
  blocks      after miner_start: per block the tx hash sequence, gasLimit, gasUsed, stateRoot,
              receiptsRoot, and per receipt status / gasUsed / contractAddress
  validity    Go imports the chain the node sealed (Go `import` of the node's `export`)

Clique has no block reward and the coinbase is zero, so equal tx grouping gives equal state
roots; the block hashes differ (timestamps). Controls: `--a go --b go` must be equal;
`--shuffle-b` sends B the ordering txs in a different order and must make `blocks` differ
(the probe can see an ordering difference).

Audit 4 adds `--genesis` and `--battery` (battery2 from txgen2: blocks that split under the gas
limit, price ordering and replacement), and `--gasprice-enabled`, which writes a copy of the
genesis with `enableGasPriceBlock` 0.

Usage: pool_miner.py --a LABEL=GETH --b LABEL=GETH --out DIR [--shuffle-b] [--genesis G]
                     [--battery B] [--gasprice-enabled]
"""
import argparse
import json
import os
import random
import shutil
import socket
import subprocess
import sys
import time
import urllib.request

S = "/Users/henry/source/quorum-rs-toolchain/scratch/auditor"
INPUTS = os.environ.get("INTEROP_INPUTS", os.path.join(S, "interop-inputs"))
GO = "/Users/henry/source/quorum-rs-toolchain/gobin/geth"
GENESIS = os.path.join(INPUTS, "genesis-clique1-w4.json")
BATTERY = os.path.join(S, "r3-miner", "battery.jsonl")
NODE_ARGS = []  # --node-args: extra flags for both nodes


def free_port():
    s = socket.socket()
    s.bind(("127.0.0.1", 0))
    p = s.getsockname()[1]
    s.close()
    return p


def rpc(port, method, *params):
    req = urllib.request.Request(f"http://127.0.0.1:{port}", json.dumps({"jsonrpc": "2.0", "id": 1, "method": method, "params": list(params)}).encode(),
                                 {"Content-Type": "application/json"})
    r = json.loads(urllib.request.urlopen(req, timeout=30).read())
    return r


class Node:
    def __init__(self, label, geth, work):
        self.label, self.geth, self.work = label, geth, work
        self.data = os.path.join(work, "data")
        self.http, self.p2p = free_port(), free_port()
        self.log = os.path.join(work, "node.log")
        self.proc = None

    def run(self, *args):
        with open(self.log, "a") as f:
            return subprocess.run([self.geth, "--datadir", self.data, "--nousb", *args], stdout=f, stderr=subprocess.STDOUT).returncode

    def start(self):
        keys = json.load(open(os.path.join(INPUTS, "keys.json")))
        signer = "0x" + json.load(open(os.path.join(INPUTS, "keystore", "node0.json")))["address"]
        toml = os.path.join(self.work, "node.toml")
        open(toml, "w").write(f'[Node.P2P]\nListenAddr = "127.0.0.1:{self.p2p}"\nNoDiscovery = true\nDiscoveryV5 = false\nMaxPeers = 0\n')
        a = [self.geth, "--datadir", self.data, "--config", toml, "--nodiscover", "--nat", "none", "--ipcdisable", "--nousb",
             "--networkid", str(keys["chainId"]), "--http", "--http.addr", "127.0.0.1", "--http.port", str(self.http),
             "--http.api", "eth,txpool,miner,admin,debug,net,web3", "--keystore", os.path.join(INPUTS, "keystore"),
             "--unlock", signer, "--password", os.path.join(INPUTS, "password.txt"), "--allow-insecure-unlock",
             "--miner.etherbase", signer, "--verbosity", "3", *NODE_ARGS]
        self.proc = subprocess.Popen(a, stdout=open(self.log, "a"), stderr=subprocess.STDOUT, start_new_session=True)
        for _ in range(600):
            try:
                rpc(self.http, "eth_blockNumber")
                return
            except Exception:
                if self.proc.poll() is not None:
                    raise RuntimeError(f"{self.label} exited {self.proc.returncode} (log {self.log})")
                time.sleep(0.2)
        raise RuntimeError(f"{self.label}: no RPC")

    def stop(self):
        if self.proc and self.proc.poll() is None:
            os.killpg(self.proc.pid, 15)
            try:
                self.proc.wait(60)
            except subprocess.TimeoutExpired:
                os.killpg(self.proc.pid, 9)
                self.proc.wait()


def norm_pool(c):
    out = {}
    for kind in ("pending", "queued"):
        out[kind] = {a.lower(): sorted(int(n) for n in v) for a, v in (c.get(kind) or {}).items()}
    return out


def one(label, geth, work, battery):
    shutil.rmtree(work, ignore_errors=True)
    os.makedirs(work)
    n = Node(label, geth, work)
    rec = {"label": label, "geth": geth}
    assert n.run("init", GENESIS) == 0, "init failed"
    n.start()
    try:
        adm = []
        for t in battery:
            r = rpc(n.http, "eth_sendRawTransaction", t["raw"])
            adm.append({"name": t["name"], "accepted": "result" in r, "result": r.get("result"), "error": (r.get("error") or {}).get("message")})
            time.sleep(0.03)
        rec["admission"] = adm
        rec["pool_status"] = rpc(n.http, "txpool_status").get("result")
        rec["pool"] = norm_pool(rpc(n.http, "txpool_content").get("result") or {})
        rec["miner_start"] = rpc(n.http, "miner_start", 1)
        deadline = time.time() + 120
        quiet_since = None
        while time.time() < deadline:
            st = rpc(n.http, "txpool_status").get("result") or {}
            if int(st.get("pending", "0x1"), 16) == 0:
                quiet_since = quiet_since or time.time()
                if time.time() - quiet_since > 3:
                    break
            else:
                quiet_since = None
            time.sleep(0.5)
        rec["miner_stop"] = rpc(n.http, "miner_stop")
        time.sleep(2)
        head = int(rpc(n.http, "eth_blockNumber")["result"], 16)
        blocks = []
        for h in range(1, head + 1):
            b = rpc(n.http, "eth_getBlockByNumber", hex(h), False)["result"]
            rs = [rpc(n.http, "eth_getTransactionReceipt", x)["result"] for x in b["transactions"]]
            blocks.append({"number": h, "txs": b["transactions"], "gasLimit": b["gasLimit"], "gasUsed": b["gasUsed"],
                           "stateRoot": b["stateRoot"], "receiptsRoot": b["receiptsRoot"], "hash": b["hash"],
                           "receipts": [[r["status"], r["gasUsed"], r.get("contractAddress")] for r in rs]})
        # blocks with transactions only; empty blocks depend on timing
        rec["blocks"] = [b for b in blocks if b["txs"]]
        rec["head"] = head
        rec["pool_after"] = norm_pool(rpc(n.http, "txpool_content").get("result") or {})
    finally:
        n.stop()
    exp = os.path.join(work, "export.rlp")
    rec["export_rc"] = n.run("export", exp)
    gd = os.path.join(work, "go-import")
    subprocess.run([GO, "--datadir", gd, "--nousb", "init", GENESIS], stdout=subprocess.DEVNULL, stderr=subprocess.DEVNULL)
    p = subprocess.run([GO, "--datadir", gd, "--nousb", "import", exp], stdout=subprocess.PIPE, stderr=subprocess.STDOUT, text=True)
    rec["go_import_rc"] = p.returncode
    rec["go_import_errors"] = [l for l in p.stdout.splitlines() if "rror" in l][:5]
    shutil.rmtree(gd, ignore_errors=True)
    return rec


def compare(a, b):
    out = {}
    adm = []
    for x, y in zip(a["admission"], b["admission"]):
        if x["accepted"] != y["accepted"] or x["error"] != y["error"]:
            adm.append({"name": x["name"], a["label"]: [x["accepted"], x["error"]], b["label"]: [y["accepted"], y["error"]]})
    out["admission_accept_equal"] = all(x["accepted"] == y["accepted"] for x, y in zip(a["admission"], b["admission"]))
    out["admission_diffs"] = adm
    out["pool_equal"] = a["pool"] == b["pool"]
    out["pool_status_equal"] = a["pool_status"] == b["pool_status"]
    key = lambda r: [(bl["txs"], bl["gasUsed"], bl["stateRoot"], bl["receiptsRoot"], bl["receipts"]) for bl in r["blocks"]]
    out["blocks_equal"] = key(a) == key(b)
    out["tx_sequence_equal"] = [t for bl in a["blocks"] for t in bl["txs"]] == [t for bl in b["blocks"] for t in bl["txs"]]
    out["gas_limits"] = {a["label"]: [bl["gasLimit"] for bl in a["blocks"]], b["label"]: [bl["gasLimit"] for bl in b["blocks"]]}
    if not out["blocks_equal"]:
        for i, (x, y) in enumerate(zip(a["blocks"], b["blocks"])):
            if (x["txs"], x["stateRoot"]) != (y["txs"], y["stateRoot"]):
                out["first_block_diff"] = {"index": i, a["label"]: x, b["label"]: y}
                break
        else:
            out["first_block_diff"] = {"block_counts": [len(a["blocks"]), len(b["blocks"])]}
    out["pool_after_equal"] = a["pool_after"] == b["pool_after"]
    out["go_accepts"] = {a["label"]: a["go_import_rc"] == 0, b["label"]: b["go_import_rc"] == 0}
    return out


def main():
    global GENESIS
    ap = argparse.ArgumentParser()
    ap.add_argument("--a", required=True)
    ap.add_argument("--b", required=True)
    ap.add_argument("--out", required=True)
    ap.add_argument("--shuffle-b", action="store_true")
    ap.add_argument("--genesis", default=GENESIS)
    ap.add_argument("--battery", default=BATTERY)
    ap.add_argument("--gasprice-enabled", action="store_true")
    ap.add_argument("--node-args", default="", help="extra node flags, space separated (e.g. the miner gas limit)")
    o = ap.parse_args()
    os.makedirs(o.out, exist_ok=True)
    GENESIS = o.genesis
    NODE_ARGS[:] = o.node_args.split()
    if o.gasprice_enabled:
        g = json.load(open(o.genesis))
        g["config"]["enableGasPriceBlock"] = 0
        GENESIS = os.path.join(o.out, "genesis-gasprice.json")
        json.dump(g, open(GENESIS, "w"), indent=1)
    battery = [json.loads(l) for l in open(o.battery)]
    bat_b = list(battery)
    if o.shuffle_b:
        idx = [i for i, t in enumerate(bat_b) if t["name"].startswith("order-")]
        sub = [bat_b[i] for i in idx]
        random.Random(7).shuffle(sub)
        for i, t in zip(idx, sub):
            bat_b[i] = t
    la, ga = o.a.split("=", 1)
    lb, gb = o.b.split("=", 1)
    os.makedirs(o.out, exist_ok=True)
    ra = one(la, ga, os.path.join(o.out, "A-" + la), battery)
    rb = one(lb, gb, os.path.join(o.out, "B-" + lb), bat_b)
    res = {"a": ra, "b": rb, "compare": compare(ra, rb), "shuffle_b": o.shuffle_b, "genesis": GENESIS, "battery": o.battery, "node_args": NODE_ARGS}
    json.dump(res, open(os.path.join(o.out, "result.json"), "w"), indent=1)
    print(json.dumps(res["compare"], indent=1)[:6000])


if __name__ == "__main__":
    main()
