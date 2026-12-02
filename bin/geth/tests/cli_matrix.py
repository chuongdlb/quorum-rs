#!/usr/bin/env python3
"""Differential of the command line grammar (urfave/cli v1, `cmd/geth`) between the Go binary and
this one, command by command: a flag before the command, after it, both with different values (which
one wins), an undeclared flag, `-flag` and `--flag`, positional arguments in either order, repeated
flags, `--help`. Per case it compares the exit code, the first line on stderr that is not a log line,
the first line on stdout of an error, a few lines of the output that carry the effect of the flags,
and the directory tree the command left behind. `removedb` is run with stdin closed, "y\\ny\\n", "n"
and "y\\nn\\n" and the files left in the datadir are compared.

  GO_GETH=... RUST_GETH=... INPUTS=.../interop-inputs python3 cli_matrix.py [name-filter]

Exit code 0 when every case agrees. See PORTING.md (F-3) for the table the cases come from.
"""
import os, re, shutil, subprocess, sys, tempfile, json

GO = os.environ.get("GO_GETH", "/Users/henry/source/quorum-rs-toolchain/gobin/geth")
RS = os.environ.get("RUST_GETH", os.path.join(os.path.dirname(os.path.abspath(__file__)), "../../../target-chain/debug/geth"))
INPUTS = os.environ.get("INPUTS", "/Users/henry/source/quorum-rs-toolchain/scratch/auditor/interop-inputs")
GENESIS = os.path.join(INPUTS, "genesis-clique1-w4.json")
BLOCKS = os.path.join(INPUTS, "chain-w4.gen.rlp")
FILTER = sys.argv[1] if len(sys.argv) > 1 else ""
ENV = dict(os.environ, PRIVATE_CONFIG="ignore")


def run(binp, argv, cwd, stdin=b""):
    p = subprocess.run([binp] + argv, cwd=cwd, input=stdin, capture_output=True, env=ENV, timeout=300)
    return p.returncode, p.stdout.decode(errors="replace"), p.stderr.decode(errors="replace")


# ---- templates: fresh (nothing), inited (genesis written), keyed (an account), chain (blocks imported)
TPL = tempfile.mkdtemp(prefix="cli-tpl-")


def build_templates():
    base = os.path.join(TPL, "chain")
    os.makedirs(base)
    run(GO, ["--datadir", os.path.join(base, "d1"), "init", GENESIS], base)
    rc, o, e = run(GO, ["--datadir", os.path.join(base, "d1"), "import", BLOCKS], base)
    assert rc == 0, e[-500:]
    os.makedirs(os.path.join(TPL, "inited"))
    run(GO, ["--datadir", os.path.join(TPL, "inited", "d1"), "init", GENESIS], TPL)
    keyed = os.path.join(TPL, "keyed")
    os.makedirs(keyed)
    open(os.path.join(keyed, "pw"), "w").write("secret\n")
    rc, o, e = run(GO, ["--datadir", os.path.join(keyed, "d1"), "--lightkdf", "account", "new", "--password", os.path.join(keyed, "pw")], keyed)
    assert rc == 0, e
    os.makedirs(os.path.join(TPL, "fresh"))


def sandbox(kind, tag):
    sb = tempfile.mkdtemp(prefix=f"cli-{tag}-")
    src = os.path.join(TPL, kind)
    for n in os.listdir(src):
        s = os.path.join(src, n)
        (shutil.copytree if os.path.isdir(s) else shutil.copy)(s, os.path.join(sb, n))
    for d in ("d1", "d2", "ks"):
        os.makedirs(os.path.join(sb, d), exist_ok=True)
    shutil.copy(GENESIS, os.path.join(sb, "genesis.json"))
    open(os.path.join(sb, "pw"), "w").write("secret\n")
    open(os.path.join(sb, "key.hex"), "w").write("b71c71a67e1177ad4e901695e1b4b9ee17ae16c6668d313eac2f96dbcda3f291\n")
    shutil.copy(BLOCKS, os.path.join(sb, "blocks.rlp"))
    return sb


