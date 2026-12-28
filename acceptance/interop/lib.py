"""Shared pieces of the interop harness (CRITERIA §5): node lifecycle through adapters, JSON-RPC
with batches, the per-height collector, independent header checks and process hygiene.
Python 3.9 stdlib only. Everything binds to 127.0.0.1 except raft's rafthttp listener, which
both Go and the candidate bind to 0.0.0.0 (lead's decision of 2026-12-02)."""
import hashlib
import http.client
import importlib.util
import json
import os
import random
import shutil
import signal
import socket
import subprocess
import sys
import time

HERE = os.path.dirname(os.path.abspath(__file__))
ACCEPTANCE = os.path.dirname(HERE)
sys.path.insert(0, os.path.join(ACCEPTANCE, "bench", "lib"))
from common import (SCRATCH, TOOLCHAIN, TOOLCHAIN_SCRATCH, free_port, input_dir)  # noqa: E402

INPUTS = input_dir("interop-inputs", "INTEROP_INPUTS")
HEADERTOOL = os.environ.get("INTEROP_HEADERTOOL", os.path.join(SCRATCH, "gobin-extra", "headertool"))
GO_GETH = os.environ.get("GO_GETH", os.path.join(TOOLCHAIN, "gobin", "geth"))
NETWORK_ID = 2026
SCRUB = ("GOGC", "GOMEMLIMIT", "GODEBUG", "GOMAXPROCS", "GOTRACEBACK", "GOFLAGS", "RUST_LOG",
         "RUST_BACKTRACE", "MALLOC_CONF", "_RJEM_MALLOC_CONF", "ETHEREUM_SOCKET")

_PROCS = []   # every process the harness started: (Popen, name); all are killed in cleanup()


def canon(o):
    return json.dumps(o, sort_keys=True, separators=(",", ":"))


def digest(o):
    return hashlib.sha256(canon(o).encode()).hexdigest()


# free_port comes from bench/lib/common.py: a non-ephemeral range with cross-process leases so
# parallel interop/compat tests do not collide on ports.


def log(*a):
    print(time.strftime("%H:%M:%S"), *a, file=sys.stderr, flush=True)


def keys():
    return json.load(open(os.path.join(INPUTS, "keys.json")))


def load_adapter(path):
    spec = importlib.util.spec_from_file_location("adapter_" + str(abs(hash(path))), path)
    m = importlib.util.module_from_spec(spec)
    spec.loader.exec_module(m)
    for f in ("init_cmd", "import_cmd", "prepare", "start_cmd"):
        if not hasattr(m, f):
            raise SystemExit(f"adapter {path} lacks {f}()")
    return m


class Impl:
    """One implementation under test: a label ('A'/'B' side), a binary and its adapter."""

    def __init__(self, label, binary, adapter):
        self.label, self.bin, self.adapter_path = label, binary, adapter
        self.adapter = load_adapter(adapter)

    def describe(self):
        h = hashlib.sha256()
        try:
            with open(self.bin, "rb") as f:
                for c in iter(lambda: f.read(1 << 20), b""):
                    h.update(c)
            sha = h.hexdigest()
        except OSError:
            sha = None
        return {"label": self.label, "bin": self.bin, "sha256": sha, "adapter": self.adapter_path}


class RPC:
    def __init__(self, port, path="/", timeout=60):
        self.port, self.path, self.timeout = port, path, timeout
        self.c = None
        self.id = 0

    def _post(self, body):
        for attempt in range(2):
            try:
                if self.c is None:
                    self.c = http.client.HTTPConnection("127.0.0.1", self.port, timeout=self.timeout)
                self.c.request("POST", self.path, body=json.dumps(body), headers={"Content-Type": "application/json"})
                return json.loads(self.c.getresponse().read())
            except (OSError, http.client.HTTPException, ValueError):
                self.c = None
                if attempt:
                    raise

    def raw(self, method, params):
        self.id += 1
        return self._post({"jsonrpc": "2.0", "id": self.id, "method": method, "params": params})

    def call(self, method, *params):
        r = self.raw(method, list(params))
        if "error" in r:
            raise RPCError(method, r["error"])
        return r.get("result")

    def batch(self, calls, chunk=200):
        """calls: list of (method, params). Returns results in order (errors as {'error':...})."""
        out = []
        for i in range(0, len(calls), chunk):
            part = calls[i:i + chunk]
            body = []
            for m, p in part:
                self.id += 1
                body.append({"jsonrpc": "2.0", "id": self.id, "method": m, "params": p})
            first = self.id - len(part) + 1
            resp = self._post(body)
            if not isinstance(resp, list):
                raise RPCError("batch", resp)
            by = {r.get("id"): r for r in resp}
            for k in range(len(part)):
                r = by.get(first + k, {"error": "missing"})
                out.append(r["result"] if "result" in r else {"error": r.get("error")})
        return out


