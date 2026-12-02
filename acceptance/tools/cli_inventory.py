#!/usr/bin/env python3
"""Walk a CLI binary's --help tree and emit a normalized JSON inventory.

Usage: cli_inventory.py BINARY [--name NAME] [--out FILE]

Works for urfave/cli v1 programs (geth, evm, clef, abigen, puppeth, devp2p, p2psim,
checkpoint-admin, ethkey) and Go `flag` programs (bootnode, rlpdump, faucet, abidump).
HOME is pinned to a fixed directory so default paths are comparable between binaries.

The inventory records, for every command path: the sub-commands (with aliases), every
flag (with aliases) and its "(default: ...)" text, plus a sha256 of the raw help text.
Comparison between two inventories is done by compare_cli.py.
"""
import hashlib, json, os, re, subprocess, sys

FAKE_HOME = os.environ.get("ACCEPTANCE_FAKE_HOME", "/Users/henry/source/quorum-rs-toolchain/scratch/auditor/fakehome")
FLAG_RE = re.compile(r"^\s{0,40}(-{1,2}[A-Za-z0-9][\w.\-]*(?:\s*,\s*-{1,2}[A-Za-z0-9][\w.\-]*)*)(?:\s+(value|string|int|uint|duration|float|[a-z]+))?(.*)$")
CMD_SECTION_RE = re.compile(r"^\s*COMMANDS:\s*$")
SECTION_RE = re.compile(r"^\S.*:\s*$|^\s{0,3}[A-Z][A-Z /\-]+:\s*$")
DEFAULT_RE = re.compile(r"\(default: (.*)\)\s*$")


def run_help(binary, path):
    env = dict(os.environ)
    env["HOME"] = FAKE_HOME
    env["PRIVATE_CONFIG"] = "ignore"
    env.pop("ETHEREUM_SOCKET", None)
    p = subprocess.run([binary] + path + ["--help"], stdout=subprocess.PIPE, stderr=subprocess.STDOUT,
                       env=env, timeout=60, stdin=subprocess.DEVNULL)
    return p.returncode, p.stdout.decode("utf-8", "replace")


def parse(text):
    cmds, flags = [], {}
    in_cmds = False
    for line in text.splitlines():
        if CMD_SECTION_RE.match(line):
            in_cmds = True
            continue
        if in_cmds:
            if not line.strip():
                continue
            if SECTION_RE.match(line) and not line.startswith("   "):
                in_cmds = False
            elif line.strip().endswith(":") and line.strip()[:-1].replace(" ", "").isupper():
                continue  # category header inside COMMANDS (e.g. "MISCELLANEOUS COMMANDS:")
            else:
                m = re.match(r"^\s+(\S+(?:, \S+)*)(?:\s{2,}(.*))?$", line)
                if m and not m.group(1).startswith("-"):
                    names = [n.strip() for n in m.group(1).split(",")]
                    cmds.append({"names": names, "usage": (m.group(2) or "").strip()})
                    continue
                in_cmds = False
        m = FLAG_RE.match(line)
        if m:
            names = [n.strip().lstrip("-") for n in m.group(1).split(",")]
            rest = (m.group(3) or "")
            d = DEFAULT_RE.search(rest)
            key = names[0]
            flags[key] = {"aliases": names[1:], "takes_value": bool(m.group(2)),
                          "default": d.group(1) if d else None}
    return cmds, flags


def walk(binary, path, out, depth=0):
    rc, text = run_help(binary, path)
    cmds, flags = parse(text)
    out[" ".join(path) or "<root>"] = {
        "exit_code": rc,
        "commands": sorted([c["names"] for c in cmds]),
        "flags": dict(sorted(flags.items())),
        "help_sha256": hashlib.sha256(text.encode()).hexdigest(),
        "help_lines": len(text.splitlines()),
    }
    if depth >= 4:
        return
    for c in cmds:
        name = c["names"][0]
        if name in ("help", "h"):
            continue
        walk(binary, path + [name], out, depth + 1)


def main():
    args = sys.argv[1:]
    if not args:
        print(__doc__)
        sys.exit(2)
    binary = args[0]
    name = os.path.basename(binary)
    outf = None
    if "--name" in args:
        name = args[args.index("--name") + 1]
    if "--out" in args:
        outf = args[args.index("--out") + 1]
    os.makedirs(FAKE_HOME, exist_ok=True)
    out = {}
    walk(binary, [], out)
    doc = {"binary": name, "commands": out}
    s = json.dumps(doc, indent=1, sort_keys=True)
    if outf:
        with open(outf, "w") as f:
            f.write(s + "\n")
    else:
        print(s)


if __name__ == "__main__":
    main()
