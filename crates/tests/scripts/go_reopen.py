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
  STAGE E: (D10) the tx pool of the Rust node loaded Go's transactions.rlp and rewrote it
           (`datadir_check --phases A,E --tag -E`): Go must load the Rust-written journal, report the
           same txpool_status, and mine the journal's transactions.
  STAGE D: the chain extended by Rust-made blocks (`datadir_check --phases A,D --tag -D`): the engine seals of
           those blocks are not real, so Go only reads (verify-state, traverse-state, static RPC) and
           does not mine on top.
"""
import json
import os
import re
import sys
import tempfile

sys.path.insert(0, "/Users/henry/source/quorum-rs/acceptance/compat")
import check  # noqa: E402
from lib import GO, GO_RAFTLO, PTM, run  # noqa: E402

COMPAT = "/Users/henry/source/quorum-rs/acceptance/compat"


def main():
    id_ = sys.argv[1]
    stage = sys.argv[2]
    wid = id_ + "-" + stage
    work = os.path.join(tempfile.gettempdir(), "quorum-rs-datadir-check-work")
    if "--work" in sys.argv:
        work = sys.argv[sys.argv.index("--work") + 1]
    spec = json.load(open(os.path.join(COMPAT, "specs", id_ + ".json")))
    root = os.path.join(work, wid, id_)
    data = os.path.join(root, "data")
    ext = None if stage == "E" else json.load(open(os.path.join(work, wid, "rust_ext.json" if stage == "D" else "rust_c.json")))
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
        if stage == "E":
            if head != spec["facts"]["head"]:
                bad.append(["head", head, spec["facts"]["head"]])
            st = rpc.call("txpool_status")
            if st != spec["facts"]["txpool_status"]:
                bad.append(["txpool_status", st, spec["facts"]["txpool_status"]])
            for h in spec["facts"]["local_txs"]:
                if rpc.call("eth_getTransactionByHash", h) is None:
                    bad.append(["journal tx unknown to Go", h])
        elif head != ext["head"]:
            bad.append(["head", head, ext["head"]])
        if stage == "E":
            pass
        elif stage == "C":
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

    if stage in ("C", "E"):
        ptm = ptm_for("mine")
        try:
            n = check.start(geth, spec, data, os.path.join(work, wid, "go-mine"), "mine", ptm, "mine")
            try:
                h0, h1, sent = check.extend(n, spec, 10 if stage == "E" else 5)
                ok = n.sent_ok
                if stage == "E":
                    rc_ = [n.rpc().call("eth_getTransactionReceipt", h) for h in spec["facts"]["local_txs"]]
                    ok = ok and all(r is not None and r["status"] == "0x1" for r in rc_)
            finally:
                rc = n.stop()
        finally:
            if ptm:
                ptm.stop()
        res["mine"] = {"from": h0, "to": h1, "txs": len(sent), "ok": h1 >= h0 + 5 or (spec["engine"] == "raft" and h1 > h0), "all_txs_status1": ok, "stop_exit": rc}
    # D9b (kill -9 with a snapshot): Go's own datadir has the snapshot disk layer ahead of the repaired
    # head, and Go itself, after extending the chain, fails verify-state with "head doesn't match
    # snapshot" (scratch/evm/go_d9b.py mines 10 blocks on a fresh copy, then runs verify-state and writes
    # its exit code and message to d9b-go-only.json). The exit code of verify-state is reported as it is;
    # the comparison with the Go-only run is explicit: same exit code and the same snapshot root ("have"),
    # which is a property of the datadir (the "want" is the head root, which differs with the chain).
    if id_.startswith("D9b"):
        base_path = "/Users/henry/source/quorum-rs-toolchain/scratch/evm/d9b-go-only.json"
        cmp_ = {"baseline_file": base_path}
        if not os.path.isfile(base_path):
            cmp_["same_as_go_only"] = False
            cmp_["error"] = "the Go-only baseline is missing: run scratch/evm/go_d9b.py first"
        else:
            base = json.load(open(base_path))
            have = lambda t: (re.search(r"have (0x[0-9a-f]{64})", t) or [None, None])[1]
            cmp_["go_only_exit"] = base["verify_state_exit"]
            cmp_["rust_extended_exit"] = res.get("verify_state_exit")
            cmp_["go_only_snapshot_root"] = have(base["verify_state_tail"])
            cmp_["rust_extended_snapshot_root"] = have(res.get("verify_state_tail", ""))
            cmp_["same_as_go_only"] = (cmp_["go_only_exit"] == cmp_["rust_extended_exit"] and cmp_["go_only_snapshot_root"] is not None
                                       and cmp_["go_only_snapshot_root"] == cmp_["rust_extended_snapshot_root"])
        res["verify_state_vs_go_only"] = cmp_
    vs_ok = res.get("verify_state_exit", 0) == 0 or res.get("verify_state_vs_go_only", {}).get("same_as_go_only", False)
    good = (vs_ok and res["traverse_state_exit"] == 0 and res["static"]["ok"]
            and ("mine" not in res or (res["mine"]["ok"] and res["mine"]["all_txs_status1"])))
    res["pass"] = good
    print(json.dumps(res, indent=1))
    sys.exit(0 if good else 1)


if __name__ == "__main__":
    main()
