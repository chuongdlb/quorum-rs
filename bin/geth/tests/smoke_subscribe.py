"""eth_subscribe (newHeads, logs, newPendingTransactions) of a mining node, Go and Rust side by side
on copies of D1 (clique). Usage: smoke_subscribe.py <dir containing the Rust geth>.
Prints a JSON line {"compared": N, "tiers": {...}, "diffs": [...]}. The comparison is of the envelope, the
key sets, the shape of every value, the pending transaction hashes, every field of the first newHeads
header that carries a transaction (except hash, parentHash, timestamp and extraData, which depend on
the time of sealing) and every field of the first log object (except blockHash). If both nodes put the
transactions into different blocks, the block-composition fields are left out and `tiers` says so."""
import sys, json, os, shutil, socket, base64, struct, time, tempfile, re, hashlib
WORK = tempfile.mkdtemp(prefix="geth-sub-")
HERE = os.path.dirname(os.path.abspath(__file__))
COMPAT = os.path.normpath(os.path.join(HERE, "..", "..", "..", "acceptance", "compat"))
sys.path.insert(0, COMPAT)
import check
from lib import ARCHIVES, GO, GethProc, extract, keys, free_port, PASSWORD

spec = json.load(open(os.path.join(COMPAT, "specs", "D1-clique-freezer.json")))
k = keys()
frm = k["nodes"][0]["address"]; to = k["senders"][0]["address"]


class WS:
    def __init__(self, port):
        self.s = socket.create_connection(("127.0.0.1", port), timeout=30)
        key = base64.b64encode(os.urandom(16)).decode()
        self.s.sendall((f"GET / HTTP/1.1\r\nHost: 127.0.0.1:{port}\r\nUpgrade: websocket\r\nConnection: Upgrade\r\n"
                        f"Sec-WebSocket-Key: {key}\r\nSec-WebSocket-Version: 13\r\n\r\n").encode())
        buf = b""
        while b"\r\n\r\n" not in buf:
            buf += self.s.recv(1)
        assert b" 101 " in buf.split(b"\r\n")[0], buf
        self.buf = b""

    def send(self, obj):
        data = json.dumps(obj).encode()
        mask = os.urandom(4)
        n = len(data)
        hdr = bytes([0x81])
        if n < 126: hdr += bytes([0x80 | n])
        elif n < 65536: hdr += bytes([0x80 | 126]) + struct.pack(">H", n)
        else: hdr += bytes([0x80 | 127]) + struct.pack(">Q", n)
        self.s.sendall(hdr + mask + bytes(b ^ mask[i % 4] for i, b in enumerate(data)))

    def _read(self, n):
        while len(self.buf) < n:
            c = self.s.recv(65536)
            if not c: raise EOFError
            self.buf += c
        r, self.buf = self.buf[:n], self.buf[n:]
        return r

    def recv(self, timeout):
        self.s.settimeout(timeout)
        msg = b""
        while True:
            b0, b1 = self._read(2)
            fin, op, n = b0 & 128, b0 & 15, b1 & 127
            if n == 126: n = struct.unpack(">H", self._read(2))[0]
            elif n == 127: n = struct.unpack(">Q", self._read(8))[0]
            payload = self._read(n)
            if op == 9:  # ping
                self.s.sendall(bytes([0x8A, 0x80]) + b"\0\0\0\0")
                continue
            if op == 8:
                raise EOFError
            if op in (0, 1):  # text or continuation (Go fragments long messages)
                msg += payload
                if fin:
                    return json.loads(msg)


def shape(v):
    if isinstance(v, dict): return {a: shape(b) for a, b in sorted(v.items())}
    if isinstance(v, list): return [shape(x) for x in v]
    if isinstance(v, str) and v.startswith("0x"): return "hex%d" % (len(v) if len(v) > 12 else 0) if len(v) > 12 else "hex"
    return type(v).__name__


STABLE = ("miner", "difficulty", "gasLimit", "nonce", "mixHash", "sha3Uncles", "logsBloom", "address", "topics", "data", "removed")


