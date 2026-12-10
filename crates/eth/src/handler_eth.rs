//! Port of `eth/handler_eth.go`: the `eth.Backend` message handling of the protocol manager.

use crate::handler::Handler;
use crate::protocols::eth::{header_number, Packet, Peer as EthProtoPeer};
use quorum_common::{Hash, U256};
use quorum_p2p::peer_error::{Error, Result};
use quorum_types::{Block, Header, Transaction};
use std::sync::atomic::Ordering;
use std::sync::Arc;
use std::time::Instant;

impl Handler {
    /// Go `ethHandler.Handle`: invoked from a peer's message handler when it receives a new
    /// remote message that the handler couldn't consume and serve itself.
    pub(crate) async fn handle_packet(self: &Arc<Self>, peer: Arc<EthProtoPeer>, packet: Packet) -> Result<()> {
        // Consume any broadcasts and announces, forwarding the rest to the downloader
        match packet {
            Packet::BlockHeaders(p) => self.handle_headers(&peer, p.0.into_iter().map(Arc::new).collect()).await,

            Packet::BlockBodies(p) => {
                let (txset, uncleset) = p.unpack();
                self.handle_bodies(&peer, txset, uncleset).await
            }

            Packet::NodeData(p) => {
                if let Err(e) = self.downloader.deliver_node_data(peer.id(), p.0).await {
                    quorum_log::debug!("Failed to deliver node state data", "err" => e.to_string());
                }
                Ok(())
            }

            Packet::Receipts(p) => {
                if let Err(e) = self.downloader.deliver_receipts(peer.id(), p.0).await {
                    quorum_log::debug!("Failed to deliver receipts", "err" => e.to_string());
                }
                Ok(())
            }

            Packet::NewBlockHashes(p) => {
                let (hashes, numbers) = p.unpack();
                self.handle_block_announces(&peer, hashes, numbers)
            }

            Packet::NewBlock(p) => self.handle_block_broadcast(&peer, Arc::new(p.block.clone()), p.td).await,

            Packet::NewPooledTransactionHashes(p) => self.tx_fetcher.notify(peer.id(), &p.0).map_err(|_| Error::msg("terminated")),

            Packet::Transactions(p) => self.tx_fetcher.enqueue(peer.id(), p.0, false).map_err(|_| Error::msg("terminated")),

            Packet::PooledTransactions(p) => self.tx_fetcher.enqueue(peer.id(), p.0, true).map_err(|_| Error::msg("terminated")),

            other => Err(Error::msg(format!("unexpected eth packet type: {}", other.name()))),
        }
    }

    /// Go `handleHeaders`: invoked from a peer's message handler when it transmits a batch of
    /// headers for the local node to process.
    async fn handle_headers(self: &Arc<Self>, peer: &Arc<EthProtoPeer>, mut headers: Vec<Arc<Header>>) -> Result<()> {
        let p = match self.peers.peer(peer.id()) {
            Some(p) => p,
            None => return Err(Error::msg("unregistered during callback")),
        };
        // If no headers were received, but we're expencting a checkpoint header, consider it
        // that
        if headers.is_empty() && p.has_sync_drop() {
            // Stop the timer either way, decide later to drop or not
            p.stop_sync_drop();

            // If we're doing a fast (or snap) sync, we must enforce the checkpoint block to
            // avoid eclipse attacks. Unsynced nodes are welcome to connect after we're done
            // joining the network
            if self.fast_sync.load(Ordering::SeqCst) == 1 {
                quorum_log::warn!("Dropping unsynced node during sync", "peer" => crate::handler::short_id(peer.id()), "addr" => format!("{:?}", peer.peer.remote_addr()), "type" => peer.peer.name());
                return Err(Error::msg("unsynced node cannot serve sync"));
            }
        }
        // Filter out any explicitly requested headers, deliver the rest to the downloader
        let filter = headers.len() == 1;
        if filter {
            let number = header_number(&headers[0]);
            // If it's a potential sync progress check, validate the content and advertised
            // chain weight
            if p.has_sync_drop() && number == self.checkpoint_number {
                // Disable the sync drop timer
                p.stop_sync_drop();

                // Validate the header and either drop the peer or continue
                if headers[0].hash() != self.checkpoint_hash {
                    return Err(Error::msg("checkpoint hash mismatch"));
                }
                return Ok(());
            }
            // Otherwise if it's a whitelisted block, validate against the set
            if let Some(want) = self.authorization_list.get(&number) {
                let hash = headers[0].hash();
                if hash != *want {
                    quorum_log::info!("Whitelist mismatch, dropping peer", "peer" => crate::handler::short_id(peer.id()), "number" => number, "hash" => format!("{:#x}", hash), "want" => format!("{:#x}", want));
                    return Err(Error::msg("whitelist block mismatch"));
                }
                quorum_log::debug!("Whitelist block verified", "peer" => crate::handler::short_id(peer.id()), "number" => number, "hash" => format!("{:#x}", want));
            }
            // Irrelevant of the fork checks, send the header to the fetcher just in case
            headers = self.block_fetcher.filter_headers(peer.id(), headers, Instant::now()).await;
        }
        if !headers.is_empty() || !filter {
            if let Err(e) = self.downloader.deliver_headers(peer.id(), headers).await {
                quorum_log::debug!("Failed to deliver headers", "err" => e.to_string());
            }
        }
        Ok(())
    }

