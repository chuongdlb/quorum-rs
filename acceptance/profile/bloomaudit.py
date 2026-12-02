#!/usr/bin/env python3
"""bloomaudit.py RUST_IMAGE WORK : independent audit of the bloombits index (6e77d93 and its geth wiring).

WORK holds genesis.json, chain.rlp (a sealed QBFT chain of more than 2 x 4096 + 256 blocks with logs, made
with acceptance/cifs/tailgen `logs`), go-dd.raw (the Go 24.4 index of that chain, dumped by bin/rawdump)
and bin/rawdump (every "B" bloombits and "iB" metadata key/value of a datadir, hex, in key order).
1. Rust imports the chain into its own datadir and runs until it has indexed both sections; stopped
   cleanly, its raw dump must equal Go's byte for byte (keys and values).
2. eth_getLogs, a battery over section boundaries, the unindexed tail, addresses and topics, asked of a Go
   node on the Go datadir, the Rust node on the Rust datadir and the Rust node on the Go-indexed datadir:
   the answers (or errors) must be equal. Answers that are all empty would prove nothing: the battery
   must find logs in both sections and in the tail.
All containers bind 127.0.0.1 high ports, --nodiscover --maxpeers 0."""
import hashlib
import json
import os
import random
import shutil
import subprocess
import sys
import time
import urllib.request

RS, W = sys.argv[1], sys.argv[2]
GO = os.environ.get("GO_IMAGE", "quorumengineering/quorum:24.4")
SECTION = 4096


def sh(*a, check=True, timeout=900):
    p = subprocess.run(list(a), capture_output=True, text=True, timeout=timeout)
    if check and p.returncode:
        raise RuntimeError(f"{a[:4]}: {p.stderr[-500:]}")
    return p.stdout


def rpc(port, method, *params):
    body = json.dumps({"jsonrpc": "2.0", "id": 1, "method": method, "params": list(params)}).encode()
    req = urllib.request.Request(f"http://127.0.0.1:{port}", data=body, headers={"Content-Type": "application/json"})
    with urllib.request.urlopen(req, timeout=120) as r:
        return json.loads(r.read())


def node(name, img, dd, port):
    sh("docker", "rm", "-f", name, check=False)
    sh("docker", "run", "-d", "--name", name, "-p", f"127.0.0.1:{port}:8545", "-e", "PRIVATE_CONFIG=ignore", "-v", f"{dd}:/d",
       "--entrypoint", "/bin/sh", img, "-c",
       "exec geth --datadir /d --nodiscover --ipcdisable --port 47311 --maxpeers 0 --syncmode full "
       "--http --http.addr 0.0.0.0 --http.vhosts '*' --http.api eth,net,web3")
    for _ in range(120):
        try:
            if "result" in rpc(port, "eth_blockNumber"):
                return
        except Exception:
            pass
        time.sleep(1)
    raise RuntimeError(f"{name} RPC not up: {sh('docker', 'logs', '--tail', '15', name, check=False)}")


def stop(name):
    sh("docker", "stop", "-t", "60", name, check=False)
    ec = sh("docker", "inspect", "-f", "{{.State.ExitCode}}", name, check=False).strip()
    logs = sh("docker", "logs", name, check=False) + subprocess.run(["docker", "logs", name], capture_output=True, text=True).stderr
    sh("docker", "rm", "-f", name, check=False)
    return ec, logs


res = {"rust_image": RS, "go_image": GO, "checks": {}}


def check(name, ok, detail):
    res["checks"][name] = {"pass": bool(ok), "detail": detail}
    print(f"{'PASS' if ok else 'FAIL'} {name} {json.dumps(detail)[:600]}", flush=True)


# 1. Rust-indexed datadir
rdd = os.path.join(W, "rs-dd")
shutil.rmtree(rdd, ignore_errors=True)
os.makedirs(rdd)
out = sh("docker", "run", "--rm", "-e", "PRIVATE_CONFIG=ignore", "-v", f"{W}:/w", "-v", f"{rdd}:/d", "--entrypoint", "/bin/sh", RS, "-c",
         "geth --datadir /d init /w/genesis.json >/dev/null 2>&1 && geth --datadir /d --syncmode full import /w/chain.rlp 2>&1 | tail -2")
print("rust import:", out.strip()[-200:])
port = random.randrange(44000, 51000)
node("qprof-bloomaudit-rs", RS, rdd, port)
head = int(rpc(port, "eth_blockNumber")["result"], 16)
t0 = time.time()
# wait for the indexer's own completion line (Go and Rust log "Finished upgrading chain index type=bloombits")
for _ in range(180):
    if "Finished upgrading chain index" in sh("docker", "logs", "qprof-bloomaudit-rs", check=False) + subprocess.run(
            ["docker", "logs", "qprof-bloomaudit-rs"], capture_output=True, text=True).stderr:
        break
    time.sleep(1)
