#!/bin/sh
# Node-container supervisor (AKS/compose footprint bench, CRITERIA §3.5).
#
# Runs as the main process of the node container (Go or Rust image, same script). It waits on a
# FIFO, so it uses no CPU while idle and adds nothing measurable to the container's cgroup. The
# meter sidecar (same pod, shared PID namespace, shared /work volume) writes a job script
# /work/jobs/<id>.sh and then the line "run <id>" into /work/ctl. The job runs in the
# background; its exit code goes to /work/jobs/<id>.exit and its output to <id>.log.
# The meter stops a long-running job by sending SIGINT to the geth process itself.
set -u
W=${WORK:-/work}
mkdir -p "$W/jobs"
[ -p "$W/ctl" ] || mkfifo "$W/ctl"
echo $$ > "$W/supervisor.pid"
while :; do
  if ! read -r cmd id < "$W/ctl"; then
    continue
  fi
  case "$cmd" in
    run)
      ( sh "$W/jobs/$id.sh" > "$W/jobs/$id.log" 2>&1; echo $? > "$W/jobs/$id.exit" ) &
      ;;
    quit)
      exit 0
      ;;
  esac
done
