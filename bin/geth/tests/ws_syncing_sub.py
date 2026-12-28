#!/usr/bin/env python3
"""eth_subscribe("syncing") (the downloader's PublicDownloaderApi, namespace eth) and "newHeads" answer with a
subscription id on a Go node and on this one."""
import base64, json, os, socket, struct, subprocess, sys, tempfile, time
sys.path.insert(0, os.path.normpath(os.path.join(os.path.dirname(os.path.abspath(__file__)), "..", "..", "..", "acceptance", "bench", "lib")))
from common import free_port  # noqa: E402
def ws_call(port, msgs, wait=1.0):
    s = socket.create_connection(("127.0.0.1", port), timeout=5)
    key = base64.b64encode(os.urandom(16)).decode()
    s.sendall(f"GET / HTTP/1.1\r\nHost: 127.0.0.1:{port}\r\nUpgrade: websocket\r\nConnection: Upgrade\r\nSec-WebSocket-Key: {key}\r\nSec-WebSocket-Version: 13\r\nOrigin: http://localhost\r\n\r\n".encode())
    buf = b""
    while b"\r\n\r\n" not in buf: buf += s.recv(4096)
    out = []
    for m in msgs:
        d = json.dumps(m).encode(); mask = os.urandom(4)
        hdr = bytes([0x81]) + (bytes([0x80 | len(d)]) if len(d) < 126 else bytes([0x80 | 126]) + struct.pack(">H", len(d)))
        s.sendall(hdr + mask + bytes(b ^ mask[i % 4] for i, b in enumerate(d)))
    time.sleep(wait); s.settimeout(1)
    data = buf.split(b"\r\n\r\n", 1)[1]
    try:
        while True:
            c = s.recv(65536)
            if not c: break
            data += c
    except Exception: pass
    i = 0
    while i + 2 <= len(data):
        l = data[i+1] & 0x7f; i += 2
        if l == 126: l = struct.unpack(">H", data[i:i+2])[0]; i += 2
        out.append(data[i:i+l].decode(errors="replace")); i += l
    return out
HERE = os.path.dirname(os.path.abspath(__file__))
WS_PORT = free_port()
G = os.environ.get("GO_GETH", "/Users/henry/source/quorum-rs-toolchain/gobin/geth")
R = os.environ.get("RUST_GETH", os.path.join(HERE, "../../../target-chain/debug/geth"))
GEN = os.path.join(os.environ.get("INPUTS", "/Users/henry/source/quorum-rs-toolchain/scratch/auditor/interop-inputs"), "genesis-clique1-w4.json")
bad = 0
for name, b in (("go", G), ("rust", R)):
    d = tempfile.mkdtemp(); env = dict(os.environ, PRIVATE_CONFIG="ignore")
    subprocess.run([b, "--datadir", d, "init", GEN], env=env, capture_output=True)
    p = subprocess.Popen([b, "--datadir", d, "--nodiscover", "--ipcdisable", "--nat", "none", "--port", "0", "--ws", "--ws.port", str(WS_PORT), "--ws.api", "eth,net,web3", "--ws.origins", "*", "--networkid", "1337", "--nousb", "--verbosity", "2"], env=env, stdout=subprocess.DEVNULL, stderr=subprocess.DEVNULL)
    try:
        for _ in range(60):
            try: socket.create_connection(("127.0.0.1", WS_PORT), timeout=1).close(); break
            except Exception: time.sleep(0.5)
        r = ws_call(WS_PORT, [{"jsonrpc": "2.0", "id": 1, "method": "eth_subscribe", "params": ["syncing"]}, {"jsonrpc": "2.0", "id": 2, "method": "eth_subscribe", "params": ["newHeads"]}, {"jsonrpc":"2.0","id":3,"method":"eth_syncing","params":[]}])
        ok = any('"id":1,"result":"0x' in x for x in r) and any('"id":2,"result":"0x' in x for x in r)
        print(name, "OK" if ok else "FAIL", [x[:100] for x in r])
        bad += 0 if ok else 1
    finally:
        p.terminate(); p.wait(10)

sys.exit(1 if bad else 0)
