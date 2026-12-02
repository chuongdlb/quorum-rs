#!/usr/bin/env python3
"""Hub of the AKS/compose footprint bench (CRITERIA §3.5): inputs and results. Stdlib only.

At first start it generates every input inside the deployment, with a fresh random key seed:
  bgen  (acceptance/bench/gen, compiled with the Go reference) -> inputs/bench: the W4 clique
        chain (3,000 blocks), its genesis, the 6,000 presigned W5 transactions, sender keys
  igen  (acceptance/interop/gen)                               -> inputs/net: 4-validator
        genesis files (clique, ibft, qbft), node keys, keystores, the validator contract
Both derive every key from the same seed (`-keyseed`), so the transactions of inputs/bench are
funded in the genesis files of inputs/net. The seed is written to $HUB_DATA/seed (mode 0600) and
never logged or served; it exists only in this deployment's volume and is deleted with it.

HTTP API, port $HUB_PORT (default 9200), reachable only inside the namespace (NetworkPolicy):
  GET  /ready                     {"ready": bool}
  GET  /inputs/<rel>              an input file
  PUT  /results/<name>            store a result document (driver, collector)
  GET  /results/                  list stored names
  GET  /results/<name>            fetch one
"""
import json
import os
import secrets
import subprocess
import sys
import threading
from http.server import BaseHTTPRequestHandler, ThreadingHTTPServer

DATA = os.environ.get("HUB_DATA", "/hub")
PORT = int(os.environ.get("HUB_PORT", "9200"))
W4_BLOCKS = os.environ.get("W4_BLOCKS", "3000")
W5_TXS_PER_SENDER = os.environ.get("W5_TXS_PER_SENDER", "600")
INPUTS = os.path.join(DATA, "inputs")
RESULTS = os.path.join(DATA, "results")
READY = threading.Event()


def generate():
    done = os.path.join(INPUTS, ".done")
    if os.path.exists(done):
        READY.set()
        return
    os.makedirs(INPUTS, exist_ok=True)
    seed_file = os.path.join(DATA, "seed")
    if not os.path.exists(seed_file):
        fd = os.open(seed_file, os.O_WRONLY | os.O_CREAT | os.O_EXCL, 0o600)
        os.write(fd, secrets.token_hex(32).encode())
        os.close(fd)
    seed = open(seed_file).read().strip()
    for cmd in (["bgen", "-keyseed", seed, "-out", os.path.join(INPUTS, "bench"), "-w4blocks", W4_BLOCKS, "-w5txs", W5_TXS_PER_SENDER],
                ["igen", "-keyseed", seed, "-out", os.path.join(INPUTS, "net")]):
        p = subprocess.run(cmd, stdout=subprocess.PIPE, stderr=subprocess.STDOUT)
        if p.returncode != 0:
            # the output never contains the seed (it is only an argument); print the tail
            print(f"generator {cmd[0]} failed rc={p.returncode}: {p.stdout.decode(errors='replace')[-2000:]}", flush=True)
            sys.exit(1)
    with open(done, "w") as f:
        f.write("ok\n")
    print("inputs generated", flush=True)
    READY.set()


class H(BaseHTTPRequestHandler):
    def log_message(self, *a):
        pass

    def send(self, code, data, ctype="application/json"):
        self.send_response(code)
        self.send_header("Content-Type", ctype)
        self.send_header("Content-Length", str(len(data)))
        self.end_headers()
        self.wfile.write(data)

    def safe(self, base, rel):
        p = os.path.realpath(os.path.join(base, rel))
        if not p.startswith(os.path.realpath(base) + os.sep):
            raise PermissionError(rel)
        return p

    def do_GET(self):
        try:
            if self.path == "/ready":
                return self.send(200, json.dumps({"ready": READY.is_set()}).encode())
            if self.path.startswith("/inputs/"):
                if not READY.is_set():
                    return self.send(503, b'{"error":"inputs not ready"}')
                p = self.safe(INPUTS, self.path[len("/inputs/"):])
                return self.send(200, open(p, "rb").read(), "application/octet-stream")
            if self.path == "/results/":
                os.makedirs(RESULTS, exist_ok=True)
                return self.send(200, json.dumps(sorted(os.listdir(RESULTS))).encode())
            if self.path.startswith("/results/"):
                p = self.safe(RESULTS, self.path[len("/results/"):])
                return self.send(200, open(p, "rb").read(), "application/octet-stream")
            self.send(404, b'{"error":"unknown path"}')
        except FileNotFoundError:
            self.send(404, b'{"error":"not found"}')
        except Exception as e:
            self.send(500, json.dumps({"error": repr(e)}).encode())

    def do_PUT(self):
        try:
            if not self.path.startswith("/results/"):
                return self.send(404, b'{"error":"unknown path"}')
            os.makedirs(RESULTS, exist_ok=True)
            p = self.safe(RESULTS, self.path[len("/results/"):])
            n = int(self.headers.get("Content-Length") or 0)
            with open(p + ".part", "wb") as f:
                f.write(self.rfile.read(n))
            os.rename(p + ".part", p)
            self.send(200, b'{"stored":true}')
        except Exception as e:
            self.send(500, json.dumps({"error": repr(e)}).encode())


def main():
    threading.Thread(target=generate, daemon=True).start()
    ThreadingHTTPServer(("0.0.0.0", PORT), H).serve_forever()


if __name__ == "__main__":
    main()
