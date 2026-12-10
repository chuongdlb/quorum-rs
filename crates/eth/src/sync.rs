//! Port of `eth/sync.go`: the initial transaction sync of legacy peers and the chain syncer.

use crate::downloader::SyncMode;
use crate::handler::{Handler, TxSync};
use crate::protocols::eth::{Peer as EthProtoPeer, ETH65};
use quorum_common::{Hash, U256};
use quorum_ethdb::rawdb;
use std::collections::HashMap;
use std::sync::atomic::Ordering;
use std::sync::Arc;
use std::time::Duration;
use tokio::sync::{mpsc, oneshot};
use tokio::time::{sleep, Instant};

/// Go `forceSyncCycle`: time interval to force syncs, even if few peers are available.
pub const FORCE_SYNC_CYCLE: Duration = Duration::from_secs(10);
/// Go `defaultMinSyncPeers`: amount of peers desired to start syncing.
pub const DEFAULT_MIN_SYNC_PEERS: usize = 5;
/// Go `txsyncPackSize`: the target size for the packs of transactions sent by txsyncLoop64. A
/// pack can get larger than this if a single transactions exceeds this size.
pub const TXSYNC_PACK_SIZE: u64 = 100 * 1024;

/// Go `chainSyncOp`: a scheduled sync operation.
pub(crate) struct ChainSyncOp {
    pub(crate) mode: SyncMode,
    pub(crate) peer: Arc<EthProtoPeer>,
    pub(crate) td: U256,
    pub(crate) head: Hash,
}

impl Handler {
    /// Go `chainSyncer.handlePeerEvent`: notifies the syncer about a change in the peer set.
    /// This is called for new peers and every time a peer announces a new chain head.
    pub(crate) async fn handle_peer_event(&self) -> bool {
        tokio::select! {
            r = self.peer_event_tx.send(()) => r.is_ok(),
            _ = self.quit_sync.wait() => false,
        }
    }

    /// Go `syncTransactions`: starts sending all currently pending transactions to the given
    /// peer.
    pub(crate) async fn sync_transactions(self: &Arc<Self>, p: &Arc<EthProtoPeer>) {
        // Assemble the set of transaction to broadcast or announce to the remote peer.
        let mut txs = Vec::new();
        if let Ok(pending) = self.txpool.pending() {
            for (_, batch) in pending {
                txs.extend(batch);
            }
        }
        if txs.is_empty() {
            return;
        }
        // The eth/65 protocol introduces proper transaction announcements, so instead of
        // dripping transactions across multiple peers, just send the entire list as an
        // announcement and let the remote side decide what they need (likely nothing).
        if p.version() >= ETH65 {
            let hashes: Vec<Hash> = txs.iter().map(|tx| tx.hash()).collect();
            p.async_send_pooled_transaction_hashes(hashes).await;
            return;
        }
        // Out of luck, peer is running legacy protocols, drop the txs over
        tokio::select! {
            _ = self.txsync_tx.send(TxSync { p: p.clone(), txs }) => {}
            _ = self.quit_sync.wait() => {}
        }
    }