class RPCError(Exception):
    pass


class NodeSpec:
    pass


class Node:
    """A node of one implementation. Its index selects the key (nodekey-<i>, keystore node<i>)."""

    def __init__(self, impl, index, workdir, genesis, engine, validator=True, name=None, syncmode="full",
                 ptm_url=None, unlock=False, api_extra=""):
        self.impl, self.index = impl, index
        k = keys()["nodes"][index]
        s = NodeSpec()
        s.bin = impl.bin
        s.name = name or f"n{index}{impl.label}"
        s.workdir = workdir
        s.datadir = os.path.join(workdir, s.name + "-data")
        s.genesis = os.path.join(INPUTS, genesis)
        s.networkid = NETWORK_ID
        s.engine = engine
        s.validator = validator
        s.address = k["address"]
        s.pubkey = k["pubkey"]
        s.nodekey_file = os.path.join(INPUTS, f"nodekey-{index}")
        s.keystore_dir = os.path.join(workdir, s.name + "-keystore")
        s.password_file = os.path.join(INPUTS, "password.txt")
        s.unlock = unlock
        s.http_port, s.p2p_port = free_port(), free_port()
        s.raft_port = free_port() if engine == "raft" else None
        s.static_peers = []
        s.raft_join_id = None
        s.syncmode = syncmode
        s.ptm_url = ptm_url
        s.privacy_marker = False
        s.qlight_server_port = None     # int: serve qlight on 127.0.0.1:<port>
        s.qlight_client = None          # dict(server_enode, server_rpc, psi): run as qlight client
        ns = {"clique": "clique", "ibft": "istanbul", "qbft": "istanbul", "raft": "raft"}[engine]
        s.api = "admin,eth,net,web3,txpool,personal,debug," + ns + api_extra
        s.verbosity = int(os.environ.get("INTEROP_VERBOSITY", "3"))
        self.s = s
        self.proc = None
        self.logfile = os.path.join(workdir, s.name + ".log")
        os.makedirs(s.keystore_dir, exist_ok=True)
        shutil.copy(os.path.join(INPUTS, "keystore", f"node{index}.json"), s.keystore_dir)

    @property
    def name(self):
        return self.s.name

    @property
    def side(self):
        return self.impl.label

    def enode(self):
        u = f"enode://{self.s.pubkey}@127.0.0.1:{self.s.p2p_port}?discport=0"
        if self.s.raft_port:
            u += f"&raftport={self.s.raft_port}"
        return u

    def _run(self, argv, what, timeout=900):
        with open(self.logfile, "ab") as lf:
            lf.write(f"\n### {what}: {argv}\n".encode())
            lf.flush()
            p = subprocess.run(argv, stdout=lf, stderr=lf, env=self._env({}), timeout=timeout)
        return p.returncode

    def _env(self, upd):
        env = {k: v for k, v in os.environ.items() if k not in SCRUB}
        home = os.path.join(self.s.workdir, "home")
        os.makedirs(home, exist_ok=True)
        env["HOME"] = home
        env["PRIVATE_CONFIG"] = "ignore"
        for k, v in upd.items():
            if v is None:
                env.pop(k, None)
            else:
                env[k] = v
        return env

    def init(self):
        if os.path.exists(self.s.datadir):
            shutil.rmtree(self.s.datadir)
        os.makedirs(self.s.datadir)
        rc = self._run(self.impl.adapter.init_cmd(self.s), "init")
        if rc != 0:
            raise HarnessFail(f"{self.name}: init exited {rc}")

    def import_chain(self, rlp):
        rc = self._run(self.impl.adapter.import_cmd(self.s, rlp), "import", timeout=3600)
        if rc != 0:
            raise HarnessFail(f"{self.name}: import exited {rc}")

    def start(self, ready_timeout=120):
        self.impl.adapter.prepare(self.s)
        argv, env = self.impl.adapter.start_cmd(self.s)
        lf = open(self.logfile, "ab")
        lf.write(f"\n### start: {argv}\n".encode())
        lf.flush()
        self.proc = subprocess.Popen(argv, stdout=lf, stderr=lf, env=self._env(env), start_new_session=True)
        _PROCS.append((self.proc, self.name))
        self.started_at = time.time()
        deadline = time.time() + ready_timeout
        while time.time() < deadline:
            if self.proc.poll() is not None:
                raise HarnessFail(f"{self.name}: exited with {self.proc.returncode} before its RPC answered")
            try:
                self.rpc().call("eth_blockNumber")
                return
            except Exception:
                time.sleep(0.3)
        raise HarnessFail(f"{self.name}: RPC not ready in {ready_timeout}s")

    def stop(self, kill=False, grace=60):
        if self.proc is None or self.proc.poll() is not None:
            return
        try:
            os.killpg(self.proc.pid, signal.SIGKILL if kill else signal.SIGINT)
        except ProcessLookupError:
            return
        try:
            self.proc.wait(grace)
        except subprocess.TimeoutExpired:
            os.killpg(self.proc.pid, signal.SIGKILL)
            self.proc.wait()

    def alive(self):
        return self.proc is not None and self.proc.poll() is None

    def rpc(self, path="/", timeout=60):
        return RPC(self.s.http_port, path, timeout)

    def head(self):
        return int(self.rpc().call("eth_blockNumber"), 16)


