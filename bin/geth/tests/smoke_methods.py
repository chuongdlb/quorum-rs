"""Every RPC method of the public services of GoQuorum's `eth` package family (derived from the Go
sources: `func (x *PublicXxxAPI) Method`) must exist on the Rust node: no -32601. Usage:
smoke_methods.py <dir containing the Rust geth>; prints {"methods": N, "missing": [...]}.
The Go source is only read for the method names (not modified)."""
import sys, json, os, re, tempfile, shutil
HERE = os.path.dirname(os.path.abspath(__file__))
COMPAT = os.path.normpath(os.path.join(HERE, "..", "..", "..", "acceptance", "compat"))
sys.path.insert(0, COMPAT)
import check
from lib import ARCHIVES, PTM, GethProc, extract

GOSRC = "/Users/henry/source/quorum"
NS = {"PublicEthereumAPI": "eth", "PublicBlockChainAPI": "eth", "PublicTransactionPoolAPI": "eth", "PublicAccountAPI": "eth",
      "PublicFilterAPI": "eth", "PublicTxPoolAPI": "txpool", "PublicDebugAPI": "debug", "PrivateDebugAPI": "debug",
      "PrivateAccountAPI": "personal", "PublicNetAPI": "net", "PrivateMinerAPI": "miner", "PublicMinerAPI": "eth"}
# subscriptions (eth_subscribe kinds), not callable methods
SUBSCRIPTIONS = {"logs", "newHeads", "newPendingTransactions"}


def go_methods():
    out = set()
    for f in ("internal/ethapi/api.go", "eth/api.go", "eth/filters/api.go"):
        p = os.path.join(GOSRC, f)
        if not os.path.exists(p):
            continue
        for m in re.finditer(r"^func \(\w+ \*(\w+)\) ([A-Z]\w*)\(", open(p).read(), re.M):
            t, name = m.groups()
            if t in NS and not (t == "PublicFilterAPI" and name[0].lower() + name[1:] in SUBSCRIPTIONS):
                out.add((NS[t], name[0].lower() + name[1:]))
    return sorted(out)


def main():
    work = tempfile.mkdtemp(prefix="geth-methods-")
    spec = json.load(open(os.path.join(COMPAT, "specs", "D5-private-pe.json")))
    spec["api"] = "admin,eth,net,web3,txpool,debug,personal,miner,istanbul"
    root = extract(os.path.join(ARCHIVES, "D5-private-pe.tar.gz"), os.path.join(work, "d"))
    ptm = PTM(os.path.join(root, "ptm.json"), os.path.join(work, "ptm.log"), mps=False)
    n = GethProc(sys.argv[1] + "/geth", spec, os.path.join(root, "data"), os.path.join(work, "w"), "static", ptm=ptm, name="rs")
    missing, names = [], go_methods()
    try:
        assert n.ready(120)
        for ns, m in names:
            r = check.call(n.http, f"{ns}_{m}", [], "/")
            if r.get("code") == -32601:
                missing.append(f"{ns}_{m}")
    finally:
        n.stop(); ptm.stop(); shutil.rmtree(work, ignore_errors=True)
    print(json.dumps({"methods": len(names), "missing": missing}))


main()
