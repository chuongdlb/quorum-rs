#!/usr/bin/env python3
"""Build the Go-produced datadirs of the backward-compatibility criterion (CRITERIA.md §2).

Usage: make_datadirs.py [--only D1,D2,...] [--workdir DIR]

Every datadir is produced by the Go oracle binaries (raft: the loopback-patched oracle, see
BASELINE.md) driving a real node, then archived as <scratch>/datadirs/<ID>.tar.gz with its
sha256 recorded in compat/ARCHIVES.sha256 and its spec in compat/specs/<ID>.json. Each archive
holds `data/` (the --datadir as Go left it), `ptm.json` (mock PTM store, private datadirs) and
`spec.json`. Anti-vacuity invariants are asserted before archiving (build fails otherwise).
"""
import argparse
import json
import os
import shutil
import subprocess
import sys
import time

sys.path.insert(0, os.path.dirname(os.path.abspath(__file__)))
from lib import (ARCHIVES, GEN, GO, GO_RAFTLO, PASSWORD, PTM, PTM_KEYS, GethProc, RPC, archive, free_port,  # noqa: E402
                 keys, run)

HERE = os.path.dirname(os.path.abspath(__file__))
COUNTER_RUNTIME = "3660201460195733546001018033556000523360206000a1005b6000355460005260206000f3"
COUNTER_INIT = "0x" + "6026600c60003960266000f3" + COUNTER_RUNTIME
API_BASE = "admin,eth,net,web3,txpool,debug,personal"

SPECS = {
    "D1-clique-freezer": {"engine": "clique", "genesis": "genesis-clique.json", "api": API_BASE + ",clique",
                          "flags": [], "desc": "clique, 100,000 imported blocks + live sealing, ancients populated"},
    "D2-qbft-full-snap": {"engine": "qbft", "genesis": "genesis-qbft1.json", "api": API_BASE + ",istanbul",
                          "flags": [], "desc": "single QBFT validator, gcmode full (default), snapshot enabled (default)"},
    "D3-ibft": {"engine": "ibft", "genesis": "genesis-ibft1.json", "api": API_BASE + ",istanbul", "flags": [],
                "desc": "single IBFT validator"},
    "D4-raft": {"engine": "raft", "genesis": "genesis-raft.json", "api": API_BASE + ",raft", "flags": [],
                "desc": "single raft node with WAL and >= 1 raft snapshot", "raftlo": True},
    "D5-private-pe": {"engine": "qbft", "genesis": "genesis-qbft1-private.json", "api": API_BASE + ",istanbul",
                      "flags": [], "ptm": True,
                      "desc": "QBFT + mock Tessera: private contracts with privacyFlag 0, 1 (PP), 3 (PSV) and calls"},
    "D6-mps": {"engine": "qbft", "genesis": "genesis-qbft1-mps.json", "api": API_BASE + ",istanbul", "flags": [],
               "ptm": True, "mps": True, "desc": "QBFT + isMPS with two resident private states"},
    "D7-qbft-archive": {"engine": "qbft", "genesis": "genesis-qbft1.json", "api": API_BASE + ",istanbul",
                        "flags": ["--gcmode", "archive"], "desc": "as D2 with --gcmode archive"},
    "D8-qbft-nosnap": {"engine": "qbft", "genesis": "genesis-qbft1.json", "api": API_BASE + ",istanbul",
                       "flags": ["--snapshot=false"], "desc": "as D2 with the snapshot disabled (state reads go through the trie)"},
    "D9-qbft-unclean": {"engine": "qbft", "genesis": "genesis-qbft1.json", "api": API_BASE + ",istanbul", "flags": [],
                        "kill9": True, "desc": "as D2, stopped with kill -9 under load"},
    "D10-keystore-txjournal": {"engine": "clique", "genesis": "genesis-clique.json", "api": API_BASE + ",clique",
                               "flags": [], "desc": "clique non-sealing node, 2 keystore accounts, local txs pending+queued in transactions.rlp"},
}


