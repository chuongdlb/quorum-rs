#!/usr/bin/env python3
"""Rehearsal of the owner's rolling replacement (STATUS "Deploy readiness", row "owner's network
profile"), in Linux containers on the local Docker engine. Stdlib only. Never touches a cluster.

The network is the owner's profile (Quorum-Infras azure/genesis.json and the goquorum-node Helm
chart, read 2026-12-02):
  - genesis shape: chainId 1337, isQuorum, forks at 0 up to constantinople, maxCodeSizeConfig
    [{0, 64}], txnSizeLimit 64, qbft {policy 0, epoch 30000 (EPOCH), ceil2Nby3Block 0,
    testQBFTBlock 0, blockperiodseconds 10, emptyblockperiodseconds 60}, gasLimit 0x47b760, two
    alloc entries; here the five validators are in extraData from block 0.
  - one container per validator ("validator-1".."validator-5", resolvable by name, static peers
    by DNS name), limits 1 CPU / 2 GiB, data on a volume at /data/quorum, an init step that
    `chown -R 1000:1000 /data/quorum` as root before every start (the chart's init container),
    and the chart's start script, unchanged, run by `/bin/sh -c` in the node image:
    `geth init` on every start, copy nodekey / static-nodes / keystore, then geth with his flags
    (--istanbul.blockperiod 5, --mine, --emitcheckpoints, --metrics --pprof, --nat extip:$POD_IP,
    http/ws on 0.0.0.0 inside the container, api admin,db,eth,debug,miner,net,shh,txpool,
    personal,web3,quorum,istanbul, --unlock of the node's account).
  - Go image: quorumengineering/quorum:24.4 (GO_IMAGE); Rust image: RUST_IMAGE.
RPC is reached through ports published on 127.0.0.1 only.

  rehearse.py stage1      history, light tx stream, Go->Go restart control, Go->Rust swap of
                          validator-1, kills of the Rust node around its turns, rollbacks to Go
                          (after the Rust node sealed, and after it only followed)
  rehearse.py rolling     stage1, then validators 2..5 one at a time, rollback at each stage,
                          all-Rust restart together, a Go node syncing and rejoining
  rehearse.py down        remove this rehearsal's containers, network and volumes

Environment: WORK (output dir), GO_IMAGE, RUST_IMAGE, HISTORY_MIN (default 40), EPOCH
(default 30000), PERIOD/EMPTY_PERIOD (genesis, default 10/60), KEYS (igen output dir with
keys.json, nodekey-i, keystore/node<i>.json, password.txt), HELPER_IMAGE (root image for the
chown step), PREFIX (container/volume prefix, default qprof).
Writes WORK/<stage>.json with every check and measurement and WORK/events.log.
"""
import json
import os
import random
import re
import subprocess
import sys
import threading
import time
import urllib.request

sys.path.insert(0, os.path.dirname(os.path.abspath(__file__)))
import addrorder  # noqa: E402

WORK = os.environ.get("WORK", os.path.abspath("rehearsal"))
GO_IMAGE = os.environ.get("GO_IMAGE", "quorumengineering/quorum:24.4")
RUST_IMAGE = os.environ.get("RUST_IMAGE", "")
HELPER = os.environ.get("HELPER_IMAGE", "alpine:3.20@sha256:d9e853e87e55526f6b2917df91a2115c36dd7c696a35be12163d44e6e2a4b6bc")
KEYS = os.environ["KEYS"]
PREFIX = os.environ.get("PREFIX", "qprof")
HISTORY_MIN = float(os.environ.get("HISTORY_MIN", "40"))
EPOCH = int(os.environ.get("EPOCH", "30000"))
PERIOD = int(os.environ.get("PERIOD", "10"))
EMPTY_PERIOD = int(os.environ.get("EMPTY_PERIOD", "60"))
N = 5
# the live network (read-only checks by the Lead, 2026-12-02): 4 validators in the QBFT set,
# nodes 1, 3, 4, 5; node 2 runs with --mine but is not a validator (a follower). Static peers:
# one static-nodes.json with 3 entries (nodes 2, 3, 4), so nodes 1 and 5 have 3 peers and are
# not connected to each other, nodes 2, 3, 4 have 4.
VALIDATORS = [0, 2, 3, 4]
STATIC = [1, 2, 3]
EXPECTED_PEERS = [3, 4, 4, 4, 3]
# Production data shares (inline CSI Azure Files: file_mode=0777 dir_mode=0777, no uid/gid, so
# root-owned 0777; read by the Lead from the CSI driver log): emulated on the local volume by
# giving it back to root with those modes after the chart's chown (AZURE_FILES_PERMS=0 keeps the
# chown). The SMB locking semantics (no `nobrl`) are NOT emulated by a local volume; see STATUS.
AZURE_PERMS = "" if os.environ.get("AZURE_FILES_PERMS", "1") == "0" else \
    " ; chown -R 0:0 /data/quorum ; chmod -R 0777 /data/quorum"
SUBNET = os.environ.get("SUBNET", "172.30.77")
DOWN_BLOCKS = int(os.environ.get("DOWN_BLOCKS", "4"))   # blocks committed while a swapped validator is down
DOWN_MAX = int(os.environ.get("DOWN_MAX", "900"))
CONTROL_MIN = float(os.environ.get("CONTROL_MIN", "8"))   # history of each never-restarted control network (0 = skip)
SETTLE_MIN = float(os.environ.get("SETTLE_MIN", "8"))     # after restart-all, before the swaps
OBSERVE_MIN = float(os.environ.get("OBSERVE_MIN", "6"))   # after each swap
MIXED_MIN = float(os.environ.get("MIXED_MIN", "10"))
COLD_REPS = int(os.environ.get("COLD_REPS", "3"))
MIN_HEAD = int(os.environ.get("MIN_HEAD", "0"))           # e.g. 1100: restart-all and swaps above block 1024
NET = f"{PREFIX}-net"
API = "admin,db,eth,debug,miner,net,shh,txpool,personal,web3,quorum,istanbul"
os.makedirs(WORK, exist_ok=True)
EVLOG = open(os.path.join(WORK, "events.log"), "a")


def log(*a):
    line = time.strftime("%H:%M:%S ") + " ".join(str(x) for x in a)
    print(line, flush=True)
    EVLOG.write(line + "\n")
    EVLOG.flush()


def sh(args, check=True, timeout=600, inp=None):
    p = subprocess.run(args, stdout=subprocess.PIPE, stderr=subprocess.STDOUT, timeout=timeout, input=inp)
    out = p.stdout.decode(errors="replace")
    if check and p.returncode != 0:
        raise RuntimeError(f"{' '.join(args)[:200]} -> rc {p.returncode}: {out[-1500:]}")
    return p.returncode, out


