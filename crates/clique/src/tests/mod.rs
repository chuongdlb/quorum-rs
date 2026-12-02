//! Tests of the clique engine: `snapshot_test.go` (`TestClique`) over an in-memory header chain,
//! the API, and differentials against the Go engine. `clique_test.go`
//! (`TestReimportMirroredState`) needs `core.BlockChain`/`GenerateChain`, which do not exist in
//! the Rust workspace yet, and is not ported.

mod api_tests;
mod chain;
mod go_datadir;
mod go_diff;
mod snapshot_tests;
