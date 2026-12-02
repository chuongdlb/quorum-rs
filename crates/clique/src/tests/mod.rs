//! Tests of the clique engine: ports of `clique_test.go` / `snapshot_test.go` over an
//! in-memory header chain, the API, and differentials against the Go engine.

mod api_tests;
mod chain;
mod go_datadir;
mod go_diff;
mod snapshot_tests;
