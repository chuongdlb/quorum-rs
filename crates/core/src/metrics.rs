//! The metrics `core/blockchain.go` and `core/tx_pool.go` register at package initialisation
//! (`metrics.NewRegisteredTimer/Meter`), under Go's names, which the Prometheus page exports with
//! "/" turned into "_". Registered once per process; no-ops unless `--metrics` is given. The
//! gauges `chain/head/block` and `txpool/pending|queued|local` are kept by `bin/geth`'s poller.
//!
//! The state database has no per-phase durations (Go's `statedb.AccountReads` and the like, only
//! filled with `--metrics.expensive`); the account/storage/snapshot timers are updated with zero
//! every block, which is what Go exports without that flag.

use quorum_metrics::{new_registered_meter, new_registered_timer, Meter, Timer};
use std::sync::{Arc, OnceLock};

type T = Arc<dyn Timer>;
type M = Arc<dyn Meter>;

/// `core/blockchain.go` timers and meters.
pub struct ChainMetrics {
    pub account_read: T,
    pub account_hash: T,
    pub account_update: T,
    pub account_commit: T,
    pub storage_read: T,
    pub storage_hash: T,
    pub storage_update: T,
    pub storage_commit: T,
    pub snapshot_account_read: T,
    pub snapshot_storage_read: T,
    pub snapshot_commit: T,
    pub block_insert: T,
    pub block_validation: T,
    pub block_execution: T,
    pub block_write: T,
    pub block_reorg: M,
    pub block_reorg_add: M,
    pub block_reorg_drop: M,
    pub block_reorg_invalidated_tx: M,
    pub block_prefetch_execute: T,
    pub block_prefetch_interrupt: M,
}

/// `core/tx_pool.go` meters.
pub struct PoolMetrics {
    pub pending_discard: M,
    pub pending_replace: M,
    pub pending_rate_limit: M,
    pub pending_nofunds: M,
    pub queued_discard: M,
    pub queued_replace: M,
    pub queued_rate_limit: M,
    pub queued_nofunds: M,
    pub queued_eviction: M,
    pub known_tx: M,
    pub valid_tx: M,
    pub invalid_tx: M,
    pub underpriced_tx: M,
    pub overflowed_tx: M,
}

fn t(name: &str) -> T {
    new_registered_timer(name, None)
}
fn m(name: &str) -> M {
    new_registered_meter(name, None)
}

pub fn chain() -> &'static ChainMetrics {
    static C: OnceLock<ChainMetrics> = OnceLock::new();
    C.get_or_init(|| ChainMetrics {
        account_read: t("chain/account/reads"),
        account_hash: t("chain/account/hashes"),
        account_update: t("chain/account/updates"),
        account_commit: t("chain/account/commits"),
        storage_read: t("chain/storage/reads"),
        storage_hash: t("chain/storage/hashes"),
        storage_update: t("chain/storage/updates"),
        storage_commit: t("chain/storage/commits"),
        snapshot_account_read: t("chain/snapshot/account/reads"),
        snapshot_storage_read: t("chain/snapshot/storage/reads"),
        snapshot_commit: t("chain/snapshot/commits"),
        block_insert: t("chain/inserts"),
        block_validation: t("chain/validation"),
        block_execution: t("chain/execution"),
        block_write: t("chain/write"),
        block_reorg: m("chain/reorg/executes"),
        block_reorg_add: m("chain/reorg/add"),
        block_reorg_drop: m("chain/reorg/drop"),
        block_reorg_invalidated_tx: m("chain/reorg/invalidTx"),
        block_prefetch_execute: t("chain/prefetch/executes"),
        block_prefetch_interrupt: m("chain/prefetch/interrupts"),
    })
}

pub fn pool() -> &'static PoolMetrics {
    static P: OnceLock<PoolMetrics> = OnceLock::new();
    P.get_or_init(|| PoolMetrics {
        pending_discard: m("txpool/pending/discard"),
        pending_replace: m("txpool/pending/replace"),
        pending_rate_limit: m("txpool/pending/ratelimit"),
        pending_nofunds: m("txpool/pending/nofunds"),
        queued_discard: m("txpool/queued/discard"),
        queued_replace: m("txpool/queued/replace"),
        queued_rate_limit: m("txpool/queued/ratelimit"),
        queued_nofunds: m("txpool/queued/nofunds"),
        queued_eviction: m("txpool/queued/eviction"),
        known_tx: m("txpool/known"),
        valid_tx: m("txpool/valid"),
        invalid_tx: m("txpool/invalid"),
        underpriced_tx: m("txpool/underpriced"),
        overflowed_tx: m("txpool/overflowed"),
    })
}
