#!/usr/bin/env python3
"""Assemble the W2 EVM programs (python3 stdlib only).

W2a cpu.hex : loop N times: acc = (keccak(acc)+cnt)^2 mod p; sstore(cnt & 7, acc); return acc
W2b mem.hex : mstore(off, off) for every 32-byte word of the first M bytes (M = 256 MiB),
              then return keccak(memory[0:M])
Usage: gen_programs.py OUTDIR [--iters N] [--mem-bytes M]
"""
import os, sys

OP = dict(STOP=0x00, ADD=0x01, MUL=0x02, SUB=0x03, MULMOD=0x09, LT=0x10, GT=0x11, EQ=0x14, AND=0x16,
          SHA3=0x20, POP=0x50, MSTORE=0x52, SLOAD=0x54, SSTORE=0x55, JUMP=0x56, JUMPI=0x57,
          JUMPDEST=0x5b, DUP1=0x80, DUP2=0x81, DUP3=0x82, SWAP1=0x90, RETURN=0xf3)


def assemble(prog):
    """prog: list of opcode names, ('PUSH', nbytes, int|label) and ('LABEL', name)."""
    # two passes for labels
    def size(item):
        if isinstance(item, tuple):
            if item[0] == "LABEL":
                return 0
            return 1 + item[1]
        return 1
    labels, pc = {}, 0
    for it in prog:
        if isinstance(it, tuple) and it[0] == "LABEL":
            labels[it[1]] = pc
        pc += size(it)
    out = bytearray()
    for it in prog:
        if isinstance(it, tuple):
            if it[0] == "LABEL":
                continue
            _, n, v = it
            if isinstance(v, str):
                v = labels[v]
            out.append(0x5f + n)
            out += v.to_bytes(n, "big")
        else:
            out.append(OP[it])
    return bytes(out)


P = 2**255 - 19


def cpu_program(iters):
    return assemble([
        ("PUSH", 4, iters), ("PUSH", 1, 0),
        ("LABEL", "loop"), "JUMPDEST",
        ("PUSH", 1, 0), "MSTORE",
        ("PUSH", 1, 0x20), ("PUSH", 1, 0), "SHA3",
        "DUP2", "ADD",
        ("PUSH", 32, P), "DUP2", "DUP1", "MULMOD", "SWAP1", "POP",
        "DUP1", "DUP3", ("PUSH", 1, 7), "AND", "SSTORE",
        "SWAP1", ("PUSH", 1, 1), "SWAP1", "SUB",
        "SWAP1", "DUP2", ("PUSH", 1, "loop"), "JUMPI",
        ("PUSH", 1, 0), "MSTORE", ("PUSH", 1, 0x20), ("PUSH", 1, 0), "RETURN",
    ])


def mem_program(m):
    return assemble([
        ("PUSH", 1, 0),
        ("LABEL", "loop"), "JUMPDEST",
        "DUP1", "DUP1", "MSTORE",
        ("PUSH", 1, 0x20), "ADD",
        "DUP1", ("PUSH", 4, m), "GT",
        ("PUSH", 1, "loop"), "JUMPI",
        "POP",
        ("PUSH", 4, m), ("PUSH", 1, 0), "SHA3",
        ("PUSH", 1, 0), "MSTORE", ("PUSH", 1, 0x20), ("PUSH", 1, 0), "RETURN",
    ])


def main():
    a = sys.argv[1:]
    if not a:
        print(__doc__); sys.exit(2)
    out = a[0]
    iters = int(a[a.index("--iters") + 1]) if "--iters" in a else 1_000_000
    mem = int(a[a.index("--mem-bytes") + 1]) if "--mem-bytes" in a else 256 * 1024 * 1024
    os.makedirs(out, exist_ok=True)
    with open(os.path.join(out, "w2a-cpu.hex"), "w") as f:
        f.write(cpu_program(iters).hex())
    with open(os.path.join(out, "w2b-mem.hex"), "w") as f:
        f.write(mem_program(mem).hex())


if __name__ == "__main__":
    main()
