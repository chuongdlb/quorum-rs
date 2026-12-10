#!/usr/bin/env python3
"""W-4 start race: repeated starts of a 4-validator QBFT-from-block-1 network under a steady
transaction stream; reports the time until every node has block 3.

usage: ACCEPTANCE_SCRATCH=<auditor scratch> w4_start_race.py RUNS WORKDIR SIDES GOBIN LABEL=RUSTBIN [LABEL=RUSTBIN ...]
       the binaries run interleaved (old, new, old, new ...) so that they see the same machine load;
       the 1-minute load average is printed with every result
       SIDES: one letter per node n0..n3, R = Rust, G = Go (n1 proposes block 1), e.g. RRGG, GGRR

Why: Go starts mining right after stack.Start() and nothing orders the first PRE-PREPARE after
the first peer. A first PRE-PREPARE that reaches nobody is only recovered when another validator
also times out (F+1 ROUND-CHANGE); QBFT restarts the round timer of a validator in
StateAcceptRequest on every block proposal request, so under a tx stream the network stalls.
`geth` therefore waits (bounded, event-driven) for its first eth peer before it starts a BFT
validator's miner (bin/geth/src/cmds.rs, wait_for_first_consensus_peer).

Numbers (block 3 within 30 s of the start of the load; debug-profile builds; the machine was loaded
by other jobs, load1 12 to 87, recorded per run; old and new binaries ran interleaved):
  Go/Go control GGGG        8 runs: 6 reached (11.3 to 12.2 s), 2 stalled
  RRGG   before the fix     10 runs: 9 reached (7 of them at 28 to 30 s), 1 stalled
  RRGG   with the fix       10 runs: 10 reached (8 at 10 to 11 s, the rest 17 to 28 s), 0 stalled
  GRRG   before the fix      8 runs: 7 reached (6 at 28.8 to 29.7 s), 1 stalled
  GRRG   with the fix        8 runs: 8 reached (10.2 to 16.5 s), 0 stalled
  GGRR   (Go proposes block 1) before 8/8 reached, with the fix 8/8 reached: not worse
~10 s is one QBFT request timeout: round 0 of block 1 is lost in Go/Go too and recovered by the
ROUND-CHANGE of the validators that did receive the PRE-PREPARE. The stalls that remain are Go's own
(a lost round 0 that reached nobody is not recovered under a tx stream); they are NOT a defect to
fix here: Go has them at the same rate. Do not "fix" them.
"""
import os, sys, time, shutil, json, argparse
HERE = os.path.join(os.path.dirname(os.path.abspath(__file__)), "..", "..", "..", "acceptance", "interop")
sys.path.insert(0, HERE)
import lib, run as irun
from lib import Impl, Node

runs, workdir, sides, gbin = int(sys.argv[1]), sys.argv[2], sys.argv[3], sys.argv[4]
rusts = [a.split("=", 1) for a in sys.argv[5:]] or [("none", gbin)]
results = {label: [] for label, _ in rusts}
for i in range(runs):
    for label, rbin in rusts:
        impls = {"R": Impl("A", rbin, os.path.join(HERE, "adapters", "rust.py")), "G": Impl("B", gbin, os.path.join(HERE, "adapters", "go.py"))}
        impls["R"].name, impls["G"].name = "rust", "go"
        wd = os.path.join(workdir, f"r{i:02d}-{label}")
        shutil.rmtree(wd, ignore_errors=True); os.makedirs(wd)
        load = os.getloadavg()[0]
        reached = None
        nodes = [Node(impls[c], idx, wd, "genesis-qbft4contract.json", "qbft") for idx, c in enumerate(sides)]
        try:
            for n in nodes:
                n.s.static_peers = [m.enode() for m in nodes if m is not n]
                n.init()
            for n in nodes:
                n.start()
            lib.wait_peers(nodes)
            row = irun.Row(argparse.Namespace(workdir=wd), impls)
            txs = [json.loads(l) for l in open(os.path.join(lib.INPUTS, "txs-w5.jsonl"))]
            threads, stats = irun.send_load(row, nodes, txs, 15)
            t0 = time.time()
            while time.time() - t0 < 30:
                try:
                    if min(n.head() for n in nodes) >= 3:
                        reached = time.time() - t0
                        break
                except Exception:
                    pass
                time.sleep(0.25)
            for t in threads:
                t.join()
        except Exception as e:
            print(f"run {i:02d} {label} {sides}: harness error {str(e)[:100]}", flush=True)
        finally:
            lib.cleanup()
        results[label].append(reached)
        print(f"run {i:02d} {label:>6} {sides}: block3 after {'%.1fs' % reached if reached else 'NEVER(30s)'} load1={load:.0f}", flush=True)
        time.sleep(5)
for label, r in results.items():
    ok = [x for x in r if x is not None]
    print(f"SUMMARY {label} {sides}: runs={len(r)} reached={len(ok)} stalled={len(r) - len(ok)} times={[None if x is None else round(x, 1) for x in r]}")
