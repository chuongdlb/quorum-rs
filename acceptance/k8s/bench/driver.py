#!/usr/bin/env python3
"""Load driver of the AKS/compose footprint bench (CRITERIA §3.5). Stdlib only.

Runs every workload as interleaved Go/Rust pairs (pair k: Go first if k is even, Rust first if
odd), one implementation active at a time, on node pods that stay up for the whole session.
Every run starts from a fresh datadir. The node pods are driven only through their meter
sidecars (meter.py); CPU and memory come from the node container's cgroup over the window the
driver opens and closes. Each run record goes to the hub as results/run-<workload>-<k>-<impl>.json.

Environment:
  HUB_URL       http://hub:9200
  GO_NODES      comma list of the 4 Go node pod hosts      (compose: go-0,...; k8s: go-0.go,...)
  RUST_NODES    comma list of the 4 Rust node pod hosts
  SRC_NODE      host of the Go node that serves the chain for K-SYNC
  WORKLOADS     default "K-W4 K-SYNC K-RPC K-NET-clique K-NET-ibft K-NET-qbft"
                K-MIX-<clique|ibft|qbft>: deploy readiness (STATUS "Deploy readiness" (4), (5)):
                one network of 2 Go + 2 Rust validators in both arrangements, under the K-NET
                load; blocks and the functional digest must be equal on all nodes; one Rust
                member is stopped and restarted on its datadir mid-run and must keep its data
                and follow the network. Not a footprint workload.
  PAIRS         interleaved pairs per workload (default 5; the verdict needs >= MIN_PAIRS)
  TX_LIMIT      K-NET: first N of the 6,000 transactions (0 = all; smoke runs only)
  TX_RATE       K-NET: transactions per second (default 50)
  RPC_RATE, RPC_SECONDS   K-RPC open-loop request rate and duration (default 100/s, 120 s)
  SESSION       name prefix of the result files (default: UTC time)
"""
import hashlib
import json
import os
import random
import sys
import threading
import time
import urllib.request

HUB = os.environ.get("HUB_URL", "http://hub:9200")
GO = os.environ.get("GO_NODES", "go-0,go-1,go-2,go-3").split(",")
RUST = os.environ.get("RUST_NODES", "rust-0,rust-1,rust-2,rust-3").split(",")
SRC = os.environ.get("SRC_NODE", "src-0")
WORKLOADS = os.environ.get("WORKLOADS", "K-W4 K-SYNC K-RPC K-NET-clique K-NET-ibft K-NET-qbft").split()
PAIRS = int(os.environ.get("PAIRS", "5"))
TX_LIMIT = int(os.environ.get("TX_LIMIT", "0"))
TX_RATE = float(os.environ.get("TX_RATE", "50"))
RPC_RATE = float(os.environ.get("RPC_RATE", "100"))
RPC_SECONDS = float(os.environ.get("RPC_SECONDS", "120"))
SESSION = os.environ.get("SESSION") or time.strftime("%Y%m%dT%H%M%SZ", time.gmtime())
METER_PORT, RPC_PORT, P2P_PORT = 9100, 8545, 30303
NETWORK_ID = 2026
API = "eth,net,web3,admin,debug,txpool,clique,istanbul,miner,personal,raft"
RAFT_PORT = 50400


def log(*a):
    print(time.strftime("%H:%M:%S"), *a, flush=True)


# ---------------------------------------------------------------- http helpers
def http(method, url, obj=None, timeout=600, raw=None):
    data = raw if raw is not None else (json.dumps(obj).encode() if obj is not None else None)
    req = urllib.request.Request(url, data=data, method=method, headers={"Content-Type": "application/json"})
    with urllib.request.urlopen(req, timeout=timeout) as r:
        b = r.read()
    return json.loads(b) if b[:1] in (b"{", b"[") else b


