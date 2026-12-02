"""The `eth` service's debug API (eth/api.go: dumpBlock, privateStateRoot, defaultStateRoot, accountRange,
dumpAddress, preimage), Go and Rust side by side on copies of D5 (private, PSI-less) and D6 (MPS, PSIs via
the RPC URL). Usage: smoke_debug.py <dir containing the Rust geth>. Prints a JSON line
{"answers": N, "errors_go": M, "diffs": [...]}; every answer must be equal."""
import sys, json, os, shutil, tempfile
WORK = tempfile.mkdtemp(prefix="geth-debug-")
HERE = os.path.dirname(os.path.abspath(__file__))
COMPAT = os.path.normpath(os.path.join(HERE, "..", "..", "..", "acceptance", "compat"))
sys.path.insert(0, COMPAT)
import check
from lib import ARCHIVES, GO, PTM, GethProc, extract, keys

K = keys()


def requests(did, head):
    r = []
    for blk in ("latest", hex(head), hex(max(head - 5, 1)), "0x0", hex(head + 100)):
        r += [("debug_privateStateRoot", [blk]), ("debug_defaultStateRoot", [blk]), ("debug_dumpBlock", [blk]),
              ("debug_dumpBlock", [blk, "private"]), ("debug_accountRange", [blk, None, 5, False, False, True]),
              ("debug_accountRange", [blk, "AAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAA=", 3, True, True, True])]
    addrs = [K["nodes"][0]["address"], K["senders"][0]["address"], "0x" + "11" * 20]
    for a in addrs:
        r += [("debug_dumpAddress", [a, "latest"]), ("debug_dumpAddress", [a, hex(head)])]
    r += [("debug_preimage", ["0x" + "00" * 32]), ("debug_accountRange", ["pending", None, 2, True, True, True]),
          ("debug_privateStateRoot", ["pending"]), ("debug_accountRange", [{"blockHash": "0x" + "ab" * 32}, None, 2, True, True, True]),
          ("debug_accountRange", [{}, None, 2, True, True, True])]
    return r


def run(did, geth, tag):
    spec = json.load(open(os.path.join(COMPAT, "specs", did + ".json")))
    root = extract(os.path.join(ARCHIVES, did + ".tar.gz"), os.path.join(WORK, did + "-" + tag))
    ptm = PTM(os.path.join(root, "ptm.json"), os.path.join(WORK, did + "-" + tag + "-ptm.log"), mps=spec.get("mps", False)) if spec.get("ptm") else None
    n = GethProc(geth, spec, os.path.join(root, "data"), os.path.join(WORK, did + "-" + tag + "-w"), "static", ptm=ptm, name=tag)
    out = []
    try:
        assert n.ready(120), "node not ready"
        head = int(check.call(n.http, "eth_blockNumber", [], "/")["result"], 16)
        paths = ["/"] if not spec.get("mps") else ["/?PSI=PS1", "/?PSI=PS2", "/"]
        for path in paths:
            for m, p in requests(did, head):
                out.append(((path, m, p), check.call(n.http, m, p, path)))
    finally:
        n.stop()
        if ptm:
            ptm.stop()
    return out


diffs, n_ans, n_err = [], 0, 0
for did in ("D5-private-pe", "D6-mps"):
    a = run(did, GO + "/geth", "go"); b = run(did, sys.argv[1] + "/geth", "rs")
    for (rq, x), (_, y) in zip(a, b):
        n_ans += 1
        n_err += ("error" in x) or ("code" in x)
        if x != y:
            diffs.append({"d": did, "req": [rq[0], rq[1], json.dumps(rq[2])[:100]], "go": json.dumps(x)[:300], "rust": json.dumps(y)[:300]})
shutil.rmtree(WORK, ignore_errors=True)
for d in diffs[:10]:
    print("DIFF", json.dumps(d), file=sys.stderr)
print(json.dumps({"answers": n_ans, "errors_go": n_err, "diffs": len(diffs)}))
