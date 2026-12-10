"""eth_sendTransactionAsync with a callbackUrl, Go and Rust side by side on copies of D2: with a
numeric id, with a string id, as a notification (no id), with an explicit "id":null, and a failing one. Usage: smoke_async.py <dir
containing the Rust geth>. Prints a JSON line {"bodies": {...}, "diffs": [...]}. The callback bodies
(including the transaction hash, which is deterministic) must be byte-identical."""
import sys, json, os, shutil, threading, http.server, http.client, tempfile, time
WORK = tempfile.mkdtemp(prefix="geth-async-")
HERE = os.path.dirname(os.path.abspath(__file__))
COMPAT = os.path.normpath(os.path.join(HERE, "..", "..", "..", "acceptance", "compat"))
sys.path.insert(0, COMPAT)
import check
from lib import ARCHIVES, GO, GethProc, extract, keys, PASSWORD
spec = json.load(open(os.path.join(COMPAT, "specs", "D2-qbft-full-snap.json")))
k = keys()
frm = k["nodes"][1]["address"]; to = k["senders"][1]["address"]


def run(geth, tag):
    got = []
    class H(http.server.BaseHTTPRequestHandler):
        def do_POST(self):
            got.append((self.headers.get("Content-Type"), self.rfile.read(int(self.headers["Content-Length"])).decode()))
            self.send_response(200); self.send_header("Content-Length", "0"); self.end_headers()
        def log_message(self, *a): pass
    srv = http.server.ThreadingHTTPServer(("127.0.0.1", 0), H)
    threading.Thread(target=srv.serve_forever, daemon=True).start()
    cb = "http://127.0.0.1:%d/cb" % srv.server_address[1]
    root = extract(os.path.join(ARCHIVES, "D2-qbft-full-snap.tar.gz"), os.path.join(WORK, "a-") + tag)
    n = GethProc(geth, spec, os.path.join(root, "data"), os.path.join(WORK, "a-") + tag + "-w", "static", name=tag)
    try:
        assert n.ready(120)
        check.call(n.http, "personal_unlockAccount", [frm, PASSWORD, 0], "/")
        def post(body):
            c = http.client.HTTPConnection("127.0.0.1", n.http, timeout=60)
            c.request("POST", "/", json.dumps(body), {"Content-Type": "application/json"})
            r = c.getresponse(); return r.status, r.read().decode()
        base = {"from": frm, "to": to, "value": "0x1", "gas": "0x5208", "gasPrice": "0x0"}
        resp = []
        for i, (rid, nonce) in enumerate([(7, 0), ("abc", 1), (None, 2), ("NULL", 3)]):
            req = {"jsonrpc": "2.0", "method": "eth_sendTransactionAsync", "params": [{**base, "callbackUrl": cb, "nonce": hex(int(check.call(n.http, "eth_getTransactionCount", [frm, "pending"], "/")["result"], 16) + 0)}]}
            if rid == "NULL": req["id"] = None  # explicit "id":null
            elif rid is not None: req["id"] = rid
            resp.append(post(req))
            deadline = time.time() + 20
            while len(got) < i + 1 and time.time() < deadline: time.sleep(0.05)
        # a failing one (unknown account)
        req = {"jsonrpc": "2.0", "id": 9, "method": "eth_sendTransactionAsync", "params": [{**base, "from": "0x" + "11" * 20, "callbackUrl": cb}]}
        resp.append(post(req))
        deadline = time.time() + 20
        while len(got) < 5 and time.time() < deadline: time.sleep(0.05)
    finally:
        n.stop(); srv.shutdown()
    return {"responses": resp, "callbacks": got}

a = run(GO + "/geth", "go"); b = run(sys.argv[1] + "/geth", "rs")
shutil.rmtree(WORK, ignore_errors=True)
diffs = [k2 for k2 in a if a[k2] != b[k2]]
for k2 in diffs: print("DIFF", k2, json.dumps(a[k2]), json.dumps(b[k2]), file=sys.stderr)
print(json.dumps({"callbacks": a["callbacks"], "n": [len(a["callbacks"]), len(b["callbacks"])], "diffs": diffs}))