def tree(sb):
    """directories (depth <= 3), the count of keystore files, whether chaindata/ancient hold files"""
    out = []
    for root, dirs, files in os.walk(sb):
        rel = os.path.relpath(root, sb)
        if rel.count(os.sep) >= 3 and rel != ".":
            dirs[:] = []
        # the trie cache journal and an empty `geth` directory are artefacts of the storage layer
        if os.path.basename(rel) == "triecache" or (os.path.basename(rel) == "geth" and not [d for d in dirs if d != "triecache"] and not files):
            continue
        if rel != "." and rel.split(os.sep)[0] in ("d1", "d2", "ks", "o"):
            out.append(rel)
            if rel.endswith("keystore") or rel in ("ks",):
                out.append(f"{rel}#files={len([f for f in files if f.startswith('UTC--')])}")
            if rel.endswith("chaindata") or rel.endswith("ancient"):
                out.append(f"{rel}#nonempty={bool(files)}")
    ex = [f for f in os.listdir(sb) if f.startswith("out")]
    out += [f"file:{f}#size>0={os.path.getsize(os.path.join(sb, f)) > 0}" for f in sorted(ex)]
    return sorted(set(out))


LOG = re.compile(r"^(INFO|WARN|DEBUG|TRACE|ERROR|CRIT)\s*\[")


def norm(text, sb):
    text = text.replace(sb, "<SB>")
    text = re.sub(r"0x[0-9a-fA-F]{40}", "0xADDR", text)
    text = re.sub(r"\{[0-9a-fA-F]{40}\}", "{ADDR}", text)
    text = re.sub(r"UTC--[0-9T:.\-Z]+--[0-9a-fA-F]+", "UTC--KEY", text)
    text = re.sub(r"\[\d\d-\d\d\|\d\d:\d\d:\d\d\.\d{3}\]", "[<TS>]", text)
    text = re.sub(r"\d+(\.\d+)?(ms|µs|s)\b", "<T>", text)
    text = re.sub(r"mgasps=[0-9.]+", "mgasps=<N>", text)
    return text


def first_line(text, sb):
    for l in norm(text, sb).splitlines():
        if l.strip() and not LOG.match(l):
            return l.strip()
    return ""


def keylines(text, sb, pats):
    out = []
    seg = [0, 0, None, 0]  # blocks, txs, last number, lines
    for l in norm(text, sb).splitlines():
        if any(re.search(p, l) for p in pats):
            m = re.search(r"Imported new chain segment\s+blocks=(\d+)\s+txs=(\d+)\s.*\snumber=(\d+)", l)
            if m:
                # Go and Rust report an import in segments whose boundaries follow the clock (a report every
                # 8 s and at the end), so under load the number of lines and the split differ between two
                # runs of the same binary: what is compared is the total and the last block
                seg[0] += int(m.group(1))
                seg[1] += int(m.group(2))
                seg[2] = m.group(3)
                seg[3] += 1
                if seg[3] == 1:
                    out.append("@SEGMENTS@")
                continue
            out.append(re.sub(r"\s+", " ", l.strip()))
    if seg[3]:
        out[out.index("@SEGMENTS@")] = f"Imported new chain segments: blocks={seg[0]} txs={seg[1]} last number={seg[2]}"
    return out


def one(binp, tag, case):
    sb = sandbox(case["kind"], tag)
    argv = [a.replace("@", sb + "/") for a in case["argv"]]
    rc, o, e = run(binp, argv, sb, case.get("stdin", b""))
    r = {"rc": rc, "stderr": first_line(e, sb), "tree": tree(sb)}
    if "Incorrect Usage" in o:
        r["usage"] = first_line(o, sb)
    if case.get("out"):
        r["lines"] = keylines(o + "\n" + e, sb, case["out"])
    shutil.rmtree(sb, ignore_errors=True)
    return r