    /// Go `txsyncLoop64`: takes care of the initial transaction sync for each new connection.
    /// When a new peer appears, we relay all currently pending transactions. In order to
    /// minimise egress bandwidth usage, we send the transactions in small packs to one peer at
    /// a time.
    pub(crate) async fn txsync_loop64(self: Arc<Self>, mut rx: mpsc::Receiver<TxSync>) {
        let mut pending: HashMap<String, TxSync> = HashMap::new();
        let mut sending = false; // whether a send is active
        let mut pack_peer: Option<Arc<EthProtoPeer>> = None; // the peer the pack is being sent to
        let (done_tx, mut done_rx) = mpsc::channel::<std::result::Result<(), String>>(1); // result of the send

        // send starts a sending a pack of transactions from the sync.
        fn send(pending: &mut HashMap<String, TxSync>, id: &str, sending: &mut bool, pack_peer: &mut Option<Arc<EthProtoPeer>>, done_tx: &mpsc::Sender<std::result::Result<(), String>>) {
            let Some(s) = pending.get_mut(id) else { return };
            if s.p.version() >= ETH65 {
                // Go panics: "initial transaction syncer running on eth/65+"
                quorum_log::error!("initial transaction syncer running on eth/65+, dropping the sync");
                pending.remove(id);
                return;
            }
            // Fill pack with transactions up to the target size.
            let mut size = 0u64;
            let mut n = 0;
            while n < s.txs.len() && size < TXSYNC_PACK_SIZE {
                size += s.txs[n].size();
                n += 1;
            }
            let pack: Vec<_> = s.txs.drain(..n).collect();
            let p = s.p.clone();
            // Remove the transactions that will be sent.
            if s.txs.is_empty() {
                pending.remove(id);
            }
            // Send the pack in the background.
            quorum_log::trace!("Sending batch of transactions", "count" => pack.len(), "bytes" => size);
            *sending = true;
            *pack_peer = Some(p.clone());
            let done_tx = done_tx.clone();
            tokio::spawn(async move {
                let r = p.send_transactions(&pack).await.map_err(|e| e.to_string());
                let _ = done_tx.send(r).await;
            });
        }
        // pick chooses the next pending sync.
        fn pick(pending: &HashMap<String, TxSync>) -> Option<String> {
            if pending.is_empty() {
                return None;
            }
            let n = (getrandom::u64().unwrap_or(0) % pending.len() as u64) as usize;
            pending.keys().nth(n).cloned()
        }

        loop {
            tokio::select! {
                s = rx.recv() => {
                    let Some(s) = s else { return };
                    let id = s.p.id().to_string();
                    pending.insert(id.clone(), s);
                    if !sending {
                        send(&mut pending, &id, &mut sending, &mut pack_peer, &done_tx);
                    }
                }
                r = done_rx.recv() => {
                    sending = false;
                    // Stop tracking peers that cause send failures.
                    if let Some(Err(e)) = r {
                        if let Some(p) = &pack_peer {
                            quorum_log::debug!("Transaction send failed", "err" => e);
                            pending.remove(p.id());
                        }
                    }
                    // Schedule the next send.
                    if let Some(id) = pick(&pending) {
                        send(&mut pending, &id, &mut sending, &mut pack_peer, &done_tx);
                    }
                }
                _ = self.quit_sync.wait() => return,
            }
        }
    }

    /// Go `chainSyncer.loop`: runs in its own goroutine and launches the sync when necessary.
    pub(crate) async fn chain_sync_loop(self: Arc<Self>, mut peer_event_rx: mpsc::Receiver<()>) {
        self.block_fetcher.start();
        self.tx_fetcher.start();

        // The force timer lowers the peer count threshold down to one when it fires. This
        // ensures we'll always start sync even if there aren't enough peers.
        let force = sleep(FORCE_SYNC_CYCLE);
        tokio::pin!(force);
        let mut force_armed = true;
        let mut forced = false; // true when force timer fired
        // non-nil when sync is running
        let mut done: Option<oneshot::Receiver<std::result::Result<(), String>>> = None;

        loop {
            if let Some(op) = self.next_sync_op(forced, done.is_some()) {
                if !self.raft_mode {
                    done = Some(self.start_sync(op));
                }
            }
            tokio::select! {
                _ = peer_event_rx.recv() => {
                    // Peer information changed, recheck.
                }
                _ = async { match done.as_mut() { Some(d) => { let _ = d.await; } None => std::future::pending::<()>().await } } => {
                    done = None;
                    force.as_mut().reset(Instant::now() + FORCE_SYNC_CYCLE);
                    force_armed = true;
                    forced = false;
                }
                _ = &mut force, if force_armed => {
                    force_armed = false;
                    forced = true;
                }
                _ = self.quit_sync.wait() => {
                    // Disable all insertion on the blockchain. This needs to happen before
                    // terminating the downloader because the downloader waits for blockchain
                    // inserts, and these can take a long time to finish.
                    self.chain.stop_insert();
                    self.downloader.terminate().await;
                    if let Some(d) = done.take() {
                        let _ = d.await;
                    }
                    break;
                }
            }
        }
        self.block_fetcher.stop();
        self.tx_fetcher.stop();
        self.downloader.terminate().await;
    }

