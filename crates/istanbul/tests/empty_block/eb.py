#!/usr/bin/env python3
"""Empty-block-period differentials for QBFT with real binaries (Go geth 24.4.1 and the Rust geth) in
one network on 127.0.0.1, driven by a scripted transaction load. Stdlib only, Python 3.9.

The owner's network is QBFT from block 0 with blockperiodseconds 10 and emptyblockperiodseconds 60,
four validators and one non-validator. Every scenario here uses the same shape (nodes 0-3 are the
validators of genesis-qbft4, node 4 is the non-validator that is read) with short periods
(default 2 s / 6 s) and one run with the real values.

  eb.py run  --tag T --net go|mix1|mix2|mix3|rust [--scenario timing|kill|restart] [options]
  eb.py compare RUN.json...      envelope comparison (see `compare`)

Nothing in the repository other than this directory is touched: the harness imports the interop
library (acceptance/interop/lib.py) read-only for node lifecycle and JSON-RPC, and writes its
workdirs and result files under $EB_WORK.

What a run records, per block (observer node 4, all five nodes must agree on hash and author):
  number, header timestamp, delta to the parent, transaction count, proposer (node index), the QBFT
  round in the header, and from the validators' logs: when the proposer's miner issued each block
  proposal request (relative to the parent's timestamp), when the PRE-PREPARE was broadcast and when
  each validator accepted it (both relative to the block's own timestamp), plus every WARN/ERROR line.
"""
import argparse
import atexit
import json
import os
import re
import shutil
import signal
import subprocess
import sys
import tempfile
import threading
import time

HERE = os.path.dirname(os.path.abspath(__file__))
REPO = os.path.abspath(os.path.join(HERE, "..", "..", "..", ".."))
INTEROP = os.path.join(REPO, "acceptance", "interop")
TOOL = os.environ.get("QUORUM_TOOLCHAIN", "/Users/henry/source/quorum-rs-toolchain")
BASE_INPUTS = os.environ.get("EB_BASE_INPUTS", f"{TOOL}/scratch/auditor/interop-inputs")
# The toolchain (TOOL) is an input only and may be read-only. Run dirs, inputs, results and the
# cold-start ledger live under the writable scratch, as in acceptance/bench/lib/common.py.
SCRATCH = os.environ.get("ACCEPTANCE_SCRATCH") or os.path.join(tempfile.gettempdir(), "quorum-rs-acceptance")
WORK = os.environ.get("EB_WORK", os.path.join(SCRATCH, "eb"))
GO_BIN = os.environ.get("GO_GETH", f"{TOOL}/gobin/geth")
RUST_BIN = os.environ.get("RUST_GETH", f"{TOOL}/scratch/storage/target-geth/debug/geth")

# interop lib reads INTEROP_INPUTS at import time: a private inputs directory with our genesis files
INPUTS = os.path.join(WORK, "inputs")
os.makedirs(INPUTS, exist_ok=True)
for _n in os.listdir(BASE_INPUTS):
    _d = os.path.join(INPUTS, _n)
    if not os.path.lexists(_d):
        os.symlink(os.path.join(BASE_INPUTS, _n), _d)
os.environ["INTEROP_INPUTS"] = INPUTS
sys.path.insert(0, INTEROP)
import lib  # noqa: E402

ADAPTER = os.path.join(HERE, "adapter.py")

NETS = {
    "go": "ggggg",
    "mix1": "rgggg",   # the owner's first step: one Go validator replaced by the Rust node
    "mix2": "rgrgg",
    "mix3": "grrrr",   # three Rust validators and the Rust observer with one Go validator
    "mix4": "grrrg",
    "rust": "rrrrr",
}
NVAL = 4


def log(*a):
    lib.log(*a)


# ------------------------------------------------------------------ small helpers

def rlp_item(b, i):
    """(value, next index) of the RLP item at b[i]; lists come back as Python lists."""
    p = b[i]
    if p < 0x80:
        return b[i:i + 1], i + 1
    if p < 0xb8:
        n = p - 0x80
        return b[i + 1:i + 1 + n], i + 1 + n
    if p < 0xc0:
        ll = p - 0xb7
        n = int.from_bytes(b[i + 1:i + 1 + ll], "big")
        s = i + 1 + ll
        return b[s:s + n], s + n
    if p < 0xf8:
        n, s = p - 0xc0, i + 1
    else:
        ll = p - 0xf7
        n = int.from_bytes(b[i + 1:i + 1 + ll], "big")
        s = i + 1 + ll
    out, j = [], s
    while j < s + n:
        v, j = rlp_item(b, j)
        out.append(v)
    return out, s + n


def header_round(extra_hex):
    """QBFT round number in the header extra-data: the RLP list
    [vanity, validators, vote, round, committed seals]."""
    b = bytes.fromhex(extra_hex[2:])
    lst, _ = rlp_item(b, 0)
    return int.from_bytes(lst[3], "big")


LOG_RE = re.compile(r"^(INFO|WARN|ERROR|CRIT|DEBUG|TRACE)\s*\[(\d\d)-(\d\d)\|(\d\d):(\d\d):(\d\d)\.(\d{3})\]\s(.*)$")


def log_time(m, year):
    return time.mktime((year, int(m.group(2)), int(m.group(3)), int(m.group(4)), int(m.group(5)), int(m.group(6)), 0, 0, -1)) \
        + int(m.group(7)) / 1000.0


def kv(msg, key):
    m = re.search(r"\b" + re.escape(key) + r"=(\S+)", msg)
    return m.group(1) if m else None


# ------------------------------------------------------------------ the network

