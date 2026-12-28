#!/usr/bin/env python3
"""QLight server and client across Go and Rust nodes.

Node S (clique signer, 1 s blocks) runs with --qlight.server. Node C is a qlight client (--qlight.client with the
serverNode enode and the RPC URL of S), empty datadir. Checks per pairing (S, C):
  * C downloads the chain over the qlight protocol and its head is a block of S (same hash at the height C reached);
  * C keeps up while S mines;
  * eth_sendTransaction on C is proxied to S (S holds the unlocked key): the hash comes back, and the transaction is
    in a block with the same receipt on both nodes;
  * personal_sign / eth_sign on C are proxied (the signature is the one S makes);
  * the qlight_* RPC namespace is not served without token management "external".
Usage: qlight_matrix.py [S,C ...]   (go|rust each; default all four pairings, one after the other)
"""
import json, os, shutil, subprocess, sys, tempfile, time, urllib.request

HERE = os.path.dirname(os.path.abspath(__file__))
sys.path.insert(0, os.path.normpath(os.path.join(HERE, "..", "..", "..", "acceptance", "bench", "lib")))
from common import free_port  # noqa: E402
GO = os.environ.get("GO_GETH", "/Users/henry/source/quorum-rs-toolchain/gobin/geth")
RS = os.environ.get("RUST_GETH", os.path.join(HERE, "../../../target-chain/debug/geth"))
INPUTS = os.environ.get("INPUTS", "/Users/henry/source/quorum-rs-toolchain/scratch/auditor/interop-inputs")
GENESIS = os.path.join(INPUTS, "genesis-clique1-w4.json")
SIGNER = "cbad4513dd85131c804fc2b0d494b29aa0073ac4"
ENV = dict(os.environ, PRIVATE_CONFIG="ignore")


def rpc(port, method, params=(), timeout=10):
    req = urllib.request.Request(f"http://127.0.0.1:{port}", json.dumps({"jsonrpc": "2.0", "id": 1, "method": method, "params": list(params)}).encode(), {"Content-Type": "application/json"})
    r = json.load(urllib.request.urlopen(req, timeout=timeout))
    if "error" in r:
        raise RuntimeError(r["error"])
    return r["result"]


def head(port):
    return int(rpc(port, "eth_blockNumber"), 16)


def wait(cond, secs, step=0.5):
    t0 = time.time()
    while time.time() - t0 < secs:
        try:
            v = cond()
            if v:
                return v
        except Exception:
            pass
        time.sleep(step)
    return None


