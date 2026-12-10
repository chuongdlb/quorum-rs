#!/usr/bin/env python3
"""Password prompts of cmd/utils/prompt.go: the Go binary and the Rust binary side by side.

Every case runs both binaries on a fresh datadir with the same stdin and compares the exit code, stdout, stderr
(timestamps, the datadir, addresses and key file names normalised) and the key files left in the keystore.
Commands: account new / import / update, wallet import, and --unlock at node start. stdin: closed, an empty line,
one line, two different lines, two equal lines, a last line without a line break, a pty (Python's pty module).
Usage: prompt_matrix.py [name-filter]      env GO_GETH, RUST_GETH
"""
import os, pty, re, select, shutil, signal, subprocess, sys, tempfile, time, json

HERE = os.path.dirname(os.path.abspath(__file__))
GO = os.environ.get("GO_GETH", "/Users/henry/source/quorum-rs-toolchain/gobin/geth")
RS = os.environ.get("RUST_GETH", os.path.join(HERE, "../../../target-chain/debug/geth"))
WALLET = os.path.join(HERE, "data", "guswallet.json")
PRIV = "b71c71a67e1177ad4e901695e1b4b9ee17ae16c6668d313eac2f96dbcda3f291"
def _addr():
    w = tempfile.mkdtemp(prefix="prompt-addr-")
    open(os.path.join(w, "k"), "w").write(PRIV + "\n")
    open(os.path.join(w, "p"), "w").write("x\n")
    o = subprocess.run([GO, "--datadir", os.path.join(w, "d"), "--lightkdf", "account", "import", "--password", os.path.join(w, "p"), os.path.join(w, "k")], capture_output=True, env=dict(os.environ, PRIVATE_CONFIG="ignore")).stdout.decode()
    shutil.rmtree(w, ignore_errors=True)
    return "0x" + re.search(r"\{([0-9a-f]{40})\}", o).group(1)


ADDR = _addr()
ENV = dict(os.environ, PRIVATE_CONFIG="ignore", TERM="xterm")
BASE = ["--lightkdf", "--nousb"]


def norm(s, d):
    s = re.sub(r"\x1b\[[0-9;]*m", "", s)
    s = s.replace(d, "<D>")
    s = re.sub(r"\[\d\d-\d\d\|\d\d:\d\d:\d\d\.\d+\]", "[<TS>]", s)
    s = re.sub(r"UTC--[0-9TZ.\-]+--[0-9a-f]{40}", "<KEY>", s)
    s = re.sub(r"0x[0-9a-fA-F]{40}", "0x<ADDR>", s)
    s = re.sub(r"\{[0-9a-f]{40}\}", "{<ADDR>}", s)
    s = re.sub(r"(?m)^(INFO|WARN|DEBUG)\s*\[.*(Maximum peer count|Set global gas cap).*\n", "", s)
    s = re.sub(r"(?m)^(INFO|WARN)\s*\[.*(Starting|Allocated|Opened|Unlocked|IPC|HTTP|Set global|Raft|Loaded|Smart|Regenerated|Persisted|Imported|Generating|Resuming|Writing|Blockchain|Chain|Initialising|Initialized|Disk|Unclean|Looking|Etherbase|Transaction|Wrote|Updated|Stopped|Stopping|Extension|extension|plugin|All plugins|Deprecated|Sanitizing|No etherbase|Refresh|Failed to load snap|permission).*\n", "", s)
    return s


def run(binary, args, stdin, d, pty_input=None, keep_running=0):
    cmd = [binary, "--datadir", d] + BASE + args
    if pty_input is not None:
        import fcntl, struct, termios
        master, slave = pty.openpty()
        fcntl.ioctl(slave, termios.TIOCSWINSZ, struct.pack("HHHH", 24, 80, 0, 0))
        proc = subprocess.Popen(cmd, stdin=slave, stdout=slave, stderr=slave, env=ENV, start_new_session=True)
        os.close(slave)
        out = b""
        sent = 0
        t0 = time.time()
        while time.time() - t0 < 30 and proc.poll() is None or select.select([master], [], [], 0)[0]:
            r, _, _ = select.select([master], [], [], 0.3)
            if r:
                try:
                    chunk = os.read(master, 4096)
                except OSError:
                    break
                if not chunk:
                    break
                out += chunk
                if sent < len(pty_input) and out.endswith(b"assword: "):
                    time.sleep(0.3)
                    os.write(master, pty_input[sent].encode())
                    sent += 1
            elif proc.poll() is not None:
                break
        if proc.poll() is None:
            proc.kill()
        rc = proc.wait()
        os.close(master)
        return rc, out.decode(errors="replace").replace("\r\n", "\n"), ""
    p = subprocess.Popen(cmd, stdin=subprocess.PIPE, stdout=subprocess.PIPE, stderr=subprocess.PIPE, env=ENV)
    if keep_running:
        try:
            o, e = p.communicate(stdin.encode(), timeout=keep_running)
        except subprocess.TimeoutExpired:
            p.send_signal(signal.SIGTERM)
            o, e = p.communicate(timeout=30)
            return "running", o.decode(errors="replace"), e.decode(errors="replace")
        return p.returncode, o.decode(errors="replace"), e.decode(errors="replace")
    o, e = p.communicate(stdin.encode(), timeout=60)
    return p.returncode, o.decode(errors="replace"), e.decode(errors="replace")