class Net:
    def __init__(self, tag, kinds, period, empty, req_timeout, node_flags=None, bins=None, workroot=None, rust_env=None):
        self.tag, self.kinds = tag, kinds
        self.rust_env = dict(rust_env or {})
        self.period, self.empty, self.req_timeout = period, empty, req_timeout
        self.dir = os.path.join(workroot or os.path.join(WORK, "runs"), tag)
        if os.path.exists(self.dir):
            shutil.rmtree(self.dir)
        os.makedirs(self.dir)
        self.bins = {"g": GO_BIN, "r": RUST_BIN}
        if bins:
            self.bins.update(bins)
        self.impls = {k: lib.Impl("go" if k == "g" else "rust", self.bins[k], ADAPTER) for k in "gr"}
        self.genesis = self.write_genesis()
        self.nodes = []
        for i, k in enumerate(kinds):
            n = lib.Node(self.impls[k], i, self.dir, self.genesis, "qbft", validator=(i < NVAL), name=f"n{i}{k}")
            n.s.extra_args = list((node_flags or {}).get(i, [])) + list((node_flags or {}).get("all", []))
            n.s.extra_env = dict(rust_env or {}) if k == "r" else {}
            self.nodes.append(n)
        for n in self.nodes:
            n.s.static_peers = [o.enode() for o in self.nodes if o is not n]
        self.addr_idx = {n.s.address.lower(): i for i, n in enumerate(self.nodes)}
        self.heads = {}          # number -> wall time first seen by the observer
        self.stop_poll = False
        self.t0 = None
        self.events = []         # harness events: (wall, text)

    def write_genesis(self):
        g = json.load(open(os.path.join(BASE_INPUTS, "genesis-qbft4.json")))
        g["config"]["qbft"] = {"policy": 0, "epochlength": 30000, "ceil2Nby3Block": 0, "testQBFTBlock": 0,
                               "blockperiodseconds": self.period, "emptyblockperiodseconds": self.empty}
        if self.req_timeout:   # 0: leave it out, as the owner's genesis does (Go's default is then 10 s)
            g["config"]["qbft"]["requesttimeoutseconds"] = self.req_timeout
        g["timestamp"] = hex(int(time.time()) - 100)
        p = os.path.join(self.dir, "genesis.json")
        json.dump(g, open(p, "w"), indent=1)
        return p

    def note(self, text):
        self.events.append((time.time(), text))
        log(f"[{self.tag}] {text}")

    def start(self):
        for n in self.nodes:
            n.init()
        t_start = time.time()
        errs = []

        def go(n):
            try:
                n.start()
            except Exception as e:  # noqa: BLE001
                errs.append(f"{n.name}: {e}")
        ths = [threading.Thread(target=go, args=(n,)) for n in self.nodes]
        for t in ths:
            t.start()
        for t in ths:
            t.join()
        if errs:
            raise lib.HarnessFail("start: " + "; ".join(errs))
        self.t0 = time.time()
        deadline = time.time() + float(os.environ.get("EB_PEER_WAIT", "60"))
        while time.time() < deadline:
            cnt = [len(n.rpc().call("admin_peers")) for n in self.nodes]
            if min(cnt) >= len(self.nodes) - 1:
                break
            time.sleep(0.5)
        else:
            raise lib.HarnessFail(f"peering incomplete: {cnt}")
        lib.check_genesis(self.nodes)
        self.mesh_seconds = round(time.time() - t_start, 1)
        self.note(f"network up, peers {cnt}, started {self.mesh_seconds} s ago")

    # observer: node 4 (a non-validator): poll its head at 20 ms
    def observe(self):
        obs = self.nodes[4].rpc(timeout=10)
        last = -1

        def loop():
            nonlocal last
            while not self.stop_poll:
                try:
                    h = int(obs.call("eth_blockNumber"), 16)
                    now = time.time()
                    if h != last:
                        for x in range(last + 1, h + 1):
                            self.heads.setdefault(x, now)
                        last = h
                except Exception:  # noqa: BLE001
                    pass
                time.sleep(0.02)
        self.poll = threading.Thread(target=loop, daemon=True)
        self.poll.start()

    def head(self):
        return max(self.heads) if self.heads else 0

    def wait_head(self, target, timeout):
        end = time.time() + timeout
        while time.time() < end:
            if self.head() >= target:
                return True
            time.sleep(0.01)
        return False

    def wait_new_head(self, above, timeout):
        return self.wait_head(above + 1, timeout)

    def drop_data(self):
        """the databases and keystores of a finished run (the logs stay until the run is reported)"""
        for n in self.nodes:
            shutil.rmtree(n.s.datadir, ignore_errors=True)
            shutil.rmtree(n.s.keystore_dir, ignore_errors=True)

    def stop(self):
        self.stop_poll = True
        for n in self.nodes:
            n.stop(kill=True, grace=10)

    # transactions: presigned (sender 0, nonces in order)
    def load_txs(self):
        self.txs = []
        for l in open(os.path.join(BASE_INPUTS, "txs-w5.jsonl")):
            t = json.loads(l)
            if t["sender"] == 0:
                self.txs.append(t["raw"])
        self.tx_next = 0
        self.sent = []   # (wall, observer head at that time, count)

    def send_tx(self, nodes=None):
        raw = self.txs[self.tx_next]
        self.tx_next += 1
        targets = nodes if nodes is not None else range(len(self.nodes))
        res = {}

        def one(i):
            try:
                res[i] = self.nodes[i].rpc(timeout=10).call("eth_sendRawTransaction", raw)
            except Exception as e:  # noqa: BLE001
                res[i] = "ERR " + str(e)[:80]
        ths = [threading.Thread(target=one, args=(i,)) for i in targets]
        for t in ths:
            t.start()
        for t in ths:
            t.join()
        ok = [i for i, v in res.items() if not str(v).startswith("ERR")]
        if not ok:
            raise lib.HarnessFail(f"tx {self.tx_next - 1} rejected everywhere: {res}")
        self.sent.append((time.time(), self.head()))

    # ---------------------------------------------------------------- results
    def collect(self, upto):
        """per-height rows from every node; all must agree on hash and author"""
        views = []
        self.live = [i for i, n in enumerate(self.nodes) if n.alive()]
        for i in self.live:
            n = self.nodes[i]
            r = n.rpc(timeout=60)
            bl = r.batch([("eth_getBlockByNumber", [hex(h), False]) for h in range(upto + 1)])
            views.append(bl)
        rows, agree = [], True
        prev_t = None
        for h in range(upto + 1):
            blk = [v[h] for v in views]
            keys = {(b["hash"], b["miner"].lower()) for b in blk if isinstance(b, dict) and "hash" in b}
            if len(keys) != 1:
                agree = False
            b = blk[self.live.index(4)]
            t = int(b["timestamp"], 16)
            row = {"n": h, "t": t, "dt": (t - prev_t) if prev_t is not None else None, "txs": len(b["transactions"]),
                   "proposer": self.addr_idx.get(b["miner"].lower(), -1) if h > 0 else None,
                   "round": header_round(b["extraData"]) if h > 0 else None,
                   "seen": self.heads.get(h), "agree": len(keys) == 1}
            rows.append(row)
            prev_t = t
        return rows, agree

    def parse_logs(self):
        year = time.localtime().tm_year
        out = {}
        for i, n in enumerate(self.nodes[:NVAL]):
            ev = []
            warn = []
            started = False
            for line in open(n.logfile, errors="replace"):
                if line.startswith("### start"):
                    started = True
                m = LOG_RE.match(line.rstrip("\n"))
                if not m:
                    continue
                lvl, msg = m.group(1), m.group(8)
                t = log_time(m, year)
                if lvl in ("WARN", "ERROR", "CRIT"):
                    warn.append((t, lvl, re.sub(r"\s+", " ", msg)[:200]))
                seq = kv(msg, "current.sequence")
                rnd = kv(msg, "current.round")
                for key, name in (("QBFT: handle block proposal request", "request"),
                                  ("QBFT: broadcast PRE-PREPARE message", "broadcast"),
                                  ("QBFT: accepted PRE-PREPARE message", "accepted"),
                                  ("QBFT: TIMER CHANGING ROUND", "timeout"),
                                  ("QBFT: broadcast ROUND-CHANGE message", "bc_roundchange"),
                                  ("QBFT: PRE-PREPARE block proposal is in the future", "future")):
                    if msg.startswith(key):
                        ev.append({"ev": name, "t": t, "seq": int(seq) if seq else None, "round": int(rnd) if rnd else None})
                if msg.startswith("EmptyBlockPeriod detected"):
                    ev.append({"ev": "delay", "t": t, "block_time": kv(msg, "BlockTime")})
                if msg.startswith("QBFT: start new round"):
                    ev.append({"ev": "newround", "t": t, "seq": int(kv(msg, "next.seq")), "round": int(kv(msg, "next.round")),
                               "proposer": (kv(msg, "next.proposer") or "").lower()})
            out[i] = {"events": ev, "warn": warn}
        return out

    def annotate(self, rows, logs):
        """per-block proposal timing from the logs (seconds, relative: request to the parent
        timestamp, broadcast and accept to the block's own timestamp)"""
        for r in rows:
            h = r["n"]
            if h == 0:
                continue
            p = r["proposer"]
            parent_t = rows[h - 1]["t"]
            reqs = []
            if p in logs:
                reqs = [round(e["t"] - parent_t, 3) for e in logs[p]["events"] if e["ev"] == "request" and e["seq"] == h]
            r["requests"] = reqs
            bc = []
            for i, l in logs.items():
                for e in l["events"]:
                    if e["ev"] == "broadcast" and e["seq"] == h:
                        bc.append((round(e["t"] - r["t"], 3), i, e["round"]))
            r["broadcast"] = sorted(bc)
            acc = []
            for i, l in logs.items():
                for e in l["events"]:
                    if e["ev"] == "accepted" and e["seq"] == h:
                        acc.append(round(e["t"] - r["t"], 3))
            r["accepted_min"] = min(acc) if acc else None
            r["accepted_max"] = max(acc) if acc else None
            r["seen_rel"] = round(r["seen"] - r["t"], 3) if r.get("seen") else None

    def result(self, scenario, extra=None):
        upto = self.head()
        rows, agree = self.collect(upto)
        logs = self.parse_logs()
        self.annotate(rows, logs)
        warns = {}
        for i, l in logs.items():
            for t, lvl, msg in l["warn"]:
                key = f"n{i}{self.kinds[i]} {lvl} {msg}"
                warns.setdefault(key, 0)
                warns[key] += 1
        return {"tag": self.tag, "scenario": scenario, "net": "".join(self.kinds), "period": self.period, "empty": self.empty,
                "request_timeout": self.req_timeout, "agree": agree, "t0": self.t0, "mesh_seconds": self.mesh_seconds, "rows": rows, "warnings": warns,
                "sent": [(round(t - self.t0, 3), h) for t, h in self.sent],
                "events": [(round(t - self.t0, 3), s) for t, s in self.events],
                "logs": {i: {"rounds": [[round(e["t"] - self.t0, 3), e["seq"], e["round"]] for e in l["events"] if e["ev"] == "newround"],
                             "timeouts": [round(e["t"] - self.t0, 3) for e in l["events"] if e["ev"] == "timeout"],
                             "future": [round(e["t"] - self.t0, 3) for e in l["events"] if e["ev"] == "future"]}
                         for i, l in logs.items()},
                "bins": {k: self.bins[k] for k in "gr"}, **(extra or {})}


