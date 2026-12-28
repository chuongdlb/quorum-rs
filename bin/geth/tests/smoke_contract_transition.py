"""A single Rust validator crosses a QBFT validator-contract transition and keeps sealing.

Genesis: acceptance genesis-qbft4contract (qbft, `transitions[0]`: block 20,
validatorselectionmode=contract, contract 0xc0da), changed so that one validator (node 0) is the
whole validator set at genesis and the contract at 0xc0da returns exactly that validator. From block
20 on, the engine must call the contract through the node's own `eth_call` (Go: the ethclient
that RegisterEthService attaches to the stack); a node without that call stops with
"BFT: invalid validator smart contract err=no contract caller" and never seals block 20.

Usage: smoke_contract_transition.py <dir containing the Rust geth> [--blocks N]
Prints {"head": N, "validators": [...], "sealed_after_transition": K, "log_errors": [...]}; exit 1
when the node does not reach block N (default 30) within 150 s.
"""
import json, os, shutil, socket, subprocess, sys, tempfile, time, urllib.request

HERE = os.path.dirname(os.path.abspath(__file__))
sys.path.insert(0, os.path.normpath(os.path.join(HERE, "..", "..", "..", "acceptance", "bench", "lib")))
from common import free_port  # noqa: E402

from common import input_dir as _input_dir  # noqa: E402
INPUTS = _input_dir("interop-inputs", "INTEROP_INPUTS")
NODE0 = "0xcBAd4513dD85131C804fC2B0d494b29aA0073Ac4"


def rpc(port, method, params=()):
    req = urllib.request.Request(f"http://127.0.0.1:{port}", json.dumps({"jsonrpc": "2.0", "id": 1, "method": method, "params": list(params)}).encode(),
                                 {"Content-Type": "application/json"})
    return json.load(urllib.request.urlopen(req, timeout=10))



def main():
    geth = os.path.join(sys.argv[1], "geth")
    want = int(sys.argv[sys.argv.index("--blocks") + 1]) if "--blocks" in sys.argv else 30
    work = tempfile.mkdtemp(prefix="geth-contract-")
    g = json.load(open(os.path.join(INPUTS, "genesis-qbft4contract.json")))
    addr = NODE0[2:].lower()
    # extraData: rlp([vanity(32), [node0], vote [], round 0, seals []])
    payload = bytes([0xa0]) + bytes(32) + bytes([0xd5, 0x94]) + bytes.fromhex(addr) + bytes([0xc0, 0x80, 0xc0])
    g["extraData"] = "0x" + (bytes([0xf8, len(payload)]) + payload).hex()
    # the contract returns abi.encode(address[]{node0}): offset 0x20, length 1, node0
    data = (32).to_bytes(32, "big") + (1).to_bytes(32, "big") + bytes(12) + bytes.fromhex(addr)
    code = bytes.fromhex("60" + "%02x" % len(data) + "600c60003960" + "%02x" % len(data) + "6000f3")
    assert len(code) == 12, len(code)
    g["alloc"]["0x000000000000000000000000000000000000c0da"]["code"] = "0x" + (code + data).hex()
    gpath = os.path.join(work, "genesis.json")
    json.dump(g, open(gpath, "w"))
    dd = os.path.join(work, "data")
    env = dict(os.environ, PRIVATE_CONFIG="ignore", HOME=os.path.join(work, "home"))
    os.makedirs(env["HOME"])
    subprocess.run([geth, "--datadir", dd, "init", gpath], check=True, env=env, stdout=subprocess.DEVNULL, stderr=subprocess.DEVNULL)
    os.makedirs(os.path.join(dd, "geth"), exist_ok=True)
    shutil.copy(os.path.join(INPUTS, "nodekey-0"), os.path.join(dd, "geth", "nodekey"))
    port, p2p = free_port(), free_port()
    log = open(os.path.join(work, "node.log"), "w")
    p = subprocess.Popen([geth, "--datadir", dd, "--nodiscover", "--nat", "none", "--ipcdisable", "--nousb", "--networkid", "2026", "--port", str(p2p),
                          "--http", "--http.addr", "127.0.0.1", "--http.port", str(port), "--http.api", "eth,net,web3,istanbul", "--nodekey", os.path.join(dd, "geth", "nodekey"),
                          "--mine", "--miner.threads", "1", "--miner.etherbase", NODE0, "--verbosity", "3"], env=env, stdout=log, stderr=subprocess.STDOUT)
    head, ok = 0, False
    try:
        t0 = time.time()
        while time.time() - t0 < 150:
            time.sleep(1)
            if p.poll() is not None:
                break
            try:
                head = int(rpc(port, "eth_blockNumber")["result"], 16)
            except Exception:
                continue
            if head >= want:
                ok = True
                break
        out = {"head": head}
        if ok:
            out["validators"] = rpc(port, "istanbul_getValidators", ["latest"]).get("result")
            miners = [rpc(port, "eth_getBlockByNumber", [hex(n), False])["result"]["miner"] for n in range(21, head + 1)]
            out["sealed_after_transition"] = len(miners)
            out["miners"] = sorted(set(m.lower() for m in miners))
    finally:
        p.terminate()
        try:
            p.wait(20)
        except Exception:
            p.kill()
        log.close()
    text = open(os.path.join(work, "node.log")).read()
    out["log_errors"] = [l[:200] for l in text.splitlines() if "no contract caller" in l or "invalid validator smart contract" in l][:3]
    shutil.rmtree(work, ignore_errors=True)
    print(json.dumps(out))
    sys.exit(0 if ok else 1)


main()
