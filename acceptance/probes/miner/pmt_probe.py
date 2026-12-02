#!/usr/bin/env python3
"""Private transactions and privacy marker transactions mined by each implementation (audit 3, B).

A single QBFT validator (node0; genesis-qbft1-private from the bench inputs plus
privacyPrecompileBlock 0) with a fresh compat mock PTM (resident key A) and
`--privacymarker.enable`, one per implementation, receives the same RPC sequence:

  private deploys (privacyFlag 0 and 1, privateFor C) of a storage contract (slot 0 = 42),
  a public value transfer, then private `set` calls on each contract (slot 0 = calldata),
  each sent with personal_sendTransaction and mined before the next one is sent.

Compared between the implementations, per block: transaction hashes (the PMTs are signed by the
sender with deterministic nonces, and the mock PTM's payload hashes are deterministic given the
same request sequence, so equal hashes also mean equal PTM requests), public state root,
receipts root, debug_privateStateRoot, and the private storage slot 0 of each contract at the
head. Then Go imports each node's export, served by that node's PTM store, and its private
state roots must equal the node's (Go accepts the private side of the blocks that node sealed).

Usage: pmt_probe.py --a LABEL=GETH --b LABEL=GETH --out DIR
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
from pool_miner import GO, Node, free_port, rpc  # noqa: E402

S = "/Users/henry/source/quorum-rs-toolchain/scratch/auditor"
GEN = os.path.join(S, "inputs", "gen1")
KEYS_A = "BULeR8JyUWhiuuCMU/HLA0Q5pzkYT+cHII3ZKBey3Bo="
KEY_C = "1iTZde/ndBHvzhcl7V68x44Vx7pl8nwx9LqnM/AfJUg="
CODE = "0x602a60005560078060106000396000f360003560005500"
SENDER = "0xcbad4513dd85131c804fc2b0d494b29aa0073ac4"


def genesis(out):
    g = json.load(open(os.path.join(GEN, "genesis-qbft1-private.json")))
    g["config"]["privacyPrecompileBlock"] = 0
    p = os.path.join(out, "genesis-qbft1-pmt.json")
    json.dump(g, open(p, "w"), indent=1)
    return p


class Ptm:
    def __init__(self, store, log):
        self.port = free_port()
        self.p = subprocess.Popen([sys.executable, os.path.join(ACC, "compat", "mock_ptm.py"), "--port", str(self.port), "--store", store,
                                   "--log", log, "--keys", KEYS_A], stdout=subprocess.DEVNULL, stderr=open(log + ".err", "a"),
                                  start_new_session=True)
        time.sleep(1.0)
        self.url = f"http://127.0.0.1:{self.port}"

    def stop(self):
        os.killpg(self.p.pid, 15)
        self.p.wait()


class PNode(Node):
    def __init__(self, label, geth, work, gen, ptm_url):
        super().__init__(label, geth, work)
        self.gen, self.ptm_url = gen, ptm_url

    def start(self):
        toml = os.path.join(self.work, "node.toml")
        open(toml, "w").write(f'[Node.P2P]\nListenAddr = "127.0.0.1:{self.p2p}"\nNoDiscovery = true\nDiscoveryV5 = false\nMaxPeers = 0\n')
        a = [self.geth, "--datadir", self.data, "--config", toml, "--nodiscover", "--nat", "none", "--ipcdisable", "--nousb",
             "--networkid", "2026", "--http", "--http.addr", "127.0.0.1", "--http.port", str(self.http),
             "--http.api", "eth,txpool,miner,admin,debug,net,web3,personal,istanbul", "--nodekey", os.path.join(GEN, "nodekey-0"),
             "--keystore", os.path.join(S, "interop-inputs", "keystore"), "--unlock", SENDER, "--password", os.path.join(S, "interop-inputs", "password.txt"),
             "--allow-insecure-unlock", "--mine", "--miner.threads", "1", "--miner.etherbase", SENDER,
             "--ptm.url", self.ptm_url, "--ptm.timeout", "5", "--privacymarker.enable", "--verbosity", "3"]
        env = {k: v for k, v in os.environ.items() if k != "PRIVATE_CONFIG"}
        self.proc = subprocess.Popen(a, stdout=open(self.log, "a"), stderr=subprocess.STDOUT, start_new_session=True, env=env)
        for _ in range(600):
            try:
                rpc(self.http, "eth_blockNumber")
                return
            except Exception:
                if self.proc.poll() is not None:
                    raise RuntimeError(f"{self.label} exited {self.proc.returncode} (log {self.log})")
                time.sleep(0.2)
        raise RuntimeError("no RPC")


def wait_receipt(port, h, t=90):
    end = time.time() + t
    while time.time() < end:
        r = rpc(port, "eth_getTransactionReceipt", h).get("result")
        if r:
            return r
        time.sleep(0.5)
    return None


def password():
    return open(os.path.join(S, "interop-inputs", "password.txt")).read().strip()


def one(label, geth, work, gen):
    shutil.rmtree(work, ignore_errors=True)
    os.makedirs(work)
    store = os.path.join(work, "ptm.json")
    ptm = Ptm(store, os.path.join(work, "ptm.log"))
    n = PNode(label, geth, work, gen, ptm.url)
    rec = {"label": label, "sent": []}
    assert n.run("init", gen) == 0
    try:
        n.start()
        pw = password()
        steps = [("deploy-flag0", {"data": CODE, "privateFor": [KEY_C], "privacyFlag": 0}),
                 ("deploy-flag1", {"data": CODE, "privateFor": [KEY_C], "privacyFlag": 1}),
                 ("public-transfer", {"to": "0x00000000000000000000000000000000000a0d17", "value": "0x5"})]
        addrs = []
        for name, extra in steps:
            tx = dict({"from": SENDER, "gas": "0x100000", "gasPrice": "0x0"}, **extra)
            r = rpc(n.http, "personal_sendTransaction", tx, pw)
            h = r.get("result")
            rc = wait_receipt(n.http, h) if h else None
            pr = rpc(n.http, "eth_getPrivateTransactionReceipt", h).get("result") if h and "privateFor" in extra else None
            rec["sent"].append({"name": name, "hash": h, "error": (r.get("error") or {}).get("message"),
                                "status": rc and rc.get("status"), "private_status": pr and pr.get("status"),
                                "contract": pr and pr.get("contractAddress")})
            if pr and pr.get("contractAddress"):
                addrs.append((name, pr["contractAddress"], extra["privacyFlag"]))
        for name, addr, flag in addrs:
            tx = {"from": SENDER, "to": addr, "gas": "0x100000", "gasPrice": "0x0", "data": "0x" + "%064x" % 77,
                  "privateFor": [KEY_C], "privacyFlag": flag}
            r = rpc(n.http, "personal_sendTransaction", tx, pw)
            h = r.get("result")
            rc = wait_receipt(n.http, h) if h else None
            pr = rpc(n.http, "eth_getPrivateTransactionReceipt", h).get("result") if h else None
            rec["sent"].append({"name": "set-" + name, "hash": h, "error": (r.get("error") or {}).get("message"),
                                "status": rc and rc.get("status"), "private_status": pr and pr.get("status")})
        time.sleep(3)
        head = int(rpc(n.http, "eth_blockNumber")["result"], 16)
        rec["storage"] = {name: rpc(n.http, "eth_getStorageAt", addr, "0x0", hex(head)).get("result") for name, addr, _ in addrs}
        blocks = {}
        for h in range(1, head + 1):
            b = rpc(n.http, "eth_getBlockByNumber", hex(h), False)["result"]
            if b["transactions"]:
                blocks[str(h)] = {"txs": b["transactions"], "stateRoot": b["stateRoot"], "receiptsRoot": b["receiptsRoot"],
                                  "privateRoot": rpc(n.http, "debug_privateStateRoot", hex(h)).get("result")}
        rec["blocks"] = list(blocks.values())
        rec["private_roots_by_height"] = {h: v["privateRoot"] for h, v in blocks.items()}
        rec["head"] = head
    finally:
        n.stop()
        ptm.stop()
    # Go imports this node's chain with this node's PTM store and must reach the same private roots
    exp = os.path.join(work, "export.rlp")
    rec["export_rc"] = n.run("export", exp)
    gwork = os.path.join(work, "go-import")
    os.makedirs(gwork)
    ptm2 = Ptm(store, os.path.join(gwork, "ptm.log"))
    gn = PNode("go-import", GO, gwork, gen, ptm2.url)
    try:
        gn.run("init", gen)
        env = {k: v for k, v in os.environ.items() if k != "PRIVATE_CONFIG"}
        p = subprocess.run([GO, "--datadir", gn.data, "--nousb", "--gcmode", "archive", "--ptm.url", ptm2.url, "--ptm.timeout", "5", "import", exp],
                           stdout=subprocess.PIPE, stderr=subprocess.STDOUT, text=True, env=env)
        rec["go_import_rc"] = p.returncode
        rec["go_import_errors"] = [l for l in p.stdout.splitlines() if "rror" in l][:5]
        # static Go node (no mining) on the imported datadir: read the private roots back
        a = [GO, "--datadir", gn.data, "--nodiscover", "--nat", "none", "--ipcdisable", "--nousb", "--networkid", "2026", "--port", str(gn.p2p),
             "--maxpeers", "0", "--http", "--http.addr", "127.0.0.1", "--http.port", str(gn.http), "--http.api", "eth,debug",
             "--ptm.url", ptm2.url, "--ptm.timeout", "5"]
        toml = os.path.join(gwork, "node.toml")
        open(toml, "w").write(f'[Node.P2P]\nListenAddr = "127.0.0.1:{gn.p2p}"\nNoDiscovery = true\nMaxPeers = 0\n')
        a = [x for x in a if x not in ("--port", str(gn.p2p))] + ["--config", toml]
        gn.proc = subprocess.Popen(a, stdout=open(gn.log, "a"), stderr=subprocess.STDOUT, start_new_session=True, env=env)
        for _ in range(300):
            try:
                rpc(gn.http, "eth_blockNumber")
                break
            except Exception:
                time.sleep(0.2)
        rec["go_private_roots"] = {h: rpc(gn.http, "debug_privateStateRoot", hex(int(h))).get("result") for h in rec["private_roots_by_height"]}
        rec["go_reads_same_private_roots"] = rec["go_private_roots"] == rec["private_roots_by_height"]
    finally:
        gn.stop()
        ptm2.stop()
    return rec


def main():
    ap = argparse.ArgumentParser()
    ap.add_argument("--a", required=True)
    ap.add_argument("--b", required=True)
    ap.add_argument("--out", required=True)
    o = ap.parse_args()
    os.makedirs(o.out, exist_ok=True)
    gen = genesis(o.out)
    la, ga = o.a.split("=", 1)
    lb, gb = o.b.split("=", 1)
    ra = one(la, ga, os.path.join(o.out, "A-" + la), gen)
    rb = one(lb, gb, os.path.join(o.out, "B-" + lb), gen)
    cmp = {"sent_equal": [(x["name"], x["hash"], x["error"], x["status"], x["private_status"]) for x in ra["sent"]]
           == [(x["name"], x["hash"], x["error"], x["status"], x["private_status"]) for x in rb["sent"]],
           "blocks_equal": [(b["txs"], b["stateRoot"], b["receiptsRoot"], b["privateRoot"]) for b in ra["blocks"]]
           == [(b["txs"], b["stateRoot"], b["receiptsRoot"], b["privateRoot"]) for b in rb["blocks"]],
           "storage_equal": ra["storage"] == rb["storage"],
           "go_import_ok": {la: ra["go_import_rc"] == 0, lb: rb["go_import_rc"] == 0},
           "go_reads_same_private_roots": {la: ra["go_reads_same_private_roots"], lb: rb["go_reads_same_private_roots"]},
           "ptm_log_lines": {la: sum(1 for _ in open(os.path.join(o.out, "A-" + la, "ptm.log"))),
                             lb: sum(1 for _ in open(os.path.join(o.out, "B-" + lb, "ptm.log")))}}
    json.dump({"a": ra, "b": rb, "compare": cmp}, open(os.path.join(o.out, "result.json"), "w"), indent=1)
    print(json.dumps(cmp, indent=1))
    print(json.dumps({la: ra["sent"], lb: rb["sent"]}, indent=1)[:3000])


if __name__ == "__main__":
    main()