class HarnessFail(Exception):
    """A check failed in a way that ends the row (the row's verdict is FAIL)."""


def start_aux(argv, name, logfile):
    p = subprocess.Popen(argv, stdout=open(logfile, "ab"), stderr=subprocess.STDOUT, start_new_session=True)
    _PROCS.append((p, name))
    return p


def cleanup():
    """Kill every process this harness started (by the PIDs it recorded)."""
    for p, name in _PROCS:
        if p.poll() is None:
            try:
                os.killpg(p.pid, signal.SIGINT)
            except ProcessLookupError:
                pass
    deadline = time.time() + 30
    for p, name in _PROCS:
        try:
            p.wait(max(0.1, deadline - time.time()))
        except subprocess.TimeoutExpired:
            try:
                os.killpg(p.pid, signal.SIGKILL)
            except ProcessLookupError:
                pass
            p.wait()


# ---------------------------------------------------------------- checks used by every row

def wait_peers(nodes, timeout=90):
    """Every node must list at least one peer of the other side (when the network has two
    sides). Returns {node: [peer ids]}; raises HarnessFail on timeout."""
    ids = {n.s.pubkey: n for n in nodes}
    sides = {n.side for n in nodes}
    deadline = time.time() + timeout
    last = {}
    while time.time() < deadline:
        ok = True
        for n in nodes:
            try:
                peers = n.rpc().call("admin_peers")
            except Exception as e:
                raise HarnessFail(f"{n.name}: admin_peers failed: {e}")
            pids = [peer_pubkey(p) for p in peers]
            last[n.name] = sorted(ids[p].name if p in ids else p for p in pids)
            other = [p for p in pids if p in ids and ids[p].side != n.side]
            if len(sides) > 1 and not other:
                ok = False
        if ok:
            return last
        time.sleep(1)
    raise HarnessFail(f"peering: some node has no peer of the other side after {timeout}s: {last}")


def peer_pubkey(p):
    """admin_peers entry -> the peer's public key (the "id" field is keccak(pubkey))."""
    e = p.get("enode") or ""
    return e[len("enode://"):].split("@")[0] if e.startswith("enode://") else p.get("id")


def check_genesis(nodes):
    hs = {n.name: n.rpc().call("eth_getBlockByNumber", "0x0", False)["hash"] for n in nodes}
    if len(set(hs.values())) != 1:
        raise HarnessFail(f"genesis hashes differ: {hs}")
    return list(hs.values())[0]


def wait_heads(nodes, target, timeout, stall=None):
    """Wait until every node's head is >= target. With `stall`, fail early when no node's head
    has moved for `stall` seconds (a full-syncing node that rejected a block stops for good)."""
    deadline = time.time() + timeout
    last, moved = None, time.time()
    while time.time() < deadline:
        hs = {n.name: n.head() for n in nodes}
        if min(hs.values()) >= target:
            return hs
        if hs != last:
            last, moved = hs, time.time()
        elif stall and time.time() - moved > stall:
            raise HarnessFail(f"heads stalled below {target} for {stall}s: {hs}")
        time.sleep(1)
    raise HarnessFail(f"heads did not reach {target} in {timeout}s: {hs}")


BLOCK_FIELDS = ("hash", "parentHash", "stateRoot", "receiptsRoot", "transactionsRoot", "logsBloom",
                "extraData", "miner", "gasUsed", "gasLimit", "timestamp", "difficulty", "number", "mixHash", "nonce",
                "sha3Uncles")
RECEIPT_FIELDS = ("status", "cumulativeGasUsed", "gasUsed", "contractAddress", "logs", "logsBloom",
                  "transactionHash", "transactionIndex", "blockHash", "from", "to")


