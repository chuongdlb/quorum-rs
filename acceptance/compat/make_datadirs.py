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
from lib import (ARCHIVES, WORK, GEN, GO, GO_RAFTLO, PASSWORD, PTM, PTM_KEYS, GethProc, RPC, archive, extract,  # noqa: E402
                 free_port, keys, psi_path_for_key, run)

HERE = os.path.dirname(os.path.abspath(__file__))
COUNTER_RUNTIME = "3660201460195733546001018033556000523360206000a1005b6000355460005260206000f3"
COUNTER_INIT = "0x" + "6026600c60003960266000f3" + COUNTER_RUNTIME
API_BASE = "admin,eth,net,web3,txpool,debug,personal"

SPECS = {
    # Quorum's default --immutabilitythreshold is 3,162,240 blocks (cmd/utils/flags.go), not
    # upstream's 90,000; an operator-set threshold is how a Quorum datadir gets ancients without
    # millions of blocks, and the candidate is started with the same flag.
    "D1-clique-freezer": {"engine": "clique", "genesis": "genesis-clique.json", "api": API_BASE + ",clique",
                          "flags": ["--immutabilitythreshold", "90000"],
                          "desc": "clique, 100,000 imported blocks + live sealing, ancients populated"},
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
    "D9-qbft-unclean": {"engine": "qbft", "genesis": "genesis-qbft1.json", "api": API_BASE + ",istanbul",
                        "flags": ["--snapshot=false"], "kill9": True,
                        "desc": "QBFT without snapshot, kill -9 under load: Go repairs to the last persisted trie"},
    "D9b-qbft-unclean-snap": {"engine": "qbft", "genesis": "genesis-qbft1.json", "api": API_BASE + ",istanbul", "flags": [],
                              "kill9": True,
                              "desc": "QBFT with the default snapshot, kill -9 under load: Go rewinds beyond the "
                                      "snapshot disk layer root (setHeadBeyondRoot), i.e. far below the last clean head"},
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


def send_presigned(rpc, n, rate=50.0, offset=0):
    txs = [json.loads(l) for l in open(os.path.join(GEN, "txs-w5.jsonl"))][offset:offset + n]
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


def wait_head(rpc, n, timeout=600):
    deadline = time.time() + timeout
    while time.time() < deadline:
        if int(rpc.call("eth_blockNumber"), 16) >= n:
            return
        time.sleep(0.5)
    raise AssertionError(f"head did not reach {n}")


# Head floor for produced chains: past the 128-block in-memory trie window of gcmode full and the
# 128-layer snapshot diff stack, so state at old heights really comes from disk (or is pruned).
HEAD_FLOOR = 140
SPREAD_RATE = 4.0   # txs/s on 1-second-period chains


def private_txs(node, frm, mps=False):
    """Private contract deployments and calls through personal_sendTransaction (node signs).
    On MPS each send goes to the PSI that owns its privateFrom key."""
    out = []
    rpc = node.rpc()

    def send(args):
        base = {"from": frm, "gas": "0x40000", "gasPrice": "0x0"}
        base.update(args)
        r = node.rpc(psi_path_for_key(node.spec, args.get("privateFrom", PTM_KEYS[0])))
        h = r.call("personal_sendTransaction", base, PASSWORD)
        # PP/PSV simulation runs against the latest *mined* state (sender nonce included), so each
        # private tx waits for its receipt before the next is simulated
        wait_receipts(r, [h])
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
    nodes = []

    def startnode(mode, name="build"):
        n = GethProc(geth, spec, data, root, mode, ptm=ptm, name=name)
        nodes.append(n)
        assert n.ready(), f"node did not start, see {n.log}"
        return n

    def imp(chain):
        rc, out = run([geth, "--datadir", data, "--ipcdisable", "--nodiscover", "--nat", "none", "import",
                       os.path.join(GEN, chain)], spec, timeout=7200)
        assert rc == 0, out[-2000:]

    try:
        if did == "D1-clique-freezer":
            imp("chain-freezer.gen.rlp")
            node = startnode("mine")
            # The freezer moves blocks older than 90,000 below head into ancients; it re-checks every
            # minute, so keep the node sealing long enough for at least two passes.
            time.sleep(150)
            facts["head"] = int(node.rpc().call("eth_blockNumber"), 16)
            facts["stop_exit"] = node.stop()
        elif did == "D10-keystore-txjournal":
            imp("chain-w4.gen.rlp")   # 3,000 blocks of history so the datadir is not genesis-only
            node = startnode("static")
            rpc = node.rpc()
            hs = []
            for nonce in (0, 1, 2, 5):   # 0..2 pending, 5 queued (nonce gap)
                hs.append(rpc.call("personal_sendTransaction", {"from": acct1, "to": k["senders"][0]["address"],
                                                                "value": hex(1000 + nonce), "gas": "0x5208", "gasPrice": "0x0",
                                                                "nonce": hex(nonce)}, PASSWORD))
            st = rpc.call("txpool_status")
            facts.update(txpool_status=st, local_txs=hs, head=int(rpc.call("eth_blockNumber"), 16))
            assert int(st["pending"], 16) == 3 and int(st["queued"], 16) == 1, st
            facts["stop_exit"] = node.stop()
            assert os.path.getsize(os.path.join(data, "geth", "transactions.rlp")) > 0
        elif spec.get("kill9"):
            # session 1: clean stop past the head floor, so a committed trie exists on disk.
            # With the snapshot on (D9b), Go's repair after the kill rewinds to the block whose
            # root is the snapshot disk layer; that layer only moves once the diff layers exceed
            # 4 MiB (core/state/snapshot aggregatorMemoryLimit), which a chain this small never
            # does, so D9b recovers to a block near genesis. D9 (no snapshot) recovers to the last
            # persisted trie instead and keeps its history.
            node = startnode("mine", "build1")
            rpc = node.rpc()
            txs = send_presigned(rpc, 600, rate=SPREAD_RATE)
            wait_receipts(rpc, [t["hash"] for t in txs[-10:]])
            wait_head(rpc, HEAD_FLOOR)
            facts["head_session1"] = int(rpc.call("eth_blockNumber"), 16)
            facts["stop_exit_session1"] = node.stop()
            # session 2: kill -9 in the middle of the load
            node = startnode("mine", "build2")
            rpc = node.rpc()
            send_presigned(rpc, 600, offset=600)
            facts["head_before_kill"] = int(rpc.call("eth_blockNumber"), 16)
            facts["kill_exit"] = node.stop(kill=True)
        else:
            node = startnode("mine")
            rpc = node.rpc()
            n = 1200 if spec["engine"] == "raft" else 600
            # BFT: spread the txs over ~150 one-second blocks, so state differs between the sampled
            # heights (H/4, H/2, 3H/4) instead of every tx landing in the first dozen blocks.
            txs = send_presigned(rpc, n, rate=50.0 if spec["engine"] == "raft" else SPREAD_RATE)
            wait_receipts(rpc, [t["hash"] for t in txs[-10:]])
            if spec.get("ptm"):
                facts["private"] = private_txs(node, acct1, mps=spec.get("mps", False))
            if spec["engine"] != "raft":
                wait_head(rpc, max(int(rpc.call("eth_blockNumber"), 16) + 10, HEAD_FLOOR))
            facts["head"] = int(rpc.call("eth_blockNumber"), 16)
            facts["stop_exit"] = node.stop()
    finally:
        for n in nodes:
            n.stop(kill=True, grace=0) if n.proc.poll() is None else None
        if ptm:
            ptm.stop()
    spec = dict(spec)
    spec["id"] = did
    spec["built_with"] = geth
    spec["facts"] = facts
    # the archive holds exactly what Go left behind; nothing opens `data` before it is archived
    json.dump(spec, open(os.path.join(root, "spec.json"), "w"), indent=1, sort_keys=True)
    for f in ("build.toml", "build.log", "build1.toml", "build1.log", "build2.toml", "build2.log", "pw.txt"):
        p = os.path.join(root, f)
        if os.path.exists(p):
            os.replace(p, os.path.join(workdir, did + "-" + f))
    path, sha = archive(root, did)
    shutil.rmtree(root)
    spec["invariants"] = invariants(did, spec, geth, path, workdir)
    return spec, path, sha


def freezer_items(data):
    idx = os.path.join(data, "geth", "chaindata", "ancient", "headers.cidx")
    return os.path.getsize(idx) // 6 - 1 if os.path.exists(idx) else 0


def invariants(did, spec, geth, archive_path, workdir):
    """Anti-vacuity assertions, run by the oracle on a throw-away extracted copy of the archive."""
    k = keys()
    f = {}
    root = extract(archive_path, os.path.join(workdir, did + "-inv"))
    data = os.path.join(root, "data")
    try:
        f["frozen_items"] = freezer_items(data)
        if did == "D1-clique-freezer":
            assert f["frozen_items"] > 10000, f"freezer holds {f['frozen_items']} blocks"
        g = os.path.join(data, "geth")
        f["files"] = sorted(os.listdir(g))
        if spec["engine"] == "raft":
            snaps = os.listdir(os.path.join(data, "raft-snap")) if os.path.isdir(os.path.join(data, "raft-snap")) else []
            wals = os.listdir(os.path.join(data, "raft-wal")) if os.path.isdir(os.path.join(data, "raft-wal")) else []
            f["raft_snap_files"], f["raft_wal_files"] = sorted(snaps), sorted(wals)
            assert any(s.endswith(".snap") for s in snaps), f"no raft snapshot: {snaps}"
            assert wals, "no raft WAL"
            assert os.path.isdir(os.path.join(data, "quorum-raft-state"))
        ks = os.listdir(os.path.join(data, "keystore"))
        f["keystore_files"] = len(ks)
        assert len(ks) == 2
        if spec.get("kill9"):
            rc, out = run([geth, "--datadir", data, "--ipcdisable", "db", "get", "0x" + b"unclean-shutdown".hex()], spec)
            f["unclean_marker"] = [l for l in out.splitlines() if l.startswith("key ")]
            assert f["unclean_marker"], "no unclean-shutdown marker"
        rc, out = run([geth, "--datadir", data, "--ipcdisable", "db", "get", "0x" + b"SnapshotRoot".hex()], spec)
        f["snapshot_root_key"] = [l for l in out.splitlines() if l.startswith("key ")]
        if "--snapshot=false" in spec.get("flags", []):
            assert not f["snapshot_root_key"], "snapshot root present although --snapshot=false"
        else:
            assert f["snapshot_root_key"], "no snapshot root although the snapshot is on"
        rc, out = run([geth, "--datadir", data, "--ipcdisable", "db", "inspect"], spec, timeout=3600)
        assert rc == 0, out[-2000:]
        f["db_inspect"] = [l for l in out.splitlines() if l.startswith("|") and "|" in l[1:]]
        # oracle static start on the copy: the head Go recovers, plus content assertions
        ptm = None
        if spec.get("ptm"):
            ptm = PTM(os.path.join(root, "ptm.json"), os.path.join(workdir, did + "-inv-ptm.log"), mps=spec.get("mps", False))
        node = GethProc(geth, spec, data, os.path.join(workdir, did + "-invnode"), "static", ptm=ptm, name="inv")
        try:
            assert node.ready(300), f"oracle did not start on the archive copy ({node.log})"
            rpc = node.rpc()
            H = int(rpc.call("eth_blockNumber"), 16)
            f["oracle_head"] = H
            facts = spec["facts"]
            if did == "D9-qbft-unclean":
                assert HEAD_FLOOR <= H <= facts["head_before_kill"], (H, facts)
                f["rewound"] = H < facts["head_before_kill"]
            elif did == "D9b-qbft-unclean-snap":
                # the point of D9b is the rewind itself; Go must have rewound below session 1's head
                assert 0 < H < facts["head_session1"], (H, facts)
                f["rewound"] = True
            elif did == "D10-keystore-txjournal":
                assert H >= 3000, H
                st = rpc.call("txpool_status")
                f["txpool_after_restart"] = st
                assert int(st["pending"], 16) == 3 and int(st["queued"], 16) == 1, st
            else:
                assert H == facts["head"], (H, facts["head"])
                assert H >= HEAD_FLOOR, H
            priv = facts.get("private")
            if priv:
                n1 = "0x" + k["nodes"][1]["address"][2:].lower().rjust(64, "0")
                for h in priv["deploy_txs"] + priv["call_txs"]:
                    r = node.rpc(psi_path_for_key(spec, PTM_KEYS[0])).call("eth_getTransactionReceipt", h)
                    if spec.get("mps") and r is None:
                        r = node.rpc(psi_path_for_key(spec, PTM_KEYS[1])).call("eth_getTransactionReceipt", h)
                    assert r and r["status"] == "0x1", (h, r)
                # where each private contract must (and must not) exist
                if spec.get("mps"):
                    where = [("/?PSI=PS1", "/?PSI=PS2"), ("/?PSI=PS1",), ("/?PSI=PS2",)]
                else:
                    where = [("/",)] * 3
                f["private_storage"] = {}
                for c, present in zip(priv["contracts"], where):
                    for path in ("/?PSI=PS1", "/?PSI=PS2") if spec.get("mps") else ("/",):
                        r = node.rpc(path)
                        code = r.call("eth_getCode", c, "latest")
                        slot = r.call("eth_getStorageAt", c, n1, "latest")
                        f["private_storage"][f"{c}{path}"] = [len(code), slot]
                        if path in present:
                            assert len(code) > 2 and int(slot, 16) == 3, (c, path, code[:20], slot)
                        else:
                            assert code == "0x", (c, path, "visible in a PSI that is not a party")
        finally:
            node.stop()
            if ptm:
                ptm.stop()
    finally:
        shutil.rmtree(root, ignore_errors=True)
    return f


def main():
    ap = argparse.ArgumentParser()
    ap.add_argument("--only", default="")
    ap.add_argument("--workdir", default=os.path.join(WORK, "build"))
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
        if os.path.exists(shafile):   # re-read: another builder process may have added entries
            for l in open(shafile):
                if l.strip() and not l.startswith("#"):
                    h, n = l.split()
                    shas.setdefault(n, h)
        shas[os.path.basename(path)] = sha
        with open(shafile, "w") as f:
            f.write("# sha256 of the Go-produced datadir archives in scratch/auditor/datadirs (make_datadirs.py)\n")
            for n in sorted(shas):
                f.write(f"{shas[n]}  {n}\n")
        print(f"{did}: {path} sha256={sha} ({time.time()-t0:.0f}s) facts={json.dumps(spec['facts'])[:300]} "
              f"oracle_head={spec['invariants'].get('oracle_head')} frozen={spec['invariants'].get('frozen_items')}", flush=True)


if __name__ == "__main__":
    main()
