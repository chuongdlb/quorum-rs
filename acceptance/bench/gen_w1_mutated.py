#!/usr/bin/env python3
"""Make the W1 inputs: copies of the W1 GeneralStateTests files in which every expected
post-state root (`hash`) is replaced by 0xff..ff.

Why: in plain mode `evm statetest` prints only name/fork/pass, so a binary that printed
"pass": true without executing would reproduce Go's output. With the expected root mutated, Go
reports for every executed subtest `post state root mismatch: got <computed root>, want ff..ff`
(tests/state_test_util.go:162), so the W1 digest contains the computed post-state root of every
subtest, which can only be obtained by executing it. The EVM work is identical to the
unmutated files (logs are then not compared; F-FIX-1/F-FIX-2 cover logs).

Usage: gen_w1_mutated.py [--hash-only] OUTDIR   (prints the aggregate sha256 recorded in MANIFEST.sha256)
"""
import hashlib, json, os, sys
sys.path.insert(0, os.path.join(os.path.dirname(os.path.abspath(__file__)), "lib"))
from common import FIXTURES, ROOT  # noqa: E402

hash_only = sys.argv[1] == "--hash-only"
out = sys.argv[-1]
agg = hashlib.sha256()
for line in open(os.path.join(ROOT, "inputs", "w1-files.txt")):
    if not line.strip() or line.startswith("#"):
        continue
    rel = line.split(None, 1)[1].strip()
    doc = json.load(open(os.path.join(FIXTURES, "GeneralStateTests", rel)))
    for t in doc.values():
        for posts in t.get("post", {}).values():
            for p in posts:
                p["hash"] = "0x" + "ff" * 32
    dst = os.path.join(out, rel)
    if hash_only:  # verify an existing output dir: hash the files as they are on disk
        data = open(dst, "rb").read() if os.path.exists(dst) else b"missing"
    else:
        os.makedirs(os.path.dirname(dst), exist_ok=True)
        data = json.dumps(doc, indent=1).encode()
        with open(dst, "wb") as f:
            f.write(data)
    agg.update(rel.encode() + b"\0" + hashlib.sha256(data).digest())
print(agg.hexdigest())
