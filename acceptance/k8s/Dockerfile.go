# syntax=docker/dockerfile:1
# Go reference image (audit 5): GoQuorum built from the UNMODIFIED source at 5ffacc482 with the
# oracle's toolchain (go1.20.14), using the same build steps as the Go repo's own Dockerfile
# (`go run build/ci.go install -static ./cmd/geth ./cmd/bootnode`). The Go repo's Dockerfile pins
# golang:1.22-alpine; the oracle used for every Go answer in this acceptance suite was built with
# go1.20.14 (`gobin/geth version`), so this image pins that toolchain instead.
#
# Context: a clean `git archive 5ffacc482` of the Go repo (the checkout itself is never touched):
#   git -C quorum archive 5ffacc482 | tar -x -C CTX
#   docker build --platform linux/amd64 -f acceptance/k8s/Dockerfile.go \
#     --build-arg COMMIT=5ffacc482 -t goquorum-ref:5ffacc482 CTX
ARG GO_IMAGE=golang:1.20.14-alpine3.19@sha256:e47f121850f4e276b2b210c56df3fda9191278dd84a3a442bfe0b09934462a8f
ARG RUNTIME_IMAGE=alpine:3.20@sha256:d9e853e87e55526f6b2917df91a2115c36dd7c696a35be12163d44e6e2a4b6bc

FROM ${GO_IMAGE} AS builder
RUN apk add --no-cache gcc musl-dev linux-headers git
COPY go.mod go.sum /go-ethereum/
RUN cd /go-ethereum && go mod download
COPY . /go-ethereum
# ci.go stamps the git commit when .git exists; a git archive has none, so pass it explicitly
ARG COMMIT=""
RUN cd /go-ethereum && go run build/ci.go install -static ./cmd/geth ./cmd/bootnode ./cmd/evm \
    && sha256sum build/bin/*

FROM ${RUNTIME_IMAGE}
RUN apk add --no-cache ca-certificates && adduser -D -u 10001 -h /home/node node \
    && mkdir -p /work && chown 10001:10001 /work
COPY --from=builder /go-ethereum/build/bin/geth /go-ethereum/build/bin/bootnode /go-ethereum/build/bin/evm /usr/local/bin/
USER 10001:10001
WORKDIR /home/node
EXPOSE 8545 30303 30303/udp
ENTRYPOINT ["geth"]
ARG COMMIT=""
LABEL org.opencontainers.image.title="goquorum reference (unmodified 5ffacc482 source, go1.20.14)" \
      org.opencontainers.image.revision="$COMMIT" org.opencontainers.image.version="$COMMIT"
