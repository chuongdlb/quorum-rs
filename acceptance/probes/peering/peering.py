#!/usr/bin/env python3
"""Peering probes between one Go node and one candidate node (audit 4, B).

  reorg      A Go source holds chain a (blocks 1-30, forkgen, genesis-clique1-w4). The candidate
             full-syncs from it (static peer, no mining) to 30. The source then imports
             chain b (blocks 11-40, a heavier fork from 10) with admin_importChain. The
             candidate must follow the reorg: head 40 with the source's hash, and the same
             canonical hash at every height 1..40.
  handshake  The candidate is started with one mismatch at a time. A Go node dials it
             (static), at verbosity 5, and the Go log must show the peer rejected, with the
             reason recorded. Cases:
               - wrong network id;
               - wrong genesis (another allocation);
               - incompatible fork config (petersburgBlock 5 on a chain past block 5).
             Control: no mismatch, Go keeps the peer.

  baddrop    The ADD-gas mutant (gobin-extra/geth-mutant-addgas) is the only clique signer and
             seals 300 W5 transactions, so some of its blocks carry state roots a correct node
             rejects. A fresh candidate and a fresh Go referee each have the mutant as their
             only (static) peer. For 120 s after both stop moving, admin_peers on each is polled
             every second. Expectations: the candidate stops at the referee's head hash, logs a
             bad block, and is not continuously connected to the mutant (Go drops the peer after
             the failed import and the static dialer reconnects later, so the referee's pattern
             is recorded as the control).

  valcontract  QBFT, one validator (node0) in the header. Genesis alloc holds two contracts whose
             getValidators() returns a fixed list: c1 -> [node1], c2 -> [node0]. The sealer
             (Go, node0) has no transition and seals 15 blocks in header mode. A fresh candidate
             and a fresh Go referee, each with the sealer as only static peer, have a
             transition at block 5 to contract mode:
               - with c1 (node0 is no validator from there on): the referee is expected to stop
                 below the sealer's head, and the candidate must stop at the same hash;
               - with c2 (node0 stays the only validator), as the positive control: both must
                 keep following the sealer (at least 20 more blocks within 45 s after the
                 initial sync), with the sealer's hashes; after a restart in contract mode
                 (20 more blocks); a fresh candidate whose head is the transition block (5,
                 CLI-imported) at start-up must follow too; and a CLI `import` of the whole
                 chain must give the same export as Go's import.

  permnodes  The candidate runs with --permissioned and a permissioned-nodes.json in its datadir.
             A Go node dials it. Case "listed": the file lists the Go node, Go keeps the peer.
             Case "unlisted": the file lists another node only, the connection must not stay up.

Run with --cand go=GOBIN as a control: every expectation must also hold with Go as candidate.

Usage: peering.py --cand LABEL=GETH --out DIR [--only reorg,handshake]
"""
import argparse
import json
import os
import re
import shutil
import socket
import subprocess
import sys
import time
import urllib.request

S = "/Users/henry/source/quorum-rs-toolchain/scratch/auditor"
GO = "/Users/henry/source/quorum-rs-toolchain/gobin/geth"
IN = os.path.join(S, "interop-inputs")
GEN = os.path.join(IN, "genesis-clique1-w4.json")
FORK = os.path.join(S, "r2-reorg")


def free_port():
    s = socket.socket()
    s.bind(("127.0.0.1", 0))
    p = s.getsockname()[1]
    s.close()
    return p


def rpc(port, method, *params):
    req = urllib.request.Request(f"http://127.0.0.1:{port}", json.dumps({"jsonrpc": "2.0", "id": 1, "method": method, "params": list(params)}).encode(),
                                 {"Content-Type": "application/json"})
    return json.loads(urllib.request.urlopen(req, timeout=60).read())


def pubkey(i):
    return json.load(open(os.path.join(IN, "keys.json")))["nodes"][i]["pubkey"].removeprefix("0x")


