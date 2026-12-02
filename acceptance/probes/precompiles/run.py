#!/usr/bin/env python3
"""Audit 1 probe: precompile edge cases through `evm --json run`, Go vs Rust binary.
Usage: run.py GO_EVM RS_EVM  -> prints per-case DIFF lines and a summary; exit 1 on any diff.
Each case runs code that copies calldata, STATICCALLs precompile ADDR with all remaining gas
and returns the returndata; stdout (trace + result), stderr and exit code are compared."""
import random, re, subprocess, sys

GO, RS = sys.argv[1], sys.argv[2]
r = random.Random(20261202)

def code(addr):
    return ("36600060003760006000366000" + "60%02x" % addr + "5afa" + "3d600060003e" + "3d6000f3")

def w(n):  # 32-byte big-endian word
    return "%064x" % n

cases = []
def add(addr, data, gas=None):
    cases.append((addr, data, gas))

for addr in range(1, 10):
    add(addr, "")
    for n in (1, 31, 32, 33, 63, 64, 65, 127, 128, 129, 191, 192, 193, 212, 213, 214, 256):
        add(addr, "".join("%02x" % r.randrange(256) for _ in range(n)))
    add(addr, "00" * 128)
    add(addr, "ff" * 192)
# ecrecover: valid-looking v values
h = "".join("%02x" % r.randrange(256) for _ in range(32))
for v in (0, 1, 26, 27, 28, 29, 2**255):
    add(1, h + w(v) + w(r.getrandbits(256)) + w(r.getrandbits(256)))
# modexp: length headers incl. huge and zero modulus
for bl, el, ml in ((0, 0, 0), (1, 1, 1), (32, 32, 32), (0, 32, 0), (1, 2**32, 1), (2**255, 1, 1), (1, 1, 2**64), (64, 64, 64)):
    body = "".join("%02x" % r.randrange(256) for _ in range(min(bl, 64) + min(el, 64) + min(ml, 64)))
    add(5, w(bl) + w(el) + w(ml) + body)
add(5, w(1) + w(1) + w(1) + "02" + "03" + "00")  # zero modulus
add(5, w(32) + w(32) + w(32) + w(3) + "ff" * 32 + w(2**255 - 19))
# bn256: identity, generator, invalid point
G = w(1) + w(2)
add(6, G + G); add(6, w(0) * 4); add(6, G + w(1) + w(3)); add(7, G + w(2)); add(7, G + "ff" * 32); add(7, w(1) + w(3) + w(5))
add(8, ""); add(8, "00" * 192); add(8, "00" * 191); add(8, G + "00" * 128)
# blake2f: rounds, final flag
for rounds, f in ((0, 1), (1, 0), (12, 1), (12, 2), (2**32 - 1, 1)):
    add(9, "%08x" % rounds + "11" * 64 + "22" * 128 + "33" * 16 + "%02x" % f)
add(9, "%08x" % 12 + "11" * 212)  # wrong length
# low gas
for addr in range(1, 10):
    add(addr, "00" * 64, gas=30)
    add(addr, "00" * 64, gas=700)

def run(binary, addr, data, gas):
    args = [binary, "--json", "--code", code(addr)]
    if data:
        args += ["--input", data]
    if gas:
        args += ["--gas", str(gas)]
    args.append("run")
    p = subprocess.run(args, capture_output=True, text=True)
    out = re.sub(r'"time":\d+', '"time":T', p.stdout)
    return out, p.stderr, p.returncode

bad = 0
for i, (addr, data, gas) in enumerate(cases):
    a, b = run(GO, addr, data, gas), run(RS, addr, data, gas)
    if a != b:
        bad += 1
        print("DIFF case %d addr %d gas %s input %s..." % (i, addr, gas, data[:40]))
        for x, y, k in zip(a, b, ("stdout", "stderr", "rc")):
            if x != y:
                print("  %s go: %s\n  %s rs: %s" % (k, str(x)[-300:], k, str(y)[-300:]))
print("cases=%d identical=%d diff=%d" % (len(cases), len(cases) - bad, bad))
sys.exit(1 if bad else 0)
