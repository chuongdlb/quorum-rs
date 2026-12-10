//! Port of `core/tx_cacher.go`: a concurrent transaction sender recoverer and cacher.
//!
//! As in Go (`newTxSenderCacher(runtime.NumCPU())`) a fixed set of `NumCPU` workers is created once
//! and lives for the process, parked on a channel; a `recover` call splits its transactions into
//! tasks with the same stride split (`txs[i:]` with stride `tasks`) and hands them to the workers.
//! (Creating threads per call, as this module did before, cost a thread start per task per
//! batch and showed up in the import profile.) The sender is cached inside the transaction, so
//! the block processor finds it already recovered and never recovers it again.

use quorum_types::{sender, Block, Signer, Transaction};
use std::sync::mpsc::{channel, Sender};
use std::sync::{Arc, Mutex, OnceLock};

fn threads() -> usize {
    std::thread::available_parallelism().map(|n| n.get()).unwrap_or(1)
}

type Task = Box<dyn FnOnce() + Send + 'static>;

/// `senderCacher`: the task channel of the worker pool.
fn pool() -> &'static Sender<Task> {
    static POOL: OnceLock<Sender<Task>> = OnceLock::new();
    POOL.get_or_init(|| {
        let (tx, rx) = channel::<Task>();
        let rx = Arc::new(Mutex::new(rx));
        for i in 0..threads() {
            let rx = rx.clone();
            let spawned = std::thread::Builder::new().name(format!("tx-sender-cacher-{i}")).spawn(move || loop {
                // take one task at a time; the lock is released before the task runs
                let task = rx.lock().unwrap().recv();
                match task {
                    Ok(t) => t(),
                    Err(_) => return,
                }
            });
            if spawned.is_err() {
                break;
            }
        }
        tx
    })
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
        if pool().send(Box::new(work.clone())).is_err() {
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