def keys(d):
    k = os.path.join(d, "keystore")
    return len(os.listdir(k)) if os.path.isdir(k) else 0


def seed(binary, d, pw="pw"):
    """a datadir with one account (address ADDR) whose password is pw"""
    pf = os.path.join(d, "..", "seed-key.txt")
    open(pf, "w").write(PRIV + "\n")
    pwf = os.path.join(d, "..", "seed-pw.txt")
    open(pwf, "w").write(pw + "\n")
    subprocess.run([binary, "--datadir", d] + BASE + ["account", "import", "--password", pwf, pf], env=ENV, capture_output=True, check=True)


STDINS = {"closed": "", "empty-line": "\n", "one-line": "abc\n", "two-different": "abc\ndef\n", "two-equal": "abc\nabc\n", "no-newline": "abc", "crlf-equal": "abc\r\nabc\r\n", "two-equal-no-newline": "abc\nabc"}
CASES = []


def case(name, args, stdin, setup=None, keep_running=0, pty_input=None, files=None):
    CASES.append((name, args, stdin, setup, keep_running, pty_input, files or {}))


for n, s in STDINS.items():
    case(f"account-new/{n}", ["account", "new"], s)
    case(f"account-import/{n}", ["account", "import", "@key"], s, files={"key": PRIV + "\n"})
for n, s in {"closed": "", "right-then-new": "pw\nnew\nnew\n", "right-then-mismatch": "pw\nnew\nother\n", "wrong-then-right": "bad\npw\nnew\nnew\n", "three-wrong": "a\nb\nc\n", "two-wrong-then-eof": "a\nb\n", "right-no-new": "pw\n"}.items():
    case(f"account-update/{n}", ["account", "update", ADDR], s, setup="seed")
case("account-update/no-argument", ["account", "update"], "", setup="seed")
case("account-update/unknown-address", ["account", "update", "0x" + "11" * 20], "pw\n", setup="seed")
case("account-update/invalid-address", ["account", "update", "zzz"], "pw\n", setup="seed")
case("account-update/index-0", ["account", "update", "0"], "pw\nn\nn\n", setup="seed")
case("account-update/index-5", ["account", "update", "5"], "", setup="seed")
for n, s in {"closed": "", "foo": "foo\n", "wrong": "wrong\n", "foo-no-newline": "foo"}.items():
    case(f"wallet-import/{n}", ["wallet", "import", "@wallet"], s, files={"wallet": open(WALLET).read()})
case("wallet-import/no-argument", ["wallet", "import"], "")
case("wallet-import/missing-file", ["wallet", "import", "/nonexistent"], "")
case("wallet-import/password-file", ["wallet", "import", "--password", "@pw", "@wallet"], "", files={"wallet": open(WALLET).read(), "pw": "foo\n"})
case("account-new/password-file", ["account", "new", "--password", "@pw"], "", files={"pw": "abc\n"})
case("account-new/password-file-empty", ["account", "new", "--password", "@pw"], "", files={"pw": ""})
case("account-new/password-file-missing", ["account", "new", "--password", "/nonexistent"], "")
case("account-import/password-file-two-lines", ["account", "import", "--password", "@pw", "@key"], "", files={"pw": "first\nsecond\n", "key": PRIV + "\n"})
NODE = ["--nodiscover", "--maxpeers", "0", "--port", "0", "--ipcdisable", "--networkid", "1337", "--syncmode", "full"]
for n, s in {"closed": "", "right": "pw\n", "wrong-then-right": "bad\npw\n", "three-wrong": "a\nb\nc\n", "one-wrong-eof": "a\n"}.items():
    case(f"unlock/{n}", NODE + ["--unlock", ADDR], s, setup="seed", keep_running=6)