# ------------------------------------------------------------------ scenarios

def steps_for(period, empty):
    """The scripted transaction arrivals. Every step waits for the observer's head to advance past
    the head at the previous step, sleeps d seconds after that new head was first seen and then
    sends `count` transactions `spacing` seconds apart. (Offsets are relative to the head, which is
    when every miner builds its next block; the recommit interval of the miner is 3 s.)"""
    P, E = period, empty
    f = (E - P)
    s = [
        ("just after the empty block was requested", 0.25, 1, 0),
        ("inside the block-period wait", P / 2.0, 1, 0),
        ("exactly at the block-period boundary", P, 1, 0),
        ("just after the request left Seal (inside the empty-block delay)", P + 0.25, 1, 0),
        ("middle of the empty-block delay", P + f / 2.0, 1, 0),
        ("just before the empty block is released", E - 0.4, 1, 0),
        ("burst of 5 transactions 50 ms apart", 0.3, 5, 0.05),
        ("burst of 4 inside the delay", P + 0.3, 4, 0.1),
        ("a steady trickle: one per second", 0.5, 6, 1.0),
    ]
    return s


def run_timing(net, steps, tail_blocks=3, swap=None):
    """The scripted load, then silence for `tail_blocks` blocks."""
    net.load_txs()
    net.observe()
    if not net.wait_head(1, 15 * net.empty + 60):
        raise lib.HarnessFail("no block 1")
    if net.head() > 2:
        # the peer mesh took long to form (a static-peer redial) and the chain ran ahead of the script
        raise lib.HarnessFail(f"late start: head {net.head()} when the script began (run discarded)")
    last = net.head()
    for label, d, count, spacing in steps:
        if not net.wait_new_head(last, 4 * net.empty + 60):
            raise lib.HarnessFail(f"stalled before step '{label}' at head {last}")
        last = net.head()
        t_head = net.heads[last]
        time.sleep(max(0.0, t_head + d - time.time()))
        for k in range(count):
            net.send_tx()
            if spacing and k + 1 < count:
                time.sleep(spacing)
        net.note(f"step '{label}': {count} tx at head {last} + {d}s")
    # wait until the pool drains and the tail has passed
    for _ in range(tail_blocks):
        if not net.wait_new_head(net.head(), 4 * net.empty + 60):
            raise lib.HarnessFail("stalled in the silent tail")
    return {}


