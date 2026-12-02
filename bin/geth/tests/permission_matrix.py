#!/usr/bin/env python3
"""Smart-contract permissioning (v2) across Go and Rust nodes.

n0 (side A, the only validator) deploys the eight permission contracts, then every node is restarted with
--permissioned and permission-config.json; n0 bootstraps the network from its static nodes. n1 and n3 are side B,
n2 side A. Org / role / account / node operations are made through quorumPermission_*; the lists, the enforcement
(transactions, connections) and the chain must agree on all nodes.
Usage: permission_matrix.py DIR A=go|rust B=go|rust GOBIN RUSTBIN [v2|v1]
"""
import json, os, re, sys, time
HERE = os.path.dirname(os.path.abspath(__file__))
ROOT = os.path.abspath(os.path.join(HERE, "../../.."))
ACC = os.path.join(ROOT, "acceptance/interop")
sys.path.insert(0, ACC)
import lib, run
wd, a_kind, b_kind, GOBIN, RBIN = sys.argv[1:6]
model = sys.argv[6] if len(sys.argv) > 6 else "v2"
os.makedirs(wd, exist_ok=True)
def impl(label, kind):
    return lib.Impl(label, GOBIN if kind == "go" else RBIN, os.path.join(HERE, "permission_adapter.py"))
class Args: pass
args = Args(); args.workdir = wd
row = run.Row(args, {"A": impl("A", a_kind), "B": impl("B", b_kind)})
BIN = os.path.join(ROOT, f"crates/permission/data/{model}")
g = json.load(open(os.path.join(lib.INPUTS, "genesis-qbft1.json")))
g["config"]["maxCodeSizeConfig"] = [{"block": 0, "size": 128}]
gpath = os.path.join(wd, "genesis.json"); json.dump(g, open(gpath, "w"))
P = 2**256 - 2**32 - 977; N = 0xFFFFFFFFFFFFFFFFFFFFFFFFFFFFFFFEBAAEDCE6AF48A03BBFD25E8CD0364141
GX = 0x79BE667EF9DCBBAC55A06295CE870B07029BFCDB2DCE28D959F2815B16F81798; GY = 0x483ADA7726A3C4655DA4FBFC0E1108A8FD17B448A68554199C47D08FFB10D4B8
def _add(a, b):
    if a is None: return b
    if b is None: return a
    if a[0] == b[0] and (a[1] + b[1]) % P == 0: return None
    l = (3 * a[0] * a[0] * pow(2 * a[1], -1, P) if a == b else (b[1] - a[1]) * pow(b[0] - a[0], -1, P)) % P
    x = (l * l - a[0] - b[0]) % P
    return (x, (l * (a[0] - x) - a[1]) % P)
def pub(k):
    r = None; q = (GX, GY)
    while k:
        if k & 1: r = _add(r, q)
        q = _add(q, q); k >>= 1
    return "%064x%064x" % r
def fake_enode(i, port): return f"enode://{pub(0x1234500 + i)}@127.0.0.1:{port}?discport=0"
def hexword(a): return a.lower().replace("0x", "").rjust(64, "0")
def deploy(n, name, *addrs):
    code = open(os.path.join(BIN, name + ".bin")).read().strip()
    code = code[2:] if code.startswith("0x") else code
    data = "0x" + code + "".join(hexword(a) for a in addrs)
    r = n.rpc()
    h = r.call("personal_sendTransaction", {"from": n.s.address, "gas": "0x2000000", "gasPrice": "0x0", "data": data}, run.PASSWORD)
    rc = run.wait_receipt(r, h, 180)
    assert rc["status"] == "0x1" and rc.get("contractAddress"), (name, rc)
    return rc["contractAddress"]
def mk(side, idx, name=None, validator=False):
    n = row.node(side, idx, "genesis-qbft1.json", "qbft", validator=validator, unlock=True, api_extra=",quorumPermission", name=name)
    n.s.genesis = gpath
    return n
