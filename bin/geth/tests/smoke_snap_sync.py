"""`geth --syncmode snap` of the Rust binary, through the interop row I-SYNC-SNAP (the harness is the
auditor's and stays untouched: its source is read and changed in memory only for the `resume`
scenario).

  go-source    A = Go signer, B = Rust syncer (`--syncmode snap`): the row unchanged
  rust-source  A = Rust signer, B = Rust syncer: the row unchanged
  resume       as go-source, but the Rust syncer is stopped cleanly (SIGINT) while its snap sync is
               under way (its persisted `SnapshotSyncStatus` has pending account tasks, read with
               Go's `geth db get` from a copy of its datadir) and started again on the same
               datadir; the row's checks (same hash/root/receipts at every height, head state
               proofs/balances/calls, no state below the pivot) must then pass

Usage: smoke_snap_sync.py <scenario> <dir containing the Rust geth> [workdir]
Prints one JSON line {"verdict", "failed", "checks", ...}; exit code 0 on PASS."""
import json, os, re, subprocess, sys, tempfile

HERE = os.path.dirname(os.path.abspath(__file__))
INTEROP = os.path.normpath(os.path.join(HERE, "..", "..", "..", "acceptance", "interop"))
GO = "/Users/henry/source/quorum-rs-toolchain/gobin/geth"
STATUS_KEY = "0x" + b"SnapshotSyncStatus".hex()

scenario, rust_dir = sys.argv[1], os.path.abspath(sys.argv[2])
work = os.path.abspath(sys.argv[3]) if len(sys.argv) > 3 else tempfile.mkdtemp(prefix="geth-snap-")
os.makedirs(work, exist_ok=True)
out = os.path.join(work, "result.json")
rust = os.path.join(rust_dir, "geth") + ":" + os.path.join(INTEROP, "adapters", "rust.py")
a_side = ("go", GO) if scenario != "rust-source" else ("rust", rust)

src = open(os.path.join(INTEROP, "run.py")).read()
extra = {}
if scenario == "resume":
    old = '    syncer.start()\n    lib.wait_heads([syncer], head, timeout=3600, stall=300 if mode == "full" else None)\n'
    assert old in src
    new = '''    syncer.s.verbosity = 5
    _resumed = False
    for _attempt in range(6):
        syncer.start()
        _t = time.time()
        while time.time() - _t < 60 and "Scheduled account sync task" not in open(syncer.logfile, errors="replace").read():
            time.sleep(0.05)
        time.sleep(0.4 * _attempt)  # later attempts let the sync download more first
        syncer.stop()
        _copy = syncer.s.datadir + "-status"
        shutil.rmtree(_copy, ignore_errors=True)
        shutil.copytree(syncer.s.datadir, _copy)
        _p = subprocess.run([lib.GO_GETH, "--datadir", _copy, "--nousb", "db", "get", "%s"], stdout=subprocess.PIPE, stderr=subprocess.STDOUT, timeout=300)
        shutil.rmtree(_copy, ignore_errors=True)
        _txt = _p.stdout.decode(errors="replace")
        _m = re.search(r"key 0x[0-9a-f]+: 0x([0-9a-f]+)", _txt)
        _st = json.loads(bytes.fromhex(_m.group(1))) if _m else None
        _pending = len(_st["Tasks"]) if _st else 0
        row.event("interrupted", attempt=_attempt, pending_account_tasks=_pending, accounts_synced=(_st or {}).get("AccountSynced"))
        if _pending:
            _resumed = True
            break
        syncer.init()
    row.check("syncer-interrupted-mid-snap-sync(pending-account-tasks-persisted)", _resumed, {"attempts": _attempt + 1})
    syncer.start()
    t = time.time()
    lib.wait_heads([syncer], head, timeout=3600)
''' % STATUS_KEY
    src = src.replace(old, new, 1)
    src = "import re\n" + src

sys.argv = ["run.py", "--row", "I-SYNC-SNAP", "--a", "%s=%s" % a_side, "--b", "rust=" + rust, "--workdir", os.path.join(work, "w"), "--out", out, "--keep"]
sys.path.insert(0, INTEROP)
os.chdir(INTEROP)
try:
    exec(compile(src, os.path.join(INTEROP, "run.py"), "exec"), {"__name__": "__main__", "__file__": os.path.join(INTEROP, "run.py")})
except SystemExit:
    pass
r = json.load(open(out))
failed = [k for k, v in r["checks"].items() if not v["pass"]]
log = ""
for fn in sorted(os.listdir(os.path.join(work, "w"))):
    if fn.startswith("syncB") and fn.endswith(".log"):
        log = open(os.path.join(work, "w", fn), errors="replace").read()
snap = [l[:160] for l in log.splitlines() if re.search(r"[Ss]napshot sync|State sync in progress|State heal|Snap", l)][:6]
print(json.dumps({"verdict": r["verdict"], "failed": failed, "checks": len(r["checks"]), "snap_log": snap}))
sys.exit(0 if r["verdict"] == "PASS" else 1)
