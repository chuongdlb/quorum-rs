//! Port of `core/tx_journal.go`.

use crate::error::Error;
use quorum_common::Address;
use quorum_rlp::Stream;
use quorum_types::Transaction;
use std::collections::HashMap;
use std::fs::{File, OpenOptions};
use std::io::Write;
use std::sync::Arc;

/// The journal output: either a real file or the discarding `devNull` used while loading.
enum Writer {
    File(File),
    DevNull,
}

/// txJournal is a rotating log of transactions with the aim of storing locally created
/// transactions to allow non-executed ones to survive node restarts.
pub(crate) struct TxJournal {
    /// Filesystem path to store the transactions at
    path: String,
    /// Output stream to write new transactions into
    writer: Option<Writer>,
}

impl TxJournal {
    /// newTxJournal creates a new transaction journal to
    pub(crate) fn new(path: &str) -> TxJournal {
        TxJournal { path: path.to_string(), writer: None }
    }

    /// load parses a transaction journal dump from disk, loading its contents into the
    /// specified pool.
    pub(crate) fn load(&mut self, add: &mut dyn FnMut(Vec<Arc<Transaction>>) -> Vec<Result<(), Error>>) -> Result<(), String> {
        // Skip the parsing if the journal file doesn't exist at all
        if !std::path::Path::new(&self.path).exists() {
            return Ok(());
        }
        // Open the journal for loading any past transactions
        let input = std::fs::read(&self.path).map_err(|e| e.to_string())?;

        // Temporarily discard any journal additions (don't double add on load)
        self.writer = Some(Writer::DevNull);

        // Inject all transactions from the journal into the pool
        let mut stream = Stream::from_bytes(&input, 0);
        let (mut total, mut dropped) = (0usize, 0usize);

        // Create a method to load a limited batch of transactions and bump the appropriate
        // progress counters. Then use this method to load all the journaled transactions in
        // small-ish batches.
        let mut load_batch = |txs: Vec<Arc<Transaction>>| {
            for r in add(txs) {
                if let Err(e) = r {
                    log::debug!("Failed to add journaled transaction err={}", e);
                    dropped += 1;
                }
            }
        };
        let mut failure = None;
        let mut batch: Vec<Arc<Transaction>> = Vec::new();
        loop {
            // Parse the next transaction and terminate on error
            match stream.decode::<Transaction>() {
                Err(e) => {
                    if !matches!(e, quorum_rlp::Error::Eof) {
                        failure = Some(e.to_string());
                    }
                    if !batch.is_empty() {
                        load_batch(std::mem::take(&mut batch));
                    }
                    break;
                }
                Ok(tx) => {
                    // New transaction parsed, queue up for later, import if threshold is reached
                    total += 1;

                    batch.push(Arc::new(tx));
                    if batch.len() > 1024 {
                        load_batch(std::mem::take(&mut batch));
                    }
                }
            }
        }
        self.writer = None;
        log::info!("Loaded local transaction journal transactions={} dropped={}", total, dropped);

        match failure {
            Some(e) => Err(e),
            None => Ok(()),
        }
    }

    /// insert adds the specified transaction to the local disk journal.
    pub(crate) fn insert(&mut self, tx: &Transaction) -> Result<(), String> {
        match &mut self.writer {
            None => Err("no active journal".to_string()),
            Some(Writer::DevNull) => Ok(()),
            Some(Writer::File(f)) => f.write_all(&quorum_rlp::encode(tx)).map_err(|e| e.to_string()),
        }
    }

    /// rotate regenerates the transaction journal based on the current contents of the
    /// transaction pool.
    pub(crate) fn rotate(&mut self, all: &HashMap<Address, Vec<Arc<Transaction>>>) -> Result<(), String> {
        // Close the current journal (if any is open)
        self.writer = None;

        // Generate a new journal with the contents of the current pool
        let new_path = format!("{}.new", self.path);
        let mut replacement = open_file(&new_path, true, false).map_err(|e| e.to_string())?;
        let mut journaled = 0;
        for txs in all.values() {
            for tx in txs {
                replacement.write_all(&quorum_rlp::encode(&**tx)).map_err(|e| e.to_string())?;
            }
            journaled += txs.len();
        }
        drop(replacement);

        // Replace the live journal with the newly generated one
        std::fs::rename(&new_path, &self.path).map_err(|e| e.to_string())?;

        let sink = open_file(&self.path, false, true).map_err(|e| e.to_string())?;
        self.writer = Some(Writer::File(sink));
        log::info!("Regenerated local transaction journal transactions={} accounts={}", journaled, all.len());

        Ok(())
    }

    /// close flushes the transaction journal contents to disk and closes the file.
    pub(crate) fn close(&mut self) -> Result<(), String> {
        self.writer = None;
        Ok(())
    }
}

/// `os.OpenFile(path, os.O_WRONLY|os.O_CREATE|os.O_TRUNC or O_APPEND, 0755)`
fn open_file(path: &str, create_truncate: bool, append: bool) -> std::io::Result<File> {
    let mut o = OpenOptions::new();
    o.write(true);
    if create_truncate {
        o.create(true).truncate(true);
    }
    if append {
        o.append(true);
    }
    #[cfg(unix)]
    {
        use std::os::unix::fs::OpenOptionsExt;
        o.mode(0o755);
    }
    o.open(path)
}