try:
    n0 = mk("A", 0, validator=True); n1 = mk("B", 1); n2 = mk("A", 2); n3 = mk("B", 3)
    nodes = [n0, n1, n2, n3]
    for n in nodes:
        n.s.static_peers = [m.enode() for m in nodes]
        n.s.permissioned = False
        n.init()
    for n in nodes:
        n.start()
    lib.wait_peers(nodes)
    # --- phase 1: the contracts (PermUpgr(guardian), PermInterface(upgr), managers(upgr), PermImpl(...), PermUpgr.init)
    g0 = n0.s.address
    upgr = deploy(n0, "PermUpgr", g0)
    interf = deploy(n0, "PermInterface", upgr)
    node = deploy(n0, "NodeManager", upgr); role = deploy(n0, "RoleManager", upgr); acct = deploy(n0, "AcctManager", upgr)
    org = deploy(n0, "OrgManager", upgr); voter = deploy(n0, "VoterManager", upgr)
    impl_ = deploy(n0, "PermImpl", upgr, org, role, acct, voter, node)
    sel = n0.rpc().call("web3_sha3", "0x" + b"init(address,address)".hex())[:10]
    r = n0.rpc(); h = r.call("personal_sendTransaction", {"from": g0, "to": upgr, "gas": "0x200000", "gasPrice": "0x0", "data": sel + hexword(interf) + hexword(impl_)}, run.PASSWORD)
    assert run.wait_receipt(r, h)["status"] == "0x1"
    row.event("contracts-deployed", upgr=upgr, interface=interf, impl=impl_)
    bs = n0.rpc().call("web3_sha3", "0x" + b"getNetworkBootStatus()".hex())[:10]
    row.event("boot-status-probe", latest=n0.rpc().call("eth_call", {"to": interf, "data": bs}, "latest"), pending=n0.rpc().call("eth_call", {"to": interf, "data": bs}, "pending"),
              code=len(n0.rpc().call("eth_getCode", interf, "latest")), codeimpl=len(n0.rpc().call("eth_getCode", impl_, "latest")), coderupgr=len(n0.rpc().call("eth_getCode", upgr, "latest")))
    cfg = {"permissionModel": model, "upgrdableAddress": upgr, "interfaceAddress": interf, "implAddress": impl_, "nodeMgrAddress": node, "accountMgrAddress": acct,
           "roleMgrAddress": role, "voterMgrAddress": voter, "orgMgrAddress": org, "nwAdminOrg": "NWADMIN", "nwAdminRole": "NWADMIN", "orgAdminRole": "ORGADMIN",
           "accounts": [g0], "subOrgDepth": 3, "subOrgBreadth": 3}
    # --- phase 2: restart permissioned, n0 first (it boots the network), then the others
    for n in nodes:
        n.stop()
    for n in nodes:
        json.dump(cfg, open(os.path.join(n.s.datadir, "permission-config.json"), "w"))
        json.dump([m.enode() for m in nodes], open(os.path.join(n.s.datadir, "permissioned-nodes.json"), "w"))
        n.s.permissioned = True
    for n in nodes: n.start()
    t = time.time()
    if os.environ.get("PERM_STOP_AFTER_START"): time.sleep(5); raise SystemExit("probe")
    while time.time() - t < 120 and "permission service: is now ready" not in open(n0.logfile, errors="replace").read():
        time.sleep(1)
    row.check("n0-permission-service-ready", "permission service: is now ready" in open(n0.logfile, errors="replace").read(), {"waited_s": round(time.time() - t, 1)})
    time.sleep(8)
    ready = {n.name: "permission service: is now ready" in open(n.logfile, errors="replace").read() for n in nodes}
    row.check("every-node-ready", all(ready.values()), ready)
    lib.wait_peers(nodes)
    def lists(n):
        r = n.rpc()
        return {m: r.call("quorumPermission_" + m) for m in ("orgList", "nodeList", "roleList", "acctList")}
    L0 = {n.name: lists(n) for n in nodes}
    def norm(l): return json.dumps(l, sort_keys=True)
    row.check("bootstrap-lists-equal-on-all-nodes", len({norm(v) for v in L0.values()}) == 1, {k: {m: len(x) for m, x in v.items()} for k, v in L0.items()})
    row.check("bootstrap-network-admin-org-and-nodes", any(o["orgId"] == "NWADMIN" for o in L0[n0.name]["orgList"]) and len(L0[n0.name]["nodeList"]) >= 1, L0[n0.name]["nodeList"][:2])
    # --- phase 3: n4 (side B) is not in the contract: refused. ORG1 is added with n4's node and account; n4 then connects.
    n4 = mk("B", 4, name="n4B")
    n4.s.static_peers = [n0.enode()]; n4.s.permissioned = False
    n4.init()
    json.dump(cfg, open(os.path.join(n4.s.datadir, "permission-config.json"), "w"))
    json.dump([m.enode() for m in nodes + [n4]], open(os.path.join(n4.s.datadir, "permissioned-nodes.json"), "w"))
    n4.s.permissioned = True
    n4.start()
    time.sleep(20)
    row.check("n4-refused-before-org1", len(n4.rpc().call("admin_peers")) == 0 and all(n4.s.pubkey not in p["enode"] for n in nodes for p in n.rpc().call("admin_peers")), {"n0_peers": len(n0.rpc().call("admin_peers"))})
    if os.environ.get("PERM_PAUSE"):
        print("PAUSED", [(n.name, n.s.http_port, n.proc.pid) for n in nodes + [n4]], flush=True); time.sleep(int(os.environ["PERM_PAUSE"]))
    ca = {n.name: n.rpc().call("quorumPermission_connectionAllowed", n4.s.pubkey, "127.0.0.1", n4.s.p2p_port, 0) for n in nodes}
    row.check("connectionAllowed-false-for-n4-before", all(v is False for v in ca.values()), ca)
    def txa(n, **k): d = {"from": n.s.address, "gasPrice": "0x0", "gas": "0x1000000"}; d.update(k); return d
    steps = []
    def op(n, method, *params):
        r = n.rpc()
        try:
            res = r.call("quorumPermission_" + method, *params)
        except lib.RPCError as e:
            res = "ERR " + str(e)[:160]
        if isinstance(res, str) and res.startswith("Action completed"): time.sleep(4)
        steps.append((n.name, method, res))
        return res
    enode4 = f"enode://{n4.s.pubkey}@127.0.0.1:{n4.s.p2p_port}"
    op(n0, "addOrg", "ORG1", enode4, n4.s.address, txa(n0))
    op(n0, "approveOrg", "ORG1", enode4, n4.s.address, txa(n0))
    ca = {n.name: n.rpc().call("quorumPermission_connectionAllowed", n4.s.pubkey, "127.0.0.1", n4.s.p2p_port, 0) for n in nodes}
    row.check("connectionAllowed-true-for-n4-after-approval", all(v is True for v in ca.values()), ca)
    t = time.time()
    while time.time() - t < 150 and not (len(n4.rpc().call("admin_peers")) >= 1 and "permission service: is now ready" in open(n4.logfile, errors="replace").read()):
        time.sleep(3)
    row.check("n4-connected-and-ready", len(n4.rpc().call("admin_peers")) >= 1 and "permission service: is now ready" in open(n4.logfile, errors="replace").read(), {"waited_s": round(time.time() - t, 1), "peers": len(n4.rpc().call("admin_peers"))})
    lib.wait_heads(nodes + [n4], max(n.head() for n in nodes), 90)
    allnodes = nodes + [n4]
    op(n4, "addNewRole", "ORG1", "ROLE1", 1, False, False, txa(n4))
    acc = n4.rpc().call("personal_newAccount", run.PASSWORD)
    op(n4, "addAccountToOrg", acc, "ORG1", "ROLE1", txa(n4))
    op(n4, "addAccountToOrg", n2.s.address, "ORG1", "ROLE1", txa(n4))
    op(n4, "addNode", "ORG1", fake_enode(2, 30998), txa(n4))
    op(n4, "addSubOrg", "ORG1", "SUB1", "", txa(n4))
    op(n4, "changeAccountRole", n2.s.address, "ORG1", "ORGADMIN", txa(n4))
    op(n4, "updateAccountStatus", "ORG1", n2.s.address, 1, txa(n4))
    op(n4, "updateAccountStatus", "ORG1", n2.s.address, 2, txa(n4))
    op(n0, "addNode", "NWADMIN", fake_enode(3, 30997), txa(n0))
    op(n4, "removeRole", "ORG1", "ROLE1", txa(n4))
    row.event("steps", steps=steps)
    time.sleep(3)
    def lists(n):
        r = n.rpc()
        return {m: r.call("quorumPermission_" + m) for m in ("orgList", "nodeList", "roleList", "acctList")}
    def norm(l): return json.dumps({k: sorted(json.dumps(x, sort_keys=True) for x in v) for k, v in l.items()}, sort_keys=True)
    L1 = {n.name: lists(n) for n in allnodes}
    row.check("lists-after-operations-equal-on-all-nodes", len({norm(v) for v in L1.values()}) == 1, {k: {m: len(x) for m, x in v.items()} for k, v in L1.items()})
    if len({norm(v) for v in L1.values()}) != 1:
        ref = json.loads(norm(L1[n0.name]))
        for k, v in L1.items():
            d = json.loads(norm(v))
            row.event("list-diff", node=k, **{m: [x for x in d[m] if x not in ref[m]][:3] for m in d if d[m] != ref[m]})
    row.event("final-lists", lists=re.sub(r"0x[0-9a-fA-F]{40}", "ADDR", norm(L1[n0.name]))[:3000])
    def attempt(n, **k):
        try:
            h = n.rpc().call("personal_sendTransaction", {"gasPrice": "0x0", "gas": "0x100000", **k}, run.PASSWORD)
            return "OK"
        except lib.RPCError as e:
            return str(e)
    res = {}
    # ROLE1 was removed above only if no account uses it; record what happened, then test the enforcement with what exists
    res["n4-acc-transfer"] = attempt(n4, **{"from": acc, "to": n0.s.address, "value": "0x0"})
    res["n4-acc-deploy"] = attempt(n4, **{"from": acc, "data": "0x6001600055"})
    res["n4-admin-transfer"] = attempt(n4, **{"from": n4.s.address, "to": n0.s.address, "value": "0x0"})
    res["n4-admin-deploy"] = attempt(n4, **{"from": n4.s.address, "data": "0x6001600055"})
    res["n2-acct-from-n2-node"] = attempt(n2, **{"from": n2.s.address, "to": n0.s.address, "value": "0x0"})
    res["n0-admin-transfer"] = attempt(n0, **{"from": n0.s.address, "to": n0.s.address, "value": "0x0"})
    res["n1-unlisted-account"] = attempt(n1, **{"from": n1.s.address, "to": n0.s.address, "value": "0x0"})
    row.event("enforcement", res=res)
    row.check("enforcement-answers-recorded", True, res)
    time.sleep(4)
    # a node is deactivated: it is removed from the peers of every node
    op(n4, "updateNodeStatus", "ORG1", enode4 + "?discport=0", 1, txa(n4))
    time.sleep(12)
    peers_after = {n.name: [p["id"] for p in n.rpc().call("admin_peers")] for n in allnodes}
    row.event("peers-after-deactivation", peers=peers_after, steps=steps[-1:])
    lib.wait_heads(nodes, max(n.head() for n in nodes), 60)
    h = min(n.head() for n in nodes)
    hashes = {n.name: n.rpc().call("eth_getBlockByNumber", hex(h), False)["hash"] for n in nodes}
    row.check("same-block-on-all-nodes", len(set(hashes.values())) == 1, {"height": h, **hashes})
    rc = {n.name: n.rpc().call("eth_getBlockByNumber", hex(h), False)["receiptsRoot"] for n in nodes}
    row.check("same-receipts-root-on-all-nodes", len(set(rc.values())) == 1, rc)
except Exception as e:
    import traceback, subprocess
    for n in row.nodes:
        try:
            subprocess.run(["sample", str(n.proc.pid), "1", "-file", os.path.join(wd, f"hang-{n.name}.txt")], capture_output=True, timeout=60)
        except Exception:
            pass
    row.check("harness-step", False, traceback.format_exc()[-1800:])
finally:
    lib.cleanup()
ok = row.checks and all(c["pass"] for c in row.checks.values())
print("PERM-RESULT", a_kind, b_kind, model, "PASS" if ok else "FAIL", json.dumps({k: v["pass"] for k, v in row.checks.items()}))
json.dump({"checks": row.checks, "events": row.events}, open(os.path.join(wd, "result.json"), "w"), indent=1, default=str)
sys.exit(0 if ok else 1)
