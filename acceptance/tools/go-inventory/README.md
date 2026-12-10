# Go-side inventory generators

These files are compiled into the Go checkout with `go test -overlay` so that the checkout at
`/Users/henry/source/quorum` stays byte-identical (verified with a sha256 manifest of every file
plus `git status --porcelain --ignored` before and after). `-vet=off` is needed because vet does
not see overlay-added files.

Environment: `PATH=…/go1.20/go/bin:$PATH GOPATH=…/gopath GOCACHE=…/gocache GOFLAGS=-mod=mod`.

* RPC methods (`inventory/rpc-methods.tsv`): overlay
  `{"Replace":{"<go>/node/zz_auditor_inv_test.go":"node_inv_test.go",
  "<go>/eth/catalyst/zz_auditor_inv_test.go":"catalyst_inv_test.go",
  "<go>/cmd/geth/zz_auditor_inv_test.go":"main_inv_test.go"}}`, then
  `go test -vet=off -overlay ov.json -count=1 -v -run TestZZAuditorInventory$ ./node/ ./eth/catalyst/ ./cmd/geth/ | grep ^INV`.
* CLI trees (`inventory/cli-source-<bin>.json`): overlay
  `{"Replace":{"<go>/cmd/<bin>/zz_auditor_cli_test.go":"cli_tree_test.go.tmpl"}}`, then
  `ZZ_OUT=<out.json> go test -vet=off -overlay ov.json -count=1 -run TestZZAuditorCLITree$ ./cmd/<bin>/`
  for bin in geth evm clef devp2p checkpoint-admin ethkey abigen.
* ethereum/tests fixtures (`inventory/go-fixture-outcomes.tsv.gz`): overlay
  `{"Replace":{"<go>/tests/init_test.go":"tests_init_test.go.overlay"}}` (only change: `baseDir`
  points at the toolchain's ethereum-tests checkout), then
  `go test -overlay ov.json -json -p 1 -timeout 4h ./tests/`; leaf outcomes are extracted with
  `../compare_fixture_outcomes.py --from-go-json`.