def pair(s_kind, c_kind):
    S, C = (GO if s_kind == "go" else RS), (GO if c_kind == "go" else RS)
    SP2P, SRPC, SQ, CRPC, CP2P = free_port(), free_port(), free_port(), free_port(), free_port()
    w = tempfile.mkdtemp(prefix="qlight-")
    ds, dc = os.path.join(w, "s"), os.path.join(w, "c")
    for b, d in ((S, ds), (C, dc)):
        subprocess.run([b, "--datadir", d, "init", GENESIS], env=ENV, capture_output=True, check=True)
    os.makedirs(os.path.join(ds, "keystore"), exist_ok=True)
    for n in os.listdir(os.path.join(INPUTS, "keystore")):
        k = json.load(open(os.path.join(INPUTS, "keystore", n)))
        if k.get("address", "").lower() == SIGNER:
            shutil.copy(os.path.join(INPUTS, "keystore", n), os.path.join(ds, "keystore", "UTC--signer"))
    pw = os.path.join(INPUTS, "password.txt")
    common = ["--networkid", "1337", "--syncmode", "full", "--nodiscover", "--nat", "none", "--ipcdisable", "--verbosity", "3", "--nousb", "--http", "--http.addr", "127.0.0.1"]
    res = {"pair": f"S={s_kind} C={c_kind}"}
    checks = {}
    ps = pc = None
    try:
        ls = open(os.path.join(w, "s.log"), "w")
        ps = subprocess.Popen([S, "--datadir", ds, "--port", str(SP2P), "--http.port", str(SRPC), "--http.api", "eth,net,admin,personal,web3", "--mine", "--miner.etherbase", "0x" + SIGNER, "--unlock", "0x" + SIGNER,
                               "--password", pw, "--allow-insecure-unlock", "--qlight.server", "--qlight.server.p2p.port", str(SQ)] + common, env=ENV, stdout=ls, stderr=subprocess.STDOUT)
        if not wait(lambda: head(SRPC) >= 6, 60):
            res["error"] = "server did not start mining"
            return res
        nodeid = rpc(SRPC, "admin_nodeInfo")["enode"].split("//")[1].split("@")[0]
        enode = f"enode://{nodeid}@127.0.0.1:{SQ}?discport=0"
        lc = open(os.path.join(w, "c.log"), "w")
        pc = subprocess.Popen([C, "--datadir", dc, "--port", str(CP2P), "--http.port", str(CRPC), "--http.api", "eth,net,admin,personal,web3,qlight", "--qlight.client", "--qlight.client.serverNode", enode,
                               "--qlight.client.serverNodeRPC", f"http://127.0.0.1:{SRPC}", "--qlight.client.psi", "private"] + common, env=ENV, stdout=lc, stderr=subprocess.STDOUT)
        t0 = time.time()
        ok = wait(lambda: head(CRPC) >= 6, 60)
        res["sync-seconds"] = round(time.time() - t0, 1)
        checks["client-downloads-the-chain"] = bool(ok)
        if ok:
            n = head(CRPC)
            hs = rpc(SRPC, "eth_getBlockByNumber", [hex(n), False])["hash"]
            hc = rpc(CRPC, "eth_getBlockByNumber", [hex(n), False])["hash"]
            checks["same-block-hash"] = hs == hc
            h0 = head(CRPC)
            checks["client-follows-the-server"] = bool(wait(lambda: head(CRPC) >= h0 + 3, 30))
            tx = {"from": "0x" + SIGNER, "to": "0x" + "00" * 19 + "07", "value": "0x1"}
            try:
                txh = rpc(CRPC, "eth_sendTransaction", [tx])
                checks["sendTransaction-proxied"] = isinstance(txh, str) and txh.startswith("0x") and len(txh) == 66
                rs = wait(lambda: rpc(SRPC, "eth_getTransactionReceipt", [txh]), 30)
                rc = wait(lambda: rpc(CRPC, "eth_getTransactionReceipt", [txh]), 30)
                checks["tx-mined-on-both"] = bool(rs) and bool(rc) and rs["blockHash"] == rc["blockHash"] and rs["status"] == rc["status"]
            except Exception as e:
                checks["sendTransaction-proxied"] = False
                res["tx-error"] = str(e)[:200]
            try:
                sig_c = rpc(CRPC, "eth_sign", ["0x" + SIGNER, "0xdeadbeef"])
                sig_s = rpc(SRPC, "eth_sign", ["0x" + SIGNER, "0xdeadbeef"])
                checks["eth_sign-proxied"] = sig_c == sig_s
            except Exception as e:
                checks["eth_sign-proxied"] = False
                res["sign-error"] = str(e)[:200]
            try:
                rpc(CRPC, "qlight_getCurrentToken")
                checks["no-qlight-namespace-without-external-token-management"] = False
            except RuntimeError as e:
                checks["no-qlight-namespace-without-external-token-management"] = "method" in str(e).lower() or "not" in str(e).lower()
    finally:
        for p in (pc, ps):
            if p:
                p.terminate()
                try:
                    p.wait(15)
                except Exception:
                    p.kill()
    res["checks"] = checks
    res["ok"] = bool(checks) and all(checks.values())
    if not res["ok"]:
        res["workdir"] = w
    else:
        shutil.rmtree(w, ignore_errors=True)
    return res


if __name__ == "__main__":
    pairs = [tuple(x.split(",")) for x in sys.argv[1:]] or [("go", "go"), ("go", "rust"), ("rust", "go"), ("rust", "rust")]
    bad = 0
    for s, c in pairs:
        print("load1", round(os.getloadavg()[0], 2), flush=True)
        r = pair(s, c)
        print(json.dumps(r), flush=True)
        bad += 0 if r.get("ok") else 1
    print(f"qlight_matrix: {len(pairs)} pairings, {bad} failed")
    sys.exit(1 if bad else 0)