    /// Go `nextSyncOp`: determines whether sync is required at this time.
    fn next_sync_op(&self, forced: bool, running: bool) -> Option<ChainSyncOp> {
        if running {
            return None; // Sync already running.
        }

        // Ensure we're at minimum peer count.
        let max_peers = self.max_peers.load(Ordering::SeqCst);
        let mut min_peers = DEFAULT_MIN_SYNC_PEERS;
        if forced {
            min_peers = 1;
        } else if min_peers > max_peers {
            min_peers = max_peers;
        }
        if self.peers.len() < min_peers {
            return None;
        }
        // We have enough peers, check TD
        let peer = self.peers.peer_with_highest_td()?;
        let (mut mode, our_td) = self.mode_and_local_head();
        if mode == SyncMode::FAST_SYNC && self.snap_sync.load(Ordering::SeqCst) == 1 {
            // Fast sync via the snap protocol
            mode = SyncMode::SNAP_SYNC;
        }
        let (head, td) = peer.head();
        if td <= our_td {
            // Quorum
            // added for permissions changes to indicate node sync up has started
            // if peer's TD is smaller than ours, no sync will happen
            if let Some(hook) = &self.sync_status_hook {
                hook();
            }
            return None; // We're in sync.
        }
        Some(ChainSyncOp { mode, peer, td, head })
    }

    /// Go `modeAndLocalHead`.
    fn mode_and_local_head(&self) -> (SyncMode, U256) {
        // If we're in fast sync mode, return that directly
        if self.fast_sync.load(Ordering::SeqCst) == 1 {
            let block = self.chain.current_fast_block();
            return (SyncMode::FAST_SYNC, self.chain.get_td_by_hash(&block.hash()).unwrap_or_default());
        }
        // We are probably in full sync, but we might have rewound to before the fast sync
        // pivot, check if we should reenable
        if let Some(pivot) = rawdb::read_last_pivot_number(&*self.database) {
            if self.chain.current_block().number_u64() < pivot {
                let block = self.chain.current_fast_block();
                return (SyncMode::FAST_SYNC, self.chain.get_td_by_hash(&block.hash()).unwrap_or_default());
            }
        }
        // Nope, we're really full syncing
        let head = self.chain.current_block();
        (SyncMode::FULL_SYNC, self.chain.get_td(&head.hash(), head.number_u64()).unwrap_or_default())
    }

    /// Go `startSync`: launches doSync in a new goroutine.
    fn start_sync(self: &Arc<Self>, op: ChainSyncOp) -> oneshot::Receiver<std::result::Result<(), String>> {
        let (tx, rx) = oneshot::channel();
        let h = self.clone();
        tokio::spawn(async move {
            let _ = tx.send(h.do_sync(op).await);
        });
        rx
    }

    /// Go's test helper `peerToSyncOp(mode, h.peers.peerWithHighestTD())` followed by
    /// `h.doSync(op)`: runs one sync cycle against the best peer.
    pub async fn sync_with_best_peer(self: &Arc<Self>, mode: SyncMode) -> std::result::Result<(), String> {
        let peer = self.peers.peer_with_highest_td().ok_or_else(|| "no peers".to_string())?;
        let (head, td) = peer.head();
        self.do_sync(ChainSyncOp { mode, peer, td, head }).await
    }

    /// Go `doSync`: synchronizes the local blockchain with a remote peer.
    pub(crate) async fn do_sync(self: &Arc<Self>, op: ChainSyncOp) -> std::result::Result<(), String> {
        self.sync_cycles.fetch_add(1, std::sync::atomic::Ordering::SeqCst);
        if op.mode == SyncMode::FAST_SYNC || op.mode == SyncMode::SNAP_SYNC {
            // Before launch the fast sync, we have to ensure user uses the same txlookup limit.
            // The main concern here is: during the fast sync Geth won't index the block
            // (generate tx indices) before the HEAD-limit. But if user changes the limit in the
            // next fast sync(e.g. user kill Geth manually and restart) then it will be hard for
            // Geth to figure out the oldest block has been indexed. So here for the
            // user-experience wise, it's non-optimal that user can't change limit during the
            // fast sync. If changed, Geth will just blindly use the original one.
            let limit = self.chain.tx_lookup_limit();
            match rawdb::read_fast_tx_lookup_limit(&*self.database) {
                None => rawdb::write_fast_tx_lookup_limit(&*self.database, limit),
                Some(stored) if stored != limit => {
                    self.chain.set_tx_lookup_limit(stored);
                    quorum_log::warn!("Update txLookup limit", "provided" => limit, "updated" => stored);
                }
                Some(_) => {}
            }
        }
        // Run the sync cycle, and disable fast sync if we're past the pivot block
        self.downloader.synchronise(op.peer.id(), op.head, op.td, op.mode).await.map_err(|e| e.to_string())?;
        if self.fast_sync.load(Ordering::SeqCst) == 1 {
            quorum_log::info!("Fast sync complete, auto disabling");
            self.fast_sync.store(0, Ordering::SeqCst);
        }
        // (Disabled by Quorum: the snap sync auto disable)

        // If we've successfully finished a sync cycle and passed any required checkpoint,
        // enable accepting transactions from the network.
        let head = self.chain.current_block();
        if head.number_u64() >= self.checkpoint_number {
            // Checkpoint passed, sanity check the timestamp to have a fallback mechanism for
            // non-checkpointed (number = 0) private networks.
            if head.time() >= one_month_ago(unix_now()) {
                self.accept_txs.store(1, Ordering::SeqCst);
            }
        }
        if head.number_u64() > 0 {
            // We've completed a sync cycle, notify all peers of new state. This path is
            // essential in star-topology networks where a gateway node needs to notify all its
            // out-of-date peers of the availability of a new block. This failure scenario will
            // most often crop up in private and hackathon networks with degenerate
            // connectivity, but it should be healthy for the mainnet too to more reliably
            // update peers or the local TD state.
            self.broadcast_block(&head, false);
        }
        Ok(())
    }
}

