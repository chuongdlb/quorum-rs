//! Tests of the QBFT core: the Go `justification_test.go` port and the unit tests for the
//! timeout arithmetic. (The behavioural coverage of the core is the lockstep differential
//! against the Go core in `crate::tests::core_diff`.)

mod justification;
mod timeout;
