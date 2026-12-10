//! Port of `eth/protocols/eth/broadcast.go`: the asynchronous write loops of a peer.

use super::peer::{BlockPropagation, Peer, MAX_QUEUED_TXS, MAX_QUEUED_TX_ANNS};
use quorum_common::Hash;
use quorum_p2p::peer_error::Result;
use quorum_types::Transaction;
use std::sync::Arc;
use tokio::sync::mpsc::Receiver;
use tokio::task::JoinHandle;

/// The target size for the packs of transactions or announcements. A pack can get larger
/// than this if a single transactions exceeds this size.
pub const MAX_TX_PACKET_SIZE: u64 = 100 * 1024;

/// Waits for the in-flight send of a write loop, if any.
async fn inflight_done(h: &mut Option<JoinHandle<Result<()>>>) -> std::result::Result<Result<()>, tokio::task::JoinError> {
    match h {
        Some(h) => h.await,
        None => std::future::pending().await,
    }
}

impl Peer {
    /// Go `broadcastBlocks`: a write loop that multiplexes blocks and block accouncements to
    /// the remote peer. The goal is to have an async writer that does not lock up node
    /// internals and at the same time rate limits queued data.
    pub(crate) async fn broadcast_blocks(self: Arc<Self>, mut queued_blocks: Receiver<BlockPropagation>, mut queued_anns: Receiver<Arc<quorum_types::Block>>) {
        loop {
            tokio::select! {
                Some(prop) = queued_blocks.recv() => {
                    if self.send_new_block(&prop.block, prop.td).await.is_err() {
                        return;
                    }
                    quorum_log::trace!("Propagated block", "number" => prop.block.number_u64(), "hash" => format!("{:x}", prop.block.hash()), "td" => prop.td.to_string());
                }
                Some(block) = queued_anns.recv() => {
                    if self.send_new_block_hashes(&[block.hash()], &[block.number_u64()]).await.is_err() {
                        return;
                    }
                    quorum_log::trace!("Announced block", "number" => block.number_u64(), "hash" => format!("{:x}", block.hash()));
                }
                _ = self.term().wait() => return,
            }
        }
    }

    /// Go `broadcastTransactions`: a write loop that schedules transaction broadcasts to the
    /// remote peer. The goal is to have an async writer that does not lock up node internals
    /// and at the same time rate limits queued data.
    pub(crate) async fn broadcast_transactions(self: Arc<Self>, mut tx_broadcast: Receiver<Vec<Hash>>) {
        let mut queue: Vec<Hash> = Vec::new(); // Queue of hashes to broadcast as full transactions
        let mut inflight: Option<JoinHandle<Result<()>>> = None; // Some if background broadcaster is running
        let mut failed = false; // Whether a send failed, discard everything onward
        loop {
            // If there's no in-flight broadcast running, check if a new one is needed
            if inflight.is_none() && !failed && !queue.is_empty() {
                // Pile transaction until we reach our allowed network limit
                let mut consumed = 0;
                let mut txs: Vec<Arc<Transaction>> = Vec::new();
                let mut size = 0u64;
                while consumed < queue.len() && size < MAX_TX_PACKET_SIZE {
                    if let Some(tx) = self.txpool.get(&queue[consumed]) {
                        size += tx.size();
                        txs.push(tx);
                    }
                    consumed += 1;
                }
                queue.drain(..consumed);

                // If there's anything available to transfer, fire up an async writer
                if !txs.is_empty() {
                    let p = self.clone();
                    inflight = Some(tokio::spawn(async move {
                        p.send_transactions(&txs).await?;
                        quorum_log::trace!("Sent transactions", "count" => txs.len());
                        Ok(())
                    }));
                }
            }
            // Transfer task may or may not have been started, listen for events
            tokio::select! {
                hashes = tx_broadcast.recv() => {
                    let Some(hashes) = hashes else { return };
                    // If the connection failed, discard all transaction events
                    if failed {
                        continue;
                    }
                    // New batch of transactions to be broadcast, queue them (with cap)
                    queue.extend(hashes);
                    if queue.len() > MAX_QUEUED_TXS {
                        queue.drain(..queue.len() - MAX_QUEUED_TXS);
                    }
                }
                r = inflight_done(&mut inflight) => {
                    inflight = None;
                    if !matches!(r, Ok(Ok(()))) {
                        failed = true;
                    }
                }
                _ = self.term().wait() => return,
            }
        }
    }

    /// Go `announceTransactions`: a write loop that schedules transaction announcements to the
    /// remote peer. The goal is to have an async writer that does not lock up node internals
    /// and at the same time rate limits queued data.
    pub(crate) async fn announce_transactions(self: Arc<Self>, mut tx_announce: Receiver<Vec<Hash>>) {
        let mut queue: Vec<Hash> = Vec::new(); // Queue of hashes to announce as transaction stubs
        let mut inflight: Option<JoinHandle<Result<()>>> = None;
        let mut failed = false;
        loop {
            // If there's no in-flight announce running, check if a new one is needed
            if inflight.is_none() && !failed && !queue.is_empty() {
                // Pile transaction hashes until we reach our allowed network limit
                let mut count = 0;
                let mut pending: Vec<Hash> = Vec::new();
                let mut size = 0u64;
                while count < queue.len() && size < MAX_TX_PACKET_SIZE {
                    if self.txpool.get(&queue[count]).is_some() {
                        pending.push(queue[count]);
                        size += 32; // common.HashLength
                    }
                    count += 1;
                }
                // Shift and trim queue
                queue.drain(..count);

                // If there's anything available to transfer, fire up an async writer
                if !pending.is_empty() {
                    let p = self.clone();
                    inflight = Some(tokio::spawn(async move {
                        p.send_pooled_transaction_hashes(&pending).await?;
                        quorum_log::trace!("Sent transaction announcements", "count" => pending.len());
                        Ok(())
                    }));
                }
            }
            tokio::select! {
                hashes = tx_announce.recv() => {
                    let Some(hashes) = hashes else { return };
                    if failed {
                        continue;
                    }
                    // New batch of transactions to be broadcast, queue them (with cap)
                    queue.extend(hashes);
                    if queue.len() > MAX_QUEUED_TX_ANNS {
                        queue.drain(..queue.len() - MAX_QUEUED_TX_ANNS);
                    }
                }
                r = inflight_done(&mut inflight) => {
                    inflight = None;
                    if !matches!(r, Ok(Ok(()))) {
                        failed = true;
                    }
                }
                _ = self.term().wait() => return,
            }
        }
    }
}