pub(crate) fn unix_now() -> u64 {
    std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).map(|d| d.as_secs()).unwrap_or(0)
}

/// Go `time.Unix(now, 0).AddDate(0, -1, 0).Unix()`, in UTC (Go uses the local time zone): the
/// same time of day one calendar month earlier, with the day of month overflowing into the next
/// month the way Go normalizes it (March 31 -> "February 31" -> March 3).
pub(crate) fn one_month_ago(now: u64) -> u64 {
    let days = (now / 86400) as i64;
    let secs = now % 86400;
    let (y, m, d) = civil_from_days(days);
    let (y, m) = if m == 1 { (y - 1, 12) } else { (y, m - 1) };
    let target = days_from_civil(y, m, 1) + (d as i64 - 1);
    (target.max(0) as u64) * 86400 + secs
}

// Howard Hinnant's civil calendar algorithms.
fn days_from_civil(y: i64, m: u32, d: u32) -> i64 {
    let y = if m <= 2 { y - 1 } else { y };
    let era = if y >= 0 { y } else { y - 399 } / 400;
    let yoe = (y - era * 400) as i64;
    let mp = (m as i64 + 9) % 12;
    let doy = (153 * mp + 2) / 5 + d as i64 - 1;
    let doe = yoe * 365 + yoe / 4 - yoe / 100 + doy;
    era * 146097 + doe - 719468
}

fn civil_from_days(z: i64) -> (i64, u32, u32) {
    let z = z + 719468;
    let era = if z >= 0 { z } else { z - 146096 } / 146097;
    let doe = z - era * 146097;
    let yoe = (doe - doe / 1460 + doe / 36524 - doe / 146096) / 365;
    let y = yoe + era * 400;
    let doy = doe - (365 * yoe + yoe / 4 - yoe / 100);
    let mp = (5 * doy + 2) / 153;
    let d = (doy - (153 * mp + 2) / 5 + 1) as u32;
    let m = if mp < 10 { mp + 3 } else { mp - 9 } as u32;
    (if m <= 2 { y + 1 } else { y }, m, d)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn ts(y: i64, m: u32, d: u32, h: u64) -> u64 {
        days_from_civil(y, m, d) as u64 * 86400 + h * 3600
    }

    #[test]
    fn one_month_ago_matches_go_add_date() {
        // plain month
        assert_eq!(one_month_ago(ts(2026, 12, 2, 5)), ts(2026, 11, 2, 5));
        // year wrap
        assert_eq!(one_month_ago(ts(2026, 1, 15, 0)), ts(2025, 12, 15, 0));
        // Mar 31 -> Feb 31 (2026 has 28 days) -> Mar 3
        assert_eq!(one_month_ago(ts(2026, 3, 31, 7)), ts(2026, 3, 3, 7));
        // leap year: Mar 31 2024 -> Feb 31 -> Mar 2
        assert_eq!(one_month_ago(ts(2024, 3, 31, 0)), ts(2024, 3, 2, 0));
        // epoch sanity of the calendar functions
        assert_eq!(civil_from_days(0), (1970, 1, 1));
        assert_eq!(days_from_civil(2000, 3, 1), 11017);
    }
}
