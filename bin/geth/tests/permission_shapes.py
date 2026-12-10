#!/usr/bin/env python3
"""permission-config.json shapes against the Go binary and the Rust binary: exit code and the log lines about the permission service."""
import json, os, re, shutil, subprocess, sys, time, tempfile
GO, RS = sys.argv[1], sys.argv[2]   # usage: permission_shapes.py GOBIN RUSTBIN [shape-name ...]
ONLY = sys.argv[3:]
GEN = os.path.join(os.path.dirname(os.path.abspath(__file__)), "fixtures/owner-genesis.json")
Z = "0x" + "0" * 40
A = lambda n: "0x" + ("%040x" % n)
v2 = {"permissionModel": "v2", "upgrdableAddress": A(0x1001), "interfaceAddress": A(0x1002), "implAddress": A(0x1003), "nodeMgrAddress": A(0x1004), "accountMgrAddress": A(0x1005),
      "roleMgrAddress": A(0x1006), "voterMgrAddress": A(0x1007), "orgMgrAddress": A(0x1008), "nwAdminOrg": "NWADMIN", "nwAdminRole": "NWADMIN", "orgAdminRole": "ORGADMIN",
      "accounts": [A(0x2001)], "subOrgDepth": 3, "subOrgBreadth": 3}
def with_(**k):
    d = dict(v2); d.update(k); return d
SHAPES = {
 "missing-file": None,
 "empty-file": "",
 "not-json": "{not json",
 "empty-object": "{}",
 "valid-v2-no-contracts": json.dumps(v2),
 "valid-v1-no-contracts": json.dumps(with_(permissionModel="v1")) ,
 "model-unknown": json.dumps(with_(permissionModel="v3")),
 "zero-addresses": json.dumps(with_(upgrdableAddress=Z)),
 "missing-accounts": json.dumps({k: v for k, v in v2.items() if k != "accounts"}),
 "bad-address": json.dumps(with_(implAddress="0xzz")),
 "suborg-zero": json.dumps(with_(subOrgDepth=0, subOrgBreadth=0)),
}
def run(binp, name, text, flags):
    d = tempfile.mkdtemp(prefix="perm-shape-")
    env = dict(os.environ, PRIVATE_CONFIG="ignore")
    subprocess.run([binp, "--datadir", d, "init", GEN], env=env, capture_output=True)
    if text is not None:
        open(os.path.join(d, "permission-config.json"), "w").write(text)
    args = [binp, "--datadir", d, "--nodiscover", "--ipcdisable", "--networkid", "10", "--nat", "none", "--port", "0", "--verbosity", "3", "--nousb"] + flags
    p = subprocess.Popen(args, stdout=subprocess.PIPE, stderr=subprocess.STDOUT, env=env, text=True)
    t0 = time.time(); out = ""
    import threading
    buf = []
    th = threading.Thread(target=lambda: [buf.append(l) for l in p.stdout]); th.start()
    while time.time() - t0 < 12 and p.poll() is None:
        time.sleep(0.2)
    rc = p.poll()
    if rc is None:
        p.terminate()
        try: p.wait(10)
        except Exception: p.kill()
    th.join(5)
    lines = [re.sub(r"\[\d\d-\d\d\|[\d:.]+\]", "[T]", l.rstrip()) for l in buf]
    sel = [re.sub(d, "<DIR>", l) for l in lines if re.search(r"permission|Fatal|FATAL|ERROR|WARN", l, re.I) and "unclean" not in l.lower() and "Error reading" not in l and "plugins stopped" not in l and "nousb" not in l and "snapshot" not in l]
    shutil.rmtree(d, ignore_errors=True)
    return rc, sel
for flags in ([], ["--permissioned"]):
    print("=== flags", flags)
    for name, text in SHAPES.items():
        if ONLY and name not in ONLY:
            continue
        g = run(GO, name, text, flags); r = run(RS, name, text, flags)
        # Known difference: the contracts are not deployed and the node is stopped by SIGTERM while the service
        # still waits for the downloader (there are no peers); the calls that follow run on a stopping node,
        # Go answers them with the ABI error "attempting to unmarshall an empty string", this port with
        # "no contract code at given address". Both end in the same Fatal, exit 1; the reason text is not compared.
        tail = lambda x: re.sub(r"(network boot status +err=).*", r"\1<ERR>", re.sub(r"(populateInitPermissions failed:).*", r"\1 <ERR>", x))
        norm = lambda x: tail(re.sub(r"file=\S*permission-config.json", "file=PCJ", re.sub(r"invalid character '.'", "invalid character", re.sub(r'"', "", re.sub(r"\s+", " ", x)))))
        same = g[0] == r[0] and [norm(x) for x in g[1]] == [norm(x) for x in r[1]]
        print(f"--- {name}: go rc={g[0]} rust rc={r[0]} {'SAME' if same else 'DIFF'}")
        if not same:
            print("  go  :", *[x[:230] for x in g[1]], sep="\n        ")
            print("  rust:", *[x[:230] for x in r[1]], sep="\n        ")