class N:
    def __init__(self, name, geth, work, key_idx, genesis, networkid=2026, verbosity=3):
        self.name, self.geth, self.work = name, geth, work
        os.makedirs(work, exist_ok=True)
        self.data = os.path.join(work, name)
        self.http, self.p2p = free_port(), free_port()
        self.key = os.path.join(IN, f"nodekey-{key_idx}")
        self.key_idx = key_idx
        self.genesis, self.networkid, self.verbosity = genesis, networkid, verbosity
        self.log = os.path.join(work, name + ".log")
        self.proc = None

    def enode(self):
        return f"enode://{pubkey(self.key_idx)}@127.0.0.1:{self.p2p}?discport=0"

    def init(self):
        with open(self.log, "a") as f:
            assert subprocess.run([self.geth, "--datadir", self.data, "--nousb", "init", self.genesis], stdout=f, stderr=subprocess.STDOUT).returncode == 0

    def start(self, static=(), extra=()):
        os.makedirs(self.data, exist_ok=True)
        json.dump(list(static), open(os.path.join(self.data, "static-nodes.json"), "w"))
        toml = os.path.join(self.work, self.name + ".toml")
        open(toml, "w").write(f'[Node.P2P]\nListenAddr = "127.0.0.1:{self.p2p}"\nNoDiscovery = true\nDiscoveryV5 = false\n')
        a = [self.geth, "--datadir", self.data, "--config", toml, "--nodiscover", "--nat", "none", "--ipcdisable", "--nousb",
             "--networkid", str(self.networkid), "--syncmode", "full", "--nodekey", self.key, "--http", "--http.addr", "127.0.0.1",
             "--http.port", str(self.http), "--verbosity", str(self.verbosity), *extra]
        if "--http.api" not in extra:
            a += ["--http.api", "eth,admin,debug,net,txpool"]
        self.proc = subprocess.Popen(a, stdout=open(self.log, "a"), stderr=subprocess.STDOUT, start_new_session=True)
        for _ in range(600):
            try:
                rpc(self.http, "eth_blockNumber")
                return self
            except Exception:
                if self.proc.poll() is not None:
                    raise RuntimeError(f"{self.name} exited (log {self.log})")
                time.sleep(0.2)
        raise RuntimeError("no rpc")

    def head(self):
        b = rpc(self.http, "eth_getBlockByNumber", "latest", False)["result"]
        return int(b["number"], 16), b["hash"]

    def hashes(self, n):
        return [rpc(self.http, "eth_getBlockByNumber", hex(h), False)["result"]["hash"] for h in range(1, n + 1)]

    def stop(self):
        if self.proc and self.proc.poll() is None:
            os.killpg(self.proc.pid, 15)
            try:
                self.proc.wait(60)
            except subprocess.TimeoutExpired:
                os.killpg(self.proc.pid, 9)
                self.proc.wait()


def wait_head(n, target_hash, timeout):
    end = time.time() + timeout
    while time.time() < end:
        h = n.head()
        if h[1] == target_hash:
            return True, h
        time.sleep(1)
    return False, n.head()


def reorg(cand, work):
    src = N("go-source", GO, work, 0, GEN)
    c = N("cand", cand, work, 1, GEN)
    out = {}
    for n in (src, c):
        n.init()
    try:
        addr0 = json.load(open(os.path.join(IN, "keys.json")))["nodes"][0]["address"]
        src.start(extra=["--allow-insecure-unlock", "--keystore", os.path.join(IN, "keystore"), "--unlock", addr0,
                         "--password", os.path.join(IN, "password.txt"), "--miner.etherbase", addr0,
                         "--http.api", "eth,admin,debug,net,txpool,miner"])
        r = rpc(src.http, "admin_importChain", os.path.join(FORK, "a.rlp"))
        out["source_import_a"] = r.get("result", r.get("error"))
        sa = src.head()
        c.start(static=[src.enode()])
        ok, ch = wait_head(c, sa[1], 180)
        out["cand_reached_a"] = {"ok": ok, "cand": ch, "source": sa}
        r = rpc(src.http, "admin_importChain", os.path.join(FORK, "b.rlp"))
        out["source_import_b"] = r.get("result", r.get("error"))
        out["source_head_b"] = src.head()
        # admin_importChain does not announce: the source seals one more block on b (clique
        # signer node0), whose announcement is what makes the candidate sync to the heavier fork
        rpc(src.http, "miner_start", 1)
        end = time.time() + 60
        while time.time() < end and src.head()[0] <= out["source_head_b"][0]:
            time.sleep(0.2)
        rpc(src.http, "miner_stop")
        time.sleep(2)
        sb = src.head()
        ok, ch = wait_head(c, sb[1], 240)
        out["cand_followed_reorg"] = {"ok": ok, "cand": ch, "source": sb}
        out["canonical_equal_1_to_head"] = ok and src.hashes(sb[0]) == c.hashes(sb[0])
        out["cand_peers"] = [p.get("id", "")[:16] for p in (rpc(c.http, "admin_peers").get("result") or [])]
    finally:
        c.stop()
        src.stop()
    out["pass"] = bool(out.get("cand_reached_a", {}).get("ok") and out.get("cand_followed_reorg", {}).get("ok") and out.get("canonical_equal_1_to_head"))
    return out


