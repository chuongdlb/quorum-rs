//! Port of `qbft/core/errors.go`.
//!
//! These are the package's own `errors.New` values: they have the same texts as some
//! `istanbulcommon` errors but a different identity (Go compares them with `==`), so they are
//! separate sentinels here.

#![allow(non_snake_case)]

use quorum_consensus::sentinel_error;

sentinel_error!(
    /// Go `errNotFromProposer`: the received message is supposed to be from the proposer.
    pub ERR_NOT_FROM_PROPOSER, "message does not come from proposer");
sentinel_error!(
    /// Go `errFutureMessage`: the current view is earlier than the view of the message.
    pub ERR_FUTURE_MESSAGE, "future message");
sentinel_error!(
    /// Go `errOldMessage`: the view of the message is earlier than the current view.
    pub ERR_OLD_MESSAGE, "old message");
sentinel_error!(
    /// Go `errInvalidMessage`: the message is malformed.
    pub ERR_INVALID_MESSAGE, "invalid message");
sentinel_error!(
    /// Go `errInvalidSigner`: the message is signed by a validator other than its sender.
    pub ERR_INVALID_SIGNER, "message not signed by the sender");
sentinel_error!(
    /// Go `errInvalidPreparedBlock`: the prepared block of the round change messages does not
    /// validate.
    pub ERR_INVALID_PREPARED_BLOCK, "invalid prepared block in round change messages");
