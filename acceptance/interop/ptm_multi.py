#!/usr/bin/env python3
"""Mock Tessera for several nodes at once (interop rows I-PRIV and I-MPS).

Usage: ptm_multi.py --node NAME:PORT:KEY1[,KEY2...][:GROUPS_JSON] [--node ...] --log-dir DIR [--dump FILE]

One process, one shared in-memory store, one HTTP listener per node on 127.0.0.1. Each listener
answers as that node's own Tessera: its resident keys are KEY1..., `/transaction/{key}` is
answered only if one of them is a participant (Tessera answers a non-party with 404), and
`managedParties` / `isSender` are computed against that node's keys. This plays the part of
Tessera's party-to-party push without a network. Endpoints and payload handling are those of
`compat/mock_ptm.py` (payloads are stored in clear; keys are sha512 of the request and a
counter). Every request is appended to DIR/<NAME>.jsonl (method, path, body), which the
harness compares between the Go and the candidate node (requests to the PTM are wire data).
With --dump, the store is written to FILE after every change, so that a chain made in a run can
later be re-executed against the same payloads (probes/replay).
"""
import argparse
import base64
import hashlib
import json
import os
import threading
from http.server import BaseHTTPRequestHandler, ThreadingHTTPServer
from urllib.parse import unquote, urlparse

LOCK = threading.Lock()
STORE = {"counter": 0, "tx": {}}
DUMP = None


def dump():
    if DUMP:
        with open(DUMP + ".tmp", "w") as f:
            json.dump(STORE, f, sort_keys=True)
        os.replace(DUMP + ".tmp", DUMP)


def new_key(req):
    STORE["counter"] += 1
    h = hashlib.sha512(json.dumps(req, sort_keys=True).encode() + str(STORE["counter"]).encode()).digest()
    return base64.b64encode(h).decode()


def handler(name, keys, groups, logf):
    default = keys[0]

    class H(BaseHTTPRequestHandler):
        protocol_version = "HTTP/1.1"

        def log_message(self, *a):
            pass

        def _send(self, code, obj=None, text=None):
            data = text.encode() if text is not None else json.dumps(obj).encode()
            self.send_response(code)
            self.send_header("Content-Type", "text/plain" if text is not None else "application/json")
            self.send_header("Content-Length", str(len(data)))
            self.end_headers()
            self.wfile.write(data)

        def _log(self, body):
            rec = {"method": self.command, "path": self.path, "body": body.decode(errors="replace")}
            with LOCK:
                with open(logf, "a") as f:
                    f.write(json.dumps(rec, sort_keys=True) + "\n")

        def _party(self, tx):
            return any(k in keys for k in tx["participants"])

        def do_GET(self):
            self._log(b"")
            p = urlparse(self.path).path
            with LOCK:
                if p == "/upcheck":
                    return self._send(200, text="I'm up!")
                if p == "/version":
                    return self._send(200, text="mock-4.0.0")
                if p == "/version/api":
                    return self._send(200, ["1.0", "2.0", "2.1", "3.0", "4.0"])
                if p == "/groups/resident":
                    return self._send(200, groups)
                if p == "/partyinfo/keys":
                    return self._send(200, {"keys": [{"key": k} for k in keys]})
                if p.startswith("/transaction/"):
                    parts = p[len("/transaction/"):].split("/")
                    key = unquote(parts[0])
                    tx = STORE["tx"].get(key)
                    if tx is None or not self._party(tx):
                        return self._send(404, text="Message with hash " + key + " was not found")
                    if len(parts) == 2:
                        if parts[1] == "isSender":
                            return self._send(200, text="true" if tx["senderKey"] in keys else "false")
                        if parts[1] == "participants":
                            return self._send(200, text=",".join(tx["participants"]))
                        if parts[1] == "mandatory":
                            return self._send(200, text=",".join(tx.get("mandatoryRecipients") or []))
                    managed = sorted(k for k in tx["participants"] if k in keys)
                    return self._send(200, {"payload": tx["payload"], "affectedContractTransactions": tx.get("act") or [],
                                            "execHash": tx.get("execHash") or "", "privacyFlag": tx.get("privacyFlag", 0),
                                            "managedParties": managed, "senderKey": tx["senderKey"]})
            return self._send(404, text="not found")

        def do_POST(self):
            n = int(self.headers.get("Content-Length") or 0)
            body = self.rfile.read(n) if n else b""
            self._log(body)
            p = urlparse(self.path).path
            try:
                req = json.loads(body or b"{}")
            except ValueError:
                return self._send(400, text="bad json")
            with LOCK:
                if p in ("/send", "/storeraw", "/encodedpayload/create"):
                    sender = req.get("from") or default
                    to = req.get("to") or []
                    key = new_key(req)
                    STORE["tx"][key] = {"payload": req["payload"], "act": req.get("affectedContractTransactions"),
                                        "execHash": req.get("execHash"), "privacyFlag": req.get("privacyFlag", 0),
                                        "senderKey": sender, "participants": [sender] + to,
                                        "mandatoryRecipients": req.get("mandatoryRecipients")}
                    managed = sorted({k for k in [sender] + to if k in keys})
                    dump()
                    if p == "/encodedpayload/create":
                        return self._send(200, {"senderKey": base64.b64encode(sender.encode()).decode(),
                                                "cipherText": req["payload"], "cipherTextNonce": "", "recipientBoxes": [],
                                                "recipientNonce": "", "recipientKeys": to})
                    return self._send(200, {"key": key, "managedParties": managed, "senderKey": sender})
                if p == "/sendsignedtx":
                    key = req["hash"]
                    tx = STORE["tx"].get(key)
                    if tx is None:
                        return self._send(404, text="raw payload not found")
                    to = req.get("to") or []
                    tx.update({"act": req.get("affectedContractTransactions"), "execHash": req.get("execHash"),
                               "privacyFlag": req.get("privacyFlag", 0), "participants": [tx["senderKey"]] + to,
                               "mandatoryRecipients": req.get("mandatoryRecipients")})
                    managed = sorted({k for k in tx["participants"] if k in keys})
                    dump()
                    return self._send(200, {"key": key, "managedParties": managed, "senderKey": tx["senderKey"]})
                if p == "/encodedpayload/decrypt":
                    return self._send(200, {"payload": req.get("cipherText"), "affectedContractTransactions": [],
                                            "execHash": "", "privacyFlag": 0})
            return self._send(404, text="not found")

    return H


def main():
    ap = argparse.ArgumentParser()
    ap.add_argument("--node", action="append", required=True)
    ap.add_argument("--log-dir", required=True)
    ap.add_argument("--dump")
    a = ap.parse_args()
    global DUMP
    DUMP = a.dump
    os.makedirs(a.log_dir, exist_ok=True)
    servers = []
    for spec in a.node:
        parts = spec.split(":", 3)
        name, port, ks = parts[0], int(parts[1]), parts[2].split(",")
        groups = json.loads(parts[3]) if len(parts) > 3 else [
            {"type": "RESIDENT", "name": "private", "privacyGroupId": "private", "description": "default", "from": "", "members": ks}]
        srv = ThreadingHTTPServer(("127.0.0.1", port), handler(name, ks, groups, os.path.join(a.log_dir, name + ".jsonl")))
        servers.append(srv)
    for s in servers[1:]:
        threading.Thread(target=s.serve_forever, daemon=True).start()
    servers[0].serve_forever()


if __name__ == "__main__":
    main()
