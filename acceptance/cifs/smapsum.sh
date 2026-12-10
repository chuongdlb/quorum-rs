#!/bin/bash
# smapsum.sh CONTAINER [PID]  : anon/file RSS summed by mapping kind, top anon mappings (inside the container's /proc)
C=$1; P=${2:-1}
docker exec $C sh -c "awk '
/^[0-9a-f]+-[0-9a-f]+ / { split(\$1,a,\"-\"); name=\$6; if (name==\"\") name=\"[anon]\"; cur=name; addr=\$1; next }
/^Rss:/ { rss=\$2 }
/^Anonymous:/ { an=\$2; if (rss>0) { tot[cur]+=rss; anon[cur]+=an; if (an>2048) printf \"  %8d kB anon  %8d kB rss  %s %s\\n\", an, rss, addr, cur > \"/dev/stderr\" } }
END { for (k in tot) printf \"%-60s rss=%8d anon=%8d kB\\n\", k, tot[k], anon[k] }' /proc/$P/smaps | sort -t= -k3 -n -r | head -12"
docker exec $C sh -c "grep -E 'VmHWM|VmRSS|Threads' /proc/$P/status; grep -E '^(anon|file) ' /sys/fs/cgroup/memory.stat; cat /sys/fs/cgroup/memory.peak"