def swap_node(net, i, to_kind, at, t_head):
    """stop node i (SIGINT, as a pod restart) `at` seconds after t_head and start it again as `to_kind` on the same
    data directory and keystore"""
    time.sleep(max(0.0, t_head + at - time.time()))
    n = net.nodes[i]
    t_stop = time.time()
    n.stop(kill=False, grace=30)
    stopped = time.time() - t_stop
    n.impl = net.impls[to_kind]
    n.s.bin = net.bins[to_kind]
    n.s.extra_env = dict(net.rust_env) if to_kind == "r" else {}
    net.kinds[i] = to_kind
    t_start = time.time()
    n.start()
    info = {"swap_node": i, "swap_to": to_kind, "swap_after_head": round(t_stop - t_head, 2), "stop_took": round(stopped, 2),
            "start_took": round(time.time() - t_start, 2), "swap_at": round(t_start - net.t0, 2)}
    net.note(f"node {i} stopped in {info['stop_took']} s, restarted as {to_kind} (RPC after {info['start_took']} s), {at} s after the head")
    return info


def run_swap(net, steps, swap_node_idx, to_kind, at, head_before, tail_heads):
    """the deployment case: scripted txs for a few blocks, then, `at` seconds into the wait for the block after
    head `head_before`, one validator is replaced by a node of the other kind on the same datadir"""
    net.load_txs()
    net.observe()
    if not net.wait_head(1, 15 * net.empty + 60):
        raise lib.HarnessFail("no block 1")
    last = net.head()
    for label, d, count, spacing in steps:
        if not net.wait_new_head(last, 4 * net.empty + 60):
            raise lib.HarnessFail(f"stalled before step '{label}' at head {last}")
        last = net.head()
        time.sleep(max(0.0, net.heads[last] + d - time.time()))
        for k in range(count):
            net.send_tx()
            if spacing and k + 1 < count:
                time.sleep(spacing)
        net.note(f"step '{label}': {count} tx at head {last} + {d}s")
    while net.head() < head_before:
        net.wait_new_head(net.head(), 4 * net.empty + 60)
    h = net.head()
    info = swap_node(net, swap_node_idx, to_kind, at, net.heads[h])
    info["swap_head"] = h
    if not net.wait_head(h + tail_heads, (tail_heads + 2) * net.empty + 120):
        raise lib.HarnessFail(f"network did not reach {h + tail_heads} after the swap (head {net.head()})")
    return info


def tail_has(path, offset, needle):
    with open(path, errors="replace") as f:
        f.seek(offset)
        return needle in f.read()


def run_down(net, victim, blocks, with_tx, stall_s, back=None, back_after=4, tx_for=0, tx_every=3.0, back_when="rc", back_delay=3.0, restart_all=False):
    """The deployment state with no spare validator: validator `victim` is stopped (SIGINT) after block 2 and
    stays down for `blocks` blocks (every fourth of them is its turn and needs a round change among the
    remaining three). With `with_tx` one transaction every 3 s keeps blocks non-empty. With `back` ('g' or 'r') the
    validator is restarted as that kind on the same datadir `back_after` blocks later, one second after a
    surviving validator's round-change timer fired (i.e. in the middle of a round change). A stall of
    `stall_s` seconds without a new head ends the run (the wedge)."""
    net.load_txs()
    net.observe()
    if not net.wait_head(2, 15 * net.empty + 60):
        raise lib.HarnessFail("no block 2")
    if restart_all:
        # every node restarted once (a deployment where all pods have been restarted): stored snapshots are loaded
        for n in net.nodes:
            n.stop(kill=False, grace=30)
        errs = []

        def up(n):
            try:
                n.start()
            except Exception as e:  # noqa: BLE001
                errs.append(repr(e))
        ths = [threading.Thread(target=up, args=(n,)) for n in net.nodes]
        for t in ths:
            t.start()
        for t in ths:
            t.join()
        if errs:
            raise lib.HarnessFail("restart of all nodes: " + "; ".join(errs))
        net.note(f"all nodes restarted at head {net.head()}")
        h_r = net.head()
        if not net.wait_head(h_r + 2, 12 * net.empty + 180):
            raise lib.HarnessFail("chain did not continue after the restart of all nodes")
    stop_tx = threading.Event()
    info = {"victim": victim, "victim_kind": net.kinds[victim], "with_tx": with_tx, "stalled": False, "tx_for": tx_for, "tx_every": tx_every}

    def feeder():
        t_feed = time.time()
        while not stop_tx.is_set():
            time.sleep(tx_every)
            if tx_for and time.time() - t_feed > tx_for:
                net.note(f"transactions stopped after {tx_for} s")
                info["tx_stopped_at"] = round(time.time() - net.t0, 1)
                return
            try:
                live = [i for i, n in enumerate(net.nodes) if n.alive()]
                net.send_tx(nodes=live)
            except Exception:  # noqa: BLE001
                pass
    if with_tx:
        threading.Thread(target=feeder, daemon=True).start()
    h0 = net.head()
    t_stop = time.time()
    net.nodes[victim].stop(kill=False, grace=30)
    net.note(f"validator {victim} ({net.kinds[victim]}) stopped at head {h0}")
    info["down_head"] = h0
    probe = net.nodes[(victim + 1) % NVAL]
    offset = os.path.getsize(probe.logfile)
    target = h0 + blocks
    last_head, last_move = net.head(), time.time()
    restarted = back is None
    last_poll = 0.0
    while net.head() < target:
        time.sleep(0.2)
        if net.head() != last_head:
            last_head, last_move = net.head(), time.time()
        if time.time() - last_move > stall_s:
            info["stalled"] = True
            net.note(f"STALL: no new block for {stall_s} s at head {net.head()}")
            break
        if not restarted and net.head() >= h0 + back_after:
            go = False
            if back_when == "rc":
                go = tail_has(probe.logfile, offset, "TIMER CHANGING ROUND")
                if go:
                    time.sleep(1.0)
            elif time.time() - last_poll >= 1.0:
                last_poll = time.time()
                hd = net.head()
                nxt = next_proposer(net, hd + 1, timeout=2)
                want_own = back_when == "own"
                if nxt is not None and (nxt == victim) == want_own and time.time() >= net.heads[hd] + back_delay:
                    go = True
            if go:
                n = net.nodes[victim]
                n.impl = net.impls[back]
                n.s.bin = net.bins[back]
                n.s.extra_env = dict(net.rust_env) if back == "r" else {}
                net.kinds[victim] = back
                t0 = time.time()
                hd = net.head()
                n.start()
                info.update({"back_kind": back, "back_when": back_when, "back_head": hd, "back_start_took": round(time.time() - t0, 2),
                             "back_at": round(t0 - net.t0, 2), "back_after_head_s": round(t0 - net.heads[hd], 1)})
                net.note(f"validator {victim} restarted as {back} at head {hd} + {info['back_after_head_s']} s ({back_when})")
                restarted = True
        if not restarted and net.head() < h0 + back_after:
            offset = os.path.getsize(probe.logfile)   # only a round change at or after block h0 + back_after counts
    stop_tx.set()
    info["down_seconds"] = round(time.time() - t_stop, 1)
    return info


