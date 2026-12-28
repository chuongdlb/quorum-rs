#!/usr/bin/env python3
"""The RPC HTTP server timeouts (`[Node.HTTPTimeouts]`, Go net/http ReadTimeout / WriteTimeout / IdleTimeout)
seen by a raw socket, Go binary and Rust binary side by side. Each scenario records when and how the server
ends the connection and what it sent back. Needs a free port 18560.
  S1 slow call: eth_call that spins until --vm.calltimeout (6 s) with WriteTimeout 4 s
  S2 request headers that never end (ReadTimeout 2 s)
  S3 headers complete, body stalls (ReadTimeout 2 s)
  S4 keep-alive connection that goes idle after a fast call (IdleTimeout 3 s)
  S5 websocket: an upgraded connection is not subject to the timeouts, a call that takes longer than WriteTimeout still answers
Usage: http_timeout_matrix.py   env GO_GETH, RUST_GETH, GEN (genesis)
"""
import json, os, shutil, socket, subprocess, sys, tempfile, time, base64, struct
sys.path.insert(0, os.path.normpath(os.path.join(os.path.dirname(os.path.abspath(__file__)), "..", "..", "..", "acceptance", "bench", "lib")))
from common import free_port

HERE = os.path.dirname(os.path.abspath(__file__))
GO = os.environ.get("GO_GETH", "/Users/henry/source/quorum-rs-toolchain/gobin/geth")
RS = os.environ.get("RUST_GETH", os.path.join(HERE, "../../../target-chain/debug/geth"))
GEN = os.environ.get("GEN", "/Users/henry/source/quorum-rs-toolchain/scratch/auditor/interop-inputs/genesis-clique1-w4.json")
PORT = free_port()
WS_PORT = free_port()
ENV = dict(os.environ, PRIVATE_CONFIG="ignore")
CFG = "[Node.HTTPTimeouts]\nReadTimeout = 2000000000\nWriteTimeout = 4000000000\nIdleTimeout = 3000000000\n"
SPIN = {"jsonrpc": "2.0", "id": 1, "method": "eth_call", "params": [{"to": "0x00000000000000000000000000000000000000aa"}, "latest"]}
FAST = {"jsonrpc": "2.0", "id": 2, "method": "net_version", "params": []}


def post(body, extra=""):
    b = json.dumps(body).encode()
    return (f"POST / HTTP/1.1\r\nHost: localhost\r\nContent-Type: application/json\r\nContent-Length: {len(b)}\r\n{extra}\r\n").encode() + b


def read_until_close(s, limit):
    """(seconds until the peer closed or `limit`, bytes received, how it ended)"""
    t0 = time.time()
    data = b""
    s.settimeout(0.2)
    while time.time() - t0 < limit:
        try:
            d = s.recv(65536)
        except socket.timeout:
            continue
        except OSError as e:
            return time.time() - t0, data, f"error:{e.errno}"
        if not d:
            return time.time() - t0, data, "closed"
        data += d
    return time.time() - t0, data, "open"


def status(data):
    return data.split(b"\r\n", 1)[0].decode(errors="replace") if data else "(nothing)"


def start(binary, d, cfg):
    cf = os.path.join(d, "c.toml")
    open(cf, "w").write(cfg)
    g = json.load(open(GEN))
    g.setdefault("alloc", {})["00000000000000000000000000000000000000aa"] = {"balance": "0x0", "code": "0x5b600056"}
    gf = os.path.join(d, "genesis.json")
    json.dump(g, open(gf, "w"))
    subprocess.run([binary, "--datadir", d, "init", gf], capture_output=True, env=ENV, stdin=subprocess.DEVNULL)
    p = subprocess.Popen([binary, "--config", cf, "--datadir", d, "--http", "--http.addr", "127.0.0.1", "--http.port", str(PORT), "--http.api", "eth,net,web3", "--ws", "--ws.addr", "127.0.0.1", "--ws.port", str(WS_PORT), "--ws.api", "eth,net",
                          "--nodiscover", "--port", "0", "--maxpeers", "0", "--rpc.gascap", "0", "--vm.calltimeout", "6"], env=ENV, stdout=subprocess.DEVNULL, stderr=subprocess.DEVNULL, stdin=subprocess.DEVNULL)
    for _ in range(100):
        try:
            socket.create_connection(("127.0.0.1", PORT), 0.5).close()
            return p
        except OSError:
            time.sleep(0.2)
    p.kill()
    raise SystemExit("node did not start")