class Meter:
    def __init__(self, host):
        self.host, self.base = host, f"http://{host}:{METER_PORT}"

    def post(self, path, obj=None, timeout=600):
        r = http("POST", self.base + path, obj or {}, timeout)
        if isinstance(r, dict) and r.get("error"):
            raise RuntimeError(f"{self.host}{path}: {r['error']}")
        return r

    def get(self, path):
        return http("GET", self.base + path)

    def job(self, jid, script, wait=True, timeout=3600):
        self.post("/job", {"id": jid, "script": script})
        if not wait:
            return None
        end = time.time() + timeout
        while time.time() < end:
            st = self.get("/job/" + jid)
            if st["exit"] is not None:
                if st["exit"] != 0:
                    raise RuntimeError(f"{self.host} job {jid} exit {st['exit']}: {st['log_tail'][-1500:]}")
                return st
            time.sleep(0.5)
        raise RuntimeError(f"{self.host} job {jid} timed out")


class RPC:
    def __init__(self, host, timeout=120):
        self.url, self.timeout, self.id = f"http://{host}:{RPC_PORT}", timeout, 0
        self.lock = threading.Lock()

    def raw(self, method, params):
        with self.lock:
            self.id += 1
            i = self.id
        return http("POST", self.url, {"jsonrpc": "2.0", "id": i, "method": method, "params": params}, self.timeout)

    def call(self, method, *params):
        r = self.raw(method, list(params))
        if "error" in r:
            raise RuntimeError(f"{self.url} {method}: {r['error']}")
        return r["result"]


def wait_rpc(host, timeout=180):
    end = time.time() + timeout
    while time.time() < end:
        try:
            return RPC(host, 5).call("eth_blockNumber")
        except Exception:
            time.sleep(1)
    raise RuntimeError(f"{host}: RPC not up")


def digest(obj):
    return hashlib.sha256(json.dumps(obj, sort_keys=True, separators=(",", ":")).encode()).hexdigest()


def inputs_json(rel):
    v = http("GET", f"{HUB}/inputs/{rel}")
    return json.loads(v) if isinstance(v, (bytes, str)) else v


# ---------------------------------------------------------------- node command lines
def geth_args(validator=None, unlock=None, syncmode="full", raft=False):
    """same flags for both implementations (interop/adapters/go.py), container-local addresses"""
    a = ("geth --datadir /work/dd --nodiscover --nat none --ipcdisable --nousb"
         f" --networkid {NETWORK_ID} --syncmode {syncmode} --gcmode archive --port {P2P_PORT}"
         f" --http --http.addr 0.0.0.0 --http.port {RPC_PORT} --http.vhosts '*' --http.api {API}"
         " --nodekey /work/nodekey --verbosity 3 --allow-insecure-unlock")
    if unlock:
        a += f" --keystore /work/inputs/net/keystore --unlock {unlock} --password /work/inputs/net/password.txt"
    if raft:
        # interop/adapters/go.py raft flags; raft ids are positions in static-nodes.json + 1
        a += f" --raft --raftport {RAFT_PORT} --raftblocktime 50"
    elif validator:
        a += f" --mine --miner.threads 1 --miner.etherbase {validator}"
    return a


def node_args(engine, addr):
    return geth_args(validator=addr, unlock=addr if engine == "clique" else None, raft=engine == "raft")


PRELUDE = "set -eu\nexport PRIVATE_CONFIG=ignore\ncd /work\n"


def prep(m, genesis, nodekey, extra=""):
    """fresh datadir, init (outside every window)"""
    m.job("prep", PRELUDE + f"rm -rf /work/dd /work/export.rlp\ncp /work/inputs/{nodekey} /work/nodekey\n"
          f"geth --datadir /work/dd --nousb init /work/inputs/{genesis}\n" + extra)