def run_idle(net, blocks, cycle=None, duration=0):
    """a healthy network until the head is `blocks` (or, with `duration`, for that many seconds). With `cycle` = (on, off, every)
    seconds a transaction goes to every node each `every` s during `on` s, then nothing for `off` s, repeated"""
    net.load_txs()
    net.observe()
    stop = threading.Event()
    if cycle:
        on, off, every = cycle

        def feeder():
            while not stop.is_set():
                t_on = time.time()
                net.note(f"transaction stream on for {on} s (one every {every} s)")
                while time.time() - t_on < on and not stop.is_set():
                    net.send_tx()
                    stop.wait(every)
                net.note(f"transaction stream off for {off} s")
                stop.wait(off)
        threading.Thread(target=feeder, daemon=True).start()
    if duration:
        t_end = time.time() + duration
        while time.time() < t_end:
            time.sleep(5)
    elif not net.wait_head(blocks, (blocks + 2) * (net.empty or net.period) * 3 + 600):
        stop.set()
        raise lib.HarnessFail(f"head {net.head()} < {blocks}")
    stop.set()
    return {"idle_blocks": blocks, "cycle": cycle, "duration": duration}


def next_proposer(net, seq, timeout=15):
    """index of the node the validators' logs name as proposer of block `seq`, round 0"""
    end = time.time() + timeout
    while time.time() < end:
        for i in range(NVAL):
            if net.nodes[i].alive():
                for line in reversed(open(net.nodes[i].logfile, errors="replace").read().splitlines()[-400:]):
                    m = LOG_RE.match(line)
                    if m and "QBFT: start new round" in m.group(8):
                        msg = m.group(8)
                        if kv(msg, "next.seq") == str(seq) and kv(msg, "next.round") == "0":
                            return net.addr_idx.get((kv(msg, "next.proposer") or "").lower(), -1)
        time.sleep(0.05)
    return None


def run_kill(net, target_kind, at, tail_heads=3, restart=False, restart_after=None):
    """Wait for a block whose proposer (of the next block) is a node of kind `target_kind`, kill that
    proposer `at` seconds after the head was seen (inside the empty-block delay: P < at < E) and
    watch the network recover; with `restart` bring it back `restart_after` seconds later."""
    net.load_txs()
    net.observe()
    if not net.wait_head(2, 15 * net.empty + 60):
        raise lib.HarnessFail("no block 2")
    victim = None
    for _ in range(12):
        h = net.head()
        t_head = net.heads[h]
        p = next_proposer(net, h + 1)
        if p is not None and net.kinds[p] == target_kind:
            victim = p
            break
        if not net.wait_new_head(h, 4 * net.empty + 60):
            raise lib.HarnessFail("stalled looking for the victim")
    if victim is None:
        raise lib.HarnessFail(f"no proposer of kind {target_kind}")
    time.sleep(max(0.0, t_head + at - time.time()))
    tk = time.time()
    net.nodes[victim].stop(kill=not restart, grace=20)
    net.note(f"{'stopped' if restart else 'killed'} n{victim}{net.kinds[victim]} (proposer of block {h + 1}) at head {h} + {at}s")
    info = {"victim": victim, "victim_kind": net.kinds[victim], "kill_head": h, "kill_after_head": round(tk - t_head, 3),
            "head_seen": round(t_head - net.t0, 3)}
    if restart:
        time.sleep(max(0.0, tk + restart_after - time.time()))
        t_start = time.time()
        net.nodes[victim].start()
        info["restart_took"] = round(time.time() - t_start, 3)
        info["restart_at"] = round(t_start - net.t0, 3)
        net.note(f"restarted n{victim}: RPC up after {info['restart_took']}s")
    target = h + 1 + tail_heads
    if not net.wait_head(target, 12 * net.empty + 120):
        raise lib.HarnessFail(f"network did not reach {target} after the kill (head {net.head()})")
    return info


def run_net(args):
    kinds = NETS[args.net]
    flags = {}
    if args.flag:
        flags["all"] = args.flag.split()
    net = Net(args.tag, list(kinds), args.period, args.empty, args.timeout, node_flags=flags,
              bins=json.loads(args.bins) if args.bins else None,
              rust_env=dict(e.split("=", 1) for e in args.env) if args.env else None)
    atexit.register(lib.cleanup)
    signal.signal(signal.SIGTERM, lambda *_: sys.exit(1))
    t = time.time()
    try:
        net.start()
        if args.scenario == "timing":
            steps = steps_for(args.period, args.empty)
            if args.steps:
                steps = steps[:args.steps]
            info = run_timing(net, steps, tail_blocks=args.tail)
        elif args.scenario == "kill":
            info = run_kill(net, args.victim, args.at)
        elif args.scenario == "idle":
            info = run_idle(net, args.blocks, tuple(float(x) for x in args.tx_cycle.split(",")) if args.tx_cycle else None, args.duration)
        elif args.scenario == "down":
            info = run_down(net, args.victim_idx, args.blocks, args.tx, args.stall, args.back, args.back_after, args.tx_for, args.tx_every, args.back_when, args.back_delay, args.restart_all)
        elif args.scenario == "swap":
            steps = steps_for(args.period, args.empty)[:args.steps or 2]
            info = run_swap(net, steps, args.swap_node, args.swap_to, args.at, args.swap_head, args.tail_heads)
        elif args.scenario == "restart":
            info = run_kill(net, args.victim, args.at, restart=True, restart_after=args.restart_after)
        else:
            raise SystemExit("unknown scenario")
        time.sleep(0.5)
        res = net.result(args.scenario, info)
        res["wall_seconds"] = round(time.time() - t, 1)
        res["load"] = os.getloadavg()
        os.makedirs(os.path.join(WORK, "results"), exist_ok=True)
        # a clean start: the first proposal reached every validator (the static-peer mesh was complete) and
        # the chain was at block 2 or below when the script began; otherwise the run says nothing about
        # the empty-block period and is kept aside
        limit = 3 if args.scenario == "timing" else 2   # blocks 1..limit-1 must be round 0
        bad = [r["n"] for r in res["rows"][1:limit] if r["round"] != 0]
        out = os.path.join(WORK, "results", args.tag + (".invalid" if bad else "") + ".json")
        res["invalid"] = f"round change in block(s) {bad} at start-up" if bad else None
        json.dump(res, open(out, "w"), indent=1)
        print_run(res)
        log("result:", out)
        net.stop()
        ledger(args, net, ok=not bad, reason=res["invalid"], res=res)
        if bad:
            keep_bad(net)
            sys.exit(3)
        net.drop_data()
    except BaseException as e:  # noqa: BLE001
        log("FAILED:", repr(e), "(workdir kept:", net.dir + ")")
        ledger(args, net, ok=False, reason=repr(e)[:200])
        keep_bad(net)
        raise
    finally:
        net.stop()
        lib.cleanup()


