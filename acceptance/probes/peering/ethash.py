#!/usr/bin/env python3
"""Ethash: a short real-PoW chain made by Go code, imported by the candidate (audit 4, B).

GoQuorum's geth will not run a node without clique/istanbul/raft ("Consensus not specified.
Exiting!!", also with isQuorum false), so neither a Go ethash miner nor a Go ethash sync source
exists. The chain is made by ethashgen (core.GenerateChain + ethash.Seal in ModeNormal, full
DAG; genesis: chainId 2027, ethash, difficulty 0x20000; one transfer per block).

1. Go `import` of the chain (control): head N.
2. Candidate `import` into a fresh datadir: head hash and state root must equal Go's.
3. Negative: the same file with one bit of the last block's nonce flipped (the last block, so
   that no child's parent hash breaks; all other bytes unchanged, so the only defect is the proof of work). Go and the candidate
   import it; the candidate must end where Go ends (equal exports). GoQuorum's
   CreateConsensusEngine gives every chain without clique/istanbul `ethash.NewFullFaker()`,
   which checks no proof of work, so Go is expected to import all N blocks here; a candidate
   that verifies real PoW would stop at K-1, which differs from Go.

What each side holds after an import is read with its own `export` (blocks 1..head): the
exported streams are compared by sha256, and the head number and state root are taken from
the last exported header. No node is started.

Usage: ethash.py --cand LABEL=GETH --chain chain.rlp --genesis G.json --out DIR
"""
import argparse
import json
import os
import shutil
import subprocess
import sys
import time

HERE = os.path.dirname(os.path.abspath(__file__))
sys.path.insert(0, HERE)
from peering import GO, IN, N, rpc  # noqa: E402


# ---- minimal RLP (lists and byte strings)
def rlp_decode(b, i=0):
    p = b[i]
    if p < 0x80:
        return b[i:i + 1], i + 1
    if p < 0xb8:
        n = p - 0x80
        return b[i + 1:i + 1 + n], i + 1 + n
    if p < 0xc0:
        ll = p - 0xb7
        n = int.from_bytes(b[i + 1:i + 1 + ll], "big")
        return b[i + 1 + ll:i + 1 + ll + n], i + 1 + ll + n
    if p < 0xf8:
        n, s = p - 0xc0, i + 1
    else:
        ll = p - 0xf7
        n, s = int.from_bytes(b[i + 1:i + 1 + ll], "big"), i + 1 + ll
    out, j = [], s
    while j < s + n:
        x, j = rlp_decode(b, j)
        out.append(x)
    return out, s + n


