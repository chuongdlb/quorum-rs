#!/usr/bin/env python3
"""Backward-compatibility check (CRITERIA.md §2, C-COMPAT) for one Go-produced datadir.

Usage:
  check.py --id D2-qbft-full-snap --candidate BINDIR [--oracle GOBIN] [--out FILE.json]
           [--expected compat/expected/<id>.json] [--record-expected]

Phases (each on its own fresh copy extracted from the archive; the archive sha256 is checked
against compat/ARCHIVES.sha256 first):
  A  oracle, static (no block production), fresh process: fixed RPC script -> expected answers
     (with --record-expected these are written to compat/expected/<id>.json; otherwise the
     committed file is used and must equal a fresh oracle run).
  B  candidate on copy B, same flags, static: same head, RPC script == A. Then a clean stop
     and the database version key must be unchanged (no migration).
  B' candidate on copy B' with geth/triecache removed (forces trie reads from LevelDB): == A.
  C  candidate on copy B, block production on: extend the chain by >= 10 blocks with
     transactions from the keystore account (and private calls on private datadirs).
  C2 candidate restarted static on copy B: RPC script over all heights incl. the new ones.
  D  oracle on the candidate-extended copy B: `geth snapshot verify-state` (when the datadir
     has a snapshot), `geth snapshot traverse-state`, then static start: same head as C2 and
     RPC script == C2 (Go reads everything the candidate wrote).
  E  oracle, block production on copy B: extends by >= 5 more blocks (roll-back safety).
PASS iff every phase passes. The record lists the first differing RPC answers.
"""
import argparse
import http.client
import json
import os
import shutil
import sys
import time

sys.path.insert(0, os.path.dirname(os.path.abspath(__file__)))
from lib import (ARCHIVES, WORK, GO, GO_RAFTLO, PASSWORD, PTM, PTM_KEYS, GethProc, default_path, extract,  # noqa: E402
                 fixed_port_locks, keys, psi_path_for_key, run, sha256_file)

HERE = os.path.dirname(os.path.abspath(__file__))
DBVERSION_KEY = "0x" + b"DatabaseVersion".hex()


_CONNS = {}


def call(port, method, params, path="/"):
    # one keep-alive connection per port: a fresh connection per call (thousands in the busy-height
    # scan) exhausts the ephemeral ports with TIME_WAIT sockets when several checks run at once
    body = json.dumps({"jsonrpc": "2.0", "id": 1, "method": method, "params": params})
    for attempt in range(2):
        c = _CONNS.get(port)
        if c is None:
            c = _CONNS[port] = http.client.HTTPConnection("127.0.0.1", port, timeout=300)
        try:
            c.request("POST", path, body, {"Content-Type": "application/json"})
            r = json.loads(c.getresponse().read())
            break
        except (http.client.HTTPException, OSError):
            c.close()
            _CONNS.pop(port, None)
            if attempt == 1:
                raise
    return r.get("error") if "error" in r else {"result": r.get("result")}


