#!/usr/bin/env python3
"""Audit 1: compare Go vs Rust outputs of the RLP typed-decoder probe.
Usage: classify.py GO.out RS.out -> outcome table and error-text buckets:
  same / typename-only (equal after removing type names) / context-only (Go text = Rust text +
  ", decoding into ...") / context+typename / base-message (anything else)."""
import collections, re, sys

g = [l.rstrip("\n").split("\t") for l in open(sys.argv[1])]
r = [l.rstrip("\n").split("\t") for l in open(sys.argv[2])]
assert len(g) == len(r)
TYPE = re.compile(r"\b(for|into) \S+")

def strip_ctx(s):
    return s.split(", decoding into ")[0]

out = collections.Counter(); buckets = collections.Counter(); ex = collections.defaultdict(collections.Counter)
for a, b in zip(g, r):
    kind = a[1]
    if a[2] != b[2]:
        out[(kind, "go " + a[2], "rust " + b[2])] += 1
        continue
    if a[2] == "ok":
        out[(kind, "both ok", "same" if a[3:] == b[3:] else "DIFFERENT")] += 1
        continue
    ga, rb = a[3], b[3]
    if ga == rb:
        k = "same"
    elif TYPE.sub("", ga) == TYPE.sub("", rb):
        k = "typename-only"
    elif strip_ctx(ga) == rb:
        k = "context-only"
    elif TYPE.sub("", strip_ctx(ga)) == TYPE.sub("", rb):
        k = "context+typename"
    else:
        k = "base-message"
    buckets[(kind, k)] += 1
    if k == "base-message":
        ex[kind][(strip_ctx(ga)[:80], rb[:80])] += 1
for k, v in sorted(out.items()):
    print(v, *k)
print()
tot = collections.Counter()
for (kind, k), v in sorted(buckets.items()):
    print(v, kind, k); tot[k] += v
print("TOTAL", dict(tot))
print()
for kind, c in ex.items():
    for (x, y), v in c.most_common(5):
        print(v, kind, "| go:", x, "| rust:", y)