    /// Go `handleBodies`: invoked from a peer's message handler when it transmits a batch of
    /// block bodies for the local node to process.
    pub(crate) async fn handle_bodies(self: &Arc<Self>, peer: &Arc<EthProtoPeer>, mut txs: Vec<Vec<Arc<Transaction>>>, mut uncles: Vec<Vec<Header>>) -> Result<()> {
        // Filter out any explicitly requested bodies, deliver the rest to the downloader
        let filter = !txs.is_empty() || !uncles.is_empty();
        if filter {
            (txs, uncles) = self.block_fetcher.filter_bodies(peer.id(), txs, uncles, Instant::now()).await;
        }
        if !txs.is_empty() || !uncles.is_empty() || !filter {
            if let Err(e) = self.downloader.deliver_bodies(peer.id(), txs, uncles).await {
                quorum_log::debug!("Failed to deliver bodies", "err" => e.to_string());
            }
        }
        Ok(())
    }

    /// Go `handleBlockAnnounces`: invoked from a peer's message handler when it transmits a
    /// batch of block announcements for the local node to process.
    fn handle_block_announces(self: &Arc<Self>, peer: &Arc<EthProtoPeer>, hashes: Vec<Hash>, numbers: Vec<u64>) -> Result<()> {
        // Schedule all the unknown hashes for retrieval
        let mut unknown_hashes = Vec::with_capacity(hashes.len());
        let mut unknown_numbers = Vec::with_capacity(numbers.len());
        for i in 0..hashes.len() {
            if !self.chain.has_block(&hashes[i], numbers[i]) {
                unknown_hashes.push(hashes[i]);
                unknown_numbers.push(numbers[i]);
            }
        }
        for i in 0..unknown_hashes.len() {
            let (p1, p2) = (peer.clone(), peer.clone());
            let header_fetcher: crate::fetcher::HeaderRequesterFn = Arc::new(move |h| {
                let p = p1.clone();
                Box::pin(async move { p.request_one_header(h).await.map_err(|e| e.to_string()) })
            });
            let body_fetcher: crate::fetcher::BodyRequesterFn = Arc::new(move |hs| {
                let p = p2.clone();
                Box::pin(async move { p.request_bodies(hs).await.map_err(|e| e.to_string()) })
            });
            // Go ignores the (never non-nil here) result
            let _ = self.block_fetcher.notify(peer.id(), unknown_hashes[i], unknown_numbers[i], Instant::now(), header_fetcher, body_fetcher);
        }
        Ok(())
    }

    /// Go `handleBlockBroadcast`: invoked from a peer's message handler when it transmits a
    /// block broadcast for the local node to process.
    pub(crate) async fn handle_block_broadcast(self: &Arc<Self>, peer: &Arc<EthProtoPeer>, block: Arc<Block>, td: U256) -> Result<()> {
        // Schedule the block for import
        let _ = self.block_fetcher.enqueue(peer.id(), block.clone());

        // Assuming the block is importable by the peer, but possibly not yet done so,
        // calculate the head hash and TD that the peer truly must have.
        let true_head = block.parent_hash();
        // (a negative `big.Int` never compares greater than the peer's TD)
        if let Some(true_td) = td.checked_sub(block.difficulty()) {
            // Update the peer's total difficulty if better than the previous
            let (_, peer_td) = peer.head();
            if true_td > peer_td {
                peer.set_head(true_head, true_td);
                self.handle_peer_event().await;
            }
        }
        Ok(())
    }
}
