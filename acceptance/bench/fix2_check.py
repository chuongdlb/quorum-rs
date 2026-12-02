#!/usr/bin/env python3
"""F-FIX-2: state-test check that does not trust the binary's own "pass" flag.

Usage: fix2_check.py --evm BIN [--out FILE.json] [--files LIST ...] [--max-trace-mb 200]

Runs `evm --json statetest <file>` for every file of the lists (default: inputs/w1-files.txt and
inputs/fix2-sample.txt). The harness itself:
  * collects every `{"stateRoot": "..."}` line the binary prints (one per executed subtest) and
    checks each root is one of the fixture's post-state hashes for that file;
  * splits the JSON trace stream at those lines, removes the wall-clock "time" field, hashes
    every segment, and records the multiset of (stateRoot, trace-hash) pairs per file.
Two result files (oracle vs candidate) are compared with --compare A.json B.json: PASS iff
every file has the same multiset, the same exit code, and no root outside the fixture.
Go iterates subtests in map order, so only multisets are compared.
"""
import argparse
import hashlib
import json
import os
import subprocess
import sys
import tempfile

sys.path.insert(0, os.path.join(os.path.dirname(os.path.abspath(__file__)), "lib"))
from common import FIXTURES, ROOT, clean_env  # noqa: E402


def fixture_roots(path):
    doc = json.load(open(path))
    roots = set()
    for t in doc.values():
        for fork, posts in t.get("post", {}).items():
            for p in posts:
                roots.add(p["hash"].lower().replace("0x", ""))
    return roots


def run_file(evm, path, max_bytes):
    # stdout goes to a temp file: reading only stderr from two pipes deadlocks once the
    # binary's stdout (the results list) exceeds the pipe buffer (found in audit 1).
    outf = tempfile.TemporaryFile()
    p = subprocess.Popen([evm, "--json", "statetest", path], stdout=outf, stderr=subprocess.PIPE,
                         env=clean_env())
    pairs, h, total, truncated = [], hashlib.sha256(), 0, False
    for raw in p.stderr:
        total += len(raw)
        if total > max_bytes:
            truncated = True
            p.kill()
            break
        line = raw.strip()
        if line.startswith(b'{"stateRoot"'):
            root = json.loads(line)["stateRoot"].lower().replace("0x", "")
            pairs.append([root, h.hexdigest()])
            h = hashlib.sha256()
            continue
        if line.startswith(b"{"):
            try:
                o = json.loads(line)
                o.pop("time", None)
                line = json.dumps(o, sort_keys=True).encode()
            except ValueError:
                pass
        h.update(line + b"\n")
    if truncated:
        p.stderr.close()
    rc = p.wait()
    outf.seek(0)
    out = outf.read()
    outf.close()
    try:
        results = sorted((r["name"], r["fork"], r["pass"]) for r in json.loads(out))
    except Exception:
        results = None
    return {"exit_code": rc, "pairs": sorted(pairs), "truncated": truncated, "results": results}


def main():
    ap = argparse.ArgumentParser()
    ap.add_argument("--evm")
    ap.add_argument("--out")
    ap.add_argument("--files", action="append")
    ap.add_argument("--max-trace-mb", type=int, default=200)
    ap.add_argument("--compare", nargs=2)
    a = ap.parse_args()
    if a.compare:
        A, B = (json.load(open(x)) for x in a.compare)
        diffs = [f for f in A["files"] if A["files"][f] != B["files"].get(f)]
        bad_roots = {k: v for k, v in B.get("roots_not_in_fixture", {}).items() if v}
        print(json.dumps({"files": len(A["files"]), "differing_files": diffs[:50], "n_differing": len(diffs),
                          "candidate_roots_not_in_fixture": bad_roots}, indent=1))
        sys.exit(0 if not diffs and not bad_roots and set(A["files"]) <= set(B["files"]) else 1)
    lists = a.files or [os.path.join(ROOT, "inputs", "w1-files.txt"), os.path.join(ROOT, "inputs", "fix2-sample.txt")]
    files = []
    for l in lists:
        files += [x.split(None, 1)[1].strip() for x in open(l) if x.strip() and not x.startswith("#")]
    doc = {"evm": a.evm, "files": {}, "roots_not_in_fixture": {}, "truncated": []}
    for rel in files:
        path = os.path.join(FIXTURES, "GeneralStateTests", rel)
        r = run_file(a.evm, path, a.max_trace_mb << 20)
        if r["truncated"]:
            doc["truncated"].append(rel)
            continue
        allowed = fixture_roots(path)
        doc["roots_not_in_fixture"][rel] = [p[0] for p in r["pairs"] if p[0] not in allowed]
        doc["files"][rel] = {"exit_code": r["exit_code"], "pairs": r["pairs"], "results": r["results"]}
    with open(a.out, "w") as f:
        json.dump(doc, f, sort_keys=True)
    print(f"files={len(doc['files'])} truncated={len(doc['truncated'])} "
          f"roots_not_in_fixture={sum(len(v) for v in doc['roots_not_in_fixture'].values())}")


if __name__ == "__main__":
    main()