MUTANT = os.path.join(S, "gobin-extra", "geth-mutant-addgas")


def peer_poll(nodes, seconds):
    """returns, per node, the number of seconds connected and the number of disconnect events"""
    st = {n.name: {"connected_s": 0, "disconnects": 0, "_prev": None} for n in nodes}
    for _ in range(seconds):
        for n in nodes:
            c = bool(rpc(n.http, "admin_peers").get("result"))
            d = st[n.name]
            d["connected_s"] += c
            if d["_prev"] and not c:
                d["disconnects"] += 1
            d["_prev"] = c
        time.sleep(1)
    for d in st.values():
        d.pop("_prev")
    return st


def baddrop(cand, work):
    addr0 = json.load(open(os.path.join(IN, "keys.json")))["nodes"][0]["address"]
    bad = N("mutant", MUTANT, work, 0, GEN)
    c = N("cand", cand, work, 1, GEN)
    ref = N("referee", GO, work, 2, GEN)
    out = {}
    for n in (bad, c, ref):
        n.init()
    try:
        bad.start(extra=["--allow-insecure-unlock", "--keystore", os.path.join(IN, "keystore"), "--unlock", addr0,
                         "--password", os.path.join(IN, "password.txt"), "--mine", "--miner.threads", "1", "--miner.etherbase", addr0])
        txs = [json.loads(l) for l in open(os.path.join(IN, "txs-w5.jsonl"))][:300]
        for t in txs:
            rpc(bad.http, "eth_sendRawTransaction", t["raw"])
        end = time.time() + 180
        while time.time() < end:
            r = rpc(bad.http, "eth_getTransactionReceipt", txs[-1]["hash"]).get("result")
            if r:
                break
            time.sleep(1)
        out["mutant_head"] = bad.head()
        for n in (c, ref):
            n.start(static=[bad.enode()])
        # wait until both followers stop moving for 30 s
        last, still = None, 0
        for _ in range(400):
            h = (c.head(), ref.head())
            still = still + 1 if h == last else 0
            last = h
            if still >= 30:
                break
            time.sleep(1)
        out["cand_head"], out["referee_head"] = c.head(), ref.head()
        out["peer_poll_120s"] = peer_poll([c, ref], 120)
        out["cand_bad_blocks"] = len(rpc(c.http, "debug_getBadBlocks").get("result") or [])
        out["referee_bad_blocks"] = len(rpc(ref.http, "debug_getBadBlocks").get("result") or [])
    finally:
        for n in (c, ref, bad):
            n.stop()
    out["stop_equal"] = out.get("cand_head") == out.get("referee_head") and out["referee_head"][0] < out["mutant_head"][0]
    pc = out.get("peer_poll_120s", {})
    out["cand_not_continuously_connected"] = pc.get("cand", {}).get("connected_s", 120) < 120
    out["pass"] = bool(out["stop_equal"] and out["cand_not_continuously_connected"])
    return out


def validators_contract(addrs):
    """runtime code answering any call with the ABI encoding of address[] addrs"""
    data = (32).to_bytes(32, "big") + len(addrs).to_bytes(32, "big") + b"".join(bytes(12) + bytes.fromhex(a[2:]) for a in addrs)
    n = len(data)
    code = bytes([0x61, n >> 8, n & 0xff, 0x80, 0x61, 0x00, 13, 0x60, 0x00, 0x39, 0x60, 0x00, 0xf3]) + data
    return "0x" + code.hex()


def wait_still(nodes, still_s=30, limit=400):
    last, still = None, 0
    for _ in range(limit):
        h = tuple(n.head() for n in nodes)
        still = still + 1 if h == last else 0
        last = h
        if still >= still_s:
            break
        time.sleep(1)


