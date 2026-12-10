#!/bin/bash
# phases.sh : Phase0 restart all (Go v1), Phase1 Go->Go control, Phase2 Go->Rust, Phase3 Rust->Go rollback (CIFS mount)
cd "$(cd "$(dirname "$0")" && pwd)"
GO=quorumengineering/quorum:24.4; RS=$(cat rs-args.txt); VOL=${VOL:-evmcifs-a}; W=${W:-100}
now() { docker run --rm alpine:3.20 date -u +%Y-%m-%dT%H:%M:%SZ; }
v1stop() { docker stop -t 90 evmc-v1 >/dev/null; echo "v1 stop exit=$(docker inspect evmc-v1 --format '{{.State.ExitCode}} oom={{.State.OOMKilled}}')"; docker logs evmc-v1 > logs/$1-v1.log 2>&1; ./net.sh rm 1; }
mkdir -p logs
echo "== phase0: restart all five (v1 Go)"
v1stop p0-before; T=$(now)
for i in 2 3 4 5; do docker restart -t 30 evmc-v$i >/dev/null & done; ./net.sh start 1 $GO $VOL >/dev/null; wait
python3 tools.py wait 18545 18546 120; H=$(python3 tools.py head 18546); perl -e "select(undef,undef,undef,$W)"; python3 phase.py phase0-restart-all $T $((H+10)) 0
echo "== phase1: Go -> Go control"
H0=$(python3 tools.py head 18546); v1stop p1; T=$(now); ./net.sh start 1 $GO $VOL >/dev/null; python3 tools.py wait 18545 18546 120; perl -e "select(undef,undef,undef,$W)"; python3 phase.py phase1-go-go $T $H0 0
echo "== phase2: Go -> Rust"
H0=$(python3 tools.py head 18546); v1stop p2; T=$(now); (./sample.sh evmc-v1 18545 mem-p2-rust.csv 400 >/dev/null 2>&1 &); ./net.sh start 1 "$RS" $VOL >/dev/null; python3 tools.py wait 18545 18546 120; perl -e "select(undef,undef,undef,$W)"; python3 phase.py phase2-go-rust $T $H0 0
echo "== phase3: Rust -> Go rollback"
H0=$(python3 tools.py head 18546); v1stop p3-rust; T=$(now); ./net.sh start 1 $GO $VOL >/dev/null; python3 tools.py wait 18545 18546 120; perl -e "select(undef,undef,undef,$W)"; python3 phase.py phase3-rust-go $T $H0 0
echo done