def run(geth, tag):
    root = extract(os.path.join(ARCHIVES, "D1-clique-freezer.tar.gz"), os.path.join(WORK, "sub-") + tag)
    wsport = free_port()
    extra = ["--ws", "--ws.addr", "127.0.0.1", "--ws.port", str(wsport), "--ws.api", "eth", "--ws.origins", "*"]
    n = GethProc(geth, spec, os.path.join(root, "data"), os.path.join(WORK, "sub-") + tag + "-w", "mine", extra=extra, name=tag)
    out = {"envelope": [], "newHeads": [], "logs": [], "pending": [], "ack": []}
    try:
        assert n.ready(180)
        ws = WS(wsport)
        for i, params in enumerate((["newHeads"], ["logs", {}], ["newPendingTransactions"])):
            ws.send({"jsonrpc": "2.0", "id": i + 1, "method": "eth_subscribe", "params": params})
            r = ws.recv(30)
            out["ack"].append({"id": r["id"], "jsonrpc": r["jsonrpc"], "hexid": bool(re.fullmatch(r"0x[0-9a-f]{30,32}", r["result"]))})
        # transactions: a value transfer and a contract creation that emits a log (LOG0)
        for p in ({"from": frm, "to": to, "value": "0x1", "gas": "0x5208", "gasPrice": "0x0"},
                  {"from": frm, "data": "0x60006000a0", "gas": "0x30000", "gasPrice": "0x0"}):
            r = check.call(n.http, "personal_sendTransaction", [p, PASSWORD], "/")
            assert "result" in r, r
        deadline = time.time() + 120
        # The logs event can overtake the newHeads event of the same block: wait for the
        # tx-bearing header itself before ending the window (the comparison expects it).
        def has_tx_head():
            return any(h.get("gasUsed") not in (None, "0x0") for h in out["newHeads"])
        while time.time() < deadline and not (out["logs"] and len(out["newHeads"]) >= 2 and len(out["pending"]) >= 2 and has_tx_head()):
            try:
                m = ws.recv(10)
            except Exception:
                continue
            res = m["params"]["result"]
            out["envelope"].append(shape({k2: v for k2, v in m.items() if k2 != "params"}) | {"params": sorted(m["params"])})
            if isinstance(res, dict) and "parentHash" in res: out["newHeads"].append(res)
            elif isinstance(res, dict): out["logs"].append(res)
            else: out["pending"].append(res)
    finally:
        n.stop()
    return out


a = run(GO + "/geth", "go"); b = run(sys.argv[1] + "/geth", "rs")
shutil.rmtree(WORK, ignore_errors=True)
diffs = []
def cmp(name, x, y):
    if x != y:
        diffs.append(name); print("DIFF", name, json.dumps(x)[:600], json.dumps(y)[:600], file=sys.stderr)
cmp("ack", a["ack"], b["ack"])
cmp("envelope", sorted({json.dumps(e, sort_keys=True) for e in a["envelope"]}), sorted({json.dumps(e, sort_keys=True) for e in b["envelope"]}))
TIME_DEPENDENT = {"hash", "parentHash", "timestamp", "extraData"}   # the header is sealed at a different time
COMPOSITION = {"number", "stateRoot", "transactionsRoot", "receiptsRoot", "gasUsed", "size", "logsBloom"}
tiers = {}
for key in ("newHeads", "logs", "pending"):
    cmp(key + ".count>0", bool(a[key]), bool(b[key]))
    if not (a[key] and b[key]):
        continue
    cmp(key + ".shape", shape(a[key][0]), shape(b[key][0]))
    if key == "pending":
        # the signed transactions are the same bytes: the same hashes
        cmp("pending.hashes", sorted(set(a[key])), sorted(set(b[key])))
    elif key == "newHeads":
        # the head that carries the first transaction, and its parent-independent fields; when both
        # nodes put the same transactions into the block with the same number, every other field too
        ha = next((h for h in a[key] if h["gasUsed"] != "0x0"), None)
        hb = next((h for h in b[key] if h["gasUsed"] != "0x0"), None)
        cmp("newHeads.with-txs", ha is not None, hb is not None)
        if ha and hb:
            same_block = all(ha[f] == hb[f] for f in ("number", "gasUsed", "transactionsRoot"))
            tiers[key] = "full" if same_block else "composition-independent"
            skip = TIME_DEPENDENT | (set() if same_block else COMPOSITION)
            cmp("newHeads.fields", {f: v for f, v in sorted(ha.items()) if f not in skip}, {f: v for f, v in sorted(hb.items()) if f not in skip})
            cmp("newHeads.keys", sorted(ha), sorted(hb))
    else:
        la, lb = a[key][0], b[key][0]
        same_block = la["blockNumber"] == lb["blockNumber"] and la["transactionIndex"] == lb["transactionIndex"]
        tiers[key] = "full" if same_block else "composition-independent"
        skip = {"blockHash"} | (set() if same_block else {"blockNumber", "transactionIndex", "logIndex"})
        cmp("logs.fields", {f: v for f, v in sorted(la.items()) if f not in skip}, {f: v for f, v in sorted(lb.items()) if f not in skip})
print(json.dumps({"compared": sum(len(a[k2]) for k2 in a), "got": {k2: [len(a[k2]), len(b[k2])] for k2 in a}, "tiers": tiers, "diffs": diffs}))