def ws_frame(text):
    b = text.encode()
    mask = b"\x01\x02\x03\x04"
    h = bytes([0x81])
    if len(b) < 126:
        h += bytes([0x80 | len(b)])
    else:
        h += bytes([0x80 | 126]) + struct.pack(">H", len(b))
    return h + mask + bytes(c ^ mask[i % 4] for i, c in enumerate(b))


def scenarios():
    out = {}
    s = socket.create_connection(("127.0.0.1", PORT))
    s.sendall(post(SPIN))
    t, data, how = read_until_close(s, 15)
    out["S1 slow call"] = (t, status(data), len(data), how)
    s.close()
    s = socket.create_connection(("127.0.0.1", PORT))
    s.sendall(b"POST / HTTP/1.1\r\nHost: localhost\r\nContent-Type: application/json\r\n")
    t, data, how = read_until_close(s, 8)
    out["S2 headers stall"] = (t, status(data), len(data), how)
    s.close()
    s = socket.create_connection(("127.0.0.1", PORT))
    s.sendall(b"POST / HTTP/1.1\r\nHost: localhost\r\nContent-Type: application/json\r\nContent-Length: 200\r\n\r\n{\"jsonrpc\"")
    t, data, how = read_until_close(s, 8)
    out["S3 body stall"] = (t, status(data), len(data), how)
    s.close()
    s = socket.create_connection(("127.0.0.1", PORT))
    s.sendall(post(FAST))
    s.settimeout(2)
    first = s.recv(65536)
    t, data, how = read_until_close(s, 10)
    out["S4 idle keep-alive"] = (t, status(first) + " then " + status(data), len(data), how)
    s.close()
    # S5: websocket
    s = socket.create_connection(("127.0.0.1", WS_PORT))
    key = base64.b64encode(os.urandom(16)).decode()
    s.sendall(f"GET / HTTP/1.1\r\nHost: localhost\r\nUpgrade: websocket\r\nConnection: Upgrade\r\nSec-WebSocket-Key: {key}\r\nSec-WebSocket-Version: 13\r\nOrigin: http://localhost\r\n\r\n".encode())
    s.settimeout(3)
    hs = s.recv(4096)
    s.sendall(ws_frame(json.dumps(SPIN)))
    t, data, how = read_until_close(s, 12)
    # a text frame holding a JSON-RPC response (id 1)
    out["S5 websocket slow call"] = (round(t), status(hs) + " / answered=" + str(b'"id":1' in data), "-", "open-after" if how == "open" else how)
    s.close()
    # the node is alive afterwards
    s = socket.create_connection(("127.0.0.1", PORT))
    s.sendall(post(FAST, "Connection: close\r\n"))
    t, data, how = read_until_close(s, 5)
    out["after: fast call"] = (round(t, 1), status(data), "-", "ok" if b'"result"' in data else "NO RESULT")
    s.close()
    return out


def main():
    res = {}
    for tag, b in (("go", GO), ("rust", RS)):
        d = tempfile.mkdtemp(prefix="htm-", dir="/tmp")
        p = start(b, d, CFG)
        try:
            res[tag] = scenarios()
        finally:
            p.terminate()
            try:
                p.wait(10)
            except subprocess.TimeoutExpired:
                p.kill()
            shutil.rmtree(d, ignore_errors=True)
        time.sleep(1)
    bad = 0
    for k in res["go"]:
        g, r = res["go"][k], res["rust"][k]
        same = abs(g[0] - r[0]) <= 0.7 and g[1:] == r[1:] if isinstance(g[0], float) and isinstance(r[0], float) else g == r
        print(("SAME " if same else "DIFF ") + k)
        print(f"    go  : {g}")
        print(f"    rust: {r}")
        bad += 0 if same else 1
    print(f"http_timeout_matrix: {bad} differ")
    sys.exit(1 if bad else 0)


main()
