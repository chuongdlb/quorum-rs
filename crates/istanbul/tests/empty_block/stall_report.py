#!/usr/bin/env python3
"""round-0 stall differential: for down runs with a transaction every `tx_every` s for `tx_for` s (victim = proposer of the next block):
round>0 entries while the stream is running (first to last transaction, should be none in Go: every request restarts the round-change
timer) and the moment of the first round change after the stream stopped, relative to the last transaction (Go: about T later).
`stall_report.py RESULT.json...`; the last line is a one-line summary per run."""
import json
import sys

for p in sys.argv[1:]:
    r = json.load(open(p))
    T = r["request_timeout"]
    sent = [t for t, h in r["sent"]]
    first_tx, last_tx = (min(sent), max(sent)) if sent else (0, 0)
    entries = []   # (t, seq, round, node)
    for n, lg in r["logs"].items():
        for t, sq, rd in lg["rounds"]:
            if rd > 0:
                entries.append((t, sq, rd, int(n)))
    during = sorted({(sq, rd) for t, sq, rd, n in entries if first_tx + 1 <= t <= last_tx})
    after = {}
    for t, sq, rd, n in entries:
        if t > last_tx:
            after.setdefault(n, t - last_tx)
    spread = (max(after.values()) - min(after.values())) if after else None
    print(f"{r['tag']:28s} net={r['net']} T={T}: txs {len(sent)} ({first_tx:.0f}..{last_tx:.0f} s), round>0 (seq,round) during the stream: {len(during)} {during[:4]}; "
          f"first round change after the last tx: " + (f"{min(after.values()):+.1f} s (nodes {len(after)}, spread {spread:.2f} s)" if after else "none")
          + f"; stalled={r.get('stalled')}")
