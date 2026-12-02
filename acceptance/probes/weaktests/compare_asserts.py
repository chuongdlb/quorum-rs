#!/usr/bin/env python3
"""Sampler for ported tests that may assert less than the Go original (audit 3, B).

For each Go test function `TestFooBar` (and Go test helper `testFooBar(t, ...)`) in the given
Go files, finds the Rust test `foo_bar`
(any `fn foo_bar(` under the given Rust files) and counts check statements in both bodies:

  Go:   t.Fatal* t.Error* require.* assert.* (and `panic(`)
  Rust: assert!* assert_eq!* assert_ne!* assert_*( check_*( panic!* .expect( .unwrap_err( unreachable!

Helpers are not followed, so the counts are only a ranking signal for manual reading: the
output lists every pair with the Rust/Go ratio, lowest first, and Go tests without a Rust
function of that name.

Usage: compare_asserts.py --go GOFILE... --rs RSFILE...
"""
import argparse
import re

GO_CHECK = re.compile(r"\bt\.(Fatal|Fatalf|Error|Errorf|FailNow|Fail)\b|\brequire\.\w+\(|\bassert\.\w+\(|\bpanic\(")
RS_CHECK = re.compile(r"\bassert(_eq|_ne)?!|\bassert_\w+\(|\bcheck_\w+\(|\bpanic!|\.expect\(|\.unwrap_err\(|\bunreachable!|\bexpect_err\(")


def snake(name):
    s = re.sub(r"(?<=[a-z0-9])([A-Z])", r"_\1", name)
    s = re.sub(r"(?<=[A-Z])([A-Z][a-z])", r"_\1", s)
    return s.lower()


def bodies(text, header_re):
    out = {}
    for m in header_re.finditer(text):
        i = text.index("{", m.end() - 1)
        depth = 0
        for j in range(i, len(text)):
            if text[j] == "{":
                depth += 1
            elif text[j] == "}":
                depth -= 1
                if depth == 0:
                    out[m.group(1)] = text[i:j + 1]
                    break
    return out


def main():
    ap = argparse.ArgumentParser()
    ap.add_argument("--go", nargs="+", required=True)
    ap.add_argument("--rs", nargs="+", required=True)
    a = ap.parse_args()
    go = {}
    for f in a.go:
        go.update(bodies(open(f).read(), re.compile(r"^func ([Tt]est\w+)\(t \*testing\.T[^)]*\)\s*\{", re.M)))
    rs = {}
    for f in a.rs:
        rs.update(bodies(open(f).read(), re.compile(r"^\s*(?:pub\s+)?(?:async\s+)?fn (\w+)\s*\([^)]*\)[^{;]*\{", re.M)))
    rows, missing = [], []
    for name, body in go.items():
        r = snake(name[4:])  # TestFoo and testFoo (Go helpers) both map to foo
        cands = [r, "test_" + r]
        hit = next((c for c in cands if c in rs), None)
        if hit is None:
            missing.append(name)
            continue
        g = len(GO_CHECK.findall(body))
        c = len(RS_CHECK.findall(rs[hit]))
        rows.append((c / g if g else float("inf"), name, hit, g, c))
    rows.sort()
    print("ratio  go  rust  go-test -> rust-fn")
    for ratio, name, hit, g, c in rows:
        print(f"{ratio:5.2f} {g:3d} {c:5d}  {name} -> {hit}")
    print(f"\n{len(rows)} paired, {len(missing)} Go tests without a same-name Rust fn: {' '.join(sorted(missing))}")


if __name__ == "__main__":
    main()