def init_datadir(geth, spec, data, account_keys):
    os.makedirs(os.path.join(data, "geth"), exist_ok=True)
    rc, out = run([geth, "--datadir", data, "init", os.path.join(GEN, spec["genesis"])])
    assert rc == 0, out[-1000:]
    shutil.copy(os.path.join(GEN, "nodekey-0"), os.path.join(data, "geth", "nodekey"))
    tmp = os.path.join(data, "..", "keyimport")
    os.makedirs(tmp, exist_ok=True)
    pw = os.path.join(tmp, "pw")
    open(pw, "w").write(PASSWORD + "\n")
    for i, hexkey in enumerate(account_keys):
        kf = os.path.join(tmp, f"k{i}")
        open(kf, "w").write(hexkey)
        rc, out = run([geth, "--datadir", data, "account", "import", "--password", pw, kf])
        assert rc == 0, out[-1000:]
    shutil.rmtree(tmp)


def send_presigned(rpc, n, rate=50.0):
    txs = [json.loads(l) for l in open(os.path.join(GEN, "txs-w5.jsonl"))][:n]
    nxt = time.time()
    for t in txs:
        d = nxt - time.time()
        if d > 0:
            time.sleep(d)
        nxt += 1.0 / rate
        r = rpc.call_raw("eth_sendRawTransaction", [t["raw"]])
        assert "error" not in r, r
    return txs


def wait_receipts(rpc, hashes, timeout=300):
    deadline = time.time() + timeout
    pend = list(hashes)
    while pend and time.time() < deadline:
        pend = [h for h in pend if rpc.call("eth_getTransactionReceipt", h) is None]
        if pend:
            time.sleep(0.5)
    assert not pend, f"{len(pend)} txs not mined"


def wait_head(rpc, n, timeout=300):
    deadline = time.time() + timeout
    while time.time() < deadline:
        if int(rpc.call("eth_blockNumber"), 16) >= n:
            return
        time.sleep(0.5)
    raise AssertionError(f"head did not reach {n}")


def private_txs(rpc, frm, mps=False):
    """Private contract deployments and calls through personal_sendTransaction (node signs)."""
    out = []

    def send(args):
        base = {"from": frm, "gas": "0x40000", "gasPrice": "0x0"}
        base.update(args)
        h = rpc.call("personal_sendTransaction", base, PASSWORD)
        out.append(h)
        return h

    if not mps:
        for flag in (0, 1, 3):
            send({"data": COUNTER_INIT, "privateFor": [PTM_KEYS[2]], "privacyFlag": flag})
    else:
        send({"data": COUNTER_INIT, "privateFrom": PTM_KEYS[0], "privateFor": [PTM_KEYS[1]]})   # both PSIs
        send({"data": COUNTER_INIT, "privateFrom": PTM_KEYS[0], "privateFor": [PTM_KEYS[2]]})   # PS1 only
        send({"data": COUNTER_INIT, "privateFrom": PTM_KEYS[1], "privateFor": [PTM_KEYS[2]]})   # PS2 only
    wait_receipts(rpc, out)
    contracts = []
    for h in out:
        r = rpc.call("eth_getTransactionReceipt", h)
        contracts.append(r["contractAddress"])
    calls = []
    for rnd in range(3):
        for i, c in enumerate(contracts):
            if not mps:
                flag = (0, 1, 3)[i]
                calls.append(send({"to": c, "data": "0x01", "privateFor": [PTM_KEYS[2]], "privacyFlag": flag}))
            else:
                frm_key, to_key = [(PTM_KEYS[0], PTM_KEYS[1]), (PTM_KEYS[0], PTM_KEYS[2]), (PTM_KEYS[1], PTM_KEYS[2])][i]
                calls.append(send({"to": c, "data": "0x01", "privateFrom": frm_key, "privateFor": [to_key]}))
    wait_receipts(rpc, calls)
    return {"deploy_txs": out, "call_txs": calls, "contracts": contracts}