# ---------------------------------------------------------------- inputs
def rlp(x):
    def ln(n, off):
        if n < 56:
            return bytes([off + n])
        b = n.to_bytes((n.bit_length() + 7) // 8, "big")
        return bytes([off + 55 + len(b)]) + b
    if isinstance(x, (bytes, bytearray)):
        if len(x) == 1 and x[0] < 0x80:
            return bytes(x)
        return ln(len(x), 0x80) + bytes(x)
    payload = b"".join(rlp(i) for i in x)
    return ln(len(payload), 0xc0) + payload


def rlp_dec(b):
    def item(i):
        p = b[i]
        if p < 0x80:
            return b[i:i + 1], i + 1
        if p < 0xb8:
            return b[i + 1:i + 1 + p - 0x80], i + 1 + p - 0x80
        if p < 0xc0:
            ll = p - 0xb7
            n = int.from_bytes(b[i + 1:i + 1 + ll], "big")
            return b[i + 1 + ll:i + 1 + ll + n], i + 1 + ll + n
        if p < 0xf8:
            n, st = p - 0xc0, i + 1
        else:
            ll = p - 0xf7
            n, st = int.from_bytes(b[i + 1:i + 1 + ll], "big"), i + 1 + ll
        out, j = [], st
        while j < st + n:
            x, j = item(j)
            out.append(x)
        return out, st + n
    return item(0)[0]


def qbft_round(extra_hex):
    """the round a QBFT block was committed in: extraData = RLP[vanity, validators, vote, round, seals]"""
    try:
        return int.from_bytes(rlp_dec(bytes.fromhex(extra_hex[2:]))[3], "big")
    except Exception:
        return None


def keys():
    return json.load(open(os.path.join(KEYS, "keys.json")))


def addr(i):   # validator-(i+1)
    return keys()["nodes"][i]["address"].lower()


def write_inputs():
    k = keys()
    inp = os.path.join(WORK, "in")
    os.makedirs(os.path.join(inp, "genesis"), exist_ok=True)
    os.makedirs(os.path.join(inp, "static"), exist_ok=True)
    vals = [bytes.fromhex(k["nodes"][i]["address"][2:]) for i in VALIDATORS]
    extra = "0x" + rlp([bytes(32), vals, [], b"", []]).hex()
    g = {
        "nonce": "0x0", "timestamp": hex(int(time.time()) - 60), "extraData": extra, "gasLimit": "0x47b760", "gasUsed": "0x0",
        "number": "0x0", "difficulty": "0x1", "coinbase": "0x0000000000000000000000000000000000000000",
        "mixHash": "0x63746963616c2062797a616e74696e65206661756c7420746f6c6572616e6365",
        "parentHash": "0x" + "00" * 32,
        "config": {"chainId": 1337, "homesteadBlock": 0, "eip150Block": 0, "eip150Hash": "0x" + "00" * 32, "eip155Block": 0,
                   "eip158Block": 0, "byzantiumBlock": 0, "constantinopleBlock": 0, "isQuorum": True,
                   "maxCodeSizeConfig": [{"block": 0, "size": 64}], "txnSizeLimit": 64,
                   "qbft": {"policy": 0, "epoch": EPOCH, "ceil2Nby3Block": 0, "testQBFTBlock": 0,
                            "blockperiodseconds": PERIOD, "emptyblockperiodseconds": EMPTY_PERIOD}},
        # two alloc entries, as the owner's: the accounts of validator-1 and validator-2 (the tx stream)
        "alloc": {addr(0): {"balance": "0x" + "f" * 40}, addr(1): {"balance": "0x" + "f" * 40}},
    }
    gp = os.path.join(inp, "genesis", "genesis.json")
    if not os.path.exists(gp):   # the genesis timestamp is fixed once per WORK
        json.dump(g, open(gp, "w"), indent=1)
    static = [f"enode://{k['nodes'][i]['pubkey']}@goquorum-node-validator-{i + 1}:30303?discport=0" for i in STATIC]
    json.dump(static, open(os.path.join(inp, "static", "static-nodes.json"), "w"), indent=1)
    pw = open(os.path.join(KEYS, "password.txt")).read().strip()
    for i in range(N):
        d = os.path.join(inp, f"goquorum-node-validator-{i + 1}")
        os.makedirs(d, exist_ok=True)
        open(os.path.join(d, "nodekey"), "w").write(open(os.path.join(KEYS, f"nodekey-{i}")).read().strip())
        open(os.path.join(d, "accountKeystore"), "w").write(open(os.path.join(KEYS, "keystore", f"node{i}.json")).read())
        open(os.path.join(d, "accountAddress"), "w").write(k["nodes"][i]["address"])
        open(os.path.join(d, "accountPassword"), "w").write(pw)
    return inp


# the chart's start script (goquorum-node/templates/node-statefulset.yaml, validator values,
# quorumFlags.privacy false, reader false, account.unlock present), values substituted
START = r"""exec
geth --datadir=/data/quorum init /etc/genesis/genesis.json
cp /keys/nodekey /data/quorum/geth/nodekey
cp /config/static/static-nodes.json /data/quorum/geth/static-nodes.json
mkdir -p /data/quorum/keystore/
cp /keys/accountKeystore /data/quorum/keystore/key;
rm /data/quorum/keystore/UTC-*;
UNLOCK_ADDR=$(cat /keys/accountAddress) ;
REMOVEDB
geth \
--datadir /data/quorum \
--nodiscover --ipcdisable \
--allow-insecure-unlock \
--nat extip:$POD_IP \
--verbosity 3 \
--istanbul.blockperiod 5 --mine --miner.threads 1 --miner.gasprice 0 --emitcheckpoints \
--syncmode full --nousb \
--metrics --pprof --pprof.addr "0.0.0.0" --pprof.port 9545 \
--networkid 10 \
--port 30303 \
--http --http.addr 0.0.0.0 --http.port 8545 --http.corsdomain "*" --http.vhosts "*" --http.api "API" \
--ws --ws.addr 0.0.0.0 --ws.port 8546 --ws.origins "*" --ws.api "API" \
--unlock $UNLOCK_ADDR --allow-insecure-unlock --password /keys/accountPassword \
"""


# LINE=live (default): the start line of the five LIVE StatefulSets (read by the Lead 2026-12-03,
# flag names): 31 flags, none repeated, `--txpool.lifetime 0h10m0s`, no --unlock / --password; node 2
# also runs `geth removedb` on every start (its restore of a backup before that is not modelled).
# LINE=chart: the chart's rendering with the unlock block, which repeats --allow-insecure-unlock
# (what a future helm upgrade would render).
LINE = os.environ.get("LINE", "live")
if LINE == "live":
    START = START.replace("--unlock $UNLOCK_ADDR --allow-insecure-unlock --password /keys/accountPassword \\\n", "")
    START = START.replace("--emitcheckpoints \\\n", "--emitcheckpoints --txpool.lifetime 0h10m0s \\\n")
    assert "--unlock" not in START and "--txpool.lifetime 0h10m0s" in START, START
REMOVEDB_ALWAYS = {1} if LINE == "live" else set()
DEDUP = False


class Node:
    def __init__(self, i, inp, ports):
        # object names as in the owner's cluster: StatefulSet/service goquorum-node-validator-N
        self.i, self.name, self.inp = i, f"goquorum-node-validator-{i + 1}", inp
        self.ctr, self.vol, self.port = f"{PREFIX}-goquorum-node-validator-{i + 1}", f"{PREFIX}-data-{i + 1}", ports[i]
        self.mport = ports[i] + 10   # the pprof/metrics server (--pprof.port 9545), 127.0.0.1 only
        self.mem = []
        self.ip = f"{SUBNET}.{11 + i}"
        self.impl = None
        self.starts = []

    def start(self, impl, removedb=False):
        img = GO_IMAGE if impl == "go" else RUST_IMAGE
        sh(["docker", "rm", "-f", self.ctr], check=False)
        # the chart's init container, as root, before every start
        sh(["docker", "run", "--rm", "--platform", "linux/amd64", "--user", "0", "-v", f"{self.vol}:/data/quorum", HELPER,
            "sh", "-c", "chown -R 1000:1000 /data/quorum" + AZURE_PERMS])
        script = START.replace("API", API).replace("REMOVEDB", "geth removedb --datadir /data/quorum;" if (removedb or self.i in REMOVEDB_ALWAYS) else "")
        sh(["docker", "run", "-d", "--platform", "linux/amd64", "--name", self.ctr, "--hostname", self.name,
            "--network", NET, "--network-alias", self.name, "--ip", self.ip,
            # The chart's per-node Service is ClusterIP, so its name resolves whether or not the pod
            # runs. Docker's DNS answers only for running containers; a node started before its peers
            # (or restarted while a peer is down) would drop those static nodes at parse time.
            *[a for j in range(5) for a in ("--add-host", f"goquorum-node-validator-{j + 1}:{SUBNET}.{11 + j}")],
            "--cpus", "1", "--memory", "2g", "--memory-swap", "2g",
            "-p", f"127.0.0.1:{self.port}:8545", "-p", f"127.0.0.1:{self.mport}:9545",
            "-e", f"POD_IP={self.ip}", "-e", "PRIVATE_CONFIG=ignore", "-e", "QUORUM_CONSENSUS=istanbul", "-e", "QUORUM_NETWORK_ID=10",
            "-v", f"{self.vol}:/data/quorum",
            "-v", f"{os.path.join(self.inp, 'genesis')}:/etc/genesis:ro",
            "-v", f"{os.path.join(self.inp, 'static')}:/config/static:ro",
            "-v", f"{os.path.join(self.inp, self.name)}:/keys:ro",
            "--entrypoint", "/bin/sh", img, "-c", script])
        self.impl = impl
        self.down = False
        self.starts.append({"impl": impl, "t": time.time(), "image": img})
        log(f"start {self.name} {impl} ({img})")

    def memory(self):
        """cgroup v2 of the container: lifetime peak (memory.peak), anon now, oom kills"""
        try:
            _, out = sh(["docker", "exec", self.ctr, "cat", "/sys/fs/cgroup/memory.peak", "/sys/fs/cgroup/memory.events"], check=False, timeout=30)
        except subprocess.TimeoutExpired:
            return {"impl": self.impl, "raw": "docker exec timed out"}
        lines = out.split()
        rec = {"impl": self.impl}
        try:
            rec["peak_bytes"] = int(lines[0])
            ev = dict(zip(lines[1::2], lines[2::2]))
            rec["oom_kill"] = int(ev.get("oom_kill", "0"))
        except Exception:
            rec["raw"] = out[:200]
        return rec

    def stop(self, kill=False):
        m = self.memory()
        m["since_start_s"] = round(time.time() - self.starts[-1]["t"], 1) if self.starts else None
        self.mem.append(m)
        try:
            h = self.head()
        except Exception:
            h = None
        self.down = True
        t0 = time.time()
        if kill:
            sh(["docker", "kill", "--signal", "KILL", self.ctr], check=False)
        else:
            sh(["docker", "stop", "-t", "60", self.ctr], check=False)
        took = round(time.time() - t0, 1)
        _, ec = sh(["docker", "inspect", "-f", "{{.State.ExitCode}}", self.ctr], check=False)
        _, out = sh(["docker", "logs", self.ctr], check=False, timeout=120)
        # a clean stop: geth got the signal (PID 1 is geth, F-4) and wrote its state
        self.last_stop = {"kind": "kill" if kill else "stop", "impl": self.impl, "head_at_stop": h, "stop_took_s": took,
                          "exit_code": ec.strip(), "got_interrupt": "Got interrupt" in out, "blockchain_stopped": "Blockchain stopped" in out}
        n = len([s for s in self.starts])
        open(os.path.join(WORK, f"{self.name}-{n}-{self.impl}.log"), "w").write(out)
        sh(["docker", "rm", "-f", self.ctr], check=False)
        log(f"{'kill' if kill else 'stop'} {self.name} {self.impl}")
        return out

    def logs(self):
        return sh(["docker", "logs", self.ctr], check=False, timeout=120)[1]

    def start_state(self, h_stop):
        """what this start loaded: head state present or repaired, and the full block it rewound to"""
        lg = self.logs()
        pre = lg.split("Started P2P networking")[0]
        full = [int(x) for x in re.findall(r"Loaded most recent local full block\s+number=(\d+)", pre)]
        loaded = full[-1] if full else None
        return {"head_state_missing": "Head state missing" in pre, "loaded_full_block": loaded, "head_at_stop": h_stop,
                "rewound_blocks": (h_stop - loaded) if (h_stop is not None and loaded is not None) else None}

    def rpc(self, method, *params, timeout=20):
        body = json.dumps({"jsonrpc": "2.0", "id": 1, "method": method, "params": list(params)}).encode()
        req = urllib.request.Request(f"http://127.0.0.1:{self.port}", data=body, headers={"Content-Type": "application/json"})
        with urllib.request.urlopen(req, timeout=timeout) as r:
            x = json.loads(r.read())
        if "error" in x:
            raise RuntimeError(f"{self.name} {method}: {x['error']}")
        return x["result"]

    def head(self):
        try:
            return int(self.rpc("eth_blockNumber", timeout=5), 16)
        except Exception:
            return None


# ---------------------------------------------------------------- watcher: block arrivals
class Watch(threading.Thread):
    """polls the heads of every node every 0.25 s; records when each new height is first seen"""

    def __init__(self, nodes):
        super().__init__(daemon=True)
        self.nodes, self.first_seen, self.stop_ev = nodes, {}, threading.Event()

    def run(self):
        while not self.stop_ev.is_set():
            for n in self.nodes:
                h = n.head()
                if h is not None:
                    for x in range(max(self.first_seen, default=-1) + 1, h + 1):
                        self.first_seen.setdefault(x, time.time())
            time.sleep(0.25)

    def max_gap(self, t0, t1):
        """longest time without a new block in [t0, t1]"""
        ts = sorted([t for t in self.first_seen.values() if t0 <= t <= t1] + [t0, t1])
        return round(max(b - a for a, b in zip(ts, ts[1:])), 2)


# ---------------------------------------------------------------- tx stream
# the live line unlocks nothing (no --unlock / --password): the stream signs with the keystore
# password per call (personal_sendTransaction over HTTP, allowed by --allow-insecure-unlock)
PASSWORD = open(os.path.join(KEYS, "password.txt")).read().strip()


class Scraper(threading.Thread):
    """the owner's Prometheus: GET /debug/metrics/prometheus every 15 s (--metrics --pprof on the live line)"""
    def __init__(self, nodes, every=15):
        super().__init__(daemon=True)
        self.nodes, self.every, self.stop_ev = nodes, every, threading.Event()
        self.res = {n.name: {"ok": 0, "errors": [], "samples_min": None, "samples_max": None, "ms_max": 0, "impl": None} for n in nodes}

    def run(self):
        while not self.stop_ev.is_set():
            for n in self.nodes:
                r = self.res[n.name]
                if getattr(n, "down", False):
                    continue   # stopped for a swap: the owner's Prometheus marks the target down, not an error
                try:
                    if n.head() is None:
                        continue
                except Exception:
                    continue
                r["impl"] = n.impl
                t = time.time()
                try:
                    with urllib.request.urlopen(f"http://127.0.0.1:{n.mport}/debug/metrics/prometheus", timeout=10) as resp:
                        body = resp.read().decode("utf-8", "replace")
                        code, ctype = resp.status, resp.headers.get("Content-Type", "")
                    lines = [l for l in body.splitlines() if l and not l.startswith("#")]
                    # exposition format: `name{labels} value`, the value a number
                    badl = [l for l in lines if len(l.rsplit(" ", 1)) != 2 or not re.match(r"^[-+0-9.eEInfNa]+$", l.rsplit(" ", 1)[1])]
                    if code != 200 or not lines or badl:
                        r["errors"].append({"t": round(t), "code": code, "type": ctype, "samples": len(lines), "bad": badl[:3]})
                    else:
                        r["ok"] += 1
                        r["samples_min"] = len(lines) if r["samples_min"] is None else min(r["samples_min"], len(lines))
                        r["samples_max"] = max(r["samples_max"] or 0, len(lines))
                        r["ms_max"] = max(r["ms_max"], round((time.time() - t) * 1000))
                except Exception as e:
                    r["errors"].append({"t": round(t), "error": repr(e)[:160]})
            self.stop_ev.wait(self.every)


class Stream(threading.Thread):
    """steady light stream with idle phases, so both block periods occur: ACTIVE s at one tx per
    INTERVAL s (transfers, a contract creation, contract calls), then IDLE s without txs. A tx is
    always pending while active (INTERVAL < block period), so a block with txs comes exactly one
    block period after its parent, and an empty one exactly one empty-block period after."""

    def __init__(self, senders, active=120, idle=200, interval=3):
        super().__init__(daemon=True)
        self.senders, self.active, self.idle, self.interval = senders, active, idle, interval
        self.stop_ev, self.sent, self.errors, self.hashes, self.contract = threading.Event(), 0, 0, [], None

    def one(self):
        n = self.senders[self.sent % len(self.senders)]
        frm = addr(n.i)
        to = addr(random.randrange(N))
        try:
            if self.sent % 10 == 3:   # contract creation: runtime stores calldata word 0 at slot 0
                h = n.rpc("personal_sendTransaction", {"from": frm, "gas": "0x30000", "gasPrice": "0x0",
                                                   "data": "0x600780600b6000396000f360003560005500"}, PASSWORD)
            elif self.contract and self.sent % 3 == 0:
                h = n.rpc("personal_sendTransaction", {"from": frm, "to": self.contract, "gas": "0x10000", "gasPrice": "0x0",
                                                   "data": "0x" + hex(self.sent)[2:].rjust(64, "0")}, PASSWORD)
            else:
                h = n.rpc("personal_sendTransaction", {"from": frm, "to": to, "value": hex(1000 + self.sent), "gas": "0x5208", "gasPrice": "0x0"}, PASSWORD)
            self.hashes.append(h)
        except Exception as e:
            self.errors += 1
            log("tx error", repr(e)[:200])
        self.sent += 1

    def run(self):
        while not self.stop_ev.is_set():
            end = time.time() + self.active
            while time.time() < end and not self.stop_ev.is_set():
                self.one()
                self.stop_ev.wait(self.interval)
            self.stop_ev.wait(self.idle)

    def find_contract(self, node):
        for h in self.hashes:
            try:
                r = node.rpc("eth_getTransactionReceipt", h)
            except Exception:
                continue
            if r and r.get("contractAddress"):
                self.contract = r["contractAddress"]
                return


# ---------------------------------------------------------------- checks
def chain(node, upto, start=0):
    out = {}
    for x in range(start, upto + 1):
        b = node.rpc("eth_getBlockByNumber", hex(x), False, timeout=30)
        out[x] = (b["hash"], b["stateRoot"], int(b["timestamp"], 16), len(b["transactions"]), b["miner"].lower(), qbft_round(b["extraData"]))
    return out


def agree(nodes, upto, start=0):
    """every node has every block 0..upto with the same hash and state root"""
    ref = chain(nodes[0], upto, start)
    bad = []
    for n in nodes[1:]:
        c = chain(n, upto, start)
        bad += [(n.name, x) for x in ref if ref[x][:2] != c[x][:2]]
    return ref, bad


def authors(node, frm, to):
    """QBFT proposer by height: the `miner` field (on the live Go nodes istanbul_getSignersFromBlock
    answers author null, 0 committers for QBFT blocks), asked of another node"""
    out = {}
    for x in range(frm, to + 1):
        try:
            out[x] = node.rpc("eth_getBlockByNumber", hex(x), False)["miner"].lower()
        except Exception as e:
            out[x] = f"error {e}"[:80]
    return out


def timing(ref, auth=None, impl_of=None, catch_up=()):
    """block intervals by kind (empty / with txs), by the author's implementation; a proposer's first
    own block after its catch-up import (`catch_up` heights) is its own kind: its header time is
    max(parent + period, now) with `now` at the import (Go engine.go:333-335), in both implementations"""
    rows = {}
    for x in sorted(ref)[1:]:
        if x - 1 not in ref:
            continue
        dt = ref[x][2] - ref[x - 1][2]
        kind = "txs" if ref[x][3] else "empty"
        if len(ref[x]) > 5 and ref[x][5]:
            kind += "-after-round-change"   # its timestamp depends on when the round changed
        elif x in catch_up:
            kind += "-first-after-catch-up"
        who = impl_of(auth.get(x)) if auth and impl_of else "-"
        rows.setdefault(f"{kind}/{who}", {}).setdefault(dt, 0)
        rows[f"{kind}/{who}"][dt] += 1
    return {k: dict(sorted(v.items())) for k, v in rows.items()}


def val_orders():
    """the validator set in Go's two orders: by bytes (a set built by startQBFT at genesis) and by
    the EIP-55 string (a set loaded from a stored snapshot after a restart), lower-cased"""
    b, st = addrorder.orders([addr(i) for i in VALIDATORS])
    return [x.lower() for x in b], [x.lower() for x in st]


def rotation(ref, frm, to):
    """which proposer order explains each block in [frm, to] (round robin: the proposer of a block
    committed in round r is order[(index(parent's proposer) + 1 + r) % 4]); and, for every block
    committed after a round change, whose round-0 turn was lost, under each order"""
    by, st = val_orders()
    out = {"string": 0, "byte": 0, "both": 0, "neither": 0, "lost_turn_string_order": {}, "lost_turn_byte_order": {}}
    for x in range(max(frm, 2), to + 1):
        if x not in ref or x - 1 not in ref:
            continue
        p, m, r = ref[x - 1][4], ref[x][4], ref[x][5] or 0
        exp = {k: (o[(o.index(p) + 1 + r) % len(o)] if p in o else None) for k, o in (("string", st), ("byte", by))}
        si, bi = exp["string"] == m, exp["byte"] == m
        out["both" if si and bi else "string" if si else "byte" if bi else "neither"] += 1
        if r and p in st:
            for k, o in (("lost_turn_string_order", st), ("lost_turn_byte_order", by)):
                w = o[(o.index(p) + 1) % len(o)][:10]
                out[k][w] = out[k].get(w, 0) + 1
    return out


def wait(cond, timeout, step=1.0):
    end = time.time() + timeout
    while time.time() < end:
        try:
            v = cond()
            if v:
                return v
        except Exception:
            pass
        time.sleep(step)
    return None


class Rehearsal:
    def __init__(self):
        self.inp = write_inputs()
        base = int(os.environ.get("PORT_BASE", str(random.randrange(42000, 52000))))
        self.nodes = [Node(i, self.inp, [base + j for j in range(N)]) for i in range(N)]
        self.res = {"go_image": GO_IMAGE, "rust_image": RUST_IMAGE, "checks": {}, "measure": {}, "events": [],
                    "genesis": {"period": PERIOD, "empty_period": EMPTY_PERIOD, "epoch": EPOCH}}
        for img in (GO_IMAGE, RUST_IMAGE):
            _, out = sh(["docker", "image", "inspect", "-f", "{{.Id}} {{index .Config.Labels \"org.opencontainers.image.revision\"}}", img], check=False)
            self.res.setdefault("image_ids", {})[img] = out.strip()
        self.watch = None
        self.stream = None
        self.phase = ""
        self.res["line"] = LINE
        by, st = val_orders()
        self.res["validator_orders"] = {"byte": by, "string": st, "differ": by != st,
                                        "checksummed": [addrorder.checksum(addr(i)) for i in VALIDATORS]}

    def check(self, name, ok, detail=None):
        name = f"{self.phase}/{name}" if getattr(self, "phase", "") else name
        # host load next to every check: a FAIL under load is told from a FAIL on a quiet machine
        try:
            load = [round(x, 1) for x in os.getloadavg()]
        except OSError:
            load = None
        self.res["checks"][name] = {"pass": bool(ok), "detail": detail, "loadavg": load}
        log(f"check {name}: {'PASS' if ok else 'FAIL'} load={load} {json.dumps(detail, default=str)[:400] if detail is not None else ''}")
        self.save()

    def save(self, name=None):
        json.dump(self.res, open(os.path.join(WORK, (name or self.res.get("stage", "rehearsal")) + ".json"), "w"), indent=1, default=str)

    def impl_of(self, a):
        for n in self.nodes:
            if addr(n.i) == a:
                return n.impl
        return "?"

    def network_down(self):
        if self.stream:
            self.stream.stop_ev.set()
        if self.watch:
            self.watch.stop_ev.set()
        for n in self.nodes:
            if n.impl:
                n.stop()
                n.impl = None

    def restart_all(self, label):
        """every pod restarted (production: all five were): each node then loads its validator set
        from the stored snapshot, sorted by the EIP-55 string, instead of the byte-sorted genesis set"""
        h0 = max(self.heads())
        t0 = time.time()
        for m in self.nodes:
            m.stop()
        for m in self.nodes:
            m.start(m.impl)
        topo = wait(lambda: [len(m.rpc("admin_peers")) for m in self.nodes] == EXPECTED_PEERS, 300)
        self.check(f"restart-all:{label}", bool(topo), {"head_before": h0, "peers": [len(m.rpc("admin_peers")) for m in self.nodes if m.head() is not None]})
        self.progress_check(f"after restart-all {label}")
        return h0, t0

    def observe(self, label, frm, minutes, own=None, signatures_t0=None, own_from=None):
        """run on for `minutes`, then: proposer order of every block since frm, round changes, whose
        turns were lost, the wedge signatures in every log, and the turns of `own` (string order)"""
        t0 = signatures_t0 or time.time()
        time.sleep(minutes * 60)
        h = min(self.heads())
        ref, bad = agree(self.nodes, h, start=max(0, frm - 1))
        rot = rotation(ref, frm, h)
        rr = self.rounds_report(label, t0, time.time(), frm - 1, h)
        sigs = {k: v["wedge_signatures"] for k, v in rr["logs"].items() if v["wedge_signatures"]}
        rec = {"label": label, "from": frm, "to": h, "blocks": h - frm + 1, "rotation": rot,
               "blocks_after_round_change": len(rr["blocks_after_round_change"]), "max_round": rr["max_round"],
               "wedge_signatures": sigs, "disagreements": bad[:5]}
        if own is not None:
            _, st = val_orders()
            me = addr(own.i)
            # own turns from own_from on: the turns that fell while it was held down are lost by design
            turns = [(x, ref[x][5], ref[x][4] == me) for x in range(max(own_from or frm, 2), h + 1)
                     if x - 1 in ref and ref[x - 1][4] in st and st[(st.index(ref[x - 1][4]) + 1) % len(st)] == me]
            rec["own_turns_string_order"] = {"node": own.name, "impl": own.impl, "turns": len(turns),
                                             "sealed_by_it_round0": sum(1 for _, r, mine in turns if not r and mine), "detail": turns[:20]}
        self.res.setdefault("observations", []).append(rec)
        log("observe", label, json.dumps({k: rec[k] for k in ("blocks", "rotation", "blocks_after_round_change", "max_round", "wedge_signatures")}),
            json.dumps(rec.get("own_turns_string_order", {}).get("turns")), json.dumps(rec.get("own_turns_string_order", {}).get("sealed_by_it_round0")))
        return rec

    def network_up(self):
        sh(["docker", "network", "rm", NET], check=False)
        sh(["docker", "network", "create", "--subnet", f"{SUBNET}.0/24", NET])
        for n in self.nodes:
            sh(["docker", "volume", "rm", n.vol], check=False)
            sh(["docker", "volume", "create", n.vol])
        for n in self.nodes:
            n.start("go")
        ok = wait(lambda: all(n.head() is not None for n in self.nodes), 180)
        self.check("go-network-rpc-up", ok)
        ok = wait(lambda: [len(n.rpc("admin_peers")) for n in self.nodes] == EXPECTED_PEERS, 180)
        self.check("go-network-topology(peers-3-4-4-4-3)", ok, [len(n.rpc("admin_peers")) for n in self.nodes])
        if not ok:
            raise RuntimeError("the Go network does not have the owner's topology; nothing after this would mean anything")
        self.watch = Watch(self.nodes)
        self.watch.start()
        self.stream = Stream([self.nodes[0], self.nodes[1]])
        self.stream.start()

    def others(self, n):
        return [m for m in self.nodes if m is not n]

    def heads(self):
        return [m.head() or 0 for m in self.nodes]

    def sealed_by(self, n, frm, to):
        a = authors(self.go_reader(n), frm, to)
        return [x for x, w in a.items() if w == addr(n.i)]

    def go_reader(self, exclude=None):
        for m in self.nodes:
            if m.impl == "go" and m is not exclude:
                return m
        return [m for m in self.nodes if m is not exclude][0]

    WEDGE_SIGS = ("invalid PRE-PREPARE message justification", "invalid PREPARE message digest")

    def rounds_report(self, label, t0, t1, h0, h1):
        """round changes in [t0, t1] (blocks h0+1..h1): from the chain (the round each block was
        committed in, QBFT extraData), and from the logs of every running container (TIMER CHANGING
        ROUND lines, highest round reached, the wedge signatures seen on the Go 1 s chain)"""
        reader = self.go_reader()
        blocks = []
        for x in range(h0 + 1, h1 + 1):
            try:
                b = reader.rpc("eth_getBlockByNumber", hex(x), False)
                prev = reader.rpc("eth_getBlockByNumber", hex(x - 1), False)
            except Exception:
                continue
            blocks.append({"h": x, "round": qbft_round(b["extraData"]), "miner": self.impl_of(b["miner"].lower()) + ":" + b["miner"][:8],
                           "dt_s": int(b["timestamp"], 16) - int(prev["timestamp"], 16), "txs": len(b["transactions"]),
                           "arrival_gap_s": round(self.watch.first_seen.get(x, 0) - self.watch.first_seen.get(x - 1, 0), 1)
                           if x in self.watch.first_seen and x - 1 in self.watch.first_seen else None})
        logs = {}
        for m in self.nodes:
            _, out = sh(["docker", "logs", "--since", str(int(t0)), "--until", str(int(t1) + 2), m.ctr], check=False, timeout=120)
            tl = [l for l in out.splitlines() if "TIMER CHANGING ROUND" in l]
            rs = [int(x) for l in tl for x in re.findall(r"current\.round=(\d+)", l)]
            logs[m.name] = {"impl": m.impl, "timer_round_changes": len(tl), "highest_round_left": max(rs) if rs else None,
                            "wedge_signatures": {sig: out.count(sig) for sig in self.WEDGE_SIGS if sig in out}}
        rc = [b for b in blocks if b["round"]]
        rec = {"label": label, "window_s": round(t1 - t0, 1), "blocks": len(blocks), "blocks_after_round_change": rc,
               "max_round": max((b["round"] or 0 for b in blocks), default=0), "logs": logs}
        self.res.setdefault("round_changes", []).append(rec)
        log("rounds", label, json.dumps({k: rec[k] for k in ("blocks", "max_round")}), [(b["h"], b["round"], b["dt_s"]) for b in rc][:8])
        return rec

    def progress_check(self, label, blocks=2, timeout=900):
        """a wedge = the network stops committing (the Go 1 s chain wedged after a round change);
        reported whatever the binary, with the wedge signatures of every node's log"""
        h = max(self.heads())
        t0 = time.time()
        ok = wait(lambda: min(m.head() or 0 for m in self.nodes if m.i in VALIDATORS) >= h + blocks, timeout, step=2)
        detail = {"head": h, "seconds": round(time.time() - t0, 1)}
        if not ok:
            detail["wedge_signatures"] = {m.name: {sig: m.logs().count(sig) for sig in self.WEDGE_SIGS} for m in self.nodes}
            detail["impls"] = [m.impl for m in self.nodes]
        self.check(f"no-wedge:{label}", ok, detail)
        return ok

    def swap(self, n, impl, label, expect_seal=True, removedb=False):
        """stop n, start `impl` on the same volume and key with the unchanged script; measure the
        outage, catch-up, its own sealed blocks, agreement of every node on every block"""
        h_before = max(x for x in self.heads() if x is not None)
        t0 = time.time()
        n.stop()
        down = {}
        if n.i in VALIDATORS and DOWN_BLOCKS:
            # production: 4 validators, quorum 3, no spare. Keep it down until DOWN_BLOCKS blocks are
            # committed without it, so its own proposer turn passes while it is down (a round change)
            hs = h_before
            got = wait(lambda: min(m.head() or 0 for m in self.nodes if m is not n and m.i in VALIDATORS) >= hs + DOWN_BLOCKS, DOWN_MAX, step=1)
            down = {"down_s": round(time.time() - t0, 1), "blocks_committed_while_down": max(m.head() or 0 for m in self.others(n)) - hs,
                    "network_advanced": bool(got)}
        t_start = time.time()
        n.start(impl, removedb=removedb)
        up = wait(lambda: n.head() is not None, 180)
        if not up:
            tail = n.logs().strip().splitlines()[-12:]
            self.check(f"swap:{label}", False, {"label": label, "node": n.name, "impl": impl, "rpc_up": False, "log_tail": tail})
            raise RuntimeError(f"{n.name} ({impl}) did not start: {tail[-3:]}")
        target = max(m.head() or 0 for m in self.others(n))
        stopped, loaded = getattr(n, "last_stop", {}), n.start_state(getattr(n, "last_stop", {}).get("head_at_stop"))
        # a graceful stop must be a stop: geth got SIGTERM, exited 0, and the next start (either
        # implementation) loads the head it stopped at, without "Head state missing, repairing"
        self.check(f"clean-stop-and-start:{label}", stopped.get("exit_code") == "0" and stopped.get("got_interrupt") and stopped.get("blockchain_stopped")
                   and not loaded["head_state_missing"] and loaded["loaded_full_block"] == stopped.get("head_at_stop"), {"stop": stopped, "start": loaded})
        caught = wait(lambda: (n.head() or 0) >= target, 300)
        t_caught = time.time()
        peers = wait(lambda: len(n.rpc("admin_peers")) >= EXPECTED_PEERS[n.i], 120)
        sealed = []
        if expect_seal:
            # its turn comes every 4 blocks; with the tx stream blocks are 10 s apart, idle 60 s
            def mine():
                h = max(m.head() or 0 for m in self.nodes)
                s = self.sealed_by(n, h_before + 1, h)
                return s or None
            sealed = wait(mine, 900, step=5) or []
        t1 = time.time()
        gap = self.watch.max_gap(t0, t1)
        upto = min(m.head() for m in self.nodes)
        _, bad = agree(self.nodes, upto)
        rounds = self.rounds_report(label, t0, t1, h_before, upto)
        rec = {"label": label, "node": n.name, "impl": impl, "rpc_up": bool(up), "caught_up_s": round(t_caught - t0, 1) if caught else None,
               "memory_of_stopped_container": n.mem[-1] if n.mem else None, "memory_now": n.memory(),
               "peers_as_before": bool(peers), "sealed_heights": sealed[:5], "outage_max_gap_s": gap, "agree_upto": upto, "disagreements": bad[:10],
               "head_before": h_before, **down, "stop": stopped, "start_state": loaded, "restart_to_caught_up_s": round(t_caught - t_start, 1) if caught else None,
               "round_changes": {"blocks": [(b["h"], b["round"], b["dt_s"]) for b in rounds["blocks_after_round_change"]],
                                 "max_round": rounds["max_round"]}}
        self.res["events"].append(rec)
        ok = up and caught and peers and (sealed or not expect_seal) and not bad and (not down or down["network_advanced"])
        self.check(f"swap:{label}", ok, rec)
        self.progress_check(label)
        return rec

    def timing_check(self, go_only, mixed, label):
        """emptyblockperiodseconds / blockperiodseconds: every interval before a Rust-proposed
        block must be one the Go-only control shows for the same kind of block (with txs /
        empty); the expected values are PERIOD and EMPTY_PERIOD; which block period applies with
        --istanbul.blockperiod 5 against the genesis value is read off the txs intervals"""
        def kinds(t, who):
            out = {}
            for k, hist in t.items():
                kind, impl = k.split("/")
                if who is None or impl == who:
                    out.setdefault(kind, set()).update(int(x) for x in hist)
            return out
        g, rr = kinds(go_only, None), kinds(mixed, "rust")
        # blocks committed in round 0 only: a round-changed block's timestamp depends on when the round
        # changed, which is not a property of the proposer (those are reported, not judged, here)
        judged = ("txs", "empty", "txs-first-after-catch-up", "empty-first-after-catch-up")
        # a Rust kind the Go control has no sample of is not judged: it fails as unjudged, it does not pass
        unjudged = sorted(k for k in rr if k in judged and k not in g)
        extra = {k: sorted(v - g.get(k, set())) for k, v in rr.items() if k in judged and k in g and v - g[k]}
        self.check(f"timestamps-rust-proposed-like-go:{label}", bool(rr) and not extra and not unjudged,
                   {"go_only": go_only, "mixed": mixed, "rust_intervals_not_in_go_control": extra, "unjudged_no_go_sample": unjudged,
                    "txs_interval_min_go": min(g.get("txs", {0})), "empty_interval_min_go": min(g.get("empty", {0}))})

    def authorship_check(self, n, heights):
        """which validator proposed a QBFT block, over JSON-RPC: eth_getBlockByNumber.miner and
        istanbul_getSignersFromBlock (author, committers), asked of a Go node and of n"""
        g = self.go_reader(n)
        rows, same = [], True
        for x in heights:
            a = {}
            for who, node in (("go", g), (n.impl, n)):
                try:
                    b = node.rpc("eth_getBlockByNumber", hex(x), False)
                    sg = node.rpc("istanbul_getSignersFromBlock", hex(x))
                    # Go answers {Number, Hash, Author, Committers}
                    a[who] = {"keys": sorted(sg), "miner": b["miner"].lower(), "author": (sg.get("Author") or sg.get("author") or "null").lower(),
                              "committers": sorted(c.lower() for c in (sg.get("Committers") or sg.get("committers") or []))}
                except Exception as e:
                    a[who] = {"error": repr(e)[:160]}
            # the committed seals are outside the block hash and each node keeps the quorum of seals it
            # collected (or received), so the committer SET legitimately differs between nodes, Go ones
            # included (seen 2026-12-03: block 120, same hash, node 4's seals differ from nodes 2, 3, 5).
            # Equal: keys, miner, author; per node: committers are >= 3 distinct validators
            vals = set(addr(i) for i in VALIDATORS)
            core = {json.dumps({k: v.get(k) for k in ("keys", "miner", "author", "error")}, sort_keys=True) for v in a.values()}
            quorum = all(len(set(v.get("committers", [])) & vals) >= 3 for v in a.values())
            same = same and len(core) == 1 and quorum
            rows.append({"height": x, **a})
        self.res["measure"]["authorship"] = rows
        self.check(f"authorship-rpc-same-on-go-and-{n.impl}", same, rows[:3])

    def removedb_probe(self):
        """`geth removedb --datadir /data/quorum` as his start script runs it (no terminal, stdin
        closed): Go 24.4 and Rust on copies of the follower's volume (node 2, the pod that runs
        it); exit code, output and what is left of the datadir must match"""
        n = self.nodes[1]
        n.stop()
        res = {}
        for impl, img in (("go", GO_IMAGE), ("rust", RUST_IMAGE)):
            vol = f"{PREFIX}-removedb-{impl}"
            sh(["docker", "volume", "rm", vol], check=False)
            sh(["docker", "volume", "create", vol])
            sh(["docker", "run", "--rm", "--platform", "linux/amd64", "--user", "0", "-v", f"{n.vol}:/src:ro", "-v", f"{vol}:/data/quorum",
                HELPER, "sh", "-c", "cp -a /src/. /data/quorum/"])
            rc, out = sh(["docker", "run", "--rm", "--platform", "linux/amd64", "-v", f"{vol}:/data/quorum", "--entrypoint", "/bin/sh", img,
                          "-c", "geth removedb --datadir /data/quorum < /dev/null; echo \"rc=$?\"; ls /data/quorum/geth | sort | tr '\\n' ' '; "
                                "echo; du -s /data/quorum/geth/chaindata 2>/dev/null | cut -f1"], check=False)
            lines = out.strip().splitlines()
            res[impl] = {"rc": next((l for l in lines if l.startswith("rc=")), None), "left": lines[-2:] if len(lines) >= 2 else lines,
                         "output_tail": lines[-8:]}
            sh(["docker", "volume", "rm", vol], check=False)
        n.start("go")
        same = res["go"]["rc"] == res["rust"]["rc"] and res["go"]["left"][0] == res["rust"]["left"][0]
        self.res["measure"]["removedb"] = res
        self.check("removedb-no-terminal-same-as-go", same, res)

    def init_log_check(self, n, label):
        """the start script's `geth init` on the existing datadir: exit is not checked by the
        script, so read its output in the container log"""
        out = n.logs()
        head = out.split("geth \\")[0] if "geth \\" in out else out[:4000]
        fatal = [l for l in out.splitlines()[:80] if "Fatal" in l or "panic" in l.lower()]
        wrote = "Successfully wrote genesis state" in out
        self.check(f"init-on-existing-datadir:{label}", wrote and not fatal, {"wrote_genesis_state": wrote, "fatal_lines": fatal[:3]})

    def flag_report(self, n, label):
        out = n.logs()
        lines = [l for l in out.splitlines() if any(w in l for w in ("Ignoring", "not supported", "unknown", "deprecated", "Fatal", "WARN"))]
        self.res.setdefault("flag_report", {})[label] = lines[:40]
        self.save()

    def kills(self, n, offsets=(0.3, 5.0, 9.6, 10.3), impl="rust"):
        """kill the Rust node at offsets after a block arrives, preferring the block before its
        turn (round-robin), restart it with the same script, measure what the other four do"""
        out = []
        for off in offsets:
            h = max(m.head() or 0 for m in self.nodes)
            a = authors(self.go_reader(n), max(1, h - 9), h)
            mine = [x for x, w in a.items() if w == addr(n.i)]
            # round robin over the 4 validators: next turn = last own block + 4; the block before it
            # is the trigger (a round change shifts the rotation; the record keeps what happened)
            trig = (mine[-1] + 3) if mine else h + 1
            while trig <= h:
                trig += 4
            seen = wait(lambda: (self.watch.first_seen.get(trig)), 900, step=0.05)
            if not seen:
                out.append({"offset": off, "error": "trigger block not seen"})
                continue
            time.sleep(max(0, seen + off - time.time()))
            t0 = time.time()
            n.stop(kill=True)
            time.sleep(30)   # the other four alone, its turn passes meanwhile
            h_mid = max(m.head() or 0 for m in self.others(n))
            t_start = time.time()
            n.start(impl)
            wait(lambda: n.head() is not None, 180)
            st = n.start_state(n.last_stop.get("head_at_stop"))
            caught = wait(lambda: (n.head() or 0) >= max(m.head() or 0 for m in self.others(n)), 300)
            back_s = round(time.time() - t_start, 1) if caught else None
            t1 = time.time() + 60
            time.sleep(60)
            gap = self.watch.max_gap(t0, t1)
            rc = {}
            try:
                rc = self.go_reader(n).rpc("istanbul_status", hex(max(1, trig - 5)), hex(h_mid))
            except Exception as e:
                rc = {"error": repr(e)[:200]}
            rr = self.rounds_report(f"kill {off}s", t0, t1, trig, min(m.head() or 0 for m in self.nodes))
            lg = n.logs()
            def at(pat):
                mm = re.search(r"\[\d\d-\d\d\|(\d\d:\d\d:\d\d)\.\d+\] " + pat, lg)
                return mm.group(1) if mm else None
            def secs(a, b):
                if not a or not b:
                    return None
                f = lambda x: int(x[:2]) * 3600 + int(x[3:5]) * 60 + int(x[6:8])
                return (f(b) - f(a)) % 86400
            p2p, sync0 = at("Started P2P networking"), at("Block synchronisation started")
            resync = {"head_state_missing_rewind": "Head state missing" in lg, "switch_to_fast_sync": "Switch sync mode from full sync to fast sync" in lg,
                      "p2p_started": p2p, "sync_started": sync0, "sync_start_delay_s": secs(p2p, sync0)}
            out.append({"offset_s_after_block_before_its_turn": off, "trigger": trig, "others_advanced_while_down": h_mid - trig,
                        "outage_max_gap_s": gap, "rejoined": bool(caught), "istanbul_status": rc,
                        "round_changes": [(b["h"], b["round"], b["dt_s"]) for b in rr["blocks_after_round_change"]], "max_round": rr["max_round"],
                        "impl": impl, "resync": resync, "start_state": st, "restart_to_head_s": back_s})
            log("kill", out[-1])
        upto = min(m.head() for m in self.nodes)
        _, bad = agree(self.nodes, upto)
        ok = all(o.get("rejoined") and o.get("others_advanced_while_down", -1) >= 0 for o in out) and not bad
        self.res["measure"]["kills"] = out
        self.check(f"kills:{n.name}", ok, {"kills": out, "disagreements": bad[:5]})
        self.progress_check(f"after kills of {n.name}")


def sigkill_parity(r, kills=int(os.environ.get("KILLS", "3")), kill_blocks=int(os.environ.get("KILL_BLOCKS", "12"))):
    """SIGKILL of validator-1 (OOM kill, node loss): to which block does the next start rewind and how
    long until it is back at the head, Go killed (Go restarts / Rust starts on it) against Rust killed
    (Rust restarts / Go starts on it), on one history with transactions after every Go node has
    written its state once (restart-all: head, head-1, head-127, core/blockchain.go Stop)"""
    r.res["stage"] = "sigkill"
    r.phase = "sigkill-parity"
    r.network_up()
    time.sleep(HISTORY_MIN * 60)
    r.restart_all("all Go nodes restarted once")
    time.sleep(SETTLE_MIN * 60)
    n, out = r.nodes[0], []
    def one(then, label):
        killed = n.impl
        h = max(m.head() or 0 for m in r.nodes)
        wait(lambda: max(m.head() or 0 for m in r.nodes) >= h + kill_blocks, 900, step=1)
        n.stop(kill=True)
        t = time.time()
        n.start(then)
        wait(lambda: n.head() is not None, 180)
        st = n.start_state(n.last_stop.get("head_at_stop"))
        caught = wait(lambda: (n.head() or 0) >= max(m.head() or 0 for m in r.others(n)), 900)
        rec = {"label": label, "killed": killed, "started": then, **st, "restart_to_head_s": round(time.time() - t, 1) if caught else None,
               "stop_exit_code": n.last_stop.get("exit_code")}
        log("sigkill", rec)
        out.append(rec)
    for i in range(kills):
        one("go", f"go killed, go restarts #{i + 1}")
    one("rust", "go killed, rust starts on its datadir")
    for i in range(kills):
        one("rust", f"rust killed, rust restarts #{i + 1}")
    one("go", "rust killed, go starts on its datadir")
    r.res["measure"]["sigkill"] = out
    go_t = [o["loaded_full_block"] for o in out if o["killed"] == "go" and o["loaded_full_block"] is not None]
    rs_t = [o["loaded_full_block"] for o in out if o["killed"] == "rust" and o["loaded_full_block"] is not None]
    # the Rust kills come later on the same history: Rust must not rewind below a block Go rewound to
    r.check("sigkill-rust-rewinds-no-further-than-go", len(go_t) == kills + 1 and len(rs_t) == kills + 1 and min(rs_t) >= max(go_t)
            and all(o["restart_to_head_s"] is not None for o in out),
            {"go_killed_loaded": go_t, "rust_killed_loaded": rs_t, "kills": out})
    upto = min(m.head() for m in r.nodes)
    _, bad = agree(r.nodes, upto)
    r.check("sigkill-final-agreement", not bad, {"head": upto, "disagreements": bad[:5]})


def stage1(r, then_rolling=False):
    r.res["stage"] = "stage1"
    by, st = val_orders()
    r.check("validator-orders-differ(byte vs EIP-55 string)", by != st, {"byte": by, "string": st})
    if by == st:
        raise RuntimeError("the validator addresses sort the same under both rules; generate keys until they differ")
    v1 = r.nodes[0]
    # (c) control state: fresh from genesis, never restarted, every node in byte order. A restarted
    # node loads string order: Go -> Go shows lost turns by itself (Go's own defect); Go -> Rust must be
    # neither better nor worse
    if CONTROL_MIN:
        for impl in ("go", "rust"):
            r.phase = f"fresh-never-restarted/{impl}"
            r.network_up()
            time.sleep(CONTROL_MIN * 60)
            h = min(r.heads())
            ref, _ = agree(r.nodes, h)
            r.res["measure"][f"{r.phase}/rotation_before"] = rotation(ref, 2, h)
            rec = r.swap(v1, impl, f"validator-1 go->{impl} in a never-restarted network", expect_seal=False)
            r.observe(f"{r.phase}: after validator-1 restarted as {impl}", rec["head_before"] + 1, OBSERVE_MIN, own=v1,
                      signatures_t0=time.time())
            r.network_down()
    # production state: started, then every node restarted once; the rotation must be the string order
    r.phase = "production-state"
    r.network_up()
    log(f"history {HISTORY_MIN} min with the light stream" + (f", then on to block {MIN_HEAD}" if MIN_HEAD else ""))
    time.sleep(HISTORY_MIN * 60)
    if MIN_HEAD:
        # (d) beyond the first stored checkpoint snapshot (multiples of 1024): a restart then loads
        # that snapshot instead of the block-0 one
        wait(lambda: min(r.heads()) >= MIN_HEAD, 6 * 3600, step=10)
    r.stream.find_contract(r.nodes[0])
    h = min(r.heads())
    r.check("history-built", h and h > 0, {"head": h, "txs_sent": r.stream.sent, "tx_errors": r.stream.errors, "contract": r.stream.contract})
    ref, bad = agree(r.nodes, h)
    r.res["measure"]["fresh_rotation"] = rotation(ref, 2, h)
    r.check("go-only-history-agrees", not bad, {"head": h})
    hR, _ = r.restart_all("all Go nodes restarted once")
    obs = r.observe("production-state: all Go after restart-all", hR + 2, SETTLE_MIN)
    rot = obs["rotation"]
    r.check("rotation-is-string-order-after-restart-all", rot["neither"] == 0 and rot["byte"] == 0 and rot["string"] > 0, rot)
    h = min(r.heads())
    ref, _ = agree(r.nodes, h)
    auth = authors(r.nodes[0], 1, h)
    r.res["measure"]["go_only_timing"] = timing({x: ref[x] for x in ref if x > hR}, auth, r.impl_of)
    rc0 = [(x, ref[x][5], ref[x][2] - ref[x - 1][2], ref[x][3]) for x in sorted(ref)[1:] if ref[x][5]]
    r.res["measure"]["go_only_round_changes"] = {"blocks": len(ref) - 1, "after_round_change": rc0}
    log("go-only: blocks committed after a round change (h, round, dt, txs)", rc0[:20])
    r.flag_report(v1, "go-validator-1")
    # control: Go -> Go restart of validator-1, production state
    ctl = r.swap(v1, "go", "validator-1 go->go (control)")
    r.res["measure"]["control_go_go"] = ctl
    ctl_obs = r.observe("production-state: after validator-1 go->go", ctl["head_before"] + 1, OBSERVE_MIN, own=v1,
                        own_from=ctl["head_before"] + ctl.get("blocks_committed_while_down", 0) + 1)
    # Go -> Rust
    rec = r.swap(v1, "rust", "validator-1 go->rust")
    r.init_log_check(v1, "rust-on-go-datadir")
    r.authorship_check(v1, (rec["sealed_heights"] or [])[:2] + [rec["head_before"]])
    r.flag_report(v1, "rust-validator-1")
    r.res["measure"]["go_rust"] = rec
    rs_obs = r.observe("production-state: after validator-1 go->rust", rec["head_before"] + 1, OBSERVE_MIN, own=v1,
                       own_from=rec["head_before"] + rec.get("blocks_committed_while_down", 0) + 1)
    ot = rs_obs["own_turns_string_order"]
    r.check("rust-rotates-in-string-order", rs_obs["rotation"]["neither"] == 0 and rs_obs["rotation"]["byte"] == 0 and ot["turns"] > 0
            and ot["sealed_by_it_round0"] == ot["turns"] and not rs_obs["wedge_signatures"]
            and rs_obs["blocks_after_round_change"] / max(1, rs_obs["blocks"]) <= ctl_obs["blocks_after_round_change"] / max(1, ctl_obs["blocks"]) + 1e-9,
            {"rust": {k: rs_obs[k] for k in ("blocks", "rotation", "blocks_after_round_change", "max_round", "wedge_signatures")}, "own_turns": ot,
             "go_go_control": {k: ctl_obs[k] for k in ("blocks", "rotation", "blocks_after_round_change", "max_round", "wedge_signatures")},
             "control_own_turns": ctl_obs.get("own_turns_string_order")})
    # run mixed for a while: both periods with a Rust proposer, scraped like the owner's Prometheus does
    h_mx0 = max(r.heads())
    scr = Scraper([v1, r.nodes[2]])
    scr.start()
    time.sleep(MIXED_MIN * 60)
    scr.stop_ev.set()
    scr.join(30)
    h2 = min(r.heads())
    ref, bad = agree(r.nodes, h2)
    auth = authors(r.go_reader(v1), 1, h2)
    # the first own block after a rejoin is proposed a few seconds late in both implementations (seen
    # 2026-12-03: Go control block 98 at +13 s instead of 10, Rust block 125 at +62 s instead of 60): it is
    # reported per implementation and left out of the steady-state comparison
    first_rs = (rec["sealed_heights"] or [None])[0]
    first_go = (ctl["sealed_heights"] or [None])[0]
    def late(x):
        if x is None or x not in ref or x - 1 not in ref:
            return None
        return {"height": x, "dt": ref[x][2] - ref[x - 1][2], "nominal": PERIOD if ref[x][3] else EMPTY_PERIOD, "round": ref[x][5]}
    r.res["measure"]["first_block_after_rejoin"] = {"go_control": late(first_go), "rust": late(first_rs)}
    # metrics scraped every 15 s: no error, and the Rust validator's turns in that window all sealed by it at round 0
    _, st_order = val_orders()
    me = addr(v1.i).lower()
    pred = st_order[(st_order.index(me) - 1) % len(st_order)]
    turns = [x for x in range(h_mx0 + 1, h2 + 1) if x in ref and x - 1 in ref and ref[x - 1][4] == pred]
    lost = [(x, ref[x][4][:10], ref[x][5]) for x in turns if not (ref[x][4] == me and ref[x][5] == 0)]
    sres = scr.res
    r.check("metrics-scraped-every-15s-no-effect-on-turns",
            all(v["ok"] > 0 and not v["errors"] for v in sres.values()) and turns and not lost,
            {"scrapes": sres, "window": [h_mx0 + 1, h2], "rust_turns": len(turns), "not_sealed_by_it_at_round0": lost})
    # the Go control's own first-after-catch-up sample (from the Go->Go swap) joins the Go-only set
    if first_go is not None and first_go in ref and first_go - 1 in ref:
        for k, hist in timing({first_go - 1: ref[first_go - 1], first_go: ref[first_go]}, auth, r.impl_of, catch_up={first_go}).items():
            for dt, c in hist.items():
                r.res["measure"]["go_only_timing"].setdefault(k, {}).setdefault(dt, 0)
                r.res["measure"]["go_only_timing"][k][dt] += c
    r.res["measure"]["mixed_timing"] = timing({x: ref[x] for x in ref if x >= rec["head_before"]}, auth, r.impl_of,
                                              catch_up={first_rs} if first_rs else set())
    r.check("mixed-1-rust-agrees", not bad, {"head": h2})
    r.timing_check(r.res["measure"]["go_only_timing"], r.res["measure"]["mixed_timing"], "mixed-1")
    # kills of the Rust node around its turns
    r.kills(v1)
    # rollback after the Rust node sealed: Go on the volume Rust wrote, no removedb
    rb = r.swap(v1, "go", "validator-1 rust->go rollback after sealing")
    r.init_log_check(v1, "go-on-rust-datadir")
    r.observe("production-state: after rollback rust->go", rb["head_before"] + 1, OBSERVE_MIN, own=v1)
    # Rust again, then rollback after it only followed (stopped right after catching up)
    r.swap(v1, "rust", "validator-1 go->rust again", expect_seal=False)
    r.swap(v1, "go", "validator-1 rust->go rollback after following only")
    r.removedb_probe()
    wait(lambda: r.nodes[1].head() is not None and r.nodes[1].head() >= max(r.heads()) - 1, 300)
    h3 = min(r.heads())
    ref, bad = agree(r.nodes, h3)
    r.check("stage1-final-agreement", not bad, {"head": h3})
    r.res["tx"] = {"sent": r.stream.sent, "errors": r.stream.errors}
    r.save("stage1")
    if not then_rolling:
        return
    r.res["stage"] = "rolling"
    # stages 2..5: replace one validator at a time, rollback at each stage then forward again
    for k in range(1, N):
        n = r.nodes[k]
        # validator-1 is Go after the stage-1 rollbacks: put the earlier ones back on Rust first
        for j in range(k):
            if r.nodes[j].impl != "rust":
                r.swap(r.nodes[j], "rust", f"validator-{j + 1} go->rust (stage {k + 1} setup)", expect_seal=(j in VALIDATORS))
        r.swap(n, "rust", f"validator-{k + 1} go->rust (stage {k + 1})", expect_seal=(k in VALIDATORS))   # node 2 follows only
        r.swap(n, "go", f"validator-{k + 1} rust->go rollback (stage {k + 1})", expect_seal=(k in VALIDATORS))
        r.swap(n, "rust", f"validator-{k + 1} go->rust again (stage {k + 1})", expect_seal=(k in VALIDATORS))
        time.sleep(300)
        h = min(r.heads())
        _, bad = agree(r.nodes, h)
        r.check(f"stage{k + 1}-{k + 1}-rust-agrees", not bad, {"head": h, "impls": [m.impl for m in r.nodes]})
    # all Rust: keep running, then all five stopped and started together (the W-4 situation)
    time.sleep(300)
    hA = min(r.heads())
    for m in r.nodes:
        m.stop()
    for m in r.nodes:
        m.start("rust")
    t0 = time.time()
    adv = wait(lambda: min(m.head() or 0 for m in r.nodes) > hA + 2, 900, step=2)
    r.check("all-rust-restart-together-advances", adv, {"head_before": hA, "seconds": round(time.time() - t0, 1)})
    # a Go node syncs and rejoins as a validator: validator-5 wiped and started on Go
    v5 = r.nodes[4]
    v5.stop()
    sh(["docker", "volume", "rm", v5.vol], check=False)
    sh(["docker", "volume", "create", v5.vol])
    r.swap(v5, "go", "validator-5 fresh Go syncs from the all-Rust network and seals")
    h = min(r.heads())
    _, bad = agree(r.nodes, h)
    r.check("rolling-final-agreement", not bad, {"head": h, "impls": [m.impl for m in r.nodes]})
    r.save("rolling")


def cold_starts(r, impl, reps):
    """W-4: the whole network stopped (clean) and started together, as the owner's five StatefulSets
    would; per repetition: seconds to the full static mesh (3-4-4-4-3), to the first new block, the
    round of the first new blocks and the TIMER round changes logged before it"""
    out = []
    for k in range(reps):
        h0 = max(r.heads())
        for m in r.nodes:
            m.stop()
        t0 = time.time()
        for m in r.nodes:
            m.start(impl)
        mesh = wait(lambda: [len(m.rpc("admin_peers")) for m in r.nodes] == EXPECTED_PEERS, 900, step=0.5)
        t_mesh = round(time.time() - t0, 1) if mesh else None
        first = wait(lambda: min(m.head() or 0 for m in r.nodes if m.i in VALIDATORS) > h0, 900, step=0.5)
        t_first = round(time.time() - t0, 1) if first else None
        wait(lambda: min(m.head() or 0 for m in r.nodes) >= h0 + 3, 900, step=1)
        h1 = min(r.heads())
        ref = chain(r.go_reader(), min(h1, h0 + 3), h0 + 1)
        timers = {}
        for m in r.nodes:
            if m.i in VALIDATORS:
                try:
                    timers[m.name] = m.logs().count("TIMER CHANGING ROUND")
                except Exception as e:
                    timers[m.name] = f"log not read: {e!r}"[:80]
        peers_at = [len(m.rpc("admin_peers")) for m in r.nodes]
        rec = {"impl": impl, "rep": k + 1, "head_before": h0, "mesh_s": t_mesh, "first_block_s": t_first,
               "rounds_of_first_blocks": [(x, ref[x][5]) for x in sorted(ref)], "timer_round_changes": timers, "peers_after": peers_at}
        log("cold-start", rec)
        out.append(rec)
    r.res["measure"].setdefault("cold_starts", []).extend(out)
    r.check(f"w4-cold-start-{impl}x{reps}-advances(informational: numbers in measure.cold_starts)",
            all(o["first_block_s"] is not None for o in out), out)
    return out


def stale_timer_probe(r, impl, reps=2):
    """the turn lost at block 206 of prof-roll: a validator whose sync import of block N-1 comes more than
    a block period after N-1's timestamp issues its request for N at once; its empty-block delay timer
    (request.go:82 / request.rs:91) then fires 50 s later, after N is committed, and starts a 10 s
    ROUND-CHANGE timer in sequence N+1 (nothing stops that delay timer at the commit). If it proposes N+1
    and N+1 is empty, that timer fires inside its own 50 s wait and the turn is lost. Reproduced on an
    idle network (no transactions): X = proposer of N+1 is stopped 1 s after N-1 arrives and started
    13 s later, on `impl`."""
    _, st = val_orders()
    out = []
    for k in range(reps):
        h = max(r.heads())
        wait(lambda: r.watch.first_seen.get(h + 1), 400, step=0.05)
        time.sleep(1)
        ref = chain(r.go_reader(), h + 1, h)
        m_prev = ref[h + 1][4]
        p_n = st[(st.index(m_prev) + 1) % len(st)]
        x_addr = st[(st.index(p_n) + 1) % len(st)]   # proposer of N+1 (round 0)
        n = [m for m in r.nodes if addr(m.i).lower() == x_addr][0]
        n.stop()
        time.sleep(13)
        n.start(impl)
        ok = wait(lambda: min(m.head() or 0 for m in r.nodes if m.i in VALIDATORS) >= h + 3, 600, step=1)
        ref = chain(r.go_reader(n), h + 3, h + 1)
        lg = n.logs()
        seq = h + 3
        timer_lines = [l[:160] for l in lg.splitlines() if "TIMER CHANGING ROUND" in l and f"sequence={seq} " in l + " "]
        rec = {"impl": impl, "rep": k + 1, "node": n.name, "N-1": h + 1, "N": h + 2, "N+1": seq, "advanced": bool(ok),
               "proposer_N": p_n[:10], "block_N+1": {"miner": ref[seq][4][:10] if seq in ref else None, "round": ref[seq][5] if seq in ref else None,
                                                     "txs": ref[seq][3] if seq in ref else None},
               "turn_lost": seq in ref and not (ref[seq][4] == x_addr and ref[seq][5] == 0), "timer_round_changes_in_N+1": timer_lines[:3]}
        log("stale-timer", rec)
        out.append(rec)
        time.sleep(70)
    r.res["measure"].setdefault("stale_timer", []).extend(out)
    return out


def w4(r):
    """W-4 cold starts on a quiet machine, all Go (control) then all Rust, and the stale-timer probe on
    both; the network idle (no transactions) for the probe"""
    r.res["stage"] = "w4"
    r.phase = "w4"
    r.network_up()
    time.sleep(HISTORY_MIN * 60)
    r.restart_all("all Go nodes restarted once")
    r.stream.stop_ev.set()
    time.sleep(SETTLE_MIN * 60)
    if os.environ.get("W4_GO_ONLY"):
        # re-measure the Go control alone (a load spike confounded the first one)
        cold_starts(r, "go", COLD_REPS)
        h = min(r.heads())
        _, bad = agree(r.nodes, h)
        r.check("w4-go-only-final-agreement", not bad, {"head": h})
        r.save("w4")
        return
    go_p = stale_timer_probe(r, "go")
    go_c = cold_starts(r, "go", COLD_REPS)
    for m in r.nodes:
        m.stop()
    for m in r.nodes:
        m.start("rust")
    wait(lambda: [len(m.rpc("admin_peers")) for m in r.nodes] == EXPECTED_PEERS, 600, step=1)
    r.progress_check("all Rust after switch")
    time.sleep(SETTLE_MIN * 60)
    rs_p = stale_timer_probe(r, "rust")
    rs_c = cold_starts(r, "rust", COLD_REPS)
    r.check("stale-timer-turn-loss-same-in-go-and-rust", [p["turn_lost"] for p in go_p] == [p["turn_lost"] for p in rs_p],
            {"go": go_p, "rust": rs_p})
    h = min(r.heads())
    _, bad = agree(r.nodes, h)
    r.check("w4-final-agreement", not bad, {"head": h})
    r.save("w4")


def rolling(r):
    """stages 2-5 in the production state, one run: validator-1, then node 2 (the follower; its line runs
    `geth removedb` first and is judged as it behaves), validators 3, 4, 5 replaced one at a time; after
    each step catch-up, peers, clean stop/start, quorum margin while it is down, own turns at round 0,
    block intervals like Go's, no wedge, agreement; then single-node operations on the all-Rust network,
    then the W-4 cold starts (all Rust, all Go control)"""
    r.res["stage"] = "rolling"
    r.phase = "rolling"
    r.network_up()
    time.sleep(HISTORY_MIN * 60)
    r.stream.find_contract(r.nodes[0])
    h = min(r.heads())
    r.check("history-built", h and h > 0, {"head": h, "txs_sent": r.stream.sent, "tx_errors": r.stream.errors})
    hR, _ = r.restart_all("all Go nodes restarted once")
    obs = r.observe("rolling: all Go after restart-all", hR + 2, SETTLE_MIN)
    rot = obs["rotation"]
    r.check("rotation-is-string-order-after-restart-all", rot["neither"] == 0 and rot["byte"] == 0 and rot["string"] > 0, rot)
    scr = Scraper(r.nodes)
    scr.start()
    v1 = r.nodes[0]
    # Go control: validator-1 go->go, its first own block after the catch-up joins the Go-only timing set
    ctl = r.swap(v1, "go", "validator-1 go->go (control)")
    r.observe("rolling: after validator-1 go->go", ctl["head_before"] + 1, OBSERVE_MIN, own=v1,
              own_from=ctl["head_before"] + ctl.get("blocks_committed_while_down", 0) + 1)
    hG = min(r.heads())
    ref, _ = agree(r.nodes, hG)
    auth = authors(r.go_reader(), 1, hG)
    first_go = (ctl["sealed_heights"] or [None])[0]
    go_only = timing({x: ref[x] for x in ref if x > hR}, auth, lambda a: "go", catch_up={first_go} if first_go else set())
    r.res["measure"]["go_only_timing"] = go_only
    for k in range(N):
        n = r.nodes[k]
        val = k in VALIDATORS
        rec = r.swap(n, "rust", f"{n.name} go->rust (step {k + 1}, {sum(m.impl == 'rust' for m in r.nodes) + 1} Rust)", expect_seal=val)
        # quorum margin: with one validator down the other three (now a Go/Rust mix) must keep committing
        if val:
            r.check(f"quorum-margin-while-{n.name}-down", rec.get("network_advanced") and rec.get("blocks_committed_while_down", 0) >= DOWN_BLOCKS,
                    {k2: rec.get(k2) for k2 in ("down_s", "blocks_committed_while_down", "network_advanced", "round_changes")})
        own_from = rec["head_before"] + rec.get("blocks_committed_while_down", 0) + 1
        o = r.observe(f"rolling: after {n.name} go->rust", rec["head_before"] + 1, OBSERVE_MIN, own=n if val else None, own_from=own_from)
        if val:
            ot = o["own_turns_string_order"]
            r.check(f"own-turns-round0:{n.name}", ot["turns"] > 0 and ot["sealed_by_it_round0"] == ot["turns"] and not o["wedge_signatures"]
                    and o["rotation"]["neither"] == 0 and o["rotation"]["byte"] == 0, {"own_turns": ot, "rotation": o["rotation"],
                    "blocks_after_round_change": o["blocks_after_round_change"], "max_round": o["max_round"], "wedge_signatures": o["wedge_signatures"]})
        h2 = min(r.heads())
        ref, bad = agree(r.nodes, h2)
        auth = authors(r.go_reader(), rec["head_before"], h2)
        # the swapped node's first own block after its catch-up import is its own kind (Go control: first_go)
        firsts = set((rec["sealed_heights"] or [])[:1]) if val else set()
        win = {x: ref[x] for x in ref if x >= rec["head_before"]}
        r.timing_check(go_only, timing(win, auth, r.impl_of, catch_up=firsts), f"after-{n.name}")
        r.check(f"agreement-after-{n.name}", not bad, {"head": h2, "impls": [m.impl for m in r.nodes]})
    # all five Rust
    hA = min(r.heads())
    o = r.observe("rolling: all Rust", hA, MIXED_MIN)
    r.check("all-rust-rotation-and-no-wedge", o["rotation"]["neither"] == 0 and o["rotation"]["byte"] == 0 and not o["wedge_signatures"] and not o["disagreements"],
            {k2: o[k2] for k2 in ("blocks", "rotation", "blocks_after_round_change", "max_round", "wedge_signatures", "disagreements")})
    h2 = min(r.heads())
    ref, _ = agree(r.nodes, h2)
    auth = authors(r.go_reader(), hA, h2)
    r.timing_check(go_only, timing({x: ref[x] for x in ref if x >= hA}, auth, r.impl_of), "all-rust")
    # single-node operations on the all-Rust network
    r.swap(r.nodes[2], "rust", "validator-3 rust->rust clean restart (all Rust)")
    r.kills(r.nodes[3], offsets=(5.0,), impl="rust")
    r.swap(r.nodes[4], "go", "validator-5 rust->go rollback on Rust-written data (all-Rust network)")
    r.swap(r.nodes[4], "rust", "validator-5 go->rust again")
    scr.stop_ev.set()
    scr.join(30)
    r.check("metrics-scraped-every-15s-through-rolling", all(v["ok"] > 0 and not v["errors"] for v in scr.res.values()), scr.res)
    h3 = min(r.heads())
    _, bad = agree(r.nodes, h3)
    r.check("rolling-final-agreement", not bad, {"head": h3, "impls": [m.impl for m in r.nodes]})
    r.res["tx"] = {"sent": r.stream.sent, "errors": r.stream.errors}
    r.save("rolling")
    # W-4, a separate labelled check: cold starts of the whole network, all Rust, then all Go as control
    r.phase = "w4-cold-start"
    cold_starts(r, "rust", COLD_REPS)
    cold_starts(r, "go", COLD_REPS)
    r.save("rolling")


def down():
    for i in range(N):
        sh(["docker", "rm", "-f", f"{PREFIX}-goquorum-node-validator-{i + 1}"], check=False)
        sh(["docker", "volume", "rm", f"{PREFIX}-data-{i + 1}"], check=False)
    sh(["docker", "network", "rm", NET], check=False)


def main():
    import signal
    signal.signal(signal.SIGTERM, lambda *a: (_ for _ in ()).throw(KeyboardInterrupt()))   # run the cleanup on TERM
    cmd = sys.argv[1] if len(sys.argv) > 1 else "stage1"
    if cmd == "down":
        return down()
    r = Rehearsal()
    try:
        if cmd == "rolling":
            rolling(r)
        elif cmd == "w4":
            w4(r)
        elif cmd == "sigkill":
            sigkill_parity(r)
            r.save("sigkill")
        elif cmd == "killctl":   # the kills of stage 1 with validator-1 on Go: the control for the Rust kills
            r.res["stage"] = "killctl"
            r.phase = "production-state-go-kill-control"
            r.network_up()
            time.sleep(HISTORY_MIN * 60)
            r.restart_all("all Go nodes restarted once")
            time.sleep(SETTLE_MIN * 60)
            r.kills(r.nodes[0], impl="go")
            r.save("killctl")
        elif cmd == "smoke":   # harness check: Go network, 2 min, Go->Go restart of validator-1
            r.res["stage"] = "smoke"
            r.network_up()
            time.sleep(120)
            r.swap(r.nodes[0], "go", "smoke go->go")
        else:
            stage1(r, then_rolling=(cmd == "rolling"))
    except (Exception, KeyboardInterrupt):
        import traceback
        r.check("harness-step", False, traceback.format_exc()[-2500:])
    finally:
        if r.stream:
            r.stream.stop_ev.set()
        if r.watch:
            r.watch.stop_ev.set()
        r.save()
        if os.environ.get("KEEP", "0") != "1":
            for n in r.nodes:
                try:
                    n.stop()
                except Exception:
                    pass
    ok = all(c["pass"] for c in r.res["checks"].values())
    log("RESULT", "PASS" if ok else "FAIL")
    return 0 if ok else 1


if __name__ == "__main__":
    sys.exit(main())
