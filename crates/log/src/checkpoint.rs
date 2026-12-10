//! Quorum addition `log/emit_checkpoint.go`.

use crate::Value;
use std::sync::atomic::{AtomicBool, Ordering};

pub const TX_CREATED: &str = "TX-CREATED";
pub const TX_ACCEPTED: &str = "TX-ACCEPTED";
pub const TX_COMPLETED: &str = "TX-COMPLETED";
pub const BECAME_MINTER: &str = "BECAME-MINTER";
pub const BECAME_VERIFIER: &str = "BECAME-VERIFIER";
pub const BECAME_LEARNER: &str = "BECAME-LEARNER";
pub const BLOCK_CREATED: &str = "BLOCK-CREATED";
pub const BLOCK_VOTING_STARTED: &str = "BLOCK-VOTING-STARTED";

/// Go `DoEmitCheckpoints`.
pub static DO_EMIT_CHECKPOINTS: AtomicBool = AtomicBool::new(false);

/// Go `EmitCheckpoint`: logs `QUORUM-CHECKPOINT` at info level with `name` followed by the
/// given key/value pairs when checkpoints are enabled.
#[track_caller]
pub fn emit_checkpoint(checkpoint_name: &str, log_values: Vec<Value>) {
    let mut args = vec![Value::Str("name".into()), Value::Str(checkpoint_name.into())];
    args.extend(log_values);
    if DO_EMIT_CHECKPOINTS.load(Ordering::SeqCst) {
        crate::info("QUORUM-CHECKPOINT", args);
    }
}
