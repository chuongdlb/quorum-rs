#!/bin/sh
# in-container: cgroup v2 memory every 100 ms
out=$1; echo "up,cur,anon,file,peak" > $out
while :; do
  u=$(cut -d' ' -f1 /proc/uptime)
  set -- $(awk '/^anon /{a=$2}/^file /{f=$2}END{print a, f}' /sys/fs/cgroup/memory.stat)
  echo "$u,$(cat /sys/fs/cgroup/memory.current),$1,$2,$(cat /sys/fs/cgroup/memory.peak)" >> $out
  cp /sys/fs/cgroup/memory.events /out/events 2>/dev/null
  sleep 0.1
done
