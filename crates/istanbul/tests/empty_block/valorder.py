#!/usr/bin/env python3
"""valorder.py ADDR... : the validator order Go's QBFT uses in the two situations that exist.

* a set built after startQBFT (fresh start, never restarted): ValidatorSortByByte, the raw address bytes;
* a set loaded from a stored snapshot (every restart, every checkpoint load): ValidatorSortByString, the ASCII order of
  the EIP-55 checksummed hex string (upper case letters sort before lower case ones).

Addresses may be given in any case (RPC prints lower case); they are checksummed here (keccak-256, no dependency).
If the two orders differ, a validator restarted from a stored snapshot proposes at different turns than the nodes that
did not restart until they restart too. Exit status 0: same order, 1: different order.
"""
import sys

_RC = [0x0000000000000001, 0x0000000000008082, 0x800000000000808A, 0x8000000080008000, 0x000000000000808B, 0x0000000080000001,
       0x8000000080008081, 0x8000000000008009, 0x000000000000008A, 0x0000000000000088, 0x0000000080008009, 0x000000008000000A,
       0x000000008000808B, 0x800000000000008B, 0x8000000000008089, 0x8000000000008003, 0x8000000000008002, 0x8000000000000080,
       0x000000000000800A, 0x800000008000000A, 0x8000000080008081, 0x8000000000008080, 0x0000000080000001, 0x8000000080008008]
_ROT = [[0, 36, 3, 41, 18], [1, 44, 10, 45, 2], [62, 6, 43, 15, 61], [28, 55, 25, 21, 56], [27, 20, 39, 8, 14]]
_M = (1 << 64) - 1


def _rol(x, n):
    n %= 64
    return ((x << n) | (x >> (64 - n))) & _M if n else x


def _f(a):
    for rc in _RC:
        c = [a[x][0] ^ a[x][1] ^ a[x][2] ^ a[x][3] ^ a[x][4] for x in range(5)]
        d = [c[(x - 1) % 5] ^ _rol(c[(x + 1) % 5], 1) for x in range(5)]
        a = [[a[x][y] ^ d[x] for y in range(5)] for x in range(5)]
        b = [[0] * 5 for _ in range(5)]
        for x in range(5):
            for y in range(5):
                b[y][(2 * x + 3 * y) % 5] = _rol(a[x][y], _ROT[x][y])
        a = [[b[x][y] ^ ((~b[(x + 1) % 5][y]) & b[(x + 2) % 5][y]) for y in range(5)] for x in range(5)]
        a[0][0] ^= rc
    return a


def keccak256(data: bytes) -> bytes:
    rate = 136
    p = bytearray(data) + b"\x01"
    while len(p) % rate:
        p += b"\x00"
    p[-1] |= 0x80
    a = [[0] * 5 for _ in range(5)]
    for off in range(0, len(p), rate):
        blk = p[off:off + rate]
        for i in range(rate // 8):
            a[i % 5][i // 5] ^= int.from_bytes(blk[8 * i:8 * i + 8], "little")
        a = _f(a)
    out = b"".join(a[i % 5][i // 5].to_bytes(8, "little") for i in range(4))
    return out[:32]


def checksum(addr: str) -> str:
    h = addr.lower().replace("0x", "")
    d = keccak256(h.encode()).hex()
    return "0x" + "".join(c.upper() if int(d[i], 16) >= 8 else c for i, c in enumerate(h))


if __name__ == "__main__":
    assert keccak256(b"").hex() == "c5d2460186f7233c927e7db2dcc703c0e500b653ca82273b7bfad8045d85a470"
    assert checksum("0x5aaeb6053f3e94c9b9a09f33669435e7ef1beaed") == "0x5aAeb6053F3E94C9b9A09f33669435E7Ef1BeAed"
    addrs = [checksum(a) for a in sys.argv[1:]]
    by_byte = sorted(addrs, key=lambda a: bytes.fromhex(a[2:]))
    by_str = sorted(addrs)
    print("by byte  :", " ".join(a[:8] for a in by_byte))
    print("by string:", " ".join(a[:8] for a in by_str))
    if by_byte == by_str:
        print("SAME ORDER")
        sys.exit(0)
    print("DIFFERENT ORDER: a restart from a stored snapshot changes the proposer rotation")
    sys.exit(1)