BAD = os.path.join(WORK, "..", "eb-badstart")
LEDGER = os.path.join(WORK, "starts.jsonl")


def ledger(args, net, ok, reason, res=None):
    """one line per cold start: arrangement, whether the start was clean, the load and the mesh time"""
    rec = {"time": time.strftime("%F %T"), "tag": args.tag, "net": "".join(net.kinds), "scenario": args.scenario, "clean": ok,
           "reason": reason, "load": os.getloadavg(), "mesh_seconds": getattr(net, "mesh_seconds", None),
           "P": args.period, "E": args.empty, "T": args.timeout}
    with open(LEDGER, "a") as f:
        f.write(json.dumps(rec) + "\n")


def keep_bad(net):
    """a run that did not start cleanly keeps its node logs (small) under eb-badstart/"""
    net.stop_poll = True
    for n in net.nodes:
        n.stop(kill=True, grace=10)
    net.drop_data()
    dst = os.path.abspath(os.path.join(BAD, f"{net.tag}-{int(time.time())}"))
    os.makedirs(os.path.dirname(dst), exist_ok=True)
    shutil.move(net.dir, dst)
    log("logs of the bad start kept in", dst)


def print_run(res):
    print(f"== {res['tag']} net={res['net']} scenario={res['scenario']} P={res['period']} E={res['empty']} T={res['request_timeout']} agree={res['agree']}")
    print(" n   t  dt txs prop rnd  req(rel parent)  bcast(rel own, node, round)   accepted[min,max]  seen")
    for r in res["rows"]:
        if r["n"] == 0:
            continue
        print(f"{r['n']:3d} {r['t'] % 1000:4d} {r['dt']:3d} {r['txs']:3d} {r['proposer']:4d} {r['round']:3d}  {str(r.get('requests')):<22} "
              f"{str(r.get('broadcast')):<34} [{r.get('accepted_min')},{r.get('accepted_max')}] {r.get('seen_rel')}")
    for k, v in sorted(res["warnings"].items()):
        print(f"   warn x{v}: {k}")


# ------------------------------------------------------------------ comparison

def load(paths):
    return [json.load(open(p)) for p in paths]


def key_rows(res):
    return {r["n"]: r for r in res["rows"] if r["n"] > 0}


def compare(paths, ref_net="g"):
    """Envelope comparison. The reference runs (net `go`, several of them) define, for every block
    number, the set of (txs, proposer, round) tuples and the range of block-time deltas that Go
    itself shows between runs. Any other run must lie inside that envelope at every block. The
    envelope width (the largest spread of the reference deltas at any block) is the jitter bound."""
    runs = load(paths)
    refs = [r for r in runs if r["net"] == ref_net * 5]
    others = [r for r in runs if r["net"] != ref_net * 5]
    if len(refs) < 2:
        print("need at least two reference (go) runs")
        return 2
    rk = [key_rows(r) for r in refs]
    top = min(max(k) for k in rk)
    width, racy = 0, []
    env = {}
    for n in range(1, top + 1):
        dts = [k[n]["dt"] for k in rk]
        tup = {(k[n]["txs"], k[n]["proposer"], k[n]["round"]) for k in rk}
        env[n] = (min(dts), max(dts), tup)
        width = max(width, max(dts) - min(dts))
        if len(tup) > 1 or max(dts) != min(dts):
            racy.append((n, sorted(set(dts)), sorted(tup)))
    print(f"reference runs: {[r['tag'] for r in refs]}; blocks compared: 1..{top}")
    print(f"jitter bound (largest spread of a block-time delta between Go runs): {width} s")
    print("blocks where the Go runs differ among themselves (n, deltas, (txs, proposer, round) tuples):")
    for x in racy:
        print("  ", x)
    bad_total = 0
    for r in others:
        k = key_rows(r)
        bad = []
        for n in range(1, min(top, max(k)) + 1):
            lo, hi, tup = env[n]
            row = k[n]
            probs = []
            if n > 1 and (row["dt"] < lo or row["dt"] > hi):   # block 1's delta is relative to the genesis time, a harness constant
                probs.append(f"dt {row['dt']} outside Go range [{lo},{hi}]")
            if (row["txs"], row["proposer"], row["round"]) not in tup:
                probs.append(f"(txs,proposer,round)={(row['txs'], row['proposer'], row['round'])} not in Go set {sorted(tup)}")
            if probs:
                bad.append((n, probs))
        status = "INSIDE the Go envelope" if not bad and max(k) >= top else "OUTSIDE"
        print(f"{r['tag']} ({r['net']}): blocks {min(top, max(k))} compared, {status}, agree={r['agree']}")
        for n, p in bad:
            print(f"    block {n}: {'; '.join(p)}")
        bad_total += len(bad) + (0 if max(k) >= top else 1)
    # proposal times: the PRE-PREPARE broadcast relative to the block's own timestamp (negative = sent before
    # the timestamp, i.e. a proposal the validators have to hold), round-0 blocks only
    print("proposal broadcast relative to the block timestamp, round 0 blocks (min / median / max seconds), and the first")
    print("request relative to the parent timestamp:")
    for r in runs:
        b, q = [], []
        for x in r["rows"][2:]:
            if x["round"] == 0 and x.get("broadcast"):
                b.append(x["broadcast"][0][0])
            # (a request logged right after the parent's commit is a stale one for the block just committed:
            # the node logs `unexpected request ... old message`; only real requests, >= 1 s, are counted)
            real = [v for v in x.get("requests") or [] if v >= 1.0]
            if real:
                q.append(real[0])
        if b:
            b.sort()
            q.sort()
            print(f"  {r['tag']:<16} {r['net']}  broadcast {b[0]:.3f} / {b[len(b) // 2]:.3f} / {b[-1]:.3f}   first request {q[0]:.3f} / {q[len(q) // 2]:.3f} / {q[-1]:.3f}")
    return 1 if bad_total else 0


NOISE = ("full p2p peer", "permission-config.json", "deprecated", "unindexing", "unclean shutdown", "Failed to load snapshot",
         "nousb", "Found deprecated", "Signed Payload", "Looking for peers", "Sanitizing", "Served eth_sendRawTransaction",
         "QBFT: unexpected request")