def valcontract(cand, work):
    keys = json.load(open(os.path.join(IN, "keys.json")))["nodes"]
    n0, n1 = keys[0]["address"].lower(), keys[1]["address"].lower()
    c1, c2 = "0x00000000000000000000000000000000000000c1", "0x00000000000000000000000000000000000000c2"
    base = json.load(open(os.path.join(IN, "genesis-qbft1.json")))
    base["alloc"][c1] = {"balance": "0x0", "code": validators_contract([n1])}
    base["alloc"][c2] = {"balance": "0x0", "code": validators_contract([n0])}
    res = {}
    for case, addr, expect_stop in (("c1-node0-out", c1, True), ("c2-node0-stays", c2, False)):
        w = os.path.join(work, case)
        os.makedirs(w, exist_ok=True)
        gs = os.path.join(w, "genesis-sealer.json")
        json.dump(base, open(gs, "w"))
        gf = dict(base, config=dict(base["config"], transitions=[{"block": 5, "validatorselectionmode": "contract", "validatorcontractaddress": addr}]))
        gfp = os.path.join(w, "genesis-follower.json")
        json.dump(gf, open(gfp, "w"))
        sealer = N("sealer", GO, w, 0, gs)
        c = N("cand", cand, w, 1, gfp)
        ref = N("referee", GO, w, 2, gfp)
        out = {}
        for n in (sealer, c, ref):
            n.init()
        try:
            sealer.start(extra=["--mine", "--miner.threads", "1"])
            end = time.time() + 120
            while time.time() < end and sealer.head()[0] < 15:
                time.sleep(0.5)
            for n in (c, ref):
                n.start(static=[sealer.enode()])
            if expect_stop:
                wait_still([c, ref], still_s=90)
            else:
                # the followers must keep importing new blocks from the sealer after the initial
                # sync, not only hold what the first sync delivered
                end = time.time() + 240
                while time.time() < end and min(c.head()[0], ref.head()[0]) < 20:
                    time.sleep(1)
                out["control_heads_after_sync"] = [c.head()[0], ref.head()[0], sealer.head()[0]]
                time.sleep(45)
                h = min(c.head()[0], ref.head()[0])
                out["control_followed_blocks"] = h - min(out["control_heads_after_sync"][:2])
                hashes = [rpc(n.http, "eth_getBlockByNumber", hex(h), False)["result"]["hash"] for n in (sealer, c, ref)]
                out["control_height"], out["control_hashes_equal"] = h, len(set(hashes)) == 1
                # restart of the candidate while the chain is in contract mode: it must keep
                # following (the engine's contract client gets its backend after the engine)
                c.stop()
                c.start(static=[sealer.enode()])
                h0 = c.head()[0]
                time.sleep(45)
                h1 = c.head()[0]
                hh = [rpc(n.http, "eth_getBlockByNumber", hex(h1), False)["result"]["hash"] for n in (sealer, c)]
                out["restart"] = {"head_at_restart": h0, "head_after_45s": h1, "followed": h1 - h0, "hash_equal": hh[0] == hh[1]}
                # a node whose head is exactly the transition block (5) at start-up, and a CLI
                # import of the whole chain: Go exports from the referee over RPC
                full, five = os.path.join(w, "chain-full.rlp"), os.path.join(w, "chain-1-5.rlp")
                rpc(ref.http, "admin_exportChain", full, 1, h1)
                rpc(ref.http, "admin_exportChain", five, 1, 5)
                t = N("cand-at5", cand, w, 3, gfp)
                t.init()
                with open(t.log, "a") as f:
                    subprocess.run([cand, "--datadir", t.data, "--nousb", "import", five], stdout=f, stderr=subprocess.STDOUT)
                t.start(static=[sealer.enode()])
                try:
                    a0 = t.head()[0]
                    time.sleep(45)
                    a1 = t.head()
                    sh = rpc(sealer.http, "eth_getBlockByNumber", hex(a1[0]), False)["result"]["hash"]
                    out["start_at_transition"] = {"head_at_start": a0, "head_after_45s": a1[0], "hash_equal": sh == a1[1],
                                                  "bad_blocks": len(rpc(t.http, "debug_getBadBlocks").get("result") or [])}
                finally:
                    t.stop()
                imp = {}
                for lab, binp in (("go", GO), ("cand", cand)):
                    d = os.path.join(w, "import-" + lab)
                    with open(os.path.join(w, "import-" + lab + ".log"), "a") as f:
                        subprocess.run([binp, "--datadir", d, "--nousb", "init", gfp], stdout=f, stderr=subprocess.STDOUT)
                        r = subprocess.run([binp, "--datadir", d, "--nousb", "import", full], stdout=f, stderr=subprocess.STDOUT)
                        e = subprocess.run([binp, "--datadir", d, "--nousb", "export", d + ".rlp"], stdout=f, stderr=subprocess.STDOUT)
                    imp[lab] = {"import_rc": r.returncode, "export_sha": __import__("hashlib").sha256(open(d + ".rlp", "rb").read()).hexdigest()[:16] if e.returncode == 0 else None}
                imp["equal"] = imp["go"]["export_sha"] == imp["cand"]["export_sha"] and imp["go"]["import_rc"] == 0
                out["cli_import_full"] = imp
            out["sealer_head"], out["cand_head"], out["referee_head"] = sealer.head(), c.head(), ref.head()
            out["cand_hash_on_sealer_chain"] = rpc(sealer.http, "eth_getBlockByNumber", hex(out["cand_head"][0]), False)["result"]["hash"] == out["cand_head"][1]
            out["cand_bad_blocks"] = len(rpc(c.http, "debug_getBadBlocks").get("result") or [])
            out["referee_bad_blocks"] = len(rpc(ref.http, "debug_getBadBlocks").get("result") or [])
        finally:
            for n in (c, ref, sealer):
                n.stop()
        out["cand_log_bad_block_reports"] = open(c.log, errors="replace").read().count("BAD BLOCK")
        out["cand_log_no_contract_caller"] = open(c.log, errors="replace").read().count("no contract caller")
        out["referee_stopped_below_sealer"] = out["referee_head"][0] < out["sealer_head"][0] - 3
        out["expected_referee_stop"] = expect_stop
        out["same_as_referee"] = out["cand_head"] == out["referee_head"]
        if expect_stop:
            # Go+Go control (audit 4): two Go followers of the same sealer stopped at 25 and 26.
            # Where Go stops depends on when its snapshot is rebuilt from the contract, so the
            # candidate must stop on the sealer's chain within one block of the referee and
            # report a bad block
            out["cand_hash_on_sealer_chain"] = out.get("cand_hash_on_sealer_chain", False)
            out["same_as_referee"] = abs(out["cand_head"][0] - out["referee_head"][0]) <= 1 and out["cand_hash_on_sealer_chain"] \
                and out["cand_log_bad_block_reports"] + out["cand_bad_blocks"] > 0
        # the sealer keeps sealing while the followers sync: for the control, followers must be
        # within one block of each other and of the sealer, on the sealer's chain
        if not expect_stop:
            out["same_as_referee"] = out["control_height"] >= 20 and out["control_hashes_equal"] and out["control_followed_blocks"] >= 20 \
                and out["restart"]["followed"] >= 20 and out["restart"]["hash_equal"] \
                and out["start_at_transition"]["head_after_45s"] >= 25 and out["start_at_transition"]["hash_equal"] \
                and out["cli_import_full"]["equal"]
        out["pass"] = out["referee_stopped_below_sealer"] == expect_stop and out["same_as_referee"]
        res[case] = out
    res["pass"] = all(v["pass"] for v in res.values() if isinstance(v, dict))
    return res


