//! Ports of the Go tests of `extension/` (`data_handler_test.go`, `state_fetcher_test.go`,
//! `privacyExtension/state_setter_test.go`, `privacyExtension/state_set_utilities_test.go`),
//! plus the differential tests against the Go implementation (`oracle`).

mod data_file;
mod mocks;
mod oracle;
mod service;
mod watch;
mod state_set;
mod uuid;
