#!/usr/bin/env python3
"""Cold starts of a 5-node network (all `kind`, static peers on 127.0.0.1): peers of every node 5 s, 40 s and 80 s after the
start, repeated N times. `coldstart.py KIND N OUT.jsonl` with KIND r or g (binaries from RUST_GETH / GO_GETH)."""
import json
import os
import sys
import threading
import time

import eb


TIMES = [float(x) for x in os.environ.get("COLD_TIMES", "5,40,80").split(",")]


def one(i, kind):
    net = eb.Net(f"cold-{kind}-{i}", list(kind * 5), 2, 6, 4)
    t0 = time.time()
    try:
        for n in net.nodes:
            n.init()
        errs = []

        def up(n):
            try:
                n.start()
            except Exception as e:  # noqa: BLE001
                errs.append(f"{n.name}: {e}")
        ths = [threading.Thread(target=up, args=(n,)) for n in net.nodes]
        for t in ths:
            t.start()
        for t in ths:
            t.join()
        rec = {"i": i, "kind": kind, "start_errors": errs, "peers": {}}
        for at in TIMES:
            time.sleep(max(0.0, t0 + at - time.time()))
            cnt = []
            for n in net.nodes:
                try:
                    cnt.append(len(n.rpc(timeout=10).call("admin_peers")))
                except Exception as e:  # noqa: BLE001
                    cnt.append(None)
            rec["peers"][str(int(at) if at == int(at) else at)] = cnt
        return rec
    finally:
        net.stop()
        eb.shutil.rmtree(net.dir, ignore_errors=True)


def main():
    kind, n, out = sys.argv[1], int(sys.argv[2]), sys.argv[3]
    for i in range(n):
        rec = one(i, kind)
        full = {k: all(c is not None and c >= 4 for c in v) for k, v in rec["peers"].items()}
        print(json.dumps(rec), flush=True)
        with open(out, "a") as f:
            f.write(json.dumps({**rec, "full": full}) + "\n")


if __name__ == "__main__":
    main()