def collect(node, upto, with_receipts=True):
    """Per-height view of one node: {height: {"block": {...}, "txs": [...], "receipts": [...]}}
    plus the raw header JSON for the header tool."""
    r = node.rpc(timeout=300)
    blocks = r.batch([("eth_getBlockByNumber", [hex(h), False]) for h in range(upto + 1)])
    out, raw = {}, []
    rcalls, where = [], []
    for h, b in enumerate(blocks):
        if not isinstance(b, dict) or "error" in b or b is None:
            out[h] = {"error": str(b)}
            continue
        raw.append(b)
        out[h] = {"block": {k: b.get(k) for k in BLOCK_FIELDS}, "txs": b.get("transactions", []), "receipts": []}
        if with_receipts:
            for t in b.get("transactions", []):
                rcalls.append(("eth_getTransactionReceipt", [t]))
                where.append(h)
    if rcalls:
        for h, rc in zip(where, r.batch(rcalls)):
            if isinstance(rc, dict) and "error" not in rc:
                rc = {k: rc.get(k) for k in RECEIPT_FIELDS}
                rc["logs"] = [{k: l.get(k) for k in ("address", "topics", "data", "logIndex", "blockHash", "transactionHash")}
                              for l in rc.get("logs") or []]
            out[h]["receipts"].append(rc)
    return out, raw


def compare_heights(views):
    """views: {node: per-height view}. Returns (first differing height or None, detail)."""
    names = sorted(views)
    upto = min(max(v) for v in views.values())
    for h in range(upto + 1):
        ds = {n: digest(views[n].get(h)) for n in names}
        if len(set(ds.values())) > 1:
            ref = views[names[0]].get(h)
            diff = {}
            for n in names[1:]:
                o = views[n].get(h)
                if digest(o) != digest(ref):
                    fields = []
                    for k in (ref or {}).get("block", {}):
                        if (o or {}).get("block", {}).get(k) != ref["block"][k]:
                            fields.append(k)
                    if (o or {}).get("receipts") != (ref or {}).get("receipts"):
                        fields.append("receipts")
                    diff[n] = fields or ["(other)"]
            return h, {"height": h, "reference": names[0], "differs": diff}
    return None, {"heights_compared": upto + 1}


def ensure_headertool():
    """Return the header checker binary, building it from acceptance/interop/tools/headertool into
    the writable scratch (or $INTEROP_HEADERTOOL) when it is missing. The Go build cache also
    lives in the writable scratch; the toolchain is only read."""
    global HEADERTOOL
    if os.path.exists(HEADERTOOL):
        return HEADERTOOL
    src = os.path.join(HERE, "tools", "headertool")
    os.makedirs(os.path.dirname(HEADERTOOL), exist_ok=True)
    go_root = os.environ.get("QUORUM_GO_ROOT", os.path.join(TOOLCHAIN, "go1.20", "go"))
    go = os.environ.get("QUORUM_GO", os.path.join(go_root, "bin", "go"))
    env = dict(os.environ)
    env["PATH"] = go_root + "/bin:" + env.get("PATH", "")
    env["GOROOT"] = go_root
    env.setdefault("GOPATH", os.path.join(TOOLCHAIN, "gopath"))
    env.setdefault("GOCACHE", os.path.join(SCRATCH, "gocache"))
    env["GOFLAGS"] = "-mod=readonly"
    env["GOPROXY"] = "off"
    tmp = HEADERTOOL + f".build-{os.getpid()}"
    log("building headertool from", src, "->", HEADERTOOL)
    p = subprocess.run([go, "build", "-o", tmp, "."], cwd=src, env=env, stdout=subprocess.PIPE, stderr=subprocess.PIPE)
    if p.returncode != 0:
        raise HarnessFail("building headertool failed: " + p.stderr.decode(errors="replace")[-1000:])
    os.replace(tmp, HEADERTOOL)
    return HEADERTOOL


def headertool(engine, raw_headers, workdir):
    """Independent check with the Go oracle's code: hash of every header rebuilt from its JSON
    fields, and the sealer recovered from the seal."""
    binpath = ensure_headertool()
    inp = os.path.join(workdir, f"headers-{engine}.jsonl")
    with open(inp, "w") as f:
        for b in raw_headers:
            f.write(json.dumps(b) + "\n")
    p = subprocess.run([binpath, engine], stdin=open(inp), stdout=subprocess.PIPE, stderr=subprocess.PIPE, timeout=600)
    if p.returncode != 0:
        raise HarnessFail("headertool failed: " + p.stderr.decode()[-500:])
    rows = []
    for line in p.stdout.decode().splitlines():
        num, ok, author = line.split(" ", 2)
        rows.append((int(num) if num.isdigit() else -1, ok == "true", author))
    return rows


def sealed_per_side(rows, nodes, raft_ids=None):
    """raft_ids: {"raftid:<hex>": side} for raft (attribution by the raft id in the seal)."""
    by_addr = dict(raft_ids or {})
    for n in nodes:
        by_addr.setdefault(n.s.address.lower(), n.side)
    counts, unknown = {}, 0
    for num, ok, author in rows:
        if num <= 0:
            continue
        side = by_addr.get(author.lower())
        if side is None:
            unknown += 1
        else:
            counts[side] = counts.get(side, 0) + 1
    return counts, unknown
