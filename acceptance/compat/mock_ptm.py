#!/usr/bin/env python3
"""Mock Tessera private transaction manager (python3 stdlib), HTTP on 127.0.0.1.

Usage: mock_ptm.py --port P --store FILE [--log FILE] [--keys K1,K2,...] [--groups JSON]

Implements the endpoints the GoQuorum Tessera client uses (private/engine/tessera):
  GET  /upcheck, /version, /version/api
  POST /send, /storeraw, /sendsignedtx, /encodedpayload/create, /encodedpayload/decrypt
  GET  /transaction/{key}?isRaw=..., /transaction/{key}/isSender|participants|mandatory
  GET  /groups/resident, /partyinfo/keys
Payloads are not encrypted: the "encrypted payload hash" is sha512 over the canonical request
plus a per-store counter, so the same request sequence gives the same keys. Everything is kept
in FILE (JSON) so a datadir archive can include its PTM state and both binaries see the same
PTM. Every request is appended to the log (method, path, sorted headers subset, body) so the
request streams of Go and Rust can be compared (F-QUORUM).
"""
import argparse
import base64
import hashlib
import json
import os
import threading
from http.server import BaseHTTPRequestHandler, ThreadingHTTPServer
from urllib.parse import unquote, urlparse, parse_qs

LOCK = threading.Lock()


class Store:
    def __init__(self, path, keys, groups):
        self.path = path
        self.data = {"counter": 0, "tx": {}}
        if os.path.exists(path):
            self.data = json.load(open(path))
        self.keys = keys
        self.groups = groups

    def save(self):
        tmp = self.path + ".tmp"
        with open(tmp, "w") as f:
            json.dump(self.data, f, sort_keys=True)
        os.replace(tmp, self.path)

    def new_key(self, req):
        self.data["counter"] += 1
        h = hashlib.sha512(json.dumps(req, sort_keys=True).encode() + str(self.data["counter"]).encode()).digest()
        return base64.b64encode(h).decode()


def make_handler(store, logf):
    default = store.keys[0]

    class H(BaseHTTPRequestHandler):
        protocol_version = "HTTP/1.1"

        def log_message(self, *a):
            pass

        def _body(self):
            n = int(self.headers.get("Content-Length") or 0)
            return self.rfile.read(n) if n else b""

        def _send(self, code, obj=None, text=None):
            data = text.encode() if text is not None else json.dumps(obj).encode()
            self.send_response(code)
            self.send_header("Content-Type", "text/plain" if text is not None else "application/json")
            self.send_header("Content-Length", str(len(data)))
            self.end_headers()
            self.wfile.write(data)

        def _log(self, body):
            if logf:
                rec = {"method": self.command, "path": self.path,
                       "headers": {k: self.headers.get(k) for k in ("Content-type", "Accept") if self.headers.get(k)},
                       "body": body.decode(errors="replace")}
                with LOCK:
                    with open(logf, "a") as f:
                        f.write(json.dumps(rec, sort_keys=True) + "\n")

        def do_GET(self):
            self._log(b"")
            u = urlparse(self.path)
            p = u.path
            with LOCK:
                if p == "/upcheck":
                    return self._send(200, text="I'm up!")
                if p == "/version":
                    return self._send(200, text="mock-4.0.0")
                if p == "/version/api":
                    return self._send(200, ["1.0", "2.0", "2.1", "3.0", "4.0"])
                if p == "/groups/resident":
                    return self._send(200, store.groups)
                if p == "/partyinfo/keys":
                    return self._send(200, {"keys": [{"key": k} for k in store.keys]})
                if p.startswith("/transaction/"):
                    rest = p[len("/transaction/"):]
                    parts = rest.split("/")
                    key = unquote(parts[0])
                    tx = store.data["tx"].get(key)
                    if tx is None:
                        return self._send(404, text="Message with hash " + key + " was not found")
                    if len(parts) == 2:
                        if parts[1] == "isSender":
                            return self._send(200, text="true" if tx["senderKey"] in store.keys else "false")
                        if parts[1] == "participants":
                            return self._send(200, text=",".join(tx["participants"]))
                        if parts[1] == "mandatory":
                            return self._send(200, text=",".join(tx.get("mandatoryRecipients") or []))
                    resp = {"payload": tx["payload"], "affectedContractTransactions": tx.get("act") or [],
                            "execHash": tx.get("execHash") or "", "privacyFlag": tx.get("privacyFlag", 0),
                            "managedParties": tx["managedParties"], "senderKey": tx["senderKey"]}
                    return self._send(200, resp)
            return self._send(404, text="not found")

        def do_POST(self):
            body = self._body()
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
                    key = store.new_key(req)
                    managed = sorted({k for k in [sender] + to if k in store.keys})
                    store.data["tx"][key] = {"payload": req["payload"], "act": req.get("affectedContractTransactions"),
                                             "execHash": req.get("execHash"), "privacyFlag": req.get("privacyFlag", 0),
                                             "senderKey": sender, "participants": [sender] + to,
                                             "managedParties": managed,
                                             "mandatoryRecipients": req.get("mandatoryRecipients"), "raw": p == "/storeraw"}
                    store.save()
                    if p == "/encodedpayload/create":
                        return self._send(200, {"senderKey": base64.b64encode(sender.encode()).decode(),
                                                "cipherText": req["payload"], "cipherTextNonce": "", "recipientBoxes": [],
                                                "recipientNonce": "", "recipientKeys": to})
                    return self._send(200, {"key": key, "managedParties": managed, "senderKey": sender})
                if p == "/sendsignedtx":
                    key = req["hash"]  # base64 of the raw-stored key bytes
                    tx = store.data["tx"].get(key)
                    if tx is None:
                        return self._send(404, text="raw payload not found")
                    to = req.get("to") or []
                    tx.update({"act": req.get("affectedContractTransactions"), "execHash": req.get("execHash"),
                               "privacyFlag": req.get("privacyFlag", 0), "participants": [tx["senderKey"]] + to,
                               "managedParties": sorted({k for k in [tx["senderKey"]] + to if k in store.keys}),
                               "mandatoryRecipients": req.get("mandatoryRecipients"), "raw": False})
                    store.save()
                    return self._send(200, {"key": key, "managedParties": tx["managedParties"], "senderKey": tx["senderKey"]})
                if p == "/encodedpayload/decrypt":
                    return self._send(200, {"payload": req.get("cipherText"), "affectedContractTransactions": [],
                                            "execHash": "", "privacyFlag": 0})
            return self._send(404, text="not found")

    return H


def main():
    ap = argparse.ArgumentParser()
    ap.add_argument("--port", type=int, required=True)
    ap.add_argument("--store", required=True)
    ap.add_argument("--log")
    ap.add_argument("--keys", default="BULeR8JyUWhiuuCMU/HLA0Q5pzkYT+cHII3ZKBey3Bo=")
    ap.add_argument("--groups", default="")
    a = ap.parse_args()
    keys = a.keys.split(",")
    groups = json.loads(a.groups) if a.groups else [
        {"type": "RESIDENT", "name": "private", "privacyGroupId": "private", "description": "default", "from": "", "members": keys}]
    store = Store(a.store, keys, groups)
    srv = ThreadingHTTPServer(("127.0.0.1", a.port), make_handler(store, a.log))
    srv.serve_forever()


if __name__ == "__main__":
    main()
