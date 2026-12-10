#!/usr/bin/env python3
"""Match Go exported symbols (symtool output) against a Rust crate's source by naming convention.
Usage: match.py GO_PKG_DIR RUST_DIR [RUST_DIR...]  -> TSV: status kind name recv go_pos rust_hit"""
import os, re, subprocess, sys

SYMTOOL = os.path.join(os.path.dirname(os.path.abspath(__file__)), "symtool")
TRAITY = {"String", "Error", "MarshalJSON", "UnmarshalJSON", "MarshalText", "UnmarshalText", "EncodeRLP", "DecodeRLP",
          "Len", "Less", "Swap", "Format", "GoString", "TerminalString", "Unwrap", "Is", "Push", "Pop", "ErrorCode",
          "ErrorData", "MarshalBinary", "UnmarshalBinary", "MarshalTOML", "UnmarshalTOML", "Cmp", "Equal"}


def snake(n):
    s = re.sub(r"([A-Z]+)([A-Z][a-z])", r"\1_\2", n)
    s = re.sub(r"([a-z0-9])([A-Z])", r"\1_\2", s)
    return s.lower()


def rust_src(dirs):
    txt = []
    for d in dirs:
        for root, _, files in os.walk(d):
            if "/target" in root or "/tests" in root or root.endswith("/tests") or "/examples" in root or "/benches" in root:
                continue
            for f in files:
                if f.endswith(".rs") and not re.search(r"(^tests?\.rs$|_tests?\.rs$|^test_|diff_tests)", f):
                    txt.append(open(os.path.join(root, f), errors="replace").read())
    return "\n".join(txt)


def main():
    go, rdirs = sys.argv[1], sys.argv[2:]
    out = subprocess.run([SYMTOOL, go] + (["-all"] if os.environ.get("ALL") else []), capture_output=True, text=True).stdout
    src = rust_src(rdirs)
    fns = set(re.findall(r"\bfn\s+([A-Za-z_][A-Za-z0-9_]*)", src))
    types = set(re.findall(r"\b(?:struct|enum|type|trait|union)\s+([A-Za-z_][A-Za-z0-9_]*)", src))
    consts = set(re.findall(r"\b(?:const|static)\s+([A-Za-z_][A-Za-z0-9_]*)", src))
    words = set(re.findall(r"[A-Za-z_][A-Za-z0-9_]*", src))
    for line in out.splitlines():
        kind, name, recv, pos = (line.split("\t") + ["", "", "", ""])[:4]
        sn = snake(name)
        hit = ""
        if kind in ("func", "method"):
            if name in TRAITY:
                status = "trait"
            elif sn in fns or name in fns:
                status, hit = "ok", sn
            elif name.startswith("New") and (("new_" + snake(name[3:])) in fns or (name[3:] in types and "new" in fns) or name[3:] == "" and "new" in fns):
                status, hit = "ok", "new"
            elif kind == "method" and (sn.removeprefix("get_") in fns):
                status, hit = "ok?", sn.removeprefix("get_")
            elif sn in words or name in words:
                status, hit = "word", sn
            else:
                status = "ABSENT"
        elif kind == "type":
            if name in types:
                status, hit = "ok", name
            elif name in words:
                status, hit = "word", name
            else:
                status = "ABSENT"
        else:
            up = sn.upper()
            if up in consts or name in consts or sn in fns or name in types:
                status, hit = "ok", up
            elif up in words or name in words or sn in words:
                status, hit = "word", up
            else:
                status = "ABSENT"
        print(f"{status}\t{kind}\t{name}\t{recv}\t{pos}\t{hit}")


if __name__ == "__main__":
    main()