def permnodes(cand, work):
    res = {}
    for case in ("listed", "unlisted"):
        w = os.path.join(work, case)
        go = N("go", GO, w, 0, GEN, verbosity=4)
        c = N("cand", cand, w, 1, GEN)
        go.init()
        c.init()
        listed = go.enode() if case == "listed" else N("other", GO, w, 3, GEN).enode()
        json.dump([listed], open(os.path.join(c.data, "permissioned-nodes.json"), "w"))
        try:
            go.start()
            c.start(extra=["--permissioned"])
            rpc(go.http, "admin_addPeer", c.enode())
            seen = 0
            for _ in range(25):
                peers = rpc(go.http, "admin_peers").get("result") or []
                seen += any(p.get("network", {}).get("remoteAddress", "").endswith(":" + str(c.p2p)) for p in peers)
                time.sleep(1)
            cpeers = len(rpc(c.http, "admin_peers").get("result") or [])
        finally:
            c.stop()
            go.stop()
        res[case] = {"go_connected_seconds_of_25": seen, "cand_peers_at_end": cpeers,
                     "cand_log_permission_lines": [l.strip()[:200] for l in open(c.log, errors="replace") if "ermission" in l][:5]}
    res["pass"] = res["listed"]["go_connected_seconds_of_25"] >= 20 and res["unlisted"]["go_connected_seconds_of_25"] <= 2
    return res


def variant_genesis(work, kind):
    g = json.load(open(GEN))
    if kind == "wrong-genesis":
        g["alloc"]["0x00000000000000000000000000000000000a0d17"] = {"balance": "0x1"}
    elif kind == "fork-mismatch":
        g["config"]["petersburgBlock"] = 5
        g["config"]["istanbulBlock"] = 5
    p = os.path.join(work, f"genesis-{kind}.json")
    json.dump(g, open(p, "w"))
    return p


