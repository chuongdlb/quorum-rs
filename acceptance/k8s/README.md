# Container images and a self-contained test network (audit 5, 2026-12-02)

What this directory gives the deployment:

- Linux images of the Rust candidate and of the Go reference.
- A self-contained test network for Kubernetes, plus the same network under Docker Compose.

The footprint measurement method it also carries (CRITERIA §3.5: meter sidecar, driver, collector) is **deferred with criterion 3** by the owner on 2026-12-02. It is kept here but is not in force. Nothing in this directory produces a verdict while the criterion stays deferred.

## Images (`build-images.sh`)

| image | from | contents |
|---|---|---|
| `quorum-rs:<commit>` | `Dockerfile.rust`, `git archive` of the commit | `cargo build --release --locked -p quorum-geth` (+ `bootnode` if present), on `rust:1.100.1-bookworm`; `strip --strip-debug`; runtime `debian:bookworm-slim`; OCI labels title/description/revision/version |
| `goquorum-ref:<commit>` | `Dockerfile.go`, `git archive` of GoQuorum 5ffacc482 (unmodified) | `go run build/ci.go install -static` with go1.20.14 (the oracle's toolchain); runtime `alpine:3.20` |
| `kbench:<hash>` | `Dockerfile.bench` | `hub.py`, `meter.py`, `driver.py`, `collector.py` and the two input generators (`bgen`, `igen`, static) |
| `kbench-compat:dev` | `Dockerfile.compat` | python + `libpcsclite1`; runs `compat/check.py` and `interop/run.py` under Linux with bind-mounted binaries |

All images:
- are built for `PLATFORM` (default `linux/amd64`);
- pin every base image by digest;
- contain no keys or secrets.

Users: `quorum-rs` runs as **root**, the same as the production Go image `quorumengineering/quorum:24.4` (production data volumes are CSI Azure Files with modes 0777 and no uid/gid). `RUNTIME_USER=<uid>` builds a non-root variant. `goquorum-ref` and `kbench` run as uid 10001 with `/work` owned by that uid (test network only).

Size at 25bea79 (built 2026-12-02, `--locked`, linux/amd64): `quorum-rs:25bea79` 170 MB, of which the stripped `geth` is 31.7 MB, the debian base 85.3 MB and the apt layer (`ca-certificates libpcsclite1`) 9.7 MB (`docker history`). The earlier f6a92aa image was 366 MB with an unstripped 164 MB `geth` (release profile `debug = 1`) and `evm`. The image's `sh` is dash and has `cp`, `mkdir`, `rm`, `cat`, which the owner's `/bin/sh -c` start script uses.

```
GOQ=/path/to/goquorum ./build-images.sh 25bea79 5ffacc482
REGISTRY=myregistry.azurecr.io GOQ=... ./build-images.sh <commit>   # never pushes; writes images.env and push.txt
```

Build time on the 12-core Mac with an empty cache:
- Rust image: about 17 min (`CARGO_BUILD_JOBS=6`);
- Go image: about 4 min;
- bench image: about 3 min.

Pass `--cpuset-cpus` through `DOCKER_BUILD_ARGS` when the machine is shared.

## Deploy to AKS (owner's registry)

The owner pushes the images to his own registry, and the cluster pulls from there. Nobody else pushes. The source repository is private, so use a **private** image repository.

1. **Build** from a clean commit, on any linux/amd64 Docker host:
   ```
   REGISTRY=docker.io/<account> GOQ=/path/to/goquorum ./build-images.sh <commit> 5ffacc482
   ```
   - The Rust image is tagged `$REGISTRY/quorum-rs:<commit>`; the Go image `$REGISTRY/goquorum-ref:5ffacc482`.
   - The script never pushes. It writes `k8s-build/push.txt`, which holds the push commands, the image ids and sizes, and the OCI revision label of each image.
   - `TAG` overrides the Rust tag; `latest` is refused.
2. **Push** (the owner's step): run the `docker push` lines from `push.txt` after `docker login`. Record the registry digests that `push.txt` tells you to print. A deployment may pin `…@sha256:<digest>` instead of the tag (`RUST_IMAGE=…@sha256:…` works with `deploy.sh`).
3. **Create the namespace and the pull secret.** Supply the credentials at deploy time; they are never written to this repository:
   ```
   kubectl create namespace <ns>
   kubectl label namespace <ns> app.kubernetes.io/part-of=kbench
   kubectl -n <ns> create secret docker-registry regcred --docker-server=<registry host> \
     --docker-username=<user> --docker-password=<access token>
   ```
   On AKS with ACR, `az aks update --attach-acr <acr>` replaces the secret.
4. **Apply:**
   ```
   export NAMESPACE=<ns> PULL_SECRET=regcred \
     RUST_IMAGE=$REGISTRY/quorum-rs:<commit> GO_IMAGE=$REGISTRY/goquorum-ref:5ffacc482 BENCH_IMAGE=$REGISTRY/kbench:<hash>
   ./deploy.sh render   # inspect $OUT/*.yaml first
   ./deploy.sh up
   ```
   - Every container uses `imagePullPolicy: IfNotPresent`, which is safe with immutable commit tags.
   - The images are set in one place: the kustomize `images:` entries that `deploy.sh` writes from the three variables.
5. **Check:**
   - `kubectl -n <ns> get pods` shows every pod Ready.
   - `WORKLOADS="K-MIX-qbft" PAIRS=1 ./deploy.sh run` runs a mixed Go/Rust network. The driver logs `same_on_all_nodes`, the hash mismatches and the restart check. `./deploy.sh collect` prints PASS/FAIL per arrangement.
   - `kubectl -n <ns> logs <pod> -c node` shows the node's log.
6. **Roll back:**
   - Set `RUST_IMAGE` to the previous commit tag and run `./deploy.sh up` again.
   - To go back to Go on the same data: the Go reference image reads every datadir the Rust node writes, and the reverse. This is compat phases D and E, run in Linux containers; see STATUS "Deploy readiness" (5). Stop the node, point the pod at the Go image, start it.
   - `./deploy.sh down` deletes the whole namespace, but only if it carries the label.

The test network here uses `emptyDir` datadirs: they are throwaway, which suits a test. A long-lived deployment needs PersistentVolumeClaims (a `volumeClaimTemplates` entry in place of the `work` emptyDir) so that a restart or an image swap keeps the chain.

### Other platforms

`PLATFORM=linux/arm64 ./build-images.sh …` builds for an ARM node pool. On an amd64 host, Docker Desktop and buildx run the arm64 build under emulation, which is slow; the Rust build takes hours.

One multi-arch tag needs buildx with a registry, because the manifest list only exists in the registry. Run it as the owner's step:
```
docker buildx build --platform linux/amd64,linux/arm64 -f Dockerfile.rust \
  --build-arg COMMIT=<commit> -t $REGISTRY/quorum-rs:<commit> --push k8s-build/rust
```
The pinned base images must be multi-arch index digests. Check them with `docker buildx imagetools inspect <image>`, or override `RUST_IMAGE`, `RUNTIME_IMAGE`, `GO_IMAGE` and `PY_IMAGE`.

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
set -a; . k8s-build/images.env; set +a   # RUST_IMAGE, GO_IMAGE, BENCH_IMAGE written by build-images.sh
docker compose -p kbench -f compose.yaml up -d
WORKLOADS="K-W4 K-SYNC K-RPC K-NET-qbft" PAIRS=1 TX_LIMIT=600 RPC_SECONDS=20 SESSION=s1 \
  docker compose -p kbench -f compose.yaml run --rm driver
SESSION=s1 MIN_PAIRS=1 docker compose -p kbench -f compose.yaml run --rm collector
docker compose -p kbench -f compose.yaml down -v
```

Validated on 2026-12-02 with `quorum-rs:f6a92aa` and `goquorum-ref:5ffacc482`. Results are in AUDIT-5.md §C.