def heights_for(spec, H):
    hs = {0, 1, 2, H // 4, H // 2, (3 * H) // 4, max(H - 1, 0), H}
    fz = spec.get("invariants", {}).get("frozen_items", 0)
    if fz:
        # both sides of the ancient/LevelDB boundary as Go left it, and deep inside the freezer
        hs |= {10, fz // 2, fz - 1, fz, fz + 1}
    fl = spec.get("flags", [])
    if "--immutabilitythreshold" in fl:
        # a reopened node freezes up to H - threshold within seconds of starting, so the live
        # boundary during the script is there, not at the archived count
        t = int(fl[fl.index("--immutabilitythreshold") + 1])
        hs |= {H - t - 1, H - t, H - t + 1}
    return sorted(h for h in hs if 0 <= h <= H)


def rpc_script(port, spec, lo=0):
    """Fixed RPC script. Returns list of [request, answer]. Heights below `lo` are skipped for
    block-level queries (used for the new-heights script); state queries always run."""
    k = keys()
    out = []

    def q(method, params, path=None):
        path = path or default_path(spec)
        out.append([[method, params, path], call(port, method, params, path)])
        return out[-1][1].get("result") if isinstance(out[-1][1], dict) else None

    if spec["engine"] == "raft":
        # leader election after a restart takes a moment; wait (unrecorded) until this node mints
        deadline = time.time() + 60
        while time.time() < deadline and (call(port, "raft_leader", [], default_path(spec)) or {}).get("result") is None:
            time.sleep(0.5)
    H = int(q("eth_blockNumber", []), 16)
    txs = []
    hs = set(heights_for(spec, H))
    if H <= 5000:
        # plus up to 6 evenly spaced heights that carry transactions (the scan itself is not
        # recorded; a candidate with wrong tx counts picks other heights and differs anyway)
        busy = [h for h in range(1, H + 1)
                if int(call(port, "eth_getBlockTransactionCountByNumber", [hex(h)], default_path(spec)).get("result") or "0x0", 16) > 0]
        if busy:
            hs |= {busy[(i * (len(busy) - 1)) // 5] for i in range(6)}
    for h in sorted(hs):
        if h < lo:
            continue
        b = q("eth_getBlockByNumber", [hex(h), True])
        if not b:
            continue
        q("eth_getBlockByHash", [b["hash"], False])
        q("eth_getHeaderByNumber", [hex(h)])
        q("eth_getBlockTransactionCountByNumber", [hex(h)])
        txs += [t["hash"] for t in b["transactions"][:10]]
    for t in txs:
        q("eth_getTransactionByHash", [t])
        q("eth_getTransactionReceipt", [t])
    counter, heavy = k["counter"], k["heavy"]
    s0 = k["senders"][0]["address"]
    slot_s0 = "0x" + s0[2:].lower().rjust(64, "0")
    if H <= 5000:
        q("eth_getLogs", [{"fromBlock": hex(max(lo, 0)), "toBlock": hex(H), "address": counter}])
        q("eth_getLogs", [{"fromBlock": hex(max(lo, H // 2)), "toBlock": hex(H), "topics": [[slot_s0]]}])
        q("eth_getLogs", [{"fromBlock": hex(max(lo, 0)), "toBlock": hex(H)}])
    else:
        # long chains (D1): full-range answers would be tens of MB; query a window across the
        # ancient/LevelDB boundary and the newest 1,000 blocks instead
        fz = spec.get("invariants", {}).get("frozen_items") or H // 2
        for a_, b_ in ((max(lo, fz - 300), fz + 300), (max(lo, H - 1000), H)):
            if a_ > b_:
                continue
            q("eth_getLogs", [{"fromBlock": hex(a_), "toBlock": hex(b_), "address": counter}])
            q("eth_getLogs", [{"fromBlock": hex(a_), "toBlock": hex(b_), "topics": [[slot_s0]]}])
            q("eth_getLogs", [{"fromBlock": hex(a_), "toBlock": hex(b_)}])
    accts = [s["address"] for s in k["senders"][:3]] + [counter, heavy, k["nodes"][0]["address"], k["nodes"][1]["address"]]
    for tag in ["latest", hex(H // 2), "0x1"]:
        for a in accts:
            q("eth_getBalance", [a, tag])
            q("eth_getTransactionCount", [a, tag])
        q("eth_getCode", [counter, tag])
        q("eth_getStorageAt", [counter, slot_s0, tag])
        q("eth_getStorageAt", [heavy, "0x0", tag])
        q("eth_call", [{"to": counter, "data": slot_s0}, tag])
        q("eth_getProof", [counter, [slot_s0], tag])
        q("eth_getProof", [s0, [], tag])
    if txs:
        q("debug_traceTransaction", [txs[len(txs) // 2], {"disableMemory": True}])
    eng = spec["engine"]
    if eng == "clique":
        q("clique_getSigners", ["latest"])
        q("clique_getSnapshot", ["latest"])
    elif eng in ("qbft", "ibft"):
        q("istanbul_getValidators", ["latest"])
        q("istanbul_getSnapshot", ["latest"])
        q("istanbul_isValidator", ["latest"])
        q("istanbul_nodeAddress", [])
        q("istanbul_status", [hex(max(1, H - 20)), hex(H)])
    elif eng == "raft":
        q("raft_role", [])
        q("raft_leader", [])
        q("raft_cluster", [])
        # raft_getRaftId only searches the *other* peers (raft/handler.go FetchRaftId), so on a
        # single-node cluster it can only answer "node not found"; it is not part of the script.
    q("txpool_status", [])
    q("txpool_content", [])
    q("eth_accounts", [])
    q("personal_listAccounts", [])
    info = call(port, "admin_nodeInfo", [], default_path(spec))
    r = info.get("result") or {}
    out.append([["admin_nodeInfo", [], "/"], {"result": {"id": r.get("id"), "enode_pubkey": (r.get("enode") or "")[8:136],
                                                         "protocols": sorted((r.get("protocols") or {}).keys())}}
                if "result" in info else info])
    facts = spec.get("facts", {}).get("private")
    if facts:
        paths = ["/"] if not spec.get("mps") else ["/?PSI=PS1", "/?PSI=PS2"]
        for path in paths:
            q("eth_getPSI", [], path)
            for h in facts["deploy_txs"] + facts["call_txs"]:
                t = q("eth_getTransactionByHash", [h], path)
                q("eth_getTransactionReceipt", [h], path)
                if t:
                    q("eth_getQuorumPayload", [t["input"]], path)
            n1 = "0x" + k["nodes"][1]["address"][2:].lower().rjust(64, "0")
            for c in facts["contracts"]:
                q("eth_getContractPrivacyMetadata", [c], path)
                q("eth_getCode", [c, "latest"], path)
                q("eth_getStorageAt", [c, n1, "latest"], path)
                q("eth_call", [{"to": c, "data": n1}, "latest"], path)
                q("eth_storageRoot", [c, "latest"], path)
    return H, out


ENGINE_METHODS = ("clique_", "istanbul_", "raft_")
PRIVATE_METHODS = ("eth_getPSI", "eth_getQuorumPayload", "eth_getContractPrivacyMetadata", "eth_storageRoot")


def is_error(ans):
    return not (isinstance(ans, dict) and "result" in ans)


def error_tally(out):
    t = {}
    for (m, _p, _path), ans in out:
        if is_error(ans):
            t[m] = t.get(m, 0) + 1
    return t


def expected_problems(spec, out):
    """Anti-vacuity rules for the recorded oracle answers (CRITERIA 2.3): equal errors compare equal,
    so the answers that carry the criterion must be results."""
    bad = []
    priv = spec.get("facts", {}).get("private") or {}
    # standard-private contracts (privacyFlag 0) carry no privacy metadata: Go answers
    # "no account extra data found" for them by design (D5 contract 0, every D6 contract)
    no_meta = set(c.lower() for c in priv.get("contracts", [])) if spec.get("mps") else \
        set(c.lower() for c in priv.get("contracts", [])[:1])
    for (m, p, path), ans in out:
        err = is_error(ans)
        if err and m == "eth_getContractPrivacyMetadata" and p[0].lower() in no_meta and \
                "no account extra data found" in str(ans.get("message", "")):
            continue
        if err and (m.startswith(ENGINE_METHODS) or m in PRIVATE_METHODS):
            bad.append([m, p, path, ans])
        if err and m in ("eth_getBlockByNumber", "eth_getBlockByHash", "eth_getTransactionByHash",
                         "eth_getTransactionReceipt", "eth_getLogs", "eth_blockNumber"):
            bad.append([m, p, path, ans])
        if err and m in ("eth_getBalance", "eth_getTransactionCount", "eth_getCode", "eth_getStorageAt",
                         "eth_call", "eth_getProof") and (p[-1] == "latest" or "--gcmode" in spec.get("flags", [])):
            bad.append([m, p, path, ans])   # latest state everywhere; every height on the archive datadir
    receipts = sum(1 for (m, _p, _x), ans in out if m == "eth_getTransactionReceipt" and not is_error(ans) and ans.get("result"))
    # D9b: Go's own repair rewinds to a block near genesis (CRITERIA 2.1); its value is the
    # rewind target and phases C-E, so the content-volume rules do not apply to it
    thin_ok = spec.get("kill9") and "--snapshot=false" not in spec.get("flags", [])
    if receipts < 5 and not thin_ok:
        bad.append(["fewer than 5 receipts in the sampled blocks", receipts])
    if "--gcmode" in spec.get("flags", []):
        # archive: some state at an old height must differ from latest, or "historic" reads are head reads
        latest = {(m, p[0]): ans for (m, p, _x), ans in out if m in ("eth_getBalance", "eth_getTransactionCount") and p[1] == "latest"}
        old = [(m, p[0], ans) for (m, p, _x), ans in out if m in ("eth_getBalance", "eth_getTransactionCount") and p[1] not in ("latest", "0x1")]
        if not any(latest.get((m, a)) != ans for m, a, ans in old):
            bad.append(["archive: state at H/2 equals latest for every probed account"])
    n_results = sum(1 for _r, ans in out if not is_error(ans) and ans.get("result") not in (None, [], "0x"))
    if n_results < 50 and not thin_ok:
        bad.append(["too few non-empty results", n_results])
    return bad


def diff(a, b, limit=10):
    d = []
    for i, (x, y) in enumerate(zip(a, b)):
        if x != y:
            d.append({"i": i, "request": x[0], "expected": x[1], "got": y[1]})
            if len(d) >= limit:
                break
    if len(a) != len(b):
        d.append({"length": [len(a), len(b)]})
    return d


def start(geth, spec, data, work, mode, ptm, name):
    n = GethProc(geth, spec, data, work, mode, ptm=ptm, name=name)
    if not n.ready(300):
        n.stop(kill=True)
        raise RuntimeError(f"{name}: node did not become ready (log {n.log})")
    return n


def extend(node, spec, n_blocks):
    k = keys()
    rpc = node.rpc()
    H0 = int(rpc.call("eth_blockNumber"), 16)
    frm = k["nodes"][1]["address"]
    sent = []
    deadline = time.time() + 600
    i = 0
    while int(rpc.call("eth_blockNumber"), 16) < H0 + n_blocks and time.time() < deadline:
        sent.append(rpc.call("personal_sendTransaction", {"from": frm, "to": k["senders"][1]["address"], "value": hex(7 + i),
                                                           "gas": "0x5208", "gasPrice": "0x0"}, PASSWORD))
        priv = spec.get("facts", {}).get("private")
        if priv and i % 3 == 0:
            c = priv["contracts"][0]
            args = {"from": frm, "to": c, "data": "0x01", "gas": "0x40000", "gasPrice": "0x0", "privateFor": [PTM_KEYS[2] if not spec.get("mps") else PTM_KEYS[1]]}
            if spec.get("mps"):
                args["privateFrom"] = PTM_KEYS[0]
            sent.append(node.rpc(psi_path_for_key(spec, PTM_KEYS[0])).call("personal_sendTransaction", args, PASSWORD))
        i += 1
        time.sleep(0.3 if spec["engine"] == "raft" else 1.0)
    # every sent tx must be mined with status 1 (otherwise empty blocks would satisfy "head grew")
    end = time.time() + 180
    receipts = {}
    while time.time() < end:
        for h in sent:
            if receipts.get(h) is None:
                receipts[h] = rpc.call("eth_getTransactionReceipt", h)
        if all(receipts.get(h) is not None for h in sent):
            break
        time.sleep(0.5)
    node.sent_ok = bool(sent) and all(receipts.get(h) and receipts[h].get("status") == "0x1" for h in sent)
    return H0, int(rpc.call("eth_blockNumber"), 16), sent


def head_hash(geth, spec, data, work, tag, ptm, number):
    n = start(geth, spec, data, os.path.join(work, tag), "static", ptm, tag)
    try:
        b = n.rpc().call("eth_getBlockByNumber", hex(number), False)
        r = b and {"hash": b["hash"], "stateRoot": b["stateRoot"]}
        priv = spec.get("facts", {}).get("private")
        if r and priv:
            # the block hash does not cover private state: compare the private storage roots too
            k = keys()
            n1 = "0x" + k["nodes"][1]["address"][2:].lower().rjust(64, "0")
            r["private"] = {}
            for path in (["/?PSI=PS1", "/?PSI=PS2"] if spec.get("mps") else ["/"]):
                for c in priv["contracts"]:
                    r["private"][c + path] = [call(n.http, "eth_storageRoot", [c, hex(number)], path),
                                              call(n.http, "eth_getStorageAt", [c, n1, hex(number)], path)]
        return r
    finally:
        n.stop()


def reexec(ogeth, spec, copy, work, data_ext, h0, h1, ptm_for):
    r = {"from": h0 + 1, "to": h1}
    if h1 <= h0:
        r["same_hash"] = False
        r["error"] = "nothing to re-execute"
        return r
    exp = os.path.join(work, "reexec.rlp")
    rootR, dataR = copy("R")
    ptm = ptm_for(os.path.dirname(data_ext), "R")   # the PTM store as extended by the candidate
    ptmflags = ["--ptm.url", ptm.url(), "--ptm.timeout", "5"] if ptm else []
    try:
        # an MPS chain cannot even be opened for export without an MPS-capable PTM
        rc, o = run([ogeth, "--datadir", data_ext, "--ipcdisable"] + ptmflags + ["export", exp, str(h0 + 1), str(h1)], spec)
        r["export_exit"], r["export_tail"] = rc, o[-300:]
        cmd = [ogeth, "--datadir", dataR, "--ipcdisable", "--nodiscover", "--nat", "none"]
        cmd += spec.get("flags", [])
        rc, o = run(cmd + ptmflags + ["import", exp], spec)
        r["import_exit"], r["import_tail"] = rc, o[-500:]
        want = head_hash(ogeth, spec, data_ext, work, "R-ext", ptm, h1)
        got = head_hash(ogeth, spec, dataR, work, "R-imp", ptm, h1)
    finally:
        if ptm:
            ptm.stop()
        shutil.rmtree(rootR, ignore_errors=True)
    r.update(candidate_block=want, reimported_block=got, same_hash=bool(rc == 0 and want and got and want == got))
    return r


def dbversion(oracle_geth, spec, data):
    rc, out = run([oracle_geth, "--datadir", data, "--ipcdisable", "db", "get", DBVERSION_KEY], spec)
    return [l for l in out.splitlines() if l.startswith("key ")]


def main():
    ap = argparse.ArgumentParser()
    ap.add_argument("--id", required=True)
    ap.add_argument("--candidate", required=True)
    ap.add_argument("--oracle", default=None)
    ap.add_argument("--out")
    ap.add_argument("--record-expected", action="store_true")
    ap.add_argument("--keep", action="store_true")
    a = ap.parse_args()
    spec = json.load(open(os.path.join(HERE, "specs", a.id + ".json")))
    oracle = a.oracle or (GO_RAFTLO if spec.get("raftlo") else GO)
    ogeth, cgeth = os.path.join(oracle, "geth"), os.path.join(a.candidate, "geth")
    arch = os.path.join(ARCHIVES, a.id + ".tar.gz")
    want = {l.split()[1]: l.split()[0] for l in open(os.path.join(HERE, "ARCHIVES.sha256")) if l.strip() and not l.startswith("#")}
    res = {"id": a.id, "candidate": a.candidate, "oracle": oracle, "phases": {}, "pass": False}
    got = sha256_file(arch)
    if got != want.get(a.id + ".tar.gz"):
        res["error"] = f"archive sha256 {got} != recorded {want.get(a.id + '.tar.gz')}"
        print(json.dumps(res, indent=1))
        sys.exit(1)
    work = os.path.join(WORK, "check", f"{a.id}-{os.getpid()}-{int(time.time() * 1000)}")
    os.makedirs(work)
    ph = res["phases"]

    def copy(tag):
        root = extract(arch, os.path.join(work, tag))
        return root, os.path.join(root, "data")

    def ptm_for(root, tag):
        if not spec.get("ptm"):
            return None
        return PTM(os.path.join(root, "ptm.json"), os.path.join(work, f"ptm-{tag}.log"), mps=spec.get("mps", False))

    def static_script(geth, root, data, tag, lo=0):
        ptm = ptm_for(root, tag)
        try:
            n = start(geth, spec, data, os.path.join(work, tag), "static", ptm, tag)
            try:
                H, out = rpc_script(n.http, spec, lo)
            finally:
                rc = n.stop()
        finally:
            if ptm:
                ptm.stop()
        return H, out, rc

    locks = fixed_port_locks(spec)
    locks.__enter__()
    try:
        # A: oracle reference
        rootA, dataA = copy("A")
        HA, outA, rcA = static_script(ogeth, rootA, dataA, "A")
        ph["A"] = {"head": HA, "answers": len(outA), "stop_exit": rcA}
        exp_path = os.path.join(HERE, "expected", a.id + ".json")
        tally = error_tally(outA)
        ph["A"]["error_tally"] = tally
        if a.record_expected:
            problems = expected_problems(spec, outA)
            if problems:
                raise AssertionError(f"oracle answers fail the anti-vacuity rules: {problems[:10]}")
            os.makedirs(os.path.dirname(exp_path), exist_ok=True)
            json.dump({"head": HA, "answers": outA, "error_tally": tally}, open(exp_path, "w"), indent=0, sort_keys=True)
        else:
            exp = json.load(open(exp_path))
            ph["A"]["equals_committed_expected"] = exp["answers"] == outA and exp["head"] == HA
            if not ph["A"]["equals_committed_expected"]:
                ph["A"]["diff_vs_committed"] = diff(exp["answers"], outA)
        shutil.rmtree(rootA)
        # B: candidate, as-is
        rootV, dataV = copy("V")
        dbv0 = dbversion(ogeth, spec, dataV)   # read on its own copy; copy B is first opened by the candidate
        shutil.rmtree(rootV)
        rootB, dataB = copy("B")
        HB, outB, rcB = static_script(cgeth, rootB, dataB, "B")
        dv = diff(outA, outB)
        ph["B"] = {"head": HB, "same_head": HB == HA, "answers_equal": not dv, "diff": dv, "stop_exit": rcB,
                   "dbversion_unchanged": dbversion(ogeth, spec, dataB) == dbv0}
        # B': candidate without the clean-cache journal
        rootB2, dataB2 = copy("B2")
        tc = os.path.join(dataB2, "geth", "triecache")
        if os.path.exists(tc):
            shutil.rmtree(tc) if os.path.isdir(tc) else os.remove(tc)
        HB2, outB2, _ = static_script(cgeth, rootB2, dataB2, "B2")
        dv2 = diff(outA, outB2)
        ph["B2_no_triecache"] = {"same_head": HB2 == HA, "answers_equal": not dv2, "diff": dv2}
        shutil.rmtree(rootB2)
        # C: candidate extends
        ptm = ptm_for(rootB, "C")
        try:
            n = start(cgeth, spec, dataB, os.path.join(work, "C"), "mine", ptm, "C")
            try:
                h0, h1, sent = extend(n, spec, 10)
                sent_ok_C = n.sent_ok
                jtx = spec.get("facts", {}).get("local_txs") or []
                if jtx:
                    # D10: the txs reloaded from transactions.rlp must be mined: nonces 0-2 at once,
                    # and the queued nonce 5 once extend()'s own txs from the same account fill 3-4
                    rc_ = [n.rpc().call("eth_getTransactionReceipt", h) for h in jtx]
                    journal_ok = all(r is not None for r in rc_)
                else:
                    journal_ok = True
            finally:
                rcC = n.stop()
        finally:
            if ptm:
                ptm.stop()
        ph["C"] = {"from": h0, "to": h1, "txs": len(sent), "extended_10": h1 >= h0 + 10 or (spec["engine"] == "raft" and h1 >= h0 + 5),
                   "all_txs_mined_status1": sent_ok_C,
                   "journal_txs_mined": journal_ok,
                   "stop_exit": rcC}
        # C2: candidate static reread
        HC2, outC2, _ = static_script(cgeth, rootB, dataB, "C2")
        # D: oracle reads the candidate-written datadir
        d = {}
        if "--snapshot=false" not in spec.get("flags", []):
            rc, o = run([ogeth, "--datadir", dataB, "--ipcdisable", "snapshot", "verify-state"], spec)
            d["verify_state_exit"], d["verify_state_tail"] = rc, o[-300:]
        rc, o = run([ogeth, "--datadir", dataB, "--ipcdisable", "snapshot", "traverse-state"], spec)
        d["traverse_state_exit"], d["traverse_state_tail"] = rc, o[-300:]
        HD, outD, _ = static_script(ogeth, rootB, dataB, "D")
        dd = diff(outC2, outD)
        d.update(head=HD, same_head_as_candidate=HD == HC2, answers_equal_candidate=not dd, diff=dd)
        # D-reexec: Go re-executes the candidate's new blocks on a fresh copy of the Go datadir and
        # must arrive at the same head hash (catches a self-consistent but wrong state root).
        d["reexec"] = reexec(ogeth, spec, copy, work, dataB, HA, HD, ptm_for)   # from the archive head
        ph["D"] = d
        # E: oracle continues producing blocks on the candidate-written datadir
        ptm = ptm_for(rootB, "E")
        try:
            n = start(ogeth, spec, dataB, os.path.join(work, "E"), "mine", ptm, "E")
            try:
                e0, e1, _ = extend(n, spec, 5)
                sent_ok_E = n.sent_ok
            finally:
                n.stop()
        finally:
            if ptm:
                ptm.stop()
        ph["E"] = {"from": e0, "to": e1, "extended_5": e1 >= e0 + 5 or (spec["engine"] == "raft" and e1 > e0),
                   "all_txs_mined_status1": sent_ok_E}
        ok = (ph["B"]["same_head"] and ph["B"]["answers_equal"] and ph["B"]["dbversion_unchanged"]
              and ph["B"]["stop_exit"] == 0 and ph["C"]["stop_exit"] == 0
              and ph["C"]["all_txs_mined_status1"] and ph["E"]["all_txs_mined_status1"]
              and ph["B2_no_triecache"]["answers_equal"] and ph["B2_no_triecache"]["same_head"]
              and ph["C"]["extended_10"] and ph["C"]["journal_txs_mined"] and ph["D"]["same_head_as_candidate"] and ph["D"]["answers_equal_candidate"]
              and ph["D"]["reexec"]["same_hash"]
              and ph["D"]["traverse_state_exit"] == 0 and ph["D"].get("verify_state_exit", 0) == 0 and ph["E"]["extended_5"]
              and ph["A"].get("equals_committed_expected", True))
        res["pass"] = bool(ok)
    except Exception as e:
        import traceback
        res["error"] = traceback.format_exc()[-3000:]
    finally:
        locks.__exit__(None, None, None)
    if not a.keep:
        shutil.rmtree(work, ignore_errors=True)
    else:
        res["work"] = work
    s = json.dumps(res, indent=1, sort_keys=True)
    if a.out:
        open(a.out, "w").write(s)
    print(s[:6000])
    sys.exit(0 if res["pass"] else 1)


if __name__ == "__main__":
    main()
