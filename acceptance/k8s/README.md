# Container images and a self-contained test network (audit 5, 2026-12-02)

What this directory gives the deployment:

- Linux images of the Rust candidate and of the Go reference.
- A self-contained test network for Kubernetes, plus the same network under Docker Compose.

The footprint measurement method it also carries (CRITERIA §3.5: meter sidecar, driver, collector) is **deferred with criterion 3** by the owner on 2026-12-02. It is kept here but is not in force. Nothing in this directory produces a verdict while the criterion stays deferred.

## Images (`build-images.sh`)

| image | from | contents |
|---|---|---|
| `quorum-rs:<commit>` | `Dockerfile.rust`, `git archive` of the commit | `cargo build --release --locked -p quorum-geth -p quorum-evm` (+ `bootnode` if present), on `rust:1.100.1-bookworm`; runtime `debian:bookworm-slim` |
| `goquorum-ref:<commit>` | `Dockerfile.go`, `git archive` of GoQuorum 5ffacc482 (unmodified) | `go run build/ci.go install -static` with go1.20.14 (the oracle's toolchain); runtime `alpine:3.20` |
| `kbench:<hash>` | `Dockerfile.bench` | `hub.py`, `meter.py`, `driver.py`, `collector.py` and the two input generators (`bgen`, `igen`, static) |
| `kbench-compat:dev` | `Dockerfile.compat` | python + `libpcsclite1`; runs `compat/check.py` and `interop/run.py` under Linux with bind-mounted binaries |

All images:
- are built for `linux/amd64`;
- pin every base image by digest;
- run as uid 10001 with `/work` owned by that uid;
- contain no keys or secrets.

```
GOQ=/path/to/goquorum ./build-images.sh f6a92aa 5ffacc482
REGISTRY=myregistry.azurecr.io GOQ=... ./build-images.sh <commit>   # also pushes; writes images.env
```

Build time on the 12-core Mac with an empty cache:
- Rust image: about 17 min (`CARGO_BUILD_JOBS=6`);
- Go image: about 4 min;
- bench image: about 3 min.

Pass `--cpuset-cpus` through `DOCKER_BUILD_ARGS` when the machine is shared.

## Self-contained test network on Kubernetes (`deploy.sh`, `manifests/`)

`deploy.sh up` creates everything in one new namespace and nothing outside it:
- the Namespace, labelled `app.kubernetes.io/part-of=kbench`;
- a NetworkPolicy that admits only pods of the namespace;
- the hub (Deployment, Service, 5Gi PVC);
- StatefulSets `go` (4 pods), `rust` (4 pods) and `src` (1 pod, Go), each pod being a node container plus a meter sidecar;
- headless services, so pods are reachable as `go-0.go`, `rust-2.rust`, and so on.

There is no RBAC object, and no pod mounts a ServiceAccount token. `down` deletes the namespace, and only when it carries the label above.

Keys:
- The hub creates a fresh random seed at first start, in its PVC (mode 0600, never logged or served).
- It derives from that seed every node key, keystore, validator and funded account: genesis files for clique, IBFT and QBFT with 4 validators, a 3,000-block chain and presigned transactions.
- No key is committed, and none exists outside the namespace. Deleting the namespace deletes them.

The driver Job starts the networks: 4 Go validators, then 4 Rust validators, from the same genesis. It sends the same transaction load to each network and compares the functional digests (balances, receipts, block hashes).

```
export NAMESPACE=kbench-<date> RUST_IMAGE=... GO_IMAGE=... BENCH_IMAGE=...   # from images.env
export NODE_SELECTOR=agentpool=<pool> TOLERATION=<key>=<value>:NoSchedule STORAGE_CLASS=<class>
./deploy.sh render       # offline: writes and renders the overlays (kubectl kustomize), check them
./deploy.sh up           # about 3 min after the images are pulled (hub generates inputs ~1 min)
WORKLOADS="K-NET-qbft K-NET-clique K-NET-ibft K-SYNC" PAIRS=1 ./deploy.sh run
./deploy.sh fetch ./results
./deploy.sh down
```

Parameters the deployment must supply; this repo does not guess them:
- the registry;
- the namespace;
- the node pool label or taint and its VM size;
- the storage class;
- for a deployment next to an existing network, that network's consensus and GoQuorum version.

The defaults request 2 CPUs and 4 GiB per node container, with memory request equal to the limit and no CPU limit. That needs about 9 × 2.1 CPUs and 9 × 4.4 GiB in the pool.

Expected run times, measured locally with `PAIRS=1` on the loaded Mac; a quiet cluster will be faster:
- `K-NET-<engine>`: about 25 min per engine and implementation pair (setup, 600 s load, drain, digest).
- `K-SYNC`: about 2 min per pair.
- `K-RPC` (`RPC_SECONDS=120`): about 5 min per pair.
- `K-W4`: about 1 min per pair.

## The same network locally (`compose.yaml`)

The local network uses the same images and the same supervisor/meter pairs, on a private bridge network with no published port:

```
export RUST_IMAGE=quorum-rs:f6a92aa GO_IMAGE=goquorum-ref:5ffacc482 BENCH_IMAGE=kbench:dev
docker compose -p kbench -f compose.yaml up -d
WORKLOADS="K-W4 K-SYNC K-RPC K-NET-qbft" PAIRS=1 TX_LIMIT=600 RPC_SECONDS=20 SESSION=s1 \
  docker compose -p kbench -f compose.yaml run --rm driver
SESSION=s1 MIN_PAIRS=1 docker compose -p kbench -f compose.yaml run --rm collector
docker compose -p kbench -f compose.yaml down -v
```

Validated on 2026-12-02 with `quorum-rs:f6a92aa` and `goquorum-ref:5ffacc482`. Results are in AUDIT-5.md §C.
