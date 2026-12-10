#!/usr/bin/env python3
"""`geth dumpconfig` and `--config`: the Go binary and the Rust binary side by side.

A  flag sets: the dump (stdout) of both binaries must be byte for byte the same.
A2 `dumpconfig <file>`: nothing on stdout, the file is the dump.
B  round trip: the dump of the Go binary read by both (`--config`), and the dump of the Rust binary read by both:
   the dumps they write again must be the same (so the same effective settings, as far as a dump shows them).
C  one setting at a time: every key of the default dump set to another value in a config file, read by both.
Usage: dumpconfig_matrix.py [A|A2|B|C]   env GO_GETH, RUST_GETH
"""
import json, os, re, shutil, subprocess, sys, tempfile

HERE = os.path.dirname(os.path.abspath(__file__))
GO = os.environ.get("GO_GETH", "/Users/henry/source/quorum-rs-toolchain/gobin/geth")
RS = os.environ.get("RUST_GETH", os.path.join(HERE, "../../../target-chain/debug/geth"))
ENV = dict(os.environ, PRIVATE_CONFIG="ignore")
ENODE = "enode://d860a01f9722d78051619d1e2351aba3f43f943f6f00718d1b9baa4101932a1f5011f16bb2b1bb35db20d6fe28fa0bf09636d26a87d31de9ec6203eeedb1f666@1.2.3.4:30303"
SETS = {
    "default": [],
    "cache": ["--networkid", "5", "--syncmode", "snap", "--gcmode", "archive", "--cache", "2048", "--cache.database", "50", "--cache.trie", "20", "--cache.gc", "30", "--cache.snapshot", "5", "--cache.noprefetch", "--txlookuplimit", "0", "--datadir", "/tmp/dd-b", "--cache.preimages"],
    "rpc": ["--http", "--http.addr", "0.0.0.0", "--http.port", "9000", "--http.corsdomain", "a,b", "--http.vhosts", "x,y", "--http.api", "eth,web3,admin", "--http.rpcprefix", "/rpc", "--ws", "--ws.addr", "1.2.3.4", "--ws.port", "9100", "--ws.origins", "o1", "--ws.api", "eth", "--ws.rpcprefix", "/ws", "--ipcpath", "my.ipc", "--allow-insecure-unlock", "--lightkdf", "--keystore", "/tmp/ks", "--rpc.allow-unprotected-txs", "--datadir", "/tmp/dd-c"],
    "p2p": ["--maxpeers", "7", "--maxpendpeers", "3", "--nodiscover", "--v5disc", "--port", "31000", "--nat", "extip:1.2.3.4", "--bootnodes", ENODE, "--netrestrict", "10.0.0.0/8", "--datadir", "/tmp/dd-d"],
    "nat-none": ["--nat", "none", "--datadir", "/tmp/dd-m"],
    "nat-upnp": ["--nat", "upnp", "--datadir", "/tmp/dd-n"],
    "nat-pmp": ["--nat", "pmp:1.2.3.4", "--datadir", "/tmp/dd-o"],
    "nat-extip6": ["--nat", "extip:2001:db8::1", "--datadir", "/tmp/dd-o6"],
    "bootnodes-empty": ["--bootnodes", "", "--datadir", "/tmp/dd-p"],
    "txpool": ["--txpool.locals", "0x1111111111111111111111111111111111111111,0xAbCdEf0123456789aBcDeF0123456789abcdef01", "--txpool.nolocals", "--txpool.journal", "j.rlp", "--txpool.rejournal", "2h", "--txpool.pricelimit", "3", "--txpool.pricebump", "20", "--txpool.accountslots", "5", "--txpool.globalslots", "100", "--txpool.accountqueue", "6", "--txpool.globalqueue", "200", "--txpool.lifetime", "5h", "--datadir", "/tmp/dd-e"],
    "miner": ["--miner.gasprice", "5", "--miner.gaslimit", "10", "--miner.gastarget", "20", "--miner.etherbase", "0xAbCdEf0123456789aBcDeF0123456789abcdef01", "--miner.extradata", "hi", "--miner.recommit", "5s", "--miner.noverify", "--miner.threads", "2", "--mine", "--allowedfutureblocktime", "5", "--datadir", "/tmp/dd-f"],
    "gpo": ["--gpo.blocks", "10", "--gpo.percentile", "30", "--gpo.maxprice", "1000", "--datadir", "/tmp/dd-g"],
    "quorum": ["--istanbul.requesttimeout", "5000", "--istanbul.blockperiod", "3", "--raft", "--raftport", "50500", "--raftlogdir", "/tmp/rl", "--raftblocktime", "100", "--permissioned", "--rpc.gascap", "1", "--rpc.txfeecap", "2.5", "--vm.calltimeout", "7", "--datadir", "/tmp/dd-h"],
    "metrics": ["--metrics", "--metrics.expensive", "--metrics.addr", "1.2.3.4", "--metrics.port", "7000", "--metrics.influxdb", "--metrics.influxdb.endpoint", "http://x:1", "--metrics.influxdb.database", "d", "--metrics.influxdb.username", "u", "--metrics.influxdb.password", "p", "--metrics.influxdb.tags", "a=b", "--datadir", "/tmp/dd-i"],
    "mainnet-id": ["--networkid", "1", "--datadir", "/tmp/dd-j"],
    "quorum2": ["--multitenancy", "--revertreason", "--privacymarker.enable", "--immutabilitythreshold", "5", "--emitcheckpoints", "--datadir", "/tmp/dd-k"],
    "ident": ["--identity", "my\"name\\x\té", "--datadir", "/tmp/dd-l"],
    "qlight-server": ["--qlight.server", "--qlight.server.p2p.port", "30399", "--qlight.server.p2p.maxpeers", "4", "--datadir", "/tmp/dd-qs"],
    "qlight-client": ["--qlight.client", "--qlight.client.serverNode", ENODE, "--qlight.client.serverNodeRPC", "http://127.0.0.1:1", "--datadir", "/tmp/dd-qc"],
}