def rlp_encode(x):
    def ln(n, off):
        if n < 56:
            return bytes([off + n])
        bb = n.to_bytes((n.bit_length() + 7) // 8, "big")
        return bytes([off + 55 + len(bb)]) + bb
    if isinstance(x, list):
        body = b"".join(rlp_encode(y) for y in x)
        return ln(len(body), 0xc0) + body
    if len(x) == 1 and x[0] < 0x80:
        return x
    return ln(len(x), 0x80) + x


def split_blocks(raw):
    blocks, i = [], 0
    while i < len(raw):
        _, j = rlp_decode(raw, i)
        blocks.append(raw[i:j])
        i = j
    return blocks


def genesis(work):
    alloc = {k["address"]: {"balance": "0x56bc75e2d63100000"} for k in json.load(open(os.path.join(IN, "keys.json")))["senders"]}
    g = {"config": {"chainId": 2027, "homesteadBlock": 0, "eip150Block": 0, "eip155Block": 0, "eip158Block": 0, "byzantiumBlock": 0,
                    "constantinopleBlock": 0, "petersburgBlock": 0, "istanbulBlock": 0, "ethash": {}},
         "difficulty": "0x20000", "gasLimit": "0x1c9c380", "nonce": "0x42", "timestamp": "0x0", "extraData": "0x", "alloc": alloc}
    p = os.path.join(work, "genesis-ethash.json")
    json.dump(g, open(p, "w"), indent=1)
    return p


def run_import(geth, datadir, gen, rlp, log):
    with open(log, "a") as f:
        subprocess.run([geth, "--datadir", datadir, "--nousb", "init", gen], stdout=f, stderr=subprocess.STDOUT)
        p = subprocess.run([geth, "--datadir", datadir, "--nousb", "--networkid", "2027", "import", rlp], stdout=subprocess.PIPE,
                           stderr=subprocess.STDOUT, text=True)
        f.write(p.stdout)
        exp = datadir + ".export.rlp"
        q = subprocess.run([geth, "--datadir", datadir, "--nousb", "export", exp], stdout=f, stderr=subprocess.STDOUT)
    blocks = split_blocks(open(exp, "rb").read()) if q.returncode == 0 and os.path.exists(exp) else []
    head = None
    if blocks:
        hdr = rlp_decode(blocks[-1])[0][0]
        head = {"number": int.from_bytes(hdr[8], "big"), "root": "0x" + hdr[3].hex(), "header_rlp_sha": __import__("hashlib").sha256(rlp_encode(hdr)).hexdigest()[:16]}
    return {"rc": p.returncode, "export_rc": q.returncode, "n_blocks": len(blocks), "head": head,
            "export_sha": __import__("hashlib").sha256(b"".join(blocks)).hexdigest()[:16],
            "errors": [l[:200] for l in p.stdout.splitlines() if "rror" in l or "nvalid" in l][:4]}


def main():
    ap = argparse.ArgumentParser()
    ap.add_argument("--cand", required=True)
    ap.add_argument("--chain", required=True)
    ap.add_argument("--genesis", required=True)
    ap.add_argument("--out", required=True)
    o = ap.parse_args()
    label, cand = o.cand.split("=", 1)
    shutil.rmtree(o.out, ignore_errors=True)
    os.makedirs(o.out)
    res = {"cand": label, "chain_sha": __import__("hashlib").sha256(open(o.chain, "rb").read()).hexdigest()[:16]}
    blocks = split_blocks(open(o.chain, "rb").read())
    res["n_blocks"] = len(blocks)
    res["go"] = run_import(GO, os.path.join(o.out, "go"), o.genesis, o.chain, os.path.join(o.out, "go.log"))
    res["cand_import"] = run_import(cand, os.path.join(o.out, "cand"), o.genesis, o.chain, os.path.join(o.out, "cand.log"))
    # the export includes the genesis block
    res["import_equal"] = res["go"]["n_blocks"] == len(blocks) + 1 and res["cand_import"]["export_sha"] == res["go"]["export_sha"] \
        and res["cand_import"]["head"] == res["go"]["head"]
    k = len(blocks)
    blk, _ = rlp_decode(blocks[k - 1])
    nonce = bytearray(blk[0][-1])
    nonce[-1] ^= 1
    blk[0][-1] = bytes(nonce)
    bad = os.path.join(o.out, "chain-badnonce.rlp")
    open(bad, "wb").write(b"".join(blocks[:k - 1]) + rlp_encode(blk) + b"".join(blocks[k:]))
    assert len(open(bad, "rb").read()) == len(open(o.chain, "rb").read())
    res["negative_block"] = k
    res["neg_go"] = run_import(GO, os.path.join(o.out, "go-neg"), o.genesis, bad, os.path.join(o.out, "go-neg.log"))
    res["neg_cand"] = run_import(cand, os.path.join(o.out, "cand-neg"), o.genesis, bad, os.path.join(o.out, "cand-neg.log"))
    res["neg_go_blocks"], res["neg_cand_blocks"] = res["neg_go"]["n_blocks"], res["neg_cand"]["n_blocks"]
    res["neg_equal_stop"] = res["neg_cand"]["export_sha"] == res["neg_go"]["export_sha"]
    res["pass"] = bool(res["import_equal"] and res["neg_equal_stop"])
    return finish(res, o.out)


def finish(res, out):
    json.dump(res, open(os.path.join(out, "result.json"), "w"), indent=1)
    print(json.dumps(res)[:3000])


if __name__ == "__main__":
    main()
