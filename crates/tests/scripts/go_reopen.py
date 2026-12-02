#!/usr/bin/env python3
"""Rule 10, direction Rust -> Go: after `datadir_check --id X --phases A,D` has extended a copy of a Go
datadir with the Rust BlockChain (work/X/X/data, work/X/rust_ext.json), the Go geth of the toolchain
must open that database: `snapshot verify-state` (when the datadir has a snapshot), `snapshot
traverse-state`, a static start that serves exactly the blocks, receipts and state the Rust code
wrote, and a block-producing start that extends the chain by >= 5 blocks.

usage: go_reopen.py ID STAGE [--work DIR]
  STAGE C: the Go chain after Rust SetHead + re-import of the original blocks (`datadir_check --phases A,C --tag -C`):
           Go reopens it, serves the same head and then extends it by >= 5 blocks (the seals of the
           re-imported blocks are the original Go ones, so the BFT/clique engine can continue).
  STAGE D: the chain extended by Rust-made blocks (`datadir_check --phases A,D --tag -D`): the engine seals of
           those blocks are not real, so Go only reads (verify-state, traverse-state, static RPC) and
           does not mine on top.
"""
import json
import os
import sys

sys.path.insert(0, "/Users/henry/source/quorum-rs/acceptance/compat")
import check  # noqa: E402
from lib import GO, GO_RAFTLO, PTM, run  # noqa: E402

COMPAT = "/Users/henry/source/quorum-rs/acceptance/compat"


def main():
    id_ = sys.argv[1]
    stage = sys.argv[2]
    wid = id_ + "-" + stage
    work = "/Users/henry/source/quorum-rs-toolchain/scratch/evm/work"
    if "--work" in sys.argv:
        work = sys.argv[sys.argv.index("--work") + 1]
    spec = json.load(open(os.path.join(COMPAT, "specs", id_ + ".json")))
    root = os.path.join(work, wid, id_)
    data = os.path.join(root, "data")
    ext = json.load(open(os.path.join(work, wid, "rust_ext.json" if stage == "D" else "rust_c.json")))
    geth = os.path.join(GO_RAFTLO if spec["engine"] == "raft" else GO, "geth")
    res = {"id": id_}

    def ptm_for(tag):
        if not spec.get("ptm"):
            return None
        p = PTM(os.path.join(root, "ptm.json"), os.path.join(work, wid, "ptm-" + tag + ".log"), mps=bool(spec.get("mps")))
        return p

    if "--snapshot=false" not in spec.get("flags", []):
        rc, o = run([geth, "--datadir", data, "--ipcdisable", "snapshot", "verify-state"], spec)
        res["verify_state_exit"] = rc
        res["verify_state_tail"] = o[-200:]
    rc, o = run([geth, "--datadir", data, "--ipcdisable", "snapshot", "traverse-state"], spec)
    res["traverse_state_exit"] = rc
    res["traverse_state_tail"] = o[-200:]

    # static start: the Go node serves what the Rust code wrote
    ptm = ptm_for("static")
    n = check.start(geth, spec, data, os.path.join(work, wid, "go-static"), "static", ptm, "static")
    bad = []
    try:
        rpc = n.rpc()
        head = int(rpc.call("eth_blockNumber"), 16)
        if head != ext["head"]:
            bad.append(["head", head, ext["head"]])
        if stage == "C":
            g = rpc.call("eth_getBlockByNumber", hex(ext["head"]), False)
            if g is None or g["hash"] != ext["head_hash"]:
                bad.append(["head_hash", g and g["hash"], ext["head_hash"]])
        else:
            for b, gas, logs in zip(ext["blocks"], ext["receipts_gas"], ext["receipts_logs"]):
                g = rpc.call("eth_getBlockByNumber", hex(b["number"]), False)
                if g is None or g["hash"] != b["hash"] or g["stateRoot"] != b["stateRoot"] or g["transactions"] != b["txs"]:
                    bad.append(["block", b["number"], g and g["hash"], b["hash"]])
                    continue
                for h, gu, nl in zip(b["txs"], gas, logs):
                    r = rpc.call("eth_getTransactionReceipt", h)
                    if r is None or int(r["gasUsed"], 16) != gu or len(r["logs"]) != nl or r["status"] != "0x1":
                        bad.append(["receipt", h, r and (r["gasUsed"], len(r["logs"]), r["status"]), gu, nl])
            ctr = check.keys()["counter"]
            frm = ext["from"]
            for name, have, want in [("nonce", int(rpc.call("eth_getTransactionCount", frm, "latest"), 16), ext["sender_nonce"]),
                                     ("balance", rpc.call("eth_getBalance", frm, "latest"), ext["sender_balance"]),
                                     ("to2", rpc.call("eth_getBalance", check.keys()["senders"][1]["address"], "latest"), ext["to2_balance"]),
                                     ("counter", rpc.call("eth_getStorageAt", ctr, "0x" + frm[2:].lower().rjust(64, "0"), "latest"), ext["counter_slot"])]:
                if isinstance(want, str) and have != want and int(have, 16) != int(want, 16):
                    bad.append([name, have, want])
                elif isinstance(want, int) and have != want:
                    bad.append([name, have, want])
            # tx lookup by hash through the transaction index written by Rust
            h0 = ext["blocks"][0]["txs"][0]
            t = rpc.call("eth_getTransactionByHash", h0)
            if t is None or int(t["blockNumber"], 16) != ext["blocks"][0]["number"]:
                bad.append(["txlookup", h0, t and t["blockNumber"]])
    finally:
        rc = n.stop()
    res["static"] = {"mismatches": bad[:10], "ok": not bad, "stop_exit": rc}

    if stage == "C":
        ptm = ptm_for("mine")
        try:
            n = check.start(geth, spec, data, os.path.join(work, wid, "go-mine"), "mine", ptm, "mine")
            try:
                h0, h1, sent = check.extend(n, spec, 5)
                ok = n.sent_ok
            finally:
                rc = n.stop()
        finally:
            if ptm:
                ptm.stop()
        res["mine"] = {"from": h0, "to": h1, "txs": len(sent), "ok": h1 >= h0 + 5 or (spec["engine"] == "raft" and h1 > h0), "all_txs_status1": ok, "stop_exit": rc}
    good = (res.get("verify_state_exit", 0) == 0 and res["traverse_state_exit"] == 0 and res["static"]["ok"]
            and ("mine" not in res or (res["mine"]["ok"] and res["mine"]["all_txs_status1"])))
    res["pass"] = good
    print(json.dumps(res, indent=1))
    sys.exit(0 if good else 1)


if __name__ == "__main__":
    main()