def run(binary, args, cwd=None):
    r = subprocess.run([binary] + args, capture_output=True, env=ENV, stdin=subprocess.DEVNULL, cwd=cwd, timeout=120)
    return r.returncode, r.stdout.decode(errors="replace"), r.stderr.decode(errors="replace")


def diff(a, b):
    al, bl = a.splitlines(), b.splitlines()
    out = []
    for i in range(max(len(al), len(bl))):
        x = al[i] if i < len(al) else "<none>"
        y = bl[i] if i < len(bl) else "<none>"
        if x != y:
            out.append(f"    go  : {x[:200]}\n    rust: {y[:200]}")
        if len(out) >= 6:
            break
    return "\n".join(out)


def part_a():
    bad = 0
    for name, args in SETS.items():
        g = run(GO, args + ["dumpconfig"])
        r = run(RS, args + ["dumpconfig"])
        if g[0] != 0:
            print(f"SKIP  A/{name}  (go rc={g[0]}: {g[2][-100:].strip()})")
            continue
        if r[0] != 0 and "not supported by this port" in (r[1] + r[2]):
            print(f"SKIP  A/{name}  (rust: {r[2].strip()[:100]})")
            continue
        if g[1] == r[1] and g[0] == r[0]:
            print(f"SAME  A/{name}")
        else:
            bad += 1
            print(f"DIFF  A/{name}  rc go={g[0]} rust={r[0]}\n{diff(g[1], r[1])}\n    rust stderr: {r[2][-200:]}")
    return bad


def part_a2():
    bad = 0
    for name in ("default", "rpc", "p2p"):
        args = SETS[name]
        w = tempfile.mkdtemp(prefix="dumpcfg-")
        res = {}
        for tag, b in (("go", GO), ("rust", RS)):
            f = os.path.join(w, tag + ".toml")
            open(f, "w").write("old content that is longer than the new one " * 300)
            rc, o, e = run(b, args + ["dumpconfig", f])
            res[tag] = (rc, o, open(f).read())
        g, r = res["go"], res["rust"]
        ok = g[0] == r[0] == 0 and g[1] == r[1] == "" and g[2] == r[2] and g[2].startswith("[Eth]")
        stdout_dump = run(GO, args + ["dumpconfig"])[1]
        ok = ok and g[2] == stdout_dump
        # a file that cannot be created
        gb = run(GO, args + ["dumpconfig", "/nonexistent-dir/x.toml"])
        rb = run(RS, args + ["dumpconfig", "/nonexistent-dir/x.toml"])
        bad_ok = gb[0] == rb[0] and gb[1] == rb[1] and re.sub(r"\[.*?\]", "", gb[2]).splitlines()[-1:] == re.sub(r"\[.*?\]", "", rb[2]).splitlines()[-1:]
        print(("SAME" if ok and bad_ok else "DIFF") + f"  A2/{name}  go rc={g[0]} rust rc={r[0]} stdout go={g[1]!r} rust={r[1]!r} same-file={g[2]==r[2]} bad-path: go rc={gb[0]} rust rc={rb[0]} go={gb[2][-80:]!r} rust={rb[2][-80:]!r}")
        bad += 0 if ok and bad_ok else 1
        shutil.rmtree(w, ignore_errors=True)
    return bad


