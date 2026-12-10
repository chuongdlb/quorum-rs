"""A Rust geth started on an empty datadir with `--syncmode fast` syncs a Go node's chain (the
3000 block clique chain of the interop inputs) and its head, every block hash/state root/receipts
root and the head state (proofs, balances, calls) equal the Go node's.

This runs the harness row I-SYNC-SNAP with the syncer's mode changed to `fast` (the harness is the
auditor's and stays untouched: its source is read and the mode string replaced in memory).
Usage: smoke_fast_sync.py <dir containing the Rust geth> [workdir]
Prints the row's result JSON line {"verdict": ..., "failed": [...], "fast_sync_log": [...]}."""
import json, os, re, subprocess, sys, tempfile

HERE = os.path.dirname(os.path.abspath(__file__))
INTEROP = os.path.normpath(os.path.join(HERE, "..", "..", "..", "acceptance", "interop"))
GO = "/Users/henry/source/quorum-rs-toolchain/gobin/geth"

src = open(os.path.join(INTEROP, "run.py")).read()
# the I-SYNC-SNAP row with `fast` as the syncer's mode: the source keeps sealing (a Go node that
# imported its chain serves only recent states, and the pivot of a fast sync is head-64)
for old, new in (('sync_row(row, "snap")', 'sync_row(row, "fast")'), ('validator=(mode == "snap")', 'validator=(mode in ("snap", "fast"))'),
                 ('if mode == "snap":\n        head_now', 'if mode in ("snap", "fast"):\n        head_now'), ('hex(head_now) if mode == "snap"', 'hex(head_now) if mode in ("snap", "fast")')):
    # the auditor's row may already carry the change (the harness is theirs): then there is nothing to replace
    assert old in src or new in src, old
    src = src.replace(old, new)
# eth_syncing of the syncer must report false once its head is the source's (polled for 60 s)
ev = 'row.event("synced", seconds=round(time.time() - t, 1))'
assert ev in src
if "syncer-eth_syncing-false-at-head" not in src:
  src = src.replace(ev, ev + """
    _t = time.time(); _s = syncer.rpc().call("eth_syncing")
    while _s is not False and time.time() - _t < 60:
        time.sleep(1); _s = syncer.rpc().call("eth_syncing")
    row.check("syncer-eth_syncing-false-at-head", _s is False, _s)""", 1)
work = sys.argv[2] if len(sys.argv) > 2 else tempfile.mkdtemp(prefix="geth-fast-")
os.makedirs(work, exist_ok=True)
out = os.path.join(work, "result.json")
rust = os.path.join(sys.argv[1], "geth") + ":" + os.path.join(INTEROP, "adapters", "rust.py")
sys.argv = ["run.py", "--row", "I-SYNC-SNAP", "--a", "go=" + GO, "--b", "rust=" + rust, "--workdir", os.path.join(work, "w"), "--out", out, "--keep"]
sys.path.insert(0, INTEROP)
os.chdir(INTEROP)
try:
    exec(compile(src, os.path.join(INTEROP, "run.py"), "exec"), {"__name__": "__main__", "__file__": os.path.join(INTEROP, "run.py")})
except SystemExit:
    pass
r = json.load(open(out))
failed = [k for k, v in r["checks"].items() if not v["pass"]]
log = ""
for fn in os.listdir(os.path.join(work, "w")):
    if fn.startswith("syncB") and fn.endswith(".log"):
        log = open(os.path.join(work, "w", fn), errors="replace").read()
fast = [l[:160] for l in log.splitlines() if re.search(r"[Ff]ast sync|state sync|Imported new state|pivot", l)][:6]
print(json.dumps({"verdict": r["verdict"], "failed": failed, "checks": len(r["checks"]), "fast_sync_log": fast}))
sys.exit(0 if r["verdict"] == "PASS" and fast else 1)
