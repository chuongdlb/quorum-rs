//! Port of `core/tx_cacher.go`: a concurrent transaction sender recoverer and cacher.
//!
//! Go keeps `NumCPU` goroutines parked on a channel for the life of the process. Here the work is
//! spread over short-lived threads that exist only while a batch is being recovered (no idle
//! worker stacks), with the same task split (`txs[i:]` with stride `tasks`).

use quorum_types::{sender, Block, Signer, Transaction};
use std::sync::Arc;

fn threads() -> usize {
    std::thread::available_parallelism().map(|n| n.get()).unwrap_or(1)
}

/// `senderCacher.recover`: recovers the senders from a batch of transactions and caches them back
/// into the same data structures. There is no validation being done, nor any reaction to invalid
/// signatures. That is up to calling code later. Runs in the background.
pub fn recover(signer: Box<dyn Signer>, txs: Vec<Arc<Transaction>>) {
    // If there's nothing to recover, abort
    if txs.is_empty() {
        return;
    }
    // Ensure we have meaningful task sizes and schedule the recoveries
    let mut tasks = threads();
    if txs.len() < tasks * 4 {
        tasks = (txs.len() + 3) / 4;
    }
    let signer: Arc<dyn Signer> = Arc::from(signer);
    let txs = Arc::new(txs);
    for i in 0..tasks {
        let (signer, txs) = (signer.clone(), txs.clone());
        let work = move || {
            let mut j = i;
            while j < txs.len() {
                let _ = sender(&*signer, &txs[j]);
                j += tasks;
            }
        };
        if tasks == 1 {
            // a single small task: not worth a thread
            work();
        } else if std::thread::Builder::new().name("tx-sender-cacher".into()).spawn(work.clone()).is_err() {
            work();
        }
    }
}

/// `senderCacher.recoverFromBlocks`
pub fn recover_from_blocks(signer: Box<dyn Signer>, blocks: &[Arc<Block>]) {
    let mut txs = Vec::new();
    for block in blocks {
        txs.extend(block.transactions().iter().cloned());
    }
    recover(signer, txs);
}