def handshake(cand, work):
    res = {}
    for kind in ("control", "wrong-networkid", "wrong-genesis", "fork-mismatch"):
        w = os.path.join(work, kind)
        os.makedirs(w, exist_ok=True)
        gen = variant_genesis(w, kind) if kind in ("wrong-genesis", "fork-mismatch") else GEN
        go = N("go", GO, w, 0, GEN, verbosity=5)
        c = N("cand", cand, w, 1, gen, networkid=2027 if kind == "wrong-networkid" else 2026)
        go.init()
        c.init()
        try:
            go.start()
            # both nodes hold the same 30 blocks (chain a) so that a fork at block 5 is in the past
            rpc(go.http, "admin_importChain", os.path.join(FORK, "a.rlp"))
            if kind != "wrong-genesis":
                # CLI import: the Rust node has no admin_importChain (AUDIT-4 M-4)
                with open(c.log, "a") as f:
                    subprocess.run([c.geth, "--datadir", c.data, "--nousb", "import", os.path.join(FORK, "a.rlp")], stdout=f, stderr=subprocess.STDOUT)
            c.start()
            cand_head = c.head()[0]
            rpc(go.http, "admin_addPeer", c.enode())
            time.sleep(25)
            peers = rpc(go.http, "admin_peers").get("result") or []
        finally:
            c.stop()
            go.stop()
        # Go logs the node id (keccak of the key), found from the dialled address
        txt = open(go.log, errors="replace").read()
        ids = sorted(set(re.findall(r'id=([0-9a-f]{16})[^\n]*addr=127\.0\.0\.1:' + str(c.p2p) + r'\b', txt)))
        lines = [l for l in txt.splitlines() if any("id=" + i in l for i in ids)]
        reasons = sorted(set(m for l in lines for m in re.findall(r'(?:err|reason)="?([^"]+?)"?(?: \w+=|$)', l)))
        res[kind] = {"cand_head": cand_head, "go_keeps_peer": any(p.get("network", {}).get("remoteAddress", "").endswith(":" + str(c.p2p)) for p in peers),
                     "go_ids": ids, "go_reasons": reasons[:8],
                     "go_lines": [l[l.find("]") + 1:].strip()[:200] for l in lines if re.search(r"(?i)remov|drop|fail|disconn|err", l)][:8]}
    res["cand_heads_ok"] = all(res[k]["cand_head"] == 30 for k in ("control", "wrong-networkid", "fork-mismatch"))
    res["pass"] = res["cand_heads_ok"] and res["control"]["go_keeps_peer"] and not any(res[k]["go_keeps_peer"] for k in ("wrong-networkid", "wrong-genesis", "fork-mismatch"))
    return res


def main():
    ap = argparse.ArgumentParser()
    ap.add_argument("--cand", required=True)
    ap.add_argument("--out", required=True)
    ap.add_argument("--only", default="reorg,baddrop,handshake")
    o = ap.parse_args()
    label, geth = o.cand.split("=", 1)
    shutil.rmtree(o.out, ignore_errors=True)
    os.makedirs(o.out)
    res = {"cand": label, "geth": geth}
    if "reorg" in o.only:
        res["reorg"] = reorg(geth, os.path.join(o.out, "reorg"))
        print("reorg", json.dumps(res["reorg"])[:1500], flush=True)
    if "baddrop" in o.only:
        res["baddrop"] = baddrop(geth, os.path.join(o.out, "baddrop"))
        print("baddrop", json.dumps(res["baddrop"])[:1500], flush=True)
    if "valcontract" in o.only:
        res["valcontract"] = valcontract(geth, os.path.join(o.out, "valcontract"))
        print("valcontract", json.dumps(res["valcontract"])[:1500], flush=True)
    if "permnodes" in o.only:
        res["permnodes"] = permnodes(geth, os.path.join(o.out, "permnodes"))
        print("permnodes", json.dumps(res["permnodes"])[:1500], flush=True)
    if "handshake" in o.only:
        res["handshake"] = handshake(geth, os.path.join(o.out, "handshake"))
        print("handshake", json.dumps(res["handshake"])[:2500], flush=True)
    json.dump(res, open(os.path.join(o.out, "result.json"), "w"), indent=1)


if __name__ == "__main__":
    main()