def build(did, spec, workdir):
    k = keys()
    root = os.path.join(workdir, did)
    if os.path.exists(root):
        shutil.rmtree(root)
    data = os.path.join(root, "data")
    os.makedirs(data)
    geth = os.path.join(GO_RAFTLO if spec.get("raftlo") else GO, "geth")
    # keystore: node-0 (clique signer) and node-1 (used by the harness to send txs through personal_*)
    node_keys = [open(os.path.join(GEN, f"nodekey-{i}")).read().strip() for i in (0, 1)]
    init_datadir(geth, spec, data, node_keys)
    if spec["engine"] == "raft":
        spec["raftport"] = free_port()
        spec["p2pport"] = free_port()
        enode = f"enode://{k['nodes'][0]['pubkey']}@127.0.0.1:{spec['p2pport']}?discport=0&raftport={spec['raftport']}"
        json.dump([enode], open(os.path.join(data, "static-nodes.json"), "w"))
    facts = {}
    ptm = None
    if spec.get("ptm"):
        ptm = PTM(os.path.join(root, "ptm.json"), os.path.join(root, "ptm-build.log"), mps=spec.get("mps", False))
    acct1 = k["nodes"][1]["address"]
    try:
        if did == "D1-clique-freezer":
            rc, out = run([geth, "--datadir", data, "--ipcdisable", "--nodiscover", "--nat", "none", "import",
                           os.path.join(GEN, "chain-freezer.gen.rlp")], timeout=7200)
            assert rc == 0, out[-2000:]
            node = GethProc(geth, spec, data, root, "mine", name="build")
            assert node.ready()
            # The freezer moves blocks older than 90,000 below head into ancients; it re-checks every
            # minute, so keep the node sealing long enough for at least two passes.
            time.sleep(150)
            rpc = node.rpc()
            facts["head"] = int(rpc.call("eth_blockNumber"), 16)
            rc2 = node.stop()
            facts["stop_exit"] = rc2
        elif did == "D10-keystore-txjournal":
            node = GethProc(geth, spec, data, root, "static", name="build")
            assert node.ready()
            rpc = node.rpc()
            hs = []
            for nonce in (0, 1, 2, 5):   # 0..2 pending, 5 queued (nonce gap)
                hs.append(rpc.call("personal_sendTransaction", {"from": acct1, "to": k["senders"][0]["address"],
                                                                "value": hex(1000 + nonce), "gas": "0x5208", "gasPrice": "0x0",
                                                                "nonce": hex(nonce)}, PASSWORD))
            st = rpc.call("txpool_status")
            facts.update(txpool_status=st, local_txs=hs)
            assert int(st["pending"], 16) == 3 and int(st["queued"], 16) == 1, st
            facts["stop_exit"] = node.stop()
            assert os.path.getsize(os.path.join(data, "geth", "transactions.rlp")) > 0
        else:
            node = GethProc(geth, spec, data, root, "mine", ptm=ptm, name="build")
            assert node.ready()
            rpc = node.rpc()
            n = 1200 if spec["engine"] == "raft" else 600
            if did == "D9-qbft-unclean":
                # kill -9 in the middle of the load
                send_presigned(rpc, 900)
                facts["head_before_kill"] = int(rpc.call("eth_blockNumber"), 16)
                facts["kill_exit"] = node.stop(kill=True)
            else:
                txs = send_presigned(rpc, n)
                wait_receipts(rpc, [t["hash"] for t in txs[-10:]])
                if spec.get("ptm"):
                    facts["private"] = private_txs(rpc, acct1, mps=spec.get("mps", False))
                if spec["engine"] != "raft":
                    wait_head(rpc, int(rpc.call("eth_blockNumber"), 16) + 10)
                facts["head"] = int(rpc.call("eth_blockNumber"), 16)
                facts["stop_exit"] = node.stop()
    finally:
        if ptm:
            ptm.stop()
    facts.update(invariants(did, spec, geth, root, data))
    spec = dict(spec)
    spec["id"] = did
    spec["facts"] = facts
    spec["built_with"] = geth
    json.dump(spec, open(os.path.join(root, "spec.json"), "w"), indent=1, sort_keys=True)
    for f in ("build.toml", "build.log", "pw.txt"):
        p = os.path.join(root, f)
        if os.path.exists(p):
            os.replace(p, os.path.join(workdir, did + "-" + f))
    path, sha = archive(root, did)
    return spec, path, sha