# ---------------------------------------------------------------- workloads
def k_w4(nodes, rec):
    m = Meter(nodes[0])
    m.post("/fetch", {"files": ["bench/genesis-clique.json", "bench/chain-w4.gen.rlp", "net/nodekey-0"]})
    prep(m, "bench/genesis-clique.json", "net/nodekey-0")
    rec["window"] = None
    m.post("/window/start")
    try:
        m.job("import", PRELUDE + "geth --datadir /work/dd --nousb --gcmode archive --networkid 2026 import /work/inputs/bench/chain-w4.gen.rlp\n")
    finally:
        rec["window"] = {nodes[0]: m.post("/window/end")}
    m.job("export", PRELUDE + "geth --datadir /work/dd --nousb export /work/export.rlp 1 3000\n")
    got = m.get("/sha256?path=export.rlp")["sha256"]
    want = m.get("/sha256?path=inputs/bench/chain-w4.gen.rlp")["sha256"]
    rec["functional"] = {"export_equals_input": got == want}


def start_node(m, jid, args):
    m.job(jid, PRELUDE + "exec " + args + "\n", wait=False)


def k_sync(nodes, rec, src_ready):
    m = Meter(nodes[0])
    keys = inputs_json("net/keys.json")
    m.post("/fetch", {"files": ["bench/genesis-clique.json", "net/nodekey-1"]})
    prep(m, "bench/genesis-clique.json", "net/nodekey-1")
    m.post("/static", {"path": "dd/static-nodes.json", "peers": [{"pubkey": keys["nodes"][4]["pubkey"], "host": SRC, "port": P2P_PORT}]})
    want = src_ready["head"]
    m.post("/window/start")
    try:
        start_node(m, "node", geth_args())
        wait_rpc(nodes[0])
        r = RPC(nodes[0])
        end = time.time() + 3600
        while time.time() < end and int(r.call("eth_blockNumber"), 16) < want["number"]:
            time.sleep(0.5)
    finally:
        rec["window"] = {nodes[0]: m.post("/window/end")}
    blk = r.call("eth_getBlockByNumber", hex(want["number"]), False)
    reads = [r.raw("eth_getBalance", [s["address"], hex(want["number"])]).get("result") for s in keys["senders"]]
    m.post("/stop", {"timeout": 60})
    rec["functional"] = {"head_hash": blk["hash"], "head_equal_source": blk["hash"] == want["hash"], "reads": digest(reads)}


def prepare_src():
    """Go node with the W4 chain imported (archive), serving it to the K-SYNC syncers"""
    m = Meter(SRC)
    m.post("/fetch", {"files": ["bench/genesis-clique.json", "bench/chain-w4.gen.rlp", "net/nodekey-4"]})
    prep(m, "bench/genesis-clique.json", "net/nodekey-4",
         "geth --datadir /work/dd --nousb --gcmode archive --networkid 2026 import /work/inputs/bench/chain-w4.gen.rlp\n")
    start_node(m, "node", geth_args())
    wait_rpc(SRC)
    h = RPC(SRC).call("eth_getBlockByNumber", "latest", False)
    return {"head": {"number": int(h["number"], 16), "hash": h["hash"]}}


def rpc_requests(host):
    """the fixed K-RPC request list: same seed, same list for every run and implementation"""
    keys = inputs_json("bench/keys.json")
    r = RPC(host)
    rnd = random.Random(20261202)
    txh = []
    for h in rnd.sample(range(1, 3001), 120):     # tx hashes of the chain, read outside the window
        b = r.call("eth_getBlockByNumber", hex(h), False)
        txh += b["transactions"][:2]
    senders = [s["address"] for s in keys["senders"]]
    reqs = []
    n = int(RPC_RATE * RPC_SECONDS)
    for i in range(n):
        h = rnd.randint(0, 3000)
        k = i % 6
        if k == 0:
            reqs.append(("eth_getBlockByNumber", [hex(h), True]))
        elif k == 1:
            reqs.append(("eth_getTransactionReceipt", [rnd.choice(txh)]))
        elif k == 2:
            reqs.append(("eth_getBalance", [rnd.choice(senders), hex(h)]))
        elif k == 3:
            reqs.append(("eth_call", [{"to": keys["counter"], "data": "0x" + rnd.choice(senders)[2:].lower().rjust(64, "0")}, hex(h)]))
        elif k == 4:
            lo = rnd.randint(0, 2900)
            reqs.append(("eth_getLogs", [{"fromBlock": hex(lo), "toBlock": hex(lo + 100), "address": keys["counter"]}]))
        else:
            reqs.append(("eth_getStorageAt", [keys["heavy"], "0x0", hex(h)]))
    return reqs