def part_b():
    bad = 0
    w = tempfile.mkdtemp(prefix="dumpcfg-b-")
    for name, args in SETS.items():
        if name.startswith("qlight"):
            continue  # the qlight flags are not part of a file
        g = run(GO, args + ["dumpconfig"])
        if g[0] != 0:
            continue
        rr = run(RS, args + ["dumpconfig"])
        if rr[0] != 0:
            continue
        for src, text in (("go", g[1]), ("rust", rr[1])):
            f = os.path.join(w, f"{name}-{src}.toml")
            open(f, "w").write(text)
            g2 = run(GO, ["--config", f, "dumpconfig"])
            r2 = run(RS, ["--config", f, "dumpconfig"])
            if g2[0] != 0:
                fa = [l for l in g2[2].splitlines() if "Fatal" in l][-1:]
                fb = [l for l in r2[2].splitlines() if "Fatal" in l][-1:]
                if r2[0] == g2[0] and fa == fb:
                    print(f"SAME  B/{name}/{src}-dump  (both refuse it: {fa[0].split(': ', 1)[1].split(',')[-1][:70] if fa else ''})")
                else:
                    bad += 1
                    print(f"DIFF  B/{name}/{src}-dump  go rc={g2[0]} {fa} rust rc={r2[0]} {fb}")
                continue
            same_as_src = r2[1] == g2[1]
            roundtrip = g2[1] == text
            if g2[0] == r2[0] == 0 and same_as_src:
                print(f"SAME  B/{name}/{src}-dump  (go rereads it {'unchanged' if roundtrip else 'CHANGED'})")
                if not roundtrip:
                    print(diff(text, g2[1]))
            else:
                bad += 1
                print(f"DIFF  B/{name}/{src}-dump  rc go={g2[0]} rust={r2[0]}\n{diff(g2[1], r2[1])}\n    go stderr: {g2[2][-200:]}\n    rust stderr: {r2[2][-300:]}")
    shutil.rmtree(w, ignore_errors=True)
    return bad


def mutate(key, val):
    """another value for the key, or None"""
    special = {
        "SyncMode": '"snap"', "NetworkId": "7", "ProposerPolicy": '"id = 1\\n"', "IPCPath": '"x.ipc"', "ListenAddr": '":31111"',
        "HTTPModules": '["eth", "admin"]', "WSModules": '["eth", "admin"]', "BootstrapNodes": f'["{ENODE}"]', "StaticNodes": f'["{ENODE}"]', "TrustedNodes": f'["{ENODE}"]',
        "BootstrapNodesV5": f'["{ENODE}"]', "Locals": '["0x1111111111111111111111111111111111111111"]', "PowMode": "1", "Transitions": None, "Journal": '"j2.rlp"',
        "HTTPVirtualHosts": '["a.b"]', "GraphQLVirtualHosts": '["g.h"]', "DatabaseFreezer": '"/tmp/frz"', "RPCTxFeeCap": "2.5e+00", "TrieCleanCacheJournal": '"tj"',
        "EthDiscoveryURLs": '["enrtree://AKA3AM6LPBYEUDMVNU3BSVQJ5AD45Y7YPOHJLEF6W26QOE4VTUDPE@all.mainnet.ethdisco.net"]', "SnapDiscoveryURLs": '["enrtree://AKA3AM6LPBYEUDMVNU3BSVQJ5AD45Y7YPOHJLEF6W26QOE4VTUDPE@all.mainnet.ethdisco.net"]',
        "DataDir": '"/tmp/dd-mut"', "RaftLogDir": '"/tmp/rl-mut"', "HTTP": '"2.3.4.5"', "CacheDir": '"ethash2"', "DatasetDir": '"/tmp/ds"', "EVMCallTimeOut": "9000000000",
    }
    if key in special:
        return special[key]
    if val == "true":
        return "false"
    if val == "false":
        return "true"
    if re.fullmatch(r"-?\d+", val):
        return str(int(val) + 1)
    if val.startswith('"'):
        return '"x' + val[1:]
    if val == "[]":
        return '["a.b"]'
    return None


def part_c():
    bad = skipped = 0
    w = tempfile.mkdtemp(prefix="dumpcfg-c-")
    base = run(GO, ["--datadir", "/tmp/dd-base", "dumpconfig"])[1]
    lines = base.splitlines()
    n = 0
    for i, l in enumerate(lines):
        if l.startswith("[") or " = " not in l:
            continue
        k, v = l.split(" = ", 1)
        nv = mutate(k, v)
        if nv is None:
            continue
        table = [x for x in lines[:i] if x.startswith("[")][-1].strip("[]")
        new = lines[:i] + [f"{k} = {nv}"] + lines[i + 1:]
        f = os.path.join(w, f"m{n}.toml")
        n += 1
        open(f, "w").write("\n".join(new) + "\n")
        g = run(GO, ["--config", f, "dumpconfig"])
        r = run(RS, ["--config", f, "dumpconfig"])
        tag = f"C/{table}.{k}"
        if g[0] != 0:
            skipped += 1
            print(f"SKIP  {tag} = {nv}  (go rejects: {g[2].strip().splitlines()[-1][:90] if g[2].strip() else g[0]})")
            continue
        if g[1] == r[1] and r[0] == 0:
            print(f"SAME  {tag} = {nv[:40]}")
        else:
            bad += 1
            print(f"DIFF  {tag} = {nv[:60]}  rc go={g[0]} rust={r[0]}\n{diff(g[1], r[1])}\n    rust stderr: {r[2][-200:]}")
    shutil.rmtree(w, ignore_errors=True)
    print(f"C: {n} mutations, {skipped} rejected by Go")
    return bad


if __name__ == "__main__":
    parts = sys.argv[1:] or ["A", "A2", "B", "C"]
    bad = 0
    for p in parts:
        print(f"--- part {p}")
        bad += {"A": part_a, "A2": part_a2, "B": part_b, "C": part_c}[p]()
    print(f"dumpconfig_matrix: {bad} differ")
    sys.exit(1 if bad else 0)