def invariants(did, spec, geth, root, data):
    """Anti-vacuity assertions on what Go left on disk."""
    f = {}
    rc, out = run([geth, "--datadir", data, "--ipcdisable", "db", "inspect"], spec, timeout=3600)
    assert rc == 0, out[-2000:]
    anc = {}
    for line in out.splitlines():
        if "Ancient store" in line and "|" in line:
            cols = [c.strip() for c in line.strip().strip("|").split("|")]
            anc[cols[1]] = cols[2]
    f["db_inspect_ancient"] = anc
    rc, out = run([geth, "--datadir", data, "--ipcdisable", "db", "get", "0x4c617374426c6f636b"], spec)
    f["last_block_key"] = [l for l in out.splitlines() if l.startswith("key ")]
    g = os.path.join(data, "geth")
    f["files"] = sorted(os.listdir(g))
    if did == "D1-clique-freezer":
        bodies = anc.get("Bodies", "0.00 B")
        assert not bodies.startswith("0.00"), f"freezer empty: {anc}"
    if spec["engine"] == "raft":
        snaps = os.listdir(os.path.join(data, "raft-snap")) if os.path.isdir(os.path.join(data, "raft-snap")) else []
        wals = os.listdir(os.path.join(data, "raft-wal")) if os.path.isdir(os.path.join(data, "raft-wal")) else []
        f["raft_snap_files"], f["raft_wal_files"] = sorted(snaps), sorted(wals)
        assert any(s.endswith(".snap") for s in snaps), f"no raft snapshot: {snaps}"
        assert wals, "no raft WAL"
        assert os.path.isdir(os.path.join(data, "quorum-raft-state"))
    if did == "D9-qbft-unclean":
        rc, out = run([geth, "--datadir", data, "--ipcdisable", "db", "get", "0x" + b"unclean-shutdown".hex()], spec)
        f["unclean_marker"] = [l for l in out.splitlines() if l.startswith("key ")]
        assert f["unclean_marker"], "no unclean-shutdown marker"
    if spec.get("ptm"):
        st = json.load(open(os.path.join(root, "ptm.json")))
        f["ptm_entries"] = len(st["tx"])
        assert f["ptm_entries"] >= 12
    ks = os.listdir(os.path.join(data, "keystore"))
    f["keystore_files"] = len(ks)
    assert len(ks) == 2
    return f


def main():
    ap = argparse.ArgumentParser()
    ap.add_argument("--only", default="")
    ap.add_argument("--workdir", default=os.path.join(ARCHIVES, "build"))
    a = ap.parse_args()
    ids = [x for x in a.only.split(",") if x] or list(SPECS)
    os.makedirs(os.path.join(HERE, "specs"), exist_ok=True)
    shafile = os.path.join(HERE, "ARCHIVES.sha256")
    shas = {}
    if os.path.exists(shafile):
        for l in open(shafile):
            if l.strip() and not l.startswith("#"):
                h, n = l.split()
                shas[n] = h
    for did in ids:
        t0 = time.time()
        spec, path, sha = build(did, dict(SPECS[did]), a.workdir)
        json.dump(spec, open(os.path.join(HERE, "specs", did + ".json"), "w"), indent=1, sort_keys=True)
        shas[os.path.basename(path)] = sha
        with open(shafile, "w") as f:
            f.write("# sha256 of the Go-produced datadir archives in scratch/auditor/datadirs (make_datadirs.py)\n")
            for n in sorted(shas):
                f.write(f"{shas[n]}  {n}\n")
        print(f"{did}: {path} sha256={sha} ({time.time()-t0:.0f}s) facts={json.dumps(spec['facts'])[:300]}", flush=True)


if __name__ == "__main__":
    main()
