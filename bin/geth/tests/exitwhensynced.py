#!/usr/bin/env python3
"""--exitwhensynced end to end: node A (clique signer, 1 s blocks) mines; node B starts empty with A as its
static peer and --exitwhensynced, downloads the chain and must leave with exit code 0 after logging
"Synchronisation completed" (the downloader finished with a head younger than 10 minutes). Each pairing
(A, B) of the Go and the Rust binary runs once, one after the other.

  GO_GETH=... RUST_GETH=... INPUTS=.../interop-inputs python3 exitwhensynced.py [A=go|rust,B=go|rust ...]
"""
import json, os, shutil, subprocess, sys, tempfile, time, urllib.request
sys.path.insert(0, os.path.normpath(os.path.join(os.path.dirname(os.path.abspath(__file__)), "..", "..", "..", "acceptance", "bench", "lib")))
from common import free_port

HERE = os.path.dirname(os.path.abspath(__file__))
GO = os.environ.get("GO_GETH", "/Users/henry/source/quorum-rs-toolchain/gobin/geth")
RS = os.environ.get("RUST_GETH", os.path.join(HERE, "../../../target-chain/debug/geth"))
INPUTS = os.environ.get("INPUTS", "/Users/henry/source/quorum-rs-toolchain/scratch/auditor/interop-inputs")
GENESIS = os.path.join(INPUTS, "genesis-clique1-w4.json")
SIGNER = "cbad4513dd85131c804fc2b0d494b29aa0073ac4"
ENV = dict(os.environ, PRIVATE_CONFIG="ignore")


def rpc(port, method, params=()):
    req = urllib.request.Request(f"http://127.0.0.1:{port}", json.dumps({"jsonrpc": "2.0", "id": 1, "method": method, "params": list(params)}).encode(), {"Content-Type": "application/json"})
    return json.load(urllib.request.urlopen(req, timeout=5))["result"]


def prepare(binp, d):
    subprocess.run([binp, "--datadir", d, "init", GENESIS], env=ENV, capture_output=True, check=True)


def pair(a_kind, b_kind):
    A, B = (GO if a_kind == "go" else RS), (GO if b_kind == "go" else RS)
    w = tempfile.mkdtemp(prefix="exitws-")
    da, db = os.path.join(w, "a"), os.path.join(w, "b")
    prepare(A, da); prepare(B, db)
    os.makedirs(os.path.join(da, "keystore"), exist_ok=True)
    for n in os.listdir(os.path.join(INPUTS, "keystore")):
        k = json.load(open(os.path.join(INPUTS, "keystore", n)))
        if k.get("address", "").lower() == SIGNER:
            shutil.copy(os.path.join(INPUTS, "keystore", n), os.path.join(da, "keystore", "UTC--signer"))
    pw = os.path.join(INPUTS, "password.txt")
    common = ["--networkid", "1337", "--syncmode", "full", "--nodiscover", "--nat", "none", "--ipcdisable", "--verbosity", "3", "--nousb"]
    la = open(os.path.join(w, "a.log"), "w")
    port_a, http_a, port_b = free_port(), free_port(), free_port()
    pa = subprocess.Popen([A, "--datadir", da, "--port", str(port_a), "--http", "--http.port", str(http_a), "--http.api", "admin,eth", "--mine", "--miner.etherbase", "0x" + SIGNER, "--unlock", "0x" + SIGNER,
                           "--password", pw, "--allow-insecure-unlock"] + common, env=ENV, stdout=la, stderr=subprocess.STDOUT)
    res = {"pair": f"A={a_kind} B={b_kind}"}
    try:
        t0 = time.time()
        while time.time() - t0 < 60:
            try:
                if int(rpc(http_a, "eth_blockNumber"), 16) >= 8:
                    break
            except Exception:
                pass
            time.sleep(0.5)
        enode = rpc(http_a, "admin_nodeInfo")["enode"].replace("[::]", "127.0.0.1").split("?")[0].replace(f":{port_a}", f":{port_a}")
        res["a-head"] = int(rpc(http_a, "eth_blockNumber"), 16)
        json.dump([enode], open(os.path.join(db, "static-nodes.json"), "w"))
        lb = open(os.path.join(w, "b.log"), "w")
        t1 = time.time()
        pb = subprocess.Popen([B, "--datadir", db, "--port", str(port_b), "--exitwhensynced"] + common, env=ENV, stdout=lb, stderr=subprocess.STDOUT)
        try:
            rc = pb.wait(90)
        except subprocess.TimeoutExpired:
            pb.kill(); rc = "timeout"
        res["b-rc"] = rc
        res["b-seconds"] = round(time.time() - t1, 1)
        res["b-logged"] = any("Synchronisation completed" in l for l in open(os.path.join(w, "b.log")))
    finally:
        pa.terminate()
        try: pa.wait(10)
        except Exception: pa.kill()
    res["ok"] = res.get("b-rc") == 0 and res.get("b-logged", False)
    shutil.rmtree(w, ignore_errors=True)
    return res


if __name__ == "__main__":
    pairs = [tuple(x.split(",")) for x in sys.argv[1:]] or [("go", "go"), ("go", "rust"), ("rust", "rust"), ("rust", "go")]
    bad = 0
    for a, b in pairs:
        print("load1", os.getloadavg()[0], flush=True)
        r = pair(a.replace("A=", ""), b.replace("B=", ""))
        print(json.dumps(r), flush=True)
        bad += 0 if r["ok"] else 1
    print(f"exitwhensynced: {len(pairs)} pairings, {bad} failed")
    sys.exit(1 if bad else 0)
