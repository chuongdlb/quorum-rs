"""Write paths of the API on a copy of D2, Go and Rust side by side: sendTransaction, signing,
filters, txpool, resend. Usage: smoke_write_paths.py <dir containing the Rust geth>. Prints a JSON line
{"compared": N, "diffs": [methods that differ]}; ids of filters and the wallet paths are normalised."""
import sys, json, os, shutil, subprocess, time, tempfile
WORK = tempfile.mkdtemp(prefix="geth-smoke-")
HERE = os.path.dirname(os.path.abspath(__file__))
COMPAT = os.path.normpath(os.path.join(HERE, "..", "..", "..", "acceptance", "compat"))
sys.path.insert(0, COMPAT)
import check
from lib import ARCHIVES, GO, GethProc, extract, keys, PASSWORD
spec = json.load(open(os.path.join(COMPAT, "specs", "D2-qbft-full-snap.json")))
k = keys()
frm = k["nodes"][1]["address"]; to = k["senders"][1]["address"]
def run(geth, tag):
    root = extract(os.path.join(ARCHIVES, "D2-qbft-full-snap.tar.gz"), os.path.join(WORK, "smoke-")+tag)
    n = GethProc(geth, spec, os.path.join(root, "data"), os.path.join(WORK, "smoke-")+tag+"-w", "static", name=tag)
    assert n.ready(120)
    res = []
    def q(m, p):
        r = check.call(n.http, m, p, "/")
        res.append([m, p, r]); return r.get("result") if isinstance(r, dict) else None
    try:
        q("web3_clientVersion", []) if False else None
        q("net_version", []); q("net_listening", []); q("net_peerCount", []); q("eth_chainId", []); q("eth_syncing", [])
        q("eth_gasPrice", []); q("eth_protocolVersion", []) if False else None
        q("eth_accounts", []); q("personal_listWallets", [])
        fid = q("eth_newPendingTransactionFilter", []); bid = q("eth_newBlockFilter", [])
        lid = q("eth_newFilter", [{"fromBlock": "0x0", "toBlock": "latest"}])
        q("eth_getFilterLogs", [lid]) 
        q("eth_estimateGas", [{"from": frm, "to": to, "value": "0x1"}])
        q("personal_unlockAccount", [frm, PASSWORD, 0])
        h = q("eth_sendTransaction", [{"from": frm, "to": to, "value": "0x5", "gas": "0x5208", "gasPrice": "0x0"}])
        q("txpool_status", []); q("txpool_content", []); q("txpool_inspect", [])
        q("eth_getTransactionByHash", [h]); q("eth_getTransactionCount", [frm, "pending"]); q("eth_pendingTransactions", [])
        q("eth_getFilterChanges", [fid]); q("eth_getFilterChanges", [bid]); q("eth_getFilterChanges", [fid])
        q("eth_uninstallFilter", [fid]); q("eth_uninstallFilter", [fid])
        q("eth_getFilterChanges", [fid])
        s = q("eth_signTransaction", [{"from": frm, "to": to, "value": "0x6", "gas": "0x5208", "gasPrice": "0x0", "nonce": "0x40"}])
        q("eth_sign", [frm, "0xdeadbeef"])
        q("personal_sign", ["0xdeadbeef", frm, PASSWORD])
        q("eth_fillTransaction", [{"from": frm, "to": to, "value": "0x7"}])
        q("eth_getBlockByNumber", ["pending", False]) 
        q("eth_getBalance", [frm, "pending"])
        q("eth_call", [{"to": to, "data": "0x"}, "pending"])
        q("eth_blockNumber", [])
        q("personal_lockAccount", [frm])
        q("eth_sendTransaction", [{"from": frm, "to": to, "value": "0x5", "gas": "0x5208", "gasPrice": "0x0", "nonce": "0x41"}])
        q("eth_resend", [{"from": frm, "to": to, "value": "0x5", "gas": "0x5208", "gasPrice": "0x0", "nonce": "0x40"}, "0x0", "0x5208"])
        q("eth_createAccessList", [{"from": frm, "to": to}, "latest"]) 
        q("debug_getBlockRlp", [3]); q("debug_chaindbProperty", ["leveldb.stats"]) if False else None
        q("eth_getRawTransactionByHash", [h])
        q("eth_getUncleCountByBlockNumber", ["0x2"]); q("eth_getUncleByBlockNumberAndIndex", ["0x2", "0x0"])
        q("eth_getHeaderByHash", ["0x" + "11"*32]); q("eth_getProof", [to, ["0x0"], "0x3"])
        blk = q("eth_getBlockByNumber", ["0x6", False])
        for th in (blk or {}).get("transactions", [])[:2]:
            q("debug_traceTransaction", [th])
            q("debug_traceTransaction", [th, {"disableStack": True, "disableStorage": True}])
            q("debug_traceTransaction", [th, {"disableMemory": False, "disableReturnData": True}])
        q("debug_traceTransaction", ["0x" + "22"*32]); q("debug_traceTransaction", [h])
        q("eth_getTransactionByBlockNumberAndIndex", ["0x5", "0x0"]); q("eth_getRawTransactionByBlockNumberAndIndex", ["0x5", "0x0"])
    finally:
        n.stop()
    return res
a = run(GO + "/geth", "go"); b = run(sys.argv[1] + "/geth", "rs")
bad = 0
import re
def norm(x):
    if x[0] == "eth_getBlockByNumber" and x[1][:1] == ["pending"] and isinstance(x[2].get("result"), dict):
        # the pending block is made of the wall clock time of the node's start (the two nodes
        # of the comparison are started seconds apart): its timestamp is the only difference
        r = {**x[2]["result"], "timestamp": "T"}
        # Istanbul extraData is rlp([vanity(32), validators, seal, ...]): `f8xx a0 <vanity>`. The vanity of the
        # pending block is the miner's extra (the version string) or zeros depending on whether the node's first
        # pending block was made before or after `SetExtra` at start-up: a race inside Go itself (seen as zeros on
        # the Go side in one run and the version string in the others), so only the rest of extraData is compared.
        ed = r.get("extraData") or ""
        if re.match(r"^0xf8[0-9a-f]{2}a0", ed) and len(ed) >= 8 + 64:
            r["extraData"] = ed[:8] + "V" * 64 + ed[72:]
        x = [x[0], x[1], {**x[2], "result": r}]
    t = json.dumps(x, sort_keys=True)
    t = re.sub(r"smoke-(go|rs)", "smoke-X", t)
    ids = {}
    t = re.sub(r"0x[0-9a-f]{20,32}\b", lambda m: "ID", t)
    return t
for x, y in zip(a, b):
    if norm(x) != norm(y):
        bad += 1
        print("DIFF", x[0], json.dumps(x[1])[:100], "go", json.dumps(x[2])[:3000], "rust", json.dumps(y[2])[:3000], file=sys.stderr)
shutil.rmtree(WORK, ignore_errors=True)
print(json.dumps({"compared": len(a), "diffs": sorted({x[0] for x, y in zip(a, b) if norm(x) != norm(y)})}))