def cases():
    I, K = "init", "keyed"
    c = []

    def add(name, kind, argv, **kw):
        c.append(dict(name=name, kind=kind, argv=argv, **kw))

    G = "@genesis.json"
    # ---- init: declares --datadir only
    add("init/flag-after", "fresh", ["init", "--datadir", "@d1", G])
    add("init/flag-before", "fresh", ["--datadir", "@d1", "init", G])
    add("init/flag-after-positional", "fresh", ["init", G, "--datadir", "@d1"])
    # urfave/cli v1.20 parses flags up to the first positional argument after the first flag; what follows
    # is positional, flags included, so the undeclared `--lightkdf` is not an error here
    add("init/flag-after-positional-then-flag", "fresh", ["init", G, "--datadir", "@d1", "extra", "--lightkdf"])
    add("init/undeclared-after-first-positional", "fresh", ["init", "--datadir", "@d1", G, "--lightkdf"])
    add("init/single-dash", "fresh", ["init", "-datadir", "@d1", G])
    add("init/equals", "fresh", ["init", "--datadir=@d1", G])
    add("init/both-after-wins", "fresh", ["--datadir", "@d2", "init", "--datadir", "@d1", G])
    add("init/both-before-loses", "fresh", ["--datadir", "@d1", "init", "--datadir", "@d2", G])
    add("init/repeated-last-wins", "fresh", ["init", "--datadir", "@d2", "--datadir", "@d1", G])
    add("init/undeclared-after", "fresh", ["init", "--networkid", "5", G])
    add("init/undeclared-after-bool", "fresh", ["init", "--nodiscover", G])
    add("init/undeclared-unknown-after", "fresh", ["init", "--no-such-flag", G])
    add("init/undeclared-before-is-global", "fresh", ["--networkid", "5", "--datadir", "@d1", "init", G])
    add("init/unknown-before", "fresh", ["--no-such-flag", "init", G])
    add("init/missing-argument", "fresh", ["init", "--datadir", "@d1"])
    add("init/extra-argument", "fresh", ["init", "--datadir", "@d1", G, "extra"])
    add("init/missing-file", "fresh", ["init", "--datadir", "@d1", "@nope.json"])
    add("init/help", "fresh", ["init", "--help"])
    # ---- account list: datadir, keystore
    add("account-list/flag-after", K, ["account", "list", "--datadir", "@d1"], out=[r"Account #"])
    add("account-list/flag-before", K, ["--datadir", "@d1", "account", "list"], out=[r"Account #"])
    add("account-list/both-after-wins", K, ["--datadir", "@d2", "account", "list", "--datadir", "@d1"], out=[r"Account #"])
    add("account-list/both-after-empty-wins", K, ["--datadir", "@d1", "account", "list", "--datadir", "@d2"], out=[r"Account #"])
    add("account-list/keystore-after", K, ["account", "list", "--datadir", "@d2", "--keystore", "@d1/keystore"], out=[r"Account #"])
    add("account-list/keystore-before", K, ["--keystore", "@d1/keystore", "account", "list", "--datadir", "@d2"], out=[r"Account #"])
    add("account-list/undeclared-lightkdf", K, ["account", "list", "--lightkdf", "--datadir", "@d1"])
    add("account-list/undeclared-password", K, ["account", "list", "--password", "@pw", "--datadir", "@d1"])
    add("account-list/undeclared-networkid", K, ["account", "list", "--networkid", "3"])
    add("account-list/lightkdf-before-is-global", K, ["--lightkdf", "--datadir", "@d1", "account", "list"], out=[r"Account #"])
    add("account/flag-between-account-and-sub", K, ["account", "--datadir", "@d1", "list"])
    add("account/unknown-sub", K, ["account", "foo"])
    add("account/none", K, ["account"])
    # ---- account update (datadir, keystore, lightkdf) and wallet import (datadir, keystore, password, lightkdf)
    add("account-update/none", K, ["account", "update", "--datadir", "@d1"])
    add("account-update/help", K, ["account", "update", "--help"])
    add("account-update/undeclared-password", K, ["account", "update", "--password", "@pw", "0x" + "11" * 20, "--datadir", "@d1"])
    add("account-update/undeclared-networkid", K, ["account", "update", "--networkid", "3", "0x" + "11" * 20])
    add("account-update/flag-needs-argument", K, ["account", "update", "--datadir"])
    add("account-update/invalid-address", K, ["account", "update", "--datadir", "@d1", "zzz"], stdin=b"x\n")
    add("wallet/none", K, ["wallet"])
    add("wallet/unknown-sub", K, ["wallet", "foo"])
    add("wallet/undeclared-flag", K, ["wallet", "--foo"])
    add("wallet-import/none", K, ["wallet", "import", "--datadir", "@d1"])
    add("wallet-import/missing-file", K, ["wallet", "import", "--datadir", "@d1", "@nope.json"])
    add("wallet-import/undeclared-networkid", K, ["wallet", "import", "--networkid", "3", "@nope.json"])
    add("wallet-import/help", K, ["wallet", "import", "--help"])
    # ---- account new / import: datadir, keystore, password, lightkdf
    add("account-new/flags-after", "fresh", ["account", "new", "--datadir", "@d1", "--password", "@pw", "--lightkdf"], out=[r"Public address"])
    add("account-new/flags-before", "fresh", ["--datadir", "@d1", "--password", "@pw", "--lightkdf", "account", "new"], out=[r"Public address"])
    add("account-new/keystore-after", "fresh", ["account", "new", "--keystore", "@ks", "--password", "@pw", "--lightkdf"], out=[r"Public address"])
    add("account-new/keystore-both-after-wins", "fresh", ["--keystore", "@d2", "account", "new", "--keystore", "@ks", "--password", "@pw", "--lightkdf"], out=[r"Public address"])
    add("account-new/undeclared-networkid", "fresh", ["account", "new", "--networkid", "3", "--password", "@pw"])
    add("account-new/undeclared-unlock", "fresh", ["account", "new", "--unlock", "0x00", "--password", "@pw"])
    add("account-import/flags-after", "fresh", ["account", "import", "--datadir", "@d1", "--password", "@pw", "--lightkdf", "@key.hex"], out=[r"Address"])
    add("account-import/flags-after-positional", "fresh", ["account", "import", "@key.hex", "--keystore", "@ks", "--password", "@pw", "--lightkdf"], out=[r"Address"])
    add("account-import/flags-before", "fresh", ["--datadir", "@d1", "--password", "@pw", "--lightkdf", "account", "import", "@key.hex"], out=[r"Address"])
    add("account-import/missing-keyfile", "fresh", ["account", "import", "--datadir", "@d1"])
    add("account-import/missing-file", "fresh", ["account", "import", "--datadir", "@d1", "@nope"])
    add("account-import/undeclared", "fresh", ["account", "import", "--nodiscover", "@key.hex"])
    # ---- import: datadir, cache, syncmode, gcmode, snapshot, cache.database, cache.gc, metrics*, txlookuplimit
    imp = ["Imported", "Import done", "Fatal"]
    add("import/flag-after", "inited", ["import", "--datadir", "@d1", "@blocks.rlp"], out=imp)
    add("import/flag-before", "inited", ["--datadir", "@d1", "import", "@blocks.rlp"], out=imp)
    add("import/flag-after-positional", "inited", ["import", "@blocks.rlp", "--datadir", "@d1"], out=imp)
    # Go logs the error of a file, imports the next one, prints "Import done" and leaves with 1
    add("import/missing-file-then-file", "inited", ["import", "--datadir", "@d1", "@nonexistent.rlp", "@blocks.rlp"], out=imp)
    add("import/missing-file-alone", "inited", ["import", "--datadir", "@d1", "@nonexistent.rlp"], out=imp)
    add("import/fresh-datadir", "fresh", ["import", "--datadir", "@d1", "@blocks.rlp"], out=imp)
    add("init/flag-needs-argument", "fresh", ["init", G, "--datadir"])
    add("removedb/flag-needs-argument", "fresh", ["removedb", "--datadir"])
    add("app/flag-needs-argument", "fresh", ["--datadir"])
    add("account-new/flag-needs-argument", "fresh", ["account", "new", "--datadir"])
    add("import/flag-after-file-is-a-file", "inited", ["import", "--datadir", "@d1", "@blocks.rlp", "--cache", "256"], out=imp)
    add("import/both-after-wins", "inited", ["--datadir", "@d2", "import", "--datadir", "@d1", "@blocks.rlp"], out=imp)
    add("import/declared-cache", "inited", ["import", "--datadir", "@d1", "--cache", "256", "@blocks.rlp"], out=imp)
    add("import/declared-syncmode-gcmode", "inited", ["import", "--datadir", "@d1", "--syncmode", "full", "--gcmode", "archive", "@blocks.rlp"], out=imp)
    add("import/declared-snapshot", "inited", ["import", "--datadir", "@d1", "--snapshot=false", "@blocks.rlp"], out=imp)
    add("import/declared-txlookuplimit", "inited", ["import", "--datadir", "@d1", "--txlookuplimit", "0", "@blocks.rlp"], out=imp)
    add("import/declared-metrics", "inited", ["import", "--datadir", "@d1", "--metrics", "@blocks.rlp"], out=imp)
    add("import/undeclared-networkid", "inited", ["import", "--datadir", "@d1", "--networkid", "5", "@blocks.rlp"])
    add("import/undeclared-verbosity", "inited", ["import", "--datadir", "@d1", "--verbosity", "3", "@blocks.rlp"])
    add("import/undeclared-keystore", "inited", ["import", "--keystore", "@ks", "@blocks.rlp"])
    add("import/missing-argument", "inited", ["import", "--datadir", "@d1"])
    # ---- export: datadir, cache, syncmode
    ex = ["Export done", "Fatal"]
    add("export/fresh-datadir", "fresh", ["export", "--datadir", "@d1", "@out.rlp"], out=ex)
    add("export/flag-after", "chain", ["export", "--datadir", "@d1", "@out.rlp"], out=ex)
    add("export/flag-before", "chain", ["--datadir", "@d1", "export", "@out.rlp"], out=ex)
    add("export/flag-after-positional", "chain", ["export", "@out.rlp", "--datadir", "@d1"], out=ex)
    add("export/both-after-wins", "chain", ["--datadir", "@d2", "export", "--datadir", "@d1", "@out.rlp"], out=ex)
    add("export/both-after-empty-wins", "chain", ["--datadir", "@d1", "export", "--datadir", "@d2", "@out.rlp"], out=ex)
    add("export/declared-cache-syncmode", "chain", ["export", "--datadir", "@d1", "--cache", "256", "--syncmode", "full", "@out.rlp"], out=ex)
    add("export/range", "chain", ["export", "--datadir", "@d1", "@out.rlp", "1", "3"], out=ex)
    add("export/range-flags-between", "chain", ["export", "@out.rlp", "--datadir", "@d1", "1", "3"], out=ex)
    add("export/range-not-integer", "chain", ["export", "--datadir", "@d1", "@out.rlp", "a", "b"], out=ex)
    add("export/range-negative", "chain", ["export", "--datadir", "@d1", "@out.rlp", "-1", "3"], out=ex)
    add("export/two-arguments", "chain", ["export", "--datadir", "@d1", "@out.rlp", "1"], out=ex)
    add("export/undeclared-gcmode", "chain", ["export", "--datadir", "@d1", "--gcmode", "archive", "@out.rlp"])
    add("export/undeclared-networkid", "chain", ["export", "--datadir", "@d1", "--networkid", "5", "@out.rlp"])
    add("export/missing-argument", "chain", ["export", "--datadir", "@d1"])
    # ---- version: no flags of its own
    add("version/plain", "fresh", ["version"], out=[r"^Version:", r"^Architecture"])
    add("version/extra-argument", "fresh", ["version", "extra"], out=[r"^Version:"])
    add("version/flag-before", "fresh", ["--datadir", "@d1", "version"], out=[r"^Version:"])
    add("version/undeclared-after", "fresh", ["version", "--datadir", "@d1"])
    add("version/help", "fresh", ["version", "-h"])
    # ---- dumpconfig: the node flags (nodeFlags + rpcFlags), not the debug / metrics ones
    dc = [r"NetworkId", r"^NoDiscovery", r"Fatal"]
    add("dumpconfig/flag-after", "fresh", ["dumpconfig", "--datadir", "@d1", "--networkid", "7"], out=dc)
    add("dumpconfig/flag-before", "fresh", ["--datadir", "@d1", "--networkid", "7", "dumpconfig"], out=dc)
    add("dumpconfig/both-after-wins", "fresh", ["--networkid", "5", "dumpconfig", "--networkid", "7"], out=dc)
    add("dumpconfig/both-before-loses", "fresh", ["--networkid", "7", "dumpconfig", "--networkid", "5"], out=dc)
    add("dumpconfig/repeated", "fresh", ["dumpconfig", "--networkid", "5", "--networkid", "7"], out=dc)
    add("dumpconfig/bool-after", "fresh", ["dumpconfig", "--nodiscover"], out=dc)
    add("dumpconfig/undeclared-verbosity", "fresh", ["dumpconfig", "--verbosity", "3"])
    add("dumpconfig/undeclared-metrics", "fresh", ["dumpconfig", "--metrics"])
    add("dumpconfig/undeclared-pprof", "fresh", ["dumpconfig", "--pprof"])
    add("dumpconfig/undeclared-vmodule", "fresh", ["dumpconfig", "--vmodule", "x=3"])
    add("dumpconfig/undeclared-unknown", "fresh", ["dumpconfig", "--no-such-flag"])
    add("dumpconfig/verbosity-before-is-global", "fresh", ["--verbosity", "3", "dumpconfig", "--networkid", "7"], out=dc)
    add("dumpconfig/legacy-pprofport-before", "fresh", ["--pprofport", "1", "dumpconfig"])
    # ---- removedb: datadir
    rm = [r"Remove|Removed|Fatal|missing|Database"]
    for sname, stdin in (("closed", b""), ("yy", b"y\ny\n"), ("n", b"n\n"), ("yn", b"y\nn\n")):
        add(f"removedb/flag-after/stdin-{sname}", "chain", ["removedb", "--datadir", "@d1"], stdin=stdin, out=rm)
        add(f"removedb/flag-before/stdin-{sname}", "chain", ["--datadir", "@d1", "removedb"], stdin=stdin, out=rm)
    add("removedb/both-after-wins/stdin-yy", "chain", ["--datadir", "@d2", "removedb", "--datadir", "@d1"], stdin=b"y\ny\n", out=rm)
    add("removedb/both-after-empty-wins/stdin-yy", "chain", ["--datadir", "@d1", "removedb", "--datadir", "@d2"], stdin=b"y\ny\n", out=rm)
    add("removedb/undeclared-networkid", "chain", ["removedb", "--datadir", "@d1", "--networkid", "5"], stdin=b"y\ny\n")
    add("removedb/undeclared-ancient", "chain", ["removedb", "--datadir", "@d1", "--datadir.ancient", "@d2"], stdin=b"y\ny\n")
    add("removedb/extra-argument", "chain", ["removedb", "--datadir", "@d1", "extra"], stdin=b"y\ny\n", out=rm)
    add("removedb/help", "chain", ["removedb", "--help"])
    # ---- the app level
    add("app/unknown-command", "fresh", ["foo"])
    add("app/unknown-flag-then-command", "fresh", ["--no-such-flag", "version"])
    add("app/legacy-flag", "fresh", ["--cpuprofile", "x", "version"])
    return c


def main():
    build_templates()
    bad = 0
    n = 0
    for case in cases():
        if FILTER and FILTER not in case["name"]:
            continue
        n += 1
        g = one(GO, "go", case)
        r = one(RS, "rs", case)
        if g == r:
            print(f"ok    {case['name']}")
        else:
            bad += 1
            print(f"DIFF  {case['name']}  argv={' '.join(case['argv'])}")
            for k in sorted(set(g) | set(r)):
                if g.get(k) != r.get(k):
                    print(f"        {k}:\n          go  : {g.get(k)}\n          rust: {r.get(k)}")
    shutil.rmtree(TPL, ignore_errors=True)
    print(f"cli_matrix: {n} cases, {n - bad} agree, {bad} differ")
    sys.exit(1 if bad else 0)


if __name__ == "__main__":
    main()