def k_rpc(nodes, rec):
    m = Meter(nodes[0])
    m.post("/fetch", {"files": ["bench/genesis-clique.json", "bench/chain-w4.gen.rlp", "net/nodekey-0"]})
    prep(m, "bench/genesis-clique.json", "net/nodekey-0",
         "geth --datadir /work/dd --nousb --gcmode archive --networkid 2026 import /work/inputs/bench/chain-w4.gen.rlp\n")
    start_node(m, "node", geth_args())
    wait_rpc(nodes[0])
    reqs = rpc_requests(nodes[0])
    answers = [None] * len(reqs)
    errors = []
    nxt = [0]
    lock = threading.Lock()
    t0 = time.time() + 1

    def worker():
        r = RPC(nodes[0])
        while True:
            with lock:
                i = nxt[0]
                nxt[0] += 1
            if i >= len(reqs):
                return
            due = t0 + i / RPC_RATE          # open loop: request i is due at t0 + i/rate
            d = due - time.time()
            if d > 0:
                time.sleep(d)
            try:
                x = r.raw(*reqs[i])
                answers[i] = x.get("result", {"error": x.get("error")})
            except Exception as e:
                errors.append(repr(e)[:200])
                answers[i] = {"transport_error": True}

    m.post("/window/start")
    try:
        ths = [threading.Thread(target=worker) for _ in range(16)]
        for t in ths:
            t.start()
        for t in ths:
            t.join()
    finally:
        rec["window"] = {nodes[0]: m.post("/window/end")}
    rec["detail"] = {"requests": len(reqs), "transport_errors": len(errors), "late_s": round(time.time() - t0 - RPC_SECONDS, 2)}
    m.post("/stop", {"timeout": 60})
    rec["functional"] = {"answers": digest(answers), "transport_errors": len(errors)}