case("unlock/password-file", NODE + ["--unlock", ADDR, "--password", "@pw"], "", setup="seed", keep_running=6, files={"pw": "pw\n"})
case("unlock/password-file-wrong", NODE + ["--unlock", ADDR, "--password", "@pw"], "", setup="seed", keep_running=6, files={"pw": "bad\n"})
case("unlock/two-accounts-list-last", NODE + ["--unlock", f"{ADDR},{ADDR}", "--password", "@pw"], "", setup="seed", keep_running=6, files={"pw": "pw\n"})
case("unlock/index", NODE + ["--unlock", "0"], "pw\n", setup="seed", keep_running=6)
case("unlock/index-out-of-range", NODE + ["--unlock", "3"], "pw\n", setup="seed", keep_running=6)
case("unlock/invalid", NODE + ["--unlock", "zzz"], "pw\n", setup="seed", keep_running=6)
case("unlock/unknown-address", NODE + ["--unlock", "0x" + "11" * 20], "pw\n", setup="seed", keep_running=6)
case("unlock/http-forbidden", NODE + ["--http", "--http.port", "0", "--unlock", ADDR, "--password", "@pw"], "", setup="seed", keep_running=6, files={"pw": "pw\n"})
case("unlock/http-allowed", NODE + ["--http", "--http.port", "0", "--allow-insecure-unlock", "--unlock", ADDR, "--password", "@pw"], "", setup="seed", keep_running=6, files={"pw": "pw\n"})
# a terminal
case("pty/account-new-same", ["account", "new"], "", pty_input=["abc\n", "abc\n"])
case("pty/account-new-different", ["account", "new"], "", pty_input=["abc\n", "abd\n"])
case("pty/account-import", ["account", "import", "@key"], "", pty_input=["abc\n", "abc\n"], files={"key": PRIV + "\n"})
case("pty/account-update", ["account", "update", ADDR], "", setup="seed", pty_input=["pw\n", "n\n", "n\n"])
case("pty/account-update-wrong", ["account", "update", ADDR], "", setup="seed", pty_input=["x\n", "y\n", "z\n"])
case("pty/wallet-import", ["wallet", "import", "@wallet"], "", pty_input=["foo\n"], files={"wallet": open(WALLET).read()})


def one(binary, name, args, stdin, setup, keep_running, pty_input, files):
    w = tempfile.mkdtemp(prefix="prompt-")
    d = os.path.join(w, "d")
    os.makedirs(d)
    for k, v in files.items():
        open(os.path.join(w, k), "w").write(v)
    if setup == "seed":
        seed(binary, d)
    if keep_running:
        gen = os.environ.get("GENESIS", "/Users/henry/source/quorum-rs-toolchain/scratch/auditor/interop-inputs/genesis-clique1-w4.json")
        subprocess.run([binary, "--datadir", d, "init", gen], env=ENV, capture_output=True, check=True)
    a = [os.path.join(w, x[1:]) if x.startswith("@") else x for x in args]
    before = keys(d)
    rc, o, e = run(binary, a, stdin, d, pty_input, keep_running)
    err = norm(e, d).replace(w, "<W>")
    if keep_running:
        # a running node logs a lot: compare the lines about the accounts
        err = "".join(l + "\n" for l in err.splitlines() if re.search(r"Fatal|Unlock|unlock|Failed|dangerous|deprecated and will|explicit addresses|-----|forbidden", l) and "nousb" not in l)
    res = {"rc": rc, "out": norm(o, d).replace(w, "<W>"), "err": err, "keys": keys(d) - before}
    shutil.rmtree(w, ignore_errors=True)
    return res


if __name__ == "__main__":
    flt = sys.argv[1] if len(sys.argv) > 1 else ""
    bad = total = 0
    for (name, args, stdin, setup, kr, pi, files) in CASES:
        if flt not in name:
            continue
        total += 1
        g = one(GO, name, args, stdin, setup, kr, pi, files)
        r = one(RS, name, args, stdin, setup, kr, pi, files)
        # the Fatal line goes to stdout and stderr; the error texts are compared as printed
        if g == r:
            print(f"SAME  {name}  rc={g['rc']} keys+={g['keys']}")
        else:
            bad += 1
            print(f"DIFF  {name}")
            for k in ("rc", "keys", "out", "err"):
                if g[k] != r[k]:
                    print(f"  {k}\n    go  : {g[k]!r}\n    rust: {r[k]!r}")
    print(f"prompt_matrix: {total} cases, {bad} differ")
    sys.exit(1 if bad else 0)