def audit(paths):
    """per run: blocks with a round change after block 2, validators' `in the future` events and every WARN/ERROR
    line that is not start-up noise (so a proposal a validator refused would show here)"""
    for r in load(paths):
        rc = [x["n"] for x in r["rows"] if x["n"] > 2 and x["round"]]
        fut = {i: len(l["future"]) for i, l in r["logs"].items() if l["future"]}
        if r.get("with_tx") and r.get("tx_for") and rows:
            dh = [x for x in r["rows"] if x["n"] == r.get("down_head")]
            if dh:
                first = rows[0]
                gap = first["seen"] - dh[0]["seen"]
                print(f"   first block after the stop: {gap:.1f} s after the previous one, round {first['round']} "
                      f"(transactions every {r.get('tx_every')} s for {r.get('tx_for')} s, then silence): "
                      + ("HELD while transactions kept arriving" if gap > r["tx_for"] * 0.6 else "round change did NOT wait for the transactions to stop"))
        odd = {k: v for k, v in r["warnings"].items() if not any(n in k for n in NOISE)}
        print(f"{r['tag']:<22} {r['net']} blocks={len(r['rows']) - 1} round-changes-after-2={rc} future-preprepare={fut} agree={r['agree']}")
        for k, v in sorted(odd.items()):
            print(f"      x{v} {k[:170]}")


def divergence(res, min_s=1.0):
    """Intervals during which two validators were at the same sequence but in different rounds (from the
    `start new round` lines). Returns [(seq, rounds {node: round}, start, seconds)] longer than min_s, and
    the same for pairs that mix a Rust and a Go node."""
    ev = []
    for i, l in res["logs"].items():
        for t, seq, rnd in l["rounds"]:
            ev.append((t, int(i), seq, rnd))
    ev.sort()
    state, out = {}, []
    kinds = res["net"]
    for k, (t, i, seq, rnd) in enumerate(ev):
        state[i] = (seq, rnd)
        if k + 1 < len(ev):
            dur = ev[k + 1][0] - t
        else:
            continue
        bysq = {}
        for n, (sq, rd) in state.items():
            bysq.setdefault(sq, {})[n] = rd
        for sq, nodes in bysq.items():
            if len(set(nodes.values())) > 1 and dur > 0:
                out.append((sq, dict(nodes), t, dur))
    # merge consecutive intervals with the same picture
    merged = []
    for sq, nodes, t, dur in out:
        if merged and merged[-1][0] == sq and merged[-1][1] == nodes and abs(merged[-1][2] + merged[-1][3] - t) < 1e-6:
            merged[-1] = (sq, nodes, merged[-1][2], merged[-1][3] + dur)
        else:
            merged.append((sq, nodes, t, dur))
    long = [m for m in merged if m[3] >= min_s]
    mixed = [m for m in long if len({kinds[n] for n in m[1]}) > 1]
    return long, mixed


def rounds_report(paths):
    for r in load(paths):
        long, mixed = divergence(r)
        print(f"== {r['tag']} net={r['net']}: round disagreements of >= 1 s between validators at the same sequence: {len(long)}"
              f" (between Go and Rust nodes: {len(mixed)})")
        for sq, nodes, t, d in long[:12]:
            print(f"   seq {sq} at +{t:.1f}s for {d:.1f}s: rounds " + ", ".join(f"n{n}{r['net'][n]}={rd}" for n, rd in sorted(nodes.items())))


def down_report(paths):
    for r in load(paths):
        rows = [x for x in r["rows"] if x["n"] > r.get("down_head", 0)]
        rcs = [x for x in rows if x["round"]]
        print(f"== {r['tag']} net={r['net']} P={r['period']} E={r['empty']} T={r['request_timeout']} tx={r.get('with_tx')} stalled={r.get('stalled')} "
              f"blocks after the stop: {len(rows)}, with a round change: {len(rcs)}")
        for x in rcs:
            print(f"   block {x['n']}: round {x['round']}, proposer n{x['proposer']}, committed {x['seen'] - x['t']:+.1f} s after its timestamp, dt={x['dt']}")
        if r.get("back_kind"):
            print(f"   validator back as {r['back_kind']} at head {r['back_head']} (start took {r['back_start_took']} s)")
            later = [x for x in r["rows"] if x["n"] > r["back_head"]]
            print("   proposers after the return:", [x["proposer"] for x in later])
            v = r.get("victim")
            mine = [x for x in later if x["proposer"] == v]
            print(f"   after the return: {len(later)} blocks, round>0 in {sum(1 for x in later if x['round'])}, "
                  f"sealed by the returned validator n{v}: {len(mine)} (round 0: {sum(1 for x in mine if not x['round'])}), "
                  f"invalid PREPARE digest errors: {sum(n for k, n in r['warnings'].items() if 'invalid PREPARE message digest' in k)}")
            first = [x for x in later if x["proposer"] == v][:2]
            for x in first:
                print(f"   returned validator's block {x['n']}: interval to the parent {x['dt']} s, txs {x['txs']}, round {x['round']}, "
                      f"committed {x['seen'] - x['t']:+.1f} s after its timestamp")
        odd = {k: v for k, v in r["warnings"].items() if any(w in k for w in ("justification", "digest", "invalid"))}
        for k, v in sorted(odd.items()):
            print(f"   x{v} {k[:160]}")


def idle_report(paths):
    """healthy network without a stopped validator: blocks sealed at round > 0 by proposer kind, and per node the sequences in
    which only that node entered a round > 0 (the other validators never left round 0 for it): a stale or early timer"""
    for r in load(paths):
        net = r["net"]
        rows = [x for x in r["rows"] if x["n"] >= 2 and x.get("proposer") is not None]
        by = {}
        for x in rows:
            k = net[x["proposer"]]
            b = by.setdefault(k, [0, 0])
            b[0] += 1
            b[1] += 1 if x["round"] else 0
        print(f"== {r['tag']} net={net} P={r['period']} E={r['empty']} T={r['request_timeout']}: {len(rows)} blocks over {r.get('wall_seconds', 0) / 60:.0f} min; "
              "round>0 by proposer kind: " + ", ".join(f"{k}: {b[1]}/{b[0]}" for k, b in sorted(by.items())))
        tab = {}
        for x in rows:
            if x["dt"] is None:
                continue
            key = (net[x["proposer"]], "txs" if x["txs"] else "empty", "round>0" if x["round"] else "round 0")
            tab.setdefault(key, []).append(x["dt"])
        print("   interval to the parent (s) by proposer kind / content / round:")
        for key in sorted(tab):
            v = sorted(tab[key])
            from collections import Counter
            print(f"      {key[0]} {key[1]:5s} {key[2]:8s}: n={len(v):3d} min {v[0]} median {v[len(v) // 2]} max {v[-1]}   values {dict(sorted(Counter(v).items()))}")
        entered = {}
        for n, lg in r["logs"].items():
            for t, sq, rd in lg["rounds"]:
                if rd > 0:
                    entered.setdefault(sq, {}).setdefault(int(n), []).append((t, rd))
        alone = {}
        for sq, d in sorted(entered.items()):
            if len(d) == 1:
                n = next(iter(d))
                alone.setdefault(n, []).append((sq, d[n][0][0]))
        for n in sorted(int(k) for k in r["logs"]):
            print(f"   node n{n}{net[n]}: sequences where only this node entered a round > 0 (stale timer): {len(alone.get(n, []))}"
                  + (f" at seq {[a[0] for a in alone[n]][:10]}" if alone.get(n) else ""))
        rc = [x for x in rows if x["round"]]
        for x in rc[:15]:
            print(f"   block {x['n']}: round {x['round']}, proposer n{x['proposer']}{net[x['proposer']]}, committed {x['seen'] - x['t']:+.1f} s after its timestamp, dt={x['dt']}")