def k_net(nodes, rec, engine, restart=None):
    keys = inputs_json("net/keys.json")
    bkeys = inputs_json("bench/keys.json")
    with urllib.request.urlopen(f"{HUB}/inputs/bench/txs-w5.jsonl", timeout=600) as r:
        txs = [json.loads(l) for l in r.read().decode().splitlines() if l.strip()]
    extra = txs[TX_LIMIT:TX_LIMIT + 40] if TX_LIMIT else []   # sent while a member is down (restart check)
    if TX_LIMIT:
        txs = txs[:TX_LIMIT]
    ms = [Meter(h) for h in nodes]
    gen = "net/genesis-raft.json" if engine == "raft" else f"net/genesis-{engine}4.json"
    for i, m in enumerate(ms):
        m.post("/fetch", {"files": [gen, f"net/nodekey-{i}", f"net/keystore/node{i}.json", "net/password.txt"]})
        prep(m, gen, f"net/nodekey-{i}")
        if engine == "raft":   # the ordered cluster list, self included (Go raft reads it at start)
            peers = [{"pubkey": keys["nodes"][j]["pubkey"], "host": nodes[j], "port": P2P_PORT, "raftport": RAFT_PORT} for j in range(4)]
        else:
            peers = [{"pubkey": keys["nodes"][j]["pubkey"], "host": nodes[j], "port": P2P_PORT} for j in range(4) if j != i]
        m.post("/static", {"path": "dd/static-nodes.json", "peers": peers})
    for i, m in enumerate(ms):
        start_node(m, "node", node_args(engine, keys["nodes"][i]["address"]))
    for h in nodes:
        wait_rpc(h)
    end = time.time() + 180
    while time.time() < end:
        try:
            if min(len(RPC(h).call("admin_peers")) for h in nodes) >= 3 and (engine == "raft" or int(RPC(nodes[0]).call("eth_blockNumber"), 16) >= 1):
                break
        except Exception:
            pass
        time.sleep(1)
    rec["detail"] = {"peers": [len(RPC(h).call("admin_peers")) for h in nodes]}
    for m in ms:
        m.post("/window/start")
    try:
        stats = run_load(nodes, txs, bkeys)
        rec["detail"]["load"] = stats
        mined = wait_mined(nodes[0], txs)
    finally:
        rec["window"] = {m.host: m.post("/window/end") for m in ms}
    fds = [functional(h, txs, bkeys) for h in nodes]
    heads = [int(RPC(h).call("eth_blockNumber"), 16) for h in nodes]
    lo = min(heads)
    mism = sum(1 for hgt in range(0, lo + 1, max(1, lo // 200))
               if len({RPC(h).call("eth_getBlockByNumber", hex(hgt), False)["hash"] for h in nodes}) != 1)
    rec["functional"] = {"all_mined": mined, "send_errors": stats["send_errors"], "digest": fds[0],
                         "same_on_all_nodes": all(f == fds[0] for f in fds), "height_hash_mismatches": mism}
    if restart is not None:
        rec["restart"] = restart_check(ms, nodes, restart, keys, engine, extra)
    for m in ms:
        m.post("/stop", {"timeout": 60})


def restart_check(ms, nodes, i, keys, engine, extra):
    """deploy readiness (5): node i is stopped and restarted on its own datadir while the other
    three go on sealing; it must come back at or above its old head (its data kept) and then
    follow the network, with the same block hashes as the others"""
    h0 = int(RPC(nodes[i]).call("eth_blockNumber"), 16)
    ms[i].post("/stop", {"timeout": 60})
    others = [h for j, h in enumerate(nodes) if j != i]
    r = RPC(others[0])
    for t in extra:   # blocks while the member is down (raft makes no empty blocks)
        r.raw("eth_sendRawTransaction", [t["raw"]])
    mined_while_down = wait_mined(others[0], extra, timeout=120) if extra else None
    time.sleep(10)
    during = int(r.call("eth_blockNumber"), 16)
    start_node(ms[i], "node", node_args(engine, keys["nodes"][i]["address"]))
    wait_rpc(nodes[i])
    back = int(RPC(nodes[i]).call("eth_blockNumber"), 16)
    target = int(r.call("eth_blockNumber"), 16) + (0 if engine == "raft" else 5)
    end, cur = time.time() + 300, back
    while time.time() < end:
        cur = int(RPC(nodes[i]).call("eth_blockNumber"), 16)
        if cur >= target:
            break
        time.sleep(1)
    lo = min(int(RPC(h).call("eth_blockNumber"), 16) for h in nodes)
    mism = sum(1 for hgt in range(max(0, h0 - 20), lo + 1)
               if len({RPC(h).call("eth_getBlockByNumber", hex(hgt), False)["hash"] for h in nodes}) != 1)
    out = {"node": nodes[i], "head_before_stop": h0, "network_head_while_down": during, "head_after_restart": back,
           "caught_up_to": cur, "target": target, "hash_mismatches_after": mism, "txs_while_down": len(extra),
           "mined_while_down": mined_while_down}
    moved = during > h0 or (engine == "raft" and not extra)
    out["pass"] = back >= h0 and cur >= target and mism == 0 and moved and mined_while_down is not False
    return out


def run_load(hosts, txs, keys):
    """W5/W6 load (bench/lib/load.py) over host endpoints: txs at TX_RATE in total, sender s to
    hosts[s % 4], plus eth_call at 20/s and eth_getLogs at 5/s until the last tx is sent"""
    stats = {"sent": 0, "send_errors": 0, "calls": 0, "call_errors": 0, "logs": 0, "logs_errors": 0}
    lock, done = threading.Lock(), threading.Event()
    per = {h: [] for h in hosts}
    for t in txs:
        per[hosts[t["sender"] % len(hosts)]].append(t)

    def paced(rate, fn, stop_when=None):
        nxt = time.time()
        while not (stop_when and stop_when()):
            d = nxt - time.time()
            if d > 0:
                time.sleep(d)
            nxt += 1.0 / rate
            if fn() is False:
                return

    def sender(h, mine):
        r, it = RPC(h), iter(mine)

        def one():
            t = next(it, None)
            if t is None:
                return False
            try:
                x = r.raw("eth_sendRawTransaction", [t["raw"]])
                bad = "error" in x or x.get("result", "").lower() != t["hash"].lower()
            except Exception:
                bad = True
            with lock:
                stats["sent"] += 1
                stats["send_errors"] += bad
        paced(TX_RATE / len(hosts), one)

    senders = [s["address"] for s in keys["senders"]]
    ci = [0]

    def caller():
        r = RPC(hosts[0])

        def one():
            data = "0x" + senders[ci[0] % len(senders)][2:].lower().rjust(64, "0")
            ci[0] += 1
            try:
                bad = "error" in r.raw("eth_call", [{"to": keys["counter"], "data": data}, "latest"])
            except Exception:
                bad = True
            with lock:
                stats["calls"] += 1
                stats["call_errors"] += bad
        paced(20.0, one, done.is_set)

    def logger():
        r = RPC(hosts[-1])

        def one():
            try:
                head = int(r.call("eth_blockNumber"), 16)
                bad = "error" in r.raw("eth_getLogs", [{"fromBlock": hex(max(0, head - 20)), "toBlock": hex(head), "address": keys["counter"]}])
            except Exception:
                bad = True
            with lock:
                stats["logs"] += 1
                stats["logs_errors"] += bad
        paced(5.0, one, done.is_set)

    ths = [threading.Thread(target=sender, args=(h, per[h])) for h in hosts]
    rd = [threading.Thread(target=caller), threading.Thread(target=logger)]
    for t in ths + rd:
        t.start()
    for t in ths:
        t.join()
    done.set()
    for t in rd:
        t.join()
    return stats


def wait_mined(host, txs, timeout=900):
    r, last = RPC(host), {}
    for t in txs:
        last[t["sender"]] = t
    pending, end = list(last.values()), time.time() + timeout
    while pending and time.time() < end:
        pending = [t for t in pending if r.call("eth_getTransactionReceipt", t["hash"]) is None]
        if pending:
            time.sleep(0.5)
    return not pending


def functional(host, txs, keys):
    """bench/lib/load.py functional_digest, root_deterministic=True (zero gas price, no reward)"""
    r = RPC(host)
    rec, mx = [], 0
    for t in txs:
        x = r.call("eth_getTransactionReceipt", t["hash"])
        if x is None:
            rec.append({"hash": t["hash"], "missing": True})
            continue
        mx = max(mx, int(x["blockNumber"], 16))
        rec.append({"hash": t["hash"], "status": x.get("status"), "gasUsed": x.get("gasUsed"), "contractAddress": x.get("contractAddress"),
                    "logs": [{"address": l["address"], "topics": l["topics"], "data": l["data"]} for l in x.get("logs", [])]})
    rec.sort(key=lambda z: z["hash"])
    reads = {}
    for s in keys["senders"]:
        reads["counter:" + s["address"]] = r.call("eth_call", {"to": keys["counter"], "data": "0x" + s["address"][2:].lower().rjust(64, "0")}, "latest")
        reads["balance:" + s["address"]] = r.call("eth_getBalance", s["address"], "latest")
        reads["nonce:" + s["address"]] = r.call("eth_getTransactionCount", s["address"], "latest")
    root = r.call("eth_getBlockByNumber", hex(mx), False)["stateRoot"] if mx else None
    return digest({"receipts": rec, "reads": reads, "root_after_last_tx": root})


# ---------------------------------------------------------------- session
def put(name, obj):
    http("PUT", f"{HUB}/results/{name}", raw=json.dumps(obj, indent=1, sort_keys=True).encode())


def main():
    end = time.time() + 1800
    while time.time() < end:
        try:
            if http("GET", f"{HUB}/ready")["ready"]:
                break
        except Exception:
            pass
        time.sleep(2)
    for h in GO + RUST + [SRC]:
        end = time.time() + 600
        while True:
            try:
                st = Meter(h).get("/health")
                if st["ok"]:
                    break
            except Exception as e:
                st = repr(e)
            if time.time() > end:
                raise SystemExit(f"meter {h} not healthy: {st}")
            time.sleep(2)
    put(f"{SESSION}-session.json", {"session": SESSION, "workloads": WORKLOADS, "pairs": PAIRS, "tx_limit": TX_LIMIT,
                                    "tx_rate": TX_RATE, "rpc_rate": RPC_RATE, "rpc_seconds": RPC_SECONDS,
                                    "meters": {h: Meter(h).get("/health") for h in GO + RUST + [SRC]}, "started": time.time()})
    src_ready = prepare_src() if "K-SYNC" in WORKLOADS else None
    for w in WORKLOADS:
        for k in range(PAIRS):
            order = [("go", GO), ("rust", RUST)] if k % 2 == 0 else [("rust", RUST), ("go", GO)]
            if w.startswith("K-MIX-"):
                # one network of 2 Go + 2 Rust validators, both arrangements (validators 0,1 on
                # one implementation, 2,3 on the other); a Rust member is restarted mid-run
                order = [("goA-rustB", GO[:2] + RUST[2:4]), ("rustA-goB", RUST[:2] + GO[2:4])]
            for impl, nodes in order:
                rec = {"session": SESSION, "workload": w, "pair": k, "impl": impl, "nodes": nodes, "error": None, "t0": time.time()}
                log(f"{w} pair {k} {impl} start")
                try:
                    if w == "K-W4":
                        k_w4(nodes, rec)
                    elif w == "K-SYNC":
                        k_sync(nodes, rec, src_ready)
                    elif w == "K-RPC":
                        k_rpc(nodes, rec)
                    elif w.startswith("K-NET-"):
                        k_net(nodes, rec, w[len("K-NET-"):])
                    elif w.startswith("K-MIX-"):
                        k_net(nodes, rec, w[len("K-MIX-"):], restart=2 if impl == "goA-rustB" else 0)
                    else:
                        raise SystemExit("unknown workload " + w)
                except Exception as e:
                    import traceback
                    rec["error"] = traceback.format_exc()[-3000:]
                    for h in nodes:
                        try:
                            Meter(h).post("/stop", {"timeout": 30})
                        except Exception:
                            pass
                rec["t1"] = time.time()
                win = rec.get("window") or {}
                rec["cpu_s"] = round(sum(x["cpu_s"] for x in win.values()), 4) if win else None
                # memory verdict figure: peak anon + kernel of the node container (CRITERIA §3.5)
                rec["mem_peak_bytes"] = max(x["anon_kernel_peak_bytes"] for x in win.values()) if win else None
                rec["mem_peak_sum_bytes"] = sum(x["anon_kernel_peak_bytes"] for x in win.values()) if win else None
                rec["digest"] = digest(rec.get("functional"))
                put(f"{SESSION}-run-{w}-{k}-{impl}.json", rec)
                log(f"{w} pair {k} {impl} cpu_s={rec['cpu_s']} mem={rec['mem_peak_bytes']} digest={rec['digest'][:12]} err={'yes' if rec['error'] else 'no'}")
    if src_ready:
        Meter(SRC).post("/stop", {"timeout": 60})
    log("session done", SESSION)


if __name__ == "__main__":
    sys.exit(main())
