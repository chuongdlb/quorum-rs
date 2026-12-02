#!/bin/bash
# Deploy, run and remove the container footprint bench (CRITERIA §3.5) on a Kubernetes cluster.
#
#   deploy.sh up        namespace, NetworkPolicy, hub (generates inputs), 4 Go + 4 Rust + 1 source node pods
#   deploy.sh run       the driver Job (all workloads, PAIRS interleaved pairs); follows its log
#   deploy.sh collect   the collector Job; prints the verdict table
#   deploy.sh fetch DIR copy every result document of the namespace's hub to DIR
#   deploy.sh down      delete the namespace (only if it carries this bench's label)
#   deploy.sh render    write the overlays and the rendered YAML to $OUT (no cluster needed)
#
# Everything is created in NAMESPACE, which must not exist before `up` (or must already carry
# the label app.kubernetes.io/part-of=kbench from an earlier `up`). Nothing outside it is created,
# changed or selected: no cluster-scoped object except the Namespace itself, no RBAC, no
# ServiceAccount token in any pod, a NetworkPolicy that admits only pods of the namespace.
#
# Parameters (environment). Required: NAMESPACE, RUST_IMAGE, GO_IMAGE, BENCH_IMAGE (as pushed to
# the registry the cluster pulls from; build-images.sh writes them to images.env).
#   PULL_SECRET     name of a docker-registry Secret in NAMESPACE for a private repository
#                   (created at deploy time with `kubectl create secret docker-registry`; README)
#   NODE_SELECTOR   label of the dedicated node pool, e.g. agentpool=kbench (default: none)
#   TOLERATION      taint of that pool to tolerate, KEY=VALUE:EFFECT, e.g. kbench=true:NoSchedule
#   NODE_CPU        CPU request of every node container, Go and Rust alike (default 2; no limit)
#   NODE_MEMORY     memory request = limit of every node container (default 4Gi)
#   WORK_SIZE       emptyDir size limit per node pod (default 20Gi)
#   STORAGE_CLASS   storage class of the hub's 5Gi PVC (default: the cluster default)
#   ANTI_AFFINITY   preferred | required: one node pod per VM (required needs >= 9 VMs in the pool)
#   WORKLOADS, PAIRS, TX_LIMIT, RPC_SECONDS   driver (defaults: all six workloads, 5, 0, 120)
#   MIN_PAIRS       collector (default 5)
#   OUT             directory for the generated overlays (default ./kbench-$NAMESPACE)
set -euo pipefail
HERE=$(cd "$(dirname "$0")" && pwd)
cmd=${1:?usage: deploy.sh up|run|collect|fetch DIR|down|render}
NS=${NAMESPACE:?set NAMESPACE}
OUT=${OUT:-$PWD/kbench-$NS}
LABEL=app.kubernetes.io/part-of=kbench

ours() {
  if ! kubectl get namespace "$NS" >/dev/null 2>&1; then return 1; fi
  [ "$(kubectl get namespace "$NS" -o jsonpath='{.metadata.labels.app\.kubernetes\.io/part-of}')" = kbench ] || {
    echo "namespace $NS exists and is not this bench's: refusing to touch it" >&2; exit 3; }
}