def kill_report(paths):
    """for kill / restart runs: the moments (relative to the parent's timestamp) at which each surviving
    validator's round-change timer fired, and when the block after the kill committed"""
    for r in load(paths):
        h = r.get("kill_head")
        if h is None:
            continue
        rows = {x["n"]: x for x in r["rows"]}
        parent_t = rows[h]["t"]
        print(f"== {r['tag']} net={r['net']} victim=n{r['victim']}{r['victim_kind']} killed {r['kill_after_head']}s after head {h}"
              f" (parent timestamp {parent_t}, P={r['period']} E={r['empty']} T={r['request_timeout']})")
        for i, l in sorted(r["logs"].items(), key=lambda kv: int(kv[0])):
            ts = [round(r["t0"] + t - parent_t, 2) for t in l["timeouts"]]
            fut = [round(r["t0"] + t - parent_t, 2) for t in l["future"]]
            print(f"   n{i}{r['net'][int(i)]}: round-change timer fired at {ts}   future-preprepare at {fut}")
        for n in range(h + 1, min(h + 5, len(rows))):
            x = rows[n]
            print(f"   block {n}: t={x['t'] - parent_t:+d} dt={x['dt']} txs={x['txs']} proposer=n{x['proposer']} round={x['round']} committed at {x['seen'] - parent_t:+.2f} s")
        if r.get("restart_took") is not None:
            print(f"   restart: RPC up after {r['restart_took']} s (at {r['restart_at']} s of the run)")


def main():
    ap = argparse.ArgumentParser()
    sub = ap.add_subparsers(dest="cmd", required=True)
    r = sub.add_parser("run")
    r.add_argument("--tag", required=True)
    r.add_argument("--net", choices=sorted(NETS), required=True)
    r.add_argument("--scenario", choices=["timing", "kill", "restart", "swap", "down", "idle"], default="timing")
    r.add_argument("--period", type=int, default=2)
    r.add_argument("--empty", type=int, default=6)
    r.add_argument("--timeout", type=int, default=30, help="requesttimeoutseconds of the genesis")
    r.add_argument("--env", action="append", default=[], help="KEY=VALUE for the environment of every Rust node (mutants)")
    r.add_argument("--flag", default="", help="extra command-line flags for every node")
    r.add_argument("--bins", default="", help='JSON {"r": path, "g": path} overriding the binaries')
    r.add_argument("--steps", type=int, default=0, help="only the first N scripted steps")
    r.add_argument("--tail", type=int, default=3, help="silent blocks at the end of a timing run")
    r.add_argument("--swap-to", default="r", dest="swap_to", help="swap scenario: kind (g/r) the node becomes")
    r.add_argument("--swap-node", type=int, default=0, dest="swap_node")
    r.add_argument("--swap-head", type=int, default=3, dest="swap_head", help="swap scenario: swap after this head")
    r.add_argument("--tail-heads", type=int, default=4, dest="tail_heads")
    r.add_argument("--blocks", type=int, default=40, help="down scenario: blocks to run with the validator down")
    r.add_argument("--tx-for", type=int, default=0, dest="tx_for", help="down scenario: stop the transactions after this many seconds")
    r.add_argument("--tx-cycle", default="", help="idle scenario: on,off,every seconds of the transaction stream")
    r.add_argument("--duration", type=int, default=0, help="idle scenario: run this many seconds instead of to a block number")
    r.add_argument("--tx-every", type=float, default=3.0, dest="tx_every")
    r.add_argument("--tx", action="store_true", help="down scenario: one transaction every 3 s")
    r.add_argument("--stall", type=int, default=240, help="down scenario: seconds without a block that count as a wedge")
    r.add_argument("--back", default=None, help="down scenario: restart the validator as g or r in the middle of a round change")
    r.add_argument("--restart-all", action="store_true", dest="restart_all", help="down scenario: restart every node once before the victim is stopped")
    r.add_argument("--back-when", default="rc", choices=["rc", "own", "other"], dest="back_when",
                   help="down scenario: restart during a round change, during round 0 of the victim's own turn, or on another validator's turn")
    r.add_argument("--back-delay", type=float, default=3.0, dest="back_delay", help="seconds after the head for own/other")
    r.add_argument("--back-after", type=int, default=4, dest="back_after")
    r.add_argument("--victim-idx", type=int, default=3, dest="victim_idx")
    r.add_argument("--victim", default="r", help="kind (g or r) of the proposer to kill / restart")
    r.add_argument("--at", type=float, default=3.0, help="seconds after the head the victim is stopped")
    r.add_argument("--restart-after", type=float, default=1.0, dest="restart_after")
    c = sub.add_parser("compare")
    c.add_argument("paths", nargs="+")
    k = sub.add_parser("kills")
    k.add_argument("paths", nargs="+")
    rr = sub.add_parser("rounds")
    rr.add_argument("paths", nargs="+")
    dd = sub.add_parser("down")
    dd.add_argument("paths", nargs="+")
    ii = sub.add_parser("idle")
    ii.add_argument("paths", nargs="+")
    u = sub.add_parser("audit")
    u.add_argument("paths", nargs="+")
    a = ap.parse_args()
    if a.cmd == "run":
        run_net(a)
    elif a.cmd == "rounds":
        rounds_report(a.paths)
    elif a.cmd == "down":
        down_report(a.paths)
    elif a.cmd == "idle":
        idle_report(a.paths)
    elif a.cmd == "kills":
        kill_report(a.paths)
    elif a.cmd == "audit":
        audit(a.paths)
    else:
        sys.exit(compare(a.paths))


if __name__ == "__main__":
    main()