index_s = round(time.time() - t0, 1)
ec, logs = stop("qprof-bloomaudit-rs")
raw_rs = sh(os.path.join(W, "bin", "rawdump"), rdd)
open(os.path.join(W, "rs-dd.raw"), "w").write(raw_rs)
raw_go = open(os.path.join(W, "go-dd.raw")).read()
lr, lg = raw_rs.splitlines(), raw_go.splitlines()
diff = [l for l in set(lr) ^ set(lg)][:6]
check("rust-index-byte-identical-to-go", lr == lg and len(lg) > 3,
      {"head": head, "index_wait_s": index_s, "go_lines": len(lg), "rust_lines": len(lr), "first_differences": diff, "stop_exit": ec,
       "rust_index_log": [l[:160] for l in logs.splitlines() if "index" in l.lower()][:6]})

# 2. eth_getLogs battery
gdd = os.path.join(W, "go-dd")
cdd = os.path.join(W, "go-dd-copy")   # the Rust node on a copy of the Go-indexed datadir
shutil.rmtree(cdd, ignore_errors=True)
shutil.copytree(gdd, cdd, symlinks=True)
ports = {"go@go": random.randrange(44000, 51000), "rust@rust": random.randrange(44000, 51000), "rust@go": random.randrange(44000, 51000)}
node("qprof-bloomaudit-a", GO, gdd, ports["go@go"])
node("qprof-bloomaudit-b", RS, rdd, ports["rust@rust"])
node("qprof-bloomaudit-c", RS, cdd, ports["rust@go"])
latest = int(rpc(ports["go@go"], "eth_blockNumber")["result"], 16)
contracts = sorted({l["address"] for l in rpc(ports["go@go"], "eth_getLogs", {"fromBlock": "0x0", "toBlock": "latest"})["result"]})
beef = "0x" + "beef".rjust(64, "0")
word = lambda v: "0x" + format(v, "064x")
qs = [
    {"fromBlock": "0x0", "toBlock": "latest"},
    {"fromBlock": hex(SECTION - 300), "toBlock": hex(SECTION + 300)},
    {"fromBlock": hex(2 * SECTION - 300), "toBlock": hex(2 * SECTION + 300)},
    {"fromBlock": hex(2 * SECTION), "toBlock": "latest"},                      # the tail no section covers
    {"fromBlock": "0x1", "toBlock": hex(SECTION - 1)},
    {"fromBlock": hex(SECTION), "toBlock": hex(2 * SECTION - 1)},
    {"fromBlock": "0x0", "toBlock": "latest", "address": contracts[:1]},
    {"fromBlock": "0x0", "toBlock": "latest", "address": contracts},
    {"fromBlock": "0x0", "toBlock": "latest", "topics": [beef]},
    {"fromBlock": "0x0", "toBlock": "latest", "topics": [None, word(3)]},
    {"fromBlock": "0x0", "toBlock": "latest", "topics": [beef, [word(1), word(5)]]},
    {"fromBlock": "0x0", "toBlock": "latest", "address": contracts[-1:], "topics": [None, word(6)]},
    {"fromBlock": "0x0", "toBlock": "latest", "topics": [word(0xdead)]},           # matches nothing
    {"fromBlock": hex(latest), "toBlock": "0x1"},                                   # from > to
    {"fromBlock": "0x0", "toBlock": hex(latest + 1000)},                            # beyond the head
]
rows, nonempty = [], {"section0": 0, "section1": 0, "tail": 0}
for q in qs:
    ans = {}
    for k, p in ports.items():
        t = time.time()
        r = rpc(p, "eth_getLogs", q)
        ans[k] = (hashlib.sha256(json.dumps(r.get("result", r.get("error")), sort_keys=True).encode()).hexdigest()[:16],
                  len(r["result"]) if isinstance(r.get("result"), list) else r.get("error"), round(time.time() - t, 2))
        if k == "go@go" and isinstance(r.get("result"), list) and q.get("toBlock") == "latest" and "address" not in q and "topics" not in q and q["fromBlock"] == "0x0":
            for l in r["result"]:
                b = int(l["blockNumber"], 16)
                nonempty["section0" if b < SECTION else "section1" if b < 2 * SECTION else "tail"] += 1
    same = len({v[0] for v in ans.values()}) == 1 and len({str(v[1]) for v in ans.values()}) == 1
    rows.append({"q": q, "same": same, "answers": ans})
    print(("same " if same else "DIFF ") + json.dumps(q) + " " + json.dumps(ans), flush=True)
for n in ("a", "b", "c"):
    stop(f"qprof-bloomaudit-{n}")
check("getlogs-equal-go-rust-and-rust-on-go-index", all(r["same"] for r in rows) and all(nonempty.values()),
      {"queries": len(rows), "differ": [r["q"] for r in rows if not r["same"]], "logs_by_part_of_chain": nonempty, "latest": latest})
json.dump(res | {"rows": rows}, open(os.path.join(W, "bloomaudit.json"), "w"), indent=1)
sys.exit(0 if all(c["pass"] for c in res["checks"].values()) else 1)