overlay() {   # overlay DIR RESOURCE... : kustomization with this deployment's parameters
  python3 - "$@" <<'EOF'
import json, os, sys
d, res = sys.argv[1], sys.argv[2:]
os.makedirs(d, exist_ok=True)
E = os.environ.get
def img(placeholder, ref):
    out = {"name": placeholder}
    if "@" in ref:
        out["newName"], out["digest"] = ref.split("@", 1)
    elif ":" in ref.rsplit("/", 1)[-1]:
        out["newName"], out["newTag"] = ref.rsplit(":", 1)
    else:
        out["newName"] = ref
    return out
k = {"apiVersion": "kustomize.config.k8s.io/v1beta1", "kind": "Kustomization", "namespace": E("NAMESPACE"),
     "resources": [os.path.relpath(r, d) for r in res],
     "images": [img("kbench-rust", E("RUST_IMAGE")), img("kbench-go", E("GO_IMAGE")), img("kbench-bench", E("BENCH_IMAGE"))],
     "patches": []}
ns_patch = [{"op": "replace", "path": "/metadata/name", "value": E("NAMESPACE")}]
k["patches"].append({"target": {"kind": "Namespace"}, "patch": json.dumps(ns_patch)})
pod = []   # JSON patch ops on every pod template of the deployment
if E("NODE_SELECTOR"):
    key, val = E("NODE_SELECTOR").split("=", 1)
    pod.append({"op": "add", "path": "/spec/template/spec/nodeSelector", "value": {key: val}})
if E("TOLERATION"):
    kv, eff = E("TOLERATION").rsplit(":", 1)
    key, val = kv.split("=", 1)
    pod.append({"op": "add", "path": "/spec/template/spec/tolerations",
                "value": [{"key": key, "operator": "Equal", "value": val, "effect": eff}]})
if E("PULL_SECRET"):
    pod.append({"op": "add", "path": "/spec/template/spec/imagePullSecrets", "value": [{"name": E("PULL_SECRET")}]})
for kind in ("StatefulSet", "Deployment", "Job"):
    if pod:
        k["patches"].append({"target": {"kind": kind}, "patch": json.dumps(pod)})
node = [{"op": "replace", "path": "/spec/template/spec/containers/0/resources",
         "value": {"requests": {"cpu": E("NODE_CPU", "2"), "memory": E("NODE_MEMORY", "4Gi")},
                   "limits": {"memory": E("NODE_MEMORY", "4Gi")}}},
        {"op": "replace", "path": "/spec/template/spec/volumes/0/emptyDir/sizeLimit", "value": E("WORK_SIZE", "20Gi")}]
if E("ANTI_AFFINITY", "preferred") == "required":
    node.append({"op": "replace", "path": "/spec/template/spec/affinity/podAntiAffinity",
                 "value": {"requiredDuringSchedulingIgnoredDuringExecution": [
                     {"topologyKey": "kubernetes.io/hostname", "labelSelector": {"matchLabels": {"kbench/role": "node"}}}]}})
k["patches"].append({"target": {"kind": "StatefulSet"}, "patch": json.dumps(node)})
if E("STORAGE_CLASS"):
    k["patches"].append({"target": {"kind": "PersistentVolumeClaim"},
                         "patch": json.dumps([{"op": "add", "path": "/spec/storageClassName", "value": E("STORAGE_CLASS")}])})
env = {"driver": {"WORKLOADS": E("WORKLOADS"), "PAIRS": E("PAIRS"), "TX_LIMIT": E("TX_LIMIT"), "RPC_SECONDS": E("RPC_SECONDS")},
       "collector": {"MIN_PAIRS": E("MIN_PAIRS")}}
for job, vals in env.items():
    ops = [{"op": "add", "path": "/spec/template/spec/containers/0/env/-", "value": {"name": n, "value": v}}
           for n, v in vals.items() if v]
    if ops:
        k["patches"].append({"target": {"kind": "Job", "name": f"kbench-{job}"}, "patch": json.dumps(ops)})
if any(os.path.basename(r) == "base" for r in res):
    k["configMapGenerator"] = [{"name": "kbench-supervisor", "files": ["supervisor.sh"]}]
    k["generatorOptions"] = {"disableNameSuffixHash": True}
json.dump(k, open(os.path.join(d, "kustomization.yaml"), "w"), indent=1)
EOF
}

: "${RUST_IMAGE:?set RUST_IMAGE}" "${GO_IMAGE:?set GO_IMAGE}" "${BENCH_IMAGE:?set BENCH_IMAGE}"
case "$cmd" in
  up)
    if kubectl get namespace "$NS" >/dev/null 2>&1; then ours; fi
    mkdir -p "$OUT/up"
    cp "$HERE/bench/supervisor.sh" "$OUT/up/supervisor.sh"
    overlay "$OUT/up" "$HERE/manifests/base"
    kubectl apply -k "$OUT/up"
    kubectl -n "$NS" rollout status deployment/hub --timeout=30m
    for s in go rust src; do kubectl -n "$NS" rollout status statefulset/$s --timeout=30m; done
    kubectl -n "$NS" get pods -o wide
    ;;
  run|collect)
    ours || { echo "namespace $NS not deployed (deploy.sh up)" >&2; exit 2; }
    job=$([ "$cmd" = run ] && echo driver || echo collector)
    kubectl -n "$NS" delete job "kbench-$job" --ignore-not-found
    overlay "$OUT/$job" "$HERE/manifests/jobs/$job"
    kubectl apply -k "$OUT/$job"
    kubectl -n "$NS" wait --for=condition=ready pod -l kbench/set=$job --timeout=10m || true
    kubectl -n "$NS" logs -f "job/kbench-$job"
    kubectl -n "$NS" wait --for=condition=complete "job/kbench-$job" --timeout=1m
    ;;
  fetch)
    ours || exit 2
    dir=${2:?deploy.sh fetch DIR}
    mkdir -p "$dir"
    pod=$(kubectl -n "$NS" get pod -l kbench/set=hub -o jsonpath='{.items[0].metadata.name}')
    kubectl -n "$NS" exec "$pod" -- python3 -c 'import os,tarfile,sys; t=tarfile.open(fileobj=sys.stdout.buffer,mode="w|gz"); t.add("/hub/results","results"); t.close()' \
      | tar -xz -C "$dir"
    ls "$dir/results"
    ;;
  render)   # write the three overlays and their rendered YAML to $OUT; no cluster needed
    mkdir -p "$OUT/up"
    cp "$HERE/bench/supervisor.sh" "$OUT/up/supervisor.sh"
    overlay "$OUT/up" "$HERE/manifests/base"
    overlay "$OUT/driver" "$HERE/manifests/jobs/driver"
    overlay "$OUT/collector" "$HERE/manifests/jobs/collector"
    for d in up driver collector; do kubectl kustomize "$OUT/$d" > "$OUT/$d.yaml"; echo "$OUT/$d.yaml"; done
    ;;
  down)
    ours || { echo "nothing to remove"; exit 0; }
    kubectl delete namespace "$NS" --wait=true
    ;;
  *) echo "unknown command $cmd" >&2; exit 2 ;;
esac
